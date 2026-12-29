//! Issue 288 — `push_anon_block_for_flex` collapses all inline/text
//! children of a flex container into ONE anon flex item — violates
//! CSS Flexbox 1 §4.
//!
//! Spec quote (CSS Flexbox 1 §4 "Flex Items"):
//!
//! > Each in-flow child of a flex container becomes a **flex item**, and
//! > each contiguous sequence of child text runs is wrapped in an
//! > **anonymous block container flex item**.
//!
//! Pre-Issue-288 `push_anon_block_for_flex` collapsed every non-Block /
//! non-Flex / non-Table child into one contiguous "non-item run" and
//! emitted ONE anonymous block per run. Three `<span>` siblings in a
//! flex container therefore produced ONE flex item carrying the three
//! span contents concatenated together; `justify-content: space-between`
//! had nothing to distribute. Issue 287 worked around this in the
//! invoice's `<footer class="footer-band">` by changing the spans to
//! `<div class="footer-col">`s (block-natural children that skip the
//! anon-wrap entirely). This test pins the spec-compliant policy for
//! inline-element children directly.
//!
//! ## Acceptance (from the spec body)
//!
//! 1. Three `<span>` children in a flex container with
//!    `justify-content: space-between` produces three flex items
//!    distributed across the row width (first at left edge, last at
//!    right edge).
//! 2. Interleaved `<flex>text<span>A</span>more text</flex>` produces
//!    three flex items: text-run, span, text-run.
//!
//! Box-tree shape coverage lives in `src/box_tree/tests.rs`
//! (`flex_with_multiple_inline_children_produces_multiple_items` +
//! `flex_with_text_and_element_children_anon_wraps_correctly`); this
//! integration test pins the layout-side surface — the rendered flex
//! items sit at the expected x coordinates.

use otisk::box_tree::build;
use otisk::box_tree::tree::{Box as TreeBox, BoxArena, BoxId};
use otisk::dom::{parse_html, Document, NodeKind};
use otisk::layout::block::layout_with_inline_measure;
use otisk::layout::inline::{BundledFontProvider, EngineInlineMeasurer};
use otisk::style::computed::tree::{cascade_with_ua, compute_tree, ComputeOptions};
use otisk::style::css::parse::parse_stylesheet;

/// Build a (DOM, BoxArena) pair from inline HTML + CSS.
fn build_for(html: &str, css: &str) -> (Document, BoxArena) {
    let doc = parse_html(html);
    let author = parse_stylesheet(css);
    let matched = cascade_with_ua(&doc, &author);
    let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
    let arena = build(&doc, &styles);
    (doc, arena)
}

/// Locate the `Box::Flex` whose backing element carries the given `id`.
fn find_flex_by_id(arena: &BoxArena, doc: &Document, want_id: &str) -> BoxId {
    for (idx, b) in arena.boxes.iter().enumerate() {
        if let TreeBox::Flex {
            dom_node: Some(n), ..
        } = b
        {
            if let NodeKind::Element { id: Some(id), .. } = &doc.node(*n).kind {
                if &**id == want_id {
                    return BoxId(idx as u32);
                }
            }
        }
    }
    panic!("no flex container with id={want_id} in arena");
}

/// Issue 288 — the canonical minimal repro from the spec:
///
/// ```html
/// <section style="display: flex; justify-content: space-between; width: 300pt;">
///   <span>SPAN A</span>
///   <span>SPAN B</span>
///   <span>SPAN C</span>
/// </section>
/// ```
///
/// Expected (per CSS Flexbox 1 §4 + §8.2):
///
/// * Three flex items in the flex container's children list (one per
///   `<span>`, each wrapped in its own single-child anonymous block).
/// * Under `justify-content: space-between`, the items distribute
///   across the row width: first item anchored at the left edge,
///   last item anchored at the right edge.
///
/// Pre-Issue-288 the children list had ONE entry (a fused anon block
/// containing the three span contents concatenated together); the
/// layout pass produced ONE rect spanning the full row.
#[test]
fn flex_with_three_span_children_produces_three_flex_items_spanning_container() {
    // We exercise the layout-level surface by inspecting the arena
    // directly (the spec-mandated invariant) AND by running the layout
    // pass and verifying the three items sit at distinct x coordinates
    // distributed by space-between.
    //
    // `width: 300pt` on the row is set by an id selector — inline
    // `style="..."` attributes are out of scope for the v1 cascade
    // (Issue 14 deviation #1).
    let css = r#"
        #row { display: flex; justify-content: space-between; width: 300pt; }
    "#;
    // Tight HTML (no whitespace between spans) — `parent_has_block_sibling`
    // is false for the flex container's children, so even whitespace text
    // between spans would survive as flex items. Keeping the source tight
    // pins the assertion at exactly three items (no extra whitespace
    // anon-blocks). The `parent_has_block_sibling` collapse only fires
    // when a sibling produces a block-level box; in this fixture every
    // child is an inline `<span>` so the collapse does not apply.
    let html = r#"
        <div id="row"><span>SPAN A</span><span>SPAN B</span><span>SPAN C</span></div>
    "#;
    let (doc, arena) = build_for(html, css);
    let flex_id = find_flex_by_id(&arena, &doc, "row");

    // Spec-mandated child count: three flex items.
    let TreeBox::Flex { children, .. } = arena.get(flex_id) else {
        panic!("expected Box::Flex for #row");
    };
    assert_eq!(
        children.len(),
        3,
        "Issue 288: three <span> children must produce three flex items; got {}",
        children.len()
    );

    // Each child is a freshly-allocated anonymous block wrapping the
    // corresponding `<span>` Inline box. Pin the wrapper shape so
    // future refactors do not silently regress to the merged-runs
    // policy that motivated this fix.
    for (i, item_id) in children.iter().enumerate() {
        let TreeBox::Block {
            dom_node,
            children: inner,
            ..
        } = arena.get(*item_id)
        else {
            panic!(
                "Issue 288: flex item #{i} must be an anon Block wrapper; got {:?}",
                std::mem::discriminant(arena.get(*item_id))
            );
        };
        assert!(
            dom_node.is_none(),
            "Issue 288: anon wrapper must have dom_node = None; item #{i}"
        );
        assert_eq!(
            inner.len(),
            1,
            "Issue 288: anon wrapper should hold exactly one inline element; item #{i}"
        );
        assert!(
            matches!(arena.get(inner[0]), TreeBox::Inline { .. }),
            "Issue 288: anon wrapper's child must be Box::Inline; item #{i}"
        );
    }

    // Layout-level pin: under `justify-content: space-between` with
    // three auto-sized items in a 300-pt container, the items end up
    // at distinct x coordinates spanning the container.
    let provider = BundledFontProvider::new();
    let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
    let tree = layout_with_inline_measure(&arena, 500.0, &mut measurer);

    let rects: Vec<_> = children.iter().map(|c| tree.boxes[c]).collect();

    // Distinct x coordinates — three flex items must sit at three
    // distinct positions along the row.
    assert!(
        rects[0].x < rects[1].x,
        "Issue 288: item 0 must precede item 1 on the row; got x0={} x1={}",
        rects[0].x,
        rects[1].x
    );
    assert!(
        rects[1].x < rects[2].x,
        "Issue 288: item 1 must precede item 2 on the row; got x1={} x2={}",
        rects[1].x,
        rects[2].x
    );

    // `justify-content: space-between` anchors the first item at the
    // row's left edge (x = 0 relative to the container) and the last
    // at the right edge (x + w ≈ container width). The row itself sits
    // at x = 0 of its parent (the synthetic root); the container is
    // 300 pt wide via the `width` declaration on `#row`.
    let row_rect = tree.boxes[&flex_id];
    assert!(
        (row_rect.w - 300.0).abs() < 1e-2,
        "Issue 288: #row must resolve to its declared width: 300 pt; got {}",
        row_rect.w
    );
    assert!(
        (rects[0].x - row_rect.x).abs() < 1.0,
        "Issue 288: first flex item must anchor at the row's left edge under space-between; got item.x={} row.x={}",
        rects[0].x,
        row_rect.x
    );
    let last = rects.last().expect("three items");
    assert!(
        (last.x + last.w - (row_rect.x + row_rect.w)).abs() < 1.0,
        "Issue 288: last flex item must anchor at the row's right edge under space-between; got item.x+w={} row.x+w={}",
        last.x + last.w,
        row_rect.x + row_rect.w
    );
}

/// Issue 288 — text + element + text shape produces three flex items
/// per CSS Flexbox 1 §4. The element child breaks the contiguous text
/// run; each text run on either side of the element collapses into its
/// own anon-block flex item.
///
/// This is the layout-surface counterpart to the box-tree-shape unit
/// test `flex_with_text_and_element_children_anon_wraps_correctly` —
/// it pins that the three items not only exist in the box tree but
/// also lay out side-by-side at distinct x coordinates under default
/// `justify-content: flex-start`.
#[test]
fn flex_with_interleaved_text_and_element_lays_out_three_items() {
    let css = "#row { display: flex; width: 400pt; }";
    let html = r#"<div id="row">first<span>middle</span>last</div>"#;
    let (doc, arena) = build_for(html, css);
    let flex_id = find_flex_by_id(&arena, &doc, "row");
    let TreeBox::Flex { children, .. } = arena.get(flex_id) else {
        panic!("expected Box::Flex");
    };
    assert_eq!(
        children.len(),
        3,
        "Issue 288: text + span + text must produce 3 flex items; got {}",
        children.len()
    );

    let provider = BundledFontProvider::new();
    let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
    let tree = layout_with_inline_measure(&arena, 500.0, &mut measurer);

    let rects: Vec<_> = children.iter().map(|c| tree.boxes[c]).collect();
    // All three items must sit on the same y (single-line flex row)…
    assert!(
        (rects[0].y - rects[1].y).abs() < 1.0,
        "Issue 288: items 0/1 must share y on a single flex line; got y0={} y1={}",
        rects[0].y,
        rects[1].y
    );
    assert!(
        (rects[1].y - rects[2].y).abs() < 1.0,
        "Issue 288: items 1/2 must share y on a single flex line; got y1={} y2={}",
        rects[1].y,
        rects[2].y
    );
    // …and have distinct, increasing x coordinates.
    assert!(
        rects[0].x < rects[1].x,
        "Issue 288: leading text item must precede the span; got x0={} x1={}",
        rects[0].x,
        rects[1].x
    );
    assert!(
        rects[1].x < rects[2].x,
        "Issue 288: span must precede the trailing text item; got x1={} x2={}",
        rects[1].x,
        rects[2].x
    );
}

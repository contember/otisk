//! Issue 421 — whitespace-only anonymous flex items created; Flexbox 1
//! §4 says they must not render. The phantom item consumes a
//! `justify-content: space-between` slot.
//!
//! Spec quote (CSS Flexbox 1 §4 "Flex Items"):
//!
//! > Each in-flow child of a flex container becomes a flex item, and
//! > each contiguous sequence of child text runs is wrapped in an
//! > anonymous block container flex item. **However, if the entire
//! > sequence of child text runs contains only white space (i.e.
//! > characters that can be affected by the white-space property) it
//! > is instead not rendered (just as if its text nodes were
//! > `display: none`).**
//!
//! Pre-fix, `push_anon_block_for_flex` wrapped EVERY contiguous
//! text-run sequence — so `<flex><span>A</span> <span>B</span></flex>`
//! produced THREE flex items, with the inter-span space as a phantom
//! anonymous-block item in the middle. `justify-content: space-between`
//! then distributed across 2 gaps with a zero-ish-width item between A
//! and B: A and B no longer hugged the container edges.
//!
//! Box-tree shape coverage (items (a)-(e) of the issue's test matrix)
//! lives in `crates/otisk-box-tree/src/tests.rs`
//! (`flex_inter_span_space_produces_no_phantom_item` & friends); this
//! integration test pins the layout-side surface — with the phantom
//! gone, `space-between` anchors A flush left and B flush right.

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

/// Issue 421 — the verified repro, layout surface:
///
/// ```html
/// <div id="row"><span>A</span> <span>B</span></div>
/// ```
///
/// with `#row { display: flex; justify-content: space-between;
/// width: 300pt; }`. Expected:
///
/// * exactly TWO flex items (the inter-span space sequence is not
///   rendered — no phantom middle item);
/// * under `space-between`, A anchors at the row's left edge and B at
///   the row's right edge (pinned x-positions). Pre-fix the phantom
///   third item turned space-between into 2 gaps around a zero-ish
///   middle item and B no longer reached the right edge.
#[test]
fn flex_space_between_distributes_over_real_items_only() {
    let css = r#"
        #row { display: flex; justify-content: space-between; width: 300pt; }
    "#;
    let html = r#"<div id="row"><span>A</span> <span>B</span></div>"#;
    let (doc, arena) = build_for(html, css);
    let flex_id = find_flex_by_id(&arena, &doc, "row");

    let TreeBox::Flex { children, .. } = arena.get(flex_id) else {
        panic!("expected Box::Flex for #row");
    };
    assert_eq!(
        children.len(),
        2,
        "Issue 421: <span>A</span> <span>B</span> must produce exactly 2 flex items \
         (whitespace-only sequence not rendered); got {}",
        children.len()
    );

    // Layout pass — pin the space-between x positions.
    let provider = BundledFontProvider::new();
    let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
    let tree = layout_with_inline_measure(&arena, 500.0, &mut measurer);

    let row_rect = tree.boxes[&flex_id];
    assert!(
        (row_rect.w - 300.0).abs() < 1e-2,
        "Issue 421: #row must resolve to its declared 300 pt width; got {}",
        row_rect.w
    );

    let rects: Vec<_> = children.iter().map(|c| tree.boxes[c]).collect();
    // A flush left.
    assert!(
        (rects[0].x - row_rect.x).abs() < 1.0,
        "Issue 421: first item must anchor at the row's left edge under space-between; \
         got item.x={} row.x={}",
        rects[0].x,
        row_rect.x
    );
    // B flush right.
    assert!(
        (rects[1].x + rects[1].w - (row_rect.x + row_rect.w)).abs() < 1.0,
        "Issue 421: last item must anchor at the row's right edge under space-between; \
         got item.x+w={} row.x+w={}",
        rects[1].x + rects[1].w,
        row_rect.x + row_rect.w
    );
    // And the gap between them is the full leftover width — a single
    // space-between slot, not two slots around a phantom middle item.
    let gap = rects[1].x - (rects[0].x + rects[0].w);
    let leftover = row_rect.w - rects[0].w - rects[1].w;
    assert!(
        (gap - leftover).abs() < 1.0,
        "Issue 421: the single inter-item gap must absorb the full leftover width \
         (no phantom item splitting it); gap={gap} leftover={leftover}"
    );
}

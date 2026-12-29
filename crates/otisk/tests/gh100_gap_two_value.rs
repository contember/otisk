//! GH #100: the two-value `gap` shorthand was dropped.
//!
//! CSS Box Alignment 3 §8.3: `gap: <'row-gap'> <'column-gap'>?`. The
//! parser read `gap` through the one-value length grammar, so
//! `gap: 10px 6px` failed with trailing tokens and the whole declaration
//! fell away: no gap on either axis. The single-value form and both
//! longhands were fine.
//!
//! Repro from the issue: a 130px wide row container with `flex-wrap:
//! wrap; align-content: flex-start` and three 60x30 items. Two items fit
//! on row 1 (60 + 6 + 60 = 126 <= 130), the third wraps. The shorthand
//! must lay out exactly like `row-gap: 10px; column-gap: 6px`.

use otisk::box_tree::build;
use otisk::box_tree::tree::{Box as TreeBox, BoxArena, BoxId};
use otisk::dom::{parse_html, Document, NodeKind};
use otisk::layout::block::layout_with_inline_measure;
use otisk::layout::inline::{BundledFontProvider, EngineInlineMeasurer};
use otisk::style::computed::tree::{cascade_with_ua, compute_tree, ComputeOptions};
use otisk::style::css::parse::parse_stylesheet;

/// CSS px to layout pt.
const PX: f32 = 0.75;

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

/// Lay out the repro with `gap_decls` on the container and return the
/// three item positions as `(x, y)` relative to the container origin.
fn item_offsets(gap_decls: &str) -> Vec<(f32, f32)> {
    let css = format!(
        "#row {{ display: flex; flex-wrap: wrap; align-content: flex-start; \
         width: 130px; {gap_decls} }} \
         #row > div {{ width: 60px; height: 30px; flex: none; }}"
    );
    let html = r#"<div id="row"><div></div><div></div><div></div></div>"#;
    let doc = parse_html(html);
    let author = parse_stylesheet(&css);
    let matched = cascade_with_ua(&doc, &author);
    let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
    let arena = build(&doc, &styles);
    let flex_id = find_flex_by_id(&arena, &doc, "row");
    let TreeBox::Flex { children, .. } = arena.get(flex_id) else {
        panic!("expected Box::Flex for #row");
    };
    assert_eq!(children.len(), 3, "three flex items expected");

    let provider = BundledFontProvider::new();
    let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
    let tree = layout_with_inline_measure(&arena, 500.0, &mut measurer);
    let row = tree.boxes[&flex_id];
    children
        .iter()
        .map(|c| {
            let r = tree.boxes[c];
            (r.x - row.x, r.y - row.y)
        })
        .collect()
}

fn assert_close(got: f32, want: f32, what: &str) {
    assert!(
        (got - want).abs() < 0.01,
        "GH #100: {what}: got {got}, want {want}"
    );
}

#[test]
fn two_value_gap_matches_longhands() {
    let shorthand = item_offsets("gap: 10px 6px;");
    let longhands = item_offsets("row-gap: 10px; column-gap: 6px;");
    assert_eq!(
        shorthand, longhands,
        "GH #100: `gap: 10px 6px` must place items like `row-gap: 10px; column-gap: 6px`"
    );

    // Pin the geometry too, so both forms cannot be wrong together.
    assert_close(shorthand[0].0, 0.0, "1st item x");
    assert_close(shorthand[0].1, 0.0, "1st item y");
    assert_close(
        shorthand[1].0,
        (60.0 + 6.0) * PX,
        "2nd item x (column gap 6px)",
    );
    assert_close(shorthand[1].1, 0.0, "2nd item y");
    assert_close(shorthand[2].0, 0.0, "wrapped item x");
    assert_close(
        shorthand[2].1,
        (30.0 + 10.0) * PX,
        "wrapped item y (row gap 10px)",
    );
}

#[test]
fn single_value_gap_still_sets_both_axes() {
    let single = item_offsets("gap: 10px;");
    assert_close(single[1].0, (60.0 + 10.0) * PX, "2nd item x");
    assert_close(single[2].1, (30.0 + 10.0) * PX, "wrapped item y");
}

#[test]
fn three_value_gap_is_rejected() {
    // An invalid declaration drops entirely: no gap on either axis, the
    // same as writing nothing.
    assert_eq!(item_offsets("gap: 10px 6px 2px;"), item_offsets(""));
}

#[test]
fn later_longhand_overrides_one_half_of_the_shorthand() {
    let mixed = item_offsets("gap: 10px 6px; column-gap: 2px;");
    assert_close(mixed[1].0, (60.0 + 2.0) * PX, "2nd item x");
    assert_close(mixed[2].1, (30.0 + 10.0) * PX, "wrapped item y");
}

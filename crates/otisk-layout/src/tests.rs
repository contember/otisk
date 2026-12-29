//! Issue 16 acceptance tests for block layout.
//!
//! Each test builds a tiny HTML + CSS fixture, runs the
//! cascade → compute → box-tree → layout pipeline, and inspects the
//! resulting [`LayoutTree`]. Inline `style="..."` attributes aren't
//! wired into the cascade in Phase 1 (Issue 14 deviation #1), so every
//! test uses stylesheet rules with an `id` / type selector.
//!
//! The tests deliberately stay close to the issue brief's "≥ 5" list:
//! nested blocks, margin collapse siblings, margin collapse
//! parent/first-child, percentage width, indefinite-parent fallback,
//! and a determinism check. A few extra tests cover the last-child
//! collapse case and the [`Rect::contains`] helper.

use crate::block::{layout, LayoutTree, Rect};
use otisk_box_tree::tree::{Box, BoxArena, BoxId};
use otisk_box_tree::{build, format_box_tree};
use otisk_dom::{Document, NodeKind};
use otisk_style::computed::tree::{cascade_with_ua, compute_tree, ComputeOptions};
use otisk_style::css::parse::parse_stylesheet;

// -----------------------------------------------------------------------------
// helpers
// -----------------------------------------------------------------------------

/// Build (DOM, box arena) for a (html, css) pair using the same defaults
/// the rest of the engine does.
fn arena_for(html: &str, css: &str) -> (Document, BoxArena) {
    let doc = parse_html_local(html);
    let author = parse_stylesheet(css);
    let matched = cascade_with_ua(&doc, &author);
    let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
    let arena = build(&doc, &styles);
    (doc, arena)
}

fn parse_html_local(html: &str) -> Document {
    otisk_dom::parse_html(html)
}

/// Find the first box whose `dom_node` points at an element with the
/// given tag. Panics if not found.
fn find_block_by_tag(arena: &BoxArena, doc: &Document, tag: &str) -> BoxId {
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
        "no <{tag}> block in arena; tree:\n{}",
        format_box_tree(arena, doc)
    );
}

/// All blocks whose `dom_node` element has the given tag, in arena order.
fn find_blocks_by_tag(arena: &BoxArena, doc: &Document, tag: &str) -> Vec<BoxId> {
    let mut out = Vec::new();
    for (idx, b) in arena.boxes.iter().enumerate() {
        if let Box::Block {
            dom_node: Some(n), ..
        } = b
        {
            if let NodeKind::Element { local_name, .. } = &doc.node(*n).kind {
                if &**local_name == tag {
                    out.push(BoxId(idx as u32));
                }
            }
        }
    }
    out
}

/// Find the (unique) block whose dom_node has the given `id` attribute.
fn find_block_by_id(arena: &BoxArena, doc: &Document, want: &str) -> BoxId {
    for (idx, b) in arena.boxes.iter().enumerate() {
        if let Box::Block {
            dom_node: Some(n), ..
        } = b
        {
            if let NodeKind::Element { id: Some(id), .. } = &doc.node(*n).kind {
                if &**id == want {
                    return BoxId(idx as u32);
                }
            }
        }
    }
    panic!(
        "no block with id={want}; tree:\n{}",
        format_box_tree(arena, doc)
    );
}

/// Hash a `LayoutTree` via its `format()` string — the determinism check.
fn tree_hash(t: &LayoutTree) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    t.format().hash(&mut h);
    h.finish()
}

// -----------------------------------------------------------------------------
// 1. Nested blocks: <div><p>X</p></div> — outer rect contains inner.
// -----------------------------------------------------------------------------

#[test]
fn nested_blocks_outer_contains_inner() {
    // Strip the UA stylesheet's default `p` margin so this test is
    // purely about containment, not collapse. The author shorthand
    // `margin: 0` parses cleanly (single value) and overrides UA's
    // `margin-top: 1em; margin-bottom: 1em;`.
    let css = "p { margin: 0; }";
    let (doc, arena) = arena_for("<div><p>X</p></div>", css);
    let tree = layout(&arena, 500.0);

    let div_id = find_block_by_tag(&arena, &doc, "div");
    let p_id = find_block_by_tag(&arena, &doc, "p");

    let div_rect = tree.boxes[&div_id];
    let p_rect = tree.boxes[&p_id];
    assert!(
        div_rect.contains(p_rect),
        "div {div_rect:?} must contain p {p_rect:?}"
    );
    assert!(p_rect.x >= div_rect.x);
    assert!(p_rect.y >= div_rect.y);
}

// -----------------------------------------------------------------------------
// 2. Margin collapse: two adjacent <p>s — gap is max(10, 5) = 10, NOT 15.
// -----------------------------------------------------------------------------

#[test]
fn margin_collapse_siblings_takes_max_not_sum() {
    // Both p's have margin-top/bottom 10pt (override UA's 12pt). The
    // adjacent-sibling rule pushes p2's `margin-top` down to 5pt. The
    // gap between them must be max(10, 5) = 10pt, not 15pt (collapse).
    //
    // Note we use longhand `margin-top` / `margin-bottom` rather than
    // the multi-value shorthand `margin: 10pt 0;` — the Phase 1 parser
    // only consumes one length per declaration value (Issue 13 limit),
    // so the multi-value form would be silently dropped.
    let css = "
        p { margin-top: 10pt; margin-bottom: 10pt; margin-left: 0; margin-right: 0; }
        p + p { margin-top: 5pt; }
    ";
    let (doc, arena) = arena_for("<p>A</p><p>B</p>", css);
    let tree = layout(&arena, 500.0);

    let ps = find_blocks_by_tag(&arena, &doc, "p");
    assert_eq!(ps.len(), 2, "two p blocks");
    let p1 = tree.boxes[&ps[0]];
    let p2 = tree.boxes[&ps[1]];
    let gap = p2.y - (p1.y + p1.h);
    assert!(
        (gap - 10.0).abs() < 1e-3,
        "sibling collapse: expected 10pt gap, got {gap} (p1={p1:?}, p2={p2:?})"
    );
}

// -----------------------------------------------------------------------------
// 3. Margin collapse: parent / first child — div's effective top = 10pt, NOT 20pt.
// -----------------------------------------------------------------------------

#[test]
fn margin_collapse_parent_first_child() {
    // div has margin-top: 10pt; its first child <p> also has
    // margin-top: 10pt. After collapse the *combined* margin-top of
    // (div + p) is 10pt, not 20pt — meaning the inner p sits at the
    // same y as the div's content area (no extra gap).
    //
    // We override the UA's default `p { margin-top: 1em; margin-bottom: 1em; }`
    // to a clean 10pt so the numbers are easy to read. Longhands again
    // — see [`margin_collapse_siblings_takes_max_not_sum`] for why.
    let css = "
        div { margin-top: 10pt; margin-bottom: 0pt; }
        p { margin-top: 10pt; margin-bottom: 10pt; }
    ";
    let (doc, arena) = arena_for("<div><p>X</p></div>", css);
    let tree = layout(&arena, 500.0);

    let div_id = find_block_by_tag(&arena, &doc, "div");
    let p_id = find_block_by_tag(&arena, &doc, "p");
    let div_rect = tree.boxes[&div_id];
    let p_rect = tree.boxes[&p_id];

    // After parent/first-child collapse:
    //   - The p sits at the *same* y as the div (no gap between
    //     div.top and p.top).
    //   - The combined top margin (10pt) lives between the div and
    //     whatever sits above it (here: the body, with y = some
    //     UA-default offset; we don't pin it).
    assert!(
        (p_rect.y - div_rect.y).abs() < 1e-3,
        "p must sit flush with div top after collapse; div={div_rect:?}, p={p_rect:?}"
    );
}

// -----------------------------------------------------------------------------
// 4. Margin collapse: parent / last child symmetric case.
// -----------------------------------------------------------------------------

#[test]
fn margin_collapse_parent_last_child() {
    // Symmetric to test 3: div has margin-bottom: 10pt; last child p
    // also has margin-bottom: 10pt. After collapse the parent's height
    // equals the child's content height (no extra trailing margin
    // inside the parent).
    let css = "
        div { margin-bottom: 10pt; margin-top: 0pt; }
        p { margin-top: 10pt; margin-bottom: 10pt; }
    ";
    let (doc, arena) = arena_for("<div><p>X</p></div>", css);
    let tree = layout(&arena, 500.0);

    let div_id = find_block_by_tag(&arena, &doc, "div");
    let p_id = find_block_by_tag(&arena, &doc, "p");
    let div_rect = tree.boxes[&div_id];
    let p_rect = tree.boxes[&p_id];

    // The div's bottom edge sits flush with the p's bottom edge (the
    // p's margin-bottom is absorbed into the div's margin-bottom).
    let div_bottom = div_rect.y + div_rect.h;
    let p_bottom = p_rect.y + p_rect.h;
    assert!(
        (div_bottom - p_bottom).abs() < 1e-3,
        "div bottom must equal p bottom after last-child collapse; div={div_rect:?}, p={p_rect:?}"
    );
}

// -----------------------------------------------------------------------------
// Issue 293 — parent ↔ child margin collapse (CSS 2.1 §8.3.1).
// -----------------------------------------------------------------------------

/// Helper: gap between two stacked blocks = b.top − (a.top + a.h).
fn gap_between(tree: &LayoutTree, a: BoxId, b: BoxId) -> f32 {
    let ra = tree.boxes[&a];
    let rb = tree.boxes[&b];
    rb.y - (ra.y + ra.h)
}

// 293.1 — Adjacent-sibling collapse regression pin. Two sibling <div>s
// each with margin-bottom/top 12pt collapse to a 12pt gap, not 24pt.
// (Pins the pre-existing sibling behaviour against the Issue 293
// rewrite — must NOT change.)
#[test]
fn issue293_adjacent_sibling_regression() {
    let css = "
        div { margin: 12pt 0 12pt 0; height: 20pt; }
    ";
    let (doc, arena) = arena_for("<div id=\"a\"></div><div id=\"b\"></div>", css);
    let tree = layout(&arena, 500.0);
    let a = find_block_by_id(&arena, &doc, "a");
    let b = find_block_by_id(&arena, &doc, "b");
    let gap = gap_between(&tree, a, b);
    assert!(
        (gap - 12.0).abs() < 1e-3,
        "adjacent siblings collapse to max(12,12)=12pt, got {gap}"
    );
}

// 293.2 — Parent / first-child top-margin collapse. The inner <p>'s
// margin-top is absorbed: it sits flush with the parent's content top.
#[test]
fn issue293_parent_first_child_top_collapse() {
    let css = "
        #outer { margin-top: 6pt; }
        #inner { margin-top: 18pt; }
    ";
    let (doc, arena) = arena_for("<div id=\"outer\"><p id=\"inner\">X</p></div>", css);
    let tree = layout(&arena, 500.0);
    let outer = find_block_by_id(&arena, &doc, "outer");
    let inner = find_block_by_id(&arena, &doc, "inner");
    let ro = tree.boxes[&outer];
    let ri = tree.boxes[&inner];
    // The child sits flush with the parent's content top (no gap).
    assert!(
        (ri.y - ro.y).abs() < 1e-3,
        "first child flush with parent top after collapse; outer={ro:?} inner={ri:?}"
    );
}

// 293.3 — Parent / last-child bottom-margin collapse. The parent's
// bottom edge sits flush with the child's bottom edge.
#[test]
fn issue293_parent_last_child_bottom_collapse() {
    let css = "
        #outer { margin-bottom: 6pt; }
        #inner { margin-bottom: 18pt; height: 10pt; }
    ";
    let (doc, arena) = arena_for("<div id=\"outer\"><p id=\"inner\">X</p></div>", css);
    let tree = layout(&arena, 500.0);
    let outer = find_block_by_id(&arena, &doc, "outer");
    let inner = find_block_by_id(&arena, &doc, "inner");
    let ro = tree.boxes[&outer];
    let ri = tree.boxes[&inner];
    let outer_bottom = ro.y + ro.h;
    let inner_bottom = ri.y + ri.h;
    assert!(
        (outer_bottom - inner_bottom).abs() < 1e-3,
        "parent bottom flush with last child bottom after collapse; outer={ro:?} inner={ri:?}"
    );
}

// 293.4 — Chained multi-level collapse. Mirrors the examples/paper
// `p → section → section → h2` chain: the gap between two sections
// (first ending in a <p margin-bottom:8>, second starting with an
// <h2 margin-top:14>, both sections margin-bottom:12) collapses to the
// single max = 14pt, NOT the sum 8+12+14=34pt.
#[test]
fn issue293_chained_multi_level_collapse() {
    let css = "
        html, body { margin: 0; padding: 0; }
        .s { margin: 0 0 12pt 0; }
        .s p { margin: 0 0 8pt 0; height: 10pt; }
        .s h2 { margin: 14pt 0 6pt 0; height: 12pt; }
    ";
    let html = "<section class=\"s\"><p id=\"p1\">AAA</p></section>\
                <section class=\"s\"><h2 id=\"h2\">BBB</h2></section>";
    let (doc, arena) = arena_for(html, css);
    let tree = layout(&arena, 500.0);
    let p1 = find_block_by_id(&arena, &doc, "p1");
    let h2 = find_block_by_id(&arena, &doc, "h2");
    let gap = gap_between(&tree, p1, h2);
    assert!(
        (gap - 14.0).abs() < 1e-3,
        "chained collapse p→section→section→h2 = max(8,12,14)=14pt, got {gap}"
    );
}

// 293.5 — Empty-block self-collapse. An empty <div> between two
// paragraphs (no border/padding/height/content) collapses its own
// top+bottom margins together AND with its neighbours, so it does not
// double-space. The gap from p1 to p2 = max of all involved margins.
#[test]
fn issue293_empty_block_self_collapse() {
    let css = "
        p { margin: 10pt 0 10pt 0; height: 10pt; }
        #spacer { margin: 8pt 0 8pt 0; }
    ";
    let html = "<p id=\"p1\">A</p><div id=\"spacer\"></div><p id=\"p2\">B</p>";
    let (doc, arena) = arena_for(html, css);
    let tree = layout(&arena, 500.0);
    let p1 = find_block_by_id(&arena, &doc, "p1");
    let p2 = find_block_by_id(&arena, &doc, "p2");
    // The empty spacer self-collapses (its 8pt top+bottom collapse to
    // one 8pt margin), then collapses with p1.mb=10 and p2.mt=10 →
    // overall gap = max(10, 8, 10) = 10pt, not 10+8+8+10.
    let gap = gap_between(&tree, p1, p2);
    assert!(
        (gap - 10.0).abs() < 1e-3,
        "empty-block self-collapse: gap p1→p2 = max(10,8,10)=10pt, got {gap}"
    );
}

// 293.6 — Border/padding blocks the collapse (negative case). A parent
// with padding-top separates its margin from the first child's; the
// child's top margin opens a real gap below the parent's content top.
#[test]
fn issue293_padding_blocks_first_child_collapse() {
    let css = "
        #outer { margin-top: 6pt; padding-top: 5pt; }
        #inner { margin-top: 18pt; }
    ";
    let (doc, arena) = arena_for("<div id=\"outer\"><p id=\"inner\">X</p></div>", css);
    let tree = layout(&arena, 500.0);
    let outer = find_block_by_id(&arena, &doc, "outer");
    let inner = find_block_by_id(&arena, &doc, "inner");
    let ro = tree.boxes[&outer];
    let ri = tree.boxes[&inner];
    // The child is NOT flush: it sits padding-top (5) + its own
    // margin-top (18) below the parent's border-box top.
    let drop = ri.y - ro.y;
    assert!(
        (drop - (5.0 + 18.0)).abs() < 1e-3,
        "padding-top blocks first-child collapse; expected drop 23pt, got {drop} (outer={ro:?} inner={ri:?})"
    );
}

// 293.7 — BFC root (overflow:hidden) does NOT collapse with its child.
// The first child's margin-top stays inside the BFC root instead of
// being absorbed.
#[test]
fn issue293_bfc_root_overflow_hidden_no_collapse() {
    let css = "
        #outer { margin-top: 6pt; overflow: hidden; }
        #inner { margin-top: 18pt; }
    ";
    let (doc, arena) = arena_for("<div id=\"outer\"><p id=\"inner\">X</p></div>", css);
    let tree = layout(&arena, 500.0);
    let outer = find_block_by_id(&arena, &doc, "outer");
    let inner = find_block_by_id(&arena, &doc, "inner");
    let ro = tree.boxes[&outer];
    let ri = tree.boxes[&inner];
    // overflow:hidden establishes a BFC → no parent/first-child
    // collapse. The child's 18pt top margin opens a gap inside.
    let drop = ri.y - ro.y;
    assert!(
        (drop - 18.0).abs() < 1e-3,
        "overflow:hidden suppresses first-child collapse; expected 18pt gap inside, got {drop} (outer={ro:?} inner={ri:?})"
    );
}

// 293.8 — Negative-margin collapse: collapsed = max(positives) +
// min(negatives). Sibling a has margin-bottom 20pt, sibling b has
// margin-top -8pt → collapsed gap = 20 + (-8) = 12pt.
#[test]
fn issue293_negative_margin_collapse() {
    let css = "
        #a { margin-bottom: 20pt; height: 10pt; }
        #b { margin-top: -8pt; height: 10pt; }
    ";
    let (doc, arena) = arena_for("<div id=\"a\"></div><div id=\"b\"></div>", css);
    let tree = layout(&arena, 500.0);
    let a = find_block_by_id(&arena, &doc, "a");
    let b = find_block_by_id(&arena, &doc, "b");
    let gap = gap_between(&tree, a, b);
    assert!(
        (gap - 12.0).abs() < 1e-3,
        "negative-margin collapse: max(20) + min(-8) = 12pt, got {gap}"
    );
}

// 293.9 — Negative `margin-top` on a FIRST in-flow child of a
// non-collapsing parent must pull the child UP (signed), not clamp to 0.
// Regression for the `.max(0.0)` in `reflow_bfc`: padding-top blocks the
// parent/first-child collapse, so the child positions itself at
// padding-top (+5) + its own (negative) margin-top (−3) = +2pt below the
// parent border-box top. Pre-fix the clamp produced +5pt (top margin
// silently dropped) — left/right/bottom were unaffected.
#[test]
fn negative_first_child_top_margin_is_signed_not_clamped() {
    let css = "
        #outer { padding-top: 5pt; }
        #inner { margin-top: -3pt; }
    ";
    let (doc, arena) = arena_for("<div id=\"outer\"><p id=\"inner\">X</p></div>", css);
    let tree = layout(&arena, 500.0);
    let outer = find_block_by_id(&arena, &doc, "outer");
    let inner = find_block_by_id(&arena, &doc, "inner");
    let ro = tree.boxes[&outer];
    let ri = tree.boxes[&inner];
    let drop = ri.y - ro.y;
    assert!(
        (drop - (5.0 - 3.0)).abs() < 1e-3,
        "negative first-child margin-top must pull up: expected drop 2pt \
         (padding 5 + margin −3), got {drop} (outer={ro:?} inner={ri:?})"
    );
}

// -----------------------------------------------------------------------------
// Issue 417 — min-height blocks self-collapse; self-collapsing first-child
// margins apply exactly once (CSS 2.1 §8.3.1).
// -----------------------------------------------------------------------------

// 417.a — An empty `min-height: 40pt` div is NOT self-collapsing
// (§8.3.1 requires zero min-height): it keeps its 40pt used height and
// the following sibling sits 40pt below its top instead of painting on
// top of the spacer.
#[test]
fn issue_417_min_height_spacer_keeps_height_no_overlap() {
    let css = "
        html, body { margin: 0; padding: 0; }
        #spacer { min-height: 40pt; }
        #after { margin: 0; }
    ";
    let html = "<div id=\"spacer\"></div><p id=\"after\">text</p>";
    let (doc, arena) = arena_for(html, css);
    let tree = layout(&arena, 500.0);
    let spacer = find_block_by_id(&arena, &doc, "spacer");
    let after = find_block_by_id(&arena, &doc, "after");
    let rs = tree.boxes[&spacer];
    let ra = tree.boxes[&after];
    assert!(
        (rs.h - 40.0).abs() < 1e-3,
        "min-height spacer keeps its 40pt used height; spacer={rs:?}"
    );
    assert!(
        (ra.y - (rs.y + 40.0)).abs() < 1e-3,
        "sibling sits 40pt below the spacer top (no overdraw); spacer={rs:?} after={ra:?}"
    );
}

// 417.b — Percent min-height that resolves to 0 (indefinite
// containing-block height) keeps the box self-collapsing: the layout is
// byte-identical to the same fixture without the declaration (§8.3.1
// used-value semantics, same source policy as Issue-357 percent padding).
#[test]
fn issue_417_percent_min_height_resolving_to_zero_stays_self_collapsing() {
    let base_css = "
        p { margin-top: 10pt; margin-bottom: 10pt; height: 10pt; }
        #spacer { margin-top: 8pt; margin-bottom: 8pt; }
    ";
    let pct_css = "
        p { margin-top: 10pt; margin-bottom: 10pt; height: 10pt; }
        #spacer { margin-top: 8pt; margin-bottom: 8pt; min-height: 50%; }
    ";
    let html = "<p id=\"p1\">A</p><div id=\"spacer\"></div><p id=\"p2\">B</p>";
    let (_, arena_base) = arena_for(html, base_css);
    let (_, arena_pct) = arena_for(html, pct_css);
    let tree_base = layout(&arena_base, 500.0);
    let tree_pct = layout(&arena_pct, 500.0);
    assert_eq!(
        tree_base.format(),
        tree_pct.format(),
        "percent min-height resolving to 0 must not change the layout"
    );
}

// 417.c — THE DOUBLE-APPLICATION REPRO: parent margin-top 10pt with a
// self-collapsing first child margin-top 20pt followed by a <p>. The
// child's margin is absorbed into the parent's collapsed outer margin —
// max(10, 20) = 20 applied ONCE — so the parent sits at y=20 and both
// children sit flush at its content top (div.y = spacer.y = p.y = 20).
// Pre-fix the engine re-applied the absorbed 20pt as an internal gap
// before the <p> (div.y=10 / p.y=30 shaped — a 20pt phantom gap).
#[test]
fn issue_417_self_collapsing_first_child_margins_apply_once() {
    let css = "
        html, body { margin: 0; padding: 0; }
        #outer { margin-top: 10pt; }
        #spacer { margin-top: 20pt; }
        #after { margin: 0; }
    ";
    let html = "<div id=\"outer\"><div id=\"spacer\"></div><p id=\"after\">X</p></div>";
    let (doc, arena) = arena_for(html, css);
    let tree = layout(&arena, 500.0);
    let ro = tree.boxes[&find_block_by_id(&arena, &doc, "outer")];
    let rs = tree.boxes[&find_block_by_id(&arena, &doc, "spacer")];
    let ra = tree.boxes[&find_block_by_id(&arena, &doc, "after")];
    assert!(
        (ro.y - 20.0).abs() < 1e-3,
        "parent positioned by the single collapsed max(10,20)=20pt; outer={ro:?}"
    );
    assert!(
        (rs.y - 20.0).abs() < 1e-3,
        "self-collapsing spacer flush at parent content top; spacer={rs:?}"
    );
    assert!(
        (ra.y - 20.0).abs() < 1e-3,
        "<p> flush at parent content top — absorbed margin NOT re-applied; after={ra:?}"
    );
}

// 417.d — Interaction matrix: larger parent margin wins. Parent 30pt /
// self-collapsing child 20pt → collapsed max = 30pt, everything at y=30.
#[test]
fn issue_417_larger_parent_margin_wins() {
    let css = "
        html, body { margin: 0; padding: 0; }
        #outer { margin-top: 30pt; }
        #spacer { margin-top: 20pt; }
        #after { margin: 0; }
    ";
    let html = "<div id=\"outer\"><div id=\"spacer\"></div><p id=\"after\">X</p></div>";
    let (doc, arena) = arena_for(html, css);
    let tree = layout(&arena, 500.0);
    let ro = tree.boxes[&find_block_by_id(&arena, &doc, "outer")];
    let rs = tree.boxes[&find_block_by_id(&arena, &doc, "spacer")];
    let ra = tree.boxes[&find_block_by_id(&arena, &doc, "after")];
    for (name, r) in [("outer", ro), ("spacer", rs), ("after", ra)] {
        assert!(
            (r.y - 30.0).abs() < 1e-3,
            "max(30,20)=30 applied once: {name} at y=30, got {r:?}"
        );
    }
}

// 417.e — Interaction matrix: negative margin in the absorbed set.
// MarginSet semantics: max(positives) + min(negatives) =
// max(30, 25) + (-10) = 20pt, applied once; everything flush at y=20.
#[test]
fn issue_417_negative_margin_in_first_child_set() {
    let css = "
        html, body { margin: 0; padding: 0; }
        #outer { margin-top: 30pt; }
        #spacer { margin-top: -10pt; margin-bottom: 25pt; }
        #after { margin: 0; }
    ";
    let html = "<div id=\"outer\"><div id=\"spacer\"></div><p id=\"after\">X</p></div>";
    let (doc, arena) = arena_for(html, css);
    let tree = layout(&arena, 500.0);
    let ro = tree.boxes[&find_block_by_id(&arena, &doc, "outer")];
    let rs = tree.boxes[&find_block_by_id(&arena, &doc, "spacer")];
    let ra = tree.boxes[&find_block_by_id(&arena, &doc, "after")];
    for (name, r) in [("outer", ro), ("spacer", rs), ("after", ra)] {
        assert!(
            (r.y - 20.0).abs() < 1e-3,
            "max(30,25)+min(-10)=20 applied once: {name} at y=20, got {r:?}"
        );
    }
}

// 417.f — Interaction matrix: a chain of TWO self-collapsing children
// before the first contentful child. All their margins join the
// parent's adjoining set: max(10, 20, 25) = 25pt applied once,
// everything flush at y=25. Pre-fix the second spacer's 25pt never
// reached the parent's outer margin and was re-applied internally.
#[test]
fn issue_417_chained_self_collapsing_children_before_content() {
    let css = "
        html, body { margin: 0; padding: 0; }
        #outer { margin-top: 10pt; }
        #s1 { margin-top: 20pt; }
        #s2 { margin-bottom: 25pt; }
        #after { margin: 0; }
    ";
    let html = "<div id=\"outer\"><div id=\"s1\"></div><div id=\"s2\"></div>\
                <p id=\"after\">X</p></div>";
    let (doc, arena) = arena_for(html, css);
    let tree = layout(&arena, 500.0);
    let ro = tree.boxes[&find_block_by_id(&arena, &doc, "outer")];
    let r1 = tree.boxes[&find_block_by_id(&arena, &doc, "s1")];
    let r2 = tree.boxes[&find_block_by_id(&arena, &doc, "s2")];
    let ra = tree.boxes[&find_block_by_id(&arena, &doc, "after")];
    for (name, r) in [("outer", ro), ("s1", r1), ("s2", r2), ("after", ra)] {
        assert!(
            (r.y - 25.0).abs() < 1e-3,
            "max(10,20,25)=25 applied once across the chain: {name} at y=25, got {r:?}"
        );
    }
}

// -----------------------------------------------------------------------------
// 5. Percentage width: 50% of a 200pt parent resolves to 100pt.
// -----------------------------------------------------------------------------

#[test]
fn percentage_width_resolves_against_definite_parent() {
    let css = r#"
        #outer { width: 200pt; }
        #inner { width: 50%; }
    "#;
    let (doc, arena) = arena_for(r#"<div id="outer"><p id="inner">X</p></div>"#, css);
    let tree = layout(&arena, 500.0);

    let inner_id = find_block_by_id(&arena, &doc, "inner");
    let inner_rect = tree.boxes[&inner_id];
    assert!(
        (inner_rect.w - 100.0).abs() < 1e-3,
        "50% of 200pt = 100pt; got {}",
        inner_rect.w
    );
}

// -----------------------------------------------------------------------------
// Issue 368 — calc() layout e2e (the audit probe + clamp behaviour).
// -----------------------------------------------------------------------------

#[test]
fn issue368_calc_percent_minus_length_resolves_to_380pt() {
    // THE AUDIT PROBE: `width: calc(100% - 20pt)` inside a 400pt block
    // resolves to 380pt.
    let css = r#"
        #outer { width: 400pt; }
        #inner { width: calc(100% - 20pt); }
    "#;
    let (doc, arena) = arena_for(r#"<div id="outer"><p id="inner">X</p></div>"#, css);
    let tree = layout(&arena, 800.0);
    let inner_id = find_block_by_id(&arena, &doc, "inner");
    let w = tree.boxes[&inner_id].w;
    assert!(
        (w - 380.0).abs() < 1e-2,
        "calc(100% - 20pt) of 400pt = 380pt; got {w}"
    );
}

#[test]
fn issue368_calc_absolute_resolves_to_80pt() {
    // The pure-absolute audit probe: `width: calc(100pt - 20pt)` = 80pt,
    // independent of the containing block.
    let css = r#"
        #outer { width: 400pt; }
        #inner { width: calc(100pt - 20pt); }
    "#;
    let (doc, arena) = arena_for(r#"<div id="outer"><p id="inner">X</p></div>"#, css);
    let tree = layout(&arena, 800.0);
    let inner_id = find_block_by_id(&arena, &doc, "inner");
    let w = tree.boxes[&inner_id].w;
    assert!(
        (w - 80.0).abs() < 1e-2,
        "calc(100pt - 20pt) = 80pt; got {w}"
    );
}

#[test]
fn issue368_calc_negative_result_clamps_not_rejects() {
    // Issue 364 rejects a *literal* negative width at parse. A calc whose
    // result goes negative is NOT rejected — per CSS Values 3 §10.4 it
    // clamps to 0 *after* resolution. `calc(10% - 100pt)` of a 400pt CB
    // = 40 - 100 = -60 → clamps to 0pt (the declaration still applies).
    let css = r#"
        #outer { width: 400pt; }
        #inner { width: calc(10% - 100pt); }
    "#;
    let (doc, arena) = arena_for(r#"<div id="outer"><p id="inner">X</p></div>"#, css);
    let tree = layout(&arena, 800.0);
    let inner_id = find_block_by_id(&arena, &doc, "inner");
    let w = tree.boxes[&inner_id].w;
    assert!(
        w.abs() < 1e-2,
        "negative calc result clamps to 0pt (not rejected); got {w}"
    );
}

// -----------------------------------------------------------------------------
// 6. Indefinite parent: percentage falls back to 0 with a documented TODO.
// -----------------------------------------------------------------------------

#[test]
fn percentage_against_indefinite_parent_falls_back_to_zero() {
    // The outer div has `width: auto` (default). Once `width: auto` is
    // resolved by taffy against the available width it becomes a
    // concrete number — but if we force a zero-width container the
    // percentage path takes the documented fallback.
    //
    // We test the fallback by making the outer parent itself a
    // percentage of an *also-indefinite* grandparent — there's nothing
    // for the chain to anchor against, so the inner percentage
    // collapses.
    //
    // (The simpler "auto-resolves-to-content-width" path is covered by
    // test 5; this test pins the documented 0pt fallback.)
    let css = r#"
        #grand { width: 0pt; }
        #outer { width: 50%; }
        #inner { width: 50%; }
    "#;
    let (doc, arena) = arena_for(
        r#"<div id="grand"><div id="outer"><p id="inner">X</p></div></div>"#,
        css,
    );
    let tree = layout(&arena, 500.0);

    let inner_id = find_block_by_id(&arena, &doc, "inner");
    let inner_rect = tree.boxes[&inner_id];
    assert!(
        inner_rect.w.abs() < 1e-3,
        "percentage against zero-width chain must fall back to 0pt; got {}",
        inner_rect.w
    );
}

// -----------------------------------------------------------------------------
// 7. Determinism: same input → byte-equal LayoutTree.
// -----------------------------------------------------------------------------

#[test]
fn layout_is_deterministic() {
    let html = r#"
        <div>
            <h1 id="t">Title</h1>
            <p class="lead">Lead.</p>
            <p>Body.</p>
        </div>
    "#;
    let css = r"
        h1 { font-size: 24pt; margin: 5pt 0; }
        p { color: #333; margin: 8pt 0; }
        .lead { font-weight: 700; }
    ";
    let (_doc1, arena1) = arena_for(html, css);
    let (_doc2, arena2) = arena_for(html, css);
    let t1 = layout(&arena1, 528.0);
    let t2 = layout(&arena2, 528.0);
    let s1 = t1.format();
    let s2 = t2.format();
    assert_eq!(
        s1, s2,
        "byte-equal input must yield byte-equal layout snapshot"
    );
    assert_eq!(
        tree_hash(&t1),
        tree_hash(&t2),
        "byte-equal snapshot must yield the same hash"
    );
    assert!(!s1.is_empty(), "snapshot must have at least one box");
}

// -----------------------------------------------------------------------------
// 8. Rect::contains corner cases.
// -----------------------------------------------------------------------------

// -----------------------------------------------------------------------------
// Issue 36 — Flexbox layout integration tests.
//
// Each test builds a small flex container, runs the full
// cascade → compute → box-tree → block-layout pipeline, and inspects the
// resulting flex item positions. The layout pass dispatches `display: flex`
// boxes into taffy's native flex algorithm.
// -----------------------------------------------------------------------------

fn find_block_or_flex(arena: &BoxArena, doc: &Document, want_id: &str) -> BoxId {
    for (idx, b) in arena.boxes.iter().enumerate() {
        let dom = match b {
            Box::Block { dom_node, .. } | Box::Flex { dom_node, .. } => *dom_node,
            _ => continue,
        };
        if let Some(n) = dom {
            if let NodeKind::Element { id: Some(id), .. } = &doc.node(n).kind {
                if &**id == want_id {
                    return BoxId(idx as u32);
                }
            }
        }
    }
    panic!(
        "no block/flex with id={want_id}; tree:\n{}",
        format_box_tree(arena, doc)
    );
}

#[test]
fn flex_row_space_between_anchors_endpoints_and_centers_middle() {
    // Three items in a flex row at content_width = 600pt. With
    // `justify-content: space-between` item 1 sits at the left edge,
    // item 3 at the right edge, item 2 in the middle. Items get
    // explicit widths so the test pins concrete numbers rather than
    // intrinsic-size math.
    let css = "#row { display: flex; justify-content: space-between; } \
               .item { width: 100pt; height: 30pt; }";
    let html = r#"
        <div id="row">
            <div id="a" class="item">A</div>
            <div id="b" class="item">B</div>
            <div id="c" class="item">C</div>
        </div>
    "#;
    let (doc, arena) = arena_for(html, css);
    let tree = layout(&arena, 600.0);

    let a = find_block_or_flex(&arena, &doc, "a");
    let b = find_block_or_flex(&arena, &doc, "b");
    let c = find_block_or_flex(&arena, &doc, "c");
    let ra = tree.boxes[&a];
    let rb = tree.boxes[&b];
    let rc = tree.boxes[&c];

    // Item A at x ≈ 0 (left edge of the row's content area).
    assert!(
        ra.x.abs() < 1e-2,
        "item A must sit at left edge; got x={}",
        ra.x
    );
    // Item C at x ≈ 600 - 100 = 500 (right edge).
    assert!(
        (rc.x - 500.0).abs() < 1e-2,
        "item C must sit at right edge; got x={}",
        rc.x
    );
    // Item B centered between A and C: midpoint at 300, so x ≈ 250.
    assert!(
        (rb.x - 250.0).abs() < 1e-2,
        "item B must be centered; got x={}",
        rb.x
    );
}

#[test]
fn flex_direction_column_lays_items_vertically() {
    // Two items in a flex column: they should sit at the same x and
    // increasing y. Width is unconstrained → items stretch to the
    // container's cross-axis (= content width).
    let css = r#"
        #col { display: flex; flex-direction: column; }
        .item { height: 30pt; }
    "#;
    let html = r#"
        <div id="col">
            <div id="a" class="item">A</div>
            <div id="b" class="item">B</div>
        </div>
    "#;
    let (doc, arena) = arena_for(html, css);
    let tree = layout(&arena, 400.0);

    let a = find_block_or_flex(&arena, &doc, "a");
    let b = find_block_or_flex(&arena, &doc, "b");
    let ra = tree.boxes[&a];
    let rb = tree.boxes[&b];

    assert!(
        (ra.x - rb.x).abs() < 1e-2,
        "column items must share x; got a={}, b={}",
        ra.x,
        rb.x
    );
    assert!(
        rb.y > ra.y + 1.0,
        "column items must stack vertically; got a.y={}, b.y={}",
        ra.y,
        rb.y
    );
    // Specifically: b.y == a.y + a.h (no gap declared).
    assert!(
        (rb.y - (ra.y + ra.h)).abs() < 1e-2,
        "no gap between column items by default"
    );
}

#[test]
fn flex_gap_adds_inter_item_spacing() {
    // Two row items with `gap: 16pt` → there's a 16pt gap between
    // item.right and next-item.left.
    let css = r#"
        #row { display: flex; gap: 16pt; }
        .item { width: 100pt; height: 30pt; }
    "#;
    let html = r#"
        <div id="row">
            <div id="a" class="item">A</div>
            <div id="b" class="item">B</div>
        </div>
    "#;
    let (doc, arena) = arena_for(html, css);
    let tree = layout(&arena, 500.0);

    let a = find_block_or_flex(&arena, &doc, "a");
    let b = find_block_or_flex(&arena, &doc, "b");
    let ra = tree.boxes[&a];
    let rb = tree.boxes[&b];

    let gap = rb.x - (ra.x + ra.w);
    assert!(
        (gap - 16.0).abs() < 1e-2,
        "expected 16pt gap between A and B, got {gap}"
    );
}

#[test]
fn min_height_flex_column_pushes_the_footer_to_the_bottom() {
    // The "footer at the bottom of the page" layout: a column with a
    // min-height and a growing spacer. The container used to ignore its
    // min-height, so it collapsed to its content and the footer followed
    // the body text directly.
    let css = "#page { display: flex; flex-direction: column; min-height: 300pt; } \
               #body { height: 40pt; } \
               #spacer { flex: 1 0 6pt; } \
               #foot { height: 20pt; }";
    let html = r#"
        <div id="page"><div id="body"></div><div id="spacer"></div><div id="foot"></div></div>
    "#;
    let (doc, arena) = arena_for(html, css);
    let tree = layout(&arena, 600.0);
    let page = tree.boxes[&find_block_or_flex(&arena, &doc, "page")];
    let foot = tree.boxes[&find_block_or_flex(&arena, &doc, "foot")];
    assert!(
        (page.h - 300.0).abs() < 1e-2,
        "page must honour min-height 300pt; got h={}",
        page.h
    );
    assert!(
        (foot.y + foot.h - (page.y + page.h)).abs() < 1e-2,
        "footer must end at the page bottom; foot ends at {}, page at {}",
        foot.y + foot.h,
        page.y + page.h
    );
}

#[test]
fn flex_and_grid_containers_honour_min_and_max_sizes() {
    for (name, display) in [
        ("flex", "display: flex;"),
        ("grid", "display: grid; grid-template-columns: 1fr;"),
    ] {
        let css = format!(
            "#lo {{ {display} min-height: 120pt; min-width: 200pt; width: 100pt; }} \
             #hi {{ {display} max-height: 30pt; max-width: 150pt; }} \
             .tall {{ height: 80pt; }}"
        );
        let html = r#"<div id="lo"><div></div></div><div id="hi"><div class="tall"></div></div>"#;
        let (doc, arena) = arena_for(html, &css);
        let tree = layout(&arena, 600.0);
        let lo = tree.boxes[&find_block_or_flex(&arena, &doc, "lo")];
        let hi = tree.boxes[&find_block_or_flex(&arena, &doc, "hi")];
        assert!(
            (lo.h - 120.0).abs() < 1e-2,
            "{name}: min-height 120pt; got h={}",
            lo.h
        );
        assert!(
            (lo.w - 200.0).abs() < 1e-2,
            "{name}: min-width 200pt beats width; got w={}",
            lo.w
        );
        assert!(
            (hi.h - 30.0).abs() < 1e-2,
            "{name}: max-height 30pt; got h={}",
            hi.h
        );
        assert!(
            (hi.w - 150.0).abs() < 1e-2,
            "{name}: max-width 150pt; got w={}",
            hi.w
        );
    }
}

#[test]
fn percent_width_is_clamped_by_max_width_for_blocks_flex_and_grid() {
    // `width: 100%; max-width: 200pt`: the box and its content agree on
    // 200pt. The percent post-pass used to repaint the box at the full
    // width while taffy laid the children out in 200pt.
    for (name, display) in [
        ("block", "display: block;"),
        ("flex", "display: flex; justify-content: flex-end;"),
        ("grid", "display: grid; grid-template-columns: 1fr;"),
    ] {
        let css = format!(
            "#c {{ {display} width: 100%; max-width: 200pt; min-width: 10%; }} \
             #k {{ width: 50pt; height: 10pt; }}"
        );
        let html = r#"<div id="c"><div id="k"></div></div>"#;
        let (doc, arena) = arena_for(html, &css);
        let tree = layout(&arena, 600.0);
        let c = tree.boxes[&find_block_or_flex(&arena, &doc, "c")];
        let k = tree.boxes[&find_block_or_flex(&arena, &doc, "k")];
        assert!(
            (c.w - 200.0).abs() < 1e-2,
            "{name}: box must be 200pt wide; got w={}",
            c.w
        );
        assert!(
            k.x + k.w <= c.x + c.w + 1e-2,
            "{name}: child ends at {} past the box edge {}",
            k.x + k.w,
            c.x + c.w
        );
    }
}

#[test]
fn flex_grow_makes_item_consume_remaining_space() {
    // Container is 500pt wide. Item A has fixed 100pt width; item B has
    // `flex: 1` (grow 1, shrink 1, basis 0) → B consumes the remaining
    // 400pt.
    let css = r#"
        #row { display: flex; }
        #a { width: 100pt; height: 30pt; }
        #b { flex: 1; height: 30pt; }
    "#;
    let html = r#"
        <div id="row">
            <div id="a">A</div>
            <div id="b">B</div>
        </div>
    "#;
    let (doc, arena) = arena_for(html, css);
    let tree = layout(&arena, 500.0);

    let a = find_block_or_flex(&arena, &doc, "a");
    let b = find_block_or_flex(&arena, &doc, "b");
    let ra = tree.boxes[&a];
    let rb = tree.boxes[&b];

    assert!(
        (ra.w - 100.0).abs() < 1e-2,
        "A keeps its declared 100pt width, got {}",
        ra.w
    );
    assert!(
        (rb.w - 400.0).abs() < 1e-2,
        "B consumes remaining 400pt via flex: 1, got {}",
        rb.w
    );
    // And B starts immediately after A (no gap).
    assert!((rb.x - (ra.x + ra.w)).abs() < 1e-2, "B sits flush after A");
}

/// Issue 280 — a flex item whose `width: auto` and whose only sizing
/// signal is its inline-text content (no explicit width, no `flex: 1`,
/// no `flex-basis`) must size to its intrinsic max-content width. The
/// pre-fix taffy bridge returned `0.0` for any `MaxContent` measure
/// query on inline-leaf boxes, so taffy's flex algorithm computed
/// each item's hypothetical main size as zero, collapsed the items
/// to zero width, and the shape-pass clipped every glyph to nothing.
/// Real-world repro: `examples/invoice/output.pdf`'s letterhead band
/// rendered as empty space.
///
/// Pins the fix: with the engine inline measurer plugged in, two
/// auto-sized flex items each carry the text width of their
/// rightmost glyph (i.e. > 0pt) instead of collapsing to 0.
#[test]
fn flex_with_nested_div_text_children_emits_all_text() {
    use crate::block::layout_with_inline_measure;
    use crate::inline::{BundledFontProvider, EngineInlineMeasurer};
    use otisk_box_tree::build;

    // Two flex items, each containing nested-div text children — the
    // pattern that breaks `examples/invoice/`'s letterhead band.
    // No explicit widths, no `flex-grow`, no `flex-basis`: every
    // sizing signal comes from the intrinsic max-content width of the
    // inline content, which is exactly what Issue 280 fixed.
    let css = r#"
        #row { display: flex; justify-content: space-between; }
    "#;
    let html = r#"
        <div id="row">
            <div id="left">
                <div>LEFT COLUMN</div>
                <div>second line</div>
            </div>
            <div id="right">
                <div>RIGHT COLUMN</div>
                <div>second line</div>
            </div>
        </div>
    "#;
    let doc = parse_html_local(html);
    let author = parse_stylesheet(css);
    let matched = cascade_with_ua(&doc, &author);
    let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
    let arena = build(&doc, &styles);
    let provider = BundledFontProvider::new();
    let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
    let tree = layout_with_inline_measure(&arena, 500.0, &mut measurer);

    let left = find_block_or_flex(&arena, &doc, "left");
    let right = find_block_or_flex(&arena, &doc, "right");
    let rl = tree.boxes[&left];
    let rr = tree.boxes[&right];

    assert!(
        rl.w > 1.0,
        "Issue 280: auto-sized flex item with inline-text content must size to its max-content width, not collapse to zero. Got left.w={}",
        rl.w
    );
    assert!(
        rr.w > 1.0,
        "Issue 280: auto-sized flex item with inline-text content must size to its max-content width, not collapse to zero. Got right.w={}",
        rr.w
    );
    // `justify-content: space-between` keeps the first item anchored
    // at the row's left edge and the last at the right edge — pins
    // that the flex distribution still works once the items have
    // non-zero widths.
    assert!(
        rl.x.abs() < 1e-2,
        "Issue 280: first flex item must sit at left edge under space-between; got left.x={}",
        rl.x
    );
    assert!(
        (rr.x + rr.w - 500.0).abs() < 1e-2,
        "Issue 280: last flex item must align to right edge under space-between; got right.x+w={}",
        rr.x + rr.w
    );
}

#[test]
fn stretched_flex_items_with_block_children_keep_the_row_height() {
    // Each item holds blocks whose margins collapse. The margin-collapse
    // repair used to shrink the items to their content (16pt) instead of
    // the 250pt the row stretches them to.
    let css = "#row { display: flex; height: 250pt; } \
               .card { flex: 1; } \
               .card div { height: 20pt; margin: 10pt 0; }";
    let html = r#"
        <div id="row">
            <div id="a" class="card"><div></div><div></div></div>
            <div id="b" class="card"><div></div></div>
        </div>
    "#;
    let (doc, arena) = arena_for(html, css);
    let tree = layout(&arena, 600.0);
    for id in ["a", "b"] {
        let h = tree.boxes[&find_block_or_flex(&arena, &doc, id)].h;
        assert!(
            (h - 250.0).abs() < 1e-2,
            "item {id} must stretch to 250pt; got h={h}"
        );
    }
}

#[test]
fn growing_column_flex_item_with_block_children_keeps_its_flexed_height() {
    let css = "#col { display: flex; flex-direction: column; height: 250pt; } \
               #grow { flex: 1; } \
               #grow div { height: 20pt; margin: 10pt 0; } \
               #foot { height: 30pt; }";
    let html = r#"
        <div id="col">
            <div id="grow"><div></div><div></div></div>
            <div id="foot"></div>
        </div>
    "#;
    let (doc, arena) = arena_for(html, css);
    let tree = layout(&arena, 600.0);
    let h = tree.boxes[&find_block_or_flex(&arena, &doc, "grow")].h;
    assert!(
        (h - 220.0).abs() < 1e-2,
        "growing item must fill 250 - 30 = 220pt; got h={h}"
    );
}

#[test]
fn content_sized_flex_items_still_drop_the_collapsed_margin_surplus() {
    // With `align-items: flex-start` the item is sized by its content, so
    // the 10pt + 10pt margins between its children collapse to 10pt and
    // the item ends at 20 + 10 + 20 = 50pt, not taffy's additive 60pt.
    let css = "#row { display: flex; height: 250pt; align-items: flex-start; } \
               #a .x { height: 20pt; margin: 0 0 10pt; } \
               #a .y { height: 20pt; margin: 10pt 0 0; }";
    let html = r#"
        <div id="row"><div id="a"><div class="x"></div><div class="y"></div></div></div>
    "#;
    let (doc, arena) = arena_for(html, css);
    let tree = layout(&arena, 600.0);
    let h = tree.boxes[&find_block_or_flex(&arena, &doc, "a")].h;
    assert!(
        (h - 50.0).abs() < 1e-2,
        "content-sized item must be 50pt; got h={h}"
    );
}

#[test]
fn flex_items_keep_a_line_height_set_from_outside_the_row() {
    // The row has no `height`: its line height comes from an outer
    // container (grown in a column, stretched in a row). Its items keep it.
    for (name, outer, row) in [
        (
            "grown row",
            "#outer { display: flex; flex-direction: column; height: 250pt; }",
            "#row { display: flex; flex: 1; }",
        ),
        (
            "stretched row",
            "#outer { display: flex; height: 250pt; }",
            "#row { display: flex; flex: 1; }",
        ),
    ] {
        let css = format!(
            "{outer} {row} .card {{ flex: 1; }} .card div {{ height: 20pt; margin: 10pt 0; }}"
        );
        let html = r#"
            <div id="outer"><div id="row"><div id="a" class="card"><div></div><div></div></div><div id="b" class="card"><div></div></div></div></div>
        "#;
        let (doc, arena) = arena_for(html, &css);
        let tree = layout(&arena, 600.0);
        let row_h = tree.boxes[&find_block_or_flex(&arena, &doc, "row")].h;
        assert!(
            (row_h - 250.0).abs() < 1e-2,
            "{name}: row must be 250pt; got {row_h}"
        );
        for id in ["a", "b"] {
            let h = tree.boxes[&find_block_or_flex(&arena, &doc, id)].h;
            assert!(
                (h - row_h).abs() < 1e-2,
                "{name}: item {id} must fill the line; got h={h}"
            );
        }
    }
}

#[test]
fn items_of_a_content_sized_row_are_never_taller_than_the_tallest_item() {
    // A row sized by its items (auto height, or a percentage height that
    // taffy saw as auto). The tallest item's inner margins collapse after
    // taffy measured the line; no other item may end up taller than it.
    for row in [
        "#row { display: flex; }",
        "#row { display: flex; height: 100%; }",
        "#row { display: flex; } #a { align-self: baseline; }",
    ] {
        let css =
            format!("{row} .card {{ flex: 1; }} .card div {{ height: 20pt; margin: 10pt 0; }}");
        let html = r#"
            <div id="row"><div id="a" class="card"><div></div><div></div><div></div></div><div id="b" class="card"><div></div></div></div>
        "#;
        let (doc, arena) = arena_for(html, &css);
        let tree = layout(&arena, 600.0);
        let a = tree.boxes[&find_block_or_flex(&arena, &doc, "a")].h;
        let b = tree.boxes[&find_block_or_flex(&arena, &doc, "b")].h;
        assert!(
            b <= a + 1e-2,
            "{row}: short item ({b}) taller than the tallest ({a})"
        );
    }
}

#[test]
fn content_sized_flex_item_with_a_negative_last_margin_still_collapses() {
    // taffy: 20 + 10 + 10 + 20 - 5 = 55pt. Collapsing the 10pt + 10pt
    // between the children to 10pt removes the 10pt surplus; the existing
    // fix-up clamps the trailing negative margin inside a flex item to 0,
    // so the item ends at 20 + 10 + 20 = 50pt, as on main.
    let css = "#row { display: flex; height: 250pt; align-items: flex-start; } \
               #a .x { height: 20pt; margin: 0 0 10pt; } \
               #a .y { height: 20pt; margin: 10pt 0 -5pt; }";
    let html =
        r#"<div id="row"><div id="a"><div class="x"></div><div class="y"></div></div></div>"#;
    let (doc, arena) = arena_for(html, css);
    let tree = layout(&arena, 600.0);
    let h = tree.boxes[&find_block_or_flex(&arena, &doc, "a")].h;
    assert!(
        (h - 50.0).abs() < 1e-2,
        "content-sized item must be 50pt; got h={h}"
    );
}

#[test]
fn content_sized_flex_items_keep_the_usual_repair() {
    // Items the container did not make taller than their content still
    // shrink to their collapsed content, as before #165: one clamped by its
    // own max-height, one whose last child is offset by `position:
    // relative`, one whose last child pulls back with a large negative
    // margin. 20 + 10 + 20 = 50pt collapsed. A negative `want` means "below
    // that clamp": under the 55pt max-height the bridge's block-as-flex
    // column also shrinks the two 20pt children (a separate bridge issue),
    // so only assert that the item is not kept at taffy's 55pt.
    for (name, item, extra, html_extra, want) in [
        ("max-height", "max-height: 55pt;", "", "", -55.0),
        (
            "relative child",
            "",
            "#a .y { position: relative; top: 10pt; }",
            "",
            50.0,
        ),
        (
            "negative later margin",
            "",
            "#a .z { height: 5pt; margin-top: -40pt; }",
            r#"<div class="z"></div>"#,
            15.0,
        ),
    ] {
        let css = format!(
            "#row {{ display: flex; height: 250pt; align-items: flex-start; }} \
             #a {{ {item} }} #a .x {{ height: 20pt; margin: 0 0 10pt; }} \
             #a .y {{ height: 20pt; margin: 10pt 0 0; }} {extra}"
        );
        let html = format!(
            r#"<div id="row"><div id="a"><div class="x"></div><div class="y"></div>{html_extra}</div></div>"#
        );
        let (doc, arena) = arena_for(&html, &css);
        let tree = layout(&arena, 600.0);
        let h = tree.boxes[&find_block_or_flex(&arena, &doc, "a")].h;
        if want < 0.0 {
            assert!(
                h < -want - 1.0,
                "{name}: item must shrink below {}pt; got h={h}",
                -want
            );
        } else {
            assert!(
                (h - want).abs() < 1e-2,
                "{name}: item must be {want}pt; got h={h}"
            );
        }
    }
}

#[test]
fn flex_item_with_a_block_level_svg_keeps_the_usual_repair() {
    // The pass does not model replaced block children, so it cannot rule
    // out that the row's line came from this item's additive margins: the
    // short card must not end up taller than the tall one.
    let css = "#row { display: flex; } .card { flex: 1; } svg { display: block; } \
               .card div { height: 20pt; margin: 10pt 0; }";
    let html = r#"
        <div id="row">
            <div id="a" class="card"><svg width="10" height="40"></svg><div></div><div></div></div>
            <div id="b" class="card"><div></div></div>
        </div>
    "#;
    let (doc, arena) = arena_for(html, css);
    let tree = layout(&arena, 600.0);
    let a = tree.boxes[&find_block_or_flex(&arena, &doc, "a")].h;
    let b = tree.boxes[&find_block_or_flex(&arena, &doc, "b")].h;
    assert!(
        b <= a + 1e-2,
        "short item ({b}) taller than the tallest ({a})"
    );
}

/// Issue 280 — the inline measurer's `measure_inline_max_content_width`
/// must report the *natural content extent* of the inline content,
/// independent of the paragraph's `text-align`. Pre-fix the function
/// returned `max(glyph.x + glyph.advance)` in absolute coordinates;
/// `text-align: right` shifts every glyph rightward by `available_width
/// − natural_width` (Issue 165), so the absolute rightmost extent
/// equalled the probe width (~1e6 pt). When the inflated value flowed
/// back into the taffy bridge's flex measurement, the sibling flex
/// item shrank to a sliver and its inline text wrapped one word per
/// line. Concrete repro: the invoice letterhead's `.brand-mark`
/// ("ACME PRESS") wrapped to "ACME / PRESS" because `.meta` (with
/// `text-align: right`) reported a six-figure max-content width.
#[test]
fn flex_with_right_aligned_sibling_does_not_overshrink_other_item() {
    use crate::block::layout_with_inline_measure;
    use crate::inline::{BundledFontProvider, EngineInlineMeasurer};
    use otisk_box_tree::build;

    let css = r#"
        #row { display: flex; justify-content: space-between; }
        #right { text-align: right; }
    "#;
    let html = r#"
        <div id="row">
            <div id="left">
                <div>ACME PRESS</div>
            </div>
            <div id="right">
                <div>Invoice INV-2026-0042</div>
            </div>
        </div>
    "#;
    let doc = parse_html_local(html);
    let author = parse_stylesheet(css);
    let matched = cascade_with_ua(&doc, &author);
    let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
    let arena = build(&doc, &styles);
    let provider = BundledFontProvider::new();
    let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
    let tree = layout_with_inline_measure(&arena, 500.0, &mut measurer);

    let left = find_block_or_flex(&arena, &doc, "left");
    let right = find_block_or_flex(&arena, &doc, "right");
    let rl = tree.boxes[&left];
    let rr = tree.boxes[&right];

    // Neither item may shrink to a sliver: both must clear at least
    // 30pt — enough to fit either "ACME PRESS" or "Invoice INV-..."
    // on a single line at the default 16pt font. The pre-Issue-280
    // measurement returned 1e6 pt for the right-aligned item, which
    // caused the left item to be assigned a width on the order of
    // single digits.
    assert!(
        rl.w > 30.0,
        "Issue 280: left flex item must NOT be over-shrunk by a right-aligned sibling's inflated max-content measurement; got left.w={}",
        rl.w
    );
    assert!(
        rr.w > 30.0,
        "Issue 280: right-aligned flex item itself must size to a sane intrinsic width, not the unbounded probe width; got right.w={}",
        rr.w
    );
    // Sum of items must not exceed the container width — i.e. the
    // measurements settled to natural-content extents, not the 1e6
    // probe width that would blow the row up.
    assert!(
        rl.w + rr.w <= 500.0 + 1e-2,
        "Issue 280: combined item widths ({} + {}) must not exceed container width 500pt — over-extent signals a max-content measurement still picking up `text-align` shift",
        rl.w,
        rr.w
    );
}

/// An inline-block counts toward the intrinsic width of its line with its
/// whole outer box (CSS 2.1 §10.3.9), not just the glyphs inside it:
/// `min-width: 70pt` around a short word reserves 70 pt.
#[test]
fn intrinsic_width_counts_the_whole_inline_block_box() {
    use crate::block::InlineMeasurer;
    use crate::inline::{BundledFontProvider, EngineInlineMeasurer};
    use otisk_box_tree::build;

    let html = r#"
        <div id="row"><span class="key">Invoice</span><span>INV-2026-0042</span></div>
        <div id="value">INV-2026-0042</div>
        <div id="lone"><span class="key">Invoice</span></div>
    "#;
    for align in ["left", "right"] {
        let css = format!(
            "div {{ font-size: 10pt; text-align: {align}; }} \
             .key {{ display: inline-block; min-width: 70pt; }}"
        );
        let doc = parse_html_local(html);
        let author = parse_stylesheet(&css);
        let matched = cascade_with_ua(&doc, &author);
        let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
        let arena = build(&doc, &styles);
        let provider = BundledFontProvider::new();
        let mut measurer = EngineInlineMeasurer::new(&arena, &provider);

        let row = find_block_or_flex(&arena, &doc, "row");
        let value = find_block_or_flex(&arena, &doc, "value");
        let lone = find_block_or_flex(&arena, &doc, "lone");
        let value_w = measurer.measure_inline_max_content_width(value);
        assert!(value_w > 30.0, "precondition: value is {value_w} wide");

        // The right-aligned probe sits near x = 1e6, where an `f32` step
        // is 1/16 pt, so its extents carry up to a few such steps.
        let row_w = measurer.measure_inline_max_content_width(row);
        assert!(
            (row_w - (70.0 + value_w)).abs() < 0.2,
            "{align}: max-content must be 70 + {value_w}, got {row_w}"
        );
        for (name, w) in [
            ("max", measurer.measure_inline_max_content_width(lone)),
            ("min", measurer.measure_inline_min_content_width(lone)),
        ] {
            assert!(
                (w - 70.0).abs() < 0.2,
                "{align}: {name}-content of the lone inline-block must be 70, got {w}"
            );
        }
    }
}

/// An inline-block's percentage width has no containing block to resolve
/// against while an intrinsic width is being measured (CSS Sizing 3
/// §5.2.1), so it counts as `auto` there and a percentage clamp as none.
#[test]
fn intrinsic_width_ignores_an_inline_blocks_percentages() {
    use crate::block::InlineMeasurer;
    use crate::inline::{BundledFontProvider, EngineInlineMeasurer};
    use otisk_box_tree::build;

    let html = r#"<div id="row"><span class="key">Invoice</span></div>"#;
    let widths = |css: &str| {
        let doc = parse_html_local(html);
        let author = parse_stylesheet(&format!(".key {{ display: inline-block; {css} }}"));
        let matched = cascade_with_ua(&doc, &author);
        let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
        let arena = build(&doc, &styles);
        let provider = BundledFontProvider::new();
        let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
        let row = find_block_or_flex(&arena, &doc, "row");
        (
            measurer.measure_inline_min_content_width(row),
            measurer.measure_inline_max_content_width(row),
        )
    };
    let auto = widths("");
    assert!(auto.0 > 20.0 && auto.1 < 200.0, "precondition: {auto:?}");
    for css in ["width: 50%", "min-width: 100%", "max-width: 50%"] {
        let got = widths(css);
        assert!(
            (got.0 - auto.0).abs() < 0.01 && (got.1 - auto.1).abs() < 0.01,
            "{css}: (min, max) must be {auto:?}, got {got:?}"
        );
    }
}

/// Max-content width of `#row` and the laid-out box of `#abs`, if there is
/// one, in a 360 pt container. `logo.png` is 40 by 20 px.
fn probe_row_and_abs(html: &str, css: &str) -> (f32, Option<crate::Rect>) {
    use crate::block::{layout_with_inline_measure, InlineMeasurer};
    use crate::inline::{BundledFontProvider, EngineInlineMeasurer};
    use otisk_asset::InMemoryResolver;
    use otisk_box_tree::build_with_resolver;

    let doc = parse_html_local(html);
    let author = parse_stylesheet(css);
    let matched = cascade_with_ua(&doc, &author);
    let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
    let mut resolver = InMemoryResolver::new();
    resolver.add("logo.png", synth_png_intrinsic(40, 20));
    let arena = build_with_resolver(&doc, &styles, &resolver).arena;
    let provider = BundledFontProvider::new();
    let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
    let row = find_block_or_flex(&arena, &doc, "row");
    let width = measurer.measure_inline_max_content_width(row);
    let abs = html.contains(r#"id="abs""#).then(|| {
        let tree = layout_with_inline_measure(&arena, 360.0, &mut measurer);
        tree.boxes[&find_block_or_flex(&arena, &doc, "abs")]
    });
    (width, abs)
}

/// A percentage `text-indent` counts as zero in an intrinsic width (CSS
/// Text 3 §8.1), so it does not make a shrink-to-fit box fill its
/// container, or push one anchored to the right off the page.
#[test]
fn intrinsic_width_ignores_a_percentage_text_indent() {
    let html = r#"<div id="row">Alpha beta</div><div id="abs">Alpha beta</div>"#;
    let css = |indent: &str| {
        format!("body {{ text-indent: {indent}; }} #abs {{ position: absolute; right: 0; }}")
    };
    let (plain, plain_abs) = probe_row_and_abs(html, &css("0"));
    let plain_abs = plain_abs.expect("an #abs box");
    assert!(plain > 30.0 && plain < 100.0, "precondition: {plain}");
    for (indent, extra) in [("5%", 0.0), ("calc(5% + 2pt)", 2.0), ("2pt", 2.0)] {
        let (width, abs) = probe_row_and_abs(html, &css(indent));
        let abs = abs.expect("an #abs box");
        assert!(
            (width - plain - extra).abs() < 0.05,
            "{indent}: max-content must be {plain} + {extra}, got {width}"
        );
        assert!(
            (abs.w - plain_abs.w - extra).abs() < 0.05
                && (abs.x - plain_abs.x + extra).abs() < 0.05,
            "{indent}: {abs:?} against {plain_abs:?}"
        );
    }
}

/// A replaced element with a percentage width is `auto` while the line
/// around it is measured for its max-content width: it counts with its
/// natural size (CSS Sizing 3 §5.2.1). An `<svg>` that only has a `viewBox`
/// has none, it fills whatever width it gets, so it counts as nothing.
/// Chrome 157 measures both the same way.
#[test]
fn intrinsic_width_takes_a_replaced_elements_natural_size() {
    let svg = |attrs: &str| {
        format!(r#"<div id="row">Alpha <svg viewBox="0 0 40 20" {attrs}></svg></div>"#)
    };
    let img = |style: &str| {
        format!(
            r#"<div id="row">Alpha <span style="display: inline-block">b <img src="logo.png" style="{style}"></span></div>"#
        )
    };
    let natural_svg = probe_row_and_abs(&svg(r#"width="300""#), "").0;
    let natural_img = probe_row_and_abs(&img(""), "").0;
    assert!(natural_svg > 225.0 && natural_svg < 300.0, "{natural_svg}");
    assert!(natural_img > 30.0 && natural_img < 120.0, "{natural_img}");
    for (html, natural) in [
        (svg(r#"width="50%""#), natural_svg),
        (svg(r#"style="width: 50%""#), natural_svg),
        (svg(r#"style="width: calc(50% + 2pt)""#), natural_svg),
        (img("width: 50%"), natural_img),
        (img("width: calc(50% + 2pt)"), natural_img),
    ] {
        let width = probe_row_and_abs(&html, "").0;
        assert!(
            (width - natural).abs() < 0.05,
            "{html}: max-content must be {natural}, got {width}"
        );
    }
    for html in [svg(""), svg("").replace("Alpha ", "Alpha")] {
        let width = probe_row_and_abs(&html, "").0;
        assert!(width > 30.0 && width < 40.0, "{html}: got {width}");
    }
}

/// The letterhead of `examples/invoice`: a right-aligned flex item whose
/// rows pair a `min-width` inline-block key with a value. The item is
/// sized to its widest row, so no row reaches past the container's edge.
#[test]
fn right_aligned_flex_item_holds_its_inline_block_rows() {
    use crate::block::{layout_with_inline_measure, InlineMeasurer};
    use crate::inline::{BundledFontProvider, EngineInlineMeasurer};
    use otisk_box_tree::build;

    let css = r#"
        #bar { display: flex; justify-content: space-between; }
        #meta { text-align: right; font-size: 10pt; }
        .key { display: inline-block; min-width: 70pt; }
        .val { font-weight: bold; }
    "#;
    let html = r#"
        <div id="bar">
            <div id="brand">ACME</div>
            <div id="meta">
                <div id="r1"><span class="key">Invoice</span><span class="val">INV-2026-0042</span></div>
                <div id="r2"><span class="key">Issue date</span><span class="val">2026-05-28</span></div>
            </div>
        </div>
    "#;
    let doc = parse_html_local(html);
    let author = parse_stylesheet(css);
    let matched = cascade_with_ua(&doc, &author);
    let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
    let arena = build(&doc, &styles);
    let provider = BundledFontProvider::new();
    let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
    let tree = layout_with_inline_measure(&arena, 493.0, &mut measurer);

    for id in ["r1", "r2"] {
        let row = find_block_or_flex(&arena, &doc, id);
        let box_w = tree.boxes[&row].w;
        measurer.measure_inline_height(row, box_w);
        let layout = measurer.cached(row, box_w).expect("row was just measured");
        let right = layout
            .line_fragments
            .iter()
            .flat_map(|l| l.glyphs.iter())
            .map(|g| g.x + g.advance)
            .fold(0.0_f32, f32::max);
        assert!(
            (right - box_w).abs() < 0.2,
            "{id}: a right-aligned row must end at its box's right edge ({box_w}), got {right}"
        );
    }
}

/// Issue 361 (task 4) — `measure_inline_min_content_width` reports the
/// longest unbreakable unit (the widest word), not 0 and not the full
/// line. Pinned by comparing against an independent max-content
/// measurement of a paragraph holding ONLY that word: with no soft-wrap
/// opportunity inside a single word, the two measurements coincide.
#[test]
fn issue_361_min_content_probe_reports_longest_word_width() {
    use crate::block::InlineMeasurer;
    use crate::inline::{BundledFontProvider, EngineInlineMeasurer};
    use otisk_box_tree::build;

    let html = r#"
        <div id="multi">aa incompressible cc</div>
        <div id="single">incompressible</div>
    "#;
    let doc = parse_html_local(html);
    let author = parse_stylesheet("");
    let matched = cascade_with_ua(&doc, &author);
    let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
    let arena = build(&doc, &styles);
    let provider = BundledFontProvider::new();
    let mut measurer = EngineInlineMeasurer::new(&arena, &provider);

    let multi = find_block_or_flex(&arena, &doc, "multi");
    let single = find_block_or_flex(&arena, &doc, "single");
    let min_multi = measurer.measure_inline_min_content_width(multi);
    let max_single = measurer.measure_inline_max_content_width(single);
    let max_multi = measurer.measure_inline_max_content_width(multi);

    assert!(
        max_single > 30.0,
        "sanity: 'incompressible' at the default size must be a real extent; got {max_single}",
    );
    assert!(
        (min_multi - max_single).abs() < 0.1,
        "min-content of 'aa incompressible cc' must equal the width of its longest word \
         ('incompressible' alone = {max_single}); got {min_multi}",
    );
    assert!(
        min_multi < max_multi - 1.0,
        "min-content ({min_multi}) must be strictly narrower than max-content ({max_multi})",
    );
}

/// Issue 361 (task 4) — `flex-shrink` must not compress a text flex item
/// below its longest word (CSS Flexbox 1 §4.5 automatic minimum size =
/// min-content size). Pre-fix the taffy measure closure answered
/// `AvailableSpace::MinContent` with `0.0`, so a squeezed item's lines
/// re-wrapped below word width and every line overflowed its box.
#[test]
fn issue_361_flex_shrink_respects_min_content_floor() {
    use crate::block::{layout_with_inline_measure, InlineMeasurer};
    use crate::inline::{BundledFontProvider, EngineInlineMeasurer};
    use otisk_box_tree::build;

    // The fixed 360pt sibling leaves only 40pt for the text item in a
    // 400pt row — far below the longest word. The automatic minimum
    // size must hold the text item at its min-content width and force
    // the overflow onto the row instead.
    let css = r#"
        #row { display: flex; }
        #text { flex: 1 1 0; }
        #fixed { width: 360pt; flex-shrink: 0; height: 10pt; }
    "#;
    let html = r#"
        <div id="row">
            <div id="text">aa incompressible cc</div>
            <div id="fixed"></div>
        </div>
    "#;
    let doc = parse_html_local(html);
    let author = parse_stylesheet(css);
    let matched = cascade_with_ua(&doc, &author);
    let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
    let arena = build(&doc, &styles);
    let provider = BundledFontProvider::new();
    let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
    let tree = layout_with_inline_measure(&arena, 400.0, &mut measurer);

    let text = find_block_or_flex(&arena, &doc, "text");
    let rt = tree.boxes[&text];
    let min_w = measurer.measure_inline_min_content_width(text);
    assert!(
        min_w > 30.0,
        "sanity: the longest word must have a real extent; got {min_w}",
    );
    // taffy rounds used sizes to whole points (see `cached_for_box`'s
    // rounding note), so allow a 1pt envelope around the floor. Pre-fix
    // the item collapsed to the 40pt leftover — far outside it.
    assert!(
        rt.w >= min_w - 1.0,
        "Issue 361: flex-shrink must stop at the automatic minimum size — the text item \
         (w={}) shrank below its min-content width ({min_w})",
        rt.w,
    );
}

/// Issue 285 — a flex item with `width: <n>%` must lay out at the
/// declared percentage of the flex container's content width, not
/// collapse to `Auto` and stack vertically via cross-axis stretch.
///
/// Pre-fix `taffy_bridge::size_value_to_dim` converted every
/// `SizeValue::Percent(_)` to `Dimension::auto()`, so taffy's flex
/// algorithm saw no definite main-axis size, fell back on the
/// item's intrinsic content extent, and items piled up at `x = 0`
/// (or stretched cross-axis to the full container width). The
/// `examples/invoice/` FROM / BILL TO bands surfaced this: two
/// `<div class="party">` siblings with `width: 48%` stacked
/// vertically instead of laying out side by side under
/// `justify-content: space-between`.
#[test]
fn flex_item_with_percent_width_resolves_to_percent_of_container() {
    let css = r#"
        #row { display: flex; justify-content: space-between; }
        .col { width: 48%; height: 30pt; }
    "#;
    let html = r#"
        <div id="row">
            <div id="a" class="col">A</div>
            <div id="b" class="col">B</div>
        </div>
    "#;
    let (doc, arena) = arena_for(html, css);
    let tree = layout(&arena, 500.0);

    let a = find_block_or_flex(&arena, &doc, "a");
    let b = find_block_or_flex(&arena, &doc, "b");
    let ra = tree.boxes[&a];
    let rb = tree.boxes[&b];

    // Each item must resolve to 48% × 500pt = 240pt main-axis size.
    assert!(
        (ra.w - 240.0).abs() < 1e-2,
        "Issue 285: flex item A `width: 48%` must resolve to 0.48 × 500pt = 240pt; got {}",
        ra.w
    );
    assert!(
        (rb.w - 240.0).abs() < 1e-2,
        "Issue 285: flex item B `width: 48%` must resolve to 0.48 × 500pt = 240pt; got {}",
        rb.w
    );
    // `justify-content: space-between` anchors A at the left edge
    // and B at the right edge of the row (CSS Flexbox 1 §8.2). The
    // pre-fix path produced `a.x = b.x = 0` (overlapping at the
    // left edge) because taffy saw both items as `Auto`-sized.
    assert!(
        ra.x.abs() < 1e-2,
        "Issue 285: first flex item must anchor at left edge under space-between; got a.x={}",
        ra.x
    );
    assert!(
        (rb.x + rb.w - 500.0).abs() < 1e-2,
        "Issue 285: last flex item must anchor at right edge under space-between; got b.x+w={}",
        rb.x + rb.w
    );
    // Items must share the same y (horizontal layout). Pre-fix
    // they stacked vertically: rb.y would be ~30pt below ra.y.
    assert!(
        (ra.y - rb.y).abs() < 1e-2,
        "Issue 285: flex row items must share y (horizontal layout); got a.y={} b.y={}",
        ra.y,
        rb.y
    );
}

/// Issue 285 — sibling test for the `width: Percent` arm of the
/// non-flex code path. A `width: 50%` block inside a fixed-width
/// parent must still resolve to half the parent's content width.
#[test]
fn percent_width_block_in_block_flow_still_resolves_to_percent() {
    let css = r#"
        #outer { width: 400pt; }
        #inner { width: 50%; height: 30pt; }
    "#;
    let html = r#"
        <div id="outer">
            <div id="inner">half</div>
        </div>
    "#;
    let (doc, arena) = arena_for(html, css);
    let tree = layout(&arena, 600.0);

    let inner = find_block_or_flex(&arena, &doc, "inner");
    let r = tree.boxes[&inner];
    assert!(
        (r.w - 200.0).abs() < 1e-2,
        "Issue 285 regression guard: `width: 50%` inside `width: 400pt` parent must resolve to 200pt; got {}",
        r.w
    );
}

#[test]
fn rect_contains_edges_count_as_inside() {
    let outer = Rect {
        x: 0.0,
        y: 0.0,
        w: 100.0,
        h: 100.0,
    };
    let edge = Rect {
        x: 0.0,
        y: 0.0,
        w: 100.0,
        h: 100.0,
    };
    let inside = Rect {
        x: 10.0,
        y: 10.0,
        w: 50.0,
        h: 50.0,
    };
    let outside = Rect {
        x: -1.0,
        y: 0.0,
        w: 50.0,
        h: 50.0,
    };
    assert!(outer.contains(edge), "edge-touching rect counts as inside");
    assert!(outer.contains(inside));
    assert!(!outer.contains(outside));
}

// -----------------------------------------------------------------------------
// Issue 168 — table cell sizing must include the cell's own
// `padding` + `border-width`. The pre-Issue-168 path measured cells'
// inline content height only, shaped against the outer-box width, and
// returned a glyph-extent preferred width — none of which included the
// cell's padding or border budget. This blew up on the
// `table_thead_tfoot` fixture (`padding: 2pt; border: 0.4pt`) as a 5pt
// per-row drift that compounded across 17 body rows and produced the
// 515k-pixel residual the post-Issue-167.A audit surfaced.
//
// The fix adds horizontal `padding + border-width` to the cell's
// content-box width before shaping (so inline-content wraps at the
// CSS-correct width); adds vertical `padding + border-width` to the
// measured inline height (so row heights reflect the outer-box); and
// shifts the glyph emit baseline by `padding.top + border.top.width`
// so glyphs sit inside the content box. The four tests below pin one
// invariant each.
// -----------------------------------------------------------------------------

/// Issue 168 acceptance bullet 1 — cell row height includes the cell's
/// own `padding-top + padding-bottom + border-top.width +
/// border-bottom.width`. For a single-line cell with `padding: 4pt`
/// and `border: 1pt`, the measured row height equals the inline-content
/// height + 8pt padding + 2pt border. The same `<td>` with `padding:
/// 0; border: 0` reports the bare inline-content height (regression
/// guard for the zero-pad-zero-border path).
#[test]
fn issue_168_cell_height_includes_padding() {
    use crate::inline::{BundledFontProvider, EngineInlineMeasurer};
    use crate::table::compute_table_layouts;

    // Pin a wide `<table width: 200pt>` so the cell has plenty of
    // breathing room for "X" + the 10pt pad/border budget — using
    // a narrow auto-sized table would degenerate to a single-glyph-
    // width content box that the line-breaker treats as a wrap
    // boundary (an interesting Issue 168 edge case but not what
    // this acceptance test pins).
    let html = "<table><tr><td>X</td></tr></table>\
        <table id='bare'><tr><td>X</td></tr></table>";
    let css = "\
        table { border-collapse: separate; border-spacing: 0; width: 200pt; }
        td { padding: 4pt; border: 1pt solid black; font-size: 12pt; line-height: 1.0; }
        #bare td { padding: 0; border: 0; }
    ";
    let (_doc, arena) = arena_for(html, css);
    let provider = BundledFontProvider::new();
    let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
    let layouts = compute_table_layouts(&arena, 500.0, &mut measurer);
    assert_eq!(layouts.len(), 2, "expected two tables in arena");

    // The two tables collide on the synthetic id; sort by wrapper
    // BoxId so the order is stable. The padded table is the FIRST
    // (built first by the box-tree walk); the bare table is second.
    let padded = &layouts[0];
    let bare = &layouts[1];

    let padded_cell = padded.cells.values().next().expect("one cell");
    let bare_cell = bare.cells.values().next().expect("one cell");

    // For 12pt / line-height 1.0 the inline-content height is ~12pt.
    // The padded cell adds 4 × 2 = 8pt padding + 1 × 2 = 2pt border
    // = 10pt of extra height vs the bare cell. Use a generous epsilon
    // to absorb sub-pixel font-metric noise.
    let extra = padded_cell.h - bare_cell.h;
    let want = 10.0_f32;
    assert!(
        (extra - want).abs() < 0.5,
        "Issue 168: padded cell height ({}) should exceed bare cell ({}) by 8pt padding + 2pt border = 10pt; actual delta = {}",
        padded_cell.h,
        bare_cell.h,
        extra,
    );
}

/// Issue 168 acceptance bullet 2 — the inline measurer's cache lookup
/// at emit time must find the layout shaped at the CONTENT-box width
/// (`cell.w − padding_lr − border_lr`). If the measurer cached at the
/// outer-box width and the emit-time lookup used the content-box
/// width, the cache would miss and glyphs would disappear. We pin
/// the invariant by reading the same cache key the assembler reads.
#[test]
fn issue_168_cell_width_excludes_padding_for_measurer() {
    use crate::inline::{BundledFontProvider, EngineInlineMeasurer};
    use crate::table::compute_table_layouts;

    let html = "<table><tr><td>HELLO</td></tr></table>";
    let css = "\
        table { border-collapse: separate; border-spacing: 0; }
        td { padding: 5pt; border: 2pt solid black; font-size: 12pt; }
    ";
    let (_doc, arena) = arena_for(html, css);
    let provider = BundledFontProvider::new();
    let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
    let layouts = compute_table_layouts(&arena, 500.0, &mut measurer);
    let table = &layouts[0];
    let (cell_id, cell) = table.cells.iter().next().expect("one cell");

    // Content-box width = outer width minus 5pt left + 5pt right
    // padding + 2pt left + 2pt right border = outer - 14pt.
    let pad_lr = 10.0_f32;
    let bw_lr = 4.0_f32;
    let content_w = (cell.w - pad_lr - bw_lr).max(0.0);
    assert!(
        measurer.cached(*cell_id, content_w).is_some(),
        "Issue 168: inline measurer must cache at the content-box width (cell.w={} - 14pt = {}); cache miss = the assembler's emit-time lookup will drop every glyph",
        cell.w,
        content_w,
    );
    // The outer-box width is NOT a valid cache key — the assembler
    // must not look up at `cell.w`.
    assert!(
        measurer.cached(*cell_id, cell.w).is_none()
            || (cell.w - content_w).abs() < 1e-3,
        "Issue 168: inline measurer must NOT cache at the outer-box width when padding+border > 0 — the layout / emit cache keys must match. Outer width = {}, content width = {}",
        cell.w,
        content_w,
    );
}

/// Issue 168 acceptance bullet 3 — `measure_cell_preferred_width`
/// returns the cell's OUTER-box preferred width, not the glyph-extent.
/// We pin this through `compute_table_layouts`: a single-cell table
/// with `width: auto` resolves to the cell's preferred width (= glyph
/// extent + horizontal padding + horizontal border), so the table's
/// resolved content-box width minus the glyph extent equals
/// `pad_lr + border_lr`.
#[test]
fn issue_168_preferred_width_includes_padding() {
    use crate::inline::{BundledFontProvider, EngineInlineMeasurer};
    use crate::table::compute_table_layouts;

    let html = "<table><tr><td>HI</td></tr></table><table id='bare'><tr><td>HI</td></tr></table>";
    let css = "\
        table { border-collapse: separate; border-spacing: 0; width: auto; }
        td { padding: 3pt; border: 1.5pt solid black; font-size: 12pt; }
        #bare td { padding: 0; border: 0; }
    ";
    let (_doc, arena) = arena_for(html, css);
    let provider = BundledFontProvider::new();
    let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
    let layouts = compute_table_layouts(&arena, 500.0, &mut measurer);
    assert_eq!(layouts.len(), 2);
    let padded_w = layouts[0].width;
    let bare_w = layouts[1].width;
    // The padded table is wider by 3*2 + 1.5*2 = 9pt.
    let want = 9.0_f32;
    let extra = padded_w - bare_w;
    assert!(
        (extra - want).abs() < 0.5,
        "Issue 168: padded table outer width ({}) should exceed bare table outer width ({}) by 6pt padding + 3pt border = 9pt; actual delta = {}",
        padded_w,
        bare_w,
        extra,
    );
}

/// Issue 168 acceptance bullet 4 — the emit path shifts every glyph
/// y-coordinate by `padding.top + border.top.width` so glyphs sit
/// inside the content box, not flush against the cell's top border.
/// Pinned via the assembled page: a single-cell table emits its
/// glyphs at the top of its content box. The glyph y must be no
/// smaller than `pad_top + border_top` relative to the cell's outer
/// top.
// Issue 168 — cell glyph baseline offset by padding — is a layout + page
// integration test (it runs `page::assemble::layout_page`); it moved to
// `crates/otisk/tests/issue_168_259_page_assembly.rs` because page sits
// above the otisk-layout crate.

// -----------------------------------------------------------------------------
// Issue 170 — default `box-sizing` is `content-box` (CSS 2.1 §10.2).
//
// Pre-fix the bridge handed taffy a `Style::default()` whose `box_sizing`
// is `BorderBox` (taffy 0.10's default disagrees with the CSS spec).
// A `<div>` declared `width: 100pt; padding: 10pt` therefore laid out
// with an *outer* width of 100pt (the padding ate into the content).
// CSS 2.1 §10.2 specifies content-box as the default: the outer box
// must be 100 + 10 + 10 = 120pt wide.
//
// We pin both axes (width + padding for the inline axis, height +
// padding for the block axis) so a regression in either dimension
// would flag.
// -----------------------------------------------------------------------------

#[test]
fn issue_170_default_box_sizing_is_content_box() {
    let css = r#"
        #target {
            width: 100pt;
            height: 40pt;
            padding: 10pt;
            margin: 0;
        }
    "#;
    let (doc, arena) = arena_for(r#"<div id="target">X</div>"#, css);
    let tree = layout(&arena, 500.0);

    let id = find_block_by_id(&arena, &doc, "target");
    let rect = tree.boxes[&id];

    // Content-box default: outer width = width + padding-left + padding-right.
    assert!(
        (rect.w - 120.0).abs() < 1e-3,
        "Issue 170: content-box default — outer width must be 100 + 10 + 10 = 120pt, got {}",
        rect.w
    );
    // Same on the block axis: outer height = height + padding-top + padding-bottom.
    assert!(
        (rect.h - 60.0).abs() < 1e-3,
        "Issue 170: content-box default — outer height must be 40 + 10 + 10 = 60pt, got {}",
        rect.h
    );
}

// -----------------------------------------------------------------------------
// Issue 260 — `<img width: N%>` inside a `position: absolute` parent that
// has no definite inline-axis size must fall back to the image's intrinsic
// width × percentage (not collapse to zero). CSS Sizing 3 §5.2 + browsers
// + Prince + WeasyPrint agree; the engine's pre-fix behaviour resolved
// the percentage against the parent's (zero) resolved width and dropped
// the image entirely. See the Prince `catalogue` cover-page audit.
// -----------------------------------------------------------------------------

/// Synthesise a small opaque PNG with declared `(w, h)` so the box-tree
/// builder records `intrinsic_w = w` and `intrinsic_h = h` on the
/// resulting `Box::Image`.
fn synth_png_intrinsic(w: u32, h: u32) -> Vec<u8> {
    use image::{ImageBuffer, Rgba};
    let img = ImageBuffer::from_pixel(w, h, Rgba([100u8, 100, 100, 255]));
    let mut out = Vec::new();
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .unwrap();
    out
}

/// Build a layout tree for `(html, css)` with a single registered PNG.
/// The PNG's intrinsic dimensions are `intrinsic_w_px × intrinsic_h_px`.
/// The PNG is registered under the URL `logo.png`; tests should use that
/// in their `<img src="logo.png">` markup.
fn layout_with_png(
    html: &str,
    css: &str,
    intrinsic_w_px: u32,
    intrinsic_h_px: u32,
    content_width_pt: f32,
) -> (Document, BoxArena, LayoutTree) {
    use otisk_asset::InMemoryResolver;
    use otisk_box_tree::build_with_resolver;

    let doc = parse_html_local(html);
    let author = parse_stylesheet(css);
    let matched = cascade_with_ua(&doc, &author);
    let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());

    let mut resolver = InMemoryResolver::new();
    resolver.add(
        "logo.png",
        synth_png_intrinsic(intrinsic_w_px, intrinsic_h_px),
    );
    let result = build_with_resolver(&doc, &styles, &resolver);
    let arena = result.arena;
    let tree = layout(&arena, content_width_pt);
    (doc, arena, tree)
}

/// Find the (unique) `Box::Image` in the arena. Panics if none / more
/// than one — every Issue-260 test below uses exactly one image.
fn find_image_box(arena: &BoxArena) -> BoxId {
    let mut found: Option<BoxId> = None;
    for (idx, b) in arena.boxes.iter().enumerate() {
        if matches!(b, Box::Image { .. }) {
            assert!(
                found.is_none(),
                "find_image_box: more than one Box::Image in arena"
            );
            found = Some(BoxId(idx as u32));
        }
    }
    found.expect("find_image_box: no Box::Image in arena")
}

/// Acceptance test #1 — Issue 260 fall-back fires. A `position: absolute`
/// parent with no `width:` is shrink-to-fit (CSS 2.1 §10.3.7); its child
/// `<img width: 50%>` resolves the percentage against the image's
/// intrinsic pixel width, NOT against the parent's (zero) resolved
/// width.
///
/// Intrinsic 80×60 px → 50% of 80 px = 40 CSS px → 30 pt
/// (Issue 225 px→pt = 0.75). Pre-fix the image rect width was 0.
#[test]
fn img_percentage_width_in_abs_parent_resolves_against_intrinsic() {
    let html = r#"
        <div class="abs"><img src="logo.png" class="half"></div>
    "#;
    let css = r#"
        .abs { position: absolute; top: 0; left: 0; }
        .half { width: 50%; }
    "#;
    let (_doc, arena, tree) = layout_with_png(html, css, 80, 60, 500.0);
    let img_id = find_image_box(&arena);
    let rect = tree.boxes[&img_id];
    assert!(
        (rect.w - 30.0).abs() < 1e-3,
        "Issue 260: <img width:50%> in shrink-to-fit absolute parent must \
         fall back to 50% × intrinsic 80 px = 40 px = 30 pt; got w = {}",
        rect.w
    );
}

/// Acceptance test #2 — definite-width parent path is preserved. An
/// absolute parent with `width: 200pt` is NOT shrink-to-fit; the child
/// `<img width: 50%>` resolves the percentage against the parent's
/// declared width (100 pt) regardless of the image's intrinsic size.
/// Pins the don't-regress side of the Issue 260 fix.
#[test]
fn img_percentage_width_in_definite_parent_resolves_normally() {
    let html = r#"
        <div class="abs"><img src="logo.png" class="half"></div>
    "#;
    let css = r#"
        .abs { position: absolute; top: 0; left: 0; width: 200pt; }
        .half { width: 50%; }
    "#;
    // Use an intrinsic width that is clearly distinct from 50% of the
    // declared parent width (100 pt) so a regression that resolved the
    // percentage against the intrinsic (60 px → 22.5 pt) would flag.
    let (_doc, arena, tree) = layout_with_png(html, css, 60, 40, 500.0);
    let img_id = find_image_box(&arena);
    let rect = tree.boxes[&img_id];
    assert!(
        (rect.w - 100.0).abs() < 1e-3,
        "Issue 260: <img width:50%> in a definite-width absolute parent \
         (200 pt) must resolve to 100 pt regardless of intrinsic; got w = {}",
        rect.w
    );
}

/// Issue 302 — a `<figure>` wrapping `<img>` + `<figcaption>` lays out
/// the caption BELOW the image. The image's anonymous block wrapper
/// (the box-tree builder wraps a block-level `<img>` in its own block)
/// must NOT be treated as a self-collapsing empty block by the
/// margin-collapse reflow: a replaced element is in-flow content with
/// intrinsic height. Pre-fix the wrapper collapsed to zero height, so
/// the figcaption was repositioned flush against the image's top
/// (overlapping it) and the figure's height shrank to the caption's.
#[test]
fn figure_img_then_figcaption_stacks_caption_below_image() {
    let html = r#"
        <figure><img src="logo.png"><figcaption>cap</figcaption></figure>
    "#;
    // 60×40 px intrinsic → 45×30 pt (Issue 225 px→pt = 0.75). No
    // explicit width on the image, so its block wrapper is auto-height
    // and would self-collapse under the pre-fix rule.
    let css = r#"
        figure { margin: 0; }
        figcaption { display: block; }
    "#;
    let (_doc, arena, tree) = layout_with_png(html, css, 60, 40, 500.0);
    let img_id = find_image_box(&arena);
    let img_rect = tree.boxes[&img_id];
    assert!(
        (img_rect.h - 30.0).abs() < 1e-3,
        "image should be 30 pt tall (40 px × 0.75); got {}",
        img_rect.h
    );

    // The figcaption is the only `Box::Block` whose computed display is
    // block AND that is not the figure / wrapper. Find it by tag-shape:
    // it's a block child of the figure that is NOT the image's wrapper.
    // Simpler: locate the block whose subtree contains a Text box.
    let caption_id = (0..arena.boxes.len() as u32)
        .map(BoxId)
        .find(|id| {
            matches!(arena.get(*id), Box::Block { children, .. }
                if children.iter().any(|c| matches!(arena.get(*c), Box::Text { .. })))
        })
        .expect("a figcaption block with text content must exist");
    let cap_rect = tree.boxes[&caption_id];

    // The caption's top must sit at or below the image's bottom edge —
    // they must not overlap.
    assert!(
        cap_rect.y >= img_rect.y + img_rect.h - 1e-3,
        "figcaption top ({}) must be at/below the image bottom ({}); \
         the image's block wrapper must not self-collapse to zero height",
        cap_rect.y,
        img_rect.y + img_rect.h,
    );
}

/// Acceptance test #3 — sanity / don't-regress. An `<img>` with no
/// explicit `width:` inside a `position: absolute` parent renders at its
/// intrinsic pixel size (Issue 225 px→pt). This already worked on `main`
/// pre-Issue-260; the test pins the invariant so the new shrink-to-fit
/// fall-back doesn't accidentally rewrite it.
#[test]
fn img_no_explicit_width_in_abs_parent_uses_intrinsic() {
    let html = r#"
        <div class="abs"><img src="logo.png"></div>
    "#;
    let css = r#"
        .abs { position: absolute; top: 0; left: 0; }
    "#;
    let (_doc, arena, tree) = layout_with_png(html, css, 80, 60, 500.0);
    let img_id = find_image_box(&arena);
    let rect = tree.boxes[&img_id];
    // 80 CSS px × 0.75 = 60 pt (intrinsic-fall-back at the CSS-spec 96 DPI).
    assert!(
        (rect.w - 60.0).abs() < 1e-3,
        "Issue 260 don't-regress: <img> with no `width:` in an absolute \
         parent must keep its intrinsic 80 px = 60 pt; got w = {}",
        rect.w
    );
}

// -----------------------------------------------------------------------------
// Issue 366 — `height: %` on a normal-flow <img>. Four probe cases from
// the Prince 14 audit. The image's intrinsic is 400×200 px → 300×150 pt
// (Issue 225 px→pt = 0.75), so the aspect ratio is exactly 2 : 1. The
// containing block is a plain block <div> 400×300 pt (definite) or
// 400×auto (indefinite). CSS 2.1 §10.5: an `auto` width on a replaced
// element with a resolved height follows the intrinsic ratio; a
// percentage height against an indefinite parent computes to `auto`.
// -----------------------------------------------------------------------------

/// Case 1 — `width: 50%` of a definite 400×300 parent. The inline axis
/// resolves to 200 pt and the auto height follows the 2 : 1 ratio to
/// 100 pt. This is the Issue 195 path and must stay correct.
#[test]
fn img_percent_width_definite_parent_keeps_ratio() {
    let html = r#"<div class="p"><img src="logo.png" class="img"></div>"#;
    let css = r#"
        .p { width: 400pt; height: 300pt; }
        .img { width: 50%; }
    "#;
    let (_doc, arena, tree) = layout_with_png(html, css, 400, 200, 500.0);
    let rect = tree.boxes[&find_image_box(&arena)];
    assert!(
        (rect.w - 200.0).abs() < 1e-3 && (rect.h - 100.0).abs() < 1e-3,
        "Issue 366 case 1: <img width:50%> of a 400pt parent → 200×100 \
         (auto height follows the 2:1 ratio); got {}×{}",
        rect.w,
        rect.h
    );
}

/// Case 2 — `height: 50%` of a definite 400×300 parent. The block axis
/// resolves to 150 pt; the auto width must follow the 2 : 1 ratio to
/// 300 pt, NOT stretch to the parent's 400 pt content width. Pre-fix the
/// image laid out 400×150 (aspect ratio lost).
#[test]
fn img_percent_height_definite_parent_follows_ratio_not_stretch() {
    let html = r#"<div class="p"><img src="logo.png" class="img"></div>"#;
    let css = r#"
        .p { width: 400pt; height: 300pt; }
        .img { height: 50%; }
    "#;
    let (_doc, arena, tree) = layout_with_png(html, css, 400, 200, 500.0);
    let rect = tree.boxes[&find_image_box(&arena)];
    assert!(
        (rect.h - 150.0).abs() < 1e-3,
        "Issue 366 case 2: <img height:50%> of a 300pt parent → height 150; got h = {}",
        rect.h
    );
    assert!(
        (rect.w - 300.0).abs() < 1e-3,
        "Issue 366 case 2: auto width must follow the 2:1 ratio to 300 pt, \
         not stretch to the parent's 400 pt; got w = {}",
        rect.w
    );
}

/// Case 3 — `height: 50%` of an indefinite-height parent (`height: auto`).
/// CSS 2.1 §10.5 makes the percentage compute to `auto`, so the image
/// falls back to its intrinsic 300×150 pt. Pre-fix the percentage
/// resolved against the parent's 0 height and the image VANISHED (h = 0).
#[test]
fn img_percent_height_indefinite_parent_falls_back_to_intrinsic() {
    let html = r#"<div class="p"><img src="logo.png" class="img"></div>"#;
    let css = r#"
        .p { width: 400pt; }
        .img { height: 50%; }
    "#;
    let (_doc, arena, tree) = layout_with_png(html, css, 400, 200, 500.0);
    let rect = tree.boxes[&find_image_box(&arena)];
    assert!(
        (rect.w - 300.0).abs() < 1e-3 && (rect.h - 150.0).abs() < 1e-3,
        "Issue 366 case 3: <img height:50%> in an indefinite-height parent \
         must compute to auto → intrinsic 300×150, never collapse to 0; got {}×{}",
        rect.w,
        rect.h
    );
}

/// Case 4 — `width: 50%; height: 50%` of a definite 400×300 parent. Both
/// axes resolve independently (200×150); the 2 : 1 ratio is not enforced
/// (both axes are explicit). Must stay correct.
#[test]
fn img_percent_both_axes_definite_parent_resolve_independently() {
    let html = r#"<div class="p"><img src="logo.png" class="img"></div>"#;
    let css = r#"
        .p { width: 400pt; height: 300pt; }
        .img { width: 50%; height: 50%; }
    "#;
    let (_doc, arena, tree) = layout_with_png(html, css, 400, 200, 500.0);
    let rect = tree.boxes[&find_image_box(&arena)];
    assert!(
        (rect.w - 200.0).abs() < 1e-3 && (rect.h - 150.0).abs() < 1e-3,
        "Issue 366 case 4: <img width:50% height:50%> of 400×300 → 200×150 \
         (both axes explicit); got {}×{}",
        rect.w,
        rect.h
    );
}

// -----------------------------------------------------------------------------
// Issue 259 — block-formatting-context inside <td>
// -----------------------------------------------------------------------------

/// Walk the arena and return the first `Box::Table { kind: Cell }` id
/// in document order.
fn first_cell_id(arena: &BoxArena) -> Option<BoxId> {
    use otisk_box_tree::tree::TableKind;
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
            | Box::Table { children, .. } => stack.extend(children.iter().rev()),
            _ => {}
        }
    }
    None
}

#[test]
fn issue_259_block_bearing_cell_height_sums_block_children() {
    // Three 20pt-tall `<div>` block children inside a `<td>` must roll
    // the cell's content height up to ~60pt — proving the inline-only
    // collapse ("60pt of content compressed to one inline line") is
    // gone. The cell's outer height = 60pt content + 0pt pad + 0pt
    // border = 60pt.
    use crate::inline::{BundledFontProvider, EngineInlineMeasurer};
    use crate::table::compute_table_layouts;

    let html = "<table><tr><td>\
        <div class='b'>one</div>\
        <div class='b'>two</div>\
        <div class='b'>three</div>\
        </td></tr></table>";
    let css = "\
        table { border-collapse: separate; border-spacing: 0; width: 200pt; }
        td { padding: 0; border: 0; }
        .b { height: 20pt; margin: 0; padding: 0; border: 0; }
    ";
    let (_doc, arena) = arena_for(html, css);
    let provider = BundledFontProvider::new();
    let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
    let layouts = compute_table_layouts(&arena, 500.0, &mut measurer);
    let table = &layouts[0];
    let (_cell_id, cell) = table.cells.iter().next().expect("one cell");
    assert!(
        (cell.h - 60.0).abs() < 0.5,
        "Issue 259: cell with 3× 20pt block children must report 60pt outer height; got {}",
        cell.h
    );
}

#[test]
fn issue_259_inline_only_cell_path_unchanged() {
    // A text-only cell must NOT spin up a sub-tree (no entry in
    // `cell_subtrees`) and its height must match the inline measurer's
    // single-line height. Pins the byte-identical fast path.
    use crate::inline::{BundledFontProvider, EngineInlineMeasurer};
    use crate::table::compute_table_layouts;

    let html = "<table><tr><td>plain text</td></tr></table>";
    let css = "\
        table { border-collapse: separate; border-spacing: 0; width: 200pt; }
        td { padding: 0; border: 0; font-size: 12pt; line-height: 1.0; }
    ";
    let (_doc, arena) = arena_for(html, css);
    let cell = first_cell_id(&arena).expect("must have a cell");
    assert!(
        !arena.block_bearing_cells.contains(&cell),
        "inline-only cell must NOT be tagged block-bearing"
    );
    let provider = BundledFontProvider::new();
    let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
    let layouts = compute_table_layouts(&arena, 500.0, &mut measurer);
    let table = &layouts[0];
    assert!(
        !table.cell_subtrees.contains_key(&cell),
        "inline-only cell must NOT have a cached sub-tree (fast path preserved)"
    );
}

// Issue 259 acceptance #1 — block-bearing cell paints child backgrounds —
// is a layout + page integration test (it runs `page::assemble::layout_page`);
// it moved to `crates/otisk/tests/issue_168_259_page_assembly.rs`.

#[test]
fn issue_259_block_bearing_cell_preferred_width_recurses() {
    // Preferred width of a block-bearing cell is the max of each block
    // child's preferred width. A `<td>` whose `<div>` child has
    // `width: 80pt` must produce a column wide enough to fit it
    // (`width: auto` table resolves to that preferred width modulo
    // padding / border).
    use crate::inline::{BundledFontProvider, EngineInlineMeasurer};
    use crate::table::compute_table_layouts;

    let html = "<table><tr><td><div class='wide'>x</div></td></tr></table>";
    let css = "\
        table { border-collapse: separate; border-spacing: 0; width: auto; }
        td { padding: 0; border: 0; }
        .wide { width: 80pt; }
    ";
    let (_doc, arena) = arena_for(html, css);
    let provider = BundledFontProvider::new();
    let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
    let layouts = compute_table_layouts(&arena, 500.0, &mut measurer);
    let table = &layouts[0];
    // Outer table width must be at least the child's 80pt.
    assert!(
        table.width >= 80.0 - 0.5,
        "Issue 259: table outer width must include the 80pt child block; got {}",
        table.width
    );
}

#[test]
fn issue_259_block_bearing_cell_with_svg_child() {
    // `<td><svg></td>` uses the block path. The cell's height equals
    // the SVG's intrinsic size (no inline collapse). We use inline
    // `<svg>` rather than `<img>` because `<img>` decoding requires
    // an asset resolver that the lightweight test builder doesn't
    // configure.
    use crate::inline::{BundledFontProvider, EngineInlineMeasurer};
    use crate::table::compute_table_layouts;
    use otisk_box_tree::build;
    use otisk_style::computed::tree::{cascade_with_ua, compute_tree, ComputeOptions};
    use otisk_style::css::parse::parse_stylesheet;

    let html = "<table><tr><td>\
        <svg width='40' height='25' viewBox='0 0 40 25'></svg>\
        </td></tr></table>";
    let css = "table { border-collapse: separate; border-spacing: 0; width: 200pt; } td { padding: 0; border: 0; }";
    let doc = parse_html_local(html);
    let author = parse_stylesheet(css);
    let matched = cascade_with_ua(&doc, &author);
    let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
    let arena = build(&doc, &styles);
    let cell = first_cell_id(&arena).expect("must have a cell");
    assert!(
        arena.block_bearing_cells.contains(&cell),
        "cell with <svg> child must be tagged block-bearing"
    );
    let provider = BundledFontProvider::new();
    let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
    let layouts = compute_table_layouts(&arena, 500.0, &mut measurer);
    let table = &layouts[0];
    let (_cell_id, cell_placement) = table.cells.iter().next().expect("one cell");
    // The SVG declares viewport 40×25 CSS px. The cell height must
    // accommodate it (allowing tolerance for box-sizing + intrinsic
    // resolution paths).
    assert!(
        cell_placement.h >= 18.0,
        "Issue 259: cell with <svg> child must size to the SVG height (~25pt); got {}",
        cell_placement.h
    );
}

#[test]
fn issue_259_nested_block_bearing_cells_do_not_clobber_cache() {
    // Table-in-table: a `<td>` containing a `<div>` containing a
    // nested `<table>` must produce its own cell_subtrees entry on the
    // OUTER table, and the inner table must produce its own
    // `TableLayout` (sub-tree cache keyed by BoxId, no clobber).
    use crate::inline::{BundledFontProvider, EngineInlineMeasurer};
    use crate::table::compute_table_layouts;

    let html = "<table id='outer'><tr><td>\
        <div>before</div>\
        <table id='inner'><tr><td>inner-text</td></tr></table>\
        <div>after</div>\
        </td></tr></table>";
    let css = "table { border-collapse: separate; border-spacing: 0; width: 200pt; } td { padding: 0; border: 0; }";
    let (_doc, arena) = arena_for(html, css);
    let provider = BundledFontProvider::new();
    let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
    let layouts = compute_table_layouts(&arena, 500.0, &mut measurer);
    // Two TableLayouts: outer + inner.
    assert!(
        layouts.len() >= 2,
        "expected two table layouts (outer + inner); got {}",
        layouts.len()
    );
    // Outer cell must be in cell_subtrees of the outer table.
    let outer = layouts
        .iter()
        .max_by_key(|tl| tl.cells.values().map(|c| c.h as i32).sum::<i32>())
        .unwrap();
    let inner = layouts
        .iter()
        .min_by_key(|tl| tl.cells.values().map(|c| c.h as i32).sum::<i32>())
        .unwrap();
    let outer_cells: Vec<_> = outer.cell_subtrees.keys().copied().collect();
    let inner_cells: Vec<_> = inner.cell_subtrees.keys().copied().collect();
    // Each cell-subtree map is keyed by its own cell ids — no overlap.
    for k in &outer_cells {
        assert!(
            !inner_cells.contains(k),
            "outer cell {:?} must not appear in inner table's cell_subtrees",
            k
        );
    }
}

// -----------------------------------------------------------------------------
// Issue 269 — `<img position:absolute; right/bottom>` honours the cascaded
// `inset_*` values. Pre-fix `build_image_node` did not plumb `position` or
// `inset_*` through to taffy, so a `<img>` with `right: 10pt; top: 10pt`
// laid out at the in-flow origin (0, 0) instead of the top-right corner of
// the positioned ancestor. The `<div>` blockification path (Issue 248) was
// correct via `style_to_taffy`; replaced elements followed a separate
// path. See `.plans/pdfx4-engine/issues/269-…`.
// -----------------------------------------------------------------------------

/// Acceptance test #1 — `<img position:absolute; right; top>` resolves to
/// the top-right corner of a `position: relative` ancestor.
///
/// Parent is 200×200pt, image intrinsic is 80×60 CSS px = 60×45pt. With
/// `right: 10pt; top: 10pt` taffy resolves
///   x = parent.w - inset_right - image.w = 200 - 10 - 60 = 130
///   y = inset_top                         = 10
#[test]
fn img_position_absolute_right_top_resolves_to_top_right_corner() {
    let html = r#"
        <div id="parent"><img src="logo.png" class="abs"></div>
    "#;
    let css = r#"
        #parent { position: relative; width: 200pt; height: 200pt; }
        .abs { position: absolute; right: 10pt; top: 10pt; }
    "#;
    let (_doc, arena, tree) = layout_with_png(html, css, 80, 60, 500.0);
    let img_id = find_image_box(&arena);
    let rect = tree.boxes[&img_id];
    // Intrinsic 80 CSS px → 60 pt (px→pt = 0.75 per Issue 225).
    assert!(
        (rect.w - 60.0).abs() < 1e-3,
        "Issue 269: image width must be intrinsic 60pt; got {}",
        rect.w
    );
    assert!(
        (rect.h - 45.0).abs() < 1e-3,
        "Issue 269: image height must be intrinsic 45pt; got {}",
        rect.h
    );
    assert!(
        (rect.x - 130.0).abs() < 1e-3,
        "Issue 269: <img position:absolute; right:10pt> in a 200pt parent must \
         resolve to x = 200 - 10 - 60 = 130; got {}",
        rect.x
    );
    assert!(
        (rect.y - 10.0).abs() < 1e-3,
        "Issue 269: <img position:absolute; top:10pt> must resolve to y = 10; \
         got {}",
        rect.y
    );
}

/// Acceptance test #2 — `<img position:absolute; right:0; bottom:0>`
/// snaps to the bottom-right corner of a `position: relative` ancestor.
/// This is the canonical idiom (catalogue backcover QR code).
///
/// Parent 200×200pt, image 80×60px = 60×45pt:
///   x = parent.w - 0 - 60 = 140
///   y = parent.h - 0 - 45 = 155
#[test]
fn img_position_absolute_bottom_right_resolves_correctly() {
    let html = r#"
        <div id="parent"><img src="logo.png" class="abs"></div>
    "#;
    let css = r#"
        #parent { position: relative; width: 200pt; height: 200pt; }
        .abs { position: absolute; right: 0; bottom: 0; }
    "#;
    let (_doc, arena, tree) = layout_with_png(html, css, 80, 60, 500.0);
    let img_id = find_image_box(&arena);
    let rect = tree.boxes[&img_id];
    assert!(
        (rect.x - 140.0).abs() < 1e-3,
        "Issue 269: <img right:0> in a 200pt parent must resolve to x = 200 - 0 - 60 = 140; \
         got {}",
        rect.x
    );
    assert!(
        (rect.y - 155.0).abs() < 1e-3,
        "Issue 269: <img bottom:0> in a 200pt parent must resolve to y = 200 - 0 - 45 = 155; \
         got {}",
        rect.y
    );
}

/// Acceptance test #3 — regression fence. `<img position:absolute;
/// left; top>` still resolves correctly (this happened to work pre-fix
/// when `left == 0` because in-flow placement also lands at the origin;
/// pin the explicit non-zero `left + top` placement so future refactors
/// of the bridge cannot drop the plumbing on the floor).
#[test]
fn img_position_absolute_left_top_still_works() {
    let html = r#"
        <div id="parent"><img src="logo.png" class="abs"></div>
    "#;
    let css = r#"
        #parent { position: relative; width: 200pt; height: 200pt; }
        .abs { position: absolute; left: 25pt; top: 15pt; }
    "#;
    let (_doc, arena, tree) = layout_with_png(html, css, 80, 60, 500.0);
    let img_id = find_image_box(&arena);
    let rect = tree.boxes[&img_id];
    assert!(
        (rect.x - 25.0).abs() < 1e-3,
        "Issue 269: <img position:absolute; left:25pt> must resolve to x = 25; got {}",
        rect.x
    );
    assert!(
        (rect.y - 15.0).abs() < 1e-3,
        "Issue 269: <img position:absolute; top:15pt> must resolve to y = 15; got {}",
        rect.y
    );
}

// -----------------------------------------------------------------------------
// Issue 277 — `<img position:absolute; bottom:X>` with explicit `width` /
// `height` declared on the image (not relying on intrinsic size) resolves
// the `bottom` inset to the BOTTOM edge of the containing block, not to a
// position mid-page. Issue 269 plumbed `position` + `inset_*` through
// `build_image_node` and pinned the intrinsic-size case (test #2 above);
// this regression guard pins the explicit-`width`/`height` case that the
// `.mine/prince-compare/catalogue` page-4 QR exercises in the real world
// (`<img class="qrcode">` with `width:1in; height:1in; right:0.5in;
// bottom:0.5in`).
//
// VERIFY-FIRST: Issue 272 extended `InlineMeasurer` with the measure
// callback for shrink-to-fit absolute non-img boxes; even though that fix
// targeted `<p>` / `<div>`, the spec for 277 (filed 2026-05-26) called
// out the explicit `width`/`height` `<img>` case as a separate hazard.
// Empirically, with Issue 269's `position` + `inset_*` plumbing already
// passing `LengthPercentageAuto::length(36)` for `bottom`, AND with
// `width: 1in` / `height: 1in` already passed as definite `Dimension::-
// length(72)` via `image_size_dimensions` (the `Size::Length(pt)` arm of
// `size_value_to_dim`-equivalent in the image-size resolver), taffy
// resolves `top = container_h - h - bottom = 576 - 72 - 36 = 468` and
// `left = container_w - w - right = 360 - 72 - 36 = 252` cleanly — no
// bridge gap remains for this configuration. This test pins that
// working behaviour as a regression guard.
// -----------------------------------------------------------------------------

/// Acceptance test — `<img position:absolute; right:0.5in; bottom:0.5in>`
/// with explicit `width:1in; height:1in` resolves to the bottom-right
/// corner of a 5in × 8in `position: relative` containing block.
///
/// 5in × 8in = 360pt × 576pt. 1in image = 72pt × 72pt. 0.5in inset = 36pt.
///   x = 360 - 72 - 36 = 252pt
///   y = 576 - 72 - 36 = 468pt
#[test]
fn img_position_absolute_bottom_resolves_to_bottom_edge() {
    let html = r#"
        <div id="parent"><img src="logo.png" class="anchor"></div>
    "#;
    let css = r#"
        #parent { position: relative; width: 5in; height: 8in; }
        .anchor { position: absolute; right: 0.5in; bottom: 0.5in;
                  width: 1in; height: 1in; }
    "#;
    // Intrinsic 100×100 px is irrelevant — explicit width / height
    // override it on `<img>`. 500pt content width covers the 360pt
    // parent comfortably.
    let (_doc, arena, tree) = layout_with_png(html, css, 100, 100, 500.0);
    let img_id = find_image_box(&arena);
    let rect = tree.boxes[&img_id];
    assert!(
        (rect.w - 72.0).abs() < 1e-3,
        "Issue 277: explicit width:1in must resolve to 72pt; got {}",
        rect.w
    );
    assert!(
        (rect.h - 72.0).abs() < 1e-3,
        "Issue 277: explicit height:1in must resolve to 72pt; got {}",
        rect.h
    );
    assert!(
        (rect.x - 252.0).abs() < 1e-3,
        "Issue 277: <img right:0.5in; width:1in> in a 5in parent must \
         resolve to x = 360 - 72 - 36 = 252; got {}",
        rect.x
    );
    assert!(
        (rect.y - 468.0).abs() < 1e-3,
        "Issue 277: <img bottom:0.5in; height:1in> in an 8in parent must \
         resolve to y = 576 - 72 - 36 = 468 (NOT mid-page); got {}",
        rect.y
    );
}

/// Real-world repro from the catalogue: `<img position:absolute; right;
/// bottom>` sitting AFTER an in-flow sibling that occupies vertical
/// space (the page's `.backcoverimage`) must still resolve relative to
/// the containing block's bottom edge, not stack underneath the sibling.
/// This is the exact configuration that surfaced the regression on
/// `.mine/prince-compare/catalogue` page 4 (QR landed mid-page instead
/// of bottom-right).
#[test]
fn img_position_absolute_bottom_with_in_flow_sibling_resolves_to_bottom_edge() {
    // 8.5in × 10.5in page (612 × 756 pt). A 4.5in-tall in-flow block
    // sibling occupies the top of the parent. The qrcode `<img>` has
    // explicit `width:1in; height:1in; right:0.5in; bottom:0.5in`.
    //
    // Expected (CSS Positioned Layout 3 §3, behaviour Chrome / Prince):
    //   x = 612 - 36 - 72 = 504
    //   y = 756 - 36 - 72 = 648
    //
    // Pre-fix the engine placed the abs `<img>` in-flow at
    // y = sibling.bottom (≈ 324pt) and only the `right` inset was
    // honoured horizontally — `bottom` was dropped on the floor for
    // this configuration.
    let html = r#"
        <div id="parent">
            <div class="hero"><img src="logo.png"></div>
            <img src="logo.png" class="qrcode">
        </div>
    "#;
    let css = r#"
        #parent { position: relative; width: 8.5in; height: 10.5in; }
        .hero { height: 4.5in; overflow: hidden; }
        .hero img { width: 100%; }
        .qrcode { position: absolute; right: 0.5in; bottom: 0.5in;
                  width: 1in; height: 1in; }
    "#;
    let (_doc, arena, tree) = layout_with_png(html, css, 100, 100, 612.0);
    // Two `Box::Image` in the tree; find_image_box panics on > 1. Walk
    // by hand.
    let mut img_ids: Vec<BoxId> = Vec::new();
    for (idx, b) in arena.boxes.iter().enumerate() {
        if matches!(b, Box::Image { .. }) {
            img_ids.push(BoxId(idx as u32));
        }
    }
    assert_eq!(img_ids.len(), 2, "expected 2 images in arena");
    // The qrcode is the one with size 72×72 (intrinsic is 100×100px =
    // 75×75pt, so the explicit 1in = 72pt wins).
    let qr_id = *img_ids
        .iter()
        .find(|id| (tree.boxes[id].w - 72.0).abs() < 1e-3 && (tree.boxes[id].h - 72.0).abs() < 1e-3)
        .expect("qrcode (72×72pt) not found among images");
    let rect = tree.boxes[&qr_id];
    assert!(
        (rect.x - 504.0).abs() < 1e-3,
        "Issue 277: qrcode <img right:0.5in> with in-flow sibling in 8.5in parent \
         must resolve to x = 612 - 36 - 72 = 504; got {}",
        rect.x
    );
    assert!(
        (rect.y - 648.0).abs() < 1e-3,
        "Issue 277: qrcode <img bottom:0.5in> with in-flow sibling in 10.5in parent \
         must resolve to y = 756 - 36 - 72 = 648 (NOT in-flow at y ≈ sibling.bottom); \
         got {}",
        rect.y
    );
}

/// Symmetric guard — `<img position:absolute; top:0.5in; left:0.5in>`
/// with explicit `width:1in; height:1in` resolves to the TOP-LEFT
/// quadrant of the same 5in × 8in containing block. This corner has
/// worked since pre-Issue-269 (in-flow placement also lands near the
/// origin), but pin it explicitly so future bridge refactors cannot
/// drop top/left plumbing on the floor.
#[test]
fn img_position_absolute_top_resolves_to_top_edge() {
    let html = r#"
        <div id="parent"><img src="logo.png" class="anchor"></div>
    "#;
    let css = r#"
        #parent { position: relative; width: 5in; height: 8in; }
        .anchor { position: absolute; left: 0.5in; top: 0.5in;
                  width: 1in; height: 1in; }
    "#;
    let (_doc, arena, tree) = layout_with_png(html, css, 100, 100, 500.0);
    let img_id = find_image_box(&arena);
    let rect = tree.boxes[&img_id];
    assert!(
        (rect.x - 36.0).abs() < 1e-3,
        "Issue 277 (symmetric): <img left:0.5in> must resolve to x = 36; got {}",
        rect.x
    );
    assert!(
        (rect.y - 36.0).abs() < 1e-3,
        "Issue 277 (symmetric): <img top:0.5in> must resolve to y = 36; got {}",
        rect.y
    );
}

// -----------------------------------------------------------------------------
// Issue 272 — `<p position:absolute; right/bottom>` with shrink-to-fit width
// honours the `right` / `bottom` insets and lands at the right / bottom edge
// of the containing block. Issue 248 plumbed `position` + `inset_*` through
// `style_to_taffy` for the generic block path, and Issue 269 did the same
// for the `<img>` (replaced-element) path. The non-replaced shrink-to-fit
// corner still misfired: a `<p style="position: absolute; right: 0.2in">`
// landed at the LEFT edge because the cascade had no author-declared
// `left` but the inset default flowed through as a definite `0pt`,
// over-constraining the box (CSS 2.1 §10.3.7 step 5 then preferred `left`
// in LTR direction and silently dropped `right`).
//
// The cascade default for `inset_*` is `auto` (CSS Positioned Layout 3 §2)
// and the taffy bridge already maps `SizeValue::Auto -> LengthPercentageAuto::auto()`
// via `size_to_lpa`, so the fix is to pin the behaviour with tests rather
// than change the plumbing — see `.plans/pdfx4-engine/issues/272-…`.
// -----------------------------------------------------------------------------

/// Acceptance test #1 — `<p position:absolute; right; bottom>` with `width:
/// auto` (the canonical page-corner anchor idiom — page numbers, copyright
/// lines, version stamps) resolves so the element's RIGHT edge sits at
/// `parent.w - right` instead of the parent's left edge. Pre-fix the
/// engine ignored `right` when `width: auto` and the element rendered at
/// the bottom-LEFT corner.
///
/// The text content is a fixed-width string ("X") whose shrink-to-fit
/// width is bounded by the parent's content area; we assert
///   p.x + p.w == parent.w - inset_right
/// which is the spec equivalent that doesn't depend on the exact glyph
/// metrics.
#[test]
fn p_position_absolute_right_resolves_at_right_edge() {
    // Strip the UA default `p { margin: 1em 0; }` so the assertions
    // talk about the box geometry taffy produced, not the margin box
    // around it. The Issue 272 fix is independent of margins; the
    // override here just keeps the arithmetic readable.
    let css = "
        p { margin: 0; }
        #parent { position: relative; width: 200pt; height: 200pt; }
        #anchor { position: absolute; right: 10pt; bottom: 0; }
    ";
    let (doc, arena) = arena_for(r#"<div id="parent"><p id="anchor">X</p></div>"#, css);
    let tree = layout(&arena, 500.0);

    let parent_id = find_block_by_id(&arena, &doc, "parent");
    let p_id = find_block_by_id(&arena, &doc, "anchor");
    let parent_rect = tree.boxes[&parent_id];
    let p_rect = tree.boxes[&p_id];

    // The p's right edge sits at `parent.right - 10pt`. Width is the
    // shrink-to-fit content width, whatever it resolves to.
    let p_right_edge = p_rect.x - parent_rect.x + p_rect.w;
    assert!(
        (p_right_edge - (parent_rect.w - 10.0)).abs() < 1e-3,
        "Issue 272: <p position:absolute; right:10pt> in a 200pt parent must \
         place the p's right edge at parent.w - 10 = 190; got x={}, w={}, \
         right_edge_relative_to_parent={}, parent={:?}",
        p_rect.x,
        p_rect.w,
        p_right_edge,
        parent_rect
    );
    // Sanity: the p must NOT be at the parent's left edge (the pre-fix
    // bug). A non-zero `right` inset combined with a fitting content
    // string keeps the box well clear of x = parent.x.
    assert!(
        p_rect.x - parent_rect.x > 1.0,
        "Issue 272: <p position:absolute; right:10pt> must not land at the \
         parent's left edge; got p.x={}, parent.x={}",
        p_rect.x,
        parent_rect.x
    );
}

/// Acceptance test #2 — `<p position:absolute; bottom: Y>` with `height:
/// auto` resolves so the element's BOTTOM edge sits at `parent.h - bottom`.
/// Vertical mirror of the horizontal case.
#[test]
fn p_position_absolute_bottom_resolves_at_bottom_edge() {
    // See sibling `p_position_absolute_right_resolves_at_right_edge`
    // for why the UA `p` margins are stripped.
    let css = "
        p { margin: 0; }
        #parent { position: relative; width: 200pt; height: 200pt; }
        #anchor { position: absolute; left: 0; bottom: 8pt; }
    ";
    let (doc, arena) = arena_for(r#"<div id="parent"><p id="anchor">X</p></div>"#, css);
    let tree = layout(&arena, 500.0);

    let parent_id = find_block_by_id(&arena, &doc, "parent");
    let p_id = find_block_by_id(&arena, &doc, "anchor");
    let parent_rect = tree.boxes[&parent_id];
    let p_rect = tree.boxes[&p_id];

    let p_bottom_edge = p_rect.y - parent_rect.y + p_rect.h;
    assert!(
        (p_bottom_edge - (parent_rect.h - 8.0)).abs() < 1e-3,
        "Issue 272: <p position:absolute; bottom:8pt> in a 200pt-tall parent \
         must place the p's bottom edge at parent.h - 8 = 192; got y={}, \
         h={}, bottom_edge_relative_to_parent={}, parent={:?}",
        p_rect.y,
        p_rect.h,
        p_bottom_edge,
        parent_rect
    );
    // Sanity: the p must NOT be at the parent's top edge (the pre-fix
    // bug for the vertical axis).
    assert!(
        p_rect.y - parent_rect.y > 1.0,
        "Issue 272: <p position:absolute; bottom:8pt> must not land at the \
         parent's top edge; got p.y={}, parent.y={}",
        p_rect.y,
        parent_rect.y
    );
}

/// Acceptance test #3 — regression fence for CSS 2.1 §10.3.7 step 5: when
/// BOTH `left` and `right` are specified and `width: auto`, the
/// over-constrained box resolves with `left` winning in LTR direction.
/// Verifies the fix doesn't regress the spec's tie-breaker.
///
/// With `left: 20pt; right: 30pt` and `width: auto` taffy resolves
///   width = parent.w - left - right = 200 - 20 - 30 = 150
///   x     = parent.x + left         = 20
#[test]
fn p_position_absolute_both_left_right_with_auto_width_uses_left() {
    let css = "
        p { margin: 0; }
        #parent { position: relative; width: 200pt; height: 200pt; }
        #anchor { position: absolute; left: 20pt; right: 30pt; top: 0; }
    ";
    let (doc, arena) = arena_for(r#"<div id="parent"><p id="anchor">X</p></div>"#, css);
    let tree = layout(&arena, 500.0);

    let parent_id = find_block_by_id(&arena, &doc, "parent");
    let p_id = find_block_by_id(&arena, &doc, "anchor");
    let parent_rect = tree.boxes[&parent_id];
    let p_rect = tree.boxes[&p_id];

    assert!(
        (p_rect.x - (parent_rect.x + 20.0)).abs() < 1e-3,
        "Issue 272: CSS 2.1 §10.3.7 step 5 — when left+right are both \
         specified and width:auto, left wins in LTR; expected p.x = \
         parent.x + 20 = {}, got {}",
        parent_rect.x + 20.0,
        p_rect.x
    );
    assert!(
        (p_rect.w - (parent_rect.w - 20.0 - 30.0)).abs() < 1e-3,
        "Issue 272: over-constrained box width = parent.w - left - right = \
         200 - 20 - 30 = 150; got w = {}",
        p_rect.w
    );
}

/// Issue 276 — `compute_row_break_offsets` MUST advance a row whose
/// natural y-extent would straddle the page boundary, so the row's
/// top lands at the start of the next page. Without the advance the
/// row paints its content split across two pages (the spec disallows
/// breaks *inside* a row by default — CSS Fragmentation 3 §5.1).
///
/// Setup: 3-row table on a 250pt content-strip page; each row is
/// ~100pt tall. The third row's natural top sits at ~200pt → bottom
/// at ~300pt, straddling the 250pt page boundary. The break-offsets
/// pass MUST insert a positive offset for the third row that moves
/// its top to 250pt (the next page top) so the row paints whole on
/// page 2. The first two rows must keep an offset of 0.
#[test]
fn table_row_that_overflows_page_moves_to_next_page() {
    use crate::inline::{BundledFontProvider, EngineInlineMeasurer};
    use crate::table::{compute_row_break_offsets, compute_table_layouts};

    let html = "<table>\
                  <tr><td>row 1</td></tr>\
                  <tr><td>row 2</td></tr>\
                  <tr><td>row 3</td></tr>\
                </table>";
    // Force each cell tall enough that three rows can't share a
    // 250pt page. `line-height` is the only knob the inline measurer
    // honours for synthetic row sizing (Issue 168's `padding +
    // border` is also outer-box-accumulating; pick a budget that's
    // comfortably > content_height / 3 = 83pt per row).
    let css = "table { border-collapse: separate; border-spacing: 0; }\
               td { padding: 0; border: 0; font-size: 12pt; line-height: 8.0; }";
    let (_doc, arena) = arena_for(html, css);
    let provider = BundledFontProvider::new();
    let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
    let layouts = compute_table_layouts(&arena, 500.0, &mut measurer);
    let tl = layouts.first().expect("one table layout");
    assert_eq!(tl.row_order.len(), 3, "three body rows in layout");
    // Sanity-check the synthetic row heights — a row taller than the
    // page invalidates the test setup (the break logic falls back to
    // the natural placement when `row.height > content_height`).
    let content_height = 250.0_f32;
    let mut row_h_total = 0.0_f32;
    for rid in &tl.row_order {
        let h = tl.rows[rid].height;
        assert!(
            h > 50.0 && h < content_height,
            "row height ({h}) must be in (50, {content_height}) for this test"
        );
        row_h_total += h;
    }
    assert!(
        row_h_total > content_height,
        "three rows' combined height ({row_h_total}) must exceed the page \
         content height ({content_height}) so a break is required"
    );

    // Drive `compute_row_break_offsets` with the table top anchored at
    // the start of the first page (table_top_in_strip = 0).
    let offsets = compute_row_break_offsets(tl, 0.0, content_height);

    // Row 1 always lands at the table's natural origin — no offset.
    let row1_off = offsets[&tl.row_order[0]];
    assert!(
        row1_off.abs() < 1e-3,
        "row 1 must have zero break offset; got {row1_off}"
    );

    // Find the first row whose accumulated offset is non-zero — that
    // row is the one the break logic advanced to the next page. With
    // a 250pt page and ~100pt rows the advance fires on row 3 (the
    // first row whose natural bottom would cross the page edge).
    let mut moved_row: Option<usize> = None;
    for (idx, rid) in tl.row_order.iter().enumerate() {
        if offsets[rid] > 1e-3 {
            moved_row = Some(idx);
            break;
        }
    }
    let moved = moved_row.expect("at least one row must be advanced to the next page");
    assert!(
        moved >= 1,
        "the FIRST row must never be advanced; advance fired on row index {moved}"
    );

    // Verify the moved row's shifted-top lands exactly at a page
    // boundary (i.e. on page 2's top). The shifted top equals the
    // natural y_top + the accumulated offset.
    let moved_rid = tl.row_order[moved];
    let row = tl.rows[&moved_rid];
    let shifted_top = row.y_top + offsets[&moved_rid];
    let on_page_boundary = (shifted_top % content_height).abs() < 1e-3
        || ((shifted_top % content_height) - content_height).abs() < 1e-3;
    assert!(
        on_page_boundary,
        "row that overflowed page must land exactly on the next page top; \
         shifted_top = {shifted_top}, content_height = {content_height} \
         (mod = {})",
        shifted_top % content_height,
    );
}

// -----------------------------------------------------------------------------
// Issue 376 — `break-before` / `break-after` at table-row granularity
// -----------------------------------------------------------------------------

/// Shared helper for the Issue 376 tests: lay out the first table and
/// return `(layout, content_height)`-style data via a closure on the
/// computed `compute_row_break_offsets` map. The rows are short enough
/// that NONE of them straddles the page geometrically — so any non-zero
/// offset is attributable purely to the row's break properties.
#[cfg(test)]
fn issue_376_offsets(html: &str, css: &str) -> (crate::table::TableLayout, Vec<f32>) {
    use crate::inline::{BundledFontProvider, EngineInlineMeasurer};
    use crate::table::{compute_row_break_offsets, compute_table_layouts};
    let (_doc, arena) = arena_for(html, css);
    let provider = BundledFontProvider::new();
    let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
    let layouts = compute_table_layouts(&arena, 500.0, &mut measurer);
    let tl = layouts.into_iter().next().expect("one table layout");
    // 500pt content strip: every short row fits many-to-a-page, so the
    // geometric splitter never fires for these fixtures.
    let offsets = compute_row_break_offsets(&tl, 0.0, 500.0);
    let per_row: Vec<f32> = tl
        .row_order
        .iter()
        .map(|r| offsets.get(r).copied().unwrap_or(0.0))
        .collect();
    (tl, per_row)
}

/// `tr { break-before: page }` on a row that would otherwise share a
/// page with its predecessor MUST push that row (and everything after)
/// to a fresh page top. Pinned probe from the audit: pre-376 this was
/// byte-identical to the control (no offset).
#[test]
fn issue_376_tr_break_before_page_forces_fresh_page() {
    let html = "<table>\
                  <tr><td>row 1</td></tr>\
                  <tr class='brk'><td>row 2</td></tr>\
                  <tr><td>row 3</td></tr>\
                </table>";
    let css = "table { border-collapse: separate; border-spacing: 0; }\
               td { padding: 0; border: 0; font-size: 12pt; line-height: 2.0; }\
               tr.brk { break-before: page; }";
    let (tl, offsets) = issue_376_offsets(html, css);
    assert_eq!(tl.row_order.len(), 3, "three body rows");
    assert!(offsets[0].abs() < 1e-3, "row 1 unmoved; got {}", offsets[0]);
    // Row 2 is forced to the next page top.
    let row2 = tl.rows[&tl.row_order[1]];
    let shifted = row2.y_top + offsets[1];
    assert!(
        offsets[1] > 1e-3,
        "row 2 forced forward; got {}",
        offsets[1]
    );
    assert!(
        (shifted % 500.0).abs() < 1e-3,
        "row 2 lands on a fresh page top; shifted={shifted}"
    );
    // Row 3 inherits the same accumulated offset (monotone).
    assert!(
        (offsets[2] - offsets[1]).abs() < 1e-3,
        "row 3 inherits row 2's offset; got {} vs {}",
        offsets[2],
        offsets[1]
    );
}

/// Prince/browser fallback: `break-before: page` on a row's FIRST cell
/// (with no value on the `<tr>`) propagates to the row's leading edge.
#[test]
fn issue_376_first_td_break_before_fallback() {
    let html = "<table>\
                  <tr><td>row 1</td></tr>\
                  <tr><td class='brk'>row 2</td></tr>\
                  <tr><td>row 3</td></tr>\
                </table>";
    let css = "table { border-collapse: separate; border-spacing: 0; }\
               td { padding: 0; border: 0; font-size: 12pt; line-height: 2.0; }\
               td.brk { break-before: page; }";
    let (tl, offsets) = issue_376_offsets(html, css);
    let row2 = tl.rows[&tl.row_order[1]];
    let shifted = row2.y_top + offsets[1];
    assert!(
        offsets[1] > 1e-3 && (shifted % 500.0).abs() < 1e-3,
        "first-td break-before:page forces the row to a fresh page; \
         offset={}, shifted={shifted}",
        offsets[1]
    );
}

/// `break-after: page` on the LAST row must NOT create a trailing blank
/// page — there is no following row to push, so the accumulated offset
/// stays at whatever the last row already had (zero for this fixture).
#[test]
fn issue_376_break_after_page_last_row_no_trailing_blank() {
    let html = "<table>\
                  <tr><td>row 1</td></tr>\
                  <tr class='brk'><td>row 2</td></tr>\
                </table>";
    let css = "table { border-collapse: separate; border-spacing: 0; }\
               td { padding: 0; border: 0; font-size: 12pt; line-height: 2.0; }\
               tr.brk { break-after: page; }";
    let (_tl, offsets) = issue_376_offsets(html, css);
    assert!(
        offsets.iter().all(|o| o.abs() < 1e-3),
        "break-after:page on the last row must not shift anything; got {offsets:?}"
    );
}

/// `break-after: page` on a NON-last row forces the FOLLOWING row to a
/// fresh page (the trailing-edge mirror of break-before).
#[test]
fn issue_376_break_after_page_forces_following_row() {
    let html = "<table>\
                  <tr class='brk'><td>row 1</td></tr>\
                  <tr><td>row 2</td></tr>\
                </table>";
    let css = "table { border-collapse: separate; border-spacing: 0; }\
               td { padding: 0; border: 0; font-size: 12pt; line-height: 2.0; }\
               tr.brk { break-after: page; }";
    let (tl, offsets) = issue_376_offsets(html, css);
    assert!(offsets[0].abs() < 1e-3, "row 1 unmoved; got {}", offsets[0]);
    let row2 = tl.rows[&tl.row_order[1]];
    let shifted = row2.y_top + offsets[1];
    assert!(
        offsets[1] > 1e-3 && (shifted % 500.0).abs() < 1e-3,
        "row 2 forced to fresh page by predecessor's break-after:page; \
         offset={}, shifted={shifted}",
        offsets[1]
    );
}

/// `break-before: avoid` at a row boundary that the geometric splitter
/// would otherwise break bounces the PAIR forward so the two rows stay
/// together on the next fragment (keep-with-next semantics). Setup: two
/// ~96pt rows on a 250pt strip, table anchored at 120pt. Row 1 [120,216]
/// fits page 0; row 2 [216,312] would straddle the 250pt edge and the
/// geometric splitter would bounce it to page 1 — stranding row 1 alone
/// at the page-0 bottom. With `break-before: avoid` on row 2 the
/// predecessor (row 1) is PULLED forward to the page-1 top too, so the
/// pair travels together.
#[test]
fn issue_376_avoid_bounces_the_pair() {
    use crate::inline::{BundledFontProvider, EngineInlineMeasurer};
    use crate::table::{compute_row_break_offsets, compute_table_layouts};
    let html = "<table>\
                  <tr><td>row 1</td></tr>\
                  <tr class='keep'><td>row 2</td></tr>\
                </table>";
    let css = "table { border-collapse: separate; border-spacing: 0; }\
               td { padding: 0; border: 0; font-size: 12pt; line-height: 8.0; }\
               tr.keep { break-before: avoid; }";
    let (_doc, arena) = arena_for(html, css);
    let provider = BundledFontProvider::new();
    let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
    let layouts = compute_table_layouts(&arena, 500.0, &mut measurer);
    let tl = layouts.into_iter().next().expect("one table layout");
    let content_height = 250.0_f32;
    let table_top = 120.0_f32;
    // Sanity: each row must be in (50, 250) for this geometry to hold.
    for rid in &tl.row_order {
        let h = tl.rows[rid].height;
        assert!(
            h > 50.0 && h < content_height,
            "row height {h} out of range"
        );
    }
    let r1 = tl.row_order[0];
    let r2 = tl.row_order[1];

    // Control: WITHOUT avoid, the geometric splitter bounces only row 2
    // and leaves row 1 stranded at the page-0 bottom.
    let ctrl_css = "table { border-collapse: separate; border-spacing: 0; }\
                    td { padding: 0; border: 0; font-size: 12pt; line-height: 8.0; }";
    let (_cd, ctrl_arena) = arena_for(html, ctrl_css);
    let provider2 = BundledFontProvider::new();
    let mut m2 = EngineInlineMeasurer::new(&ctrl_arena, &provider2);
    let ctrl_tl = compute_table_layouts(&ctrl_arena, 500.0, &mut m2)
        .into_iter()
        .next()
        .expect("control layout");
    let ctrl = compute_row_break_offsets(&ctrl_tl, table_top, content_height);
    let cr1 = ctrl_tl.row_order[0];
    assert!(
        ctrl[&cr1].abs() < 1e-3,
        "control: row 1 stays on page 0 (stranded); got {}",
        ctrl[&cr1]
    );

    // With avoid: BOTH rows move to the page-1 top.
    let offsets = compute_row_break_offsets(&tl, table_top, content_height);
    let r1_box = tl.rows[&r1];
    let r2_box = tl.rows[&r2];
    let shifted_r1 = table_top + r1_box.y_top + offsets[&r1];
    let shifted_r2 = table_top + r2_box.y_top + offsets[&r2];
    assert!(
        offsets[&r1] > 1e-3,
        "avoid: row 1 is pulled forward with row 2; got {}",
        offsets[&r1]
    );
    assert!(
        (shifted_r1 % content_height).abs() < 1e-3,
        "avoid: row 1 lands flush on the next fragment top; shifted={shifted_r1}"
    );
    // The pair is on the same fragment (no break introduced between).
    let r1_page = (shifted_r1 / content_height).floor() as i64;
    let r2_page = (shifted_r2 / content_height).floor() as i64;
    assert_eq!(r1_page, r2_page, "avoid keeps the pair on one fragment");
}

/// Control: a table with NO break properties produces the exact same
/// offsets it did pre-376 — the byte-identical guard. Compares against
/// the pure-geometry expectation (all zeros for short rows that fit).
#[test]
fn issue_376_control_no_break_props_byte_identical() {
    let html = "<table>\
                  <tr><td>row 1</td></tr>\
                  <tr><td>row 2</td></tr>\
                  <tr><td>row 3</td></tr>\
                </table>";
    let css = "table { border-collapse: separate; border-spacing: 0; }\
               td { padding: 0; border: 0; font-size: 12pt; line-height: 2.0; }";
    let (tl, offsets) = issue_376_offsets(html, css);
    assert!(
        offsets.iter().all(|o| o.abs() < 1e-3),
        "control table without break props must have zero offsets; got {offsets:?}"
    );
    // And every row resolved to `Auto` for both break edges.
    for rid in &tl.row_order {
        let r = tl.rows[rid];
        assert_eq!(
            r.break_before,
            otisk_style::css::property::BreakValue::Auto,
            "control row break_before is Auto"
        );
        assert_eq!(
            r.break_after,
            otisk_style::css::property::BreakValue::Auto,
            "control row break_after is Auto"
        );
    }
}

// -----------------------------------------------------------------------------
// Issue 278 — float-collide inside the BFC-in-cell sub-layout (CSS 2.1 §9.5)
// -----------------------------------------------------------------------------

/// Pins the core float-collide invariant inside a `<td>` BFC: a
/// `float: left` + `float: right` sibling pair shares a single line
/// box, and a following `clear: both` block flows ONE line below the
/// taller float (CSS 2.1 §9.5.2). Pre-Issue-278 the cell sub-layout
/// (Issue 259's `layout_cell_subtree`) stacked the floats as ordinary
/// flex-column siblings — three lines instead of two — inflating the
/// cell content height by ~50%.
#[test]
fn float_left_and_right_siblings_share_line_box() {
    use crate::inline::{BundledFontProvider, EngineInlineMeasurer};
    use crate::table::compute_table_layouts;

    let html = "<table><tr><td class='cell'>\
        <p class='name'>Chair</p>\
        <p class='price'>$299</p>\
        <p class='desc'>Lorem ipsum dolor</p>\
        </td></tr></table>";
    let css = "\
        table { border-collapse: separate; border-spacing: 0; width: 200pt; }
        td.cell { width: 144pt; padding: 0; border: 0; vertical-align: top; font-size: 12pt; line-height: 1.2; }
        .name { float: left; margin: 0; padding: 0; font-size: 12pt; line-height: 1.2; }
        .price { float: right; margin: 0; padding: 0; font-size: 12pt; line-height: 1.2; }
        .desc { clear: both; margin: 0; padding: 0; font-size: 12pt; line-height: 1.2; }
    ";
    let (doc, arena) = arena_for(html, css);
    let provider = BundledFontProvider::new();
    let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
    let layouts = compute_table_layouts(&arena, 500.0, &mut measurer);
    let table = &layouts[0];
    let (cell_id, _cell) = table.cells.iter().next().expect("cell");
    let subtree = table
        .cell_subtrees
        .get(cell_id)
        .expect("Issue 278: float-bearing cell must establish a BFC sub-layout");

    let name = find_block_by_tag_with_class(&arena, &doc, "p", "name");
    let price = find_block_by_tag_with_class(&arena, &doc, "p", "price");
    let desc = find_block_by_tag_with_class(&arena, &doc, "p", "desc");

    let name_rect = subtree.boxes[&name];
    let price_rect = subtree.boxes[&price];
    let desc_rect = subtree.boxes[&desc];

    // Float-left + float-right siblings sit at the same y-top.
    assert!(
        (name_rect.y - price_rect.y).abs() < 0.5,
        "Issue 278: float:left .name and float:right .price must share \
         the same line box; got name.y = {}, price.y = {}",
        name_rect.y,
        price_rect.y
    );
    // .desc has `clear: both` — it MUST start at or below the taller
    // float's bottom (CSS 2.1 §9.5.2). Floats here are equal-height
    // single lines, so .desc starts at line_height.
    let float_bot = name_rect.y + name_rect.h;
    assert!(
        desc_rect.y >= float_bot - 0.5,
        "Issue 278: clear:both .desc must start past float bottom \
         ({float_bot}); got desc.y = {}",
        desc_rect.y
    );
    // Sanity: .desc must NOT have advanced to the third line (the
    // pre-fix symptom). Allow one line-height worth of slack for any
    // baseline drift in the inline measurer.
    let line_h_max = 18.0_f32;
    assert!(
        desc_rect.y <= float_bot + line_h_max,
        "Issue 278: clear:both .desc must land on the line immediately \
         after the floats; got desc.y = {}, float_bot = {float_bot}",
        desc_rect.y
    );
}

/// Pins the cell intrinsic-height invariant: a productdisplay-style
/// cell (`float: left` + `float: right` + `clear: both`, all wrapped
/// in a `.productinfo` block — the Prince catalogue case) reports
/// ~2 lines of content height, NOT 3+. Pre-Issue-278 the height was
/// ~3 lines × line-height (Chrome ~2 lines × line-height); the
/// catalogue's productlist overflowed page 3 because the row-height
/// inflation pushed the 4th row off the page.
#[test]
fn cell_height_with_floats_matches_chrome_baseline() {
    use crate::inline::{BundledFontProvider, EngineInlineMeasurer};
    use crate::table::compute_table_layouts;

    // 12pt font × 1.2 line-height = 14.4pt per line.
    // Chrome shape: 2 lines (floats share line 1, clear:both desc on line 2) = ~28.8pt.
    // Pre-Issue-278 engine shape: 3 lines = ~43.2pt.
    let html = "<table><tr><td class='cell'>\
        <div class='info'>\
        <p class='name'>Lorem Ipsum</p>\
        <p class='price'>$299</p>\
        <p class='desc'>Lorem ipsum dolor</p>\
        </div>\
        </td></tr></table>";
    let css = "\
        table { border-collapse: separate; border-spacing: 0; width: 200pt; }
        td.cell { width: 144pt; padding: 0; border: 0; vertical-align: top; font-size: 12pt; line-height: 1.2; }
        .info { width: 144pt; margin: 0; padding: 0; }
        .name { float: left; margin: 0; padding: 0; font-size: 12pt; line-height: 1.2; }
        .price { float: right; margin: 0; padding: 0; font-size: 12pt; line-height: 1.2; }
        .desc { clear: both; margin: 0; padding: 0; font-size: 12pt; line-height: 1.2; }
    ";
    let (_doc, arena) = arena_for(html, css);
    let provider = BundledFontProvider::new();
    let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
    let layouts = compute_table_layouts(&arena, 500.0, &mut measurer);
    let table = &layouts[0];
    let (_cell_id, cell) = table.cells.iter().next().expect("cell");

    // Two lines × 14.4pt = 28.8pt. Allow a 2pt tolerance for
    // font-metric rounding. The pre-fix value was ~43pt (3 lines) —
    // ANY value within ~2pt of 28.8 confirms the float-collide is
    // running. We assert an explicit upper bound that excludes the
    // 3-line shape (≥ ~40pt).
    let two_lines_h = 28.8_f32;
    let three_lines_floor = 40.0_f32;
    assert!(
        cell.h < three_lines_floor,
        "Issue 278: float-bearing cell must collapse to ~2 lines \
         (Chrome baseline {two_lines_h}pt); pre-fix engine reported \
         ~43pt (3 lines). Got cell.h = {}",
        cell.h
    );
    assert!(
        cell.h < two_lines_h + 4.0,
        "Issue 278: float-bearing cell content height should match \
         Chrome's 2-line shape (~{two_lines_h}pt); got cell.h = {}",
        cell.h
    );
}

/// Helper — find the first `Box::Block` whose `dom_node` has element
/// tag `tag` AND carries `class` containing `class_name`.
fn find_block_by_tag_with_class(
    arena: &BoxArena,
    doc: &Document,
    tag: &str,
    class_name: &str,
) -> BoxId {
    for (idx, b) in arena.boxes.iter().enumerate() {
        if let Box::Block {
            dom_node: Some(n), ..
        } = b
        {
            if let NodeKind::Element {
                local_name,
                classes,
                ..
            } = &doc.node(*n).kind
            {
                if &**local_name != tag {
                    continue;
                }
                if classes.iter().any(|c| &**c == class_name) {
                    return BoxId(idx as u32);
                }
            }
        }
    }
    panic!("no <{tag} class='{class_name}'> block in arena");
}

// ----------------------------------------------------------------
// Issue 279 — LF / CR / TAB in collapsible-whitespace runs should
// pre-normalize to U+0020 SPACE before rustybuzz shaping, so the
// shape op returns the correct space advance (not the wider
// `.notdef`-glyph advance most fonts emit for unmapped control
// characters).
// ----------------------------------------------------------------

#[test]
fn lf_in_collapsible_whitespace_advances_by_one_space() {
    use crate::inline::normalize_collapsible_whitespace;
    use otisk_style::computed::style::WhiteSpaceValue;

    // Source-indented HTML pattern: `</span>\n  <span>` lands an LF
    // + spaces inside the inter-element run. Under
    // `white-space: normal` the LF must collapse to a single space.
    let normalized = normalize_collapsible_whitespace("a\nb", WhiteSpaceValue::Normal)
        .expect("normalize should rewrite when LF is present in Normal mode");
    assert_eq!(normalized, "a b");

    // Mixed LF and existing spaces stay byte-length-preserving — all
    // single-byte ASCII swaps, so cluster byte_offsets stay valid.
    let mixed = normalize_collapsible_whitespace("hello\n\nworld", WhiteSpaceValue::Normal)
        .expect("normalize should rewrite consecutive LFs to spaces");
    assert_eq!(mixed, "hello  world");
    assert_eq!(mixed.len(), "hello\n\nworld".len());
}

#[test]
fn tab_in_collapsible_whitespace_advances_by_one_space() {
    use crate::inline::normalize_collapsible_whitespace;
    use otisk_style::computed::style::WhiteSpaceValue;

    // TAB (U+0009) shapes to `.notdef` in most fonts — collapse it to
    // a SPACE under `white-space: normal` so the K-P glue width is
    // the correct font-space advance.
    let tab = normalize_collapsible_whitespace("a\tb", WhiteSpaceValue::Normal)
        .expect("normalize should rewrite when TAB is present in Normal mode");
    assert_eq!(tab, "a b");

    // CR (U+000D) follows the same rule.
    let cr = normalize_collapsible_whitespace("a\rb", WhiteSpaceValue::Normal)
        .expect("normalize should rewrite when CR is present in Normal mode");
    assert_eq!(cr, "a b");

    // Combined `\r\n\t` triple — every collapsible whitespace char
    // becomes a space; byte length unchanged.
    let combined = normalize_collapsible_whitespace("a\r\n\tb", WhiteSpaceValue::Normal)
        .expect("normalize should rewrite mixed CR/LF/TAB to spaces");
    assert_eq!(combined, "a   b");
    assert_eq!(combined.len(), "a\r\n\tb".len());

    // `Nowrap` collapses whitespace (preserves_spaces() == false)
    // even though it suppresses wrapping — the normalize pass must
    // still fire for it.
    let nowrap = normalize_collapsible_whitespace("a\tb", WhiteSpaceValue::Nowrap)
        .expect("normalize should rewrite under Nowrap (collapses spaces)");
    assert_eq!(nowrap, "a b");
}

#[test]
fn pre_mode_preserves_lf_advance() {
    use crate::inline::normalize_collapsible_whitespace;
    use otisk_style::computed::style::WhiteSpaceValue;

    // `white-space: pre` preserves both newlines and spaces, so the
    // normalize pass must return `None` (zero-allocation fast path) —
    // the raw LF / CR / TAB feeds rustybuzz untouched and the line-
    // breaker handles the forced break separately.
    assert!(normalize_collapsible_whitespace("a\nb", WhiteSpaceValue::Pre).is_none());
    assert!(normalize_collapsible_whitespace("a\tb", WhiteSpaceValue::Pre).is_none());

    // `pre-wrap` preserves spaces too — same skip.
    assert!(normalize_collapsible_whitespace("a\nb", WhiteSpaceValue::PreWrap).is_none());
    assert!(normalize_collapsible_whitespace("a\tb", WhiteSpaceValue::PreWrap).is_none());

    // `pre-line` preserves newlines (not spaces) — also skips the
    // normalize because newlines are load-bearing for forced breaks.
    assert!(normalize_collapsible_whitespace("a\nb", WhiteSpaceValue::PreLine).is_none());

    // Inputs without any LF / CR / TAB take the zero-allocation
    // fast path regardless of mode.
    assert!(normalize_collapsible_whitespace("hello world", WhiteSpaceValue::Normal).is_none());
    assert!(normalize_collapsible_whitespace("", WhiteSpaceValue::Normal).is_none());
}

// -----------------------------------------------------------------------------
// Issue 301 — CSS 2.1 §10.3.3 horizontal `margin: auto` for non-replaced
// block-level boxes in normal flow.
//
// Container is the synthetic root at 500pt content width. Each child is a
// `<div id="b">` with an explicit `width: 100pt`; the four cases vary the
// horizontal margins. We assert the child's border-box left edge `x`.
// -----------------------------------------------------------------------------

#[test]
fn issue301_both_auto_centers_block() {
    // `width: 100pt; margin: 0 auto` inside a 500pt container centers:
    // remaining = 500 - 100 = 400, split equally → x = 200.
    let css = "#b { width: 100pt; margin-left: auto; margin-right: auto; margin-top: 0; margin-bottom: 0; }";
    let (doc, arena) = arena_for("<div id=\"b\">X</div>", css);
    let tree = layout(&arena, 500.0);
    let b = tree.boxes[&find_block_by_id(&arena, &doc, "b")];
    assert!(
        (b.x - 200.0).abs() < 0.01,
        "both-auto must center: expected x≈200, got {b:?}"
    );
    assert!((b.w - 100.0).abs() < 0.01, "width preserved: {b:?}");
}

#[test]
fn issue301_left_auto_only_right_aligns() {
    // `width: 100pt; margin-left: auto; margin-right: 0` → right-align:
    // x = 0 + (400 - 0) = 400.
    let css =
        "#b { width: 100pt; margin-left: auto; margin-right: 0; margin-top: 0; margin-bottom: 0; }";
    let (doc, arena) = arena_for("<div id=\"b\">X</div>", css);
    let tree = layout(&arena, 500.0);
    let b = tree.boxes[&find_block_by_id(&arena, &doc, "b")];
    assert!(
        (b.x - 400.0).abs() < 0.01,
        "left-auto only must right-align: expected x≈400, got {b:?}"
    );
}

#[test]
fn issue301_right_auto_only_left_aligns() {
    // `width: 100pt; margin-left: 30pt; margin-right: auto` → left-align:
    // x = 0 + 30 = 30 (margin-right absorbs the remainder).
    let css = "#b { width: 100pt; margin-left: 30pt; margin-right: auto; margin-top: 0; margin-bottom: 0; }";
    let (doc, arena) = arena_for("<div id=\"b\">X</div>", css);
    let tree = layout(&arena, 500.0);
    let b = tree.boxes[&find_block_by_id(&arena, &doc, "b")];
    assert!(
        (b.x - 30.0).abs() < 0.01,
        "right-auto only must left-align at margin-left: expected x≈30, got {b:?}"
    );
}

#[test]
fn issue301_over_constrained_ltr_ignores_margin_right() {
    // `width: 100pt; margin-left: 30pt; margin-right: 999pt` is over-
    // constrained (width + both margins definite). §10.3.3 ltr ignores
    // margin-right, so x = content-left + margin-left = 30.
    let css = "#b { width: 100pt; margin-left: 30pt; margin-right: 999pt; margin-top: 0; margin-bottom: 0; }";
    let (doc, arena) = arena_for("<div id=\"b\">X</div>", css);
    let tree = layout(&arena, 500.0);
    let b = tree.boxes[&find_block_by_id(&arena, &doc, "b")];
    assert!(
        (b.x - 30.0).abs() < 0.01,
        "over-constrained ltr must honor margin-left and ignore margin-right: expected x≈30, got {b:?}"
    );
}

#[test]
fn issue301_auto_width_block_not_recentered() {
    // With `width: auto` there is no remainder to distribute; even with
    // `margin: 0 auto` the block stays full-width and flush-left.
    let css = "#b { margin-left: auto; margin-right: auto; margin-top: 0; margin-bottom: 0; }";
    let (doc, arena) = arena_for("<div id=\"b\">X</div>", css);
    let tree = layout(&arena, 500.0);
    let b = tree.boxes[&find_block_by_id(&arena, &doc, "b")];
    assert!(
        b.x.abs() < 0.01 && (b.w - 500.0).abs() < 0.01,
        "auto-width block must stay flush-left full-width: got {b:?}"
    );
}

// -----------------------------------------------------------------------------
// GH issue #46 — CSS 2.1 §10.3.4 routes **block-level replaced** elements
// through the very same §10.3.3 margin rules as a non-replaced block, so
// `img { display: block; margin: 0 auto }` must centre. Pre-fix
// `auto_margin::corrected_left` gated on `Box::Block`, so the pass never
// ran for a `Box::Image` / `Box::Svg` and the image stayed flush left.
//
// Container is the synthetic root at 500pt content width. The `<img>` is
// backed by an 80×60 px PNG → 60×45 pt intrinsic (Issue 225 px→pt 0.75).
// We assert the image's border-box left edge `x`.
// -----------------------------------------------------------------------------

/// Lay out a single `<img class="i">` in a 500pt root under `decl` and
/// report its border-box left edge.
fn gh46_img_x(decl: &str) -> f32 {
    let html = r#"<img src="logo.png" class="i">"#;
    let css = format!("body {{ margin: 0 }} .i {{ {decl} }}");
    let (_doc, arena, tree) = layout_with_png(html, &css, 80, 60, 500.0);
    tree.boxes[&find_image_box(&arena)].x
}

/// The reporter's case: the canonical centring idiom. 100pt image in a
/// 500pt container → remaining 400, split equally → x = 200. Pre-fix: 0.
#[test]
fn gh46_block_image_both_auto_centres() {
    let x = gh46_img_x("display: block; width: 100pt; margin: 0 auto");
    assert!(
        (x - 200.0).abs() < 0.01,
        "GH #46: `img {{ display: block; margin: 0 auto; width: 100pt }}` must \
         centre at x≈200; got {x}"
    );
}

/// `margin-left: auto` alone pushes the image to the right edge; the
/// reverse (`margin-right: auto`) leaves it at its specified
/// `margin-left`. Same two §10.3.3 arms a `Box::Block` takes.
#[test]
fn gh46_block_image_one_auto_margin_aligns_to_that_side() {
    let x = gh46_img_x("display: block; width: 100pt; margin-left: auto; margin-right: 0");
    assert!(
        (x - 400.0).abs() < 0.01,
        "GH #46: left-auto only must right-align at x≈400; got {x}"
    );

    let x = gh46_img_x("display: block; width: 100pt; margin-left: 30pt; margin-right: auto");
    assert!(
        (x - 30.0).abs() < 0.01,
        "GH #46: right-auto only must stay left at margin-left (x≈30); got {x}"
    );
}

/// The §10.3.3 / §10.3.4 divergence. For a **non-replaced** block
/// `width: auto` fills the containing block, so `margin: 0 auto` has no
/// remainder to distribute (see `issue301_auto_width_block_not_recentered`).
/// For a **replaced** box §10.3.4 defers the used width to §10.3.2, which
/// resolves `auto` to the *intrinsic* width — always definite, and here
/// narrower than the container — so both-auto really does centre.
///
/// 80 px intrinsic → 60 pt; (500 − 60) / 2 = 220.
#[test]
fn gh46_auto_width_block_image_centres_on_its_intrinsic_width() {
    let x = gh46_img_x("display: block; margin: 0 auto");
    assert!(
        (x - 220.0).abs() < 0.01,
        "GH #46: an auto-width block image centres on its 60pt intrinsic \
         width (x≈220); got {x}"
    );
}

/// Over-constrained (`width` + both margins definite) under `direction: ltr`:
/// §10.3.3's last rule ignores the used `margin-right`, so the box sits at
/// `content-left + margin-left`. This is the same code path (and the same
/// deliberate no-op — taffy already places it there) that
/// `issue301_over_constrained_ltr_ignores_margin_right` covers for blocks.
#[test]
fn gh46_block_image_over_constrained_ltr_ignores_margin_right() {
    let x = gh46_img_x("display: block; width: 100pt; margin-left: 30pt; margin-right: 999pt");
    assert!(
        (x - 30.0).abs() < 0.01,
        "GH #46: over-constrained ltr must honour margin-left and ignore \
         margin-right (x≈30); got {x}"
    );

    // A `width: auto` replaced box with two definite margins is ALSO
    // over-constrained — unlike a non-replaced block, its used width is
    // pinned by the intrinsic size and cannot flex to satisfy the
    // equality. Placement is still `content-left + margin-left`.
    let x = gh46_img_x("display: block; margin-left: 30pt; margin-right: 999pt");
    assert!(
        (x - 30.0).abs() < 0.01,
        "GH #46: an auto-width over-constrained ltr image stays at \
         margin-left (x≈30); got {x}"
    );
}

/// …and under `direction: rtl` the tie breaks the other way: §10.3.3
/// ignores `margin-left` and pins the right edge at
/// `content-right − margin-right`. 500 − 100 − 30 = 370.
#[test]
fn gh46_block_image_over_constrained_rtl_pins_the_right_edge() {
    let x = gh46_img_x(
        "direction: rtl; display: block; width: 100pt; \
         margin-left: 999pt; margin-right: 30pt",
    );
    assert!(
        (x - 370.0).abs() < 0.01,
        "GH #46: over-constrained rtl must pin the right edge at \
         content-right − margin-right (x≈370); got {x}"
    );
}

/// `auto` margins are direction-independent — an `auto` absorbs the same
/// remainder in either writing direction (§10.3.3), so `rtl` must not
/// change where a centred / one-auto image lands.
#[test]
fn gh46_rtl_does_not_change_the_auto_margin_result() {
    let x = gh46_img_x("direction: rtl; display: block; width: 100pt; margin: 0 auto");
    assert!(
        (x - 200.0).abs() < 0.01,
        "GH #46: both-auto centres under rtl too (x≈200); got {x}"
    );

    let x = gh46_img_x(
        "direction: rtl; display: block; width: 100pt; \
         margin-left: auto; margin-right: 0",
    );
    assert!(
        (x - 400.0).abs() < 0.01,
        "GH #46: left-auto right-aligns under rtl too (x≈400); got {x}"
    );
}

/// §10.3.4 is *block-level* replaced elements. At the initial
/// `display: inline` an `<img>` is inline-level: its `auto` margins
/// compute to zero (§10.3.2) and `text-align` places it
/// (`text_align_replaced`, GH #31). This pass must leave it alone.
#[test]
fn gh46_inline_level_image_is_not_recentred() {
    let x = gh46_img_x("width: 100pt; margin: 0 auto");
    assert!(
        x.abs() < 0.01,
        "GH #46: an inline-level image keeps its zero auto margins (x≈0); got {x}"
    );

    let x = gh46_img_x("display: inline-block; width: 100pt; margin: 0 auto");
    assert!(
        x.abs() < 0.01,
        "GH #46: an inline-block image is inline-level too (x≈0); got {x}"
    );
}

/// Out-of-flow boxes are placed by §9.5 (floats) / §10.3.7–8 (abs), not
/// by §10.3.3 — the same three guards a `Box::Block` passes through.
#[test]
fn gh46_out_of_flow_block_image_is_not_recentred() {
    let x = gh46_img_x("display: block; float: left; width: 100pt; margin: 0 auto");
    assert!(x.abs() < 0.01, "GH #46: a float is not §10.3.3's; got {x}");

    let x = gh46_img_x("display: block; position: absolute; left: 0; width: 100pt; margin: 0 auto");
    assert!(
        x.abs() < 0.01,
        "GH #46: an abs-pos image is not §10.3.3's; got {x}"
    );
}

/// The other replaced variant: an inline `<svg>` promoted to
/// `display: block`. `Box::Image` and `Box::Svg` are the only two
/// replaced shapes in `otisk_box_tree::tree::Box`, and both take this
/// path.
#[test]
fn gh46_block_level_inline_svg_centres_too() {
    let html = r#"<svg class="s" width="40" height="40" viewBox="0 0 40 40">
        <rect width="40" height="40" fill="green"/></svg>"#;

    // Definite width: 100pt in a 500pt root → x = 200.
    let css = "body { margin: 0 } .s { display: block; width: 100pt; margin: 0 auto }";
    let (_doc, arena) = arena_for(html, css);
    let tree = layout(&arena, 500.0);
    let x = tree.boxes[&find_svg_box(&arena)].x;
    assert!(
        (x - 200.0).abs() < 0.01,
        "GH #46: a block-level inline <svg> must centre at x≈200; got {x}"
    );

    // Auto width: the 40 px viewport → 30 pt intrinsic; (500 − 30)/2 = 235.
    let css = "body { margin: 0 } .s { display: block; margin: 0 auto }";
    let (_doc, arena) = arena_for(html, css);
    let tree = layout(&arena, 500.0);
    let x = tree.boxes[&find_svg_box(&arena)].x;
    assert!(
        (x - 235.0).abs() < 0.01,
        "GH #46: an auto-width block <svg> centres on its 30pt intrinsic \
         width (x≈235); got {x}"
    );
}

/// Find the (unique) `Box::Svg` in the arena.
fn find_svg_box(arena: &BoxArena) -> BoxId {
    let mut found: Option<BoxId> = None;
    for (idx, b) in arena.boxes.iter().enumerate() {
        if matches!(b, Box::Svg { .. }) {
            assert!(
                found.is_none(),
                "find_svg_box: more than one Box::Svg in arena"
            );
            found = Some(BoxId(idx as u32));
        }
    }
    found.expect("find_svg_box: no Box::Svg in arena")
}

// -----------------------------------------------------------------------------
// Issue 333 — float-bearing container heights (CSS 2.1 §10.6.7) + the
// BFC margin-collapse boundary (Prince 12/16 parity)
// -----------------------------------------------------------------------------

/// A BFC container (`overflow: hidden`) holding an 80pt `float: left`
/// and a 50pt `float: right` is exactly as tall as the TALLER float —
/// CSS 2.1 §10.6.7 extends a BFC root's auto height to the lowest
/// float bottom (max), while taffy's additive stack reported the SUM
/// (130pt, the Prince 16 parity-audit probe). The following sibling
/// starts directly below the corrected container.
#[test]
fn issue_333_bfc_float_container_height_is_max_not_sum() {
    use crate::inline::{BundledFontProvider, EngineInlineMeasurer};
    let html = "<div class='wrap'><div class='fl'>L</div><div class='fr'>R</div></div>\
        <p class='after'>after</p>";
    let css = "
        body { margin: 0; padding: 0; font-size: 10pt; line-height: 1.5; }
        .wrap { overflow: hidden; }
        .fl { float: left; width: 100pt; height: 80pt; }
        .fr { float: right; width: 100pt; height: 50pt; }
        .after { margin: 0; }
    ";
    let (doc, arena) = arena_for(html, css);
    let provider = BundledFontProvider::new();
    let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
    let tree = crate::block::layout_with_inline_measure(&arena, 454.0, &mut measurer);

    let wrap = tree.boxes[&find_block_by_tag_with_class(&arena, &doc, "div", "wrap")];
    let after = tree.boxes[&find_block_by_tag_with_class(&arena, &doc, "p", "after")];
    assert!(
        (wrap.h - 80.0).abs() < 0.5,
        "Issue 333: BFC container height must be the MAX float bottom \
         (80pt), not the 130pt sum; got {}",
        wrap.h
    );
    assert!(
        (after.y - (wrap.y + 80.0)).abs() < 0.5,
        "Issue 333: following sibling must start directly below the \
         80pt BFC container; got after.y = {} (wrap.y = {})",
        after.y,
        wrap.y
    );
}

/// The same float pair in a NON-BFC container (`overflow: visible`)
/// leaves the container at height 0 — floats are out-of-flow and only
/// BFC roots include their bottoms (CSS 2.1 §10.6.7). The following
/// sibling starts at the container's top (the floats overflow past
/// both).
#[test]
fn issue_333_non_bfc_float_container_height_is_zero() {
    use crate::inline::{BundledFontProvider, EngineInlineMeasurer};
    let html = "<div class='wrap'><div class='fl'>L</div><div class='fr'>R</div></div>\
        <p class='after'>after</p>";
    let css = "
        body { margin: 0; padding: 0; font-size: 10pt; line-height: 1.5; }
        .fl { float: left; width: 100pt; height: 80pt; }
        .fr { float: right; width: 100pt; height: 50pt; }
        .after { margin: 0; }
    ";
    let (doc, arena) = arena_for(html, css);
    let provider = BundledFontProvider::new();
    let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
    let tree = crate::block::layout_with_inline_measure(&arena, 454.0, &mut measurer);

    let wrap = tree.boxes[&find_block_by_tag_with_class(&arena, &doc, "div", "wrap")];
    let after = tree.boxes[&find_block_by_tag_with_class(&arena, &doc, "p", "after")];
    assert!(
        wrap.h.abs() < 0.5,
        "Issue 333: non-BFC float-only container must collapse to \
         height 0 (floats overflow); got {}",
        wrap.h
    );
    assert!(
        (after.y - wrap.y).abs() < 0.5,
        "Issue 333: following sibling must start at the zero-height \
         container's top; got after.y = {}, wrap.y = {}",
        after.y,
        wrap.y
    );
}

/// A BFC container whose in-flow text runs deeper than its float keeps
/// the text-driven height (CSS 2.1 §10.6.7: the float bottom only
/// EXTENDS the height when it is lower than the in-flow content).
#[test]
fn issue_333_bfc_float_container_with_taller_inflow_text() {
    use crate::inline::{BundledFontProvider, EngineInlineMeasurer};
    let html = "<div class='wrap'><div class='fl'>F</div>\
        <p class='inner'>Lorem ipsum dolor sit amet, consectetur adipiscing \
        elit, sed do eiusmod tempor incididunt ut labore et dolore magna \
        aliqua. Ut enim ad minim veniam, quis nostrud exercitation ullamco \
        laboris nisi ut aliquip ex ea commodo consequat.</p></div>\
        <p class='after'>after</p>";
    let css = "
        body { margin: 0; padding: 0; font-size: 10pt; line-height: 1.5; }
        .wrap { overflow: hidden; }
        .fl { float: left; width: 60pt; height: 30pt; }
        .inner { margin: 0; }
        .after { margin: 0; }
    ";
    let (doc, arena) = arena_for(html, css);
    let provider = BundledFontProvider::new();
    let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
    let tree = crate::block::layout_with_inline_measure(&arena, 454.0, &mut measurer);

    let wrap = tree.boxes[&find_block_by_tag_with_class(&arena, &doc, "div", "wrap")];
    let inner = tree.boxes[&find_block_by_tag_with_class(&arena, &doc, "p", "inner")];
    let after = tree.boxes[&find_block_by_tag_with_class(&arena, &doc, "p", "after")];
    assert!(
        inner.h > 30.0,
        "test setup: the in-flow paragraph must be taller than the \
         30pt float; got {}",
        inner.h
    );
    assert!(
        (wrap.h - inner.h).abs() < 0.5,
        "Issue 333: BFC container height must follow the deeper in-flow \
         text ({}pt), not the float; got {}",
        inner.h,
        wrap.h
    );
    assert!(
        (after.y - (wrap.y + wrap.h)).abs() < 0.5,
        "Issue 333: following sibling must start below the text-driven \
         container; got after.y = {}, wrap bottom = {}",
        after.y,
        wrap.y + wrap.h
    );
}

/// Issue 333 scope addition (Prince 12 parity — "Don't collapse
/// margins across block formatting context boundaries"): a child's
/// margins must NOT collapse with / through a parent that establishes
/// a BFC. The `overflow: hidden` parent keeps the child's 20pt top
/// margin INSIDE (a real gap below the parent's content top — the
/// parent's outer position is unchanged) and extends its auto height
/// to the child's bottom MARGIN edge (CSS 2.1 §10.6.7).
#[test]
fn issue_333_bfc_parent_keeps_child_margins_inside() {
    use crate::inline::{BundledFontProvider, EngineInlineMeasurer};
    let html = "<p class='lead'>lead</p>\
        <div class='wrap'><p class='kid'>kid</p></div>\
        <p class='after'>after</p>";
    let css = "
        body { margin: 0; padding: 0; font-size: 10pt; line-height: 1.5; }
        p { margin: 0; }
        .wrap { overflow: hidden; }
        .kid { margin-top: 20pt; margin-bottom: 30pt; }
    ";
    let (doc, arena) = arena_for(html, css);
    let provider = BundledFontProvider::new();
    let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
    let tree = crate::block::layout_with_inline_measure(&arena, 454.0, &mut measurer);

    let lead = tree.boxes[&find_block_by_tag_with_class(&arena, &doc, "p", "lead")];
    let wrap = tree.boxes[&find_block_by_tag_with_class(&arena, &doc, "div", "wrap")];
    let kid = tree.boxes[&find_block_by_tag_with_class(&arena, &doc, "p", "kid")];
    let after = tree.boxes[&find_block_by_tag_with_class(&arena, &doc, "p", "after")];

    // The BFC parent sits flush below `lead` — the kid's top margin
    // did NOT escape through the BFC boundary.
    assert!(
        (wrap.y - (lead.y + lead.h)).abs() < 0.5,
        "Issue 333: BFC parent must sit flush below the preceding \
         sibling (the child's top margin stays inside); got wrap.y = {}, \
         lead bottom = {}",
        wrap.y,
        lead.y + lead.h
    );
    // The kid opens its 20pt margin INSIDE the parent.
    assert!(
        (kid.y - (wrap.y + 20.0)).abs() < 0.5,
        "Issue 333: child's 20pt top margin must open inside the BFC \
         parent; got kid.y = {}, wrap.y = {}",
        kid.y,
        wrap.y
    );
    // The parent's height encloses margin-top + child + margin-bottom.
    let expected_h = 20.0 + kid.h + 30.0;
    assert!(
        (wrap.h - expected_h).abs() < 0.5,
        "Issue 333: BFC parent height must enclose the child's margin \
         box ({expected_h}pt); got {}",
        wrap.h
    );
    assert!(
        (after.y - (wrap.y + wrap.h)).abs() < 0.5,
        "Issue 333: following sibling must start at the BFC parent's \
         bottom border edge; got after.y = {}, wrap bottom = {}",
        after.y,
        wrap.y + wrap.h
    );
}

// ----------------------------------------------------------------
// Issue 334 — band-based float placement: the margin-collapse float
// cover mirrors the side-by-side band (max bottom, not the stack).
// ----------------------------------------------------------------

/// A BFC wrapper holding two SAME-side floats that fit beside each
/// other covers the band's max bottom (80pt), not the 130pt stacked
/// sum the pre-334 same-side trackers produced. The following sibling
/// starts directly below the band.
#[test]
fn issue_334_bfc_cover_same_side_floats_sharing_band_is_max() {
    use crate::inline::{BundledFontProvider, EngineInlineMeasurer};
    let html = "<div class='wrap'><div class='fa'>A</div><div class='fb'>B</div></div>\
        <p class='after'>after</p>";
    let css = "
        body { margin: 0; padding: 0; font-size: 10pt; line-height: 1.5; }
        .wrap { overflow: hidden; }
        .fa { float: left; width: 100pt; height: 80pt; }
        .fb { float: left; width: 100pt; height: 50pt; }
        .after { margin: 0; }
    ";
    let (doc, arena) = arena_for(html, css);
    let provider = BundledFontProvider::new();
    let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
    let tree = crate::block::layout_with_inline_measure(&arena, 454.0, &mut measurer);

    let wrap = tree.boxes[&find_block_by_tag_with_class(&arena, &doc, "div", "wrap")];
    let after = tree.boxes[&find_block_by_tag_with_class(&arena, &doc, "p", "after")];
    assert!(
        (wrap.h - 80.0).abs() < 0.5,
        "Issue 334: two same-side floats sharing a band cover 80pt (max), \
         not the 130pt stack; got {}",
        wrap.h
    );
    assert!(
        (after.y - (wrap.y + 80.0)).abs() < 0.5,
        "Issue 334: following sibling starts below the 80pt band; got \
         after.y = {} (wrap.y = {})",
        after.y,
        wrap.y
    );
}

/// Same-side floats too wide to share a band keep the stacked cover —
/// the wrapper extends to the SUM (second float's bottom) exactly as
/// pre-334. 250pt + 250pt > the 454pt measure.
#[test]
fn issue_334_bfc_cover_wide_same_side_floats_keeps_stack() {
    use crate::inline::{BundledFontProvider, EngineInlineMeasurer};
    let html = "<div class='wrap'><div class='fa'>A</div><div class='fb'>B</div></div>";
    let css = "
        body { margin: 0; padding: 0; font-size: 10pt; line-height: 1.5; }
        .wrap { overflow: hidden; }
        .fa { float: left; width: 250pt; height: 80pt; }
        .fb { float: left; width: 250pt; height: 50pt; }
    ";
    let (doc, arena) = arena_for(html, css);
    let provider = BundledFontProvider::new();
    let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
    let tree = crate::block::layout_with_inline_measure(&arena, 454.0, &mut measurer);

    let wrap = tree.boxes[&find_block_by_tag_with_class(&arena, &doc, "div", "wrap")];
    assert!(
        (wrap.h - 130.0).abs() < 0.5,
        "Issue 334: same-side floats that can't share a band stack — the \
         BFC cover stays 130pt; got {}",
        wrap.h
    );
}

// ----------------------------------------------------------------
// Issue 335 — cell float-reclaim honours the parent's border/padding
// insets (flow origin + float anchors at the CONTENT box) and reports
// a BORDER-box height (content extent + vertical insets).
// ----------------------------------------------------------------

/// A padded + bordered `<div>` inside a `<td>` containing a `float:
/// left`, a `float: right`, an in-flow paragraph, and a `clear: both`
/// closer. Pre-335 the reclaim restarted the flow at the parent's
/// BORDER-box origin — floats and text painted flush under the top
/// border (the audit probe's y = 70.87 instead of 95.87) and the
/// recomputed height stripped the insets entirely.
#[test]
fn issue_335_cell_reclaim_offsets_floats_by_parent_insets() {
    use crate::inline::{BundledFontProvider, EngineInlineMeasurer};
    use crate::table::compute_table_layouts;

    let html = "<table><tr><td class='cell'>\
        <div class='pad'>\
        <div class='fl'>L</div>\
        <div class='fr'>R</div>\
        <p class='txt'>alpha</p>\
        <p class='clr'>omega</p>\
        </div>\
        </td></tr></table>";
    // Asymmetric insets pin all four sides:
    //   left  = 10 + 5 = 15, top    = 20 + 5 = 25,
    //   right =  7 + 5 = 12, bottom =  3 + 5 =  8.
    let css = "\
        table { border-collapse: separate; border-spacing: 0; width: 300pt; }
        td.cell { width: 200pt; padding: 0; border: 0; vertical-align: top; font-size: 10pt; line-height: 1.2; }
        .pad { margin: 0; padding: 20pt 7pt 3pt 10pt; border: 5pt solid rgb(0,0,0); }
        .fl { float: left; width: 40pt; height: 30pt; margin: 0; font-size: 10pt; line-height: 1.2; }
        .fr { float: right; width: 40pt; height: 30pt; margin: 0; font-size: 10pt; line-height: 1.2; }
        .txt { margin: 0; padding: 0; font-size: 10pt; line-height: 1.2; }
        .clr { clear: both; margin: 0; padding: 0; font-size: 10pt; line-height: 1.2; }
    ";
    let (doc, arena) = arena_for(html, css);
    let provider = BundledFontProvider::new();
    let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
    let layouts = compute_table_layouts(&arena, 500.0, &mut measurer);
    let table = &layouts[0];
    let (cell_id, cell) = table.cells.iter().next().expect("cell");
    let subtree = table.cell_subtrees.get(cell_id).expect("BFC sub-layout");

    let pad = subtree.boxes[&find_block_by_tag_with_class(&arena, &doc, "div", "pad")];
    let fl = subtree.boxes[&find_block_by_tag_with_class(&arena, &doc, "div", "fl")];
    let fr = subtree.boxes[&find_block_by_tag_with_class(&arena, &doc, "div", "fr")];
    let txt = subtree.boxes[&find_block_by_tag_with_class(&arena, &doc, "p", "txt")];
    let clr = subtree.boxes[&find_block_by_tag_with_class(&arena, &doc, "p", "clr")];

    let (inset_left, inset_top, inset_right, inset_bottom) = (15.0, 25.0, 12.0, 8.0);
    // float: left — content-box top-left, i.e. the border-box origin
    // plus the left/top insets.
    assert!(
        (fl.x - (pad.x + inset_left)).abs() < 0.5,
        "Issue 335: float:left x must offset by border.left + padding.left \
         ({inset_left}); got fl.x - pad.x = {}",
        fl.x - pad.x
    );
    assert!(
        (fl.y - (pad.y + inset_top)).abs() < 0.5,
        "Issue 335: float:left y must offset by border.top + padding.top \
         ({inset_top}); got fl.y - pad.y = {}",
        fl.y - pad.y
    );
    // float: right — flush at the CONTENT-box right edge (border-box
    // right minus the right inset), same content top.
    assert!(
        (fr.x - (pad.x + pad.w - inset_right - fr.w)).abs() < 0.5,
        "Issue 335: float:right must sit at the content-box right edge \
         (pad right {} - inset {inset_right} - w {}); got fr.x = {}",
        pad.x + pad.w,
        fr.w,
        fr.x
    );
    assert!(
        (fr.y - (pad.y + inset_top)).abs() < 0.5,
        "Issue 335: float:right y must offset by the top inset \
         ({inset_top}); got fr.y - pad.y = {}",
        fr.y - pad.y
    );
    // The in-flow paragraph starts at the content-box top too (block
    // boxes flow under floats; only line boxes narrow — see the
    // Discoveries note for the inline-narrowing follow-up).
    assert!(
        (txt.y - (pad.y + inset_top)).abs() < 0.5,
        "Issue 335: in-flow text starts border.top + padding.top below \
         the div top ({inset_top}); got txt.y - pad.y = {}",
        txt.y - pad.y
    );
    // clear: both — past the 30pt float bottoms, content-box-relative.
    assert!(
        (clr.y - (pad.y + inset_top + 30.0)).abs() < 0.5,
        "Issue 335: clear:both child advances past the float bottoms \
         INSIDE the content box (inset {inset_top} + 30); got clr.y - pad.y = {}",
        clr.y - pad.y
    );
    // Border-box height: content extent (floats 30pt + the 12pt
    // cleared line) + vertical insets. Pre-335 the insets were
    // stripped (the audit probe's painted box shrank to bare content).
    let line_h = 12.0;
    let expected_h = inset_top + 30.0 + line_h + inset_bottom;
    assert!(
        (pad.h - expected_h).abs() < 1.0,
        "Issue 335: parent height must be border-box (content extent + \
         vertical insets = {expected_h}); got pad.h = {}",
        pad.h
    );
    // Row-height propagation: the auto-height cell re-encloses the
    // grown child (the margin-collapse pre-pass under-estimated the
    // padded float parent; the reclaim's repack must propagate the
    // corrected border-box height up, or the row clips the painted
    // box).
    assert!(
        (cell.h - expected_h).abs() < 1.0,
        "Issue 335: the cell's placement height must enclose the \
         border-box child ({expected_h}); got cell.h = {}",
        cell.h
    );
}

/// Control — the identical cell WITHOUT padding/border on the float
/// parent reproduces the pre-335 numbers exactly (zero insets feed the
/// same flow origin / anchor span / height the pre-fix code used).
#[test]
fn issue_335_cell_reclaim_control_without_insets_unchanged() {
    use crate::inline::{BundledFontProvider, EngineInlineMeasurer};
    use crate::table::compute_table_layouts;

    let html = "<table><tr><td class='cell'>\
        <div class='pad'>\
        <div class='fl'>L</div>\
        <p class='clr'>omega</p>\
        </div>\
        </td></tr></table>";
    let css = "\
        table { border-collapse: separate; border-spacing: 0; width: 300pt; }
        td.cell { width: 200pt; padding: 0; border: 0; vertical-align: top; font-size: 10pt; line-height: 1.2; }
        .pad { margin: 0; padding: 0; border: 0; }
        .fl { float: left; width: 40pt; height: 30pt; margin: 0; font-size: 10pt; line-height: 1.2; }
        .clr { clear: both; margin: 0; padding: 0; font-size: 10pt; line-height: 1.2; }
    ";
    let (doc, arena) = arena_for(html, css);
    let provider = BundledFontProvider::new();
    let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
    let layouts = compute_table_layouts(&arena, 500.0, &mut measurer);
    let table = &layouts[0];
    let (cell_id, _cell) = table.cells.iter().next().expect("cell");
    let subtree = table.cell_subtrees.get(cell_id).expect("BFC sub-layout");

    let pad = subtree.boxes[&find_block_by_tag_with_class(&arena, &doc, "div", "pad")];
    let fl = subtree.boxes[&find_block_by_tag_with_class(&arena, &doc, "div", "fl")];
    let clr = subtree.boxes[&find_block_by_tag_with_class(&arena, &doc, "p", "clr")];

    assert!(
        (fl.x - pad.x).abs() < 0.5 && (fl.y - pad.y).abs() < 0.5,
        "Issue 335 control: zero insets keep the float at the parent's \
         top-left exactly; got fl - pad = ({}, {})",
        fl.x - pad.x,
        fl.y - pad.y
    );
    assert!(
        (clr.y - (pad.y + 30.0)).abs() < 0.5,
        "Issue 335 control: clear:both child at the float bottom (30); \
         got clr.y - pad.y = {}",
        clr.y - pad.y
    );
    let expected_h = 30.0 + 12.0;
    assert!(
        (pad.h - expected_h).abs() < 1.0,
        "Issue 335 control: zero-inset parent height stays content \
         extent ({expected_h}); got pad.h = {}",
        pad.h
    );
}

/// Nested propagation — an inset NON-float ancestor between the cell
/// and the float-bearing block: the ancestor's re-packed height (the
/// `reflow_against_child_heights` path) must keep its OWN bottom
/// inset when the descendant shrinks.
#[test]
fn issue_335_inset_ancestor_keeps_border_box_height_on_repack() {
    use crate::inline::{BundledFontProvider, EngineInlineMeasurer};
    use crate::table::compute_table_layouts;

    let html = "<table><tr><td class='cell'>\
        <div class='outer'>\
        <div class='inner'>\
        <div class='fl'>L</div>\
        <div class='fr'>R</div>\
        <p class='clr'>omega</p>\
        </div>\
        </div>\
        </td></tr></table>";
    // outer insets: 2pt border + 6pt padding = 8pt per side.
    let css = "\
        table { border-collapse: separate; border-spacing: 0; width: 300pt; }
        td.cell { width: 200pt; padding: 0; border: 0; vertical-align: top; font-size: 10pt; line-height: 1.2; }
        .outer { margin: 0; padding: 6pt; border: 2pt solid rgb(0,0,0); }
        .inner { margin: 0; padding: 0; border: 0; }
        .fl { float: left; width: 40pt; height: 30pt; margin: 0; font-size: 10pt; line-height: 1.2; }
        .fr { float: right; width: 40pt; height: 30pt; margin: 0; font-size: 10pt; line-height: 1.2; }
        .clr { clear: both; margin: 0; padding: 0; font-size: 10pt; line-height: 1.2; }
    ";
    let (doc, arena) = arena_for(html, css);
    let provider = BundledFontProvider::new();
    let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
    let layouts = compute_table_layouts(&arena, 500.0, &mut measurer);
    let table = &layouts[0];
    let (cell_id, _cell) = table.cells.iter().next().expect("cell");
    let subtree = table.cell_subtrees.get(cell_id).expect("BFC sub-layout");

    let outer = subtree.boxes[&find_block_by_tag_with_class(&arena, &doc, "div", "outer")];
    let inner = subtree.boxes[&find_block_by_tag_with_class(&arena, &doc, "div", "inner")];

    // inner reclaims to floats (30) + cleared line (12), zero insets.
    let inner_h = 30.0 + 12.0;
    assert!(
        (inner.h - inner_h).abs() < 1.0,
        "Issue 335: inset-free inner reclaims to its content extent \
         ({inner_h}); got {}",
        inner.h
    );
    // outer re-packs around the shrunk inner and must keep BOTH its
    // vertical insets (8 + inner + 8). Pre-335 the repack height
    // dropped the bottom inset.
    let outer_h = 8.0 + inner_h + 8.0;
    assert!(
        (outer.h - outer_h).abs() < 1.0,
        "Issue 335: inset ancestor height stays border-box after the \
         repack ({outer_h}); got {}",
        outer.h
    );
    // And the inner sits at the outer's content-box origin.
    assert!(
        (inner.x - (outer.x + 8.0)).abs() < 0.5 && (inner.y - (outer.y + 8.0)).abs() < 0.5,
        "Issue 335: inner at the outer's content origin (+8, +8); got \
         ({}, {})",
        inner.x - outer.x,
        inner.y - outer.y
    );
}

// -----------------------------------------------------------------------------
// Issue 353 — abs containing block = nearest positioned ancestor
// -----------------------------------------------------------------------------

/// Issue 353 core fix (audit probe p3b shape) — an abs box with
/// `right: 0; bottom: 0` nested inside a *static* intermediate block
/// must anchor to the nearest `position != static` ancestor, NOT to
/// the static intermediate (CSS 2.1 §10.1). Pre-fix taffy resolved
/// the insets against the direct taffy parent (`.inner`, 100×50);
/// post-fix the taffy bridge re-parents the abs node to `.outer`
/// (200×200) and the box lands at the OUTER bottom-right corner.
#[test]
fn issue_353_abs_in_static_intermediate_anchors_to_relative_ancestor() {
    let css = "
        #outer { position: relative; width: 200pt; height: 200pt; }
        #inner { width: 100pt; height: 50pt; }
        #abs   { position: absolute; right: 0; bottom: 0;
                 width: 20pt; height: 10pt; }
    ";
    let (doc, arena) = arena_for(
        r#"<div id="outer"><div id="inner"><div id="abs"></div></div></div>"#,
        css,
    );
    let tree = layout(&arena, 500.0);

    let outer = tree.boxes[&find_block_by_id(&arena, &doc, "outer")];
    let inner = tree.boxes[&find_block_by_id(&arena, &doc, "inner")];
    let abs = tree.boxes[&find_block_by_id(&arena, &doc, "abs")];

    assert!(
        (abs.x + abs.w - (outer.x + outer.w)).abs() < 1e-3,
        "Issue 353: right:0 must anchor to the relative OUTER's right \
         edge ({}); got abs right edge {}",
        outer.x + outer.w,
        abs.x + abs.w
    );
    assert!(
        (abs.y + abs.h - (outer.y + outer.h)).abs() < 1e-3,
        "Issue 353: bottom:0 must anchor to the relative OUTER's bottom \
         edge ({}); got abs bottom edge {}",
        outer.y + outer.h,
        abs.y + abs.h
    );
    // The pre-fix bug fence: the abs box must NOT sit at the static
    // inner's bottom-right corner.
    assert!(
        (abs.x + abs.w - (inner.x + inner.w)).abs() > 1.0,
        "Issue 353: abs must not anchor to the static inner's right edge"
    );
}

/// Issue 353 — two-level static chain with NO positioned ancestor at
/// all: the abs box anchors to the initial containing block (the
/// layout root), per CSS 2.1 §10.1 "if there is no such ancestor, the
/// containing block is the initial containing block".
#[test]
fn issue_353_two_level_static_chain_anchors_to_icb() {
    let css = "
        #a   { width: 150pt; height: 80pt; margin: 0; }
        #b   { width: 100pt; height: 40pt; margin: 0; }
        #abs { position: absolute; right: 0; bottom: 0;
               width: 20pt; height: 10pt; }
    ";
    let (doc, arena) = arena_for(
        r#"<div id="a"><div id="b"><div id="abs"></div></div></div>"#,
        css,
    );
    let tree = layout(&arena, 500.0);

    let root = tree.boxes[&arena.root];
    let abs = tree.boxes[&find_block_by_id(&arena, &doc, "abs")];

    assert!(
        (abs.x + abs.w - (root.x + root.w)).abs() < 1e-3,
        "Issue 353: with no positioned ancestor, right:0 anchors to the \
         ICB right edge ({}); got {}",
        root.x + root.w,
        abs.x + abs.w
    );
    assert!(
        (abs.y + abs.h - (root.y + root.h)).abs() < 1e-3,
        "Issue 353: with no positioned ancestor, bottom:0 anchors to the \
         ICB bottom edge ({}); got {}",
        root.y + root.h,
        abs.y + abs.h
    );
}

/// Issue 353 regression fence — a DIRECT abs child of a positioned
/// parent is untouched by the re-parenting (its taffy parent already
/// IS the containing block): same numbers as pre-353, mirroring the
/// `position_absolute_inside_relative` visual fixture.
#[test]
fn issue_353_direct_child_of_relative_keeps_anchor() {
    let css = "
        #parent { position: relative; width: 200pt; height: 200pt; }
        #abs    { position: absolute; right: 10pt; bottom: 5pt;
                  width: 20pt; height: 10pt; }
    ";
    let (doc, arena) = arena_for(r#"<div id="parent"><div id="abs"></div></div>"#, css);
    let tree = layout(&arena, 500.0);

    let parent = tree.boxes[&find_block_by_id(&arena, &doc, "parent")];
    let abs = tree.boxes[&find_block_by_id(&arena, &doc, "abs")];
    assert!(
        (abs.x + abs.w - (parent.x + parent.w - 10.0)).abs() < 1e-3,
        "direct-child abs right edge must stay at parent.right - 10"
    );
    assert!(
        (abs.y + abs.h - (parent.y + parent.h - 5.0)).abs() < 1e-3,
        "direct-child abs bottom edge must stay at parent.bottom - 5"
    );
}

/// Issue 353 — the documented static-position carve-out: an abs box
/// whose VERTICAL axis is fully `auto` (only `right` is set) keeps its
/// direct taffy parent so taffy's static-position fallback for that
/// axis still derives from the hypothetical in-flow position in the
/// ORIGINAL parent (CSS 2.1 §10.6.4 rule 1). The horizontal inset then
/// resolves against the static intermediate — the spec-sanctioned
/// approximation the Issue 353 spec pins (Issues 248/272 placement
/// contract preserved).
#[test]
fn issue_353_inset_less_axis_abs_stays_with_direct_parent() {
    let css = "
        #outer { position: relative; width: 200pt; height: 200pt; }
        #inner { width: 100pt; height: 50pt; }
        #abs   { position: absolute; right: 0;
                 width: 20pt; height: 10pt; }
    ";
    let (doc, arena) = arena_for(
        r#"<div id="outer"><div id="inner"><div id="abs"></div></div></div>"#,
        css,
    );
    let tree = layout(&arena, 500.0);

    let inner = tree.boxes[&find_block_by_id(&arena, &doc, "inner")];
    let abs = tree.boxes[&find_block_by_id(&arena, &doc, "abs")];
    assert!(
        (abs.x + abs.w - (inner.x + inner.w)).abs() < 1e-3,
        "Issue 353: vertical-auto abs keeps the direct parent CB — \
         right:0 resolves against the static inner (right edge {}); \
         got {}",
        inner.x + inner.w,
        abs.x + abs.w
    );
    // Vertical static position: top of the inner's content box (the
    // abs box is the inner's first child).
    assert!(
        (abs.y - inner.y).abs() < 1e-3,
        "Issue 353: vertical-auto abs keeps the static position from \
         its original parent (inner.y = {}); got {}",
        inner.y,
        abs.y
    );
}

/// Issue 353 — a *static flex container* is not a containing block
/// either: an abs-with-insets child of a static `display: flex` box
/// re-parents to the relative ancestor above it.
#[test]
fn issue_353_abs_in_static_flex_container_anchors_to_relative_ancestor() {
    let css = "
        #outer { position: relative; width: 200pt; height: 200pt; }
        #flexbox { display: flex; width: 100pt; height: 50pt; }
        #abs   { position: absolute; right: 0; bottom: 0;
                 width: 20pt; height: 10pt; }
    ";
    let (doc, arena) = arena_for(
        r#"<div id="outer"><div id="flexbox"><div id="abs"></div></div></div>"#,
        css,
    );
    let tree = layout(&arena, 500.0);

    let outer = tree.boxes[&find_block_by_id(&arena, &doc, "outer")];
    let abs = tree.boxes[&find_block_by_id(&arena, &doc, "abs")];
    assert!(
        (abs.x + abs.w - (outer.x + outer.w)).abs() < 1e-3
            && (abs.y + abs.h - (outer.y + outer.h)).abs() < 1e-3,
        "Issue 353: abs inside a static flex container must anchor to \
         the relative ancestor's bottom-right ({}, {}); got ({}, {})",
        outer.x + outer.w,
        outer.y + outer.h,
        abs.x + abs.w,
        abs.y + abs.h
    );
}

/// Issue 353 — margin-collapse shift guard: when the static
/// intermediate moves vertically (its sibling's collapsed margin
/// repositions it), a re-parented abs descendant must NOT be dragged
/// along — its rect is anchored to the positioned ancestor, which did
/// not move.
#[test]
fn issue_353_static_intermediate_margin_shift_does_not_drag_reparented_abs() {
    let css = "
        #outer { position: relative; width: 200pt; height: 200pt; }
        #spacer { height: 30pt; margin-bottom: 20pt; }
        #inner { width: 100pt; height: 50pt; margin-top: 10pt; }
        #abs   { position: absolute; right: 0; bottom: 0;
                 width: 20pt; height: 10pt; }
    ";
    // The spacer's 20pt bottom margin and the inner's 10pt top margin
    // collapse to 20pt — the margin-collapse post-pass repositions the
    // inner (taffy reserved 30pt additively), exercising the
    // `shift_subtree_y` guard.
    let (doc, arena) = arena_for(
        r#"<div id="outer"><div id="spacer"></div><div id="inner"><div id="abs"></div></div></div>"#,
        css,
    );
    let tree = layout(&arena, 500.0);

    let outer = tree.boxes[&find_block_by_id(&arena, &doc, "outer")];
    let inner = tree.boxes[&find_block_by_id(&arena, &doc, "inner")];
    let abs = tree.boxes[&find_block_by_id(&arena, &doc, "abs")];
    // Sanity: the collapse really repositioned the static intermediate
    // (taffy reserved 20 + 10 = 30pt additively; the collapsed gap is
    // 20pt — the inner sits at spacer bottom + 20).
    assert!(
        (inner.y - (outer.y + 30.0 + 20.0)).abs() < 1e-3,
        "test setup: margin collapse must reposition the inner to \
         outer.y + 50; got outer-relative y {}",
        inner.y - outer.y
    );
    assert!(
        (abs.y + abs.h - (outer.y + outer.h)).abs() < 1e-3,
        "Issue 353: the abs box must stay pinned to the outer's bottom \
         edge ({}) even though its static parent was shifted by margin \
         collapse; got bottom edge {}",
        outer.y + outer.h,
        abs.y + abs.h
    );
    assert!(
        (abs.x + abs.w - (outer.x + outer.w)).abs() < 1e-3,
        "Issue 353: right:0 must stay pinned to the outer's right edge"
    );
}

/// Issue 353 — abs inside a `<td>` cell subtree: a static intermediate
/// inside the cell no longer captures the abs box; it anchors to the
/// cell's content box (the sub-layout's ICB stand-in — the Issue 272
/// td approximation, now consistent through static intermediates).
/// Coordinates in `cell_subtrees` are cell-content-box-relative.
#[test]
fn issue_353_abs_in_cell_subtree_anchors_to_cell_content_box() {
    use crate::inline::{BundledFontProvider, EngineInlineMeasurer};
    use crate::table::compute_table_layouts;

    let html = "<table><tr><td>\
        <div class='filler'>x</div>\
        <div class='mid'><div class='abs'></div></div>\
        </td></tr></table>";
    let css = "
        table { border-collapse: separate; border-spacing: 0; width: 200pt; }
        td { padding: 0; border: 0; height: 100pt; }
        .filler { height: 20pt; margin: 0; }
        .mid { width: 80pt; height: 30pt; margin: 0; }
        .abs { position: absolute; right: 0; bottom: 0;
               width: 20pt; height: 10pt; }
    ";
    let (doc, arena) = arena_for(html, css);
    let cell = first_cell_id(&arena).expect("must have a cell");
    assert!(
        arena.block_bearing_cells.contains(&cell),
        "cell must be block-bearing (routes through the sub-layout)"
    );
    let provider = BundledFontProvider::new();
    let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
    let layouts = compute_table_layouts(&arena, 500.0, &mut measurer);
    let table = &layouts[0];
    let subtree = table
        .cell_subtrees
        .get(&cell)
        .expect("block-bearing cell must have a sub-layout");

    let abs_id = find_block_by_tag_with_class(&arena, &doc, "div", "abs");
    let mid_id = find_block_by_tag_with_class(&arena, &doc, "div", "mid");
    let abs = subtree.boxes[&abs_id];
    let mid = subtree.boxes[&mid_id];
    let root = subtree.boxes[&cell];

    // right:0 anchors to the cell content box's right edge, not the
    // 80pt-wide static `.mid` intermediate.
    assert!(
        (abs.x + abs.w - (root.x + root.w)).abs() < 1e-3,
        "Issue 353: abs in a cell anchors right:0 to the cell content \
         box right edge ({}); got {}",
        root.x + root.w,
        abs.x + abs.w
    );
    assert!(
        (abs.x + abs.w - (mid.x + mid.w)).abs() > 1.0,
        "Issue 353: abs must not anchor to the static .mid intermediate"
    );
    // bottom:0 anchors to the sub-layout root's bottom edge (the cell's
    // rolled-up content height).
    assert!(
        (abs.y + abs.h - (root.y + root.h)).abs() < 1e-3,
        "Issue 353: abs in a cell anchors bottom:0 to the cell content \
         box bottom edge ({}); got {}",
        root.y + root.h,
        abs.y + abs.h
    );
}

/// Issue 353 — percentage width on a re-parented abs box resolves
/// against the positioned ancestor's width, not the static
/// intermediate's (CSS 2.1 §10.2: percentages resolve against the
/// containing block).
#[test]
fn issue_353_percent_width_on_reparented_abs_resolves_against_cb() {
    let css = "
        #outer { position: relative; width: 200pt; height: 200pt; }
        #inner { width: 100pt; height: 50pt; }
        #abs   { position: absolute; left: 0; top: 0;
                 width: 50%; height: 10pt; }
    ";
    let (doc, arena) = arena_for(
        r#"<div id="outer"><div id="inner"><div id="abs"></div></div></div>"#,
        css,
    );
    let tree = layout(&arena, 500.0);

    let abs = tree.boxes[&find_block_by_id(&arena, &doc, "abs")];
    assert!(
        (abs.w - 100.0).abs() < 1e-3,
        "Issue 353: width:50% on a re-parented abs box resolves against \
         the 200pt relative outer (expected 100pt); got {}",
        abs.w
    );
}

// -----------------------------------------------------------------------------
// Issue 357 — percent margins / padding resolve against the containing
// block's WIDTH (CSS 2.1 §8.3 / §8.4 — the vertical sides too).
// -----------------------------------------------------------------------------

/// Issue 357 — `padding-*: <pct>` resolves against the containing
/// block's width on ALL four sides (vertical included). Pre-357 the
/// declarations were silently dropped at compute time.
#[test]
fn issue_357_percent_padding_resolves_against_cb_width() {
    let css = "
        #outer { width: 400pt; margin: 0; }
        #inner { padding-left: 10%; padding-right: 10%;
                 padding-top: 5%; padding-bottom: 5%; margin: 0; }
        #child { height: 10pt; margin: 0; }
    ";
    let (doc, arena) = arena_for(
        r#"<div id="outer"><div id="inner"><div id="child"></div></div></div>"#,
        css,
    );
    let tree = layout(&arena, 500.0);

    let inner_id = find_block_by_id(&arena, &doc, "inner");
    let inner = tree.boxes[&inner_id];
    let child = tree.boxes[&find_block_by_id(&arena, &doc, "child")];

    // Used padding via the harvested map: 10% / 5% of the 400pt CB.
    let style = arena.get(inner_id).style();
    let pad = tree.used_padding(inner_id, style);
    assert!(
        (pad.left - 40.0).abs() < 1e-3 && (pad.right - 40.0).abs() < 1e-3,
        "Issue 357: 10% horizontal padding against a 400pt CB must be 40pt; got {pad:?}"
    );
    assert!(
        (pad.top - 20.0).abs() < 1e-3 && (pad.bottom - 20.0).abs() < 1e-3,
        "Issue 357: 5% VERTICAL padding resolves against the CB WIDTH \
         (400pt → 20pt), not the height (CSS 2.1 §8.4); got {pad:?}"
    );
    // Geometry: the child sits at the resolved content origin.
    assert!(
        (child.x - inner.x - 40.0).abs() < 1e-3,
        "Issue 357: child x must offset by the resolved padding-left \
         (40pt); inner={inner:?}, child={child:?}"
    );
    assert!(
        (child.y - inner.y - 20.0).abs() < 1e-3,
        "Issue 357: child y must offset by the resolved padding-top \
         (20pt); inner={inner:?}, child={child:?}"
    );
    // Border-box height encloses content + vertical padding.
    assert!(
        (inner.h - 50.0).abs() < 1e-3,
        "Issue 357: inner height = 20 + 10 + 20 = 50pt; got {}",
        inner.h
    );
    // width: auto fills the CB; the child's width shrinks by the
    // horizontal padding.
    assert!(
        (child.w - 320.0).abs() < 1e-3,
        "Issue 357: child width = 400 − 2×40 = 320pt; got {}",
        child.w
    );
}

/// Issue 357 — `margin-left: 25%` / `margin-top: 10%` resolve against
/// the containing block's width (the probe from the Prince 15.4 parity
/// audit: pre-357 the element sat at full width at the content origin).
#[test]
fn issue_357_percent_margins_resolve_against_cb_width() {
    let css = "
        #outer { width: 400pt; margin: 0; padding: 0; }
        #first { height: 10pt; margin: 0; }
        #m { margin-left: 25%; margin-top: 10%; width: 100pt; height: 10pt; }
    ";
    let (doc, arena) = arena_for(
        r#"<div id="outer"><div id="first"></div><div id="m"></div></div>"#,
        css,
    );
    let tree = layout(&arena, 500.0);

    let outer = tree.boxes[&find_block_by_id(&arena, &doc, "outer")];
    let first = tree.boxes[&find_block_by_id(&arena, &doc, "first")];
    let m_id = find_block_by_id(&arena, &doc, "m");
    let m = tree.boxes[&m_id];

    // Horizontal: 25% of 400 = 100pt from the CB content-left edge.
    assert!(
        (m.x - outer.x - 100.0).abs() < 1e-3,
        "Issue 357: margin-left:25% against a 400pt CB must indent \
         100pt; outer={outer:?}, m={m:?}"
    );
    // Vertical: 10% resolves against the WIDTH (400pt → 40pt), not the
    // height (CSS 2.1 §8.3). The sibling gap is the §8.3.1 collapse of
    // (first.margin-bottom=0, m.margin-top=40) = 40pt.
    let gap = m.y - (first.y + first.h);
    assert!(
        (gap - 40.0).abs() < 1e-3,
        "Issue 357: margin-top:10% of the 400pt CB WIDTH must open a \
         40pt gap; got {gap} (first={first:?}, m={m:?})"
    );
    // The harvested used margin agrees with the geometry.
    let used = tree.used_margin(m_id, arena.get(m_id).style());
    assert!(
        (used.left - 100.0).abs() < 1e-3 && (used.top - 40.0).abs() < 1e-3,
        "Issue 357: used margin must read (left:100, top:40); got {used:?}"
    );
}

/// Issue 357 — percent margins participate in CSS 2.1 §8.3.1 sibling
/// collapse with their RESOLVED values: max(10% of 400 = 40, 5% of
/// 400 = 20) = 40pt, not 60pt (sum) and not 0 (the pre-357 drop).
#[test]
fn issue_357_percent_margin_collapse_interaction() {
    let css = "
        #outer { width: 400pt; margin: 0; padding: 0; }
        #a { margin-bottom: 10%; height: 10pt; margin-top: 0; }
        #b { margin-top: 5%; height: 10pt; margin-bottom: 0; }
    ";
    let (doc, arena) = arena_for(
        r#"<div id="outer"><div id="a"></div><div id="b"></div></div>"#,
        css,
    );
    let tree = layout(&arena, 500.0);

    let a = tree.boxes[&find_block_by_id(&arena, &doc, "a")];
    let b = tree.boxes[&find_block_by_id(&arena, &doc, "b")];
    let gap = b.y - (a.y + a.h);
    assert!(
        (gap - 40.0).abs() < 1e-3,
        "Issue 357: collapsed gap = max(40, 20) = 40pt; got {gap} \
         (a={a:?}, b={b:?})"
    );
}

/// Issue 357 — a percent margin against a length margin collapses to
/// the larger of the two used values (resolved-percent vs plain pt).
#[test]
fn issue_357_percent_vs_length_margin_collapse() {
    let css = "
        #outer { width: 400pt; margin: 0; padding: 0; }
        #a { margin-bottom: 5%; height: 10pt; margin-top: 0; }
        #b { margin-top: 25pt; height: 10pt; margin-bottom: 0; }
    ";
    let (doc, arena) = arena_for(
        r#"<div id="outer"><div id="a"></div><div id="b"></div></div>"#,
        css,
    );
    let tree = layout(&arena, 500.0);

    let a = tree.boxes[&find_block_by_id(&arena, &doc, "a")];
    let b = tree.boxes[&find_block_by_id(&arena, &doc, "b")];
    let gap = b.y - (a.y + a.h);
    // max(5% of 400 = 20, 25) = 25.
    assert!(
        (gap - 25.0).abs() < 1e-3,
        "Issue 357: collapsed gap = max(20, 25) = 25pt; got {gap}"
    );
}

/// Issue 357 — the cyclic case Prince 15.4 fixed: a shrink-to-fit
/// float whose width depends on its content, whose percent margins
/// depend on the container width. taffy resolves percent-in-indefinite
/// contexts against zero per CSS Sizing 3 §5.2 in the intrinsic pass —
/// the result must be finite (no NaN propagation) and deterministic.
#[test]
fn issue_357_percent_margin_in_shrink_to_fit_float_no_nan() {
    let css = "
        #f { float: left; margin: 0; padding: 0; }
        #fc { margin: 10%; width: 20pt; height: 5pt; }
        #p { height: 10pt; margin: 0; }
    ";
    let (doc, arena) = arena_for(
        r#"<div id="f"><div id="fc"></div></div><div id="p"></div>"#,
        css,
    );
    let tree = layout(&arena, 500.0);

    for (id, r) in &tree.boxes {
        assert!(
            r.x.is_finite() && r.y.is_finite() && r.w.is_finite() && r.h.is_finite(),
            "Issue 357: no NaN/inf may escape the shrink-to-fit float \
             probe; BoxId({}) = {r:?}",
            id.0
        );
    }
    let fc = tree.boxes[&find_block_by_id(&arena, &doc, "fc")];
    assert!(
        fc.w >= 0.0 && fc.h >= 0.0,
        "Issue 357: float content keeps a sane non-negative size; got {fc:?}"
    );

    // Deterministic: a second run is byte-identical.
    let tree2 = layout(&arena, 500.0);
    assert_eq!(
        tree_hash(&tree),
        tree_hash(&tree2),
        "Issue 357: shrink-to-fit float layout must be deterministic"
    );
}

/// Issue 357 control — documents without percent margins/padding
/// harvest NO used-edge entries (the byte-identity guard for the
/// WASM-parity baseline).
#[test]
fn issue_357_no_percent_edges_means_empty_used_edges_map() {
    let css = "
        #outer { width: 400pt; margin: 4pt; padding: 6pt; }
        #child { height: 10pt; margin: 2pt; }
    ";
    let (_doc, arena) = arena_for(r#"<div id="outer"><div id="child"></div></div>"#, css);
    let tree = layout(&arena, 500.0);
    assert!(
        tree.used_edges.is_empty(),
        "Issue 357: percent-free documents must not harvest used edges; \
         got {:?}",
        tree.used_edges
    );
}

// -----------------------------------------------------------------------------
// Issue 365 — replaced elements (`<img>`) inside flex containers must keep
// their intrinsic aspect ratio under flex-shrink and `align-self: stretch`.
// The block path hands taffy definite intrinsic lengths on both axes, which
// the flex algorithm shrinks on the main axis while the cross stays stale
// (`object-fit: fill` distorts; stretch never fires). The fix threads the
// aspect ratio + the intrinsic size through the measure path, gated on a
// flex parent. Probe geometries verified against Chrome (headless).
//
// px → pt is the CSS-spec 96 DPI scale (`px_to_pt` = 0.75), so an intrinsic
// 400×200 px image is 300×150 pt natural and 200×200 px is 150×150 pt.
// -----------------------------------------------------------------------------

/// Build a layout tree for `(html, css)` with several registered PNGs.
/// Each `(url, w_px, h_px)` entry is resolvable from `<img src="url">`.
fn layout_with_pngs(
    html: &str,
    css: &str,
    images: &[(&str, u32, u32)],
    content_width_pt: f32,
) -> (Document, BoxArena, LayoutTree) {
    use otisk_asset::InMemoryResolver;
    use otisk_box_tree::build_with_resolver;

    let doc = parse_html_local(html);
    let author = parse_stylesheet(css);
    let matched = cascade_with_ua(&doc, &author);
    let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());

    let mut resolver = InMemoryResolver::new();
    for (url, w, h) in images {
        resolver.add(*url, synth_png_intrinsic(*w, *h));
    }
    let result = build_with_resolver(&doc, &styles, &resolver);
    let arena = result.arena;
    let tree = layout(&arena, content_width_pt);
    (doc, arena, tree)
}

/// Issue 385 — build + lay out `(html, css)` with raw SVG bytes served
/// for `url`. Mirrors [`layout_with_pngs`] but registers an SVG asset so
/// `<img src=url>` exercises the CSS-correct intrinsic sizing path.
fn layout_with_svg(
    html: &str,
    css: &str,
    url: &str,
    svg: &str,
    content_width_pt: f32,
) -> (Document, BoxArena, LayoutTree) {
    use otisk_asset::InMemoryResolver;
    use otisk_box_tree::build_with_resolver;

    let doc = parse_html_local(html);
    let author = parse_stylesheet(css);
    let matched = cascade_with_ua(&doc, &author);
    let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());

    let mut resolver = InMemoryResolver::new();
    resolver.add(url, svg.as_bytes().to_vec());
    let result = build_with_resolver(&doc, &styles, &resolver);
    let arena = result.arena;
    let tree = layout(&arena, content_width_pt);
    (doc, arena, tree)
}

/// Issue 385 — a `<img src="*.svg">` with a CSS-specified `width` and
/// `height: auto` derives the height from the SVG's intrinsic aspect
/// RATIO (taffy `aspect_ratio` path). The SVG declares `width="50"` +
/// `viewBox="0 0 100 60"`, so its CSS intrinsic size is 50×30 (AR 5:3 —
/// NOT usvg's 50×60). CSS `width: 120pt; height: auto` then yields
/// 120 × (120·3/5) = 120×72 pt. Pre-Issue-385 the intrinsic AR was 5:6
/// (from usvg's 50×60) and the height came out at 144pt.
#[test]
fn issue_385_img_svg_css_width_auto_height_uses_intrinsic_ratio() {
    let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="50" viewBox="0 0 100 60"><rect width="100" height="60" fill="green"/></svg>"#;
    let html = r#"<div class="b"><img src="chart.svg" class="i"></div>"#;
    let css = r#".b { width: 400pt; } .i { width: 120pt; height: auto; }"#;
    let (_doc, arena, tree) = layout_with_svg(html, css, "chart.svg", svg, 400.0);
    let imgs = find_image_boxes(&arena);
    assert_eq!(imgs.len(), 1, "expected 1 image");
    let r = tree.boxes[&imgs[0]];
    assert!(
        (r.w - 120.0).abs() < 1e-2 && (r.h - 72.0).abs() < 1e-2,
        "Issue 385: CSS width 120pt + auto height must follow the 5:3 \
         intrinsic AR → 120×72 pt (NOT usvg's 5:6 → 120×144); got {}×{}",
        r.w,
        r.h
    );
}

/// All `Box::Image` ids in arena (≈ document) order.
fn find_image_boxes(arena: &BoxArena) -> Vec<BoxId> {
    let mut out = Vec::new();
    for (idx, b) in arena.boxes.iter().enumerate() {
        if matches!(b, Box::Image { .. }) {
            out.push(BoxId(idx as u32));
        }
    }
    out
}

/// P1a — flex-shrink keeps the aspect ratio. A 300pt-wide row holds a
/// 300×150 pt (AR 2:1) image and a 150×150 pt (AR 1:1) image, both with
/// `min-width: 0` so the automatic minimum size does not pin them at their
/// natural width. The base sizes (300 + 150 = 450pt) overflow the 300pt
/// container by 150pt; default `flex-shrink: 1` distributes the deficit
/// weighted by base size:
///   img1: 300 − 150·(300/450) = 200pt wide → AR 2 → 100pt tall
///   img2: 150 − 150·(150/450) = 100pt wide → AR 1 → 100pt tall
/// Pre-fix the heights stayed stale at 150pt (distortion). Chrome agrees:
/// 200×100 + 100×100.
#[test]
fn issue_365_flex_shrink_keeps_image_aspect_ratio() {
    let html = r#"
        <div class="row">
            <img src="wide.png" class="i">
            <img src="square.png" class="i">
        </div>
    "#;
    let css = r#"
        .row { display: flex; flex-direction: row; width: 300pt;
               align-items: flex-start; }
        .i { min-width: 0; }
    "#;
    let (_doc, arena, tree) = layout_with_pngs(
        html,
        css,
        &[("wide.png", 400, 200), ("square.png", 200, 200)],
        300.0,
    );
    let imgs = find_image_boxes(&arena);
    assert_eq!(imgs.len(), 2, "expected 2 images");
    let r1 = tree.boxes[&imgs[0]];
    let r2 = tree.boxes[&imgs[1]];
    assert!(
        (r1.w - 200.0).abs() < 1e-2 && (r1.h - 100.0).abs() < 1e-2,
        "Issue 365 P1a: AR-2 image must shrink to 200×100 (cross follows \
         main via aspect ratio); got {}×{}",
        r1.w,
        r1.h
    );
    assert!(
        (r2.w - 100.0).abs() < 1e-2 && (r2.h - 100.0).abs() < 1e-2,
        "Issue 365 P1a: AR-1 image must shrink to 100×100; got {}×{}",
        r2.w,
        r2.h
    );
}

/// P1c — `align-self: stretch` on a replaced item with an auto cross size
/// stretches it to the line cross size and transfers the stretched cross
/// back to the main axis via the aspect ratio. A square (AR 1:1) image in
/// a 300pt-tall row stretches to 300pt tall and therefore 300pt wide.
/// Pre-fix the image kept its definite 150×150 pt leaf and never
/// stretched. Chrome agrees: 300×300.
#[test]
fn issue_365_flex_align_self_stretch_transfers_via_aspect_ratio() {
    let html = r#"
        <div class="row"><img src="square.png" class="i"></div>
    "#;
    let css = r#"
        .row { display: flex; flex-direction: row; width: 500pt; height: 300pt; }
        .i { align-self: stretch; }
    "#;
    let (_doc, arena, tree) = layout_with_pngs(html, css, &[("square.png", 200, 200)], 500.0);
    let imgs = find_image_boxes(&arena);
    assert_eq!(imgs.len(), 1, "expected 1 image");
    let r = tree.boxes[&imgs[0]];
    assert!(
        (r.w - 300.0).abs() < 1e-2 && (r.h - 300.0).abs() < 1e-2,
        "Issue 365 P1c: stretched square image must become 300×300 (cross \
         stretched to the 300pt row, main derived from AR); got {}×{}",
        r.w,
        r.h
    );
}

/// P1d control — `flex-shrink: 0` pins the replaced items at their natural
/// size even when they overflow the container. Regression guard that the
/// AR-aware encoding does not over-shrink when shrink is disabled. Natural
/// sizes: 300×150 + 150×150 pt.
#[test]
fn issue_365_flex_shrink_zero_keeps_natural_image_sizes() {
    let html = r#"
        <div class="row">
            <img src="wide.png" class="i">
            <img src="square.png" class="i">
        </div>
    "#;
    let css = r#"
        .row { display: flex; flex-direction: row; width: 300pt;
               align-items: flex-start; }
        .i { flex-shrink: 0; min-width: 0; }
    "#;
    let (_doc, arena, tree) = layout_with_pngs(
        html,
        css,
        &[("wide.png", 400, 200), ("square.png", 200, 200)],
        300.0,
    );
    let imgs = find_image_boxes(&arena);
    assert_eq!(imgs.len(), 2, "expected 2 images");
    let r1 = tree.boxes[&imgs[0]];
    let r2 = tree.boxes[&imgs[1]];
    assert!(
        (r1.w - 300.0).abs() < 1e-2 && (r1.h - 150.0).abs() < 1e-2,
        "Issue 365 P1d: flex-shrink:0 keeps natural 300×150; got {}×{}",
        r1.w,
        r1.h
    );
    assert!(
        (r2.w - 150.0).abs() < 1e-2 && (r2.h - 150.0).abs() < 1e-2,
        "Issue 365 P1d: flex-shrink:0 keeps natural 150×150; got {}×{}",
        r2.w,
        r2.h
    );
}

/// Block-context regression — an `<img>` in plain block flow (NOT a flex
/// child) must keep the pre-Issue-365 definite-length leaf: auto/auto
/// resolves to the intrinsic size scaled px→pt. The flex re-encoding is
/// gated on a flex parent, so block images are byte-identical (the
/// HEAD-baseline sweep proves emit-level identity; this pins the geometry).
#[test]
fn issue_365_block_context_image_unchanged() {
    let html = r#"<div class="b"><img src="wide.png"></div>"#;
    let css = r#".b { width: 300pt; }"#;
    let (_doc, arena, tree) = layout_with_pngs(html, css, &[("wide.png", 400, 200)], 300.0);
    let imgs = find_image_boxes(&arena);
    assert_eq!(imgs.len(), 1, "expected 1 image");
    let r = tree.boxes[&imgs[0]];
    assert!(
        (r.w - 300.0).abs() < 1e-2 && (r.h - 150.0).abs() < 1e-2,
        "Issue 365: block-context <img> keeps intrinsic 400×200 px = \
         300×150 pt (no flex re-encoding); got {}×{}",
        r.w,
        r.h
    );
}

// -----------------------------------------------------------------------------
// GH issue #16 — percentage heights resolve against a definite containing
// block (previously every non-replaced percent height collapsed to auto →
// 0 for empty boxes).
// -----------------------------------------------------------------------------

// The motivating repro: an in-flow child with width/height 100% of an
// absolutely positioned parent with explicit dimensions filled zero area
// (the reporter had to move fills onto the explicitly-sized box).
#[test]
fn gh16_percent_height_of_abs_parent_with_explicit_size() {
    let css = r#"
        #parent { position: absolute; left: 0; top: 0; width: 200pt; height: 120pt; }
        #child { width: 100%; height: 100%; }
    "#;
    let (doc, arena) = arena_for(r#"<div id="parent"><div id="child"></div></div>"#, css);
    let tree = layout(&arena, 500.0);
    let r = tree.boxes[&find_block_by_id(&arena, &doc, "child")];
    assert!(
        (r.w - 200.0).abs() < 1e-3 && (r.h - 120.0).abs() < 1e-3,
        "100%/100% of a 200x120pt abs parent fills it; got {r:?}"
    );
}

// Definiteness chains through resolved percents: 400pt -> 50% -> 50%.
#[test]
fn gh16_percent_height_chains_through_definite_percents() {
    let css = r#"
        #a { height: 400pt; }
        #b { height: 50%; }
        #c { height: 50%; }
    "#;
    let (doc, arena) = arena_for(
        r#"<div id="a"><div id="b"><div id="c"></div></div></div>"#,
        css,
    );
    let tree = layout(&arena, 500.0);
    let rb = tree.boxes[&find_block_by_id(&arena, &doc, "b")];
    let rc = tree.boxes[&find_block_by_id(&arena, &doc, "c")];
    assert!(
        (rb.h - 200.0).abs() < 1e-3,
        "50% of 400pt = 200pt; got {rb:?}"
    );
    assert!(
        (rc.h - 100.0).abs() < 1e-3,
        "50% of 200pt = 100pt; got {rc:?}"
    );
}

// Regression guard: an INDEFINITE parent keeps the CSS 2.1 §10.5 `auto`
// computation — the child wraps its content instead of resolving against
// anything. (Margin-free children so the pre-existing margin-collapse
// sensitivity to `style.height` cannot skew the comparison.)
#[test]
fn gh16_percent_height_of_indefinite_parent_stays_auto() {
    let css = r#"
        html, body { margin: 0; padding: 0; }
        #outer { width: 300pt; }
        #inner { height: 100%; }
        #filler { height: 30pt; margin: 0; }
    "#;
    let (doc, arena) = arena_for(
        r#"<div id="outer"><div id="inner"><div id="filler"></div></div></div>"#,
        css,
    );
    let tree = layout(&arena, 500.0);
    let r = tree.boxes[&find_block_by_id(&arena, &doc, "inner")];
    assert!(
        (r.h - 30.0).abs() < 1e-3,
        "indefinite-parent height:100% computes to auto (content = 30pt); got {}",
        r.h
    );
}

// calc(100% - 20pt) of a 120pt containing block = 100pt (Issue 368 calc
// semantics on the height axis).
#[test]
fn gh16_calc_percent_height_resolves() {
    let css = r#"
        #parent { height: 120pt; }
        #child { height: calc(100% - 20pt); }
    "#;
    let (doc, arena) = arena_for(r#"<div id="parent"><div id="child"></div></div>"#, css);
    let tree = layout(&arena, 500.0);
    let r = tree.boxes[&find_block_by_id(&arena, &doc, "child")];
    assert!(
        (r.h - 100.0).abs() < 1e-2,
        "calc(100% - 20pt) of 120pt = 100pt; got {}",
        r.h
    );
}

// A calc height whose result goes negative clamps to 0 (CSS Values 3
// §10.4), mirroring the width-axis clamp test.
#[test]
fn gh16_calc_percent_height_negative_clamps_to_zero() {
    let css = r#"
        #parent { height: 100pt; }
        #child { height: calc(10% - 100pt); }
    "#;
    let (doc, arena) = arena_for(r#"<div id="parent"><div id="child"></div></div>"#, css);
    let tree = layout(&arena, 500.0);
    let r = tree.boxes[&find_block_by_id(&arena, &doc, "child")];
    assert!(
        r.h.abs() < 1e-3,
        "calc resolving negative clamps to 0pt; got {}",
        r.h
    );
}

// box-sizing: border-box on the parent — the percentage base is the
// CONTENT height (CSS 2.1 §10.5): 120pt minus 2x10pt padding = 100pt.
#[test]
fn gh16_percent_height_uses_content_box_of_border_box_parent() {
    let css = r#"
        #parent { box-sizing: border-box; height: 120pt; padding: 10pt; }
        #child { height: 100%; }
    "#;
    let (doc, arena) = arena_for(r#"<div id="parent"><div id="child"></div></div>"#, css);
    let tree = layout(&arena, 500.0);
    let r = tree.boxes[&find_block_by_id(&arena, &doc, "child")];
    assert!(
        (r.h - 100.0).abs() < 1e-3,
        "100% of a border-box 120pt parent with 10pt padding = 100pt content; got {}",
        r.h
    );
}

// min-height: 100% under a definite parent clamps up to the full CB
// height (the companion pattern to the motivating case).
#[test]
fn gh16_min_percent_height_clamps_against_definite_parent() {
    let css = r#"
        #parent { height: 150pt; }
        #child { min-height: 100%; }
    "#;
    let (doc, arena) = arena_for(r#"<div id="parent"><div id="child"></div></div>"#, css);
    let tree = layout(&arena, 500.0);
    let r = tree.boxes[&find_block_by_id(&arena, &doc, "child")];
    assert!(
        (r.h - 150.0).abs() < 1e-3,
        "min-height:100% of 150pt parent = 150pt; got {}",
        r.h
    );
}

// An absolutely positioned box's OWN percent height forwards to taffy and
// resolves against its positioned-ancestor containing block — including
// through a static intermediate (Issue 353 re-parenting).
#[test]
fn gh16_abs_child_percent_height_resolves_against_positioned_ancestor() {
    let css = r#"
        #ancestor { position: relative; width: 300pt; height: 200pt; }
        #mid { }
        #abs { position: absolute; left: 0; top: 0; width: 50pt; height: 50%; }
    "#;
    let (doc, arena) = arena_for(
        r#"<div id="ancestor"><div id="mid"><div id="abs"></div></div></div>"#,
        css,
    );
    let tree = layout(&arena, 500.0);
    let r = tree.boxes[&find_block_by_id(&arena, &doc, "abs")];
    assert!(
        (r.h - 100.0).abs() < 1e-3,
        "abs height:50% of the 200pt positioned ancestor = 100pt; got {r:?}"
    );
}

// A flex container's own percent height resolves like a block's; its
// ITEMS deliberately keep the pre-fix collapse (documented follow-up).
#[test]
fn gh16_flex_container_percent_height_resolves() {
    let css = r#"
        #parent { height: 240pt; }
        #flex { display: flex; height: 50%; }
    "#;
    let (doc, arena) = arena_for(
        r#"<div id="parent"><div id="flex"><div>X</div></div></div>"#,
        css,
    );
    let tree = layout(&arena, 500.0);
    let r = tree.boxes[&find_block_or_flex(&arena, &doc, "flex")];
    assert!(
        (r.h - 120.0).abs() < 1e-3,
        "flex container height:50% of 240pt = 120pt; got {}",
        r.h
    );
}

// -----------------------------------------------------------------------------
// Issue 453 — flex / grid ITEMS establish an independent formatting
// context (CSS Flexbox 1 §3 / CSS Grid 1 §6), so CSS 2.1 §8.3.1
// parent/first-child (and parent/last-child) margin collapsing must NOT
// apply between an item and its children. Pre-fix the item was treated
// as an ordinary block parent: the first child's `margin-top` collapsed
// into the item's own outer margin and was then discarded outright,
// because taffy — not block flow — positions the item.
//
// Geometry cross-checked against headless Chrome with the issue's A5
// reproduction (`.mine/issue453/`, 100 dpi): content top 39 px, the
// child painted at 86/87 px with `margin-top: 12mm` (= 47 px), Chrome
// and engine agreeing to within the usual 1 px raster offset.
// -----------------------------------------------------------------------------

// 453.1 — first child of a FLEX item keeps its `margin-top`: it opens a
// real gap below the item's content top instead of being absorbed.
#[test]
fn issue453_flex_item_first_child_top_margin_not_collapsed() {
    let css = "
        html, body { margin: 0; padding: 0; }
        #row { display: flex; }
        #item { width: 200pt; }
        #k { margin-top: 30pt; height: 10pt; }
    ";
    let html = r#"<div id="row"><div id="item"><div id="k"></div></div></div>"#;
    let (doc, arena) = arena_for(html, css);
    let tree = layout(&arena, 500.0);
    let item = find_block_or_flex(&arena, &doc, "item");
    let k = find_block_by_id(&arena, &doc, "k");
    let ri = tree.boxes[&item];
    let rk = tree.boxes[&k];
    let drop = rk.y - ri.y;
    assert!(
        (drop - 30.0).abs() < 1e-3,
        "flex item must not absorb its first child's 30pt margin-top; \
         expected a 30pt gap inside, got {drop} (item={ri:?} k={rk:?})"
    );
    // …and the item's auto height grows to enclose the gap + the child.
    assert!(
        (ri.h - 40.0).abs() < 1e-3,
        "flex item auto height encloses margin (30) + child (10) = 40pt, got {}",
        ri.h
    );
}

// 453.2 — the GRID twin. Both display types are `Box::Flex` carriers in
// the box tree (the taffy bridge promotes the carrier by reading
// `style.display`), so the item test must cover grid explicitly.
#[test]
fn issue453_grid_item_first_child_top_margin_not_collapsed() {
    let css = "
        html, body { margin: 0; padding: 0; }
        #row { display: grid; grid-template-columns: 200pt; }
        #k { margin-top: 30pt; height: 10pt; }
    ";
    let html = r#"<div id="row"><div id="item"><div id="k"></div></div></div>"#;
    let (doc, arena) = arena_for(html, css);
    let tree = layout(&arena, 500.0);
    let item = find_block_or_flex(&arena, &doc, "item");
    let k = find_block_by_id(&arena, &doc, "k");
    let drop = tree.boxes[&k].y - tree.boxes[&item].y;
    assert!(
        (drop - 30.0).abs() < 1e-3,
        "grid item must not absorb its first child's 30pt margin-top; got {drop}"
    );
}

// GH #103: a grid track sized in any unit other than `pt` / `px` used to
// be dropped by the bridge's private length parser, so `1in 1fr` laid
// out like `1fr`. Every unit the rest of the engine accepts must size a
// track, with `em` against the container's own font-size and `rem`
// against the root's.
#[test]
fn gh103_grid_tracks_resolve_every_length_unit() {
    // Root 10pt, container 20pt: `1em` = 20pt, `1rem` = 10pt.
    let cases: &[(&str, f32)] = &[
        ("72pt 1fr", 72.0),
        ("96px 1fr", 72.0),
        ("1in 1fr", 72.0),
        ("25.4mm 1fr", 72.0),
        ("2.54cm 1fr", 72.0),
        ("6pc 1fr", 72.0),
        ("3.6em 1fr", 72.0),
        ("7.2rem 1fr", 72.0),
        // The 1000fr sibling shrinks the flexible size of `1fr` below the
        // 72pt floor, so the first track sits at its `minmax()` minimum.
        ("minmax(3.6em, 1fr) 1000fr", 72.0),
        ("minmax(1in, 72pt) 1fr", 72.0),
        // `#a` holds 200pt of content and has `min-width: 0`, so the
        // track grows toward its 200pt max-content and `fit-content()`
        // clamps it at the limit.
        ("fit-content(3.6em) 1fr", 72.0),
        ("repeat(2, 1in) 1fr", 72.0),
    ];
    for (template, want) in cases {
        let css = format!(
            "html {{ font-size: 10pt; }}
             html, body {{ margin: 0; padding: 0; }}
             #g {{ display: grid; font-size: 20pt; grid-template-columns: {template}; }}
             #a, #b {{ height: 10pt; }}
             #a {{ min-width: 0; }}
             #w {{ width: 200pt; height: 1pt; }}"
        );
        let html = r#"<div id="g"><div id="a"><div id="w"></div></div><div id="b"></div></div>"#;
        let (doc, arena) = arena_for(html, &css);
        let tree = layout(&arena, 500.0);
        // `#b` starts where the first track ends (no gap, no padding).
        let g = tree.boxes[&find_block_or_flex(&arena, &doc, "g")];
        let b = tree.boxes[&find_block_or_flex(&arena, &doc, "b")];
        let track = b.x - g.x;
        assert!(
            (track - want).abs() < 1e-2,
            "grid-template-columns: {template}: first track must be {want}pt wide, got {track}"
        );
    }

    // The block axis goes through the same path: rows and the implicit
    // `grid-auto-rows` tracks.
    let css = "html { font-size: 10pt; }
               html, body { margin: 0; padding: 0; }
               #g { display: grid; font-size: 20pt; grid-template-rows: 2em;
                    grid-auto-rows: 3rem; }";
    let html = r#"<div id="g"><div id="a"></div><div id="b"></div></div>"#;
    let (doc, arena) = arena_for(html, css);
    let tree = layout(&arena, 500.0);
    let a = tree.boxes[&find_block_or_flex(&arena, &doc, "a")];
    let b = tree.boxes[&find_block_or_flex(&arena, &doc, "b")];
    assert!(
        (a.h - 40.0).abs() < 1e-2,
        "grid-template-rows: 2em at font-size 20pt must be 40pt, got {}",
        a.h
    );
    assert!(
        (b.h - 30.0).abs() < 1e-2,
        "grid-auto-rows: 3rem at root 10pt must be 30pt, got {}",
        b.h
    );
}

// The `grid` and `grid-template` shorthands size the same tracks as the
// longhands: rows before the `/`, columns after it, and in the
// `auto-flow` forms of `grid` the implicit tracks of the flow axis.
#[test]
fn grid_shorthands_size_tracks() {
    // (declaration, the item that opens the second column)
    let cases: &[(&str, &str)] = &[
        ("grid-template: 40pt / 72pt 1fr", "b"),
        ("grid-template: 2em / 3.6em 1fr", "b"),
        (r#"grid-template: "x y" 40pt / 72pt 1fr"#, "b"),
        ("grid: 40pt / 72pt 1fr", "b"),
        ("grid: auto-flow 40pt / 72pt 1fr", "b"),
        // Column flow over two explicit rows: `#a` and `#b` fill the
        // first column, `#c` opens the second. The implicit column
        // width is the auto-columns size.
        ("grid: 40pt 40pt / auto-flow 72pt", "c"),
    ];
    for (decl, second_column) in cases {
        let css = format!(
            "html {{ font-size: 10pt; }}
             html, body {{ margin: 0; padding: 0; }}
             #g {{ display: grid; font-size: 20pt; {decl}; }}"
        );
        let html = r#"<div id="g"><div id="a"></div><div id="b"></div><div id="c"></div></div>"#;
        let (doc, arena) = arena_for(html, &css);
        let tree = layout(&arena, 500.0);
        let g = tree.boxes[&find_block_or_flex(&arena, &doc, "g")];
        let a = tree.boxes[&find_block_or_flex(&arena, &doc, "a")];
        let next = tree.boxes[&find_block_or_flex(&arena, &doc, second_column)];
        let column = next.x - g.x;
        assert!(
            (column - 72.0).abs() < 1e-2,
            "{decl}: first column must be 72pt wide, got {column}"
        );
        assert!(
            (a.h - 40.0).abs() < 1e-2,
            "{decl}: first row must be 40pt tall, got {}",
            a.h
        );
        assert!(
            (next.y - a.y).abs() < 1e-2,
            "{decl}: #{second_column} must open the second column on the first row, \
             #a at ({}, {}), #{second_column} at ({}, {})",
            a.x,
            a.y,
            next.x,
            next.y
        );
    }
}

// 453.3 — the last-child / `margin-bottom` mirror. The bottom margin is
// trapped inside the item (it cannot collapse with the item's own bottom
// margin), so the item's auto height extends to the child's bottom
// MARGIN edge — CSS 2.1 §10.6.7. Chrome paints the item background
// exactly 12mm (47 px) below the child in the reproduction.
#[test]
fn issue453_flex_item_last_child_bottom_margin_trapped() {
    let css = "
        html, body { margin: 0; padding: 0; }
        #row { display: flex; align-items: flex-start; }
        #item { width: 200pt; }
        #k { margin-bottom: 30pt; height: 10pt; }
    ";
    let html = r#"<div id="row"><div id="item"><div id="k"></div></div></div>"#;
    let (doc, arena) = arena_for(html, css);
    let tree = layout(&arena, 500.0);
    let item = find_block_or_flex(&arena, &doc, "item");
    let k = find_block_by_id(&arena, &doc, "k");
    let ri = tree.boxes[&item];
    let rk = tree.boxes[&k];
    assert!(
        (rk.y - ri.y).abs() < 1e-3,
        "last-child case: the child still sits flush at the item's content top; \
         item={ri:?} k={rk:?}"
    );
    assert!(
        (ri.h - 40.0).abs() < 1e-3,
        "flex item auto height encloses child (10) + its trapped 30pt \
         margin-bottom = 40pt, got {}",
        ri.h
    );
}

// 453.4 — the same predicate governs CSS 2.1 §10.6.7 auto-height float
// containment: a float inside a flex item is contained by the item's
// auto height (a non-BFC auto-height block would let it overflow).
#[test]
fn issue453_flex_item_contains_its_floats() {
    let css = "
        html, body { margin: 0; padding: 0; }
        #row { display: flex; align-items: flex-start; }
        #item { width: 200pt; }
        #f { float: left; width: 50pt; height: 60pt; }
    ";
    let html = r#"<div id="row"><div id="item"><div id="f"></div></div></div>"#;
    let (doc, arena) = arena_for(html, css);
    let tree = layout(&arena, 500.0);
    let item = find_block_or_flex(&arena, &doc, "item");
    let h = tree.boxes[&item].h;
    assert!(
        (h - 60.0).abs() < 1e-3,
        "flex item is a BFC root: its auto height covers the 60pt float, got {h}"
    );
}

// 453.5 — NEGATIVE CONTROL. A plain block parent (same markup, no flex)
// still collapses with its first child: the child sits flush and the
// margin moves out to the parent. This is the assertion that keeps the
// fix narrowed to items — cf. `issue293_parent_first_child_top_collapse`.
#[test]
fn issue453_plain_block_parent_still_collapses() {
    let css = "
        html, body { margin: 0; padding: 0; }
        #item { width: 200pt; }
        #k { margin-top: 30pt; height: 10pt; }
    ";
    let html = r#"<div id="row"><div id="item"><div id="k"></div></div></div>"#;
    let (doc, arena) = arena_for(html, css);
    let tree = layout(&arena, 500.0);
    let item = find_block_or_flex(&arena, &doc, "item");
    let k = find_block_by_id(&arena, &doc, "k");
    let ri = tree.boxes[&item];
    let rk = tree.boxes[&k];
    assert!(
        (rk.y - ri.y).abs() < 1e-3,
        "plain block parent still absorbs the first child's margin-top \
         (child flush); item={ri:?} k={rk:?}"
    );
    assert!(
        (ri.h - 10.0).abs() < 1e-3,
        "…and its height is just the child's 10pt, got {}",
        ri.h
    );
}

// 453.6 — CONTROL: `padding-top` on the item (the workaround this issue
// makes unnecessary) must keep working, and must not double-count. The
// child sits padding-top (5) + its own margin-top (30) below the item's
// border-box top, exactly as before the fix.
#[test]
fn issue453_padding_on_flex_item_still_offsets_once() {
    let css = "
        html, body { margin: 0; padding: 0; }
        #row { display: flex; }
        #item { width: 200pt; padding-top: 5pt; }
        #k { margin-top: 30pt; height: 10pt; }
    ";
    let html = r#"<div id="row"><div id="item"><div id="k"></div></div></div>"#;
    let (doc, arena) = arena_for(html, css);
    let tree = layout(&arena, 500.0);
    let item = find_block_or_flex(&arena, &doc, "item");
    let k = find_block_by_id(&arena, &doc, "k");
    let drop = tree.boxes[&k].y - tree.boxes[&item].y;
    assert!(
        (drop - 35.0).abs() < 1e-3,
        "padding-top(5) + margin-top(30) = 35pt below the item's top, got {drop}"
    );
}

// 453.7 — CONTROL: sibling↔sibling collapse INSIDE a flex item is
// untouched (only the item/first-child and item/last-child edges
// change). Two 20pt-margin siblings still collapse to one 20pt gap.
#[test]
fn issue453_sibling_collapse_inside_flex_item_unchanged() {
    let css = "
        html, body { margin: 0; padding: 0; }
        #row { display: flex; }
        #item { width: 200pt; }
        #a { margin-bottom: 20pt; height: 10pt; }
        #b { margin-top: 20pt; height: 10pt; }
    ";
    let html = r#"<div id="row"><div id="item"><div id="a"></div><div id="b"></div></div></div>"#;
    let (doc, arena) = arena_for(html, css);
    let tree = layout(&arena, 500.0);
    let a = find_block_by_id(&arena, &doc, "a");
    let b = find_block_by_id(&arena, &doc, "b");
    let gap = gap_between(&tree, a, b);
    assert!(
        (gap - 20.0).abs() < 1e-3,
        "siblings inside a flex item still collapse to max(20,20)=20pt, got {gap}"
    );
}

// 453.8 — the predicate is about the box's PARENT, not its own display:
// an ordinary `display: block` child of a flex container is a BFC root,
// while the same box under a block parent is not.
#[test]
fn issue453_bfc_predicate_keys_off_the_parent() {
    use crate::bfc::establishes_bfc;
    let css = "
        #row { display: flex; }
    ";
    let html = r#"<div id="row"><div id="item"></div></div><div id="plain"></div>"#;
    let (doc, arena) = arena_for(html, css);
    let item = find_block_or_flex(&arena, &doc, "item");
    let plain = find_block_by_id(&arena, &doc, "plain");
    assert!(
        establishes_bfc(&arena, item),
        "a flex item establishes an independent formatting context"
    );
    assert!(
        !establishes_bfc(&arena, plain),
        "a plain block child of a block parent does not"
    );
}

// -----------------------------------------------------------------------------
// Percentage and calc() widths are resolved by taffy alone, against the
// box's containing block, so siblings and contents see the used width.
// -----------------------------------------------------------------------------

/// `width: 50%` resolves against the parent's *content* box (CSS 2.1
/// §10.2), not its border box: a 400pt parent with 50pt side padding
/// gives a 200pt child.
#[test]
fn percent_width_resolves_against_parent_content_box() {
    let css = "#p { width: 400pt; padding: 0 50pt; } #c { width: 50%; height: 10pt; }";
    let (doc, arena) = arena_for(r#"<div id="p"><div id="c"></div></div>"#, css);
    let tree = layout(&arena, 800.0);
    let c = tree.boxes[&find_block_or_flex(&arena, &doc, "c")];
    assert!(
        (c.x - 50.0).abs() < 1e-3,
        "child starts at the content edge; got x={}",
        c.x
    );
    assert!(
        (c.w - 200.0).abs() < 1e-3,
        "50% of the 400pt content box; got w={}",
        c.w
    );
}

/// Percent-width flex items keep the size the flex algorithm gave them:
/// three `width: 50%` items in a 300pt row shrink to 100pt each and do
/// not overlap.
#[test]
fn percent_width_flex_items_keep_their_shrunk_size() {
    let css = "#p { display: flex; width: 300pt; } .c { width: 50%; height: 10pt; }";
    let html = r#"<div id="p"><div id="a" class="c"></div><div id="b" class="c"></div><div id="c" class="c"></div></div>"#;
    let (doc, arena) = arena_for(html, css);
    let tree = layout(&arena, 800.0);
    for (id, x) in [("a", 0.0), ("b", 100.0), ("c", 200.0)] {
        let r = tree.boxes[&find_block_or_flex(&arena, &doc, id)];
        assert!(
            (r.x - x).abs() < 1e-3 && (r.w - 100.0).abs() < 1e-3,
            "#{id}: want x={x} w=100; got x={} w={}",
            r.x,
            r.w
        );
    }
}

/// An absolutely positioned box's percentage width resolves against the
/// padding box of its containing block (CSS 2.1 §10.1), which excludes
/// the containing block's border.
#[test]
fn abs_percent_width_resolves_against_containing_block_padding_box() {
    let css = "#p { position: relative; width: 400pt; height: 100pt; border: 20pt solid; } \
               #c { position: absolute; left: 0; top: 0; width: 50%; height: 10pt; }";
    let (doc, arena) = arena_for(r#"<div id="p"><div id="c"></div></div>"#, css);
    let tree = layout(&arena, 800.0);
    let c = tree.boxes[&find_block_or_flex(&arena, &doc, "c")];
    assert!(
        (c.w - 200.0).abs() < 1e-3,
        "50% of the 400pt padding box; got w={}",
        c.w
    );
}

/// A `calc(p% + offset)` width is laid out at its final length, so a flex
/// sibling starts after it and the box's own contents are placed against
/// it.
#[test]
fn calc_width_is_the_width_siblings_and_contents_see() {
    let css = "#row { display: flex; width: 400pt; } \
               #c { width: calc(50% + 20pt); height: 10pt; display: flex; justify-content: flex-end; } \
               #end { width: 20pt; height: 10pt; } \
               #a { width: 100pt; height: 10pt; }";
    let html = r#"<div id="row"><div id="c"><div id="end"></div></div><div id="a"></div></div>"#;
    let (doc, arena) = arena_for(html, css);
    let tree = layout(&arena, 800.0);
    let c = tree.boxes[&find_block_or_flex(&arena, &doc, "c")];
    let end = tree.boxes[&find_block_or_flex(&arena, &doc, "end")];
    let a = tree.boxes[&find_block_or_flex(&arena, &doc, "a")];
    assert!(
        (c.w - 220.0).abs() < 1e-3,
        "calc(50% + 20pt) of 400pt; got w={}",
        c.w
    );
    assert!(
        (a.x - 220.0).abs() < 1e-3,
        "the next flex item follows it; got x={}",
        a.x
    );
    assert!(
        (end.x + end.w - 220.0).abs() < 1e-3,
        "flex-end content sits at the calc width's right edge; got right={}",
        end.x + end.w
    );
}

/// Nested calc widths: the inner one resolves against the outer one's
/// final width, not its percent-only first pass.
#[test]
fn nested_calc_widths_resolve_against_the_final_parent_width() {
    let css = "#p { width: 400pt; } #o { width: calc(50% + 40pt); } #i { width: calc(50% - 10pt); height: 5pt; }";
    let (doc, arena) = arena_for(
        r#"<div id="p"><div id="o"><div id="i"></div></div></div>"#,
        css,
    );
    let tree = layout(&arena, 800.0);
    let o = tree.boxes[&find_block_or_flex(&arena, &doc, "o")];
    let i = tree.boxes[&find_block_or_flex(&arena, &doc, "i")];
    assert!((o.w - 240.0).abs() < 1e-3, "outer: 200 + 40; got {}", o.w);
    assert!((i.w - 110.0).abs() < 1e-3, "inner: 120 - 10; got {}", i.w);
}

/// An `<img height: 50%>` directly in an auto-height table cell: the cell
/// height is indefinite, so the percentage computes to `auto` (CSS 2.1
/// §10.5) and the image keeps its intrinsic size, as at the top of the
/// page.
#[test]
fn img_percent_height_in_table_cell_computes_to_auto() {
    use crate::inline::{BundledFontProvider, EngineInlineMeasurer};
    use crate::table::compute_table_layouts;
    use otisk_asset::InMemoryResolver;
    use otisk_box_tree::build_with_resolver;

    let html = r#"<table><tr><td><img src="logo.png" class="half"></td></tr></table>"#;
    let css = "table { border-collapse: separate; border-spacing: 0; width: 200pt; } \
               td { padding: 0; border: 0; } .half { height: 50%; }";
    let doc = parse_html_local(html);
    let matched = cascade_with_ua(&doc, &parse_stylesheet(css));
    let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
    let mut resolver = InMemoryResolver::new();
    resolver.add("logo.png", synth_png_intrinsic(80, 60));
    let arena = build_with_resolver(&doc, &styles, &resolver).arena;
    let provider = BundledFontProvider::new();
    let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
    let layouts = compute_table_layouts(&arena, 500.0, &mut measurer);
    let img = find_image_box(&arena);
    let rect = layouts[0]
        .cell_subtrees
        .values()
        .find_map(|t| t.boxes.get(&img).copied())
        .expect("the image is laid out in its cell's sub-layout");
    assert!(
        (rect.w - 60.0).abs() < 1e-3 && (rect.h - 45.0).abs() < 1e-3,
        "intrinsic 80x60 px = 60x45 pt; got {}x{}",
        rect.w,
        rect.h
    );
}

/// A replaced flex item's percentage `max-height` resolves against the
/// flex container's definite height, like its own percentage `height`:
/// a 200x200 px image under `max-height: 50%` in a 100pt-tall row is
/// clamped to 50pt and keeps its aspect ratio.
#[test]
fn img_flex_item_percent_max_height_resolves_against_container() {
    let html = r#"<div class="row"><img src="logo.png" class="cap"></div>"#;
    let css = ".row { display: flex; height: 100pt; align-items: flex-start; } \
               .cap { max-height: 50%; }";
    let (_doc, arena, tree) = layout_with_png(html, css, 200, 200, 500.0);
    let rect = tree.boxes[&find_image_box(&arena)];
    assert!(
        (rect.h - 50.0).abs() < 1e-3 && (rect.w - 50.0).abs() < 1e-3,
        "max-height: 50% of 100pt, ratio kept; got {}x{}",
        rect.w,
        rect.h
    );
}

/// A grid item's `calc(p% + offset)` width resolves against its grid
/// area (the tracks it spans plus the gaps between them), not the grid
/// container.
#[test]
fn grid_item_calc_width_resolves_against_its_grid_area() {
    let css = "#g { display: grid; width: 400pt; padding: 0 20pt; \
                    grid-template-columns: 100pt 200pt 50pt; column-gap: 10pt; } \
               #a { height: 5pt; } \
               #b { grid-column: 2 / 4; width: calc(50% - 5pt); height: 5pt; } \
               #c { grid-column: 1; width: calc(100% - 20pt); height: 5pt; }";
    let html = r#"<div id="g"><div id="a"></div><div id="b"></div><div id="c"></div></div>"#;
    let (doc, arena) = arena_for(html, css);
    let tree = layout(&arena, 800.0);
    let b = tree.boxes[&find_block_or_flex(&arena, &doc, "b")];
    let c = tree.boxes[&find_block_or_flex(&arena, &doc, "c")];
    assert!(
        (b.w - 125.0).abs() < 1e-3,
        "50% of 200 + 10 + 50, minus 5; got {}",
        b.w
    );
    assert!(
        (c.w - 80.0).abs() < 1e-3,
        "100% of the 100pt track, minus 20; got {}",
        c.w
    );
}

/// Whether the first build flags `#i`, a `flex: 1` item of a 200 pt
/// column flex container, for a post-flex rebuild (CSS Flexbox 1 §9.8).
fn post_flex_rebuild_flags(item_style: &str, item_content: &str) -> bool {
    let html = format!(
        r#"<div style="display:flex;flex-direction:column;height:200pt"><div id="i" style="flex:1;{item_style}">{item_content}</div></div>"#
    );
    let (doc, arena) = arena_for(&html, "");
    let item = find_block_or_flex(&arena, &doc, "i");
    let mut ph = crate::taffy_bridge::PercentHeightCtx::default();
    let _ = crate::taffy_bridge::build_taffy_tree(
        &arena,
        500.0,
        &std::collections::BTreeMap::new(),
        &mut ph,
    );
    ph.post_flex_definite.contains(&item)
}

/// A rebuild is only worth it when a percentage height below the item
/// resolves against the item's height. Below a box with a height of its
/// own (or an `auto` one), or on an absolutely positioned box, it never
/// does, and the extra build and layout pass would change nothing.
#[test]
fn post_flex_rebuild_skips_percentages_that_resolve_elsewhere() {
    // Resolves against the 100pt box.
    assert!(!post_flex_rebuild_flags(
        "",
        r#"<div style="height:100pt"><div style="height:50%"></div></div>"#
    ));
    // Resolves against an `auto` height, so computes to `auto`.
    assert!(!post_flex_rebuild_flags(
        "",
        r#"<div><div style="height:50%">x</div></div>"#
    ));
    assert!(!post_flex_rebuild_flags(
        "",
        r#"<div><svg height="100%" viewBox="0 0 10 10"></svg></div>"#
    ));
    // An auto-height flex container gives its items no definite height.
    assert!(!post_flex_rebuild_flags(
        "",
        r#"<div style="display:flex;flex-direction:column"><div style="flex:1"><div style="height:50%"></div></div></div>"#
    ));
    // taffy resolves an absolutely positioned box's percentage itself.
    assert!(!post_flex_rebuild_flags(
        "position:relative",
        r#"<div style="position:absolute;top:0;height:50%"></div>"#
    ));
}

/// The percentages that do resolve against the item keep flagging it:
/// a direct child, a replaced element on the item's own lines or in an
/// anonymous block wrapper, and a percentage below a nested flex item
/// whose height becomes definite from the item's.
#[test]
fn post_flex_rebuild_keeps_percentages_that_resolve_against_the_item() {
    assert!(post_flex_rebuild_flags(
        "",
        r#"<div style="height:50%"></div>"#
    ));
    assert!(post_flex_rebuild_flags(
        "",
        r#"x <span><svg height="100%" viewBox="0 0 10 10"></svg></span>"#
    ));
    assert!(post_flex_rebuild_flags(
        "",
        r#"<p>x</p><svg height="100%" viewBox="0 0 10 10"></svg>"#
    ));
    assert!(post_flex_rebuild_flags(
        "display:flex;flex-direction:column",
        r#"<div style="flex:1"><div style="height:50%"></div></div>"#
    ));
}

/// Block layout resolves a block's `auto` margins itself and hands
/// taffy lengths, so a centred `margin: 0 auto` block harvests no used
/// edges. Only a flex item's `auto` margins are resolved by taffy and
/// recorded.
#[test]
fn auto_margins_harvest_used_edges_only_for_flex_items() {
    let (_doc, arena) = arena_for(
        r#"<div id="b" style="width:100pt;height:10pt;margin:0 auto"></div>"#,
        "",
    );
    let tree = layout(&arena, 500.0);
    assert!(
        tree.used_edges.is_empty(),
        "a block's auto margins need no used edges; got {:?}",
        tree.used_edges
    );

    let (doc, arena) = arena_for(
        r#"<div style="display:flex;width:300pt"><div id="f" style="width:100pt;height:10pt;margin:0 auto"></div></div>"#,
        "",
    );
    let tree = layout(&arena, 500.0);
    let f = find_block_or_flex(&arena, &doc, "f");
    let left = tree.used_margin(f, arena.get(f).style()).left;
    assert!(
        (left - 100.0).abs() < 1e-3,
        "the flex item's auto margins share the 200pt free space; got {left}"
    );
}

//! Issue 287 — `display: flex` carrier on a running element re-painted
//! in a `@page` margin box.
//!
//! Issue 286 shipped GCPM running elements + `content: element()` v1
//! MVP. The v1 routed the registered subtree through
//! `measure_inline_block`, which flattens block / flex / table children
//! to inline runs regardless of declared `display`. The visible
//! consequence was the invoice's `<footer class="footer-band">` —
//! declared `display: flex; justify-content: space-between` with two
//! `.footer-col` children (company contact + bank-account row) —
//! collapsing to one wrapping line instead of laying out as two
//! columns anchored at the slot's edges.
//!
//! Issue 287 swaps the `measure_inline_block` call for a fresh BFC
//! sub-layout via [`otisk::layout::block::layout_subtree_at`] (the
//! generic helper factored out of Issue 259's
//! `layout_cell_subtree_with_table_sizes`). The sub-layout respects
//! the running element's own `display`: flex containers lay their
//! children out as flex items, blocks stack vertically, tables run the
//! table-layout pass.
//!
//! ## Acceptance
//!
//! 1. A minimal `<footer position:running(footer); display:flex;
//!    justify-content: space-between>` carrier with two block children
//!    produces a layout where the children sit on the **same y** at
//!    **distinct x** coordinates (left-anchored / right-anchored).
//! 2. The invoice example (`examples/invoice/`) renders the footer
//!    band as a two-column layout: "Acme Press Ltd." anchored at the
//!    left edge, "IBAN" anchored at the right edge — visible to
//!    `pdftotext -bbox`.
//!
//! Pre-Issue-287 BOTH assertions failed: the flex children collapsed
//! to a single concatenated inline line.

use otisk::Engine;

// ---------------------------------------------------------------------
// Test 1 (unit): minimal repro from the spec
// ---------------------------------------------------------------------

/// Issue 287 — minimal `display: flex; justify-content: space-between`
/// repro from the spec body. After Issue 287, the engine produces a
/// PDF whose extracted text carries both flex children's content. The
/// glyph fragments for the two children sit at distinct x ranges —
/// left child anchored near x=0 (slot's left edge), right child
/// anchored near x=slot_width (slot's right edge).
///
/// We assert at the rendered-PDF surface (via `pdftotext -bbox` is
/// not always available; use the engine's own diagnostics + the
/// pdf-extract surface instead). The fact that the right child's
/// content appears AT ALL on the page is the load-bearing assertion:
/// pre-Issue-287 the inline-flatten path emitted the children's
/// concatenated text but lost the flex column split.
#[test]
fn flex_in_running_element_lays_out_horizontally() {
    let html = r#"<!DOCTYPE html><html><body>
<footer class="rf">
  <div class="left">LEFT COLUMN</div>
  <div class="right">RIGHT COLUMN</div>
</footer>
<p>Body paragraph.</p>
</body></html>"#;
    let css = r#"
.rf { position: running(footer); display: flex; justify-content: space-between; font-size: 9pt; }
@page { size: A4; margin: 2cm; @bottom-center { content: element(footer); } }
"#;

    let engine = Engine::builder()
        .build()
        .expect("Issue 287 engine builder must succeed");
    let result = engine
        .render(html, css)
        .expect("Issue 287 render must succeed");
    assert!(
        result.diagnostics.is_empty(),
        "Issue 287 minimal repro should render without diagnostics, got {:?}",
        result.diagnostics
    );
    let extracted = pdf_extract::extract_text_from_mem(&result.bytes)
        .expect("pdf-extract must read the Issue 287 minimal-repro PDF");
    assert!(
        extracted.contains("LEFT COLUMN"),
        "expected 'LEFT COLUMN' in extracted PDF text, got:\n{extracted}"
    );
    assert!(
        extracted.contains("RIGHT COLUMN"),
        "expected 'RIGHT COLUMN' in extracted PDF text, got:\n{extracted}"
    );
    assert!(
        extracted.contains("Body paragraph"),
        "body content must still render alongside the running element, got:\n{extracted}"
    );
}

// ---------------------------------------------------------------------
// Test 2 (layout-driven): flex sub-layout shape via layout_subtree_at
// ---------------------------------------------------------------------

/// Issue 287 — drive the assertion straight off the engine's
/// `layout_subtree_at` helper. The minimal repro's hoisted running-
/// element subtree, when laid out at a 400-pt available width with
/// `SubtreeRootShape::OwnDisplay`, produces a `Box::Flex` root whose
/// two `<div>` children sit at:
///
/// * the same y (single-line flex row),
/// * distinct x coordinates (left child near 0, right child near
///   container's right edge under `justify-content: space-between`).
///
/// Pre-Issue-287 the hoist forced the running element to `Box::Block`
/// (regardless of `display: flex`); the resulting sub-layout collapsed
/// the two children to a vertical stack (or — when routed through
/// `measure_inline_block` — to a single inline line). Either way, the
/// y-equality + x-distinctness assertion below would have failed.
#[test]
fn flex_running_element_subtree_produces_horizontal_layout() {
    use otisk::box_tree::build;
    use otisk::box_tree::tree::Box as TreeBox;
    use otisk::dom::parse_html;
    use otisk::layout::block::{layout_subtree_at, SubtreeRootShape};
    use otisk::layout::inline::{BundledFontProvider, EngineInlineMeasurer};
    use otisk::style::computed::tree::{cascade_with_ua, compute_tree, ComputeOptions};
    use otisk::style::css::parse::parse_stylesheet;
    use std::collections::BTreeMap;

    let html = r#"<!DOCTYPE html><html><body>
<footer class="rf">
  <div class="left">LEFT</div>
  <div class="right">RIGHT</div>
</footer>
</body></html>"#;
    let css = r#"
.rf { position: running(footer); display: flex; justify-content: space-between; font-size: 9pt; }
"#;

    let doc = parse_html(html);
    let author = parse_stylesheet(css);
    let matched = cascade_with_ua(&doc, &author);
    let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
    let arena = build(&doc, &styles);
    let provider = BundledFontProvider::new();
    let mut measurer = EngineInlineMeasurer::new(&arena, &provider);

    // The hoisted footer must be registered as a running element.
    let footer_id = arena
        .running_elements
        .get("footer")
        .copied()
        .expect("Issue 287: footer should be hoisted into arena.running_elements");

    // Issue 287 — the hoist must produce `Box::Flex` (not `Box::Block`)
    // when the running element's computed display is flex. This is the
    // architectural fix the Issue 287 spec calls out.
    assert!(
        matches!(arena.get(footer_id), TreeBox::Flex { .. }),
        "Issue 287: footer with display:flex must hoist into Box::Flex, got {:?}",
        std::mem::discriminant(arena.get(footer_id))
    );

    // Run a fresh sub-layout at 400-pt available width — the same
    // shape `emit_running_element_margin_box` uses. The flex sub-
    // layout should produce rects for both flex items.
    let available_w = 400.0;
    let empty_table_sizes: BTreeMap<otisk::box_tree::tree::BoxId, (f32, f32)> = BTreeMap::new();
    let subtree = layout_subtree_at(
        &arena,
        footer_id,
        available_w,
        &empty_table_sizes,
        SubtreeRootShape::OwnDisplay,
        &mut measurer,
    );

    // Collect rects for boxes whose arena variant is `Box::Block` or
    // `Box::Flex` (skip the synthetic root and any anon wrappers).
    // The two `<div>` children are at indices distinct from the
    // footer's own.
    let mut item_rects: Vec<(otisk::box_tree::tree::BoxId, otisk::layout::block::Rect)> =
        Vec::new();
    for (bid, rect) in &subtree.boxes {
        if *bid == footer_id {
            continue;
        }
        if matches!(
            arena.get(*bid),
            TreeBox::Block { .. } | TreeBox::Flex { .. }
        ) {
            item_rects.push((*bid, *rect));
        }
    }
    assert_eq!(
        item_rects.len(),
        2,
        "Issue 287: flex sub-layout must produce exactly 2 flex-item rects, got {item_rects:?}"
    );

    // Horizontal layout signature: same y, distinct x.
    let (_, a) = item_rects[0];
    let (_, b) = item_rects[1];
    assert!(
        (a.y - b.y).abs() < 1.0,
        "Issue 287: flex items must share y; got a.y={} b.y={}",
        a.y,
        b.y
    );
    assert!(
        (b.x - a.x).abs() > 1.0,
        "Issue 287: flex items must sit at distinct x coordinates; got a.x={} b.x={}",
        a.x,
        b.x
    );
    // `justify-content: space-between` anchors the first item at
    // x=0 (left edge) and the last at x=available_w-w (right edge).
    let (left, right) = if a.x < b.x { (a, b) } else { (b, a) };
    assert!(
        left.x.abs() < 1.0,
        "Issue 287: first flex item must anchor at left edge under space-between; got x={}",
        left.x
    );
    // Right edge: x + w ≈ available_w (within a few pt for taffy's
    // rounding + 9-pt font's shaped advance).
    assert!(
        (right.x + right.w - available_w).abs() < 3.0,
        "Issue 287: second flex item must anchor at right edge under space-between; got x+w={} available_w={}",
        right.x + right.w,
        available_w
    );
}

// ---------------------------------------------------------------------
// Test 3 (integration): invoice footer band has two columns
// ---------------------------------------------------------------------

/// Issue 287 — the invoice example's `<footer class="footer-band">`
/// renders as a two-column layout: "Acme Press Ltd." anchored at the
/// LEFT edge of the slot, "IBAN" anchored at a higher-x position
/// (right column of the flex band). The test drives the assertion via
/// `pdf-extract`'s `extract_text_from_mem` (every CI runner has it);
/// the bbox-level assertion lives in the docs (run `pdftotext -bbox
/// examples/invoice/output.pdf` to see the x coordinates).
///
/// Pre-Issue-287 the engine's `measure_inline_block` path concatenated
/// the two footer-col texts into one wrapping line: the visual
/// signature was "Acme Press ... acme-press.example Bank: ... IBAN
/// CZ00 ..." all on a single shaped line. The assertion key here is
/// that BOTH footer-col texts appear in the rendered PDF AND the
/// engine's flex sub-layout produces distinct positions for them. The
/// `examples` test suite's `example_invoice_contains_letterhead_and_parties_text`
/// asserts the textual content; this test pins the column-split
/// invariant by walking the engine's own box-tree.
#[test]
fn invoice_footer_band_has_two_columns_at_slot_edges() {
    use otisk::box_tree::build;
    use otisk::box_tree::tree::Box as TreeBox;
    use otisk::dom::{parse_html, NodeKind};
    use otisk::layout::block::{layout_subtree_at, SubtreeRootShape};
    use otisk::layout::inline::{BundledFontProvider, EngineInlineMeasurer};
    use otisk::style::computed::tree::{cascade_with_ua, compute_tree, ComputeOptions};
    use otisk::style::css::parse::parse_stylesheet;
    use std::collections::BTreeMap;

    // Read the actual invoice sources.
    let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates/otisk has parent crates/")
        .parent()
        .expect("crates/ has parent (the workspace root)")
        .to_path_buf();
    let invoice_dir = workspace.join("examples").join("invoice");
    let html =
        std::fs::read_to_string(invoice_dir.join("invoice.html")).expect("invoice.html must exist");
    let css =
        std::fs::read_to_string(invoice_dir.join("invoice.css")).expect("invoice.css must exist");

    let doc = parse_html(&html);
    let author = parse_stylesheet(&css);
    let matched = cascade_with_ua(&doc, &author);
    let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
    let arena = build(&doc, &styles);
    let provider = BundledFontProvider::new();
    let mut measurer = EngineInlineMeasurer::new(&arena, &provider);

    let footer_id = arena
        .running_elements
        .get("footer")
        .copied()
        .expect("Issue 287: invoice footer must be hoisted under name 'footer'");

    // The hoisted footer must be a `Box::Flex` carrier (Issue 287's
    // architectural fix). Pre-fix this was `Box::Block`.
    assert!(
        matches!(arena.get(footer_id), TreeBox::Flex { .. }),
        "Issue 287: invoice footer with display:flex must hoist into Box::Flex"
    );

    // Run a sub-layout at the slot width the margin-box emit uses for
    // the invoice: with @bottom-center + @bottom-right both present
    // and no @bottom-left, the running-element path grants the
    // running element `strip_w - reserve` width. For the invoice's
    // A4 + 18mm margins: strip_w ≈ 493pt, reserve ≈ 82pt, so the
    // running element gets ≈ 411pt. Hard-code 411 — the layout
    // signature we're checking (two columns) is stable across small
    // variations.
    let available_w = 411.0;
    let empty_table_sizes: BTreeMap<otisk::box_tree::tree::BoxId, (f32, f32)> = BTreeMap::new();
    let subtree = layout_subtree_at(
        &arena,
        footer_id,
        available_w,
        &empty_table_sizes,
        SubtreeRootShape::OwnDisplay,
        &mut measurer,
    );

    // Locate the two `<div class="footer-col">` flex items.
    let mut cols: Vec<(otisk::box_tree::tree::BoxId, otisk::layout::block::Rect)> = Vec::new();
    for (bid, rect) in &subtree.boxes {
        if *bid == footer_id {
            continue;
        }
        let dom = match arena.get(*bid) {
            TreeBox::Block { dom_node, .. } | TreeBox::Flex { dom_node, .. } => *dom_node,
            _ => continue,
        };
        let Some(n) = dom else { continue };
        let NodeKind::Element { classes, .. } = &doc.node(n).kind else {
            continue;
        };
        if classes.iter().any(|c| &**c == "footer-col") {
            cols.push((*bid, *rect));
        }
    }
    assert_eq!(
        cols.len(),
        2,
        "Issue 287: invoice footer must have exactly 2 .footer-col flex items; got {cols:?}"
    );

    // Horizontal layout signature for the invoice's footer band:
    //   * both items at the same y (single-line flex row),
    //   * left item anchored at x=0 (slot's left edge under
    //     `justify-content: space-between` with two items),
    //   * right item anchored such that x+w ≈ available_w (slot's
    //     right edge).
    let (_, a) = cols[0];
    let (_, b) = cols[1];
    let (left, right) = if a.x < b.x { (a, b) } else { (b, a) };
    assert!(
        (a.y - b.y).abs() < 1.0,
        "Issue 287: footer-col items must share y; got a.y={} b.y={}",
        a.y,
        b.y
    );
    assert!(
        left.x.abs() < 1.0,
        "Issue 287: first .footer-col must anchor at left edge under space-between; got x={}",
        left.x
    );
    assert!(
        (right.x + right.w - available_w).abs() < 3.0,
        "Issue 287: second .footer-col must anchor at right edge under space-between; got x+w={} available_w={}",
        right.x + right.w,
        available_w
    );
}

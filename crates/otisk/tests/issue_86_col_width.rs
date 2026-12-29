//! Issue 86 — `<col>` / `<colgroup>` declared column widths.
//!
//! These two cases are box-tree + table-layout *integration* tests: they
//! build a `BoxArena` and then run `compute_table_layouts` over it. They
//! lived in `box_tree/tests.rs` while box_tree was an engine module, but
//! the box-tree builder is now the `otisk-box-tree` crate, which sits *below*
//! `layout` — so a test that pulls in `otisk::layout` cannot live inside
//! that crate's own unit tests. They belong here, at the engine level,
//! where both `otisk::box_tree` and `otisk::layout` are reachable.

use otisk::box_tree::build;
use otisk::dom::parse_html;
use otisk::layout::inline::{BundledFontProvider, EngineInlineMeasurer};
use otisk::layout::table::compute_table_layouts;
use otisk::style::computed::tree::{cascade_with_ua, compute_tree, ComputeOptions};
use otisk::style::css::parse::parse_stylesheet;

/// Build a box-tree arena from raw HTML + author CSS via the public engine
/// pipeline (mirrors the old `box_tree/tests.rs::build_for` helper).
fn build_arena(html: &str, css: &str) -> otisk::box_tree::BoxArena {
    let doc = parse_html(html);
    let author = parse_stylesheet(css);
    let matched = cascade_with_ua(&doc, &author);
    let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
    build(&doc, &styles)
}

/// Issue 86 acceptance #2 — a single `<col>` element declaring
/// `width: 100pt` makes its column exactly 100 pt wide regardless of
/// the cell's intrinsic content width.
#[test]
fn issue_86_colgroup_with_single_col_pins_column_width() {
    let html = r#"<table><colgroup><col id="c1"></colgroup><tr><td>cell</td></tr></table>"#;
    let css = "#c1 { width: 100pt; }";
    let arena = build_arena(html, css);
    let provider = BundledFontProvider::new();
    let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
    // Generous page width so `table { width: auto }` resolves to the
    // natural width (the col-declared width).
    let layouts = compute_table_layouts(&arena, 600.0, &mut measurer);
    assert_eq!(layouts.len(), 1, "expected exactly one table layout");
    let layout = &layouts[0];
    assert_eq!(
        layout.cells.len(),
        1,
        "expected one cell, got {}",
        layout.cells.len()
    );
    let cell = layout.cells.values().next().unwrap();
    // Cell width must equal the declared column width (within FP epsilon).
    assert!(
        (cell.w - 100.0).abs() < 0.5,
        "cell width must equal `<col>` declared 100pt; got {}",
        cell.w
    );
}

/// Issue 86 acceptance #3 — `<col span="3">` declares the same width
/// for three consecutive columns. With three single-cell columns each
/// 50 pt wide, the rendered table is 150 pt wide.
#[test]
fn issue_86_col_span_repeats_declared_width_across_columns() {
    let html = r#"<table><colgroup><col id="c1" span="3"></colgroup>
            <tr><td>a</td><td>b</td><td>c</td></tr></table>"#;
    let css = "#c1 { width: 50pt; }";
    let arena = build_arena(html, css);
    let provider = BundledFontProvider::new();
    let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
    let layouts = compute_table_layouts(&arena, 600.0, &mut measurer);
    assert_eq!(layouts.len(), 1);
    let layout = &layouts[0];
    assert_eq!(layout.cells.len(), 3, "expected three cells");
    for (id, cell) in &layout.cells {
        assert!(
            (cell.w - 50.0).abs() < 0.5,
            "cell {id:?} width must equal the span-repeated declared 50pt; got {}",
            cell.w
        );
    }
}

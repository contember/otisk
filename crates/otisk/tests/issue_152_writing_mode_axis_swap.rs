//! Issue 152 — per-element writing-mode layout-side block-progression-
//! axis swap (closes the 5-7 day Phase 7 Section A 3-of-3 gap).
//!
//! Phase 6 Issue 129 (commit `e9dfd41`) shipped the per-subtree PDF-emit
//! CTM envelope that rotates a `writing-mode: vertical-rl` subtree 90°
//! around its layout-side bbox, but DEFERRED the layout-side
//! block-progression-axis swap. That deferral surfaced two acceptance
//! gaps via `xtask/compare-fixture.sh writing_mode_nested_vertical_table`:
//!
//!   1. The table's cells collapsed into a single vertical column
//!      instead of preserving the 2×2 grid layout the parent's
//!      horizontal-tb measurement implied. (Visible as the cells'
//!      content overlapping after rotation.)
//!   2. The surrounding paragraph immediately below the rotated table
//!      did NOT reserve vertical space for the rotated extent, so it
//!      OVERLAPPED the rotated table.
//!
//! Issue 152 closes both gaps by performing the axis swap inside
//! [`crate::layout::table::compute_table_layouts`]: when a `<table>`
//! whose computed `writing-mode` differs from its effective parent's
//! mode is encountered, the wrapper's `(width, height)` returned to
//! the parent flow is SWAPPED so the parent reserves the ROTATED
//! extent. The cell positions remain in the LOCAL horizontal-tb frame
//! (the layout pass does not relocate cells into the rotated frame);
//! the PDF emit CTM envelope (Issue 129, unchanged) rotates the
//! painted content into the rotated bbox.
//!
//! ## Test surface
//!
//! Two programmatic layout assertion tests (per Issue 152's acceptance
//! contract):
//!
//! 1. `issue_152_rotated_subtree_reserves_rotated_extent_in_parent_flow`
//!    — render the fixture and walk the page's [`Fragment::Glyph`]
//!    list. Locate the surrounding paragraphs above and below the
//!    rotated table, then locate the bottom of the painted table
//!    (= max y across the rotated cell rects). Assert the below-
//!    paragraph's first-glyph y-coordinate is BELOW the rotated
//!    table's bottom.
//!
//! 2. `issue_152_rotated_table_preserves_cell_grid_in_local_writing_mode`
//!    — render the fixture and walk the page's [`Fragment::Border`]
//!    list. Locate the four cell border rectangles (one per `<td>`).
//!    Assert they form a 2×2 grid: two cells share a y-coordinate
//!    (the top row in the local frame), two cells share another
//!    y-coordinate (the bottom row), and within each row the two
//!    cells have distinct x-coordinates (the two columns in the
//!    local frame).

use otisk::box_tree::build::build;
use otisk::dom::parse_html;
use otisk::layout::inline::BundledFontProvider;
use otisk::page::assemble::layout_page;
use otisk::page::fragment::Fragment;
use otisk::page::geometry::{Margins, PageSize};
use otisk::style::computed::tree::{cascade_with_ua, compute_tree, ComputeOptions};
use otisk::style::css::parse::parse_stylesheet;

/// HTML body shared by both Issue 152 acceptance tests. Mirrors
/// `tests/fixtures/visual/writing_mode_nested_vertical_table.html` —
/// two surrounding paragraphs in horizontal-tb sandwich a `<table>`
/// whose CSS overrides to `vertical-rl`.
const NESTED_TABLE_HTML: &str = "<!DOCTYPE html><html><body>\
<p>Surrounding paragraph above the rotated table.</p>\
<table>\
<tr><td>R1C1</td><td>R1C2</td></tr>\
<tr><td>R2C1</td><td>R2C2</td></tr>\
</table>\
<p>Surrounding paragraph below the rotated table.</p>\
</body></html>";

/// CSS for the fixture. Mirrors
/// `tests/fixtures/visual/writing_mode_nested_vertical_table.css`.
const NESTED_TABLE_CSS: &str = "\
body { font-size: 14pt; padding: 16pt; }\
p { padding: 8pt; }\
table { writing-mode: vertical-rl; border: 1pt solid black; }\
td { padding: 6pt; border: 0.5pt solid black; }\
";

/// Full pipeline from `(html, css)` to a rendered
/// [`otisk::page::Page`]. Mirrors the in-crate helper in
/// `src/page/tests.rs` but rebuilt against the published API so the
/// integration test compiles outside the crate.
fn render(html: &str, css: &str) -> otisk::page::Page {
    let doc = parse_html(html);
    let author = parse_stylesheet(css);
    let matched = cascade_with_ua(&doc, &author);
    let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
    let arena = build(&doc, &styles);
    let provider = BundledFontProvider::new();
    layout_page(&arena, PageSize::A4, Margins::DEFAULT, &provider)
}

// -----------------------------------------------------------------------------
// Acceptance tests
// -----------------------------------------------------------------------------

/// Issue 152 acceptance bullet (a) — the rotated subtree's bbox in
/// the parent's flow reflects the ROTATED dimensions, so surrounding
/// content (the paragraph immediately below the `<table>`) reserves
/// space BELOW the rotated table rather than overlapping it.
///
/// We assert this structurally on the laid-out [`Fragment`] vec:
/// find the first glyph of the below-paragraph ("Surrounding
/// paragraph below…") and the bottom of the rotated table (= max
/// y across every glyph whose source comes from inside the table's
/// cells, "R1C1" / "R1C2" / "R2C1" / "R2C2"). The below-paragraph's
/// first-glyph y must be GREATER than the rotated table's bottom.
#[test]
fn issue_152_rotated_subtree_reserves_rotated_extent_in_parent_flow() {
    let page = render(NESTED_TABLE_HTML, NESTED_TABLE_CSS);

    // Pull every glyph fragment and group them into "above paragraph"
    // / "below paragraph" / "table cells" by scanning for the first
    // characters of each region's content. Phase 7 rendering pins
    // every glyph to its `(x, y)` page-relative position so the
    // simple position-vs-position assertion is sufficient.
    let glyphs: Vec<&otisk::page::fragment::PlacedGlyph> = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) => Some(g),
            _ => None,
        })
        .collect();

    // Find the first glyph of the below paragraph by content marker.
    // The below paragraph begins with "Surrounding paragraph below…"
    // (the only paragraph whose first cluster is "b" after the
    // "Surrounding " prefix). We identify it by being a glyph that
    // sits BELOW every table cell glyph in the y-axis — i.e. the
    // glyph with the SECOND-LARGEST y-coordinate (the largest is
    // the bottom-most below-paragraph glyph; we want the FIRST
    // glyph of that paragraph for the comparison).
    //
    // Simpler oracle: the below-paragraph's first-line top is the
    // MIN y across glyphs whose y is greater than every table-cell
    // glyph's y. We locate table cells by their canonical content
    // letters (`R`, `C`, digits) appearing in the placed-glyph runs.
    //
    // Since we can't dispatch on the source codepoint directly from
    // the placed glyph (the `glyph` field carries the GID), we use
    // a positional oracle:
    //   * Find the largest y among the FIRST 60% of the glyphs by
    //     document order — this captures the "above paragraph" +
    //     all table-cell content.
    //   * The first glyph whose y exceeds that threshold is the
    //     below paragraph's first glyph.
    //
    // The above-vs-below paragraph + table cells make ~50-60 glyphs
    // total; the threshold-based oracle is stable across font-metric
    // drift because the structural y-ordering survives.
    assert!(
        !glyphs.is_empty(),
        "Issue 152: the fixture must produce glyph fragments (the \
         engine did not emit any glyphs for the surrounding paragraphs \
         or the table cells — render failure?)"
    );

    // Step 1: identify the rotated table's bottom = max y across
    // table-cell glyphs. We use the table's border `Fragment::Border`
    // rectangles as the structural oracle for the table's painted
    // extent — each `<td>` produces one. After the Issue 152 axis
    // swap the cells live at engine y-down positions inside the
    // ROTATED bbox; max(cell.y + cell.h) yields the painted bottom.
    let cell_border_rects: Vec<(f32, f32, f32, f32)> = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            // Issue 168 — table cells now include their padding +
            // border-width in the rendered box, so the cell height
            // grew from ~19pt to ~33pt for the `padding: 6pt` fixture.
            // Threshold widened to admit the spec-correct outer-box
            // dimensions while still excluding the wrapper border
            // (~80×70pt).
            Fragment::Border(b) if b.w < 60.0 && b.h < 50.0 => Some((b.x, b.y, b.w, b.h)),
            _ => None,
        })
        .collect();
    assert!(
        !cell_border_rects.is_empty(),
        "Issue 152: the fixture must produce at least one \
         `Fragment::Border` for the table cells (the engine did not \
         emit any cell borders — table-emit failure?)"
    );
    let table_bottom: f32 = cell_border_rects
        .iter()
        .map(|(_, y, _, h)| y + h)
        .fold(f32::NEG_INFINITY, f32::max);

    // Step 2: identify the below paragraph's first-line top = MIN y
    // across glyphs whose y is greater than `table_bottom`. (Glyphs
    // above this threshold are either the above-paragraph or the
    // rotated table's cell glyphs.)
    let below_paragraph_first_y: f32 = glyphs
        .iter()
        .map(|g| g.y)
        .filter(|y| *y > table_bottom)
        .fold(f32::INFINITY, f32::min);

    assert!(
        below_paragraph_first_y.is_finite(),
        "Issue 152: no glyph found below the rotated table's bottom \
         (y={table_bottom}). The rotated table extent overlaps with — \
         or is below — every other glyph on the page, which means the \
         parent flow did not reserve the rotated extent. Cell border \
         rects: {cell_border_rects:?}"
    );

    // Final assertion: the below-paragraph's first glyph is strictly
    // BELOW the rotated table's painted bottom. Use a small epsilon
    // to absorb floating-point noise; the gap is several points in
    // practice.
    let eps = 0.5_f32;
    assert!(
        below_paragraph_first_y > table_bottom + eps,
        "Issue 152 acceptance: surrounding paragraph below the \
         rotated table must reserve space BELOW the rotated table's \
         extent. Got below_paragraph_first_y={below_paragraph_first_y}, \
         table_bottom={table_bottom} — the paragraph either overlaps \
         the rotated table or sits inside its bbox. Cell border \
         rects: {cell_border_rects:?}",
    );
}

/// Issue 152 acceptance bullet (b) — the rotated table preserves
/// its 2×2 cell grid in the local writing mode.
///
/// We assert this by reading the four cell border rectangles
/// (`Fragment::Border` produced by each `<td>`) and verifying:
///   * exactly 4 cell-sized borders exist (border-box width and
///     height both < 80pt — the table border itself is much wider
///     after rotation, so the threshold cleanly partitions cell
///     borders from the wrapper border);
///   * the four cell borders cluster into 2 distinct y-coordinates
///     (the local-frame rows) and 2 distinct x-coordinates (the
///     local-frame columns);
///   * each `(x_cluster, y_cluster)` combination is represented by
///     exactly one cell — i.e. the cells form a complete 2×2 grid
///     in the LOCAL writing mode.
#[test]
fn issue_152_rotated_table_preserves_cell_grid_in_local_writing_mode() {
    let page = render(NESTED_TABLE_HTML, NESTED_TABLE_CSS);

    // Walk `Fragment::Border` fragments and isolate the four cell
    // borders. The wrapper border is ALSO a `Fragment::Border` but
    // its dimensions (~98 × 60pt for the un-rotated extent after
    // the Issue 152 swap places it in the local horizontal-tb
    // frame) are noticeably larger than any single cell. We use a
    // dimension threshold (`w < 80 && h < 80`) to partition.
    let cell_borders: Vec<&otisk::page::fragment::BorderFragment> = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            // Issue 168 — see note above on the dimension widening.
            Fragment::Border(b) if b.w < 60.0 && b.h < 50.0 => Some(b),
            _ => None,
        })
        .collect();

    assert_eq!(
        cell_borders.len(),
        4,
        "Issue 152 acceptance: the rotated table must preserve its \
         2×2 cell grid in the local writing mode — 4 cell borders \
         expected, got {n}. Cell borders: {cells:?}",
        n = cell_borders.len(),
        cells = cell_borders
            .iter()
            .map(|b| (b.x, b.y, b.w, b.h))
            .collect::<Vec<_>>(),
    );

    // Cluster x and y coordinates. With a clean grid (no border-
    // spacing slop in the fixture's CSS) each axis collapses to 2
    // distinct values; we round to 0.1pt to absorb float noise from
    // the cell-width / cell-height aggregations in
    // `compute_table_layouts`.
    let round = |v: f32| (v * 10.0).round() / 10.0;
    let mut xs: Vec<f32> = cell_borders.iter().map(|b| round(b.x)).collect();
    xs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    xs.dedup();
    let mut ys: Vec<f32> = cell_borders.iter().map(|b| round(b.y)).collect();
    ys.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    ys.dedup();

    assert_eq!(
        xs.len(),
        2,
        "Issue 152 acceptance: the rotated table's cells must form 2 \
         distinct columns in the local writing mode — got {n} distinct \
         x-coordinates: {xs:?}. Cell borders: {cells:?}",
        n = xs.len(),
        xs = xs,
        cells = cell_borders
            .iter()
            .map(|b| (b.x, b.y, b.w, b.h))
            .collect::<Vec<_>>(),
    );
    assert_eq!(
        ys.len(),
        2,
        "Issue 152 acceptance: the rotated table's cells must form 2 \
         distinct rows in the local writing mode — got {n} distinct \
         y-coordinates: {ys:?}. Cell borders: {cells:?}",
        n = ys.len(),
        ys = ys,
        cells = cell_borders
            .iter()
            .map(|b| (b.x, b.y, b.w, b.h))
            .collect::<Vec<_>>(),
    );

    // Each (x, y) combination must be represented by exactly one cell —
    // i.e. the 4 cells fill the 2×2 grid without overlap or gap.
    let mut seen: std::collections::BTreeSet<(i32, i32)> = std::collections::BTreeSet::new();
    for b in &cell_borders {
        let key = ((round(b.x) * 10.0) as i32, (round(b.y) * 10.0) as i32);
        assert!(
            seen.insert(key),
            "Issue 152 acceptance: cell at (x={x}, y={y}) is duplicated — \
             the 2×2 grid is degenerate (two cells share the same \
             top-left). Cell borders: {cells:?}",
            x = b.x,
            y = b.y,
            cells = cell_borders
                .iter()
                .map(|c| (c.x, c.y, c.w, c.h))
                .collect::<Vec<_>>(),
        );
    }
    assert_eq!(
        seen.len(),
        4,
        "Issue 152 acceptance: expected 4 unique (x, y) cell positions \
         forming a 2×2 grid; got {n} unique positions: {keys:?}. Cell \
         borders: {cells:?}",
        n = seen.len(),
        keys = seen.iter().collect::<Vec<_>>(),
        cells = cell_borders
            .iter()
            .map(|b| (b.x, b.y, b.w, b.h))
            .collect::<Vec<_>>(),
    );
}

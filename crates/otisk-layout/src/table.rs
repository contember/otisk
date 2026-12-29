//! Issue 39 (basic) + Issue 60 (spanning + thead repetition) — CSS 2.1
//! §17 automatic table layout.
//!
//! This module is a **post-pass** over the standard block + inline
//! layout. The page assembler (`crate::page::assemble`) calls it once
//! after the single-column flow has been resolved; for every table
//! wrapper it returns a [`TableLayout`] that tells the emit walker
//! where to place each cell's content (background, border, glyphs).
//!
//! ## Algorithm (CSS 2.1 §17.5 automatic table layout, simplified)
//!
//! 1. **Collect rows.** Walk the wrapper's descendants in document
//!    order. The cell-bearing rows are grouped under header groups
//!    (`<thead>`), body groups (`<tbody>`, also the implicit one
//!    html5ever generates for bare `<tr>`s), and footer groups
//!    (`<tfoot>`). CSS 2.1 §17.5 says header rows render first, body
//!    rows next, footer rows last — we honour that order.
//!
//! 2. **Build the grid.** Walk every row left-to-right. For each cell
//!    look up its `colspan` / `rowspan` from `arena.cell_spans`, find
//!    the next free `(row, col)` slot via a "row occupancy" tracker,
//!    and stamp the cell into every grid slot it spans (CSS 2.1
//!    §17.5 — "the cells of the row span all the columns of the
//!    row"). The grid is materialised as `Vec<Vec<Option<BoxId>>>`,
//!    indexed `[row_idx][col_idx]`.
//!
//! 3. **Seed column preferred widths.** For non-spanning (`colspan
//!    == 1`) cells we measure their natural max-content at the page
//!    width and take the column-wise maximum. Spanning cells get a
//!    second pass: if `cell_pref > sum(col_pref[cols spanned])`, we
//!    distribute the excess **uniformly** across the spanned columns
//!    (CSS 2.1 §17.5.2.1 "Distributing the cell's intrinsic width
//!    across its columns"). Uniform distribution is one of the two
//!    permissible policies the spec allows — we pick it for byte-
//!    determinism and because it never produces a column wider than
//!    necessary for a non-spanning sibling.
//!
//! 4. **Resolve table width** (CSS 2.1 §17.5.2.2): `width: <length>`
//!    is honoured verbatim; `width: auto` clamps the natural width
//!    (column-pref sum + border-spacing budget) to the page content
//!    width. Slack is then distributed proportionally to make the
//!    final column-width vector sum to the table width.
//!
//! 5. **Measure row heights.** For every cell we re-measure its
//!    inline content at the *resolved* cell width (= sum of the
//!    spanned columns' widths). For non-spanning cells the row height
//!    = max(cell height). For a `rowspan > 1` cell, we record its
//!    raw measured height and, after all rows are sized, distribute
//!    the excess (if any) uniformly across the spanned rows so the
//!    cell's vertical extent fits — same CSS 2.1 §17.5.3 mechanism
//!    as the column path.
//!
//! 6. **Cell positions.**
//!    `x = sum of preceding column widths + border-spacing`,
//!    `y = sum of preceding row heights + border-spacing`.
//!    Spanning cells take their `(x, y)` from the *top-left* slot;
//!    their width / height equal the sum of the spanned column /
//!    row dimensions (plus the inter-cell border-spacing that the
//!    cell now spans across — CSS 2.1 §17.6.1).
//!
//! 7. **Caption.** The caption is laid out at the table's natural
//!    width regardless of side (CSS 2.1 §17.4 — the caption box's
//!    width is tied to the table's). `caption-side: top` (the initial
//!    value) stacks it above the row grid (rows start below it);
//!    Issue 340 — `caption-side: bottom` stacks it AFTER the grid
//!    (caption `y` = the grid's bottom edge incl. the trailing
//!    border-spacing). Wrapper height = caption + grid (top) or
//!    grid + caption (bottom) either way — no content is dropped.
//!
//! ## Header row repetition across page breaks (Issue 60)
//!
//! When a table breaks across pages, every page after the first re-
//! paints the `<thead>` rows at the page's top (CSS 2.1 §17.5 — "the
//! header and footer rows of a table can be visually repeated at each
//! page where the table spans"). The repetition is a pure-replay
//! operation:
//!
//!   * The body of the table is shifted down by `thead_height` on
//!     every page after the first, in addition to the row-break
//!     offset that pushed it onto a fresh page.
//!   * For each "after-first" page the assembler emits an extra copy
//!     of every header cell at the strip's top, using the *same*
//!     cached inline layout as the first emission. Same glyphs, same
//!     advances — no re-shape, no extra font subsetting cost.
//!
//! See [`TableLayout::thead_height`] and [`compute_row_break_offsets`]
//! for the data the assembler reads.
//!
//! ## What this module is NOT
//!
//! * `border-collapse: collapse`. Honoured via Issue 61's collapsed-
//!   edge grid; the per-cell border-emit path remains for the default
//!   `separate` mode.
//! * Anonymous-table HTML fixup is wired through Issue 86 (60.2) — the
//!   box-tree builder runs the CSS 2.1 §17.2.1 normalisation BEFORE
//!   emitting the table; this module only sees a well-formed table
//!   sub-tree.
//! * Column groups (`<colgroup>` / `<col>`) — Issue 86 (60.3) honours
//!   `width: <length>` declarations. Per-column `background-color`
//!   propagation is still Phase 6.
//! * `rowspan="0"` (span to end of row group) — Phase 4.
//! * `<tfoot>` repetition at every page bottom — Phase 4.
//!
//! ## Multi-page row splits
//!
//! The table layout itself does **not** know about pages — it lays the
//! table out as a single tall block. The page assembler is what splits
//! the table at row boundaries: when adding a row's content would
//! cross a page boundary, the assembler advances the table's flow
//! offset so the next row starts on a fresh page. Splitting *inside*
//! a row is out of scope; a row taller than the content area overflows
//! the new page and triggers the standard `OverflowTruncated`
//! diagnostic.
//!
//! ## Determinism
//!
//! No `HashMap` in the hot path. Rows and cells are collected in
//! depth-first arena order; the per-cell placement map is a
//! `BTreeMap` keyed by `BoxId`. Byte-equal input ⇒ byte-equal
//! placement output.

use std::collections::{BTreeMap, BTreeSet};

use crate::inline::{widest_line_natural_width, EngineInlineMeasurer};
use otisk_box_tree::tree::{Box, BoxArena, BoxId, TableKind};
use otisk_style::computed::style::{BorderSide, BorderStyle, SizeValue};
use otisk_style::css::property::{
    BorderCollapseValue, BoxSizingValue, BreakValue, CaptionSideValue, TableLayoutValue,
    VerticalAlignValue,
};
use otisk_style::css::value::{Color, Rgb};

/// Per-table layout: where each cell, row, and caption lives **inside
/// the table wrapper's content-box** (i.e. coordinates are
/// wrapper-relative; the assembler adds the wrapper's own page-relative
/// offset before emitting fragments).
#[derive(Clone, Debug)]
pub struct TableLayout {
    /// `BoxId` of the [`Box::Table`] with [`TableKind::Wrapper`].
    pub wrapper: BoxId,
    /// Resolved table width (the wrapper's content-box width).
    pub width: f32,
    /// Resolved table height (the wrapper's content-box height,
    /// including caption + every row).
    pub height: f32,
    /// Per-cell placement, keyed by the cell's `BoxId`. The rect is
    /// relative to the wrapper's content-box top-left (i.e. NOT
    /// page-relative; the assembler adds the wrapper offset).
    pub cells: BTreeMap<BoxId, CellPlacement>,
    /// Per-row top-y (relative to wrapper content-box) and height in
    /// points. Indexed by the row's `BoxId`. Used by the page-flow
    /// loop to decide where to split when the table overflows a page.
    pub rows: BTreeMap<BoxId, RowPlacement>,
    /// Caption placement, `None` when the table has no `<caption>`.
    /// Issue 340 — `caption-side: bottom` no longer drops the caption:
    /// the placement's [`CaptionPlacement::at_bottom`] flag is `true`
    /// and its `y` sits after the last row (+ trailing border-spacing).
    pub caption: Option<CaptionPlacement>,
    /// Issue 60 — rows in document order. The `BTreeMap` in `rows`
    /// is keyed by `BoxId`, which is *usually* document order but
    /// can diverge (anonymous boxes, html5ever's reordering of
    /// `<thead>` after `<tbody>`). Callers that need a real "first
    /// row first" walk use this slice.
    pub row_order: Vec<BoxId>,
    /// Issue 60 — header-row `BoxId`s (subset of `row_order`) in
    /// document order. Empty when the table has no `<thead>`. Used by
    /// the assembler's per-page replay of header rows.
    pub thead_rows: Vec<BoxId>,
    /// Issue 60 — header-rows' combined height (including the
    /// inter-row border-spacing that separates them from the first
    /// body row). Zero when [`Self::thead_rows`] is empty.
    pub thead_height: f32,
    /// Issue 88 — footer-row `BoxId`s (subset of `row_order`) in
    /// document order. Empty when the table has no `<tfoot>`. Used by
    /// the assembler's per-page replay of footer rows at the page
    /// bottom on every continuation page.
    pub tfoot_rows: Vec<BoxId>,
    /// Issue 88 — footer-rows' combined height (including the
    /// inter-row border-spacing that separates them from the last
    /// body row). Zero when [`Self::tfoot_rows`] is empty. Continuation
    /// pages reserve this height at the page bottom so the replayed
    /// `<tfoot>` strip has somewhere to land.
    pub tfoot_height: f32,
    /// Issue 61 — pre-computed collapsed-border edge grid, populated
    /// when the wrapper's `border-collapse` is `Collapse`. `None` in
    /// the default `Separate` mode (every cell paints its own borders
    /// via the existing per-cell border-emit path).
    ///
    /// When this is `Some`, the page assembler:
    ///   * Suppresses the per-cell `Fragment::Border` emission inside
    ///     `crate::page::assemble::emit_cell_at`.
    ///   * After every cell has been emitted, walks
    ///     [`CollapsedEdges::horizontals`] and
    ///     [`CollapsedEdges::verticals`] and emits a single
    ///     `Fragment::Border` rectangle per non-hidden edge (each
    ///     shared edge drawn EXACTLY once — no duplicates).
    pub collapsed_edges: Option<CollapsedEdges>,
    /// Issue 152 — `true` when the wrapper declares a vertical
    /// `writing-mode` that differs from its parent's effective
    /// writing-mode and the layout pass therefore swapped the
    /// block-progression and inline-progression axes.
    ///
    /// When `true`:
    ///   * [`Self::width`] / [`Self::height`] are the **rotated**
    ///     dimensions — i.e. the parent's flow reserves a slot whose
    ///     width equals the table's local horizontal-tb HEIGHT and
    ///     whose height equals the table's local horizontal-tb WIDTH.
    ///   * [`Self::cells`] / [`Self::rows`] / [`Self::caption`]
    ///     coordinates remain in the **local** horizontal-tb frame
    ///     (i.e. as if the writing-mode swap never happened). The
    ///     PDF emit pass (Issue 129) wraps these positions in a
    ///     subtree-local `q <CTM> cm ... Q` envelope that rotates the
    ///     painted content into the rotated bbox.
    ///   * [`Self::local_width`] / [`Self::local_height`] carry the
    ///     un-rotated horizontal-tb extent (i.e. the inverse swap of
    ///     [`Self::width`] / [`Self::height`]).
    ///
    /// `false` in every other case (`writing-mode: horizontal-tb`
    /// tables, OR a vertical-WM table inside a same-WM parent —
    /// e.g. a `vertical-rl` body containing a `vertical-rl` table,
    /// where the page-level CTM from Issue 128 handles the rotation).
    pub axis_swapped: bool,
    /// Issue 152 — table width in the **local** horizontal-tb frame
    /// (i.e. before the [`Self::axis_swapped`] swap). Equal to
    /// [`Self::width`] when `axis_swapped` is `false`.
    pub local_width: f32,
    /// Issue 152 — table height in the **local** horizontal-tb frame
    /// (i.e. before the [`Self::axis_swapped`] swap). Equal to
    /// [`Self::height`] when `axis_swapped` is `false`.
    pub local_height: f32,
    /// Issue 259 — per-cell block-formatting-context sub-layouts for
    /// cells tagged in [`BoxArena::block_bearing_cells`]. Keyed by the
    /// cell's [`BoxId`]; missing entries imply the cell took the
    /// inline-only fast path (`measure_inline_height_for(cell_id,
    /// content_w)`) and the assembler should walk the inline cache
    /// instead.
    ///
    /// The sub-layout's coordinates are **relative to the cell's
    /// content-box top-left** (i.e. the cell's `padding.top +
    /// border.top.width` is NOT included). The assembler adds the cell's
    /// outer `(x, y)` position plus its `(inset_top, inset_left)`
    /// before painting fragments inside the cell.
    ///
    /// The sub-layout's root entry (keyed by the cell's own `BoxId`)
    /// carries the rolled-up content height the table-height pass
    /// already used to size `cell_h`.
    pub cell_subtrees: BTreeMap<BoxId, crate::block::LayoutTree>,
}

/// One cell's resolved placement inside its table wrapper.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CellPlacement {
    /// X offset from the wrapper's content-box left edge, in points.
    pub x: f32,
    /// Y offset from the wrapper's content-box top edge, in points.
    pub y: f32,
    /// Cell border-box width in points.
    pub w: f32,
    /// Cell border-box height in points.
    pub h: f32,
    /// Issue 60 — `colspan` (always ≥ 1). Defaulted from
    /// `BoxArena::cell_span` so callers without the arena handy can
    /// still tell spanning from non-spanning cells.
    pub colspan: u32,
    /// Issue 60 — `rowspan` (always ≥ 1).
    pub rowspan: u32,
    /// Issue 370 — CSS 2.1 §17.5.3 cell content vertical offset, in
    /// points, applied **inside** the cell's content box (i.e. on top of
    /// the cell's `padding.top + border.top.width` inset). The cell
    /// background / border still paint at the grid slot `(x, y, w, h)`;
    /// only the glyph lines and the block sub-tree fragments shift by
    /// `dy`.
    ///
    /// Resolved from the cell's computed `vertical-align`:
    /// * `top` → `0.0`
    /// * `middle` → `(content_box_h − content_h) / 2`
    /// * `bottom` → `content_box_h − content_h`
    /// * `baseline` (default) → `row_max_first_baseline −
    ///   cell_first_baseline` (clamped to `≥ 0`)
    ///
    /// where `content_box_h = h − padding_tb − border_tb` is the cell's
    /// available content-box height over its full (possibly spanned)
    /// extent. Always `≥ 0` and clamped so content never escapes the
    /// content box upward.
    pub dy: f32,
}

/// One row's resolved placement.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RowPlacement {
    /// Y offset from the wrapper's content-box top edge to the row's
    /// top, in points.
    pub y_top: f32,
    /// Row height (the maximum cell height in the row), in points.
    pub height: f32,
    /// Issue 376 — the row's effective `break-before` for page-flow
    /// fragmentation. Resolved from the row box's own computed
    /// `break-before`, falling back to the row's FIRST cell's value
    /// when the row declares `auto` (CSS Fragmentation 3 §3 / Prince:
    /// break properties on a row's first cell propagate to the row's
    /// leading edge). `Page` / `Column` force a fragment break before
    /// the row; `Avoid` glues the row to its predecessor; `Auto`
    /// leaves the geometric splitting untouched.
    pub break_before: BreakValue,
    /// Issue 376 — the row's effective `break-after`, resolved from the
    /// row box's own `break-after` with a fallback to the row's LAST
    /// cell's value (the trailing-edge mirror of [`Self::break_before`]).
    pub break_after: BreakValue,
}

/// Issue 61 — one resolved edge in the collapsed-border grid.
///
/// `(x, y)` is the edge's top-left in wrapper-relative coordinates;
/// `w` / `h` are the painted rectangle's dimensions. For a *horizontal*
/// edge the rectangle spans the full cell width with a small height
/// equal to the merged border width; for a *vertical* edge it's the
/// mirror image (small width, full row height). Painted as a filled
/// rectangle (CSS 2.1 §17.6.3 "the borders form a continuous line").
///
/// `style` and `color` carry the resolved style + colour. `hidden` =
/// `BorderStyle::Hidden` means "do not paint" — kept as a sentinel
/// in the grid so adjacency tests can still see the edge.
///
/// Issue 122 (Phase 6 follow-up to Issue 98) — `color` widened from
/// sRGB `Rgb` to typed [`Color`]. The conflict-resolution algorithm
/// keeps the winning candidate's typed colour verbatim (no
/// `.to_rgb_fallback()` collapse), so author-declared `cmyk(...)` /
/// `device-cmyk(...)` / `color(--name …)` / `spot-color(--name)` on
/// cell borders survives end-to-end into the collapsed-border emit
/// path. `Color::Named` / `Color::Spot` own a `String`, so
/// `CollapsedEdge` is no longer `Copy`.
#[derive(Clone, Debug, PartialEq)]
pub struct CollapsedEdge {
    /// Wrapper-relative top-left X in points.
    pub x: f32,
    /// Wrapper-relative top-left Y in points.
    pub y: f32,
    /// Painted rectangle width (≥ 0).
    pub w: f32,
    /// Painted rectangle height (≥ 0).
    pub h: f32,
    /// Resolved merged border width in points. Zero when the edge has
    /// no contribution at all.
    pub width: f32,
    /// Resolved style. `BorderStyle::Hidden` or `BorderStyle::None`
    /// suppresses paint.
    pub style: BorderStyle,
    /// Resolved colour. Meaningless when `style` is `Hidden` / `None`.
    ///
    /// Issue 122 — typed [`Color`] (was `Rgb`). The collapsed-border
    /// emit branch in `page::assemble` keys off the variant: `Color::Rgb`
    /// keeps the legacy filled-rectangle path (so the
    /// `table_collapse` visual-regression golden + every WASM-parity
    /// baseline stay byte-identical, since every pre-Issue-122 fixture
    /// lands on this branch); `Color::Cmyk` / `Color::Named` /
    /// `Color::Spot` route through a `Fragment::Border` whose visible
    /// edge dispatches through `set_stroke_for_intent_color` (Issue
    /// 98's helper).
    pub color: Color,
}

impl CollapsedEdge {
    /// `true` iff the edge actually paints (positive width AND a
    /// non-suppressing style).
    #[must_use]
    pub fn is_visible(&self) -> bool {
        self.width > 0.0 && !matches!(self.style, BorderStyle::None | BorderStyle::Hidden)
    }
}

/// Issue 61 — pre-computed collapsed-border edge grid for a table
/// wrapper whose `border-collapse` is `Collapse`.
///
/// Layout of the two grids (N = column count, M = row count):
///
///   * `horizontals[row_idx][col_idx]` — horizontal edges, sized
///     `(M + 1) × N`. `row_idx = 0` is the table's top edge;
///     `row_idx = M` is the bottom edge. Each entry's `(x, y, w)` is
///     centered on the cell at `(row, col)`'s top or bottom boundary.
///   * `verticals[row_idx][col_idx]` — vertical edges, sized
///     `M × (N + 1)`. `col_idx = 0` is the table's left edge;
///     `col_idx = N` is the right edge.
///
/// Edges are addressed by the (row, col) grid coordinates so two edges
/// sharing the same intersection point are not double-counted at paint
/// time.
#[derive(Clone, Debug, Default)]
pub struct CollapsedEdges {
    /// `horizontals[r][c]` — `(M + 1) × N` grid. `None` when an edge
    /// has no contributing border at all (initial value); `Some` when
    /// the conflict-resolution algorithm produced a winner.
    pub horizontals: Vec<Vec<Option<CollapsedEdge>>>,
    /// `verticals[r][c]` — `M × (N + 1)` grid.
    pub verticals: Vec<Vec<Option<CollapsedEdge>>>,
}

/// Caption placement (`caption-side: top`; Issue 340 added `bottom`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CaptionPlacement {
    /// `BoxId` of the `Box::Table { kind: Caption }`.
    pub caption_id: BoxId,
    /// X offset from wrapper content-box left, in points.
    pub x: f32,
    /// Y offset from wrapper content-box top, in points.
    pub y: f32,
    /// Caption box width — equals the table width.
    pub w: f32,
    /// Caption box height.
    pub h: f32,
    /// Issue 340 — `true` when the caption is `caption-side: bottom`:
    /// the caption stacks AFTER the row grid ([`Self::y`] = the grid's
    /// bottom edge + the trailing border-spacing) and the page
    /// assembler keeps it glued to the table's final row fragment
    /// when the table breaks across pages. `false` for `top`
    /// ([`Self::y`] = 0, the pre-340 byte path).
    pub at_bottom: bool,
}

/// Compute table layouts for every table wrapper in `arena`. Non-table
/// boxes produce no entry. The result is keyed by wrapper `BoxId`
/// inside [`TableLayout::wrapper`]; iterate the returned slice and
/// look the entries up via that field (or use [`build_wrapper_index`]
/// for an explicit map).
///
/// `available_width` is the page content width — used to clamp tables
/// with `width: auto`. `measurer` is the standard inline measurer
/// (cache shared with the page-width pass).
#[must_use]
pub fn compute_table_layouts(
    arena: &BoxArena,
    available_width: f32,
    measurer: &mut EngineInlineMeasurer<'_>,
) -> Vec<TableLayout> {
    let mut state = TableWalkState::default();
    walk(arena, arena.root, available_width, measurer, &mut state);
    state.out
}

/// Issue 350 — mutable state threaded through the [`walk`] ↔
/// [`try_layout_table`] mutual recursion. Pre-350 the walk threaded
/// `out` + `cell_widths` as separate `&mut` params and the recursion
/// was one-way (walk → layout). Nested tables made it MUTUAL: a
/// block-bearing cell's sub-layout needs every nested wrapper inside
/// it laid out FIRST (so the cell's taffy tree gets real `(w, h)`
/// leaves instead of the `unwrap_or((0.0, 0.0))` zero leaf), which
/// means `try_layout_table` re-enters `walk` mid-flight. Bundling the
/// shared maps keeps the borrow surface to a single `&mut`.
#[derive(Default)]
struct TableWalkState {
    /// Finished [`TableLayout`]s in completion order. Nested wrappers
    /// land BEFORE the outer wrapper that contains them (depth-first
    /// post-order) — the inner table must be sized before the outer
    /// cell's sub-layout consumes it. Pre-350 order (document
    /// pre-order) is preserved for documents without nested tables:
    /// with no in-cell recursion the two orders coincide.
    out: Vec<TableLayout>,
    /// Issue 349 — per-cell resolved CONTENT widths, populated as each
    /// wrapper's layout lands so nested tables resolve against their
    /// cell instead of the page (see `walk` / `context_available_width`).
    cell_widths: BTreeMap<BoxId, f32>,
    /// Issue 350 — `(width, height)` of every finished wrapper, the
    /// map [`crate::block::layout_cell_subtree_with_table_sizes`]
    /// consumes. Mirrors `out` (insertion on push); kept as a map so
    /// the per-cell sub-layout doesn't rebuild it from the vector.
    wrapper_sizes: BTreeMap<BoxId, (f32, f32)>,
    /// Issue 350 — wrappers whose layout already ran. The outer walk
    /// re-visits nested wrappers when it descends into a finished
    /// table's children (the pre-349 "recurse into the wrapper's
    /// children" disposition); the guard stops it from re-computing —
    /// and double-pushing — a layout the in-cell recursion produced.
    laid_out: BTreeSet<BoxId>,
}

/// Issue 152 — return the effective writing-mode that `wrapper_id`'s
/// parent flow lays it out in. Walks the wrapper's ancestor chain
/// looking for the FIRST ancestor whose computed `writing-mode`
/// differs from the wrapper's; that ancestor's writing-mode is the
/// "effective parent" mode. If no such ancestor exists (every
/// ancestor up to the root carries the same writing-mode as
/// `wrapper_id`), returns the wrapper's own writing-mode — which
/// signals "no axis swap" by construction (the
/// [`Self::axis_swap_required`] check in `try_layout_table` requires
/// `wrapper_mode != parent_mode`).
fn effective_parent_writing_mode(
    arena: &BoxArena,
    wrapper_id: BoxId,
) -> otisk_style::css::property::WritingModeValue {
    let wrapper_mode = arena.get(wrapper_id).style().writing_mode;
    let mut cursor = wrapper_id;
    while let Some(p) = arena.parent(cursor) {
        let parent_mode = arena.get(p).style().writing_mode;
        if parent_mode != wrapper_mode {
            return parent_mode;
        }
        cursor = p;
    }
    wrapper_mode
}

/// Convenience: build a `BoxId → index` lookup so the page assembler
/// can find a wrapper's layout in O(log n).
#[must_use]
pub fn build_wrapper_index(layouts: &[TableLayout]) -> BTreeMap<BoxId, usize> {
    let mut idx = BTreeMap::new();
    for (i, l) in layouts.iter().enumerate() {
        idx.insert(l.wrapper, i);
    }
    idx
}

fn walk(
    arena: &BoxArena,
    id: BoxId,
    inherited_width: f32,
    measurer: &mut EngineInlineMeasurer<'_>,
    state: &mut TableWalkState,
) {
    // Issue 349 — per-context available width. The pre-349 walk handed
    // the page content width to EVERY nested context, so a `width:
    // 100%` table inside a 150pt float resolved against the full page
    // (453.54pt — 3× overflow, the Prince 15 parity bug). The width a
    // table resolves against is now the nearest shrink-to-fit /
    // cell context's content width:
    //   * table cell        → the cell's resolved content width (the
    //                         enclosing wrapper's layout ran first and
    //                         recorded it in `cell_widths`),
    //   * float             → its definite content width when declared
    //                         (`width: <length> | <percent>`); auto
    //                         floats keep the inherited width (CSS 2.1
    //                         §10.3.5 measures shrink-to-fit against
    //                         the containing block's width),
    //   * inline-block      → same definite-width rule,
    //   * everything else   → the inherited width unchanged.
    // Page-level tables see `inherited_width == content width` on
    // every hop, keeping the whole pre-349 corpus byte-identical.
    let available_width = context_available_width(arena, id, inherited_width, &state.cell_widths);
    if let Box::Table {
        kind: TableKind::Wrapper,
        ..
    } = arena.get(id)
    {
        // Issue 350 — skip wrappers the in-cell recursion already laid
        // out (`try_layout_table` re-enters this walk for every
        // block-bearing cell, so by the time the outer walk descends
        // into a finished table's children every nested wrapper is
        // done). Without the guard the nested layout would be computed
        // — and pushed — twice.
        if state.laid_out.insert(id) {
            if let Some(layout) = try_layout_table(arena, id, available_width, measurer, state) {
                // Issue 349 — record every cell's resolved CONTENT width
                // so the recursion below threads it into nested contexts
                // (a nested wrapper inside the cell resolves percentages /
                // auto-clamps against the cell, not the page).
                // `CellPlacement::w` is the border-box width; subtract the
                // cell's own padding + border to get the content box.
                for (cell_id, placement) in &layout.cells {
                    let cs = arena.get(*cell_id).style();
                    let pad_lr = cs.padding.left + cs.padding.right;
                    let bw_lr = cs.border.left.width + cs.border.right.width;
                    state
                        .cell_widths
                        .insert(*cell_id, (placement.w - pad_lr - bw_lr).max(0.0));
                }
                // Issue 350 — publish the finished size so an enclosing
                // block-bearing cell's sub-layout resolves this wrapper
                // to its real `(w, h)` instead of a zero taffy leaf.
                state
                    .wrapper_sizes
                    .insert(id, (layout.width, layout.height));
                state.out.push(layout);
            }
        }
        // Nested tables inside cells are also handled — recurse into
        // the wrapper's children so the inner tables get their own
        // [`TableLayout`].
    }
    match arena.get(id) {
        Box::Block { children, .. }
        | Box::Inline { children, .. }
        | Box::InlineBlock { children, .. }
        | Box::Flex { children, .. }
        | Box::Table { children, .. } => {
            for &c in children {
                walk(arena, c, available_width, measurer, state);
            }
        }
        Box::Text { .. } | Box::Image { .. } | Box::Svg { .. } => {}
    }
}

/// Issue 349 — the available width the table pre-pass uses for `id`'s
/// subtree. See the [`walk`] doc-comment for the per-context table;
/// boxes that establish no width context return `inherited` verbatim.
fn context_available_width(
    arena: &BoxArena,
    id: BoxId,
    inherited: f32,
    cell_widths: &BTreeMap<BoxId, f32>,
) -> f32 {
    match arena.get(id) {
        Box::Table {
            kind: TableKind::Cell,
            ..
        } => cell_widths.get(&id).copied().unwrap_or(inherited),
        Box::Block { style, .. }
            if matches!(
                style.float,
                otisk_style::css::property::FloatValue::Left
                    | otisk_style::css::property::FloatValue::Right
            ) =>
        {
            definite_content_width(style, inherited).unwrap_or(inherited)
        }
        Box::InlineBlock { style, .. } => {
            definite_content_width(style, inherited).unwrap_or(inherited)
        }
        _ => inherited,
    }
}

/// Issue 349 — resolve a box's definite CONTENT-BOX width: `width:
/// <length>` verbatim, `width: <percent>` against `inherited` (the
/// containing context's width), `auto` → `None`. `box-sizing:
/// border-box` deducts the box's own padding + border (CSS Basic UI 3
/// §6.1); the default `content-box` uses the declared value directly.
fn definite_content_width(
    style: &otisk_style::computed::style::ComputedStyle,
    inherited: f32,
) -> Option<f32> {
    let declared = match style.width {
        SizeValue::Length(pt) => pt.max(0.0),
        SizeValue::Percent(p) => (inherited * p / 100.0).max(0.0),
        // Issue 368 — calc(p% + offset) table width; clamp to >= 0.
        SizeValue::Calc { percent, length } => (inherited * percent / 100.0 + length).max(0.0),
        SizeValue::Auto => return None,
    };
    let content = match style.box_sizing {
        otisk_style::css::property::BoxSizingValue::BorderBox => {
            let pad_lr = style.padding.left + style.padding.right;
            let bw_lr = style.border.left.width + style.border.right.width;
            (declared - pad_lr - bw_lr).max(0.0)
        }
        otisk_style::css::property::BoxSizingValue::ContentBox => declared,
    };
    Some(content)
}

/// Issue 374 — the table wrapper's own border + padding insets, in
/// points. The grid (columns + border-spacing) lives inside the
/// wrapper's CONTENT box; `left` / `top` are added to every cell's
/// origin so the grid no longer overpaints the wrapper's own border
/// (the pre-374 quirk where a chunky table border sat on top of the
/// outer 10pt of the edge cells), and `horizontal` / `vertical` are
/// subtracted from the column / row budget.
#[derive(Clone, Copy, Debug, Default)]
struct TableInsets {
    left: f32,
    top: f32,
    /// `border-left + padding-left + border-right + padding-right`.
    horizontal: f32,
    /// `border-top + padding-top + border-bottom + padding-bottom`.
    vertical: f32,
}

/// Issue 374 — resolve the table wrapper's own border + padding insets.
/// The taffy leaf the bridge emits for the wrapper carries NO padding /
/// border (`build_table_wrapper_node`), so `TableLayout::{width,
/// height}` must be the full BORDER box and the grid must sit inset
/// inside it by these amounts.
fn table_insets(style: &otisk_style::computed::style::ComputedStyle) -> TableInsets {
    let bl = style.border.left.width.max(0.0);
    let br = style.border.right.width.max(0.0);
    let bt = style.border.top.width.max(0.0);
    let bb = style.border.bottom.width.max(0.0);
    let pl = style.padding.left.max(0.0);
    let pr = style.padding.right.max(0.0);
    let pt = style.padding.top.max(0.0);
    let pb = style.padding.bottom.max(0.0);
    TableInsets {
        left: bl + pl,
        top: bt + pt,
        horizontal: bl + br + pl + pr,
        vertical: bt + bb + pt + pb,
    }
}

/// Issue 374 — resolve a declared table width into the wrapper's
/// `(border_box_width, content_box_width)` pair, honoring `box-sizing`.
///
/// * `content-box` (initial): the declared value is the CONTENT box; the
///   border box adds the table's own border + padding on top.
/// * `border-box`: the declared value IS the border box; the content box
///   is `declared − (border + padding)`.
///
/// Both results are clamped to `>= 0`. The grid (columns + spacing)
/// later fills the content box; the wrapper's generic paint path draws
/// its border around the border box.
fn width_to_border_and_content_box(
    style: &otisk_style::computed::style::ComputedStyle,
    declared: f32,
    insets: TableInsets,
) -> (f32, f32) {
    let declared = declared.max(0.0);
    match style.box_sizing {
        BoxSizingValue::BorderBox => {
            let content = (declared - insets.horizontal).max(0.0);
            (declared, content)
        }
        BoxSizingValue::ContentBox => {
            let border_box = declared + insets.horizontal;
            (border_box, declared)
        }
    }
}

/// Issue 374 — CSS 2.1 §17.5.2.1 fixed table-layout column widths.
///
/// Column widths are taken from, in priority order:
///   1. `<col>` / `<colgroup>` declared widths (`declared_col_widths`),
///   2. the FIRST row's cells — a cell with a definite `width` (length
///      or percent, resolved against `available_for_columns`) sets the
///      width of every column it spans (a colspan>1 cell with a declared
///      width splits it evenly across the spanned columns, minus the
///      internal border-spacings it subsumes),
///   3. any column still `auto` shares the remaining width equally.
///
/// Rows beyond the first never affect widths; content that doesn't fit
/// overflows its cell (the height pass still measures real content
/// height, so a too-narrow fixed column wraps / overflows rather than
/// widening the column). The final vector sums to `available_for_columns`
/// when there is at least one auto column to absorb the residual; when
/// every column is explicitly sized the declared values win verbatim
/// (author intent — pin exact widths even if they overshoot).
fn fixed_layout_col_widths(
    arena: &BoxArena,
    grid_cells: &[GridCell],
    n_columns: usize,
    declared_col_widths: &[Option<f32>],
    available_for_columns: f32,
    spacing_h: f32,
) -> Vec<f32> {
    // `None` = column still unresolved (will share the remainder).
    let mut widths: Vec<Option<f32>> = vec![None; n_columns];
    // 1. `<col>` / `<colgroup>` declarations win first.
    for (i, declared) in declared_col_widths.iter().enumerate() {
        if let Some(w) = declared {
            widths[i] = Some(w.max(0.0));
        }
    }
    // 2. First-row cells. The grid is built in row order, so cells with
    //    `row == 0` are the first row's cells. A declared width sets
    //    every column the cell spans that isn't already pinned by a
    //    `<col>` declaration.
    for gc in grid_cells {
        if gc.row != 0 {
            continue;
        }
        let cell_style = arena.get(gc.id).style();
        let span = gc.colspan as usize;
        // Resolve the cell's declared OUTER (border-box) width against
        // the available column area. `auto` contributes nothing.
        let declared_outer: Option<f32> = match cell_style.width {
            SizeValue::Length(pt) => Some(pt.max(0.0)),
            SizeValue::Percent(p) => Some((available_for_columns * p / 100.0).max(0.0)),
            SizeValue::Calc { percent, length } => {
                Some((available_for_columns * percent / 100.0 + length).max(0.0))
            }
            SizeValue::Auto => None,
        };
        let Some(outer) = declared_outer else {
            continue;
        };
        // CSS 2.1 §17.5.2.1 measures column widths from the cell's
        // border box; a colspan cell's declared width is split evenly
        // across its columns after deducting the internal spacings it
        // subsumes. Only fill columns this cell's declaration is the
        // first to touch (a `<col>` width, or an earlier first-row
        // cell, wins).
        let internal_spacing = spacing_h * (span as f32 - 1.0);
        let per_col = ((outer - internal_spacing).max(0.0)) / span as f32;
        let end = (gc.col + span).min(n_columns);
        for slot in widths.iter_mut().take(end).skip(gc.col) {
            if slot.is_none() {
                *slot = Some(per_col);
            }
        }
    }
    // 3. Distribute the remaining width across still-auto columns
    //    equally. When no column is auto the explicit widths stand
    //    (they may over- or under-fill the table — author intent).
    let is_auto: Vec<bool> = widths.iter().map(Option::is_none).collect();
    let assigned_sum: f32 = widths.iter().flatten().copied().sum();
    let n_auto = is_auto.iter().filter(|&&a| a).count();
    let remainder = (available_for_columns - assigned_sum).max(0.0);
    let per_auto = if n_auto > 0 {
        remainder / n_auto as f32
    } else {
        0.0
    };
    let mut out: Vec<f32> = widths.into_iter().map(|w| w.unwrap_or(per_auto)).collect();
    // Pin the LAST auto column so the sum lands exactly on
    // `available_for_columns` (mirrors the auto path's last-column pin —
    // keeps fixed tables byte-deterministic against float drift).
    if n_auto > 0 {
        if let Some(last_auto) = (0..n_columns).rev().find(|&i| is_auto[i]) {
            let consumed: f32 = out
                .iter()
                .enumerate()
                .filter(|(i, _)| *i != last_auto)
                .map(|(_, w)| *w)
                .sum();
            out[last_auto] = (available_for_columns - consumed).max(0.0);
        }
    }
    out
}

/// One cell slotted into the grid with its origin position + span.
/// Stored once per cell (at the top-left slot it occupies).
#[derive(Clone, Copy, Debug)]
struct GridCell {
    id: BoxId,
    row: usize,
    col: usize,
    colspan: u32,
    rowspan: u32,
}

/// Issue 349 — intermediate product of `try_layout_table`'s steps 1-4
/// (row collection → grid construction → preferred-width seeding +
/// colspan distribution), extracted so [`table_pref_width`] computes a
/// nested table's preferred-width contribution to its host column with
/// the SAME code that later lays the nested table out. Field order
/// mirrors the original step order.
struct GridPrefs {
    /// `<caption>` child, when present (consumed by step 7).
    caption: Option<BoxId>,
    /// Rows in CSS 2.1 §17.5 order (header → body → footer), each
    /// paired with its direct cell children.
    rows_with_cells: Vec<(BoxId, Vec<BoxId>)>,
    /// Number of `<thead>` rows at the head of `rows_with_cells`.
    header_row_count: usize,
    /// Number of `<tfoot>` rows at the tail of `rows_with_cells`.
    footer_row_count: usize,
    /// Every cell stamped into the grid with its `(row, col)` origin
    /// and span.
    grid_cells: Vec<GridCell>,
    /// Total grid column count (always ≥ 1 when `Some` is returned).
    n_columns: usize,
    /// Per-column preferred width after declared-width override +
    /// colspan distribution (outer-box, CSS 2.1 §17.5.2).
    col_pref: Vec<f32>,
    /// Per-column min-content floor snapshot (non-spanning cells only,
    /// taken BEFORE the colspan-distribution pass — Issue 87/60.5).
    col_min_content: Vec<f32>,
    /// `<col>`-declared widths by grid column (Issue 86/60.3).
    declared_col_widths: Vec<Option<f32>>,
}

/// Issue 349 — steps 1-4 of the CSS 2.1 §17.5 algorithm, verbatim from
/// the pre-349 `try_layout_table` body. Returns `None` for degenerate
/// tables (no rows / no columns) — the same early-outs the caller had.
fn build_grid_prefs(
    arena: &BoxArena,
    wrapper_id: BoxId,
    spacing_h: f32,
    available_width: f32,
    measurer: &mut EngineInlineMeasurer<'_>,
) -> Option<GridPrefs> {
    // ---- 1. Collect rows in CSS 2.1 §17.5 order: header → body → footer.
    let mut header_rows: Vec<BoxId> = Vec::new();
    let mut body_rows: Vec<BoxId> = Vec::new();
    let mut footer_rows: Vec<BoxId> = Vec::new();
    let mut caption: Option<BoxId> = None;
    let mut row_groups: Vec<RowGroup> = Vec::new();
    collect_table_parts_with_groups(
        arena,
        wrapper_id,
        &mut header_rows,
        &mut body_rows,
        &mut footer_rows,
        &mut caption,
        &mut row_groups,
    );
    let mut all_rows: Vec<BoxId> =
        Vec::with_capacity(header_rows.len() + body_rows.len() + footer_rows.len());
    all_rows.extend(header_rows.iter().copied());
    all_rows.extend(body_rows.iter().copied());
    all_rows.extend(footer_rows.iter().copied());
    if all_rows.is_empty() {
        return None;
    }
    let header_row_count = header_rows.len();
    let footer_row_count = footer_rows.len();

    // ---- 2. Per-row cell lists.
    let rows_with_cells: Vec<(BoxId, Vec<BoxId>)> = all_rows
        .iter()
        .map(|&r| (r, collect_cells(arena, r)))
        .collect();

    // ---- 3. Build the grid: for each row left-to-right, slot each
    //         cell into the next free `(row, col)` taking `colspan` /
    //         `rowspan` into account (CSS 2.1 §17.5 — the grid
    //         construction algorithm).
    //
    //         `occupied[row][col]` is `true` when a previous cell
    //         (from this row or an earlier row's `rowspan` overflow)
    //         already claims that slot. When stamping a new cell we
    //         walk the row left-to-right, finding the first free
    //         column for the cell's top-left and writing its full
    //         span footprint into `occupied`.
    let mut grid_cells: Vec<GridCell> = Vec::new();
    // `occupied[r][c]` — grows with rows so we can pre-stamp rowspan
    // overflows lazily.
    let mut occupied: Vec<Vec<bool>> = Vec::with_capacity(rows_with_cells.len());
    let mut n_columns: usize = 0;
    // Issue 87 (60.4) — build a `row_idx → group_end` lookup so that
    // `rowspan="0"` cells can be resolved to "span every remaining
    // row in this cell's containing row-group" at grid-construction
    // time. Each row-group is a `[start, end)` half-open range; the
    // `end` value is what the sentinel resolves to.
    let row_group_end: Vec<usize> = build_row_group_end(&row_groups, rows_with_cells.len());
    for (row_idx, (_row_id, cells)) in rows_with_cells.iter().enumerate() {
        // Ensure this row's occupancy vector exists.
        while occupied.len() <= row_idx {
            occupied.push(Vec::new());
        }
        let mut col_cursor = 0usize;
        for &cell_id in cells {
            let (cs, mut rs) = arena.cell_span(cell_id);
            // Issue 87 (60.4) — `rowspan="0"` expansion. The sentinel
            // stored on the arena means "span every remaining row in
            // this cell's containing row-group" (HTML §4.9.11). We
            // resolve it to the concrete row count here so the rest
            // of the grid-construction loop (occupancy stamping, the
            // `GridCell.rowspan` we record) sees a finite integer.
            if arena.has_rowspan_sentinel(cell_id) {
                let group_end = row_group_end[row_idx];
                let remaining = group_end.saturating_sub(row_idx);
                // A `rowspan="0"` cell in the LAST row of its
                // row-group resolves to span 1 (the row itself);
                // anywhere else it spans the rest.
                rs = remaining.max(1) as u32;
            }
            // Find first column from `col_cursor` onwards that's
            // free in this row.
            let row_occ_len = occupied[row_idx].len();
            // Extend on the fly until we find a free slot.
            loop {
                if col_cursor >= row_occ_len {
                    break;
                }
                if !occupied[row_idx][col_cursor] {
                    break;
                }
                col_cursor += 1;
            }
            let origin_col = col_cursor;
            // Stamp the (colspan × rowspan) footprint into the
            // occupancy grid, extending it as needed.
            for dr in 0..rs as usize {
                let r = row_idx + dr;
                while occupied.len() <= r {
                    occupied.push(Vec::new());
                }
                let need = origin_col + cs as usize;
                if occupied[r].len() < need {
                    occupied[r].resize(need, false);
                }
                for dc in 0..cs as usize {
                    occupied[r][origin_col + dc] = true;
                }
            }
            grid_cells.push(GridCell {
                id: cell_id,
                row: row_idx,
                col: origin_col,
                colspan: cs,
                rowspan: rs,
            });
            col_cursor = origin_col + cs as usize;
            if origin_col + cs as usize > n_columns {
                n_columns = origin_col + cs as usize;
            }
        }
    }
    if n_columns == 0 {
        return None;
    }

    // ---- 4. Seed column preferred widths.
    //
    // First pass: non-spanning cells contribute directly to their
    // column's preferred width (column-wise max).
    //
    // Issue 168 — `measure_cell_preferred_width` now adds the cell's
    // horizontal `padding + border-width` so the seeded value is the
    // cell's *outer-box* preferred width (CSS 2.1 §17.5.2 — the column
    // preferred width sums the outer-box contributions).
    let mut col_pref: Vec<f32> = vec![0.0; n_columns];
    for gc in &grid_cells {
        if gc.colspan == 1 {
            let pref = measure_cell_preferred_width(arena, gc.id, available_width, measurer);
            if pref > col_pref[gc.col] {
                col_pref[gc.col] = pref;
            }
        }
    }
    // Issue 87 (60.5) — snapshot the per-column min-content floor
    // from non-spanning cells BEFORE the colspan-distribution pass
    // grows the preferred widths. The floor represents "the column's
    // inherent demand from cells that live entirely in this one
    // column"; it's the lower bound below which the column can't be
    // shrunk without overflowing those cells. The iterative
    // correction pass at the end of step 6 enforces it.
    let col_min_content: Vec<f32> = col_pref.clone();

    // Issue 86 (60.3) — `<colgroup>` / `<col>` declared widths.
    //
    // Walk the wrapper's `ColumnGroup` / `Column` children and collect
    // any `width: <length>` declarations. A `<col span="N">` repeats
    // the declared width across N consecutive grid columns starting at
    // the colgroup's position. The resulting `Vec<Option<f32>>` is
    // indexed by grid column; a `Some(w)` entry overrides the
    // intrinsic-width calculation (CSS 2.1 §17.5.2 "column-width
    // calculation"; the declared value WINS over the cell-measurement
    // path).
    let declared_col_widths: Vec<Option<f32>> =
        collect_declared_column_widths(arena, wrapper_id, n_columns);
    // Override `col_pref` with declared widths where present. The
    // declared width replaces the intrinsic value entirely (CSS 2.1
    // §17.5.2 — fixed-layout columns set by `<col width>` ignore the
    // cell-measurement contribution).
    for (i, declared) in declared_col_widths.iter().enumerate() {
        if let Some(w) = declared {
            col_pref[i] = *w;
        }
    }
    // Second pass: spanning cells. For each cell, if its preferred
    // width is greater than the sum of its columns' current preferred
    // widths, distribute the excess uniformly across the spanned
    // columns (CSS 2.1 §17.5.2.1 — uniform distribution policy).
    for gc in &grid_cells {
        if gc.colspan > 1 {
            let pref = measure_cell_preferred_width(arena, gc.id, available_width, measurer);
            let span = gc.colspan as usize;
            let sum_existing: f32 = col_pref[gc.col..gc.col + span].iter().sum();
            // The cell also "spans" `(span - 1)` border-spacings;
            // subtract that to get the true column-coverage demand.
            let internal_spacing = spacing_h * (span as f32 - 1.0);
            let excess = pref - sum_existing - internal_spacing;
            if excess > 0.0 {
                let per_col = excess / span as f32;
                for slot in col_pref.iter_mut().skip(gc.col).take(span) {
                    *slot += per_col;
                }
            }
        }
    }

    Some(GridPrefs {
        caption,
        rows_with_cells,
        header_row_count,
        footer_row_count,
        grid_cells,
        n_columns,
        col_pref,
        col_min_content,
        declared_col_widths,
    })
}

/// Issue 349 — a table wrapper's **preferred (max-content) width**: the
/// natural width steps 1-4 produce (column preferred-width sum + the
/// border-spacing budget), or the declared `width: <length>` when one
/// is set (CSS 2.1 §17.5.2 — the computed table width is at least the
/// specified width). Percentages do NOT contribute — they depend on
/// the containing block the caller is in the middle of sizing (same
/// disposition as the block arm of [`block_subtree_pref_width`]).
///
/// Used by [`block_subtree_pref_width`]'s nested-table arm (a nested
/// wrapper used to report the full `available_width`, ballooning its
/// host column — audit probe 1a′) and by the Issue-298 float
/// shrink-to-fit pre-measure via [`float_block_pref_width`].
fn table_pref_width(
    arena: &BoxArena,
    wrapper_id: BoxId,
    available_width: f32,
    measurer: &mut EngineInlineMeasurer<'_>,
) -> f32 {
    let style = arena.get(wrapper_id).style();
    let collapse_mode = matches!(style.table.border_collapse, BorderCollapseValue::Collapse);
    let spacing_h = if collapse_mode {
        0.0
    } else {
        style.table.border_spacing_horizontal.max(0.0)
    };
    let Some(grid) = build_grid_prefs(arena, wrapper_id, spacing_h, available_width, measurer)
    else {
        return 0.0;
    };
    // Issue 374 — the preferred width is a BORDER-box figure (the host
    // column / float reserves the wrapper's outer extent). In `separate`
    // mode the table's own border + padding add to the natural content
    // width; collapse mode folds the table border into the edge cells so
    // there is no extra outer inset.
    let insets = if collapse_mode {
        TableInsets::default()
    } else {
        table_insets(style)
    };
    let border_spacing_budget = spacing_h * (grid.n_columns as f32 + 1.0);
    let natural_width: f32 =
        grid.col_pref.iter().sum::<f32>() + border_spacing_budget + insets.horizontal;
    match style.width {
        // A definite length resolves through the box-sizing helper to a
        // border-box width (Issue 374).
        SizeValue::Length(pt) => width_to_border_and_content_box(style, pt, insets).0,
        // Issue 368 — a calc()-width table falls back to its natural
        // width here, like a plain percent (resolved elsewhere).
        SizeValue::Percent(_) | SizeValue::Calc { .. } | SizeValue::Auto => natural_width.max(0.0),
    }
}

/// Step 6 of the CSS 2.1 §17.5 algorithm — resolve the per-column
/// widths from the seeded preferred / min-content / declared widths.
///
/// Issue 374 — dispatch on `table-layout`. `Fixed` (with a definite
/// width) runs the O(1) CSS 2.1 §17.5.2.1 algorithm via
/// [`fixed_layout_col_widths`]: first-row cell / `<col>` widths set the
/// columns, auto columns share the remainder equally, and rows beyond
/// the first never affect widths. `Auto` (and the documented fallback
/// for `table-layout: fixed` with `width: auto`, which the spec leaves
/// to the auto algorithm) runs the content-aware path.
#[allow(clippy::too_many_arguments)]
fn resolve_column_widths(
    arena: &BoxArena,
    style: &otisk_style::computed::style::ComputedStyle,
    grid_cells: &[GridCell],
    n_columns: usize,
    declared_col_widths: &[Option<f32>],
    col_pref: &[f32],
    col_min_content: &[f32],
    available_for_columns: f32,
    spacing_h: f32,
) -> Vec<f32> {
    let use_fixed = matches!(style.table.table_layout, TableLayoutValue::Fixed)
        && !matches!(style.width, SizeValue::Auto);
    if use_fixed {
        fixed_layout_col_widths(
            arena,
            grid_cells,
            n_columns,
            declared_col_widths,
            available_for_columns,
            spacing_h,
        )
    } else {
        // ---- 6a (auto). Distribute slack across columns proportionally.
        //
        // Issue 86 (60.3) — columns whose width came from a `<col>`
        // declaration (`declared_col_widths[i] = Some(_)`) keep their
        // declared value VERBATIM and are excluded from the proportional
        // scaling. The remaining slack (`available_for_columns - sum of
        // declared widths`) is distributed across the *undeclared* columns
        // proportionally to their preferred widths — same algorithm as
        // the pre-Issue-86 path, just operating on the undeclared subset.
        // When every column is declared, declared widths win even if their
        // sum overshoots the available area (typical author intent: pin
        // exact column widths).
        let declared_sum: f32 = declared_col_widths.iter().flatten().copied().sum();
        let mut col_widths: Vec<f32> = vec![0.0; n_columns];
        let undeclared_budget = (available_for_columns - declared_sum).max(0.0);
        // Sum of `col_pref` over undeclared columns drives the scale.
        let mut undeclared_pref_sum = 0.0_f32;
        for (i, declared) in declared_col_widths.iter().enumerate() {
            if declared.is_none() {
                undeclared_pref_sum += col_pref[i];
            }
        }
        let n_undeclared = declared_col_widths.iter().filter(|d| d.is_none()).count();
        for (i, declared) in declared_col_widths.iter().enumerate() {
            if let Some(w) = declared {
                col_widths[i] = w.max(0.0);
            } else if undeclared_pref_sum > 1e-3 {
                let scale = undeclared_budget / undeclared_pref_sum;
                col_widths[i] = (col_pref[i] * scale).max(0.0);
            } else if n_undeclared > 0 {
                col_widths[i] = undeclared_budget / n_undeclared as f32;
            }
        }
        // Pin the last column (within the undeclared subset, if any) so
        // the floating-point sum lands exactly at `available_for_columns`.
        // When every column is declared we skip this — the declared
        // values are the source of truth and we don't redistribute slack.
        if n_undeclared > 0 {
            let last_undeclared = declared_col_widths
                .iter()
                .enumerate()
                .rev()
                .find_map(|(i, d)| if d.is_none() { Some(i) } else { None });
            if let Some(li) = last_undeclared {
                let consumed: f32 = col_widths
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| *i != li)
                    .map(|(_, w)| *w)
                    .sum();
                col_widths[li] = (available_for_columns - consumed).max(0.0);
            }
        }

        // ---- 6b. Issue 87 (60.5) — min-content-aware column-width
        //          correction.
        //
        // When a `colspan="N"` cell distributes a wide intrinsic across
        // N columns evenly, and the table itself is then narrowed by the
        // step-6 scale-down, individual columns can land below their
        // inherent min-content (the widest non-spanning cell that lives
        // in just that column). Walk every undeclared column; whenever
        // `col_widths[i] < col_min_content[i]`, grow column `i` up to its
        // floor and take the shortfall from siblings proportionally to
        // their available slack (`col_widths[j] - col_min_content[j]`).
        // Iterate until stable (no column under-runs) or until 8
        // iterations have passed — the latter guards against pathological
        // floating-point oscillation when the total budget is itself
        // smaller than the sum of every column's min-content (in which
        // case we accept the under-run on the columns with the smallest
        // floor; the alternative is to overshoot `available_for_columns`).
        //
        // Declared columns (`<col width>`) are EXCLUDED — their widths
        // are pinned by the author and we never touch them.
        let _iterations_used =
            enforce_min_content_floors(&mut col_widths, col_min_content, declared_col_widths);
        col_widths
    }
}

/// Step 8 output — the resolved row heights plus the per-cell metrics
/// the later placement / vertical-align passes read. Field order mirrors
/// the original inline step-8 declarations.
struct CellHeights {
    /// Per-row resolved height (CSS 2.1 §17.5.3), indexed by row.
    row_heights: Vec<f32>,
    /// Issue 370 — per-cell content metrics for the §17.5.3 vertical-
    /// align pass, indexed by position in `grid_cells`:
    ///   `.0` = the cell's content height (inline / block sub-tree
    ///          height, content-box; the `inner_h` used to size rows),
    ///   `.1` = the cell's vertical content-box insets
    ///          (`padding_tb + border_tb`),
    ///   `.2` = the content-box width the inline layout was shaped at
    ///          (the cache key for `first_baseline_for`).
    cell_content_metrics: Vec<(f32, f32, f32)>,
    /// Issue 259 — cached block-formatting-context sub-layouts for
    /// cells tagged in [`BoxArena::block_bearing_cells`]. Keyed by the
    /// cell's `BoxId`; inline-only cells are absent. The assembler reads
    /// this map verbatim to position child blocks inside the cell.
    cell_subtrees: BTreeMap<BoxId, crate::block::LayoutTree>,
}

/// Step 8 of the CSS 2.1 §17.5 algorithm — measure cell-content heights
/// at the resolved column widths and resolve per-row heights.
///
/// For each grid cell compute its measured inline height at its
/// *spanned* width (= sum of column widths over `[col .. col +
/// colspan]` + the (colspan-1) inter-cell border-spacings the cell now
/// subsumes).
///
/// Two passes for row-height resolution:
///   * Non-spanning cells set their row's `min_height` directly.
///   * Spanning cells (`rowspan > 1`) record their measured height as a
///     *demand* on `[row .. row + rowspan]`. After the per-row max from
///     non-spanners is settled, we walk the spanners and grow row
///     heights uniformly across their spanned rows when the spanner's
///     demand exceeds the current sum (CSS 2.1 §17.5.3).
#[allow(clippy::too_many_arguments)]
fn measure_cell_heights(
    arena: &BoxArena,
    grid_cells: &[GridCell],
    col_widths: &[f32],
    n_rows: usize,
    spacing_h: f32,
    spacing_v: f32,
    measurer: &mut EngineInlineMeasurer<'_>,
    state: &mut TableWalkState,
) -> CellHeights {
    let mut row_heights: Vec<f32> = vec![0.0; n_rows];
    // Measured cell heights, indexed by position in `grid_cells`.
    let mut cell_heights: Vec<f32> = Vec::with_capacity(grid_cells.len());
    let mut cell_content_metrics: Vec<(f32, f32, f32)> = Vec::with_capacity(grid_cells.len());
    let mut cell_subtrees: BTreeMap<BoxId, crate::block::LayoutTree> = BTreeMap::new();
    for gc in grid_cells {
        let span = gc.colspan as usize;
        let internal_spacing = spacing_h * (span as f32 - 1.0);
        let cell_w: f32 = col_widths[gc.col..gc.col + span].iter().sum::<f32>() + internal_spacing;
        // Issue 168 — shape the cell's inline content against its
        // *content-box* width (`cell_w − padding_lr − border_lr`) per
        // CSS 2.1 §17.5; then add the cell's vertical padding +
        // border-width to the measured inline height so `row_heights`
        // tracks the cell's outer-box height. The cell's painted
        // background + border at `assemble.rs:3973-4001` already use
        // the outer box; only the inline measure path was content-only.
        let cell_style = arena.get(gc.id).style();
        let pad_lr = cell_style.padding.left + cell_style.padding.right;
        let pad_tb = cell_style.padding.top + cell_style.padding.bottom;
        let bw_lr = cell_style.border.left.width + cell_style.border.right.width;
        let bw_tb = cell_style.border.top.width + cell_style.border.bottom.width;
        let content_w = (cell_w - pad_lr - bw_lr).max(0.0);
        // Issue 259 — block-bearing cells (children include at least
        // one `Box::Block` / `Box::Flex` / `Box::Table { Wrapper }` /
        // `Box::Image` / `Box::Svg`) run a fresh block-layout sub-tree
        // at `content_w` to compute their content height (taffy block
        // pipeline + margin-collapse + percentage resolution), and the
        // resulting `LayoutTree` is stashed for the assembler to read
        // child-block positions from. Inline-only cells keep the
        // existing `measure_inline_height_for` path (byte-identical
        // pre-Issue-259 disposition).
        let inner_h = if arena.block_bearing_cells.contains(&gc.id) {
            // Issue 350 — lay out every nested table wrapper inside
            // this cell BEFORE the cell's own block sub-layout runs.
            // Re-entering the walk (a) records this cell's content
            // width so `context_available_width` resolves nested
            // percentages / auto-clamps against the cell, and (b)
            // pushes each nested wrapper's finished `TableLayout` into
            // `state.out` + its `(w, h)` into `state.wrapper_sizes`.
            // The sub-layout below then sees a real-sized taffy leaf
            // for the nested wrapper instead of the pre-350
            // `unwrap_or((0.0, 0.0))` zero leaf (the "nested tables
            // render NOTHING" bug). Cells without nested wrappers walk
            // and find nothing — `wrapper_sizes` carries only wrappers
            // absent from their subtree, so the sub-layout is
            // identical to the pre-350 empty-map call.
            state.cell_widths.insert(gc.id, content_w);
            walk(arena, gc.id, content_w, measurer, state);
            let subtree = crate::block::layout_cell_subtree_with_table_sizes(
                arena,
                gc.id,
                content_w,
                &state.wrapper_sizes,
                measurer,
            );
            // Synthetic root keyed by the cell's own BoxId carries the
            // rolled-up content height; descendants carry their
            // cell-content-box-relative positions for the assembler.
            let root_h = subtree.boxes.get(&gc.id).map_or(0.0, |r| r.h);
            cell_subtrees.insert(gc.id, subtree);
            root_h
        } else {
            measurer.measure_inline_height_for(gc.id, content_w)
        };
        let h = inner_h + pad_tb + bw_tb;
        cell_heights.push(h);
        // Issue 370 — stash content metrics for the vertical-align pass.
        cell_content_metrics.push((inner_h, pad_tb + bw_tb, content_w));
        if gc.rowspan == 1 && h > row_heights[gc.row] {
            row_heights[gc.row] = h;
        }
    }
    // Second pass: distribute excess height from rowspan>1 cells.
    //
    // Issue 341 — clamp the effective span to the rows that actually
    // exist (HTML §4.9.11 clips a rowspan overrunning its row group
    // to the rows present). Every term — the internal-spacing
    // deduction, the existing-height sum, and the per-row divisor —
    // must use `rs_real`: dividing the excess by the full declared
    // `span_rs` while only crediting `rs_real` rows left the spanned
    // rows summing below the cell's demand, so content painted past
    // the cell box. Non-overrunning spans have `rs_real == span_rs`
    // and keep the pre-341 arithmetic bit-for-bit.
    for (i, gc) in grid_cells.iter().enumerate() {
        if gc.rowspan > 1 {
            let span_rs = gc.rowspan as usize;
            let rs_real = span_rs.min(n_rows - gc.row);
            let internal_spacing_v = spacing_v * (rs_real as f32 - 1.0);
            let demand = cell_heights[i] - internal_spacing_v;
            let sum_existing: f32 = row_heights[gc.row..gc.row + rs_real].iter().sum();
            let excess = demand - sum_existing;
            if excess > 0.0 {
                let per_row = excess / rs_real as f32;
                for slot in row_heights.iter_mut().skip(gc.row).take(rs_real) {
                    *slot += per_row;
                }
            }
        }
    }
    CellHeights {
        row_heights,
        cell_content_metrics,
        cell_subtrees,
    }
}

/// Resolve `wrapper_id` (which must be a `TableKind::Wrapper`) into a
/// [`TableLayout`]. Returns `None` for degenerate tables (no rows).
///
/// Issue 350 — `state` carries the walk-scoped maps shared with
/// [`walk`]: the block-bearing-cell path (step 8) re-enters the walk
/// so every nested wrapper inside the cell is laid out FIRST, then
/// feeds the accumulated `wrapper_sizes` into the cell's block
/// sub-layout (per [`crate::block::layout_cell_subtree_with_table_sizes`]'s
/// contract). Nested layouts land in `state.out` before this wrapper's
/// own layout does (depth-first post-order).
fn try_layout_table(
    arena: &BoxArena,
    wrapper_id: BoxId,
    available_width: f32,
    measurer: &mut EngineInlineMeasurer<'_>,
    state: &mut TableWalkState,
) -> Option<TableLayout> {
    let style = arena.get(wrapper_id).style();
    // Issue 61 — `border-collapse: collapse` forces `border-spacing` to
    // 0 (CSS 2.1 §17.6.2 "border-spacing values are ignored when
    // border-collapse is collapse"). The grid construction reuses the
    // same per-column-x / per-row-y math; with spacing = 0 cells touch
    // and the collapsed-edge post-pass paints a single stroke on each
    // shared boundary.
    let collapse_mode = matches!(style.table.border_collapse, BorderCollapseValue::Collapse);
    let spacing_h = if collapse_mode {
        0.0
    } else {
        style.table.border_spacing_horizontal.max(0.0)
    };
    let spacing_v = if collapse_mode {
        0.0
    } else {
        style.table.border_spacing_vertical.max(0.0)
    };

    // ---- 1-4. Row collection → grid construction → preferred-width
    //           seeding + colspan distribution (extracted to
    //           `build_grid_prefs` for Issue 349 so the nested-table
    //           preferred-width path shares the exact same code).
    let GridPrefs {
        caption,
        rows_with_cells,
        header_row_count,
        footer_row_count,
        grid_cells,
        n_columns,
        col_pref,
        col_min_content,
        declared_col_widths,
    } = build_grid_prefs(arena, wrapper_id, spacing_h, available_width, measurer)?;

    // ---- 5. Table width resolution.
    //
    // Issue 374 — honor `box-sizing` + the table wrapper's OWN border /
    // padding. The taffy leaf the bridge emits for the wrapper carries
    // no padding / border (`build_table_wrapper_node`), so
    // `TableLayout::{width, height}` must be the full BORDER box and the
    // grid (columns + border-spacing) lives inside the wrapper's CONTENT
    // box, inset by `insets.left` / `insets.top`.
    //
    //   * `box-sizing: content-box` (initial): a declared `width:
    //     <length>` is the CONTENT-box width; the border box adds the
    //     table's own border + padding on top.
    //   * `box-sizing: border-box`: a declared `width: <length>` IS the
    //     border box; the content available to the grid is `length −
    //     (border + padding)`.
    //
    // The column budget then subtracts the border-spacing budget from
    // the content-box width — so columns + spacing fill the content box
    // exactly and never sit under the wrapper's own border.
    // Issue 374 — in `border-collapse: collapse` the table's own border
    // collapses with the edge cells' borders (CSS 2.1 §17.6.2) and there
    // is no separate table padding box, so the grid is NOT inset: the
    // collapsed-edge post-pass (step 12) already folds the wrapper
    // border into the outer edges. Only `separate` mode carries a real
    // padding / border box around the grid.
    let insets = if collapse_mode {
        TableInsets::default()
    } else {
        table_insets(style)
    };
    let border_spacing_budget = spacing_h * (n_columns as f32 + 1.0);
    // The grid's natural CONTENT-box width (columns + spacing) and the
    // wrapper's natural BORDER-box width (content + the table's own
    // border + padding).
    let natural_content_width: f32 = col_pref.iter().sum::<f32>() + border_spacing_budget;
    let natural_border_box: f32 = natural_content_width + insets.horizontal;
    // `table_width` is the wrapper's BORDER-box width (what the taffy
    // leaf reserves and what the generic paint path draws the wrapper
    // border around); `content_box_width` is the area the grid lives in.
    let (table_width, content_box_width) = match style.width {
        SizeValue::Length(pt) => width_to_border_and_content_box(style, pt, insets),
        SizeValue::Percent(p) => {
            width_to_border_and_content_box(style, available_width * p / 100.0, insets)
        }
        // Issue 368 — calc(p% + offset) table width; clamp to >= 0.
        SizeValue::Calc { percent, length } => width_to_border_and_content_box(
            style,
            available_width * percent / 100.0 + length,
            insets,
        ),
        SizeValue::Auto => {
            let border_box = natural_border_box.min(available_width).max(0.0);
            (border_box, (border_box - insets.horizontal).max(0.0))
        }
    };
    // The area the COLUMNS occupy = the content box minus the
    // border-spacing budget.
    let available_for_columns = (content_box_width - border_spacing_budget).max(0.0);

    // ---- 6. Resolve per-column widths (extracted to
    //         `resolve_column_widths` — dispatches `table-layout: fixed`
    //         vs the content-aware auto path, then enforces min-content
    //         floors; Issues 374 / 86 / 87).
    let col_widths = resolve_column_widths(
        arena,
        style,
        &grid_cells,
        n_columns,
        &declared_col_widths,
        &col_pref,
        &col_min_content,
        available_for_columns,
        spacing_h,
    );

    // ---- 7. Caption (Issue 340 — both `caption-side` values).
    //
    // The caption is measured at the table width regardless of side
    // (CSS 2.1 §17.4 — the caption box's width is tied to the
    // table's; the measure also primes the inline cache the assembler
    // reads at emit). `top` stacks the caption above the row grid;
    // `bottom` stacks it AFTER the last row — its `y` is stamped in
    // step 9 once the grid's total extent is known. Pre-340 the
    // `Bottom` arm returned `None` here and the caption's content
    // silently vanished from the PDF (data loss).
    let caption_at_bottom = matches!(style.table.caption_side, CaptionSideValue::Bottom);
    let caption_measured: Option<(BoxId, f32)> = caption.map(|caption_id| {
        let h = measurer.measure_inline_height_for(caption_id, table_width);
        (caption_id, h)
    });
    let caption_height = caption_measured.map_or(0.0, |(_, h)| h);
    // Only a TOP caption shifts the first row down; a bottom caption
    // grows the wrapper after the grid instead (step 9).
    let top_caption_height = if caption_at_bottom {
        0.0
    } else {
        caption_height
    };

    // ---- 8. Measure cell-content heights at the resolved column widths
    //         and resolve per-row heights (extracted to
    //         `measure_cell_heights`; CSS 2.1 §17.5.3).
    let n_rows = rows_with_cells.len();
    let CellHeights {
        row_heights,
        cell_content_metrics,
        cell_subtrees,
    } = measure_cell_heights(
        arena,
        &grid_cells,
        &col_widths,
        n_rows,
        spacing_h,
        spacing_v,
        measurer,
        state,
    );

    // ---- 9. Stamp per-row y_top + per-cell placements.
    //
    // Row y_top accumulates across rows; the first row sits below
    // (insets.top + top_caption_height + spacing_v). Per-cell y is the
    // spanned rows' top, x is the spanned columns' left, w / h sum the
    // spanned column / row dimensions plus the inter-cell
    // border-spacings the cell now covers.
    //
    // Issue 374 — `insets.top` offsets the entire grid (and the top
    // caption) down by the table wrapper's own `border-top +
    // padding-top` so the grid sits inside the wrapper's content box
    // rather than overpainting the wrapper's own border. Tables with no
    // table-level border / padding have `insets.top == 0` and keep the
    // pre-374 arithmetic bit-for-bit.
    let mut row_y: Vec<f32> = vec![0.0; n_rows];
    let mut acc_y = insets.top + top_caption_height + spacing_v;
    for r in 0..n_rows {
        row_y[r] = acc_y;
        acc_y += row_heights[r] + spacing_v;
    }
    // Issue 340 — a bottom caption sits at the grid's bottom edge
    // (`acc_y` already includes the trailing border-spacing below the
    // last row) and the wrapper's total height grows by its height,
    // so the parent flow reserves caption + grid (top) or grid +
    // caption (bottom) symmetrically. Tables without a bottom caption
    // keep the pre-340 arithmetic bit-for-bit (`acc_y` unchanged).
    //
    // Issue 374 — the caption sits inside the wrapper's content box too,
    // so it offsets by `insets.left` (x) and, for a top caption, by
    // `insets.top` (y). A bottom caption already inherits `insets.top`
    // through `acc_y`.
    let caption_placement = caption_measured.map(|(caption_id, h)| CaptionPlacement {
        caption_id,
        x: insets.left,
        y: if caption_at_bottom { acc_y } else { insets.top },
        w: content_box_width,
        h,
        at_bottom: caption_at_bottom,
    });
    // Issue 374 — the wrapper's BORDER-box height = the grid extent
    // (`acc_y`, already including `insets.top` + the top caption) plus
    // the wrapper's `border-bottom + padding-bottom`. `insets.vertical`
    // less `insets.top` is exactly that bottom inset.
    let bottom_inset = (insets.vertical - insets.top).max(0.0);
    let total_height = if caption_at_bottom {
        acc_y + caption_height + bottom_inset
    } else {
        acc_y + bottom_inset
    };

    // ---- 10. Materialise the output maps.
    let mut cells_out: BTreeMap<BoxId, CellPlacement> = BTreeMap::new();
    // Column-left x positions, inset by the table's own border + padding
    // (Issue 374): insets.left + spacing_h, … + col_widths[c] + spacing_h.
    let mut col_x: Vec<f32> = vec![insets.left + spacing_h; n_columns];
    let mut x_acc = insets.left + spacing_h;
    for c in 0..n_columns {
        col_x[c] = x_acc;
        x_acc += col_widths[c] + spacing_h;
    }

    // Issue 370 — CSS 2.1 §17.5.3 baseline pass. Each baseline-aligned
    // cell exposes its first text baseline (measured down from its
    // content-box top); per row we take the maximum over the
    // baseline-aligned cells that *start* in that row (a `rowspan` cell
    // aligns its first baseline to its first row, §17.5.3). Cells with
    // `top` / `middle` / `bottom` do not participate. Inline-only cells
    // contribute a baseline; block-bearing cells (no cached inline
    // layout at the cell's BoxId) and empty cells contribute none.
    let mut row_max_baseline: Vec<Option<f32>> = vec![None; n_rows];
    for (i, gc) in grid_cells.iter().enumerate() {
        let cell_va = arena.get(gc.id).style().vertical_align;
        if !matches!(cell_va, VerticalAlignValue::Baseline) {
            continue;
        }
        let content_w = cell_content_metrics[i].2;
        if let Some(bl) = measurer.first_baseline_for(gc.id, content_w) {
            let slot = &mut row_max_baseline[gc.row];
            *slot = Some(slot.map_or(bl, |cur| cur.max(bl)));
        }
    }

    for (i, gc) in grid_cells.iter().enumerate() {
        let cs = gc.colspan as usize;
        let rs = gc.rowspan as usize;
        let rs_real = rs.min(n_rows - gc.row);
        let cell_x = col_x[gc.col];
        let cell_w: f32 =
            col_widths[gc.col..gc.col + cs].iter().sum::<f32>() + spacing_h * (cs as f32 - 1.0);
        let cell_y = row_y[gc.row];
        let cell_h: f32 = row_heights[gc.row..gc.row + rs_real].iter().sum::<f32>()
            + spacing_v * (rs_real as f32 - 1.0);

        // Issue 370 — resolve the content shift `dy` per §17.5.3. The
        // available content-box height is the full (spanned) cell height
        // minus the cell's own vertical insets; `content_h` is the
        // cell's measured content height. All branches clamp `dy ≥ 0` so
        // content never escapes the content box upward.
        let (content_h, insets_tb, _content_w) = cell_content_metrics[i];
        let content_box_h = (cell_h - insets_tb).max(0.0);
        let slack = (content_box_h - content_h).max(0.0);
        let cell_va = arena.get(gc.id).style().vertical_align;
        let dy = match cell_va {
            VerticalAlignValue::Top => 0.0,
            VerticalAlignValue::Middle => slack / 2.0,
            VerticalAlignValue::Bottom => slack,
            // Baseline (default) and every inline-axis keyword that has
            // no cell semantics fall through to baseline alignment: shift
            // this cell down so its first baseline meets the row's max
            // first baseline. Cells the baseline pass found no baseline
            // for (block-bearing / empty), or rows where no cell exposed
            // a baseline, get `dy = 0` (top-flush — the pre-370
            // disposition, which keeps same-font single-line rows stable).
            _ => match (row_max_baseline[gc.row], cell_content_metrics[i].2) {
                (Some(row_bl), content_w) => measurer
                    .first_baseline_for(gc.id, content_w)
                    .map_or(0.0, |cell_bl| (row_bl - cell_bl).max(0.0)),
                (None, _) => 0.0,
            },
        };
        // Never push content past the bottom of the content box.
        let dy = dy.min(slack).max(0.0);

        cells_out.insert(
            gc.id,
            CellPlacement {
                x: cell_x,
                y: cell_y,
                w: cell_w,
                h: cell_h,
                colspan: gc.colspan,
                rowspan: gc.rowspan,
                dy,
            },
        );
    }

    let mut rows_out: BTreeMap<BoxId, RowPlacement> = BTreeMap::new();
    for (idx, (row_id, cells)) in rows_with_cells.iter().enumerate() {
        // Issue 376 — resolve the row's effective break-before /
        // break-after for page-flow fragmentation. The row box's own
        // computed value wins; when it's the initial `auto` we fall
        // back to the FIRST cell's `break-before` (leading edge) and
        // the LAST cell's `break-after` (trailing edge), matching
        // Prince/browsers where a cell's break property propagates to
        // the row boundary it sits on. (Rowspans aside — the first /
        // last cell in document order are the authoring handles.)
        let row_style = arena.get(*row_id).style();
        let break_before = if row_style.break_before != BreakValue::Auto {
            row_style.break_before
        } else {
            cells
                .first()
                .map(|c| arena.get(*c).style().break_before)
                .unwrap_or(BreakValue::Auto)
        };
        let break_after = if row_style.break_after != BreakValue::Auto {
            row_style.break_after
        } else {
            cells
                .last()
                .map(|c| arena.get(*c).style().break_after)
                .unwrap_or(BreakValue::Auto)
        };
        rows_out.insert(
            *row_id,
            RowPlacement {
                y_top: row_y[idx],
                height: row_heights[idx],
                break_before,
                break_after,
            },
        );
    }
    let row_order: Vec<BoxId> = rows_with_cells.iter().map(|(r, _)| *r).collect();
    let thead_rows: Vec<BoxId> = row_order.iter().take(header_row_count).copied().collect();
    // Issue 88 — footer rows live at the tail of `[header.. body..
    // footer..]`, so we take the trailing `footer_row_count` entries.
    let tfoot_rows: Vec<BoxId> = row_order
        .iter()
        .skip(n_rows.saturating_sub(footer_row_count))
        .copied()
        .collect();

    // ---- 11. Header strip height: the top of the first body row
    //          minus the top of the first header row. Equals the
    //          combined `<thead>` row heights + the inter-row
    //          spacings between header rows. Always non-negative.
    let thead_height = if thead_rows.is_empty() {
        0.0
    } else {
        let first_header_top = row_y[0];
        // The first non-header row's top — or, if the table is all-
        // header, the bottom of the last header row.
        let first_body_top = if header_row_count < n_rows {
            row_y[header_row_count]
        } else {
            row_y[header_row_count - 1] + row_heights[header_row_count - 1] + spacing_v
        };
        (first_body_top - first_header_top).max(0.0)
    };
    // Issue 88 — footer strip height: bottom of the last footer row
    // minus the top of the first footer row, including any inter-row
    // border-spacings stacked between footer rows. We measure the
    // strip with a *trailing* `spacing_v` included so the reservation
    // on continuation pages matches the strip's actual painted
    // extent (the last spacing_v sits below the footer to mirror the
    // thead's leading spacing the header strip subsumes via the
    // first-body-top delta above).
    let tfoot_height = if tfoot_rows.is_empty() {
        0.0
    } else {
        let first_footer_idx = n_rows - footer_row_count;
        let first_footer_top = row_y[first_footer_idx];
        let last_footer_bottom = row_y[n_rows - 1] + row_heights[n_rows - 1] + spacing_v;
        (last_footer_bottom - first_footer_top).max(0.0)
    };
    // ---- 12. Issue 61 — collapsed-border edge grid (only when
    //          `border-collapse: collapse`).
    //
    // We re-walk the grid (using the same `grid_cells` + column-x /
    // row-y vectors we just produced) and, for every edge slot,
    // resolve the merged border via CSS 2.1 §17.6.2.1's conflict-
    // resolution rules. The result is a pre-computed list of paint
    // rectangles the page assembler emits after every cell has been
    // emitted; the per-cell border-emit path is suppressed in
    // collapse mode so each shared edge is painted EXACTLY once.
    //
    // Half-edge-belongings: we use the "edge centered on the column
    // boundary" rule (one of the two conformant choices per CSS 2.1
    // §17.6.2 ¶2). The edge sits with half its width on each side of
    // the cell boundary; cell content-area widths are NOT shrunk —
    // the painted edge extends symmetrically into both cells' content
    // areas. See DEVIATIONS.md for the rationale (simpler emission,
    // visually identical to the alternative for the typical 0.5–2pt
    // border widths the print engine targets).
    let collapsed_edges = if collapse_mode {
        Some(build_collapsed_edges(
            arena,
            wrapper_id,
            &grid_cells,
            n_rows,
            n_columns,
            &col_x,
            &col_widths,
            &row_y,
            &row_heights,
        ))
    } else {
        None
    };

    // ---- 13. Issue 152 — per-element writing-mode axis swap.
    //
    // When this wrapper declares a vertical `writing-mode` that
    // differs from its parent's effective writing-mode (= the nearest
    // ancestor whose `writing-mode` differs from the wrapper's), the
    // table is laid out in its LOCAL horizontal-tb frame (the steps
    // 1–12 above) and then the wrapper's outer `(width, height)` is
    // swapped so the parent flow reserves the ROTATED extent. The
    // PDF emit pass (Issue 129's per-subtree CTM envelope, in
    // `crate::pdf::content::wrap_subtree_content_stream_with_writing_mode`)
    // rotates the subtree's painted content 90° within that rotated
    // bbox, so the rendered output preserves the local cell grid
    // (matches Chrome — cells stay in a 2×2 grid, rotated as a
    // unit). See [`TableLayout::axis_swapped`] for the field
    // contract.
    //
    // Detection: the swap fires iff
    //   * the wrapper's `writing-mode` is one of the four vertical
    //     variants (`vertical-rl`, `vertical-lr`, `sideways-rl`,
    //     `sideways-lr`), AND
    //   * the wrapper's `writing-mode` differs from the effective
    //     parent writing-mode (= [`effective_parent_writing_mode`]).
    //
    // The second clause is load-bearing — a `vertical-rl` body
    // containing a `vertical-rl` table inherits the page-level
    // rotation from Issue 128 and the table should NOT be
    // double-swapped (no per-subtree CTM envelope fires either, by
    // the same effective-parent-WM check in
    // `crate::pipeline::resolve_writing_mode_subtrees`).
    let wrapper_wm = style.writing_mode;
    let parent_wm = effective_parent_writing_mode(arena, wrapper_id);
    let axis_swap_required = wrapper_wm.is_vertical() && wrapper_wm != parent_wm;
    let (outer_width, outer_height) = if axis_swap_required {
        // Swap: parent flow reserves a slot whose width equals the
        // table's local horizontal-tb HEIGHT and whose height equals
        // the table's local horizontal-tb WIDTH.
        (total_height, table_width)
    } else {
        (table_width, total_height)
    };

    Some(TableLayout {
        wrapper: wrapper_id,
        width: outer_width,
        height: outer_height,
        cells: cells_out,
        rows: rows_out,
        caption: caption_placement,
        row_order,
        thead_rows,
        thead_height,
        tfoot_rows,
        tfoot_height,
        collapsed_edges,
        axis_swapped: axis_swap_required,
        local_width: table_width,
        local_height: total_height,
        cell_subtrees,
    })
}

/// Walk the wrapper's direct + transitive children and partition them
/// into header rows / body rows / footer rows / caption. The traversal
/// is shallow — we descend into row-groups and the wrapper itself, but
/// stop at the row level (cells live one level below).
///
/// We deliberately ignore nested tables here — a `<table>` inside a
/// `<td>` becomes its own [`TableLayout`] when the top-level `walk`
/// recurses into the cell.
/// One contiguous row-group seen on a `<table>` wrapper. Issue 87
/// (60.4) — `rowspan="0"` expansion needs to clamp a cell's span to
/// the end of its containing row-group; the box-tree records the
/// row-group structure but the layout pass walks rows in
/// `[header.. body.. footer..]` order. The mapping from global row
/// index → row-group extent is built from this vector.
#[derive(Clone, Copy, Debug)]
struct RowGroup {
    /// First global row index covered by this group, in
    /// `[header.. body.. footer..]` order.
    start: usize,
    /// One past the last global row index covered by this group.
    end: usize,
}

/// Issue 87 (60.4) — build a `row_idx → group_end` lookup for
/// `rowspan="0"` resolution.
///
/// Each global row index gets mapped to the `end` of its containing
/// row-group (one past the last row in that group). Rows that fall
/// outside every recorded group (defensive — shouldn't happen for
/// well-formed tables) map to `n_rows`, so a sentinel cell still
/// spans to the table's end.
fn build_row_group_end(groups: &[RowGroup], n_rows: usize) -> Vec<usize> {
    let mut out = vec![n_rows; n_rows];
    for g in groups {
        let end = g.end.min(n_rows);
        for slot in out.iter_mut().take(end).skip(g.start) {
            *slot = end;
        }
    }
    out
}

/// Issue 87 (60.5) — min-content-aware column-width correction.
///
/// Walks `col_widths` and, for any (undeclared) column whose width is
/// below its `col_min_content` floor, grows the column to its floor
/// and takes the shortfall from siblings proportionally to their
/// slack (`col_widths[j] - col_min_content[j]`, only positive slack
/// counts).
///
/// Declared columns (`declared_col_widths[i].is_some()`) are pinned
/// and excluded from both the under-run check and the slack-donor
/// pool — they preserve the author-specified width verbatim.
///
/// Returns the number of iterations performed (1..=8). Convergence is
/// reported by callers and exercised by the
/// `min_content_iteration_converges_quickly` test. The 8-iteration
/// cap guards against floating-point oscillation when the budget is
/// itself smaller than the sum of every floor — in that case we
/// accept the under-run on the columns with the smallest floor rather
/// than overshoot the table's available width.
fn enforce_min_content_floors(
    col_widths: &mut [f32],
    col_min_content: &[f32],
    declared_col_widths: &[Option<f32>],
) -> usize {
    const MAX_ITER: usize = 8;
    const STABLE_EPSILON: f32 = 1e-3;
    let n = col_widths.len();
    if n == 0 {
        return 0;
    }
    for iteration in 1..=MAX_ITER {
        // Identify the first (deterministic order) undeclared column
        // that is below its floor by more than the stability epsilon.
        let mut deficit_col: Option<usize> = None;
        let mut deficit_amount: f32 = 0.0;
        for i in 0..n {
            if declared_col_widths.get(i).copied().flatten().is_some() {
                continue;
            }
            let need = col_min_content[i] - col_widths[i];
            if need > STABLE_EPSILON {
                deficit_col = Some(i);
                deficit_amount = need;
                break;
            }
        }
        let Some(d) = deficit_col else {
            // No column is under its floor — converged.
            return iteration - 1;
        };
        // Compute the total slack available across the other
        // undeclared columns. Slack on column j is
        // `max(col_widths[j] - col_min_content[j], 0)`.
        let mut total_slack: f32 = 0.0;
        for j in 0..n {
            if j == d {
                continue;
            }
            if declared_col_widths.get(j).copied().flatten().is_some() {
                continue;
            }
            let s = col_widths[j] - col_min_content[j];
            if s > 0.0 {
                total_slack += s;
            }
        }
        if total_slack <= STABLE_EPSILON {
            // No donor has any slack to give — every other column is
            // already at or below its floor. Accept the under-run on
            // this iteration; further iterations cannot make progress
            // (the budget is genuinely too small).
            return iteration;
        }
        // Donate from each slack-positive column proportionally to
        // its slack, up to the deficit. We may take SLIGHTLY less
        // than the full deficit if floating-point sums lose a fraction
        // of a unit; that's fine — the outer loop will iterate again
        // and pick up the residual.
        let take = deficit_amount.min(total_slack);
        let scale = take / total_slack;
        let mut actually_taken: f32 = 0.0;
        for j in 0..n {
            if j == d {
                continue;
            }
            if declared_col_widths.get(j).copied().flatten().is_some() {
                continue;
            }
            let s = col_widths[j] - col_min_content[j];
            if s > 0.0 {
                let delta = s * scale;
                col_widths[j] -= delta;
                actually_taken += delta;
            }
        }
        col_widths[d] += actually_taken;
    }
    MAX_ITER
}

/// Walk the wrapper's direct + transitive children and partition them
/// into header rows / body rows / footer rows / caption. The traversal
/// is shallow — we descend into row-groups and the wrapper itself, but
/// stop at the row level (cells live one level below). Nested tables
/// are deliberately ignored here; a `<table>` inside a `<td>` becomes
/// its own [`TableLayout`] when the top-level `walk` recurses into the
/// cell.
///
/// Issue 87 (60.4) — also records the extent (in the unified row-order
/// space) of every row-group it encounters. Each `<thead>` / `<tbody>`
/// / `<tfoot>` becomes one [`RowGroup`]; a `<tr>` directly under
/// `<table>` (anonymous body row-group, CSS 2.1 §17.5) becomes its own
/// one-row group, matching HTML's "the cell's row-group is the parent
/// of the cell's row" rule.
fn collect_table_parts_with_groups(
    arena: &BoxArena,
    wrapper_id: BoxId,
    header_rows: &mut Vec<BoxId>,
    body_rows: &mut Vec<BoxId>,
    footer_rows: &mut Vec<BoxId>,
    caption: &mut Option<BoxId>,
    groups: &mut Vec<RowGroup>,
) {
    let children = match arena.get(wrapper_id) {
        Box::Table { children, .. } => children,
        _ => return,
    };
    // We accumulate per-group counts so we can resolve the global-
    // index range each group covers AFTER `[header.. body.. footer..]`
    // concatenation. Per-segment local counts feed a single pass that
    // assigns `start..end` ranges.
    let mut header_group_sizes: Vec<usize> = Vec::new();
    let mut body_group_sizes: Vec<usize> = Vec::new();
    let mut footer_group_sizes: Vec<usize> = Vec::new();
    for &c in children {
        match arena.get(c) {
            Box::Table {
                kind: TableKind::Caption,
                ..
            } => {
                if caption.is_none() {
                    *caption = Some(c);
                }
            }
            Box::Table {
                kind: TableKind::HeaderGroup,
                children: rg_children,
                ..
            } => {
                let mut n = 0usize;
                for &rc in rg_children {
                    if matches!(
                        arena.get(rc),
                        Box::Table {
                            kind: TableKind::Row,
                            ..
                        }
                    ) {
                        header_rows.push(rc);
                        n += 1;
                    }
                }
                if n > 0 {
                    header_group_sizes.push(n);
                }
            }
            Box::Table {
                kind: TableKind::FooterGroup,
                children: rg_children,
                ..
            } => {
                let mut n = 0usize;
                for &rc in rg_children {
                    if matches!(
                        arena.get(rc),
                        Box::Table {
                            kind: TableKind::Row,
                            ..
                        }
                    ) {
                        footer_rows.push(rc);
                        n += 1;
                    }
                }
                if n > 0 {
                    footer_group_sizes.push(n);
                }
            }
            Box::Table {
                kind: TableKind::RowGroup,
                children: rg_children,
                ..
            } => {
                let mut n = 0usize;
                for &rc in rg_children {
                    if matches!(
                        arena.get(rc),
                        Box::Table {
                            kind: TableKind::Row,
                            ..
                        }
                    ) {
                        body_rows.push(rc);
                        n += 1;
                    }
                }
                if n > 0 {
                    body_group_sizes.push(n);
                }
            }
            Box::Table {
                kind: TableKind::Row,
                ..
            } => {
                // A row directly inside `<table>` without an explicit
                // row group — anonymous body group (CSS 2.1 §17.5).
                // Each such bare row becomes its own one-row group;
                // `rowspan="0"` on a cell in a bare row therefore only
                // covers that single row (HTML §4.9.11 — the cell's
                // row-group is whatever encloses the row).
                body_rows.push(c);
                body_group_sizes.push(1);
            }
            // `ColumnGroup` / `Column` — Phase 2 records them
            // structurally but they generate no painted box and do
            // not influence column widths (we use cell measurement
            // instead).
            _ => {}
        }
    }
    // Convert the per-segment local counts into global-index ranges.
    // Header rows occupy `[0 .. sum(header_group_sizes))`; body rows
    // continue from there; footer rows tail.
    let mut cursor = 0usize;
    for &n in &header_group_sizes {
        groups.push(RowGroup {
            start: cursor,
            end: cursor + n,
        });
        cursor += n;
    }
    for &n in &body_group_sizes {
        groups.push(RowGroup {
            start: cursor,
            end: cursor + n,
        });
        cursor += n;
    }
    for &n in &footer_group_sizes {
        groups.push(RowGroup {
            start: cursor,
            end: cursor + n,
        });
        cursor += n;
    }
}

/// Issue 86 (60.3) — collect per-column declared widths from
/// `<colgroup>` / `<col>` children of a table wrapper.
///
/// Walks the wrapper's direct children, descends into any
/// [`TableKind::ColumnGroup`] looking for [`TableKind::Column`]
/// children, and emits each column's `(span, computed-width)` pair in
/// document order. A `<col span="N">` contributes the declared width
/// to N consecutive grid columns at the current position.
///
/// The result is a `Vec<Option<f32>>` of length `n_columns`. A
/// `Some(w)` entry means "the layout pass MUST use `w` for this
/// column"; a `None` entry leaves the intrinsic-width calculation
/// alone. Columns past the end of the grid are silently dropped (the
/// author declared more columns than any row actually needs; we
/// honour the row count).
///
/// CSS 2.1 §17.5.2 ("column-width calculation"): a `<col>` declared
/// width always wins over the cell-measurement contribution. Phase 4
/// only honours `width: <length>`; percentages and `auto` fall back to
/// the intrinsic path.
fn collect_declared_column_widths(
    arena: &BoxArena,
    wrapper_id: BoxId,
    n_columns: usize,
) -> Vec<Option<f32>> {
    let mut out: Vec<Option<f32>> = vec![None; n_columns];
    let children = match arena.get(wrapper_id) {
        Box::Table { children, .. } => children,
        _ => return out,
    };
    let mut col_cursor: usize = 0;
    for &c in children {
        match arena.get(c) {
            Box::Table {
                kind: TableKind::ColumnGroup,
                children: cg_children,
                style: cg_style,
                ..
            } => {
                let mut consumed_within_cg = false;
                for &cc in cg_children {
                    if let Box::Table {
                        kind: TableKind::Column,
                        style: col_style,
                        ..
                    } = arena.get(cc)
                    {
                        let span = arena.col_span(cc) as usize;
                        let declared = match col_style.width {
                            SizeValue::Length(pt) => Some(pt.max(0.0)),
                            _ => None,
                        };
                        for _ in 0..span {
                            if col_cursor >= n_columns {
                                break;
                            }
                            if let Some(w) = declared {
                                out[col_cursor] = Some(w);
                            }
                            col_cursor += 1;
                        }
                        consumed_within_cg = true;
                    }
                }
                // CSS 2.1 §17.4 — a `<colgroup span="N">` (no `<col>`
                // children) contributes N anonymous columns whose
                // width comes from the colgroup's own computed
                // `width`. Phase 4 honours `width: <length>` here.
                if !consumed_within_cg {
                    let span = arena.col_span(c) as usize;
                    let declared = match cg_style.width {
                        SizeValue::Length(pt) => Some(pt.max(0.0)),
                        _ => None,
                    };
                    for _ in 0..span.max(1) {
                        if col_cursor >= n_columns {
                            break;
                        }
                        if let Some(w) = declared {
                            out[col_cursor] = Some(w);
                        }
                        col_cursor += 1;
                    }
                }
            }
            Box::Table {
                kind: TableKind::Column,
                style: col_style,
                ..
            } => {
                // A bare `<col>` directly under `<table>` — html5ever
                // normally wraps it in an implicit `<colgroup>`, but
                // CSS-only `display: table-column` next to other
                // wrapper children does land here.
                let span = arena.col_span(c) as usize;
                let declared = match col_style.width {
                    SizeValue::Length(pt) => Some(pt.max(0.0)),
                    _ => None,
                };
                for _ in 0..span {
                    if col_cursor >= n_columns {
                        break;
                    }
                    if let Some(w) = declared {
                        out[col_cursor] = Some(w);
                    }
                    col_cursor += 1;
                }
            }
            _ => {}
        }
    }
    out
}

/// Collect direct `TableKind::Cell` children of a `TableKind::Row`.
fn collect_cells(arena: &BoxArena, row_id: BoxId) -> Vec<BoxId> {
    let children = match arena.get(row_id) {
        Box::Table { children, .. } => children,
        _ => return Vec::new(),
    };
    let mut out: Vec<BoxId> = Vec::new();
    for &c in children {
        if matches!(
            arena.get(c),
            Box::Table {
                kind: TableKind::Cell,
                ..
            }
        ) {
            out.push(c);
        }
    }
    out
}

/// Measure a cell's preferred width.
///
/// We use a simple heuristic compatible with Phase 2's "single
/// measurement pass" budget: shape the cell's inline content at the
/// full page width and take the widest produced line. For
/// single-line cells this is exactly the line's natural width; for
/// multi-line cells (long paragraphs) we take the longest line,
/// which over-estimates max-content but under-estimates the worst-
/// case width — both are acceptable for the basic layout pass.
///
/// Empty cells (no glyphs at all) return 0.
fn measure_cell_preferred_width(
    arena: &BoxArena,
    cell_id: BoxId,
    available_width: f32,
    measurer: &mut EngineInlineMeasurer<'_>,
) -> f32 {
    let cell_style = arena.get(cell_id).style();
    let pad_lr = cell_style.padding.left + cell_style.padding.right;
    let bw_lr = cell_style.border.left.width + cell_style.border.right.width;
    // Issue 259 — block-bearing cells: preferred width is the max of
    // each block child's own preferred width (recursively — block
    // children may themselves contain blocks) plus the cell's
    // padding-lr + border-lr. The cell's own min-content from any
    // inline-only descendants contributes via the same recursion
    // (`block_subtree_pref_width` falls back to the inline measurer
    // for any leaf-inline run inside the cell). CSS 2.1 §17.5.2.1
    // describes a fixed-point preferred-width pass; the engine's
    // existing colspan-distribution fixed-point loop runs over this
    // value verbatim.
    if arena.block_bearing_cells.contains(&cell_id) {
        let inner = block_subtree_pref_width(arena, cell_id, available_width, measurer);
        return inner + pad_lr + bw_lr;
    }
    let _ = measurer.measure_inline_height_for(cell_id, available_width);
    let Some(layout) = measurer.cached(cell_id, available_width) else {
        return 0.0;
    };
    let max_line_width = widest_line_natural_width(layout);
    // Issue 168 — the preferred width is the cell's *outer-box*
    // contribution to its column (CSS 2.1 §17.5.2). Add horizontal
    // padding + border-width so callers (`col_pref` seeding +
    // colspan-distribution) treat the value as outer-box.
    max_line_width + pad_lr + bw_lr
}

/// Issue 259 — recursive preferred-width walk for a block-bearing
/// cell's content. Returns the **content-box** preferred width (the
/// caller adds the cell's `padding-lr + border-lr` for the outer
/// contribution). Walks the cell's child list; for each block-shaped
/// child returns the max of:
///   * The child's own preferred-width (recurses if the child is itself
///     a block parent of blocks).
///   * Its `padding-lr + border-lr + margin-lr` outer contribution.
///
/// For inline-only children, falls back to the inline measurer's
/// max-line-width at `available_width` (same algorithm as
/// `measure_cell_preferred_width`'s inline path).
fn block_subtree_pref_width(
    arena: &BoxArena,
    parent_id: BoxId,
    available_width: f32,
    measurer: &mut EngineInlineMeasurer<'_>,
) -> f32 {
    let children: &[BoxId] = match arena.get(parent_id) {
        Box::Table { children, .. }
        | Box::Block { children, .. }
        | Box::Flex { children, .. }
        | Box::InlineBlock { children, .. } => children,
        _ => return 0.0,
    };
    let mut best: f32 = 0.0;
    // If the parent has at least one inline / text child, we need to
    // ask the inline measurer for the parent's max-line-width: the
    // inline walker treats `Box::Block` children of `parent_id`
    // transparently, but for a `block_bearing_cell` the walker is
    // bypassed for those blocks (each block contributes a separate
    // recursion below). The inline-only siblings still contribute
    // via the standard inline path.
    //
    // Defensive: invoke the inline measurer once on the parent at
    // `available_width` to seed any cached inline runs the assembler
    // also reads.
    let has_inline_run = children
        .iter()
        .any(|c| matches!(arena.get(*c), Box::Inline { .. } | Box::Text { .. }));
    if has_inline_run {
        let _ = measurer.measure_inline_height_for(parent_id, available_width);
        if let Some(layout) = measurer.cached(parent_id, available_width) {
            best = widest_line_natural_width(layout);
        }
    }
    for child_id in children {
        let child_w = match arena.get(*child_id) {
            Box::Block { style, .. } | Box::Flex { style, .. } | Box::InlineBlock { style, .. } => {
                let inner = block_subtree_pref_width(arena, *child_id, available_width, measurer);
                let child_pad_lr = style.padding.left + style.padding.right;
                let child_bw_lr = style.border.left.width + style.border.right.width;
                let child_mg_lr = style.margin.left.max(0.0) + style.margin.right.max(0.0);
                // CSS 2.1 §17.5.2.2 — if the child has a declared
                // `width: <length>`, it acts as a *floor* on the
                // child's preferred width (the column must fit it).
                // A declared `width: <percent>` does NOT contribute
                // (it depends on the containing block which we are
                // trying to size). `width: auto` falls back to the
                // recursed inner content extent.
                let declared_w = match style.width {
                    otisk_style::computed::style::SizeValue::Length(p) => p.max(0.0),
                    _ => 0.0,
                };
                let inner_outer = inner + child_pad_lr + child_bw_lr;
                let declared_outer = declared_w + child_pad_lr + child_bw_lr;
                inner_outer.max(declared_outer) + child_mg_lr
            }
            Box::Image {
                style, intrinsic_w, ..
            } => {
                // CSS Images 3: intrinsic width is the preferred width
                // (modulo declared `width: N%` which floats with the
                // containing block — the standard table preferred-width
                // pass uses intrinsic for the min-content / max-content
                // calculation).
                let intrinsic_pt = crate::px_to_pt(*intrinsic_w as f32);
                let child_pad_lr = style.padding.left + style.padding.right;
                let child_bw_lr = style.border.left.width + style.border.right.width;
                let child_mg_lr = style.margin.left.max(0.0) + style.margin.right.max(0.0);
                intrinsic_pt + child_pad_lr + child_bw_lr + child_mg_lr
            }
            Box::Svg {
                style, viewport, ..
            } => {
                // GH issue #32 note — the table preferred-width pass
                // deliberately keeps the *intrinsic* size here, not the
                // containing-block-resolved used size: a column width is
                // what the containing block is being computed FROM, so
                // resolving against it would be circular. A `viewBox`-only
                // `<svg>` (ratio, no intrinsic size) therefore contributes
                // the 300 px default object width to its column, exactly
                // as it did pre-#32.
                let (iw, _) = viewport.intrinsic_size();
                let child_pad_lr = style.padding.left + style.padding.right;
                let child_bw_lr = style.border.left.width + style.border.right.width;
                let child_mg_lr = style.margin.left.max(0.0) + style.margin.right.max(0.0);
                iw + child_pad_lr + child_bw_lr + child_mg_lr
            }
            Box::Table {
                kind: TableKind::Wrapper,
                style,
                ..
            } => {
                // Issue 349 — a nested table contributes its REAL
                // preferred (max-content) width: declared `width:
                // <length>` or the natural width its own grid pre-pass
                // computes (`table_pref_width` shares the exact
                // steps-1-4 code `try_layout_table` runs later). The
                // pre-349 arm returned `available_width` wholesale,
                // ballooning the host column to ~the page content
                // width (audit probe 1a′: a `<td>` holding a tiny
                // one-cell table reported ~441pt and starved its
                // sibling column). Margins ride on top like the block
                // arm above (the column must fit the margin box).
                let pref = table_pref_width(arena, *child_id, available_width, measurer);
                let child_mg_lr = style.margin.left.max(0.0) + style.margin.right.max(0.0);
                pref + child_mg_lr
            }
            // Inline / text already folded into `has_inline_run` above.
            // Anonymous table parts inside a non-wrapper parent shouldn't
            // appear here; ignore.
            _ => 0.0,
        };
        if child_w > best {
            best = child_w;
        }
    }
    best
}

/// Issue 349 — preferred width contributed by a float's **block-level**
/// children, for the Issue-298 shrink-to-fit pre-measure (CSS 2.1
/// §10.3.5). The pre-298 pre-measure consulted only the float's inline
/// content (`max_content_width_for`), so a `width: auto` float wrapping
/// a table (or any block) never shrank — it kept taffy's stretched
/// containing-block width and its exclusion zone swallowed the whole
/// measure. This helper returns the max preferred width over the
/// float's direct `Block` / `Flex` / `InlineBlock` / table-wrapper
/// children (each via the same recursion the table column pre-pass
/// uses, so the float and the nested table agree on the width).
///
/// Returns `0.0` when the float has no such children — the caller's
/// `> 0.0` guard then keeps the pre-349 disposition byte-for-byte.
/// `Inline` / `Text` children are deliberately NOT consulted (the
/// Issue-298 inline path already measures them — double-counting would
/// risk drift on the drop-cap fixtures), and direct `Image` / `Svg`
/// children keep the documented Issue-298 behaviour of staying on
/// taffy's width (figure floats).
#[must_use]
pub fn float_block_pref_width(
    arena: &BoxArena,
    float_id: BoxId,
    available_width: f32,
    measurer: &mut EngineInlineMeasurer<'_>,
) -> f32 {
    let children: &[BoxId] = match arena.get(float_id) {
        Box::Block { children, .. }
        | Box::Flex { children, .. }
        | Box::InlineBlock { children, .. } => children,
        _ => return 0.0,
    };
    let mut best: f32 = 0.0;
    for child_id in children {
        let child_w = match arena.get(*child_id) {
            Box::Block { style, .. } | Box::Flex { style, .. } | Box::InlineBlock { style, .. } => {
                // Same arithmetic as the block arm of
                // `block_subtree_pref_width`: recursed inner extent vs
                // declared `width: <length>` floor, plus the child's
                // own padding + border + margins.
                let inner = block_subtree_pref_width(arena, *child_id, available_width, measurer);
                let child_pad_lr = style.padding.left + style.padding.right;
                let child_bw_lr = style.border.left.width + style.border.right.width;
                let child_mg_lr = style.margin.left.max(0.0) + style.margin.right.max(0.0);
                let declared_w = match style.width {
                    SizeValue::Length(p) => p.max(0.0),
                    _ => 0.0,
                };
                (inner + child_pad_lr + child_bw_lr).max(declared_w + child_pad_lr + child_bw_lr)
                    + child_mg_lr
            }
            Box::Table {
                kind: TableKind::Wrapper,
                style,
                ..
            } => {
                let pref = table_pref_width(arena, *child_id, available_width, measurer);
                let child_mg_lr = style.margin.left.max(0.0) + style.margin.right.max(0.0);
                pref + child_mg_lr
            }
            // Inline / Text → Issue-298 inline pre-measure; Image /
            // Svg → keep taffy's width (see doc-comment).
            _ => 0.0,
        };
        if child_w > best {
            best = child_w;
        }
    }
    best
}

// ---------------------------------------------------------------------------
// Issue 61 — collapsed-border edge grid construction.
// ---------------------------------------------------------------------------

/// Source of a border contribution, used as a tiebreaker in CSS 2.1
/// §17.6.2.1 ¶4 ("If border styles differ only in colour, a style set
/// on a cell wins over one on a row, which wins over a row group, …").
///
/// **Note:** CSS 2.1 §17.6.2.1 ¶4 actually orders from *strongest* to
/// *weakest* in this sequence: cell, row, row-group, column, column-
/// group, table. We encode that as `u8` priority where **lower numeric
/// value wins** (cell = 0, table = 5). Phase 3 ships the cell-vs-table
/// distinction; row / row-group / column / column-group don't have a
/// border surface in our cascade yet (the only borders Phase 3 honours
/// are on `<td>` / `<th>` and on the `<table>` itself).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
enum BorderSource {
    /// `border-*` on the cell's own style — highest priority.
    Cell = 0,
    /// `border-*` on the table wrapper's own style — lowest priority
    /// (only used for the four outer edges).
    Table = 5,
}

/// Rank a border style for CSS 2.1 §17.6.2.1 ¶3 tiebreak by style.
/// Larger return value beats smaller. The ordering is:
///   `double > solid > dashed > dotted > ridge > outset > groove > inset > none`
/// (CSS 2.1 §17.6.2.1 ¶3).
///
/// `Hidden` is handled as the absolute winner via the conflict-
/// resolution `is_hidden` short-circuit, never reaching this function.
fn style_rank(style: BorderStyle) -> u8 {
    match style {
        BorderStyle::Double => 8,
        BorderStyle::Solid => 7,
        BorderStyle::Dashed => 6,
        BorderStyle::Dotted => 5,
        BorderStyle::Ridge => 4,
        BorderStyle::Outset => 3,
        BorderStyle::Groove => 2,
        BorderStyle::Inset => 1,
        BorderStyle::None | BorderStyle::Hidden => 0,
    }
}

/// One candidate contribution to a collapsed edge from one source
/// (cell border or table border). The conflict-resolution algorithm
/// reduces a slice of these into a single winner.
/// Issue 98 — no longer `Copy` because [`BorderSide.color`] widened to
/// a typed [`Color`] which owns heap-allocated data on the
/// `Color::Named` / `Color::Spot` variants. Candidate slots are cloned
/// from the cell's computed-style border at population time; the
/// resolver borrows them by `&` thereafter.
#[derive(Clone, Debug)]
struct EdgeCandidate {
    side: BorderSide,
    source: BorderSource,
    /// Position in the grid (used for deterministic tie-break — earlier
    /// in scan order wins. Row-major order, column-major-for-vertical).
    order: u32,
}

/// CSS 2.1 §17.6.2.1 conflict-resolution algorithm.
///
/// Returns the winning [`CollapsedEdge`] for a slice of candidate
/// contributions to one edge slot. `(x, y, w, h)` is the painted
/// rectangle the caller computed already; this function only resolves
/// `width / style / color`.
///
/// Rules (CSS 2.1 §17.6.2.1):
///   1. **Hidden wins absolutely** — if any candidate has
///      `style == Hidden`, the merged edge is hidden (zero paint).
///   2. **Widest wins** — among non-hidden contributions, the
///      candidate with the largest `width` wins.
///   3. **Style rank tiebreak** — when widths tie,
///      `double > solid > dashed > dotted > ridge > outset > groove > inset > none`.
///   4. **Source tiebreak** — when style ties, earlier-source wins
///      (cell > row > row-group > … > table per §17.6.2.1 ¶4; lower
///      `BorderSource` priority value wins).
///   5. **Order tiebreak** — when source ties, the candidate at the
///      earlier grid `order` wins (deterministic byte-for-byte output).
///
/// An empty slice produces a zero-width hidden edge (no paint).
fn resolve_edge(
    candidates: &[EdgeCandidate],
    x: f32,
    y: f32,
    w_rect: f32,
    h_rect: f32,
    is_horizontal: bool,
) -> CollapsedEdge {
    if candidates.is_empty() {
        return CollapsedEdge {
            x,
            y,
            w: 0.0,
            h: 0.0,
            width: 0.0,
            style: BorderStyle::None,
            color: Color::Rgb(Rgb::new(0, 0, 0)),
        };
    }
    // Rule 1 — hidden short-circuit.
    if candidates
        .iter()
        .any(|c| matches!(c.side.style, BorderStyle::Hidden))
    {
        return CollapsedEdge {
            x,
            y,
            w: 0.0,
            h: 0.0,
            width: 0.0,
            style: BorderStyle::Hidden,
            color: Color::Rgb(Rgb::new(0, 0, 0)),
        };
    }
    // Filter out `None` / zero-width contributions — they cannot win
    // any of the remaining rules. (An author writes `border: none` on a
    // cell side; we treat it as "no contribution" rather than "wins by
    // existing".)
    let visible: Vec<&EdgeCandidate> = candidates
        .iter()
        .filter(|c| !matches!(c.side.style, BorderStyle::None) && c.side.width > 0.0)
        .collect();
    if visible.is_empty() {
        return CollapsedEdge {
            x,
            y,
            w: 0.0,
            h: 0.0,
            width: 0.0,
            style: BorderStyle::None,
            color: Color::Rgb(Rgb::new(0, 0, 0)),
        };
    }
    // Rules 2 → 5: lexicographic max over (width, style_rank, -source, -order).
    // We pick the winner with a fold; `>` semantics inline for clarity.
    let mut best = visible[0];
    for cand in visible.iter().skip(1) {
        let bw = best.side.width;
        let cw = cand.side.width;
        // Rule 2 — widest wins.
        if cw > bw + 1e-6 {
            best = cand;
            continue;
        }
        if cw + 1e-6 < bw {
            continue;
        }
        // Rule 3 — style rank tiebreak.
        let br = style_rank(best.side.style);
        let cr = style_rank(cand.side.style);
        if cr > br {
            best = cand;
            continue;
        }
        if cr < br {
            continue;
        }
        // Rule 4 — source tiebreak (lower value = stronger).
        if cand.source < best.source {
            best = cand;
            continue;
        }
        if cand.source > best.source {
            continue;
        }
        // Rule 5 — deterministic grid-order tiebreak.
        if cand.order < best.order {
            best = cand;
        }
    }
    let merged_width = best.side.width;
    // The painted rectangle is centered on the boundary line (half-
    // edge-belongings rule, see `build_collapsed_edges`). The rect's
    // along-the-edge extent is `(w_rect, h_rect)`; the cross-edge
    // extent equals the merged width.
    let (final_w, final_h, final_x, final_y) = if is_horizontal {
        (w_rect, merged_width, x, y - merged_width / 2.0)
    } else {
        (merged_width, h_rect, x - merged_width / 2.0, y)
    };
    CollapsedEdge {
        x: final_x,
        y: final_y,
        w: final_w,
        h: final_h,
        width: merged_width,
        style: best.side.style,
        // Issue 122 (Phase 6 follow-up to Issue 98) — keep the typed
        // `Color` verbatim. Prior to Issue 122 this seam collapsed
        // the winning candidate's colour via `.to_rgb_fallback()` so
        // the layout-internal `CollapsedEdge.color` stayed sRGB-only;
        // the collapsed-border emit path then wrapped the byte triple
        // back into `Color::Rgb` for the PDF emitter, which meant
        // author-declared `cmyk(...)` on cell borders never reached
        // the CMYK content-stream operator. Cloning here preserves
        // `Color::Cmyk` / `Color::Named` / `Color::Spot` end-to-end;
        // the emit branch in `page::assemble` keys off the variant
        // and routes typed colours through `set_stroke_for_intent_color`
        // (Issue 98's helper).
        color: best.side.color.clone(),
    }
}

/// Issue 61 — walk the laid-out grid and resolve every horizontal /
/// vertical edge into a [`CollapsedEdge`] per CSS 2.1 §17.6.2.
///
/// For each grid cell at `(row, col)` with span `(rs, cs)`:
///   * It contributes its `border-top` to the row of horizontal edges
///     at `row` for every column it spans `[col .. col + cs]`.
///   * Its `border-bottom` contributes to the row of horizontal edges
///     at `row + rs`.
///   * Its `border-left` contributes to the column of vertical edges
///     at `col` for every row it spans `[row .. row + rs]`.
///   * Its `border-right` contributes to the column of vertical edges
///     at `col + cs`.
///
/// The table wrapper's own `border-*` adds contributions to the four
/// **outer** edges (row 0 / row M for horizontals, col 0 / col N for
/// verticals).
///
/// `col_x[i]` is the left-edge x of column `i`; `col_widths[i]` is its
/// width. `row_y[i]` / `row_heights[i]` mirror it on the vertical axis.
/// In collapse mode `border-spacing` is 0, so column `i` ends exactly
/// where column `i+1` begins — the vertical edge at index `i+1` sits
/// at x = `col_x[i] + col_widths[i]` = `col_x[i+1]`. The painted edge
/// rectangle is centered on that x with `width / 2` on each side.
#[allow(clippy::too_many_arguments)]
fn build_collapsed_edges(
    arena: &BoxArena,
    wrapper_id: BoxId,
    grid_cells: &[GridCell],
    n_rows: usize,
    n_cols: usize,
    col_x: &[f32],
    col_widths: &[f32],
    row_y: &[f32],
    row_heights: &[f32],
) -> CollapsedEdges {
    // `horizontals[r][c]` — list of candidate borders. Sized
    // `(n_rows + 1) × n_cols`.
    let mut h_cands: Vec<Vec<Vec<EdgeCandidate>>> = (0..=n_rows)
        .map(|_| (0..n_cols).map(|_| Vec::new()).collect())
        .collect();
    // `verticals[r][c]` — `n_rows × (n_cols + 1)`.
    let mut v_cands: Vec<Vec<Vec<EdgeCandidate>>> = (0..n_rows)
        .map(|_| (0..=n_cols).map(|_| Vec::new()).collect())
        .collect();

    // Per-cell border contributions. Stable order: each cell visits
    // top → right → bottom → left, and cells are visited in the order
    // they appear in `grid_cells` (insertion / scan order — already
    // deterministic).
    for (idx, gc) in grid_cells.iter().enumerate() {
        let cell_style = arena.get(gc.id).style();
        let border = &cell_style.border;
        let r0 = gc.row;
        let c0 = gc.col;
        let cs = gc.colspan as usize;
        let rs = gc.rowspan as usize;
        // Clamp rowspan to the actual grid extent (matches the cell-
        // placement clamp in step 9).
        let rs_real = rs.min(n_rows.saturating_sub(r0));
        if rs_real == 0 {
            continue;
        }
        // Top edge of the cell — horizontals[r0][c0 .. c0 + cs].
        // Issue 98 — `BorderSide` is no longer `Copy`; clone into each
        // candidate slot.
        for dc in 0..cs {
            if c0 + dc >= n_cols {
                break;
            }
            h_cands[r0][c0 + dc].push(EdgeCandidate {
                side: border.top.clone(),
                source: BorderSource::Cell,
                order: idx as u32 * 4,
            });
        }
        // Bottom edge — horizontals[r0 + rs_real][c0 .. c0 + cs].
        for dc in 0..cs {
            if c0 + dc >= n_cols {
                break;
            }
            h_cands[r0 + rs_real][c0 + dc].push(EdgeCandidate {
                side: border.bottom.clone(),
                source: BorderSource::Cell,
                order: idx as u32 * 4 + 1,
            });
        }
        // Left edge — verticals[r0 .. r0 + rs_real][c0].
        for dr in 0..rs_real {
            v_cands[r0 + dr][c0].push(EdgeCandidate {
                side: border.left.clone(),
                source: BorderSource::Cell,
                order: idx as u32 * 4 + 2,
            });
        }
        // Right edge — verticals[r0 .. r0 + rs_real][c0 + cs].
        for dr in 0..rs_real {
            v_cands[r0 + dr][c0 + cs].push(EdgeCandidate {
                side: border.right.clone(),
                source: BorderSource::Cell,
                order: idx as u32 * 4 + 3,
            });
        }
    }

    // Table-wrapper outer borders — contribute to the four outer
    // edge rows / columns. `order` is set to a sentinel after every
    // cell contribution so the table-source candidate sorts last
    // (lower-priority source AND later order in the tiebreak).
    let wrapper_style = arena.get(wrapper_id).style();
    let wb = &wrapper_style.border;
    let order_base = (grid_cells.len() as u32) * 4 + 1;
    #[allow(clippy::needless_range_loop)]
    for c in 0..n_cols {
        h_cands[0][c].push(EdgeCandidate {
            side: wb.top.clone(),
            source: BorderSource::Table,
            order: order_base + c as u32,
        });
        h_cands[n_rows][c].push(EdgeCandidate {
            side: wb.bottom.clone(),
            source: BorderSource::Table,
            order: order_base + n_cols as u32 + c as u32,
        });
    }
    #[allow(clippy::needless_range_loop)]
    for r in 0..n_rows {
        v_cands[r][0].push(EdgeCandidate {
            side: wb.left.clone(),
            source: BorderSource::Table,
            order: order_base + 2 * n_cols as u32 + r as u32,
        });
        v_cands[r][n_cols].push(EdgeCandidate {
            side: wb.right.clone(),
            source: BorderSource::Table,
            order: order_base + 2 * n_cols as u32 + n_rows as u32 + r as u32,
        });
    }

    // Resolve every slot.
    let mut horizontals: Vec<Vec<Option<CollapsedEdge>>> = Vec::with_capacity(n_rows + 1);
    for r in 0..=n_rows {
        let mut row_out: Vec<Option<CollapsedEdge>> = Vec::with_capacity(n_cols);
        for c in 0..n_cols {
            let cands = &h_cands[r][c];
            // Centered y for this horizontal-edge row.
            let y_center = if r == 0 {
                row_y.first().copied().unwrap_or(0.0)
            } else if r == n_rows {
                row_y[r - 1] + row_heights[r - 1]
            } else {
                row_y[r]
            };
            let x = col_x[c];
            let w_rect = col_widths[c];
            let edge = resolve_edge(cands, x, y_center, w_rect, 0.0, true);
            row_out.push(
                if edge.is_visible() || matches!(edge.style, BorderStyle::Hidden) {
                    Some(edge)
                } else {
                    None
                },
            );
        }
        horizontals.push(row_out);
    }
    let mut verticals: Vec<Vec<Option<CollapsedEdge>>> = Vec::with_capacity(n_rows);
    for r in 0..n_rows {
        let mut row_out: Vec<Option<CollapsedEdge>> = Vec::with_capacity(n_cols + 1);
        for c in 0..=n_cols {
            let cands = &v_cands[r][c];
            // Centered x for this vertical-edge column.
            let x_center = if c == 0 {
                col_x.first().copied().unwrap_or(0.0)
            } else if c == n_cols {
                col_x[c - 1] + col_widths[c - 1]
            } else {
                col_x[c]
            };
            let y = row_y[r];
            let h_rect = row_heights[r];
            let edge = resolve_edge(cands, x_center, y, 0.0, h_rect, false);
            row_out.push(
                if edge.is_visible() || matches!(edge.style, BorderStyle::Hidden) {
                    Some(edge)
                } else {
                    None
                },
            );
        }
        verticals.push(row_out);
    }
    CollapsedEdges {
        horizontals,
        verticals,
    }
}

// ---------------------------------------------------------------------------
// Per-row split boundaries — exposed for the page assembler.
// ---------------------------------------------------------------------------

/// For a given table layout and a wrapper's flow-offset top (in
/// page-relative coords) plus the content area's bottom, return the
/// per-row adjustments needed to honour the "rows split at row
/// boundaries, never inside" rule.
///
/// The returned vector is indexed by row position in document order
/// and contains, for each row, the *extra* flow offset (in points)
/// that should be added to push the row to the next page when its
/// natural placement would straddle the bottom edge. Rows that fit
/// in-place yield `0.0`. The cumulative sum is monotone non-
/// decreasing — a row that's been pushed forward also pushes all
/// later rows the same amount.
///
/// Issue 60: when a row is pushed forward to a new page **and** the
/// table has a `<thead>`, the row also gets a `thead_height` shift so
/// the repeated header has somewhere to land at the new page top. The
/// thead rows themselves get `0.0` — they always sit at their natural
/// `y_top`, since the table's first occurrence on page 1 doesn't
/// repeat.
///
/// Issue 88: when the table has a `<tfoot>`, every page the table
/// **continues** past also reserves `tfoot_height` at its page bottom
/// for the replayed footer strip. Concretely, the effective "page
/// bottom" for body-row placement becomes `(top_page+1) *
/// content_height − tfoot_height`. The tfoot rows themselves
/// participate in the break loop unchanged (they belong to the table
/// body in row-iteration order, and the final page where the table
/// finishes renders them inline below the last body row — no
/// reservation there because nothing follows). The reservation only
/// kicks in for body rows that would otherwise descend into the
/// reserved bottom strip.
///
/// Issue 340: when the table has a bottom caption (`caption-side:
/// bottom`), the FINAL row's break band is extended by the caption's
/// extent (trailing border-spacing + caption height) — so when "last
/// row + caption" would straddle a page edge, they move to the fresh
/// page TOGETHER and the caption is never stranded alone on a page
/// the grid didn't reach. When row + caption exceed a full page the
/// extension is ignored (the row breaks by its own rule and the
/// caption's lines flow across the edge — same disposition as a
/// too-tall row). The assembler then places the caption at `cap.y +
/// <final row's accumulated offset>` ("caption follows the final row
/// fragment").
///
/// This is a pure function over the [`TableLayout`] + page geometry;
/// the assembler is what *applies* the offsets to fragment Y-coords
/// during emit.
#[must_use]
pub fn compute_row_break_offsets(
    layout: &TableLayout,
    table_top_in_strip: f32,
    content_height: f32,
) -> BTreeMap<BoxId, f32> {
    let mut out: BTreeMap<BoxId, f32> = BTreeMap::new();
    if content_height <= 0.0 {
        return out;
    }
    let mut accum_offset = 0.0_f32;
    // Issue 376 — the previously-emitted BODY row's effective
    // `break-after`. Drives the boundary between two adjacent rows:
    // `Page`/`Column` forces a fragment break before the current row,
    // `Avoid` glues the current row to its predecessor. Header rows are
    // pinned (replayed at every page top) so they never participate as
    // the "previous row" for boundary purposes — only the natural body
    // / footer flow does. Seeded `Auto` (no forced break before the
    // first row).
    let mut prev_break_after = BreakValue::Auto;
    let mut seen_body_row = false;
    // Issue 376 — the previous body row's id + the fragment its TOP
    // landed on. The `avoid` keep-together pull needs to move BOTH rows
    // (the predecessor travels forward with the follower) when the
    // boundary would otherwise split the pair, mirroring the
    // keep-with-next machinery in `page::assemble`.
    let mut prev_body_row: Option<(BoxId, i64)> = None;
    // Build header / footer-row id sets for O(log n) lookup.
    let thead_set: std::collections::BTreeSet<BoxId> = layout.thead_rows.iter().copied().collect();
    let tfoot_set: std::collections::BTreeSet<BoxId> = layout.tfoot_rows.iter().copied().collect();
    let header_h = layout.thead_height;
    let footer_h = layout.tfoot_height;
    // Issue 340 — bottom-caption band extension for the final row
    // (see the doc comment). `ext` = distance from the last row's
    // bottom to the caption's bottom edge (trailing border-spacing +
    // caption height). Documents without a bottom caption take
    // `(None, 0.0)` and keep pre-340 arithmetic bit-for-bit.
    let (last_row_id, bottom_caption_ext) = match layout.caption {
        Some(cap) if cap.at_bottom => {
            let last = layout.row_order.last().copied();
            let ext = last.and_then(|r| layout.rows.get(&r)).map_or(0.0, |row| {
                (cap.y + cap.h - (row.y_top + row.height)).max(0.0)
            });
            (last, ext)
        }
        _ => (None, 0.0),
    };
    // Iterate rows in document order via `row_order` — this matches
    // emit-time placement order.
    for row_id in &layout.row_order {
        let row = match layout.rows.get(row_id) {
            Some(r) => *r,
            None => continue,
        };
        let is_header = thead_set.contains(row_id);
        let is_footer = tfoot_set.contains(row_id);
        // Issue 376 — forced / avoided breaks at the row boundary,
        // resolved BEFORE the geometric straddle check so they fold
        // into the same monotone `accum_offset`. Header rows are pinned
        // (replayed at every page top) and never honour a forced break
        // — they would loop and there is no "previous body row" yet —
        // so the boundary machinery only fires for body / footer rows.
        if !is_header {
            // A fragment break is forced at this row's leading edge when
            // the row itself declares `break-before: page|column` OR the
            // previously-emitted body row declared `break-after:
            // page|column`. (`column` is treated like `page` here: the
            // function is driven with the fragment height the assembler
            // passes — page content height — and a row-granularity force
            // means "start the next fragment".)
            //
            // Issue 318 — `recto` / `verso` degrade to `page` here
            // rather than being dropped. Row-granularity fragmentation
            // has no notion of a bound side (the page-flow loop in
            // `otisk-page` owns the parity and the blank-page
            // insertion), but the FORCED half of the keyword is
            // meaningful at every level, so the row still starts a new
            // fragment. Dropping it silently would leave a row that
            // asked for a chapter opening sitting mid-page.
            const fn forces_fragment(v: BreakValue) -> bool {
                matches!(
                    v,
                    BreakValue::Page | BreakValue::Column | BreakValue::Recto | BreakValue::Verso
                )
            }
            let forced_before =
                forces_fragment(row.break_before) || forces_fragment(prev_break_after);
            // An `avoid` boundary (this row's `break-before: avoid` OR
            // the previous body row's `break-after: avoid`) keeps the
            // pair together: if the natural placement would start this
            // row on a later fragment than its predecessor's bottom, it
            // is pulled to the next fragment top so the two rows sit on
            // the same fragment. Only meaningful once a body row has
            // been emitted (nothing to keep the first row with).
            let avoid_before = seen_body_row
                && (matches!(row.break_before, BreakValue::Avoid)
                    || matches!(prev_break_after, BreakValue::Avoid));
            if forced_before {
                let pre_top = table_top_in_strip + row.y_top + accum_offset;
                let pre_page = (pre_top / content_height).floor() as i64;
                let frag_top = pre_page as f32 * content_height;
                let at_fresh_top = (pre_top - frag_top).abs() < 1e-3;
                // Anti-stall: a row already flush with a fragment top is
                // left alone (forcing again would loop and waste a blank
                // page). Otherwise advance to the next fragment top and
                // reserve the repeated-header strip there.
                if !at_fresh_top {
                    let next_page_top = (pre_page as f32 + 1.0) * content_height;
                    let extra = next_page_top - pre_top + header_h;
                    if extra > 0.0 {
                        accum_offset += extra;
                    }
                }
            } else if avoid_before {
                // Keep-together pull (mirrors the keep-with-next
                // machinery in `page::assemble`): the boundary between
                // the predecessor row and this row must NOT host a
                // fragment break. If this row's natural top lands on a
                // later fragment than the fragment the PREDECESSOR row
                // started on, the boundary introduced a break — so we
                // pull BOTH rows forward to the next fragment top (the
                // predecessor's `out` entry is rewritten so it travels
                // with this row). Guards mirror keep-with-next:
                //   * the pair only moves when both rows fit a fresh
                //     fragment (a row taller than a fragment can't keep
                //     with anything — leave the geometric splitter to
                //     handle it);
                //   * the predecessor must not already sit at a fragment
                //     top (bouncing the first thing on a fragment would
                //     loop and is pointless), making the pull idempotent.
                if let Some((prev_id, prev_top_page)) = prev_body_row {
                    let this_top = table_top_in_strip + row.y_top + accum_offset;
                    let this_top_page = (this_top / content_height).floor() as i64;
                    // Will this row land on a later fragment than the
                    // predecessor's top? Either its top already sits on a
                    // later fragment, OR it fits but straddles — in which
                    // case the geometric splitter (below) will bounce it
                    // to the next fragment, stranding the predecessor. We
                    // anticipate that bounce so `avoid` keeps the pair
                    // together instead of letting the splitter split them.
                    let this_bot = this_top + row.height;
                    let this_bot_page =
                        ((this_bot - 1e-3).max(0.0) / content_height).floor() as i64;
                    let this_will_straddle =
                        this_bot_page > this_top_page && row.height <= content_height;
                    let this_page = if this_will_straddle {
                        this_top_page + 1
                    } else {
                        this_top_page
                    };
                    let prev_box = layout.rows.get(&prev_id).copied();
                    let prev_y_top = prev_box.map_or(0.0, |r| r.y_top);
                    let prev_h = prev_box.map_or(0.0, |r| r.height);
                    // The predecessor's CURRENT top in the strip (it
                    // carries `accum_offset` too — siblings share the
                    // accumulator until a bounce).
                    let prev_top = table_top_in_strip + prev_y_top + accum_offset;
                    let prev_frag_top = prev_top_page as f32 * content_height;
                    let prev_at_fresh_top = (prev_top - prev_frag_top).abs() < 1e-3;
                    if this_page > prev_top_page
                        && !prev_at_fresh_top
                        && row.height <= content_height
                        && prev_h <= content_height
                    {
                        // Pull the predecessor to the next fragment top,
                        // dragging this row (and everything after) along.
                        let next_frag_top = (prev_top_page as f32 + 1.0) * content_height;
                        let extra = next_frag_top - prev_top + header_h;
                        if extra > 0.0 {
                            accum_offset += extra;
                            // Rewrite the predecessor's recorded offset so
                            // it travels forward with this row.
                            out.insert(prev_id, accum_offset);
                        }
                    }
                }
            }
        }
        let shifted_top = table_top_in_strip + row.y_top + accum_offset;
        let shifted_bottom = shifted_top + row.height;
        let top_page = (shifted_top / content_height).floor() as i64;
        // Issue 88 — body rows must leave `footer_h` at the bottom of
        // the page for the replayed tfoot. Tfoot rows themselves and
        // header rows do not pay this tax (the footer rows ARE the
        // strip; the header rows are pinned to the natural y_top in
        // the first emission and replayed elsewhere). The effective
        // bottom for the break check is `(top_page+1) * content_height
        // − footer_h` for body rows.
        let body_reservation = if is_header || is_footer {
            0.0
        } else {
            footer_h
        };
        let effective_page_bottom = (top_page as f32 + 1.0) * content_height - body_reservation;
        // Issue 340 — the final row's break band includes the bottom
        // caption when present AND when row + caption still fit a
        // page together; otherwise fall back to the row-only check
        // (the caption's lines flow across the edge). The `> 0.0`
        // gate keeps every caption-free table's arithmetic untouched.
        let caption_ext = if Some(*row_id) == last_row_id
            && bottom_caption_ext > 0.0
            && row.height + bottom_caption_ext <= content_height
        {
            bottom_caption_ext
        } else {
            0.0
        };
        let band_bottom = if caption_ext > 0.0 {
            shifted_bottom + caption_ext
        } else {
            shifted_bottom
        };
        let bot_page = ((band_bottom - 1e-3).max(0.0) / content_height).floor() as i64;
        let straddles_natural = bot_page > top_page;
        let straddles_reserved = band_bottom > effective_page_bottom + 1e-3;
        if !is_header && (straddles_natural || straddles_reserved) && row.height <= content_height {
            // Row would straddle a page boundary (either the natural
            // page edge, or the tfoot-reserved boundary) and fits on a
            // fresh page — advance to the next page top, and reserve
            // space for the repeated header at that page's top.
            let next_page_top = (top_page as f32 + 1.0) * content_height;
            let extra = next_page_top - shifted_top + header_h;
            if extra > 0.0 {
                accum_offset += extra;
            }
        }
        out.insert(*row_id, accum_offset);
        // Issue 376 — record this row's trailing-edge break disposition
        // for the next iteration's boundary check. Header rows are
        // pinned/replayed and never act as the "previous body row", so
        // they leave `prev_break_after` untouched (and don't mark
        // `seen_body_row`). A body / footer row's `break-after: page`
        // here drives the NEXT row's forced break-before; if it is the
        // LAST row, no next iteration runs so no trailing blank page is
        // created (the guard the spec calls out).
        if !is_header {
            prev_break_after = row.break_after;
            seen_body_row = true;
            // Record this row's id + the fragment its (post-bounce) top
            // landed on, for the next iteration's avoid keep-together.
            let final_top = table_top_in_strip + row.y_top + accum_offset;
            let final_top_page = (final_top / content_height).floor() as i64;
            prev_body_row = Some((*row_id, final_top_page));
        }
    }
    out
}

impl TableLayout {
    /// Convenience: look up a row's top-y (relative to wrapper) by id.
    #[must_use]
    pub fn row_y_for(&self, row_id: BoxId) -> Option<f32> {
        self.rows.get(&row_id).map(|r| r.y_top)
    }
}

// ---------------------------------------------------------------------------
// Tests — Issue 60.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inline::{BundledFontProvider, EngineInlineMeasurer};
    use otisk_box_tree::build;
    use otisk_dom::parse_html;
    use otisk_style::computed::tree::{cascade_with_ua, compute_tree, ComputeOptions};
    use otisk_style::css::parse::parse_stylesheet;

    /// Drive the full cascade → box-tree → table-layout chain and
    /// return the first table's layout (or `None`). Used by the tests
    /// below so each `#[test]` is a single line.
    fn layout_first_table(html: &str, css: &str, available_width: f32) -> Option<TableLayout> {
        let doc = parse_html(html);
        let author = parse_stylesheet(css);
        let matched = cascade_with_ua(&doc, &author);
        let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
        let arena = build(&doc, &styles);
        let provider = BundledFontProvider::new();
        let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
        let layouts = compute_table_layouts(&arena, available_width, &mut measurer);
        layouts.into_iter().next()
    }

    #[test]
    fn colspan_two_cell_width_equals_sum_of_two_columns() {
        let html = "<table>\
                      <tr><td colspan=\"2\">Header</td></tr>\
                      <tr><td>A</td><td>B</td></tr>\
                    </table>";
        let css = "table { border-spacing: 0; }";
        let tl = layout_first_table(html, css, 400.0).expect("table layout");
        // The first row's only cell is the colspan=2 header. Walk
        // `cells` looking for the cell with `colspan == 2`.
        let (_, spanning) = tl
            .cells
            .iter()
            .find(|(_, c)| c.colspan == 2)
            .expect("colspan=2 cell present");
        // The two regular cells in row 2 give us the column widths.
        let mut row2_widths: Vec<f32> = tl
            .cells
            .iter()
            .filter(|(_, c)| c.colspan == 1)
            .map(|(_, c)| c.w)
            .collect();
        row2_widths.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let sum: f32 = row2_widths.iter().sum::<f32>();
        // The spanning cell's width must equal `col[0] + col[1]`
        // (border-spacing: 0) within float epsilon.
        assert!(
            (spanning.w - sum).abs() < 0.5,
            "colspan=2 cell width {} should equal sum of column widths {} (cols: {:?})",
            spanning.w,
            sum,
            row2_widths,
        );
    }

    #[test]
    fn colspan_two_cell_width_includes_internal_border_spacing() {
        let html = "<table>\
                      <tr><td colspan=\"2\">Header</td></tr>\
                      <tr><td>A</td><td>B</td></tr>\
                    </table>";
        let css = "table { border-spacing: 8pt; }";
        let tl = layout_first_table(html, css, 400.0).expect("table layout");
        let (_, spanning) = tl
            .cells
            .iter()
            .find(|(_, c)| c.colspan == 2)
            .expect("colspan=2 cell present");
        let row2: Vec<f32> = tl
            .cells
            .iter()
            .filter(|(_, c)| c.colspan == 1)
            .map(|(_, c)| c.w)
            .collect();
        let sum: f32 = row2.iter().sum::<f32>();
        // Width should be sum of cols PLUS the one internal 8pt
        // spacing the cell now subsumes.
        assert!(
            (spanning.w - sum - 8.0).abs() < 0.5,
            "colspan=2 cell {} should equal col sum {} + 8pt internal spacing",
            spanning.w,
            sum,
        );
    }

    #[test]
    fn rowspan_three_cell_height_equals_sum_of_three_rows() {
        let html = "<table>\
                      <tr><td rowspan=\"3\">Tall</td><td>r1</td></tr>\
                      <tr><td>r2</td></tr>\
                      <tr><td>r3</td></tr>\
                    </table>";
        let css = "table { border-spacing: 0; }";
        let tl = layout_first_table(html, css, 400.0).expect("table layout");
        let (_, spanning) = tl
            .cells
            .iter()
            .find(|(_, c)| c.rowspan == 3)
            .expect("rowspan=3 cell present");
        // Three rows in `rows`; their heights must sum (within
        // epsilon) to the spanning cell's height.
        let mut heights: Vec<f32> = tl.rows.values().map(|r| r.height).collect();
        heights.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let sum: f32 = heights.iter().sum();
        assert_eq!(heights.len(), 3, "expected three rows in the layout");
        assert!(
            (spanning.h - sum).abs() < 0.5,
            "rowspan=3 cell height {} should equal sum of row heights {}",
            spanning.h,
            sum,
        );
    }

    #[test]
    fn issue341_rowspan_overrun_clamps_to_real_rows() {
        // Issue 341 — a cell declaring `rowspan="5"` in a 2-row table
        // (invalid but common HTML; §4.9.11 clips the span to the
        // rows that exist). Pre-fix the excess divisor used the
        // declared span (5) while only the 2 real rows received the
        // increment, so the spanned rows summed to 2/5 of the cell's
        // demand and the content painted past the cell box. Pin the
        // clamp by comparing against a control table with the same
        // content and the correct `rowspan="2"`: row heights and the
        // spanning cell's box must be identical.
        //
        // Column widths are declared via `<col>` so the spanner's
        // column (60pt) wraps its text to 3 lines and the second
        // column (40pt) holds `x` / `y` on a single line — sizing a
        // column to exactly its min-content trips an unrelated
        // line-breaker quirk at `available == word advance` that
        // would mask the demand here.
        let html_overrun = "<table>\
                      <colgroup><col class=\"c1\"><col class=\"c2\"></colgroup>\
                      <tr><td rowspan=\"5\">tall tall tall tall tall tall tall tall</td>\
                      <td>x</td></tr>\
                      <tr><td>y</td></tr>\
                    </table>";
        let html_control = "<table>\
                      <colgroup><col class=\"c1\"><col class=\"c2\"></colgroup>\
                      <tr><td rowspan=\"2\">tall tall tall tall tall tall tall tall</td>\
                      <td>x</td></tr>\
                      <tr><td>y</td></tr>\
                    </table>";
        let css = "table { border-spacing: 0; } col.c1 { width: 60pt; } col.c2 { width: 40pt; }";
        let tl = layout_first_table(html_overrun, css, 400.0).expect("table layout");
        let tl_ctl = layout_first_table(html_control, css, 400.0).expect("control layout");
        assert_eq!(tl.rows.len(), 2, "two real rows");

        let (_, spanning) = tl
            .cells
            .iter()
            .find(|(_, c)| c.rowspan == 5)
            .expect("rowspan=5 cell present");
        let (_, control) = tl_ctl
            .cells
            .iter()
            .find(|(_, c)| c.rowspan == 2)
            .expect("rowspan=2 control cell present");
        // The overrunning span must behave exactly as if clamped to
        // the 2 real rows: same cell box, same per-row heights.
        assert!(
            (spanning.h - control.h).abs() < 0.01,
            "rowspan=5 cell height {} must match the clamped rowspan=2 control {}",
            spanning.h,
            control.h,
        );
        let mut hs: Vec<f32> = tl.rows.values().map(|r| r.height).collect();
        let mut hs_ctl: Vec<f32> = tl_ctl.rows.values().map(|r| r.height).collect();
        hs.sort_by(|a, b| a.partial_cmp(b).unwrap());
        hs_ctl.sort_by(|a, b| a.partial_cmp(b).unwrap());
        for (h, h_ctl) in hs.iter().zip(&hs_ctl) {
            assert!(
                (h - h_ctl).abs() < 0.01,
                "row heights must match the clamped control: {hs:?} vs {hs_ctl:?}",
            );
        }
        // Guard: the spanning content really wraps to ≥ 3 lines at
        // the 60pt column (otherwise there is no excess to distribute
        // and the comparisons above pin nothing). A single-line `x`
        // table at the same 40pt column calibrates the line height.
        let tl_one = layout_first_table(
            "<table><colgroup><col class=\"c2\"></colgroup>\
             <tr><td>x</td></tr></table>",
            css,
            400.0,
        )
        .expect("single-line reference layout");
        let one_line: f32 = tl_one.rows.values().map(|r| r.height).sum();
        assert!(
            spanning.h > 2.5 * one_line,
            "spanning cell {} must demand more than the 2 single-line rows ({}/line)",
            spanning.h,
            one_line,
        );
        // The spanned rows absorb the full demand: their sum equals
        // the spanning cell's box height (border-spacing: 0)…
        let sum: f32 = hs.iter().sum();
        assert!(
            (spanning.h - sum).abs() < 0.01,
            "rowspan=5 cell height {} should equal sum of the 2 real row heights {}",
            spanning.h,
            sum,
        );
        // …and nothing paints below the wrapper rect.
        assert!(
            spanning.y + spanning.h <= tl.height + 0.01,
            "cell bottom {} must not pass the table height {}",
            spanning.y + spanning.h,
            tl.height,
        );
    }

    #[test]
    fn issue341_rowspan_overrun_internal_spacing_uses_real_rows() {
        // Issue 341 — same overrun with `border-spacing: 8pt`. The
        // demand deduction must count only the internal spacings that
        // exist between the REAL rows (1 gap for 2 rows), not the
        // declared span's 4 gaps — pre-fix the over-deduction shrank
        // the demand by 3 × 8pt on top of the wrong divisor.
        let html_overrun = "<table>\
                      <colgroup><col class=\"c1\"><col class=\"c2\"></colgroup>\
                      <tr><td rowspan=\"5\">tall tall tall tall tall tall tall tall</td>\
                      <td>x</td></tr>\
                      <tr><td>y</td></tr>\
                    </table>";
        let html_control = "<table>\
                      <colgroup><col class=\"c1\"><col class=\"c2\"></colgroup>\
                      <tr><td rowspan=\"2\">tall tall tall tall tall tall tall tall</td>\
                      <td>x</td></tr>\
                      <tr><td>y</td></tr>\
                    </table>";
        let css = "table { border-spacing: 8pt; } col.c1 { width: 60pt; } col.c2 { width: 40pt; }";
        let tl = layout_first_table(html_overrun, css, 400.0).expect("table layout");
        let tl_ctl = layout_first_table(html_control, css, 400.0).expect("control layout");
        let (_, spanning) = tl
            .cells
            .iter()
            .find(|(_, c)| c.rowspan == 5)
            .expect("rowspan=5 cell present");
        let (_, control) = tl_ctl
            .cells
            .iter()
            .find(|(_, c)| c.rowspan == 2)
            .expect("rowspan=2 control cell present");
        assert!(
            (spanning.h - control.h).abs() < 0.01,
            "rowspan=5 cell height {} must match the clamped rowspan=2 control {}",
            spanning.h,
            control.h,
        );
        // Cell box = sum of the 2 real rows + the ONE internal 8pt
        // spacing the cell subsumes.
        let sum: f32 = tl.rows.values().map(|r| r.height).sum();
        assert!(
            (spanning.h - sum - 8.0).abs() < 0.01,
            "rowspan=5 cell {} should equal real-row sum {} + one 8pt internal spacing",
            spanning.h,
            sum,
        );
        assert!(
            spanning.y + spanning.h <= tl.height + 0.01,
            "cell bottom {} must not pass the table height {}",
            spanning.y + spanning.h,
            tl.height,
        );
    }

    #[test]
    fn no_thead_means_no_repetition_metadata() {
        let html = "<table><tr><td>A</td><td>B</td></tr></table>";
        let css = "table { border-spacing: 0; }";
        let tl = layout_first_table(html, css, 400.0).expect("table layout");
        assert!(tl.thead_rows.is_empty(), "no thead → empty thead_rows");
        assert_eq!(tl.thead_height, 0.0);
    }

    #[test]
    fn thead_height_is_positive_when_thead_present() {
        let html = "<table>\
                      <thead><tr><th>H1</th><th>H2</th></tr></thead>\
                      <tbody><tr><td>A</td><td>B</td></tr></tbody>\
                    </table>";
        let css = "table { border-spacing: 0; }";
        let tl = layout_first_table(html, css, 400.0).expect("table layout");
        assert_eq!(tl.thead_rows.len(), 1, "exactly one header row");
        assert!(
            tl.thead_height > 0.0,
            "thead_height must be positive, got {}",
            tl.thead_height,
        );
    }

    // -----------------------------------------------------------------
    // Issue 88 — `<tfoot>` page-bottom repetition: layout metadata.
    // -----------------------------------------------------------------

    #[test]
    fn issue88_no_tfoot_means_no_repetition_metadata() {
        let html = "<table>\
                      <thead><tr><th>H</th></tr></thead>\
                      <tbody><tr><td>A</td></tr></tbody>\
                    </table>";
        let css = "table { border-spacing: 0; }";
        let tl = layout_first_table(html, css, 400.0).expect("table layout");
        assert!(tl.tfoot_rows.is_empty(), "no tfoot → empty tfoot_rows");
        assert_eq!(tl.tfoot_height, 0.0);
    }

    #[test]
    fn issue88_tfoot_height_is_positive_when_tfoot_present() {
        let html = "<table>\
                      <thead><tr><th>H1</th><th>H2</th></tr></thead>\
                      <tbody><tr><td>A</td><td>B</td></tr></tbody>\
                      <tfoot><tr><td>F1</td><td>F2</td></tr></tfoot>\
                    </table>";
        let css = "table { border-spacing: 0; }";
        let tl = layout_first_table(html, css, 400.0).expect("table layout");
        assert_eq!(tl.tfoot_rows.len(), 1, "exactly one footer row");
        assert!(
            tl.tfoot_height > 0.0,
            "tfoot_height must be positive, got {}",
            tl.tfoot_height,
        );
    }

    #[test]
    fn issue88_tfoot_rows_are_the_trailing_rows_of_row_order() {
        // CSS 2.1 §17.5 mandates header → body → footer order, even
        // though the source-order places `<tfoot>` BEFORE `<tbody>`
        // here. `row_order` reflects the rendered order, and the
        // footer rows MUST be the trailing entries.
        let html = "<table>\
                      <thead><tr><th>H</th></tr></thead>\
                      <tfoot><tr><td>F</td></tr></tfoot>\
                      <tbody>\
                        <tr><td>r1</td></tr>\
                        <tr><td>r2</td></tr>\
                      </tbody>\
                    </table>";
        let css = "table { border-spacing: 0; }";
        let tl = layout_first_table(html, css, 400.0).expect("table layout");
        assert_eq!(tl.row_order.len(), 4, "1 thead + 2 body + 1 tfoot");
        assert_eq!(tl.tfoot_rows.len(), 1);
        // Tfoot row must be the LAST entry in `row_order`.
        assert_eq!(
            tl.tfoot_rows[0],
            *tl.row_order.last().unwrap(),
            "tfoot must occupy the trailing position of row_order",
        );
    }

    #[test]
    fn cells_iter_in_boxid_order_is_deterministic() {
        let html = "<table>\
                      <tr><td colspan=\"2\">H</td></tr>\
                      <tr><td rowspan=\"2\">L</td><td>r2c2</td></tr>\
                      <tr><td>r3c2</td></tr>\
                    </table>";
        let css = "table { border-spacing: 0; }";
        let a = layout_first_table(html, css, 400.0).expect("layout a");
        let b = layout_first_table(html, css, 400.0).expect("layout b");
        // Byte-equal input must yield byte-equal cell placements.
        let ka: Vec<_> = a.cells.iter().collect();
        let kb: Vec<_> = b.cells.iter().collect();
        assert_eq!(ka.len(), kb.len());
        for ((ka_id, ka_c), (kb_id, kb_c)) in ka.iter().zip(kb.iter()) {
            assert_eq!(ka_id, kb_id);
            assert_eq!(ka_c, kb_c);
        }
    }

    // -----------------------------------------------------------------
    // Issue 61 — collapsed-border tests.
    // -----------------------------------------------------------------

    /// Count the visible (non-hidden, positive-width) edges in a
    /// resolved [`CollapsedEdges`] grid.
    fn count_visible_edges(edges: &CollapsedEdges) -> (usize, usize) {
        let h: usize = edges
            .horizontals
            .iter()
            .flat_map(|row| row.iter())
            .filter(|s| s.as_ref().is_some_and(|e| e.is_visible()))
            .count();
        let v: usize = edges
            .verticals
            .iter()
            .flat_map(|row| row.iter())
            .filter(|s| s.as_ref().is_some_and(|e| e.is_visible()))
            .count();
        (h, v)
    }

    #[test]
    fn issue61_separate_mode_has_no_collapsed_edges() {
        let html = "<table>\
                      <tr><td>A</td><td>B</td></tr>\
                      <tr><td>C</td><td>D</td></tr>\
                    </table>";
        // Default `border-collapse: separate` — `collapsed_edges`
        // must remain `None` so the WASM-parity baseline (no table
        // fixtures in collapse mode) stays byte-identical.
        let css = "table { border-spacing: 2pt; } td { border: 1pt solid black; }";
        let tl = layout_first_table(html, css, 400.0).expect("layout");
        assert!(
            tl.collapsed_edges.is_none(),
            "border-collapse: separate must not emit collapsed_edges"
        );
    }

    #[test]
    fn issue61_three_by_three_produces_four_h_and_four_v_edges() {
        // CSS 2.1 §17.6.2.1 — a 3×3 grid with `border-collapse:
        // collapse; border: 1pt solid black` on each cell produces
        // `(M+1) = 4` horizontal-edge rows and `(N+1) = 4` vertical-
        // edge columns. With no `border-style: hidden` anywhere all
        // 4×3 + 3×4 = 24 cell-edge slots paint. The spec assertion in
        // the issue brief says "4 horizontal edges and 4 vertical
        // edges (no duplicates)" — that's the per-strip count
        // (`M+1` and `N+1` respectively).
        let html = "<table>\
                      <tr><td>A</td><td>B</td><td>C</td></tr>\
                      <tr><td>D</td><td>E</td><td>F</td></tr>\
                      <tr><td>G</td><td>H</td><td>I</td></tr>\
                    </table>";
        let css = "table { border-collapse: collapse; } \
                   td { border: 1pt solid black; }";
        let tl = layout_first_table(html, css, 400.0).expect("layout");
        let edges = tl.collapsed_edges.as_ref().expect("collapsed_edges Some");
        // Grid dimensions.
        assert_eq!(edges.horizontals.len(), 4, "M+1 = 4 horizontal-edge rows");
        assert_eq!(edges.verticals.len(), 3, "M = 3 vertical-edge rows");
        for row in &edges.horizontals {
            assert_eq!(row.len(), 3, "N = 3 columns per horizontal-edge row");
        }
        for row in &edges.verticals {
            assert_eq!(row.len(), 4, "N+1 = 4 columns per vertical-edge row");
        }
        // No duplicates: every (row, col) slot resolves to at most
        // one CollapsedEdge. `is_visible()` count is the per-slot
        // total, NOT per-stroke (a long horizontal stroke is N
        // separate slots that share the same y).
        let (h_count, v_count) = count_visible_edges(edges);
        assert_eq!(h_count, 4 * 3, "every horizontal slot paints");
        assert_eq!(v_count, 3 * 4, "every vertical slot paints");
    }

    #[test]
    fn issue61_widest_wins_with_color_of_widest() {
        // CSS 2.1 §17.6.2.1 — adjacent cells with
        // `border-bottom: 2pt solid red` and `border-top: 1pt solid
        // blue` produce a single edge of width 2pt with the red
        // colour. We assert (a) the shared horizontal edge between
        // row 0 and row 1 of column 0 wins width = 2.0 and
        // (b) the colour is the red one (rgb 255,0,0).
        let html = "<table>\
                      <tr><td class=\"r1\">A</td></tr>\
                      <tr><td class=\"r2\">B</td></tr>\
                    </table>";
        let css = "table { border-collapse: collapse; } \
                   .r1 { border-bottom: 2pt solid rgb(255, 0, 0); } \
                   .r2 { border-top: 1pt solid rgb(0, 0, 255); }";
        let tl = layout_first_table(html, css, 400.0).expect("layout");
        let edges = tl.collapsed_edges.as_ref().expect("collapsed_edges Some");
        // The shared edge sits at horizontals[1][0] — between rows 0
        // and 1 of column 0.
        let edge = edges.horizontals[1][0]
            .as_ref()
            .expect("shared edge present");
        assert!(
            (edge.width - 2.0).abs() < 1e-3,
            "widest contributor wins: {} should be 2.0",
            edge.width,
        );
        // Issue 122 — `CollapsedEdge.color` widened from `Rgb` to typed
        // `Color`. The cascade still resolves a plain `rgb(255, 0, 0)`
        // to `Color::Rgb(255, 0, 0)`, so collapse via `to_rgb_fallback`
        // for the byte-triple assertion (matches the pattern in
        // `page::tests`).
        let rgb = edge.color.to_rgb_fallback();
        assert_eq!(rgb.r, 255, "winner's red component");
        assert_eq!(rgb.g, 0);
        assert_eq!(rgb.b, 0);
    }

    #[test]
    fn issue61_hidden_style_suppresses_edge_completely() {
        // CSS 2.1 §17.6.2.1 — `border-style: hidden` on ANY
        // contributor short-circuits the merge: the resulting edge
        // paints nothing, even if the other side has a thick solid
        // border. We use a 1×2 grid (one row, two columns) and make
        // the left cell's right border `hidden` while the right
        // cell's left border is `5pt solid black`. The expected
        // result: no visible edge between them.
        let html = "<table>\
                      <tr><td class=\"l\">A</td><td class=\"r\">B</td></tr>\
                    </table>";
        let css = "table { border-collapse: collapse; } \
                   .l { border-right: 1pt hidden black; } \
                   .r { border-left: 5pt solid black; }";
        let tl = layout_first_table(html, css, 400.0).expect("layout");
        let edges = tl.collapsed_edges.as_ref().expect("collapsed_edges Some");
        // verticals[0][1] — between col 0 and col 1 on row 0.
        let slot = &edges.verticals[0][1];
        // It MAY be Some (with Hidden marker) or None — either is
        // valid. What matters: it must NOT be visible.
        if let Some(e) = slot {
            assert!(
                !e.is_visible(),
                "hidden contributor must suppress paint, got width={} style={:?}",
                e.width,
                e.style
            );
            assert_eq!(e.width, 0.0);
        }
    }

    #[test]
    fn issue61_border_spacing_ignored_in_collapse_mode() {
        // CSS 2.1 §17.6.2 ¶2 — "border-spacing is ignored when
        // border-collapse is collapse". We compare two layouts of
        // the same 2x2 table:
        //   * `border-collapse: separate; border-spacing: 8pt`
        //   * `border-collapse: collapse;  border-spacing: 8pt`
        // The collapse layout's first cell sits at x = 0 (no
        // leading spacing); the separate one sits at x = 8pt.
        let html = "<table><tr><td>A</td><td>B</td></tr></table>";
        let css_sep = "table { border-collapse: separate; border-spacing: 8pt; }";
        let css_col = "table { border-collapse: collapse;  border-spacing: 8pt; }";
        let tl_sep = layout_first_table(html, css_sep, 400.0).expect("sep");
        let tl_col = layout_first_table(html, css_col, 400.0).expect("col");
        let first_sep = tl_sep
            .cells
            .values()
            .min_by(|a, b| a.x.partial_cmp(&b.x).unwrap())
            .unwrap();
        let first_col = tl_col
            .cells
            .values()
            .min_by(|a, b| a.x.partial_cmp(&b.x).unwrap())
            .unwrap();
        assert!(
            (first_sep.x - 8.0).abs() < 0.5,
            "separate: first cell x ≈ 8.0pt (one leading spacing), got {}",
            first_sep.x,
        );
        assert!(
            first_col.x.abs() < 0.5,
            "collapse: border-spacing ignored, first cell x ≈ 0.0, got {}",
            first_col.x,
        );
    }

    #[test]
    fn issue61_table_border_contributes_to_outer_edges_only() {
        // CSS 2.1 §17.6.2.1 — `border-*` on the wrapper contributes
        // only to the **outer** edges of the grid. Inner edges are
        // determined exclusively by cell-side borders. We use a
        // 2×2 table with `border: 3pt solid green` on the table
        // and no borders on cells. The four outer edge strips paint;
        // the inner edges resolve to no-contribution and produce
        // `None` slots.
        let html = "<table>\
                      <tr><td>A</td><td>B</td></tr>\
                      <tr><td>C</td><td>D</td></tr>\
                    </table>";
        let css = "table { border-collapse: collapse; \
                           border: 3pt solid rgb(0, 200, 0); }";
        let tl = layout_first_table(html, css, 400.0).expect("layout");
        let edges = tl.collapsed_edges.as_ref().expect("collapsed_edges Some");
        // Outer top row (horizontals[0][*]) must all be visible 3pt.
        for edge in &edges.horizontals[0][..2] {
            let e = edge.as_ref().expect("outer top");
            assert!(e.is_visible());
            assert!((e.width - 3.0).abs() < 1e-3);
            // Issue 122 — `CollapsedEdge.color` is typed `Color`; collapse
            // via `to_rgb_fallback` for the byte-triple assertion.
            let rgb = e.color.to_rgb_fallback();
            assert_eq!(rgb.g, 200, "green wrapper border");
        }
        // Inner horizontal row (horizontals[1][*]) must NOT paint.
        for edge in &edges.horizontals[1][..2] {
            assert!(
                edge.as_ref().is_none_or(|e| !e.is_visible()),
                "inner horizontal edge between rows must not paint",
            );
        }
        // Outer left column (verticals[*][0]) all 3pt visible.
        for row in &edges.verticals[..2] {
            let e = row[0].as_ref().expect("outer left");
            assert!(e.is_visible());
            assert!((e.width - 3.0).abs() < 1e-3);
        }
        // Outer right column (verticals[*][2]) all 3pt visible.
        for row in &edges.verticals[..2] {
            let e = row[2].as_ref().expect("outer right");
            assert!(e.is_visible());
        }
    }

    #[test]
    fn issue61_style_rank_tiebreak_double_beats_solid_at_equal_width() {
        // CSS 2.1 §17.6.2.1 ¶3 — when widths tie, `double > solid`.
        // Two adjacent cells: one with `border-top: 2pt double` and
        // the other with `border-bottom: 2pt solid`. The merged edge
        // must come out as `double`.
        let html = "<table>\
                      <tr><td class=\"top\">A</td></tr>\
                      <tr><td class=\"bot\">B</td></tr>\
                    </table>";
        let css = "table { border-collapse: collapse; } \
                   .top { border-bottom: 2pt solid black; } \
                   .bot { border-top: 2pt double black; }";
        let tl = layout_first_table(html, css, 400.0).expect("layout");
        let edges = tl.collapsed_edges.as_ref().expect("collapsed_edges Some");
        let edge = edges.horizontals[1][0]
            .as_ref()
            .expect("shared edge present");
        // `double` (rank 8) beats `solid` (rank 7).
        assert!(
            matches!(edge.style, BorderStyle::Double),
            "double should win style tiebreak, got {:?}",
            edge.style
        );
    }

    #[test]
    fn issue61_collapsed_edges_are_deterministic() {
        // Byte-equal input ⇒ byte-equal edge resolution. The order
        // tiebreak makes this an explicit invariant: two renders
        // must produce identical edge grids.
        let html = "<table>\
                      <tr><td>A</td><td>B</td></tr>\
                      <tr><td>C</td><td>D</td></tr>\
                    </table>";
        let css = "table { border-collapse: collapse; } \
                   td { border: 0.5pt solid rgb(120, 120, 120); }";
        let a = layout_first_table(html, css, 400.0).expect("a");
        let b = layout_first_table(html, css, 400.0).expect("b");
        let ea = a.collapsed_edges.as_ref().unwrap();
        let eb = b.collapsed_edges.as_ref().unwrap();
        assert_eq!(ea.horizontals.len(), eb.horizontals.len());
        for (ra, rb) in ea.horizontals.iter().zip(eb.horizontals.iter()) {
            assert_eq!(ra, rb);
        }
        for (ra, rb) in ea.verticals.iter().zip(eb.verticals.iter()) {
            assert_eq!(ra, rb);
        }
    }

    // -----------------------------------------------------------------
    // Issue 89 — collapsed-edge styling (hidden / dashed / dotted /
    // double / rounded outer corners). The behavioural surface lives in
    // `crate::page::assemble`; here we pin the underlying edge-grid
    // invariants the emit code relies on.
    // -----------------------------------------------------------------

    #[test]
    fn issue89_hidden_suppresses_outer_edge_propagation() {
        // CSS 2.1 §17.6.1 ¶2 — `border-style: hidden` on a cell border
        // suppresses both the per-edge resolution AND the outer-border
        // propagation at that edge. Setup: a 2×2 table with a 3pt solid
        // wrapper border (which would normally propagate to every outer
        // slot) and `border-style: hidden` on the top-left cell. The
        // hidden contributor at the corner short-circuits the merge:
        // the affected outer slots (top row col 0, left column row 0)
        // resolve to `Hidden` / invisible, and the wrapper's 3pt
        // contribution at the same intersection is suppressed.
        let html = "<table>\
                      <tr><td class=\"h\">A</td><td>B</td></tr>\
                      <tr><td>C</td><td>D</td></tr>\
                    </table>";
        let css = "table { border-collapse: collapse; \
                           border: 3pt solid rgb(0, 0, 0); } \
                   .h { border: 1pt hidden black; }";
        let tl = layout_first_table(html, css, 400.0).expect("layout");
        let edges = tl.collapsed_edges.as_ref().expect("collapsed_edges");
        // Top-left horizontal slot (row 0, col 0) — `hidden` at the
        // corner suppresses the wrapper's top contribution here.
        if let Some(e) = edges.horizontals[0][0].as_ref() {
            assert!(
                !e.is_visible(),
                "hidden cell border must suppress outer top edge at corner, got width={} style={:?}",
                e.width,
                e.style
            );
        }
        // Left vertical slot at (row 0, col 0) — same suppression.
        if let Some(e) = edges.verticals[0][0].as_ref() {
            assert!(
                !e.is_visible(),
                "hidden cell border must suppress outer left edge at corner"
            );
        }
        // The other outer corner (top row col 1) is NOT touched by the
        // hidden contributor — the wrapper's 3pt black border survives.
        let other = edges.horizontals[0][1]
            .as_ref()
            .expect("non-hidden outer slot");
        assert!(other.is_visible());
        assert!(
            (other.width - 3.0).abs() < 1e-3,
            "wrapper 3pt survives away from hidden corner"
        );
    }

    #[test]
    fn issue89_dashed_style_is_preserved_in_resolved_edge() {
        // CSS 2.1 §17.6.2.1 ¶3 — when widths tie, `solid > dashed`. So
        // for a pure-dashed test we need every contributor at the slot
        // to declare dashed. A 2×1 strip with both cells declaring
        // `border-bottom: 2pt dashed black` (top cell) / `border-top:
        // 2pt dashed black` (bottom cell) merges to a single dashed
        // edge — the resolved `style` field carries `Dashed` so the
        // page-emit dispatch picks the dashed PDF path.
        let html = "<table>\
                      <tr><td class=\"t\">A</td></tr>\
                      <tr><td class=\"b\">B</td></tr>\
                    </table>";
        let css = "table { border-collapse: collapse; } \
                   .t { border-bottom: 2pt dashed rgb(0,0,0); } \
                   .b { border-top: 2pt dashed rgb(0,0,0); }";
        let tl = layout_first_table(html, css, 400.0).expect("layout");
        let edges = tl.collapsed_edges.as_ref().expect("collapsed_edges");
        let merged = edges.horizontals[1][0].as_ref().expect("shared edge");
        assert!(
            matches!(merged.style, BorderStyle::Dashed),
            "merged style must be Dashed, got {:?}",
            merged.style
        );
        assert!((merged.width - 2.0).abs() < 1e-3);
    }

    #[test]
    fn issue89_dotted_style_is_preserved_in_resolved_edge() {
        // Mirror of the dashed test for `dotted`.
        let html = "<table>\
                      <tr><td class=\"t\">A</td></tr>\
                      <tr><td class=\"b\">B</td></tr>\
                    </table>";
        let css = "table { border-collapse: collapse; } \
                   .t { border-bottom: 2pt dotted rgb(0,0,0); } \
                   .b { border-top: 2pt dotted rgb(0,0,0); }";
        let tl = layout_first_table(html, css, 400.0).expect("layout");
        let edges = tl.collapsed_edges.as_ref().expect("collapsed_edges");
        let merged = edges.horizontals[1][0].as_ref().expect("shared edge");
        assert!(
            matches!(merged.style, BorderStyle::Dotted),
            "merged style must be Dotted, got {:?}",
            merged.style
        );
    }

    #[test]
    fn issue89_double_style_is_preserved_in_resolved_edge() {
        // `border-style: double` survives the merge — the page-emit
        // path then traces two parallel strokes through the existing
        // `emit_double_segment` helper.
        let html = "<table>\
                      <tr><td class=\"t\">A</td></tr>\
                      <tr><td class=\"b\">B</td></tr>\
                    </table>";
        let css = "table { border-collapse: collapse; } \
                   .t { border-bottom: 3pt double rgb(0,0,0); } \
                   .b { border-top: 3pt double rgb(0,0,0); }";
        let tl = layout_first_table(html, css, 400.0).expect("layout");
        let edges = tl.collapsed_edges.as_ref().expect("collapsed_edges");
        let merged = edges.horizontals[1][0].as_ref().expect("shared edge");
        assert!(
            matches!(merged.style, BorderStyle::Double),
            "merged style must be Double, got {:?}",
            merged.style
        );
        assert!((merged.width - 3.0).abs() < 1e-3);
    }

    // -----------------------------------------------------------------
    // Issue 87 (60.4) — `rowspan="0"` sentinel resolution.
    // -----------------------------------------------------------------

    #[test]
    fn issue87_rowspan_zero_spans_remaining_rows_in_tbody() {
        // HTML §4.9.11 — `rowspan="0"` on the first cell of a 5-row
        // `<tbody>` spans every row in that body. The resulting
        // `CellPlacement.rowspan` must be 5 and the cell's `h` must
        // equal the sum of all five row heights.
        let html = "<table>\
                      <tbody>\
                        <tr><td rowspan=\"0\">spans</td><td>r1</td></tr>\
                        <tr><td>r2</td></tr>\
                        <tr><td>r3</td></tr>\
                        <tr><td>r4</td></tr>\
                        <tr><td>r5</td></tr>\
                      </tbody>\
                    </table>";
        let css = "table { border-spacing: 0; }";
        let tl = layout_first_table(html, css, 400.0).expect("table layout");
        // Exactly one cell should have rowspan == 5 (the sentinel
        // resolution).
        let (_, sentinel_cell) = tl
            .cells
            .iter()
            .find(|(_, c)| c.rowspan == 5)
            .expect("rowspan=0 cell resolved to rowspan=5");
        let total_row_h: f32 = tl.rows.values().map(|r| r.height).sum();
        assert_eq!(tl.rows.len(), 5, "table has 5 rows");
        assert!(
            (sentinel_cell.h - total_row_h).abs() < 0.5,
            "rowspan=0 cell height {} should equal sum of 5 row heights {}",
            sentinel_cell.h,
            total_row_h,
        );
    }

    #[test]
    fn issue87_rowspan_zero_at_last_row_spans_only_that_row() {
        // A `rowspan="0"` cell sitting in the LAST row of its
        // row-group has zero "remaining rows after this one", so the
        // sentinel resolves to `rowspan=1` (the row itself). The
        // cell's height should match a single row's height — NOT the
        // total table height.
        let html = "<table>\
                      <tbody>\
                        <tr><td>r1</td></tr>\
                        <tr><td>r2</td></tr>\
                        <tr><td rowspan=\"0\">tail</td></tr>\
                      </tbody>\
                    </table>";
        let css = "table { border-spacing: 0; }";
        let tl = layout_first_table(html, css, 400.0).expect("layout");
        // The sentinel cell should resolve to rowspan = 1.
        let sentinel = tl
            .cells
            .values()
            .find(|c| c.rowspan == 1 && c.y > 0.0)
            .expect("a rowspan=1 cell in row 2 (last row)");
        // Three rows; the sentinel's height should equal the third
        // row's height (within float epsilon).
        let row_heights: Vec<f32> = tl.rows.values().map(|r| r.height).collect();
        let max_row_h: f32 = row_heights.iter().copied().fold(0.0, f32::max);
        assert!(
            sentinel.h <= max_row_h + 0.5,
            "rowspan=0 at last row spans 1 row only: got h={}, max single-row h={}",
            sentinel.h,
            max_row_h,
        );
    }

    #[test]
    fn issue87_rowspan_zero_is_clamped_to_its_own_tbody_not_table() {
        // Multiple `<tbody>` elements — a `rowspan="0"` cell in
        // tbody A must NOT extend into tbody B. We use two tbodies
        // each with 3 rows and a `rowspan="0"` cell at the top of
        // the first. The resolved rowspan must be 3 (just tbody A's
        // rows), not 6.
        let html = "<table>\
                      <tbody>\
                        <tr><td rowspan=\"0\">A</td><td>a1</td></tr>\
                        <tr><td>a2</td></tr>\
                        <tr><td>a3</td></tr>\
                      </tbody>\
                      <tbody>\
                        <tr><td>b1</td><td>b2</td></tr>\
                        <tr><td>c1</td><td>c2</td></tr>\
                        <tr><td>d1</td><td>d2</td></tr>\
                      </tbody>\
                    </table>";
        let css = "table { border-spacing: 0; }";
        let tl = layout_first_table(html, css, 400.0).expect("layout");
        let (_, sentinel) = tl
            .cells
            .iter()
            .find(|(_, c)| c.rowspan == 3)
            .expect("rowspan=0 resolved to 3 (tbody A's row count)");
        // Confirm no cell has rowspan = 6 (i.e. the sentinel did
        // NOT leak across the tbody boundary).
        let any_six = tl.cells.values().any(|c| c.rowspan == 6);
        assert!(!any_six, "rowspan=0 must not extend across tbody boundary");
        assert_eq!(sentinel.rowspan, 3);
    }

    // -----------------------------------------------------------------
    // Issue 87 (60.5) — min-content-aware column-width correction.
    // -----------------------------------------------------------------

    #[test]
    fn issue87_min_content_floor_respected_under_narrow_colspan_split() {
        // A 10-column table with one `colspan="10"` long cell and
        // non-spanning short cells in each column. The colspan's
        // intrinsic preferred width drives the table wide; when the
        // available width is narrower than the natural width and
        // scale-down kicks in, every column must still be at least
        // as wide as its widest non-spanning cell's min-content
        // (here: the per-column "AB" cell's measured preferred
        // width).
        let html = "<table>\
                      <tr><td colspan=\"10\">a very long header cell spanning all ten columns</td></tr>\
                      <tr>\
                        <td>AB</td><td>AB</td><td>AB</td><td>AB</td><td>AB</td>\
                        <td>AB</td><td>AB</td><td>AB</td><td>AB</td><td>AB</td>\
                      </tr>\
                    </table>";
        // Force the table narrower than its natural width by
        // setting an explicit small width.
        let css = "table { border-spacing: 0; width: 200pt; }";
        let tl = layout_first_table(html, css, 400.0).expect("layout");
        // Every non-spanning cell in row 2 must have a width > 0
        // and the SUM of their widths must equal the table's
        // declared `available_for_columns` (here 200pt).
        let col1_widths: Vec<f32> = tl
            .cells
            .values()
            .filter(|c| c.colspan == 1)
            .map(|c| c.w)
            .collect();
        assert_eq!(col1_widths.len(), 10, "10 single-col cells in row 2");
        // Every column got SOME width — i.e. nothing collapsed to
        // zero. (This is the 60.5 guard.)
        for w in &col1_widths {
            assert!(
                *w > 0.0,
                "every column must have positive width after min-content correction: {:?}",
                col1_widths,
            );
        }
        // The widths should sum approximately to 200pt
        // (border-spacing is 0, so no spacing budget).
        let total: f32 = col1_widths.iter().sum();
        assert!(
            (total - 200.0).abs() < 0.5,
            "10 column widths {} sum to ~200pt, got {}",
            200.0,
            total,
        );
    }

    #[test]
    fn issue87_min_content_iteration_converges() {
        // Direct test of the iterative correction algorithm.
        // We construct a pathological-but-deterministic case:
        // - 4 columns
        // - col_min_content = [50, 50, 50, 50]
        // - col_widths     = [10, 70, 70, 50]
        // After correction every column should be >= 50 and the
        // total should remain ~200. We call the helper directly
        // and verify the iteration count is small (≤ 4).
        let mut widths = vec![10.0_f32, 70.0, 70.0, 50.0];
        let floors = vec![50.0_f32, 50.0, 50.0, 50.0];
        let declared: Vec<Option<f32>> = vec![None, None, None, None];
        let original_sum: f32 = widths.iter().sum();
        let iters = enforce_min_content_floors(&mut widths, &floors, &declared);
        assert!(
            iters <= 4,
            "expected convergence in ≤ 4 iterations, got {iters}",
        );
        for (i, w) in widths.iter().enumerate() {
            assert!(
                *w >= floors[i] - 1e-3,
                "col {} ended at {} < floor {}",
                i,
                w,
                floors[i],
            );
        }
        let new_sum: f32 = widths.iter().sum();
        assert!(
            (new_sum - original_sum).abs() < 1e-2,
            "min-content correction preserves total: {} → {}",
            original_sum,
            new_sum,
        );
    }

    #[test]
    fn issue87_min_content_correction_noop_when_already_above_floor() {
        // When every column is already at or above its floor, the
        // correction pass must converge in ZERO iterations and
        // leave the widths untouched. This is the "stable input"
        // guard against pathological floating-point drift.
        let mut widths = vec![100.0_f32, 80.0, 120.0];
        let floors = vec![40.0_f32, 50.0, 60.0];
        let declared: Vec<Option<f32>> = vec![None, None, None];
        let before = widths.clone();
        let iters = enforce_min_content_floors(&mut widths, &floors, &declared);
        assert_eq!(iters, 0, "no work needed → 0 iterations");
        assert_eq!(widths, before, "widths must be untouched");
    }

    #[test]
    fn issue87_min_content_skips_declared_columns() {
        // A column with a declared `<col width>` is pinned: the
        // correction pass must NOT touch it (neither expand below
        // floor nor donate slack). We declare col 1 = 200 and
        // verify it stays 200 even though col 0 has a deficit and
        // would otherwise pull from col 1's slack.
        let mut widths = vec![10.0_f32, 200.0, 30.0];
        let floors = vec![50.0_f32, 0.0, 0.0];
        let declared: Vec<Option<f32>> = vec![None, Some(200.0), None];
        enforce_min_content_floors(&mut widths, &floors, &declared);
        assert!(
            (widths[1] - 200.0).abs() < 1e-3,
            "declared col preserved, got {}",
            widths[1],
        );
        // Col 0 should have grown using col 2's slack (col 1 is
        // off-limits). Floor is 50; col 2 had 30 to give → col 0
        // ends ≥ 40 (10 + 30 donation), col 2 ends ≤ 0.
        assert!(
            widths[0] >= 40.0 - 1e-3,
            "col 0 should have grown via col 2's slack: {}",
            widths[0],
        );
    }

    /// Issue 340 — `caption-side: bottom` must NOT drop the caption:
    /// the placement exists, is flagged `at_bottom`, sits at/below the
    /// last row's bottom edge, and the wrapper height covers grid +
    /// caption (so the parent flow reserves room for both).
    #[test]
    fn issue_340_bottom_caption_placed_after_grid() {
        let html = "<table>\
                      <caption>CAP</caption>\
                      <tr><td>cell</td></tr>\
                    </table>";
        let css = "table { border-spacing: 0; caption-side: bottom; }";
        let tl = layout_first_table(html, css, 400.0).expect("table layout");
        let cap = tl
            .caption
            .expect("Issue 340: a bottom caption must not be dropped from TableLayout");
        assert!(cap.at_bottom, "placement must carry the bottom flag");
        assert!(cap.h > 0.0, "caption must have measured inline height");
        let last = *tl.row_order.last().expect("one row");
        let row = tl.rows[&last];
        assert!(
            cap.y >= row.y_top + row.height - 1e-3,
            "bottom caption top ({}) must sit at/below the last row's bottom ({})",
            cap.y,
            row.y_top + row.height,
        );
        assert!(
            (tl.height - (cap.y + cap.h)).abs() < 1e-3,
            "wrapper height ({}) must equal grid + caption bottom ({})",
            tl.height,
            cap.y + cap.h,
        );
        // A bottom caption must not shift the first row down (only a
        // TOP caption does) — with border-spacing 0 the grid starts
        // at the wrapper's content-box top.
        let first_row = tl.rows[&tl.row_order[0]];
        assert!(
            first_row.y_top.abs() < 1e-3,
            "first row must start at the wrapper top, got y_top={}",
            first_row.y_top,
        );
    }

    /// Issue 340 regression pin — `caption-side: top` keeps the
    /// pre-340 disposition: caption at `y = 0`, rows pushed below the
    /// caption, wrapper height = caption + grid.
    #[test]
    fn issue_340_top_caption_regression_pin() {
        let html = "<table>\
                      <caption>CAP</caption>\
                      <tr><td>cell</td></tr>\
                    </table>";
        let css = "table { border-spacing: 0; caption-side: top; }";
        let tl = layout_first_table(html, css, 400.0).expect("table layout");
        let cap = tl.caption.expect("top caption placement");
        assert!(!cap.at_bottom, "top caption must not carry the bottom flag");
        assert!(
            cap.y.abs() < 1e-3,
            "top caption sits at the wrapper top, got y={}",
            cap.y,
        );
        let first_row = tl.rows[&tl.row_order[0]];
        assert!(
            first_row.y_top >= cap.h - 1e-3,
            "first row (y_top={}) must start below the caption (h={})",
            first_row.y_top,
            cap.h,
        );
        let last = *tl.row_order.last().expect("one row");
        let row = tl.rows[&last];
        assert!(
            (tl.height - (row.y_top + row.height)).abs() < 1e-3,
            "wrapper height ({}) must end at the last row's bottom ({})",
            tl.height,
            row.y_top + row.height,
        );
    }

    /// Issue 340 — pagination: the FINAL row's break band includes a
    /// bottom caption, so when "last row + caption" would straddle a
    /// page edge they move to the next page TOGETHER (the caption is
    /// never stranded alone on a page the grid didn't reach).
    ///
    /// Setup: two ~96pt rows on a 200pt content strip. Without the
    /// caption both rows fit on page 1 (control). With a bottom
    /// caption, row 2's band (96pt row + caption) crosses the 200pt
    /// edge → row 2 takes a positive break offset.
    #[test]
    fn issue_340_bottom_caption_band_moves_last_row_with_caption() {
        let css_bottom = "table { border-spacing: 0; caption-side: bottom; }\
                          td { padding: 0; border: 0; font-size: 12pt; line-height: 8.0; }";
        let html = "<table>\
                      <caption>Below the grid</caption>\
                      <tr><td>row 1</td></tr>\
                      <tr><td>row 2</td></tr>\
                    </table>";
        let tl = layout_first_table(html, css_bottom, 500.0).expect("table layout");
        let cap = tl.caption.expect("bottom caption placement");
        assert!(cap.at_bottom);
        let content_height = 200.0_f32;
        let last = *tl.row_order.last().expect("two rows");
        let last_row = tl.rows[&last];
        // Sanity: the last row ALONE fits on page 1, but row +
        // caption crosses the page edge — exactly the band case.
        assert!(
            last_row.y_top + last_row.height <= content_height,
            "test setup: last row alone must fit page 1 (bottom={})",
            last_row.y_top + last_row.height,
        );
        assert!(
            cap.y + cap.h > content_height,
            "test setup: caption bottom ({}) must cross the page edge",
            cap.y + cap.h,
        );
        let offsets = compute_row_break_offsets(&tl, 0.0, content_height);
        assert!(
            offsets[&tl.row_order[0]].abs() < 1e-3,
            "row 1 stays on page 1",
        );
        assert!(
            offsets[&last] > 1e-3,
            "Issue 340: last row must move to page 2 together with its \
             bottom caption; got offset {}",
            offsets[&last],
        );

        // Control: the same table WITHOUT a caption keeps both rows
        // on page 1 — the band rule fires only for bottom captions.
        let html_no_cap = "<table>\
                             <tr><td>row 1</td></tr>\
                             <tr><td>row 2</td></tr>\
                           </table>";
        let css_no_cap = "table { border-spacing: 0; }\
                          td { padding: 0; border: 0; font-size: 12pt; line-height: 8.0; }";
        let tl2 = layout_first_table(html_no_cap, css_no_cap, 500.0).expect("table layout");
        let offsets2 = compute_row_break_offsets(&tl2, 0.0, content_height);
        for (rid, off) in &offsets2 {
            assert!(
                off.abs() < 1e-3,
                "control: caption-free row {rid:?} must not move, got {off}",
            );
        }
    }

    /// Issue 340 — when the last row + caption band is taller than a
    /// full page, the band extension is ignored and the row falls
    /// back to its own break rule (the caption's lines then flow
    /// across the edge — same disposition as a too-tall row).
    #[test]
    fn issue_340_bottom_caption_band_ignored_when_taller_than_page() {
        let css = "table { border-spacing: 0; caption-side: bottom; }\
                   td { padding: 0; border: 0; font-size: 12pt; line-height: 8.0; }";
        let html = "<table>\
                      <caption>Below</caption>\
                      <tr><td>row 1</td></tr>\
                    </table>";
        let tl = layout_first_table(html, css, 500.0).expect("table layout");
        let cap = tl.caption.expect("bottom caption placement");
        let last = *tl.row_order.last().expect("one row");
        let last_row = tl.rows[&last];
        // Pick a content height smaller than row + caption but larger
        // than the row alone: the band cannot fit any page, so the
        // row must NOT be pushed (it fits where it is).
        let content_height = last_row.height + cap.h * 0.5;
        assert!(last_row.height + (cap.y + cap.h - last_row.height) > content_height);
        let offsets = compute_row_break_offsets(&tl, 0.0, content_height);
        assert!(
            offsets[&last].abs() < 1e-3,
            "an unfittable band must fall back to the row-only rule; got {}",
            offsets[&last],
        );
    }

    // -----------------------------------------------------------------
    // Issue 349 — per-context available widths in the table pre-pass.
    // -----------------------------------------------------------------

    /// Issue 349 helper — like [`layout_first_table`] but returns
    /// EVERY table layout. Since Issue 350 the order is depth-first
    /// POST-order: a wrapper nested inside a block-bearing cell lands
    /// BEFORE the outer wrapper that contains it (the in-cell
    /// recursion must finish before the outer cell's sub-layout
    /// consumes the nested size). Documents without nested tables
    /// keep document pre-order (the two orders coincide).
    fn layout_all_tables(html: &str, css: &str, available_width: f32) -> Vec<TableLayout> {
        let doc = parse_html(html);
        let author = parse_stylesheet(css);
        let matched = cascade_with_ua(&doc, &author);
        let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
        let arena = build(&doc, &styles);
        let provider = BundledFontProvider::new();
        let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
        compute_table_layouts(&arena, available_width, &mut measurer)
    }

    /// Issue 349 — a `width: 100%` table inside a `width: 150pt` float
    /// resolves against the FLOAT's content width, not the page
    /// content width (the probed Prince 15 parity bug: 453.54pt in a
    /// 150pt float, 3× overflow).
    #[test]
    fn issue_349_percent_table_in_definite_float_resolves_against_float() {
        let html = r#"<div class="fl"><table><tr><td>aaa</td><td>bbb</td></tr></table></div>"#;
        let css = r#"
            .fl { float: left; width: 150pt; }
            table { width: 100%; border-collapse: collapse; }
        "#;
        let layouts = layout_all_tables(html, css, 453.54);
        assert_eq!(layouts.len(), 1, "one wrapper expected");
        assert!(
            (layouts[0].width - 150.0).abs() < 0.5,
            "Issue 349: width:100% in a 150pt float must resolve to \
             ~150pt, not the page width; got {}",
            layouts[0].width,
        );
    }

    /// Issue 349 — a `width: 100%` table inside a 200pt outer-table
    /// cell resolves against the CELL's content width (the spec's
    /// probe pin: "percent table in a 200pt cell").
    #[test]
    fn issue_349_percent_table_in_200pt_cell_resolves_against_cell() {
        let html = r#"<table class="outer"><tr><td class="oc">
            <table class="inner"><tr><td>aaa</td><td>bbb</td></tr></table>
        </td></tr></table>"#;
        let css = r#"
            .outer { width: 200pt; border-collapse: collapse; }
            .oc { padding: 0; }
            .inner { width: 100%; border-collapse: collapse; }
        "#;
        let layouts = layout_all_tables(html, css, 453.54);
        assert_eq!(layouts.len(), 2, "outer + inner wrapper expected");
        // Issue 350 — nested wrappers land FIRST (post-order); the
        // box-tree builder allocates ids bottom-up, so the inner
        // wrapper also carries the smaller BoxId.
        let inner = &layouts[0];
        let outer = &layouts[1];
        assert!(
            inner.wrapper < outer.wrapper,
            "post-order: the nested wrapper (smaller BoxId) lands first",
        );
        assert!(
            (outer.width - 200.0).abs() < 0.5,
            "outer table is 200pt; got {}",
            outer.width,
        );
        // The single cell's content width == 200pt (no padding, no
        // border, collapse mode) — the inner percent table must track
        // it instead of the 453.54pt page width.
        assert!(
            (inner.width - 200.0).abs() < 0.5,
            "Issue 349: width:100% in a 200pt cell must resolve to \
             ~200pt, not the page width; got {}",
            inner.width,
        );
    }

    /// Issue 349 — a `width: 100%` table inside a `width: 150pt`
    /// inline-block resolves against the inline-block's content width
    /// (audit probe 1c; the paint side is Issue 350 — this pins the
    /// width input 350 consumes).
    #[test]
    fn issue_349_percent_table_in_inline_block_resolves_against_it() {
        let html = r#"<span class="ib"><table><tr><td>aaa</td><td>bbb</td></tr></table></span>"#;
        let css = r#"
            .ib { display: inline-block; width: 150pt; }
            table { width: 100%; border-collapse: collapse; }
        "#;
        let layouts = layout_all_tables(html, css, 453.54);
        assert_eq!(layouts.len(), 1, "one wrapper expected");
        assert!(
            (layouts[0].width - 150.0).abs() < 0.5,
            "Issue 349: width:100% in a 150pt inline-block must resolve \
             to ~150pt, not the page width; got {}",
            layouts[0].width,
        );
    }

    /// Issue 349 — audit probe 1a′ pinned: a host column holding a tiny
    /// nested table no longer balloons to ~the page content width.
    /// `block_subtree_pref_width` used to report `available_width` for
    /// any nested wrapper, so the outer auto table's first column took
    /// ~441pt of the 453.54pt strip (probed pre-349) and starved the
    /// "yy" sibling column. With the nested table's REAL max-content
    /// width the outer table is content-sized: both columns stay tiny.
    #[test]
    fn issue_349_host_column_with_nested_table_does_not_balloon() {
        let html = r#"<table class="outer"><tr>
            <td class="oc"><table class="inner"><tr><td>x</td></tr></table></td>
            <td class="od">yy</td>
        </tr></table>"#;
        let css = r#"
            .outer { border-collapse: collapse; }
            .oc { padding: 0; }
            .inner { border-collapse: collapse; }
        "#;
        let layouts = layout_all_tables(html, css, 453.54);
        assert_eq!(layouts.len(), 2, "outer + inner wrapper expected");
        // Issue 350 — post-order: the nested wrapper is layouts[0].
        let outer = &layouts[1];
        assert!(
            outer.width < 60.0,
            "Issue 349: the auto outer table must be content-sized \
             (pre-349 it spanned ~453pt); got {}",
            outer.width,
        );
        let host_col_w = outer
            .cells
            .values()
            .map(|c| c.w)
            .fold(f32::NEG_INFINITY, f32::max);
        assert!(
            host_col_w < 40.0,
            "Issue 349: no column may balloon toward the page width \
             (pre-349 the host column was ~441pt); got max cell w = {host_col_w}",
        );
    }

    /// Issue 349 — control: a page-level table (no nested context on
    /// the walk path) keeps the pre-349 width verbatim, pinning the
    /// byte-identity claim for the existing corpus.
    #[test]
    fn issue_349_page_level_table_width_unchanged() {
        let html = r#"<table><tr><td>alpha</td><td>beta</td></tr></table>"#;
        let css = r#"table { width: 300pt; border-spacing: 0; }"#;
        let layouts = layout_all_tables(html, css, 453.54);
        assert_eq!(layouts.len(), 1);
        assert!(
            (layouts[0].width - 300.0).abs() < 0.01,
            "page-level declared width is untouched; got {}",
            layouts[0].width,
        );
    }

    /// Issue 349 — an AUTO-width float does not establish a narrower
    /// width context (CSS 2.1 §10.3.5 measures shrink-to-fit against
    /// the containing block): the table inside still resolves its
    /// `width: auto` natural width against the inherited width, and
    /// the float pre-measure (`float_block_pref_width`) reads that
    /// same preferred width to shrink the float around it.
    #[test]
    fn issue_349_float_block_pref_width_reads_nested_table() {
        let html = r#"<div class="fl"><table><tr><td>x</td></tr></table></div>"#;
        let css = r#"
            .fl { float: left; }
            table { width: 60pt; border-collapse: collapse; }
        "#;
        let doc = parse_html(html);
        let author = parse_stylesheet(css);
        let matched = cascade_with_ua(&doc, &author);
        let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
        let arena = build(&doc, &styles);
        let provider = BundledFontProvider::new();
        let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
        // The float is the first Block child under body carrying
        // `float: left` — find it by style.
        let mut float_id = None;
        for id in 0..arena.len() as u32 {
            let bid = BoxId(id);
            if let Box::Block { style, .. } = arena.get(bid) {
                if matches!(style.float, otisk_style::css::property::FloatValue::Left) {
                    float_id = Some(bid);
                    break;
                }
            }
        }
        let float_id = float_id.expect("float block present");
        let pref = float_block_pref_width(&arena, float_id, 453.54, &mut measurer);
        assert!(
            (pref - 60.0).abs() < 0.5,
            "Issue 349: the float pre-measure must report the nested \
             table's declared 60pt preferred width; got {pref}",
        );
    }

    // -----------------------------------------------------------------
    // Issue 350 — nested tables get a REAL (non-zero) leaf in the cell
    // sub-layout, and the outer row grows to fit.
    // -----------------------------------------------------------------

    /// Issue 350 — the block-bearing-cell path threads the nested
    /// wrapper's pre-computed `(w, h)` into the cell sub-layout: the
    /// wrapper's rect in `cell_subtrees` matches its own
    /// [`TableLayout`] size (pre-350: the empty `table_sizes` map
    /// collapsed it to a `(0, 0)` taffy leaf and the cell rolled up to
    /// height 0 — "nested tables render NOTHING").
    #[test]
    fn issue_350_nested_wrapper_has_real_rect_in_cell_subtree() {
        let html = r#"<table class="outer"><tr><td class="oc">
            <table class="inner"><tr><td>aaa</td><td>bbb</td></tr></table>
        </td></tr></table>"#;
        let css = r#"
            .outer { width: 200pt; border-collapse: collapse; }
            .oc { padding: 0; }
            .inner { width: 100%; border-collapse: collapse; }
        "#;
        let layouts = layout_all_tables(html, css, 453.54);
        assert_eq!(layouts.len(), 2, "outer + inner wrapper expected");
        let inner = &layouts[0];
        let outer = &layouts[1];
        assert!(inner.wrapper < outer.wrapper, "post-order expected");
        let (cell_id, subtree) = outer
            .cell_subtrees
            .iter()
            .next()
            .expect("the wrapper-bearing cell is block-bearing");
        let wrapper_rect = subtree
            .boxes
            .get(&inner.wrapper)
            .expect("Issue 350: the nested wrapper must have a sub-layout rect");
        // Taffy rounds sub-layout rects to whole points (the same
        // disposition the main tree gives top-level wrapper leaves),
        // so compare with a 1pt tolerance.
        assert!(
            (wrapper_rect.w - inner.width).abs() < 1.0 && wrapper_rect.w > 0.0,
            "nested wrapper leaf width ~= its TableLayout width \
             ({}); got {}",
            inner.width,
            wrapper_rect.w,
        );
        assert!(
            (wrapper_rect.h - inner.height).abs() < 1.0 && wrapper_rect.h > 0.0,
            "nested wrapper leaf height ~= its TableLayout height \
             ({}); got {}",
            inner.height,
            wrapper_rect.h,
        );
        // The outer cell's placement is at least as tall as the nested
        // table (pre-350: 0).
        let outer_cell = outer.cells.get(cell_id).expect("cell placement");
        assert!(
            outer_cell.h >= inner.height - 1.0,
            "outer cell height ({}) must fit the nested table ({})",
            outer_cell.h,
            inner.height,
        );
    }

    /// Issue 350 — depth-2 nesting (table in table in table): all three
    /// wrappers get layouts (innermost first), every level has a
    /// non-degenerate size, and widths shrink monotonically with the
    /// per-level cell padding.
    #[test]
    fn issue_350_depth2_nesting_layouts_all_levels() {
        let html = r#"<table class="l0"><tr><td class="c0">
            <table class="l1"><tr><td class="c1">
                <table class="l2"><tr><td class="c2">deep</td></tr></table>
            </td></tr></table>
        </td></tr></table>"#;
        let css = r#"
            .l0 { width: 200pt; border-collapse: collapse; }
            .c0 { padding: 4pt; }
            .l1 { width: 100%; border-collapse: collapse; }
            .c1 { padding: 4pt; }
            .l2 { width: 100%; border-collapse: collapse; }
        "#;
        let layouts = layout_all_tables(html, css, 453.54);
        assert_eq!(layouts.len(), 3, "three wrappers expected");
        // Post-order: innermost (smallest BoxId) first.
        assert!(
            layouts[0].wrapper < layouts[1].wrapper && layouts[1].wrapper < layouts[2].wrapper,
            "depth-first post-order expected",
        );
        let (l2, l1, l0) = (&layouts[0], &layouts[1], &layouts[2]);
        assert!(
            (l0.width - 200.0).abs() < 0.5,
            "outer is 200pt; got {}",
            l0.width,
        );
        // width:100% minus 2×4pt cell padding per level (taffy
        // rounding gives the middle level a whole-point content box).
        assert!(
            (l1.width - 192.0).abs() < 1.5,
            "level-1 resolves against the outer cell's content box \
             (~192pt); got {}",
            l1.width,
        );
        assert!(
            (l2.width - 184.0).abs() < 2.5,
            "level-2 resolves against the level-1 cell's content box \
             (~184pt); got {}",
            l2.width,
        );
        for (i, l) in [l2, l1, l0].iter().enumerate() {
            assert!(
                l.height > 0.0 && l.width > 0.0,
                "level {} must not be degenerate; got {}x{}",
                2 - i,
                l.width,
                l.height,
            );
        }
        // Heights nest: each host is at least as tall as its content.
        assert!(l1.height >= l2.height && l0.height >= l1.height);
    }

    /// Issue 350 — the outer ROW grows to the nested table's height:
    /// a 3-row nested table makes the host row (and the sibling cell
    /// sharing it) at least 3 single-row heights tall.
    #[test]
    fn issue_350_outer_row_grows_to_fit_nested_table() {
        let html = r#"<table class="outer"><tr>
            <td class="oc">
                <table class="inner">
                  <tr><td>r1</td></tr><tr><td>r2</td></tr><tr><td>r3</td></tr>
                </table>
            </td>
            <td class="od">side</td>
        </tr></table>"#;
        let css = r#"
            .outer { width: 200pt; border-collapse: collapse; }
            .oc { padding: 0; }
            .inner { width: 100%; border-collapse: collapse; }
        "#;
        let layouts = layout_all_tables(html, css, 453.54);
        assert_eq!(layouts.len(), 2);
        let inner = &layouts[0];
        let outer = &layouts[1];
        assert!(inner.wrapper < outer.wrapper, "post-order expected");
        let row = outer.rows.values().next().expect("one outer row");
        assert!(
            row.height >= inner.height - 1.0,
            "outer row height ({}) must fit the 3-row nested table \
             ({}); pre-350 the row collapsed to one text line",
            row.height,
            inner.height,
        );
        // Every cell in the row (incl. the inline-only sibling)
        // stretches to the row height.
        for cell in outer.cells.values() {
            assert!(
                cell.h >= inner.height - 1.0,
                "cell height ({}) tracks the grown row ({})",
                cell.h,
                row.height,
            );
        }
    }

    // -----------------------------------------------------------------
    // Issue 370 — CSS 2.1 §17.5.3 cell `vertical-align`.
    // -----------------------------------------------------------------

    /// Drive the full chain and return the first table's layout PLUS the
    /// arena, so the §17.5.3 tests can look each cell's computed
    /// `vertical-align` up by `BoxId` (the placement carries the
    /// resolved `dy`, not the keyword).
    fn layout_first_table_with_arena(
        html: &str,
        css: &str,
        available_width: f32,
    ) -> Option<(TableLayout, BoxArena)> {
        let doc = parse_html(html);
        let author = parse_stylesheet(css);
        let matched = cascade_with_ua(&doc, &author);
        let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
        let arena = build(&doc, &styles);
        let provider = BundledFontProvider::new();
        let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
        let layouts = compute_table_layouts(&arena, available_width, &mut measurer);
        layouts.into_iter().next().map(|tl| (tl, arena))
    }

    /// Return the `dy` of the (single) cell whose computed
    /// `vertical-align` matches `want`.
    fn cell_dy_for_valign(
        tl: &TableLayout,
        arena: &BoxArena,
        want: VerticalAlignValue,
    ) -> Option<f32> {
        tl.cells
            .iter()
            .find(|(id, _)| arena.get(**id).style().vertical_align == want)
            .map(|(_, c)| c.dy)
    }

    /// The audit geometry: a tall `<div style="height: 150pt">` cell
    /// sets a 150pt row; three short single-line siblings carry
    /// `top` / `middle` / `bottom`. The §17.5.3 shifts must satisfy
    /// `top == 0`, `middle == (row − line_h) / 2`, `bottom == row −
    /// line_h`, with `bottom == 2 × middle` exactly (linear in slack).
    /// (`<br>` does not split a cell's inline run today — Issue 66's
    /// follow-up — so the tall cell uses an explicit-height block.)
    const AUDIT_TALL: &str = "<table>\
          <colgroup>\
            <col><col><col><col>\
          </colgroup>\
          <tr>\
            <td class=\"tall\"><div style=\"height:150pt\">tall</div></td>\
            <td class=\"t\">x</td>\
            <td class=\"m\">x</td>\
            <td class=\"b\">x</td>\
          </tr>\
        </table>";
    // `table-layout: fixed` + a 400pt table → four 100pt columns, so the
    // short `x` cells get a stable, ample content width (no degenerate
    // wrapping at a sub-glyph column width).
    const AUDIT_CSS: &str = "table { border-spacing: 0; width: 400pt; table-layout: fixed; } \
         td { padding: 0; border: 0; } \
         td.t { vertical-align: top; } \
         td.m { vertical-align: middle; } \
         td.b { vertical-align: bottom; }";

    /// `vertical-align: top` keeps the pre-370 top-flush disposition
    /// (`dy == 0`) even when the cell is far shorter than its row.
    #[test]
    fn issue370_top_keeps_zero_dy() {
        let (tl, arena) =
            layout_first_table_with_arena(AUDIT_TALL, AUDIT_CSS, 400.0).expect("layout");
        let dy = cell_dy_for_valign(&tl, &arena, VerticalAlignValue::Top).expect("top cell");
        assert!(dy.abs() < 1e-3, "top cell dy {dy} must be 0");
    }

    /// `vertical-align: middle` centres the short cell's content within
    /// the 150pt row: `dy == (row − line_h) / 2`, strictly positive and
    /// exactly half the `bottom` shift (audit pins ≈ 66.8).
    #[test]
    fn issue370_middle_centres_content() {
        let (tl, arena) =
            layout_first_table_with_arena(AUDIT_TALL, AUDIT_CSS, 400.0).expect("layout");
        let m = cell_dy_for_valign(&tl, &arena, VerticalAlignValue::Middle).expect("middle cell");
        let b = cell_dy_for_valign(&tl, &arena, VerticalAlignValue::Bottom).expect("bottom cell");
        assert!(m > 1.0, "middle dy {m} must be clearly positive");
        assert!(
            (m - b / 2.0).abs() < 1e-2,
            "middle dy {m} must be exactly half of bottom dy {b}",
        );
        // 150pt row − one 12pt line (line_h ≈ 16.3) → middle ≈ 66.8.
        assert!(
            (60.0..=72.0).contains(&m),
            "middle dy {m} should land near the audit midpoint (≈ 66.8)",
        );
    }

    /// `vertical-align: bottom` pushes the short cell's content to the
    /// floor: `dy == row − line_h`, the largest of the three (audit
    /// pins ≈ 133.7).
    #[test]
    fn issue370_bottom_floors_content() {
        let (tl, arena) =
            layout_first_table_with_arena(AUDIT_TALL, AUDIT_CSS, 400.0).expect("layout");
        let b = cell_dy_for_valign(&tl, &arena, VerticalAlignValue::Bottom).expect("bottom cell");
        assert!(
            (128.0..=140.0).contains(&b),
            "bottom dy {b} should land near the audit floor (≈ 133.7)",
        );
    }

    /// top < middle < bottom strictly, same row geometry, middle exactly
    /// half of bottom.
    #[test]
    fn issue370_top_middle_bottom_ordered() {
        let (tl, arena) =
            layout_first_table_with_arena(AUDIT_TALL, AUDIT_CSS, 400.0).expect("layout");
        let t = cell_dy_for_valign(&tl, &arena, VerticalAlignValue::Top).unwrap();
        let m = cell_dy_for_valign(&tl, &arena, VerticalAlignValue::Middle).unwrap();
        let b = cell_dy_for_valign(&tl, &arena, VerticalAlignValue::Bottom).unwrap();
        assert!(t < m && m < b, "expected top {t} < middle {m} < bottom {b}");
        assert!(
            (m - b / 2.0).abs() < 1e-2,
            "middle {m} should be exactly half of bottom {b}",
        );
    }

    /// Baseline (default) with mixed first-line font sizes: the
    /// larger-font cell sets the row's max first baseline, so the
    /// smaller-font cell shifts DOWN to meet it (`dy > 0`), while the
    /// taller-baseline cell stays at `dy == 0`.
    #[test]
    fn issue370_baseline_aligns_mixed_font_sizes() {
        let html = "<table>\
                      <tr>\
                        <td class=\"big\">Big</td>\
                        <td class=\"small\">small</td>\
                      </tr>\
                    </table>";
        // No explicit vertical-align → both default to `baseline`.
        let css = "table { border-spacing: 0; } td { padding: 0; border: 0; width: 80pt; } \
                   td.big { font-size: 40pt; } \
                   td.small { font-size: 12pt; }";
        let (tl, arena) = layout_first_table_with_arena(html, css, 400.0).expect("layout");
        let big_id = *tl
            .cells
            .keys()
            .find(|id| (arena.get(**id).style().font_size - 40.0).abs() < 0.5)
            .expect("big cell");
        let small_id = *tl
            .cells
            .keys()
            .find(|id| (arena.get(**id).style().font_size - 12.0).abs() < 0.5)
            .expect("small cell");
        let big_dy = tl.cells[&big_id].dy;
        let small_dy = tl.cells[&small_id].dy;
        // The 40pt cell has the deeper first baseline → it anchors the
        // row (dy ≈ 0); the 12pt cell shifts down to align.
        assert!(
            big_dy.abs() < 0.5,
            "big-font cell anchors the row, dy {big_dy}"
        );
        assert!(
            small_dy > 1.0,
            "small-font cell shifts down to the row baseline, dy {small_dy}",
        );
    }

    /// Same-font single-line row: baseline alignment yields `dy == 0`
    /// for every cell — visually indistinguishable from the pre-370
    /// top-flush disposition (golden-stability guarantee).
    #[test]
    fn issue370_same_font_row_stays_zero_dy() {
        let html = "<table>\
                      <tr><td>aaa</td><td>bbb</td><td>ccc</td></tr>\
                    </table>";
        let css = "table { border-spacing: 0; } td { padding: 0; border: 0; width: 80pt; }";
        let (tl, arena) = layout_first_table_with_arena(html, css, 400.0).expect("layout");
        for (id, cell) in &tl.cells {
            assert!(
                cell.dy.abs() < 1e-3,
                "same-font cell {:?} must keep dy 0 (got {})",
                arena.get(*id).style().vertical_align,
                cell.dy,
            );
        }
    }

    /// Rowspan cell with `vertical-align: middle` centres its content
    /// within the FULL spanned height (`dy ≈ (spanned_h − content_h)/2`),
    /// not within a single row.
    #[test]
    fn issue370_rowspan_middle_centres_in_full_span() {
        let html = "<table>\
                      <tr>\
                        <td class=\"m\" rowspan=\"3\">x</td>\
                        <td>r1</td>\
                      </tr>\
                      <tr><td>r2</td></tr>\
                      <tr><td>r3</td></tr>\
                    </table>";
        let css = "table { border-spacing: 0; } td { padding: 0; border: 0; width: 80pt; } \
                   td.m { vertical-align: middle; }";
        let (tl, arena) = layout_first_table_with_arena(html, css, 400.0).expect("layout");
        let (_, span) = tl
            .cells
            .iter()
            .find(|(id, _)| {
                arena.get(**id).style().vertical_align == VerticalAlignValue::Middle
                    && tl.cells[id].rowspan == 3
            })
            .expect("rowspan=3 middle cell");
        // The spanned cell is 3 rows tall but its content is one line;
        // middle centres in the full span → dy ≈ (h − line)/2, which is
        // ≈ one row tall (since 3 rows of single-line content).
        let one_row = span.h / 3.0;
        let expected = (span.h - one_row) / 2.0;
        assert!(
            (span.dy - expected).abs() < one_row * 0.6,
            "rowspan middle dy {} should centre in the full {}-tall span (≈ {})",
            span.dy,
            span.h,
            expected,
        );
        assert!(
            span.dy > one_row * 0.5,
            "rowspan middle dy {} must clear a single row ({})",
            span.dy,
            one_row,
        );
    }

    // -----------------------------------------------------------------
    // Issue 374 — `table-layout: fixed` + box-sizing + table insets.
    // -----------------------------------------------------------------

    /// Sorted distinct non-spanning column widths from a layout.
    fn col_widths_sorted(tl: &TableLayout) -> Vec<f32> {
        let mut ws: Vec<f32> = tl
            .cells
            .values()
            .filter(|c| c.colspan == 1)
            .map(|c| c.w)
            .collect();
        ws.sort_by(|a, b| a.partial_cmp(b).unwrap());
        ws
    }

    #[test]
    fn issue374_fixed_300pt_two_col_splits_evenly_regardless_of_content() {
        // A fixed 300pt 2-column table: the first row has no declared
        // cell widths, so both auto columns share 300pt → 150/150 each,
        // independent of the (very lopsided) content in the rows.
        let html = "<table>\
                      <tr><td>x</td><td>x</td></tr>\
                      <tr><td>aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa</td>\
                          <td>y</td></tr>\
                    </table>";
        let css = "table { table-layout: fixed; width: 300pt; border-spacing: 0; }";
        let tl = layout_first_table(html, css, 600.0).expect("layout");
        // Two distinct first-row cells, both 150pt.
        let first_row: Vec<f32> = tl
            .cells
            .values()
            .filter(|c| (c.y - 0.0).abs() < 1e-3 && c.colspan == 1)
            .map(|c| c.w)
            .collect();
        assert_eq!(first_row.len(), 2, "two first-row cells");
        for w in &first_row {
            assert!(
                (w - 150.0).abs() < 0.5,
                "fixed 300pt/2col → 150pt columns, got {w}"
            );
        }
        assert!(
            (tl.width - 300.0).abs() < 0.5,
            "wrapper border box = 300pt, got {}",
            tl.width
        );
    }

    #[test]
    fn issue374_fixed_respects_first_row_cell_widths() {
        // First-row cell declares 80pt; the remaining 220pt go to the
        // second (auto) column. Rows beyond the first do NOT widen the
        // columns even with much wider content.
        let html = "<table>\
                      <tr><td style=\"width:80pt\">a</td><td>b</td></tr>\
                      <tr><td>wwwwwwwwwwwwwwwwwwwwww</td><td>c</td></tr>\
                    </table>";
        let css = "table { table-layout: fixed; width: 300pt; border-spacing: 0; }";
        let tl = layout_first_table(html, css, 600.0).expect("layout");
        let first_row: Vec<f32> = {
            let mut v: Vec<(f32, f32)> = tl
                .cells
                .values()
                .filter(|c| (c.y - 0.0).abs() < 1e-3 && c.colspan == 1)
                .map(|c| (c.x, c.w))
                .collect();
            v.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
            v.into_iter().map(|(_, w)| w).collect()
        };
        assert_eq!(first_row.len(), 2);
        assert!(
            (first_row[0] - 80.0).abs() < 0.5,
            "declared 80pt column, got {}",
            first_row[0]
        );
        assert!(
            (first_row[1] - 220.0).abs() < 0.5,
            "auto column gets the 220pt remainder, got {}",
            first_row[1]
        );
    }

    #[test]
    fn issue374_fixed_respects_col_declared_widths() {
        // `<col>` declared widths win; the remaining column shares the
        // remainder.
        let html = "<table>\
                      <colgroup><col style=\"width:90pt\"><col></colgroup>\
                      <tr><td>a</td><td>b</td></tr>\
                    </table>";
        let css = "table { table-layout: fixed; width: 300pt; border-spacing: 0; }";
        let tl = layout_first_table(html, css, 600.0).expect("layout");
        let ws = {
            let mut v: Vec<(f32, f32)> = tl
                .cells
                .values()
                .filter(|c| c.colspan == 1)
                .map(|c| (c.x, c.w))
                .collect();
            v.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
            v.into_iter().map(|(_, w)| w).collect::<Vec<_>>()
        };
        assert!((ws[0] - 90.0).abs() < 0.5, "<col> 90pt, got {}", ws[0]);
        assert!(
            (ws[1] - 210.0).abs() < 0.5,
            "remainder 210pt, got {}",
            ws[1]
        );
    }

    #[test]
    fn issue374_fixed_auto_width_falls_back_to_auto_algorithm() {
        // `table-layout: fixed` with `width: auto` is documented to fall
        // back to the content-aware auto algorithm: the lopsided content
        // produces content-driven (NOT even) column widths.
        let html = "<table>\
                      <tr><td>x</td><td>x</td></tr>\
                      <tr><td>wwwwwwwwwwwwwwwwwwwwwwwwwwwwwww</td><td>y</td></tr>\
                    </table>";
        let css = "table { table-layout: fixed; border-spacing: 0; }";
        let fixed_auto = layout_first_table(html, css, 600.0).expect("layout");
        let auto = layout_first_table(html, "table { border-spacing: 0; }", 600.0).expect("layout");
        // The fixed-with-auto-width path is byte-identical to the auto
        // path (same content, same widths — content-driven, lopsided).
        assert_eq!(
            col_widths_sorted(&fixed_auto),
            col_widths_sorted(&auto),
            "fixed + width:auto must fall back to the auto algorithm"
        );
        // And it is NOT the even 50/50 split a fixed-width fixed table
        // would produce: the two distinct column widths differ widely.
        let ws = col_widths_sorted(&fixed_auto);
        let (narrow, wide) = (ws.first().copied().unwrap(), ws.last().copied().unwrap());
        assert!(
            (wide - narrow).abs() > 1.0,
            "auto fallback is content-driven (lopsided), got {ws:?}"
        );
    }

    #[test]
    fn issue374_border_box_vs_content_box_differ_on_bordered_table() {
        // A 10pt table border with box-sizing differences:
        //   * content-box: width:300pt is the CONTENT box → border box
        //     = 300 + 2*10 = 320pt; columns fill 300pt → 150/150.
        //   * border-box: width:300pt IS the border box → content box
        //     = 300 - 2*10 = 280pt; columns fill 280 → 140/140.
        let html = "<table><tr><td>a</td><td>b</td></tr></table>";
        let content_box = layout_first_table(
            html,
            "table { table-layout: fixed; width: 300pt; border: 10pt solid black; \
             border-spacing: 0; box-sizing: content-box; }",
            600.0,
        )
        .expect("layout");
        let border_box = layout_first_table(
            html,
            "table { table-layout: fixed; width: 300pt; border: 10pt solid black; \
             border-spacing: 0; box-sizing: border-box; }",
            600.0,
        )
        .expect("layout");
        // Wrapper border-box widths.
        assert!(
            (content_box.width - 320.0).abs() < 0.5,
            "content-box border box = 320pt, got {}",
            content_box.width
        );
        assert!(
            (border_box.width - 300.0).abs() < 0.5,
            "border-box border box = 300pt, got {}",
            border_box.width
        );
        // Column widths differ (150 vs 140) — box-sizing now matters.
        let cb = col_widths_sorted(&content_box);
        let bb = col_widths_sorted(&border_box);
        assert!(
            (cb[0] - 150.0).abs() < 0.5,
            "content-box columns 150pt, got {cb:?}"
        );
        assert!(
            (bb[0] - 140.0).abs() < 0.5,
            "border-box columns 140pt, got {bb:?}"
        );
        assert!(
            (cb[0] - bb[0]).abs() > 1.0,
            "border-box vs content-box must differ, got {cb:?} vs {bb:?}"
        );
    }

    #[test]
    fn issue374_edge_cells_not_under_table_border() {
        // With a 10pt table border + 5pt padding, the first cell's left
        // edge must sit at border_left + padding_left = 15pt, NOT at 0,
        // so the cell no longer overpaints the table's own border. And
        // the rightmost cell's right edge must land inside the content
        // box (≤ border_box_width − right_inset).
        let html = "<table><tr><td>a</td><td>b</td></tr></table>";
        let css = "table { table-layout: fixed; width: 300pt; \
                   border: 10pt solid black; padding: 5pt; border-spacing: 0; \
                   box-sizing: content-box; }";
        let tl = layout_first_table(html, css, 600.0).expect("layout");
        let mut cells: Vec<&CellPlacement> = tl.cells.values().filter(|c| c.colspan == 1).collect();
        cells.sort_by(|a, b| a.x.partial_cmp(&b.x).unwrap());
        let left_inset = 10.0 + 5.0; // border-left + padding-left
        assert!(
            (cells[0].x - left_inset).abs() < 0.5,
            "first cell x must be inset by border+padding ({left_inset}), got {}",
            cells[0].x
        );
        // The wrapper border box is 300 (content) + 2*(10+5) = 330pt.
        assert!(
            (tl.width - 330.0).abs() < 0.5,
            "border box = 330pt, got {}",
            tl.width
        );
        // Rightmost cell's right edge stays inside the content box: it
        // must not exceed border_box − right_inset = 330 − 15 = 315pt,
        // i.e. it does not paint over the right border.
        let right_edge = cells.last().unwrap().x + cells.last().unwrap().w;
        assert!(
            right_edge <= 330.0 - left_inset + 0.5,
            "right cell edge {right_edge} must stay inside the content box (<= 315)"
        );
    }

    /// A column is as wide as the widest line of its cells, the margins and
    /// paddings of the inline-level boxes on that line included, also when
    /// the cell holds the line next to a block.
    #[test]
    fn column_has_room_for_the_edges_of_inline_boxes() {
        for (own, edges) in [
            ("padding: 0 6pt;", 12.0),
            ("margin: 0 6pt;", 12.0),
            ("display: inline-block; padding: 0 6pt;", 12.0),
            (
                "display: inline-block; margin: 0 6pt; padding: 0 2pt;",
                16.0,
            ),
        ] {
            for cell in ["<i>two words</i>", "<i>two words</i><p>x</p>"] {
                let html = format!("<table><tr><td>{cell}</td></tr></table>");
                let width = |own: &str| {
                    let css = format!("td {{ padding: 0; }} p {{ margin: 0; }} i {{ {own} }}");
                    let tl = layout_first_table(&html, &css, 400.0).expect("layout");
                    tl.cells.values().next().expect("one cell").w
                };
                let (plain, with) = (width(""), width(own));
                assert!(
                    (with - (plain + edges)).abs() < 0.01,
                    "{cell} with i {{ {own} }}: {with}, without {plain}"
                );
            }
        }
    }

    #[test]
    fn issue374_plain_auto_table_unaffected_by_dispatch() {
        // A plain auto table with no table-level border / padding must be
        // byte-identical to its pre-374 layout: the grid origin starts at
        // the border-spacing only (insets == 0).
        let html = "<table><tr><td>aa</td><td>bb</td></tr></table>";
        let css = "table { border-spacing: 4pt; }";
        let tl = layout_first_table(html, css, 400.0).expect("layout");
        let min_x = tl.cells.values().map(|c| c.x).fold(f32::INFINITY, f32::min);
        assert!(
            (min_x - 4.0).abs() < 1e-3,
            "no table border/padding → first cell x == border-spacing (4pt), got {min_x}"
        );
    }
}

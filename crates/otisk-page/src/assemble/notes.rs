//! Extracted from `assemble.rs` — pure code motion (structural split).
//! See `mod.rs` for the pipeline entry point.

use super::*;

/// Issue 56 — vertical gap (points) between the body content's bottom
/// edge and the top of the footnote-area rule. UA default: 6pt — small
/// enough not to bloat the page, large enough to visually separate the
/// area from running body lines.
pub(crate) const FOOTNOTE_AREA_GAP_PT: f32 = 6.0;

/// Issue 56 — thickness (points) of the rule above the footnote area.
/// UA default: 0.5pt — matches CSS GCPM 3 §3's example.
pub(crate) const FOOTNOTE_RULE_THICKNESS_PT: f32 = 0.5;

/// Issue 91 (56.1) — UA-default body of the "continued on next
/// page" marker, painted at the bottom of a page whose footnote
/// area overflows. Italic, 8pt, mid-gray; literal text per CSS
/// GCPM 3 §3 example.
pub(crate) const FOOTNOTE_CONTINUED_TO_NEXT: &str = "continued on next page";

/// Issue 91 (56.1) — UA-default body of the "continued from
/// previous" marker, painted at the top of a page whose footnote
/// area is the continuation of an earlier page's footnote.
pub(crate) const FOOTNOTE_CONTINUED_FROM_PREVIOUS: &str = "continued from previous";

/// Issue 91 (56.1) — font size in points for the two continuation
/// markers. Small enough to stay subordinate to the footnote bodies
/// (default 12pt body × 0.83 superscript = ~10pt) without becoming
/// illegible at print resolution.
pub(crate) const FOOTNOTE_CONTINUED_FONT_SIZE_PT: f32 = 8.0;

/// Issue 91 (56.1) — RGB tint for the continuation markers.
/// Mid-gray (128/128/128) so the marker reads as auxiliary metadata
/// rather than body content. `Rgb::new` is not `const fn`; a function
/// wraps the literal so the marker emit path can call it once per
/// page without paying the cost of a runtime computed colour.
pub(crate) fn footnote_continued_color() -> otisk_style::css::value::Rgb {
    otisk_style::css::value::Rgb::new(128, 128, 128)
}

/// Issue 56 — paint footnote bodies at the bottom of each page.
///
/// See the call site in `layout_document_with_links` for the
/// high-level algorithm; this function owns the per-page layout +
/// emission. Overflow that doesn't fit on any page increments the
/// `dropped` counter so the document-level `OverflowTruncated`
/// warning still surfaces.
///
/// Issue 91 (56.1 + 56.4): when a footnote body is too tall for the
/// remaining area on its origin page, the body is **split** at line
/// granularity — the lines that fit stay on the origin page, the
/// remaining lines are deferred to the next page as a synthetic
/// "continued" footnote. The origin page paints a
/// `continued on next page` marker; the destination page paints a
/// `continued from previous` marker. The `@footnote` at-rule (Issue
/// 91 deviation 56.4) controls the area's `border-top`, `padding-top`,
/// and `background-color` (resolved per page from `page_rules`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_footnotes(
    arena: &BoxArena,
    footnotes: &[otisk_box_tree::FootnoteEntry],
    content_width: f32,
    content_height: f32,
    margins: Margins,
    page_size: PageSize,
    font_provider: &dyn FontProvider,
    block_offsets: &BTreeMap<BoxId, f32>,
    line_split_shifts: &BTreeMap<BoxId, LineSplits>,
    measurer: &EngineInlineMeasurer,
    tree: &otisk_layout::block::LayoutTree,
    artwork: &ArtworkPages<'_>,
    box_growth: &BTreeMap<BoxId, f32>,
    pages_fragments: &mut Vec<Vec<Fragment>>,
    dropped: &mut u32,
    max_pages: usize,
    page_rules: &[otisk_style::css::ParsedPageRule],
    deadline: Option<&AssembleDeadline>,
) -> Result<(), AssembleTimeout> {
    let max_pages = max_pages.max(1);
    // Steps 1–4 — resolve each footnote call to a page, measure body
    // heights, and assign per-page slices (Issue 91 continuation
    // splitting included). Factored into `assign_footnotes_to_pages`
    // so Issue 292's body-pagination reservation pass can run the same
    // assignment without painting.
    let FootnoteAssignment {
        footnote_inline_layouts,
        final_assignment,
        dropped: dropped_delta,
    } = assign_footnotes_to_pages(
        arena,
        footnotes,
        content_width,
        content_height,
        font_provider,
        block_offsets,
        line_split_shifts,
        measurer,
        tree,
        artwork,
        box_growth,
        max_pages,
        pages_fragments.len(),
        deadline,
    )?;
    *dropped = dropped.saturating_add(dropped_delta);

    // 5. Emit per-page footnote fragments.
    //
    //    The area lives from `y = page_h - margins.bottom -
    //    area_height` to `y = page_h - margins.bottom`. The first
    //    component is a rule (border-top of the area); below it,
    //    each body is laid out in document order with its own
    //    inline-glyph stream.
    let root_font_size = root_element_font_size(arena);
    for (page_idx, slices) in final_assignment.iter().enumerate() {
        if slices.is_empty() {
            continue;
        }
        // Skip pages past the cap — fragments would not survive the
        // `push` gate anyway, and we already counted them in
        // `dropped` above.
        if page_idx >= max_pages {
            continue;
        }
        // Issue 91 (56.4) — resolve the `@footnote` at-rule for this
        // page using the same Default < parity < First bucket order
        // as `resolve_page_geometry`. Returns the engine defaults
        // when no `@page` rule declares an `@footnote` block.
        let area_style = resolve_footnote_area_style(
            page_idx.saturating_add(1) as u32,
            page_rules,
            root_font_size,
        );

        // Determine whether the area opens with a "continued from
        // previous" marker. True only for the first slice and only
        // when that slice's tail flag fired during assignment.
        let has_from_prev = slices
            .first()
            .map(|s| s.continued_from_previous)
            .unwrap_or(false);
        // Determine whether the area closes with a "continued on
        // next page" marker. Issue 420 — any-slice test: true when
        // any slice on the page stops short of its body's last line,
        // regardless of position, so the marker survives even if a
        // future feature legitimately interleaves slices.
        let has_to_next = slices
            .iter()
            .any(|s| s.line_end < footnote_inline_layouts[s.footnote_idx].line_fragments.len());

        // Continuation-marker row height (one UA-default line + a 2pt
        // visual gap to the next stack row).
        let marker_line_h = FOOTNOTE_CONTINUED_FONT_SIZE_PT * 1.4;
        let area_padding_top = area_style.padding_top;
        let border_top_h = area_style.border_top_width;
        // Total reserved band height for this page. Shared with the
        // Issue 292 reservation pass via `footnote_area_height`.
        let area_height = footnote_area_height(
            slices,
            &footnote_inline_layouts,
            border_top_h,
            area_padding_top,
            has_from_prev,
            has_to_next,
        );
        let page_h = page_size.height();
        let area_top = page_h - margins.bottom - area_height;

        // Ensure there's a fragment slot for this page.
        while pages_fragments.len() <= page_idx {
            pages_fragments.push(Vec::new());
        }

        // 5a. Optional background fill (Issue 91 — 56.4).
        //
        // Issue 97 — `ResolvedFootnoteAreaStyle.background_color` is
        // still sRGB `Rgb` (the `@footnote` parser surface hasn't been
        // widened to a typed `Color`); wrap into `Color::Rgb` so the
        // typed `RectFragment.fill` carrier stays uniform.
        if let Some(bg) = area_style.background_color {
            pages_fragments[page_idx].push(Fragment::Rect(RectFragment {
                x: margins.left,
                y: area_top,
                w: content_width,
                h: area_height,
                fill: Some(otisk_style::css::value::Color::Rgb(bg)),
                spot: None,
                overprint_fill: None,
                // Engine-generated footnote-area background — no
                // border-radius surface, so the emitter takes the
                // plain `re f` rectangle path.
                radii: BorderRadii::default(),
            }));
        }

        // 5b. The separator rule. Phase 3 baseline: 0.5pt black; the
        //     `@footnote { border-top: <w> <s> <c> }` override widens
        //     or recolours it. Width-zero / style-none suppresses it.
        let rule_y = area_top;
        if border_top_h > 0.0 {
            // Issue 121 (Phase 6 follow-up to Issue 98) — pick the
            // emit shape from the typed colour variant:
            //
            //   * `Color::Rgb(_)` — every pre-Issue-121 author *and*
            //     the engine default land here. Keep the filled-rect
            //     path so the PDF byte stream is identical to the
            //     pre-Issue-121 baseline (the WASM-parity SHA-256
            //     gate + the visual-regression golden both key off
            //     this invariant; the two footnote fixtures
            //     `footnotes` + `footnotes_continued` exercise the
            //     default 0.5pt black rule which sits squarely on
            //     this branch).
            //   * everything else (`Color::Cmyk` /
            //     `Color::Named` / `Color::Spot`) — route through a
            //     `Fragment::Border` whose top edge carries the
            //     typed colour, so the emit pass dispatches through
            //     `set_stroke_for_intent_color` (Issue 98's helper)
            //     and author-declared `cmyk(0,0,0,0.6)` lands as
            //     `0 0 0 0.6 K` (uppercase `K` = stroke) under a
            //     CMYK output intent. Acceptance bullet from the
            //     Issue 121 brief.
            match &area_style.border_top_color {
                otisk_style::css::value::Color::Rgb(rgb) => {
                    pages_fragments[page_idx].push(Fragment::Rect(RectFragment {
                        x: margins.left,
                        y: rule_y,
                        w: content_width,
                        h: border_top_h,
                        fill: Some(otisk_style::css::value::Color::Rgb(*rgb)),
                        // The footnote-separator hairline is engine-
                        // generated; there's no source CSS for it to
                        // attach a spot to.
                        spot: None,
                        // Engine-generated hairline; no CSS surface,
                        // so no overprint flag.
                        overprint_fill: None,
                        // Hairline rule — never rounded.
                        radii: BorderRadii::default(),
                    }));
                }
                typed @ (otisk_style::css::value::Color::Cmyk { .. }
                | otisk_style::css::value::Color::Named { .. }
                | otisk_style::css::value::Color::Spot { .. }) => {
                    // The stroke is centred on the line `y` of the
                    // `Fragment::Border`'s top edge; an `h`-thick
                    // stroke at `rule_y + h / 2` spans the same band
                    // (`rule_y` → `rule_y + h`) the filled-rect path
                    // would have painted.
                    let stroke_y = rule_y + border_top_h * 0.5;
                    let top_edge = BorderEdge {
                        width: border_top_h,
                        style: BorderStyle::Solid,
                        color: typed.clone(),
                    };
                    let none_edge = BorderEdge {
                        width: 0.0,
                        style: BorderStyle::None,
                        color: typed.clone(),
                    };
                    pages_fragments[page_idx].push(Fragment::Border(BorderFragment {
                        x: margins.left,
                        y: stroke_y,
                        w: content_width,
                        // Single-edge band: the right / bottom / left
                        // edges are `BorderStyle::None` (width 0). The
                        // border-fragment's `h` is unused for a
                        // top-only emit (the bottom / right / left
                        // strokes won't fire); set to zero for
                        // documentary clarity.
                        h: 0.0,
                        edges: BorderEdges {
                            top: top_edge,
                            right: none_edge.clone(),
                            bottom: none_edge.clone(),
                            left: none_edge,
                        },
                        radii: BorderRadii::default(),
                        overprint_stroke: None,
                    }));
                }
                // `Color::CurrentColor` / `Color::Mix` are documented
                // to never survive past the cascade-apply seam (see
                // `Color` doc-comment). A defensive collapse to sRGB
                // via `to_rgb_fallback` keeps the emit total even if a
                // future cascade-pass regression lets one slip into
                // a `ResolvedFootnoteAreaStyle` — the rule still paints
                // (no missing-fragment / blank-rule disposition) and
                // the fallback warns once.
                other => {
                    let rgb = other.to_rgb_fallback();
                    pages_fragments[page_idx].push(Fragment::Rect(RectFragment {
                        x: margins.left,
                        y: rule_y,
                        w: content_width,
                        h: border_top_h,
                        fill: Some(otisk_style::css::value::Color::Rgb(rgb)),
                        spot: None,
                        overprint_fill: None,
                        radii: BorderRadii::default(),
                    }));
                }
            }
        }

        // 5c. Stack rows. Order: optional `continued from previous`
        //     marker, body slices, optional `continued on next page`
        //     marker. The cursor starts immediately below the rule +
        //     gap + `@footnote { padding-top }`.
        let mut stack_y = rule_y + border_top_h + area_padding_top + FOOTNOTE_AREA_GAP_PT;
        if has_from_prev {
            paint_continuation_marker(
                FOOTNOTE_CONTINUED_FROM_PREVIOUS,
                margins.left,
                stack_y,
                font_provider,
                &mut pages_fragments[page_idx],
            );
            stack_y += marker_line_h + 2.0;
        }
        for slice in slices {
            let inline_layout = &footnote_inline_layouts[slice.footnote_idx];
            let slice_origin_y = stack_y;
            // The slice's local y_top starts at `line_start`; shift so
            // the slice's first line lands at `slice_origin_y`.
            let y0 = inline_layout.line_fragments[slice.line_start].y_top;
            for line in &inline_layout.line_fragments[slice.line_start..slice.line_end] {
                let line_y_top = slice_origin_y + (line.y_top - y0);
                let page_x_origin = margins.left;
                for g in &line.glyphs {
                    let page_x = page_x_origin + g.x;
                    // Issue 96 — `InlineGlyph` (`GlyphFragment`) is `!Copy`.
                    let inner = InlineGlyph {
                        x: page_x,
                        ..g.clone()
                    };
                    // Footnote glyphs sit outside the box-tree's
                    // colored-bg-ancestor map (the footnote area is a
                    // page-bottom synthetic region). Skip the auto
                    // heuristic — explicit `-gs-overprint-fill` on the
                    // footnote body's element is not threaded here.
                    pages_fragments[page_idx].push(Fragment::Glyph(PlacedGlyph {
                        x: page_x,
                        // Issue 174 — per-glyph baseline alignment.
                        y: line_y_top + g.y_offset_pt,
                        glyph: inner,
                        overprint_fill: None,
                    }));
                }
            }
            stack_y += slice_height(inline_layout, slice.line_start, slice.line_end);
        }
        if has_to_next {
            paint_continuation_marker(
                FOOTNOTE_CONTINUED_TO_NEXT,
                margins.left,
                stack_y,
                font_provider,
                &mut pages_fragments[page_idx],
            );
        }
    }
    Ok(())
}

/// Issue 292 — result of [`assign_footnotes_to_pages`]: every footnote's
/// inline layout, the per-page slice assignment (Issue 91 continuation
/// splitting applied), and the count of footnote bodies that dropped
/// because they overflowed past the page cap.
pub(crate) struct FootnoteAssignment {
    footnote_inline_layouts: Vec<otisk_layout::inline::InlineLayout>,
    final_assignment: Vec<Vec<FootnoteSlice>>,
    dropped: u32,
}

/// Issue 292 — assign every footnote to a page (steps 1–4 of the
/// footnote pipeline, factored out of `emit_footnotes` so the body
/// pagination's reservation pass can run the same assignment without
/// painting). Pure with respect to `block_offsets`: the only input that
/// determines the assignment is where each call's parent block landed,
/// so re-running with a re-paginated `block_offsets` re-assigns the
/// footnotes accordingly.
#[allow(clippy::too_many_arguments)]
pub(crate) fn assign_footnotes_to_pages(
    arena: &BoxArena,
    footnotes: &[otisk_box_tree::FootnoteEntry],
    content_width: f32,
    content_height: f32,
    font_provider: &dyn FontProvider,
    block_offsets: &BTreeMap<BoxId, f32>,
    line_split_shifts: &BTreeMap<BoxId, LineSplits>,
    measurer: &EngineInlineMeasurer,
    tree: &otisk_layout::block::LayoutTree,
    artwork: &ArtworkPages<'_>,
    box_growth: &BTreeMap<BoxId, f32>,
    max_pages: usize,
    page_count: usize,
    deadline: Option<&AssembleDeadline>,
) -> Result<FootnoteAssignment, AssembleTimeout> {
    let max_pages = max_pages.max(1);
    let mut dropped: u32 = 0;
    // 1. For each footnote, resolve the call's origin page.
    //
    // The call is a `Box::Text` whose `dom_node` matches the entry's
    // `call_dom_node`. We scan the arena once, remember each text box
    // whose dom-node matches a footnote's call NodeId, then resolve
    // the text box's parent block via `ancestor_map` to a `shifted_y`
    // and a page index.
    let mut call_node_to_text_box: BTreeMap<otisk_dom::NodeId, BoxId> = BTreeMap::new();
    for f in footnotes {
        call_node_to_text_box
            .entry(f.call_dom_node)
            .or_insert(BoxId(u32::MAX));
    }
    for (idx, b) in arena.boxes.iter().enumerate() {
        if let otisk_box_tree::tree::Box::Text { dom_node, .. } = b {
            if let Some(slot) = call_node_to_text_box.get_mut(dom_node) {
                if slot.0 == u32::MAX {
                    *slot = BoxId(idx as u32);
                }
            }
        }
    }

    // 2. Pre-compute footnote body heights + line layouts at the page
    //    content width. The body is treated as an inline block (its
    //    children are inline runs after the marker), so the inline
    //    measurer's flatten/shape path handles it.
    //
    //    Each body's inline layout y_top values are body-local; the
    //    paint pass shifts them down by the body's origin Y on the
    //    page.
    let footnote_inline_layouts: Vec<otisk_layout::inline::InlineLayout> = footnotes
        .iter()
        .map(|f| {
            otisk_layout::inline::measure_inline_block(
                arena,
                f.body_root,
                content_width,
                font_provider,
            )
        })
        .collect();

    // 3. Assign each footnote to a page.
    //
    //    Initial assignment: the page where its call landed. If the
    //    cumulative footnote body height for that page exceeds the
    //    available content area on that page, push the surplus to the
    //    next page and re-check. Phase 3 ships at most two attempts
    //    per footnote (origin page → +1 → +2); past that the
    //    footnote drops with an `OverflowTruncated` tally bump.
    let mut per_page_footnotes: Vec<Vec<usize>> = vec![Vec::new(); max_pages + 1];
    // Build a parent-block lookup for the call boxes. The shared
    // `ancestor_map` filters out boxes without a layout rect (so
    // every `Box::Text` is dropped), which is fine for the regular
    // emit walk but not for our reverse lookup. Walk the arena from
    // the root and stamp the nearest block ancestor onto every Text
    // box whose dom-node is one of our footnote calls.
    let target_nodes: std::collections::BTreeSet<otisk_dom::NodeId> =
        footnotes.iter().map(|f| f.call_dom_node).collect();
    let mut call_text_parent_block: BTreeMap<BoxId, BoxId> = BTreeMap::new();
    walk_for_footnote_calls(
        arena,
        arena.root,
        arena.root,
        &target_nodes,
        &mut call_text_parent_block,
    );

    for (i, f) in footnotes.iter().enumerate() {
        let _ = i;
        let call_box_id = call_node_to_text_box
            .get(&f.call_dom_node)
            .copied()
            .unwrap_or(BoxId(u32::MAX));
        let parent_block = call_text_parent_block
            .get(&call_box_id)
            .copied()
            .unwrap_or(arena.root);
        let parent_rect = tree.boxes.get(&parent_block).copied();
        let parent_offset = block_offsets.get(&parent_block).copied().unwrap_or(0.0);
        let mut shifted_y = match parent_rect {
            Some(r) => r.y + parent_offset,
            None => 0.0,
        };
        // Issue 294 — if the call's parent paragraph was line-split across
        // a footnote-reservation page boundary, the call follows the page
        // its CALL LINE ends up on, not the page the paragraph started on.
        // Resolve the call line's block-local `y_top` and, when it is
        // at/after the split, add the split `delta` so `shifted_y` lands on
        // the call line's (shifted) page. Falls through to the paragraph
        // top for an unsplit paragraph or an unresolvable call line — the
        // pre-Issue-294 behaviour, which the no-overlap reservation
        // invariant tolerates.
        if let Some(splits) = line_split_shifts.get(&parent_block) {
            if let Some(inline) = measurer.cached_for_box(parent_block) {
                if let Some(call_y_top) =
                    footnote_call_line_y_top(arena, parent_block, call_box_id, inline)
                {
                    shifted_y += splits.shift_at(call_y_top);
                }
            }
        }
        // A call in artwork kept whole on a page is on that page (see
        // `placement`).
        let artwork_page = artwork.page_in_flow(parent_block, tree, block_offsets, box_growth);
        let page_idx = if let Some(page) = artwork_page {
            page
        } else if content_height <= 0.0 {
            0
        } else {
            (shifted_y / content_height).floor().max(0.0) as usize
        };
        // Cap to last page so a call past max_pages is still attached
        // to the last surviving page (its body might still fit).
        let clamped = page_idx.min(max_pages.saturating_sub(1));
        per_page_footnotes[clamped].push(i);
    }

    // 4. Footnote-area heights per page, after applying the overflow
    //    rule. The body height for entry `i` is
    //    `footnote_inline_layouts[i].total_height_pt`.
    //
    //    Walk pages in order; for each page, accumulate body heights
    //    until the cumulative height + rule + gap would exceed the
    //    page's content area. When a single footnote can't fit in
    //    full, split its line vector across two pages (Issue 91 — 56.1
    //    continued markers) and defer the tail.
    let usable_per_page = content_height;
    let mut final_assignment: Vec<Vec<FootnoteSlice>> = vec![Vec::new(); page_count.max(1)];
    // Make sure final_assignment has enough slots to absorb forward
    // overflow.
    if final_assignment.len() < max_pages {
        final_assignment.resize(max_pages, Vec::new());
    }
    // Per-page pending slices (mirroring the Phase 3 `per_page_footnotes`
    // staging, but carrying split state). Surplus pushed forward by
    // one page when a footnote can't fit; the loop runs page-by-page
    // so the surplus also propagates through `max_pages` iterations.
    let mut per_page_slices: Vec<Vec<FootnoteSlice>> = vec![Vec::new(); max_pages + 1];
    for p in 0..(max_pages + 1).min(per_page_footnotes.len()) {
        for fi in std::mem::take(&mut per_page_footnotes[p]) {
            let n = footnote_inline_layouts[fi].line_fragments.len();
            per_page_slices[p].push(FootnoteSlice {
                footnote_idx: fi,
                line_start: 0,
                line_end: n,
                continued_from_previous: false,
            });
        }
    }
    let max_area_per_page = usable_per_page * 0.5;
    dropped = dropped.saturating_add(pack_footnote_slices(
        &footnote_inline_layouts,
        &mut per_page_slices,
        &mut final_assignment,
        max_pages,
        max_area_per_page,
        deadline,
    )?);

    Ok(FootnoteAssignment {
        footnote_inline_layouts,
        final_assignment,
        dropped,
    })
}

/// Issue 420 — the per-page packing walk (step 4's core), factored out
/// of [`assign_footnotes_to_pages`] so the document-order drain rule
/// can be unit-tested against synthetic line layouts without building
/// a box arena. Consumes `per_page_slices` (pending slices per page,
/// `max_pages + 1` slots), fills `final_assignment` (at least
/// `max_pages` slots) and returns the number of dropped slices
/// (last-page overflow + anything left pending past `max_pages`).
pub(crate) fn pack_footnote_slices(
    footnote_inline_layouts: &[otisk_layout::inline::InlineLayout],
    per_page_slices: &mut [Vec<FootnoteSlice>],
    final_assignment: &mut [Vec<FootnoteSlice>],
    max_pages: usize,
    max_area_per_page: f32,
    deadline: Option<&AssembleDeadline>,
) -> Result<u32, AssembleTimeout> {
    let mut dropped: u32 = 0;
    for p in 0..max_pages {
        // Issue 343 — the per-page footnote assignment walk is bounded
        // by `max_pages`, but honour the pipeline deadline between
        // pages anyway so `max_render_seconds` can interrupt from
        // inside the stage if a future regression makes one page's
        // splitting pathological.
        check_assemble_deadline(deadline)?;
        let mut page_height = 0.0_f32;
        // Reserve a slot for one continuation-marker per page so we
        // don't paint over body lines when the area splits.
        let marker_reserve = FOOTNOTE_CONTINUED_FONT_SIZE_PT * 1.4 + 2.0;
        let pending = std::mem::take(&mut per_page_slices[p]);
        let mut pending_iter = pending.into_iter();
        while let Some(slice) = pending_iter.next() {
            let layout = &footnote_inline_layouts[slice.footnote_idx];
            let slice_h = slice_height(layout, slice.line_start, slice.line_end);
            let projected = page_height + slice_h;
            if projected <= max_area_per_page + 1e-3 {
                final_assignment[p].push(slice);
                page_height = projected;
                continue;
            }
            // Doesn't fit. Try a line-by-line split if the slice owns
            // more than one line.
            let remaining_h = (max_area_per_page - page_height - marker_reserve).max(0.0);
            let split_at =
                greatest_line_split(layout, slice.line_start, slice.line_end, remaining_h);
            // Issue 420 — once a slice splits or defers, footnote
            // document order requires every later note to move with
            // it: carry the tail (split case) or the slice itself
            // (deferral case) plus ALL remaining pending slices for
            // this page to the next page unchanged (order preserved,
            // no `continued_from_previous` on the drained ones — they
            // haven't split) and stop placing on page `p`. The carry
            // is spliced at the FRONT of the next page's pending list
            // so continuations precede footnotes called natively on
            // that page (their calls come later in the document) and
            // the `has_from_prev` first-slice marker check still sees
            // the tail. On the last page the carry can't defer, so it
            // joins the `dropped` overflow count. Side benefit: at
            // most one split happens per page, so the single
            // `marker_reserve` slot held back above is never consumed
            // twice and `footnote_area_height`'s one `to_next` marker
            // row stays consistent with the Issue 292 reservation
            // pass.
            let mut carry: Vec<FootnoteSlice> = Vec::new();
            if split_at > slice.line_start {
                // Keep `[line_start, split_at)` here, carry the tail.
                let head = FootnoteSlice {
                    footnote_idx: slice.footnote_idx,
                    line_start: slice.line_start,
                    line_end: split_at,
                    continued_from_previous: slice.continued_from_previous,
                };
                final_assignment[p].push(head);
                carry.push(FootnoteSlice {
                    footnote_idx: slice.footnote_idx,
                    line_start: split_at,
                    line_end: slice.line_end,
                    continued_from_previous: true,
                });
            } else {
                // No room at all on this page for any line; carry
                // the slice wholesale to the next page.
                carry.push(slice);
            }
            carry.extend(pending_iter);
            if p + 1 < max_pages {
                per_page_slices[p + 1].splice(0..0, carry);
            } else {
                // Last page; can't defer. Drop with the overflow
                // counter so the document-level warning fires.
                dropped = dropped.saturating_add(carry.len() as u32);
            }
            break;
        }
    }
    // Any footnotes left in per_page_slices past max_pages drop.
    for surplus in per_page_slices.iter() {
        dropped = dropped.saturating_add(surplus.len() as u32);
    }
    Ok(dropped)
}

/// Issue 292 / 91 — total reserved band height (points) for one page's
/// footnote area. Shared by the emit pass (where the band is painted)
/// and the body-pagination reservation pass (where the band's height is
/// subtracted from the page's usable content height). The arithmetic
/// matches the original inline computation in `emit_footnotes` step 5
/// exactly: per-slice body heights + the separator gap + rule + padding
/// + optional continuation-marker rows.
pub(crate) fn footnote_area_height(
    slices: &[FootnoteSlice],
    footnote_inline_layouts: &[otisk_layout::inline::InlineLayout],
    border_top_h: f32,
    area_padding_top: f32,
    has_from_prev: bool,
    has_to_next: bool,
) -> f32 {
    if slices.is_empty() {
        return 0.0;
    }
    let total_body_h: f32 = slices
        .iter()
        .map(|s| {
            slice_height(
                &footnote_inline_layouts[s.footnote_idx],
                s.line_start,
                s.line_end,
            )
        })
        .sum();
    let marker_line_h = FOOTNOTE_CONTINUED_FONT_SIZE_PT * 1.4;
    let from_prev_h = if has_from_prev {
        marker_line_h + 2.0
    } else {
        0.0
    };
    let to_next_h = if has_to_next {
        marker_line_h + 2.0
    } else {
        0.0
    };
    total_body_h + FOOTNOTE_AREA_GAP_PT + border_top_h + area_padding_top + from_prev_h + to_next_h
}

/// Issue 292 — per-page footnote-area band heights (points) for the
/// current body pagination (`block_offsets`). Index `i` is the reserved
/// height of page `i`'s footnote band; the body pagination subtracts
/// this from `content_height` to get the page's usable content height so
/// body content stops above the footnotes instead of painting over them.
///
/// Returns an all-zero / empty vector when there are no footnotes (the
/// WASM-parity baseline byte-identity path — the body pagination then
/// sees the full `content_height` on every page and behaves exactly as
/// it did pre-Issue-292).
#[allow(clippy::too_many_arguments)]
pub(crate) fn measure_footnote_area_heights(
    arena: &BoxArena,
    footnotes: &[otisk_box_tree::FootnoteEntry],
    content_width: f32,
    content_height: f32,
    font_provider: &dyn FontProvider,
    block_offsets: &BTreeMap<BoxId, f32>,
    line_split_shifts: &BTreeMap<BoxId, LineSplits>,
    measurer: &EngineInlineMeasurer,
    tree: &otisk_layout::block::LayoutTree,
    artwork: &ArtworkPages<'_>,
    box_growth: &BTreeMap<BoxId, f32>,
    max_pages: usize,
    page_rules: &[otisk_style::css::ParsedPageRule],
    deadline: Option<&AssembleDeadline>,
) -> Result<Vec<f32>, AssembleTimeout> {
    if footnotes.is_empty() {
        return Ok(Vec::new());
    }
    let max_pages = max_pages.max(1);
    let FootnoteAssignment {
        footnote_inline_layouts,
        final_assignment,
        ..
    } = assign_footnotes_to_pages(
        arena,
        footnotes,
        content_width,
        content_height,
        font_provider,
        block_offsets,
        line_split_shifts,
        measurer,
        tree,
        artwork,
        box_growth,
        max_pages,
        max_pages,
        deadline,
    )?;
    let mut heights = vec![0.0_f32; final_assignment.len()];
    let root_font_size = root_element_font_size(arena);
    for (page_idx, slices) in final_assignment.iter().enumerate() {
        if slices.is_empty() {
            continue;
        }
        if page_idx >= max_pages {
            continue;
        }
        let area_style = resolve_footnote_area_style(
            page_idx.saturating_add(1) as u32,
            page_rules,
            root_font_size,
        );
        let has_from_prev = slices
            .first()
            .map(|s| s.continued_from_previous)
            .unwrap_or(false);
        // Issue 420 — any-slice test, mirroring the emit pass so the
        // reserved band height stays byte-consistent with painting.
        let has_to_next = slices
            .iter()
            .any(|s| s.line_end < footnote_inline_layouts[s.footnote_idx].line_fragments.len());
        heights[page_idx] = footnote_area_height(
            slices,
            &footnote_inline_layouts,
            area_style.border_top_width,
            area_style.padding_top,
            has_from_prev,
            has_to_next,
        );
    }
    Ok(heights)
}

/// Issue 109 — gap (points) between the end of body content / footnote
/// area and the top of the endnotes section's rule. Mirrors
/// `FOOTNOTE_AREA_GAP_PT` for visual consistency. Used only when the
/// endnotes start on a page that already carries body content; on a
/// fresh continuation page the section starts at the top content edge.
pub(crate) const ENDNOTES_AREA_GAP_PT: f32 = 6.0;

/// Issue 109 — default thickness (points) of the rule above the
/// endnotes section, applied when the `@endnotes` at-rule omits a
/// `border-top` shorthand. Matches the footnote area default
/// (`FOOTNOTE_RULE_THICKNESS_PT`).
pub(crate) const ENDNOTES_RULE_THICKNESS_PT: f32 = 0.5;

/// Issue 109 — resolved `@endnotes` section style, pre-folded to the
/// engine's effective values. Mirrors
/// [`ResolvedFootnoteAreaStyle`] descriptor-for-descriptor.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ResolvedEndnotesStyle {
    border_top_width: f32,
    border_top_color: otisk_style::css::value::Rgb,
    padding_top: f32,
    background_color: Option<otisk_style::css::value::Rgb>,
}

/// Issue 109 — resolve a [`otisk_style::css::ParsedEndnotesAtRule`] to
/// a [`ResolvedEndnotesStyle`], filling unset descriptors with engine
/// defaults. `None` yields the all-default form (no rule, no padding,
/// no background fill — byte-identical to the pre-Issue-109 baseline).
///
/// `root_font_size` is the root element's: a `border-top` width in `rem`
/// resolves against it, and one in `em` against the at-rule's own
/// `font-size`, which defaults to it.
pub(crate) fn resolve_endnotes_style(
    rule: Option<&otisk_style::css::ParsedEndnotesAtRule>,
    root_font_size: f32,
) -> ResolvedEndnotesStyle {
    // Endnotes default to *no* rule (zero width) — a user who declares
    // `@endnotes {}` with no `border-top` expects no separator. The
    // engine default matches: if there is no `@endnotes` rule, the
    // section paints no rule either. This differs from the footnote
    // area, where the engine's UA default is a 0.5pt hairline because
    // page-bottom footnotes rely on a visual separator to read as
    // footnotes; an endnotes section is a top-of-block region whose
    // section heading (author content) typically provides separation.
    let mut style = ResolvedEndnotesStyle {
        border_top_width: 0.0,
        border_top_color: otisk_style::css::value::Rgb::new(0, 0, 0),
        padding_top: 0.0,
        background_color: None,
    };
    let Some(rule) = rule else {
        return style;
    };
    if let Some(bs) = rule.border_top.as_ref() {
        style.border_top_width = note_rule_width(
            bs,
            ENDNOTES_RULE_THICKNESS_PT,
            rule.font_size.unwrap_or(root_font_size),
            root_font_size,
        );
        if let Some(c) = bs.color.as_ref() {
            style.border_top_color = c.to_rgb_fallback();
        }
    }
    if let Some(pt) = rule.padding_top {
        style.padding_top = pt;
    }
    if let Some(bg) = rule.background_color {
        style.background_color = Some(bg);
    }
    style
}

/// Issue 109 — lay out the endnotes section(s).
///
/// Algorithm (Issue 135 update — closes 109.B + 109.D):
/// 1. Resolve the `@endnotes` at-rule (engine defaults when `None`).
/// 2. Partition endnotes into groups: a single document-end group when
///    `range: document` (the Issue 109 default), or one group per
///    distinct `<section>` ancestor when `range: section`. Endnotes
///    without a `<section>` ancestor coalesce into a final "doc-end"
///    group preserving the Issue 109 behaviour.
/// 3. For each group, the assembler:
///    measures every body's inline layout at the page content width;
///    picks a target page (the section's last body page when
///    `range: section` and the section's box rect is reachable, or
///    the document's last existing page otherwise); applies
///    opportunistic packing per 109.B — if the cumulative group body
///    height plus header (`gap + rule + padding-top`) fits below the
///    target page's bottom-most content, pack the group on that page,
///    otherwise allocate a fresh continuation page for the group;
///    then paints background → rule → per-entry inline glyphs, line-
///    splitting bodies that overflow onto a fresh continuation page
///    (same shape as the Issue 91 footnote split path).
#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_endnotes_section(
    arena: &BoxArena,
    endnotes: &[otisk_box_tree::EndnoteEntry],
    content_width: f32,
    content_height: f32,
    margins: Margins,
    page_size: PageSize,
    font_provider: &dyn FontProvider,
    block_offsets: &BTreeMap<BoxId, f32>,
    tree: &otisk_layout::block::LayoutTree,
    pages_fragments: &mut Vec<Vec<Fragment>>,
    dropped: &mut u32,
    max_pages: usize,
    endnotes_at_rule: Option<&otisk_style::css::ParsedEndnotesAtRule>,
    deadline: Option<&AssembleDeadline>,
) -> Result<(), AssembleTimeout> {
    if endnotes.is_empty() {
        return Ok(());
    }
    let area_style = resolve_endnotes_style(endnotes_at_rule, root_element_font_size(arena));
    let range = endnotes_at_rule
        .map(|r| r.range)
        .unwrap_or(otisk_style::css::parse::EndnotesRange::Document);

    // Pre-compute each body's inline layout at the section's content
    // width. The body uses the page's content_width verbatim — the
    // endnotes section claims the full text column.
    let inline_layouts: Vec<otisk_layout::inline::InlineLayout> = endnotes
        .iter()
        .map(|e| {
            otisk_layout::inline::measure_inline_block(
                arena,
                e.body_root,
                content_width,
                font_provider,
            )
        })
        .collect();

    // Partition endnotes into groups. With `range: document` (Issue 109
    // default), one group spans every entry. With `range: section`,
    // each distinct `section_ancestor` keys its own group, preserving
    // source order of the first entry encountered for that section.
    // Entries without a section ancestor share a final "doc-end" group.
    //
    // Issue 135 — the groups vector preserves source order so the
    // visual order matches the document.
    let groups: Vec<Vec<usize>> = match range {
        otisk_style::css::parse::EndnotesRange::Document => {
            vec![(0..endnotes.len()).collect()]
        }
        otisk_style::css::parse::EndnotesRange::Section => {
            // Build a map from section NodeId → group index in source
            // order. `None` ancestors fold into a single tail group.
            let mut group_index_by_section: BTreeMap<otisk_dom::NodeId, usize> = BTreeMap::new();
            let mut tail_group: Option<usize> = None;
            let mut groups: Vec<Vec<usize>> = Vec::new();
            for (i, e) in endnotes.iter().enumerate() {
                match e.section_ancestor {
                    Some(sec) => {
                        let gi = *group_index_by_section.entry(sec).or_insert_with(|| {
                            groups.push(Vec::new());
                            groups.len() - 1
                        });
                        groups[gi].push(i);
                    }
                    None => {
                        let gi = *tail_group.get_or_insert_with(|| {
                            groups.push(Vec::new());
                            groups.len() - 1
                        });
                        groups[gi].push(i);
                    }
                }
            }
            groups
        }
    };

    // Build a `NodeId → BoxId` lookup for `<section>` ancestors so we
    // can resolve each group's target page from the section box rect.
    // Only populated when `range: section` is active — for the default
    // path this map stays empty (Issue 109 byte-parity).
    let section_node_to_box: BTreeMap<otisk_dom::NodeId, BoxId> =
        if matches!(range, otisk_style::css::parse::EndnotesRange::Section) {
            let mut wanted: std::collections::BTreeSet<otisk_dom::NodeId> =
                std::collections::BTreeSet::new();
            for e in endnotes {
                if let Some(s) = e.section_ancestor {
                    wanted.insert(s);
                }
            }
            let mut out: BTreeMap<otisk_dom::NodeId, BoxId> = BTreeMap::new();
            for (idx, b) in arena.boxes.iter().enumerate() {
                let Some(node) = b.dom_node() else { continue };
                if wanted.contains(&node) {
                    out.entry(node).or_insert(BoxId(idx as u32));
                }
            }
            out
        } else {
            BTreeMap::new()
        };

    let header_h_first =
        ENDNOTES_AREA_GAP_PT + area_style.border_top_width + area_style.padding_top;
    let header_h_cont = area_style.border_top_width + area_style.padding_top;

    for group in &groups {
        if group.is_empty() {
            continue;
        }

        // Sum of the group's total body heights. Used by the
        // opportunistic-packing decision; an under-estimate is fine
        // (we'd just open a fresh page when we didn't need to).
        let group_body_h: f32 = group
            .iter()
            .map(|&i| inline_layouts[i].total_height_pt)
            .sum();
        let _group_needed_h = group_body_h + header_h_first;

        // Resolve the group's target page (Issue 135 — closes 109.D
        // anchor logic). For `range: section`, look up the section's
        // box rect to compute the section's bottom y, then map onto a
        // page index. For `range: document`, anchor on the current
        // last-emitted page.
        let target_page_idx: usize =
            if matches!(range, otisk_style::css::parse::EndnotesRange::Section) {
                let first = group[0];
                let mut tgt = pages_fragments.len().saturating_sub(1);
                if let Some(sec_node) = endnotes[first].section_ancestor {
                    if let Some(sec_box) = section_node_to_box.get(&sec_node).copied() {
                        if let Some(rect) = tree.boxes.get(&sec_box).copied() {
                            let off = block_offsets.get(&sec_box).copied().unwrap_or(0.0);
                            let bottom = (rect.y + off + rect.h).max(0.0);
                            if content_height > 0.0 {
                                let idx = (bottom / content_height).floor() as usize;
                                // Clamp against the materialised pages
                                // count — sections that landed past the
                                // last emitted page fold back onto it.
                                tgt = idx.min(pages_fragments.len().saturating_sub(1));
                            }
                        }
                    }
                }
                tgt
            } else {
                pages_fragments.len().saturating_sub(1)
            };

        // Opportunistic packing (Issue 135 — closes 109.B). If the
        // target page already exists AND the cumulative needed height
        // fits below the current bottom-most fragment on that page,
        // pack the group onto the same page. Otherwise allocate a
        // fresh continuation page right after the target.
        let pack_decision = if !pages_fragments.is_empty()
            && target_page_idx < pages_fragments.len()
        {
            let used_bottom = page_used_bottom_y(&pages_fragments[target_page_idx]);
            let page_bottom_y = page_size.height() - margins.bottom;
            // Anchor the area top either against `used_bottom +
            // ENDNOTES_AREA_GAP_PT` (when body content exists on the
            // page) or `margins.top` (when the page is otherwise
            // empty). Either way, we need
            // `group_needed_h` worth of space below the area top.
            let area_top = if used_bottom > margins.top {
                used_bottom + ENDNOTES_AREA_GAP_PT
            } else {
                margins.top + ENDNOTES_AREA_GAP_PT
            };
            let available = page_bottom_y - area_top;
            if available >= group_body_h + area_style.border_top_width + area_style.padding_top {
                Some((target_page_idx, area_top))
            } else {
                None
            }
        } else {
            None
        };

        let mut current_idx = 0usize;
        let mut current_line = 0usize;
        let mut first_group_page = true;
        let (start_page_idx, start_area_top) = match pack_decision {
            Some((p, top)) => (p, top),
            None => {
                if pages_fragments.len() >= max_pages {
                    for &_i in group {
                        *dropped = dropped.saturating_add(1);
                    }
                    continue;
                }
                pages_fragments.push(Vec::new());
                let p = pages_fragments.len() - 1;
                (p, margins.top + ENDNOTES_AREA_GAP_PT)
            }
        };

        // Per-group state — we may iterate across multiple
        // continuation pages until the group is fully painted.
        let mut active_page_idx = start_page_idx;
        let mut active_area_top = start_area_top;

        loop {
            // Issue 343 — the continuation loop is bounded (every
            // iteration either finishes the group or pushes a fresh
            // page, and the `max_pages` cap breaks out), but honour
            // the pipeline deadline between continuation pages anyway
            // so `max_render_seconds` can interrupt from inside the
            // stage.
            check_assemble_deadline(deadline)?;
            if current_idx >= group.len() {
                break;
            }
            // Geometry for this page slice of the group.
            let area_top = active_area_top;
            let header_h = if first_group_page {
                header_h_first
            } else {
                header_h_cont
            };
            let _ = header_h_first; // pinned in scope above for clarity
                                    // The rule always sits at `area_top` — when packing onto a
                                    // body page the caller already lifted `area_top` above the
                                    // body's bottom by `ENDNOTES_AREA_GAP_PT`; on a fresh
                                    // continuation page `area_top == margins.top`.
            let rule_y = area_top;
            let body_top = rule_y + area_style.border_top_width + area_style.padding_top;
            // Per-page budget (body lines available below the header).
            let page_bottom_y = page_size.height() - margins.bottom;
            let budget = (page_bottom_y - body_top).max(0.0);

            // 1. Optional background fill spanning the area's vertical
            //    extent on this page. The background hugs `area_top`
            //    rather than the top margin so packing onto a body
            //    page doesn't over-paint trailing body lines.
            if let Some(bg) = area_style.background_color {
                let bg_height = (page_bottom_y - area_top).max(0.0);
                pages_fragments[active_page_idx].push(Fragment::Rect(RectFragment {
                    x: margins.left,
                    y: area_top,
                    w: content_width,
                    h: bg_height,
                    fill: Some(otisk_style::css::value::Color::Rgb(bg)),
                    spot: None,
                    overprint_fill: None,
                    // Engine-generated endnote-area background — no
                    // border-radius surface.
                    radii: BorderRadii::default(),
                }));
            }
            // 2. Optional rule.
            if area_style.border_top_width > 0.0 {
                pages_fragments[active_page_idx].push(Fragment::Rect(RectFragment {
                    x: margins.left,
                    y: rule_y,
                    w: content_width,
                    h: area_style.border_top_width,
                    fill: Some(otisk_style::css::value::Color::Rgb(
                        area_style.border_top_color,
                    )),
                    spot: None,
                    overprint_fill: None,
                    radii: BorderRadii::default(),
                }));
            }
            // Discard the dead-code lint on `header_h` — it's part of
            // the geometric story even when the body-budget loop
            // doesn't read it directly (we read `body_top` + budget
            // instead which already incorporates the header math).
            let _ = header_h;
            let _ = budget;

            let mut cursor_y = body_top;
            // Stack bodies onto the current page until the page fills
            // up or the group runs out.
            while current_idx < group.len() {
                let endnote_i = group[current_idx];
                let layout = &inline_layouts[endnote_i];
                let total_lines = layout.line_fragments.len();
                if current_line >= total_lines {
                    current_idx += 1;
                    current_line = 0;
                    continue;
                }
                let available = page_bottom_y - cursor_y;
                if available <= 0.0 {
                    break;
                }
                let line_split = greatest_line_split(layout, current_line, total_lines, available);
                if line_split == current_line {
                    if cursor_y > body_top + 0.001 {
                        break;
                    }
                    let one_line = current_line + 1;
                    paint_endnote_lines(
                        layout,
                        current_line,
                        one_line.min(total_lines),
                        margins.left,
                        cursor_y,
                        &mut pages_fragments[active_page_idx],
                    );
                    cursor_y += slice_height(layout, current_line, one_line.min(total_lines));
                    current_line = one_line.min(total_lines);
                    continue;
                }
                paint_endnote_lines(
                    layout,
                    current_line,
                    line_split,
                    margins.left,
                    cursor_y,
                    &mut pages_fragments[active_page_idx],
                );
                cursor_y += slice_height(layout, current_line, line_split);
                current_line = line_split;
                if current_line >= total_lines {
                    current_idx += 1;
                    current_line = 0;
                } else {
                    break;
                }
            }

            if current_idx >= group.len() {
                break;
            }

            // The group still has bodies left — allocate a fresh
            // continuation page after the active page and continue.
            if pages_fragments.len() >= max_pages {
                // Past the page cap; drop the remainder.
                for _ in current_idx..group.len() {
                    *dropped = dropped.saturating_add(1);
                }
                break;
            }
            pages_fragments.push(Vec::new());
            active_page_idx = pages_fragments.len() - 1;
            active_area_top = margins.top;
            first_group_page = false;
        }
    }
    Ok(())
}

/// Issue 135 — bottom-most y (in page coordinates) currently used by
/// fragments on a page. Inspects every fragment with a y-coordinate +
/// height and returns the maximum lower edge. Returns
/// `f32::NEG_INFINITY` for an empty page (the caller falls back to the
/// top margin when packing).
pub(crate) fn page_used_bottom_y(fragments: &[Fragment]) -> f32 {
    let mut max_bottom = f32::NEG_INFINITY;
    for f in fragments {
        match f {
            Fragment::Glyph(g) => {
                // Issue 295 — a glyph's `y` is the *line box top*
                // (`LineFragment::y_top`), NOT its baseline: the PDF emit
                // pass derives the baseline as `y + ascent_pt` (see
                // `crate::pdf::content` — `pdf_baseline_y = page.height -
                // (engine_y + ascent_pt)`). The line *box* therefore
                // extends a full `line-height` below `g.y`, so the
                // glyph's lower edge is `g.y + line_height`.
                //
                // The old factor `g.y + 0.25 × font_size` assumed `y` was
                // the baseline and added only a quarter-em — which lands
                // *inside* the line box (line-height ≥ `font-size`). That
                // underestimate made the endnotes opportunistic-packing
                // anchor the area top (rule + padding + margin) inside the
                // last body line, so the `@endnotes` border-top struck
                // through it.
                //
                // The glyph fragment carries no line-height, so use a
                // conservative `1.5 × font_size` lower bound: it clears a
                // `line-height: normal` line (≈ `1.362 × font-size` for
                // the bundled Noto Sans) and anything up to `1.5`. This
                // only pushes the endnotes area down to clear the body; it
                // is used solely by endnotes packing (single caller).
                let bot = g.y + g.glyph.font_size_pt * 1.5;
                if bot > max_bottom {
                    max_bottom = bot;
                }
            }
            Fragment::Rect(r) => {
                let bot = r.y + r.h;
                if bot > max_bottom {
                    max_bottom = bot;
                }
            }
            Fragment::Image(img) => {
                let bot = img.y + img.h;
                if bot > max_bottom {
                    max_bottom = bot;
                }
            }
            Fragment::Border(b) => {
                let bot = b.y + b.h;
                if bot > max_bottom {
                    max_bottom = bot;
                }
            }
            Fragment::Link(lk) => {
                let bot = lk.y + lk.h;
                if bot > max_bottom {
                    max_bottom = bot;
                }
            }
            Fragment::BackgroundImage(bg) => {
                let bot = bg.clip_y + bg.clip_h;
                if bot > max_bottom {
                    max_bottom = bot;
                }
            }
            // Issue 439 — the gradient's clip rect contributes its
            // bottom edge.
            Fragment::Gradient(g) => {
                let bot = g.clip_y + g.clip_h;
                if bot > max_bottom {
                    max_bottom = bot;
                }
            }
            Fragment::Shadow(s) => {
                let bot = s.y + s.h;
                if bot > max_bottom {
                    max_bottom = bot;
                }
            }
            // Issue 192 — transform markers carry no bbox of their own;
            // the wrapped fragments contribute to the bottom-edge calc
            // through their own arms.
            Fragment::TransformBegin { .. } | Fragment::TransformEnd => {}
            // Issue 196 — clip markers carry the clip rect but
            // contribute nothing to the page's used-bottom-y; the
            // clipped content's own fragments drive that.
            Fragment::ClipBegin { .. } | Fragment::ClipEnd => {}
            // Issue 229 — clip-path shape clip markers, same reason.
            Fragment::ClipBeginInset { .. }
            | Fragment::ClipBeginPolygon { .. }
            | Fragment::ClipPathEnd => {}
            // Issue 199 — opacity markers carry no bbox.
            Fragment::OpacityBegin { .. } | Fragment::OpacityEnd => {}
        }
    }
    max_bottom
}

/// Issue 109 — paint a `[start, end)` line range of an endnote body
/// onto `fragments` at origin `(x_origin, y_top)`. Shares the per-glyph
/// emission shape with `emit_footnotes`' inner loop.
pub(crate) fn paint_endnote_lines(
    layout: &otisk_layout::inline::InlineLayout,
    start: usize,
    end: usize,
    x_origin: f32,
    slice_origin_y: f32,
    fragments: &mut Vec<Fragment>,
) {
    if start >= end || layout.line_fragments.is_empty() {
        return;
    }
    let y0 = layout.line_fragments[start].y_top;
    for line in &layout.line_fragments[start..end] {
        let line_y_top = slice_origin_y + (line.y_top - y0);
        for g in &line.glyphs {
            let page_x = x_origin + g.x;
            // Issue 96 — `InlineGlyph` (`GlyphFragment`) is `!Copy`.
            let inner = otisk_layout::inline::GlyphFragment {
                x: page_x,
                ..g.clone()
            };
            fragments.push(Fragment::Glyph(PlacedGlyph {
                x: page_x,
                // Issue 174 — per-glyph baseline alignment.
                y: line_y_top + g.y_offset_pt,
                glyph: inner,
                overprint_fill: None,
            }));
        }
    }
}

/// Issue 91 (56.1) — one slice of a footnote body assigned to a page.
///
/// Phase 3's `emit_footnotes` assigned **whole** footnotes per page;
/// the line-split path introduced here records the `[line_start,
/// line_end)` half-open range of `InlineLayout::line_fragments` that
/// belongs on the page. `continued_from_previous` carries the head/tail
/// state across the per-page assignment loop into the emit pass so the
/// "continued from previous" marker only fires on the destination
/// page (not on the origin page that just split a body).
#[derive(Clone, Copy, Debug)]
pub(crate) struct FootnoteSlice {
    pub(crate) footnote_idx: usize,
    pub(crate) line_start: usize,
    pub(crate) line_end: usize,
    pub(crate) continued_from_previous: bool,
}

/// Issue 91 (56.1) — height in points of the `[start, end)` line
/// range of an inline-laid footnote body. Computed as `last.y_top +
/// face_line_height - first.y_top`, approximated as
/// `(end - start) * (total / line_count)` when the layout's line
/// vector is non-empty.
pub(crate) fn slice_height(
    layout: &otisk_layout::inline::InlineLayout,
    start: usize,
    end: usize,
) -> f32 {
    if layout.line_fragments.is_empty() || start >= end {
        return 0.0;
    }
    let n = layout.line_fragments.len();
    if start == 0 && end == n {
        return layout.total_height_pt;
    }
    let per_line = layout.total_height_pt / n as f32;
    per_line * (end - start) as f32
}

/// Issue 91 (56.1) — find the largest `split` index in
/// `(start, end]` such that the line range `[start, split)` fits in
/// `budget` points. Returns `start` when not even the first line
/// fits.
pub(crate) fn greatest_line_split(
    layout: &otisk_layout::inline::InlineLayout,
    start: usize,
    end: usize,
    budget: f32,
) -> usize {
    if budget <= 0.0 || layout.line_fragments.is_empty() || start >= end {
        return start;
    }
    let n = layout.line_fragments.len();
    let per_line = layout.total_height_pt / n as f32;
    if per_line <= 0.0 {
        return start;
    }
    let fit_lines = (budget / per_line).floor() as usize;
    (start + fit_lines).min(end)
}

/// Issue 91 (56.1) — paint one UA-default continuation marker line
/// at `(x, y)` on `fragments`. The text is shaped with the bundled
/// fallback face at 8pt italic mid-gray.
///
/// Falls back to a one-pen-width emit (no glyphs) when the bundled
/// face fails to load — never panics, mirroring the margin-box
/// shaping path.
pub(crate) fn paint_continuation_marker(
    text: &str,
    x_origin: f32,
    y_top: f32,
    font_provider: &dyn FontProvider,
    fragments: &mut Vec<Fragment>,
) {
    // Phase 1's `FontStyle` enum only carries `Normal` (italic is filed
    // for a later issue). Continuation markers therefore paint in the
    // upright variant — the mid-gray tint + smaller font size still
    // distinguishes them from body lines.
    let handle = font_provider
        .lookup(
            &[otisk_style::atom::AtomString::from(
                otisk_text::DEFAULT_FAMILY,
            )],
            400,
            otisk_layout::inline::FontStyle::Normal,
        )
        .unwrap_or(otisk_layout::inline::FontHandle::BUNDLED);
    let face_wrapper = font_provider.face(handle);
    // Issue 412 — cached rustybuzz face at the recorded collection
    // index, not a fresh index-0 re-parse (wrong face for `.ttc#N`).
    // The metric math below stays on `face_wrapper.face`, which the
    // loader already parsed at the correct index.
    let Some(rb_face) = face_wrapper.rb_face() else {
        return;
    };
    let upem = f32::from(face_wrapper.face.units_per_em());
    let font_size_pt = FOOTNOTE_CONTINUED_FONT_SIZE_PT;
    let scale = font_size_pt / upem;

    let mut buf = rustybuzz::UnicodeBuffer::new();
    buf.push_str(text);
    buf.set_direction(rustybuzz::Direction::LeftToRight);
    buf.set_script(rustybuzz::script::LATIN);
    let glyph_buf = rustybuzz::shape(rb_face, &[], buf);
    let infos = glyph_buf.glyph_infos();
    let positions = glyph_buf.glyph_positions();

    let mut pen_x = x_origin;
    let mut current_cluster: Option<u32> = None;
    for (info, pos) in infos.iter().zip(positions.iter()) {
        let advance = pos.x_advance as f32 * scale;
        // Map the cluster's first source byte back to the originating
        // unicode codepoint so the ToUnicode CMap can round-trip
        // glyphs ⇒ text. Cluster byte offset is into `text`; identical
        // to the margin-box shaping path.
        let is_new_cluster = Some(info.cluster) != current_cluster;
        let cluster_byte = info.cluster as usize;
        let codepoint = if is_new_cluster {
            text.get(cluster_byte..)
                .and_then(|s| s.chars().next())
                .map(|c| c as u32)
        } else {
            None
        };
        current_cluster = Some(info.cluster);
        let glyph = otisk_layout::inline::GlyphFragment {
            x: pen_x,
            glyph_id: info.glyph_id,
            advance,
            font_handle: handle,
            // Issue 96 — `GlyphFragment.color` widened to `Color`.
            color: otisk_style::css::value::Color::Rgb(footnote_continued_color()),
            font_size_pt,
            codepoint,
            // Issue 281 — continuation-marker text is ASCII and uses no
            // GSUB ligature features (the shaping call passes an empty
            // feature set); leave additional-codepoints empty.
            additional_codepoints: Vec::new(),
            page_counter: None,
            target_counter: None,
            link_box: None,
            // Continuation-marker text sits on the page baseline — no
            // `vertical-align` shift applies.
            baseline_shift_pt: 0.0,
            y_offset_pt: 0.0,
            text_decoration: otisk_style::computed::style::TextDecorationLine::None,
            // Issue 206 — continuation-marker glyphs paint without any
            // text-decoration sub-fields (line is None above); defaults
            // match the ComputedStyle initial values.
            text_decoration_color: None,
            text_decoration_style: otisk_style::css::property::TextDecorationStyleValue::Solid,
            text_decoration_thickness: None,
            // Issue 227 — continuation marker has no underline so the
            // offset is irrelevant; default `None` matches the
            // ComputedStyle initial.
            text_underline_offset: None,
            // Issue 330 — marker text is never a synthesized break hyphen.
            is_break_hyphen: false,
            is_word_space: false,
            // Issue 362 — thread the GPOS placement offsets from the
            // shaper. The continuation-marker text is plain ASCII so
            // both are zero in practice (byte-identical emit), but the
            // honest plumbing keeps this shaper in lock-step with the
            // body-flow / margin-box fix.
            #[allow(clippy::cast_precision_loss)]
            gpos_x_offset_pt: pos.x_offset as f32 * scale,
            #[allow(clippy::cast_precision_loss)]
            gpos_y_offset_pt: pos.y_offset as f32 * scale,
            // Issue 377 — re-shaped folio glyphs are never leaders.
            leader: None,
        };
        fragments.push(Fragment::Glyph(PlacedGlyph {
            x: pen_x,
            // Issue 416 — `PlacedGlyph.y` is the LINE-BOX TOP by the
            // engine-wide convention (see the `otisk-pdf` content.rs
            // module header): both backends derive the baseline by
            // adding the font's ascent themselves. The pre-416 emit
            // stored `y_top + ascender_pt` (a baseline), so the
            // backends added the ascent a second time and the marker
            // painted one full ascent below its reserved band,
            // overlapping the first footnote body line.
            y: y_top,
            glyph,
            overprint_fill: None,
        }));
        pen_x += advance;
    }
}

/// The width in points of the `border-top` rule a `@footnote` or
/// `@endnotes` block declares. `none` and `hidden` suppress the rule;
/// a style without a width is CSS's `medium` (3pt); neither keeps the
/// engine's `default_pt`. A length resolves with `em` against
/// `font_size` and `rem` against `root_font_size`; a percentage, which
/// has no basis here, keeps `default_pt`.
fn note_rule_width(
    bs: &otisk_style::css::property::BorderShorthand,
    default_pt: f32,
    font_size: f32,
    root_font_size: f32,
) -> f32 {
    use otisk_style::css::property::BorderStyleValue;
    if matches!(
        bs.style,
        Some(BorderStyleValue::None | BorderStyleValue::Hidden)
    ) {
        return 0.0;
    }
    match bs.width {
        None if bs.style.is_none() => default_pt,
        None => 3.0,
        Some(lv) => {
            otisk_style::computed::compute::resolve_length_pt(lv, font_size, root_font_size)
                .unwrap_or(default_pt)
        }
    }
}

/// The root element's computed `font-size`: the style of the first box
/// in document order that an element generated. The default font size
/// when no element generated a box.
pub(crate) fn root_element_font_size(arena: &BoxArena) -> f32 {
    fn first_element_box(arena: &BoxArena, id: BoxId) -> Option<BoxId> {
        let b = arena.get(id);
        if b.dom_node().is_some() {
            return Some(id);
        }
        b.children()
            .iter()
            .find_map(|&c| first_element_box(arena, c))
    }
    first_element_box(arena, arena.root)
        .map_or(otisk_style::computed::style::DEFAULT_FONT_SIZE_PT, |id| {
            arena.get(id).style().font_size
        })
}

/// Issue 91 (56.4) — resolved `@footnote` area style for one page.
///
/// Each field is pre-folded to the engine's effective value: the
/// border-top width and colour come from a CSS `BorderShorthand`
/// declared inside the `@page { @footnote { border-top: … } }`, with
/// the engine default (0.5pt black) restored when the rule's width
/// is zero / style is `none` / no rule fires.
///
/// Issue 121 (Phase 6 follow-up to Issue 98) — `border_top_color`
/// widened from sRGB `Rgb` to typed [`otisk_style::css::value::Color`]
/// so author-declared `@footnote { border-top: 1pt solid cmyk(...) }`
/// flows verbatim into the page-bottom rule emit. `Color::Named` /
/// `Color::Spot` own a `String`, so this struct is no longer `Copy`.
#[derive(Clone, Debug)]
pub(crate) struct ResolvedFootnoteAreaStyle {
    border_top_width: f32,
    border_top_color: otisk_style::css::value::Color,
    padding_top: f32,
    background_color: Option<otisk_style::css::value::Rgb>,
}

/// Issue 91 (56.4) — walk `page_rules` in cascade order (Issue 415 —
/// the shared [`crate::at_page::matching_rules_in_cascade_order`]
/// iterator: Default-bucket rules in source order, then parity, then
/// `:first`), folding each matching rule's `@footnote` block per
/// descriptor. Returns the engine defaults when no `@page` rule
/// declares an `@footnote` block for this page.
///
/// `root_font_size` is the root element's: a `border-top` width in `rem`
/// resolves against it, and one in `em` against the area's `font-size`
/// (the last one the matching `@footnote` blocks declare), which
/// defaults to it.
pub(crate) fn resolve_footnote_area_style(
    page_index_1_based: u32,
    page_rules: &[otisk_style::css::ParsedPageRule],
    root_font_size: f32,
) -> ResolvedFootnoteAreaStyle {
    // Engine defaults — match the Phase 3 baseline (0.5pt black rule,
    // zero padding-top, no background fill).
    //
    // Issue 121 — `border_top_color` is typed `Color` (was `Rgb`); the
    // default wraps the sRGB-black byte triple in `Color::Rgb` so the
    // emit branch that keys off the variant (RGB → filled rect; typed
    // CMYK / named / spot → stroke) hits the byte-identical
    // pre-Issue-121 path when no `@footnote { border-top }` declares
    // an override.
    let mut style = ResolvedFootnoteAreaStyle {
        border_top_width: FOOTNOTE_RULE_THICKNESS_PT,
        border_top_color: otisk_style::css::value::Color::Rgb(otisk_style::css::value::Rgb::new(
            0, 0, 0,
        )),
        padding_top: 0.0,
        background_color: None,
    };
    let footnote_rules = || {
        crate::at_page::matching_rules_in_cascade_order(page_index_1_based, page_rules)
            .filter_map(|rule| rule.footnote_at_rule.as_ref())
    };
    let area_font_size = footnote_rules()
        .filter_map(|fb| fb.font_size)
        .last()
        .unwrap_or(root_font_size);
    for fb in footnote_rules() {
        if let Some(bs) = fb.border_top.as_ref() {
            style.border_top_width = note_rule_width(
                bs,
                FOOTNOTE_RULE_THICKNESS_PT,
                area_font_size,
                root_font_size,
            );
            // Issue 121 (closes the Issue 98 follow-up for `@footnote`
            // border-top) — `BorderShorthand.color` is typed `Color`;
            // `ResolvedFootnoteAreaStyle.border_top_color` is now typed
            // `Color` too, so the declared variant survives verbatim
            // (no `.to_rgb_fallback()` collapse). The emit branch keys
            // off the variant: `Color::Rgb` stays on the filled-rect
            // path (WASM-parity byte-identical), CMYK / named / spot
            // route through `Fragment::Border` →
            // `set_stroke_for_intent_color` so author-declared
            // `cmyk(0,0,0,0.6)` lands as `0 0 0 0.6 K` under a CMYK
            // output intent.
            if let Some(c) = bs.color.as_ref() {
                style.border_top_color = c.clone();
            }
        }
        if let Some(pt) = fb.padding_top {
            style.padding_top = pt;
        }
        if let Some(bg) = fb.background_color {
            style.background_color = Some(bg);
        }
    }
    style
}

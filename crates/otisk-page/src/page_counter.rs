//! Issue 49 — post-layout page-counter substitution pass.
//!
//! [`otisk_style::computed::counters::resolve_counters`] (Issue 48)
//! materialises author counters at compute time. Page-flow counters
//! (`counter(page)` / `counter(pages)`) are different — their value is
//! a function of the page-flow loop's bookkeeping ([`super::layout_document`])
//! which runs **after** compute and box-tree construction. We therefore
//! split the resolution into two passes:
//!
//! 1. **Pass 1 (build / layout):** the box-tree builder emits a run of
//!    ASCII digit `'0'` placeholder bytes per `counter(page)` /
//!    `counter(pages)` reference — sized from the `max_pages` resource
//!    limit in body flow, and from the exact formatted value in `@page`
//!    margin boxes (resolved per page after pagination) — and records
//!    the byte range on the originating
//!    [`otisk_box_tree::tree::Box::Text`]. The shape pass tags the
//!    resulting [`otisk_layout::inline::GlyphFragment`]s with a
//!    [`otisk_style::css::property::PageCounterTag`] carrying the
//!    counter kind, the declared style, and the glyph's byte offset
//!    within the placeholder run. Layout proceeds normally — K-P
//!    scores the run's advance like any other digits so line widths
//!    reflect the honest reservation.
//! 2. **Pass 2 (this module):** walks the laid-out [`super::Document`]'s
//!    `Fragment::Glyph` list per page, groups consecutive tagged glyphs
//!    into placeholder runs (same kind + style, strictly increasing
//!    `placeholder_offset` — the Issue 344 mechanism), computes the
//!    resolved value (1-based page index for `Page`; the document's
//!    total page count for `Pages`), formats it through the declared
//!    [`otisk_style::css::property::CounterStyle`] (Issue 418 — closes
//!    DEVIATIONS Issue 49.1), re-shapes the value string through the
//!    same font provider used at layout time, and **substitutes the
//!    run right-anchored at its right edge** so the PDF emit pass sees
//!    a paint-ready document.
//!
//! ## Width invariant — honest reservation + right anchor (Issue 418)
//!
//! The original Issue 49 design reserved a *single* `'0'` digit and
//! emitted the resolved value by pen-advance from the placeholder's
//! left edge — a multi-digit value ("Page 12 of 120") extended into
//! whatever followed on the line because the substitution never
//! re-measures. Issue 418 ports the Issue 344 `target-counter()`
//! treatment, both halves **single-pass** (no relayout loop — the
//! Prince 15.3 infinite-loop class stays structurally impossible):
//!
//! 1. **Honest reservation.** Body flow reserves the decimal digit
//!    count of the `max_pages` resource limit; margin boxes (resolved
//!    per page, after pagination) reserve exactly the formatted
//!    value's character count, so slot alignment is computed against
//!    the real substituted width.
//! 2. **Right anchor.** The re-shaped value is emitted so its *right*
//!    edge coincides with the placeholder run's right edge. A value
//!    narrower than the reservation leaves its slack on the left,
//!    bounded by the reservation, so the value can never extend past
//!    the content the breaker placed after it.
//!
//! Non-decimal styles can exceed a digit-based body-flow reservation
//! (e.g. `lxxxviii`); the right anchor then grows leftward — degraded
//! but never past the right margin. Margin boxes size the reservation
//! from the formatted value, so they never under-reserve.
//!
//! ## Determinism
//!
//! The walk is in fragment-emission order (the page-flow loop's
//! deterministic ordering); per-glyph substitution uses
//! [`rustybuzz::shape`] which is deterministic across runs and
//! platforms (a Phase 0 spike already verified this for the WASM
//! parity contract). Identical input → identical substituted
//! [`super::Document`] → identical PDF bytes.

use crate::fragment::{Fragment, PlacedGlyph};
use crate::Document;
use otisk_layout::inline::FontStyle;
use otisk_layout::inline::{FontProvider, GlyphFragment};
use otisk_style::computed::counters::format_counter;
use otisk_style::css::property::PageCounterKind;

/// Walk [`Document::pages`] and substitute every placeholder glyph
/// produced by `counter(page)` / `counter(pages)` with the resolved
/// page-counter value.
///
/// `font_provider` is the same provider used for the layout pass — the
/// re-shape uses it so the substituted glyphs share font metrics with
/// the surrounding text.
pub fn substitute_page_counters(document: &mut Document, font_provider: &dyn FontProvider) {
    // Capture the total page count once — the pages vec doesn't shrink
    // mid-walk, but threading it via a local makes the contract
    // explicit ("the value frozen at the start of pass 2 is what
    // `counter(pages)` resolves to").
    let total_pages = document.pages.len();
    for (page_idx, page) in document.pages.iter_mut().enumerate() {
        substitute_in_page(page_idx, total_pages, page, font_provider);
    }
}

/// Per-page substitution. Walks the page's fragments once, builds a
/// new fragments vec with placeholder glyphs replaced by re-shaped
/// resolved glyphs in-place.
fn substitute_in_page(
    page_idx: usize,
    total_pages: usize,
    page: &mut crate::Page,
    font_provider: &dyn FontProvider,
) {
    // Quick gate: if no glyph on this page carries a page_counter tag,
    // we skip the rebuild entirely. The byte-identical no-page-counter
    // path keys off this — the 5 WASM-parity baseline fixtures don't
    // emit any page-counter content, so this short-circuit fires for
    // every one of them.
    let has_any = page.fragments.iter().any(|f| {
        matches!(
            f,
            Fragment::Glyph(PlacedGlyph {
                glyph: GlyphFragment {
                    page_counter: Some(_),
                    ..
                },
                ..
            })
        )
    });
    if !has_any {
        return;
    }

    // Build a new fragments vec — most fragments pass through
    // unchanged; placeholder runs are replaced with the re-shaped
    // resolved glyphs, right-anchored at the run's right edge.
    // Issue 482 — `mem::take` rather than `drain(..).collect()`: identical
    // semantics (the page's vec ends up empty, `fragments` owns every element
    // in order) with one allocation instead of two. `clippy::drain_collect`,
    // which reaches field expressions as of clippy 1.98.
    let fragments: Vec<Fragment> = std::mem::take(&mut page.fragments);
    let mut out: Vec<Fragment> = Vec::with_capacity(fragments.len());
    let mut iter = fragments.into_iter().peekable();
    while let Some(fragment) = iter.next() {
        let first = match fragment {
            Fragment::Glyph(placed) if placed.glyph.page_counter.is_some() => placed,
            other => {
                out.push(other);
                continue;
            }
        };
        // Issue 418 — collect the rest of this placeholder's glyph
        // run: consecutive `Fragment::Glyph`s carrying the same
        // (kind, style) tag with strictly increasing
        // `placeholder_offset` (the Issue 344 grouping mechanism). An
        // offset reset (or any other fragment) ends the run — that is
        // how two *adjacent* placeholders of the same kind stay two
        // independent substitutions.
        let tag = first.glyph.page_counter.expect("matched Some above");
        let mut run: Vec<PlacedGlyph> = vec![first];
        let mut last_offset = tag.placeholder_offset;
        while let Some(Fragment::Glyph(next)) = iter.peek() {
            let continues = next.glyph.page_counter.is_some_and(|t| {
                t.kind == tag.kind && t.style == tag.style && t.placeholder_offset > last_offset
            });
            if !continues {
                break;
            }
            let Some(Fragment::Glyph(next)) = iter.next() else {
                unreachable!("peeked Fragment::Glyph above");
            };
            last_offset = next
                .glyph
                .page_counter
                .expect("continuation carries a tag")
                .placeholder_offset;
            run.push(next);
        }

        let value = resolved_value(tag.kind, page_idx, total_pages);
        let formatted = format_counter(value, get_counter_style(&run[0].glyph));
        extend_with_resolved_glyphs(&mut out, &run, &formatted, font_provider);
    }
    page.fragments = out;
}

/// Compute the resolved page-counter value (1-based for `Page`; total
/// page count for `Pages`).
#[inline]
fn resolved_value(kind: PageCounterKind, page_idx: usize, total_pages: usize) -> i32 {
    match kind {
        PageCounterKind::Page => (page_idx as i32).saturating_add(1),
        PageCounterKind::Pages => total_pages as i32,
    }
}

/// Single dispatch point for the number-formatting style of a
/// page-counter placeholder glyph. Issue 418 (closes DEVIATIONS Issue
/// 49.1) — the [`otisk_style::css::property::PageCounterTag`] carried
/// on the glyph threads the `counter(page, <style>)` style parsed at
/// the call site through the box-tree → fragment hop, so roman
/// front-matter folios (`i`, `ii`, `iii`) and alpha annexes render in
/// the declared style. Untagged glyphs (unreachable from the
/// substitution caller, which only sees tagged runs) fall back to the
/// CSS default `decimal`.
#[inline]
fn get_counter_style(glyph: &GlyphFragment) -> otisk_style::css::property::CounterStyle {
    glyph
        .page_counter
        .map_or(otisk_style::css::property::CounterStyle::Decimal, |t| {
            t.style
        })
}

/// Re-shape `formatted` through the same font + style as the
/// placeholder run's first glyph and push one [`Fragment::Glyph`] per
/// resulting glyph at advancing pen positions, **right-anchored**: the
/// emitted value's right edge coincides with the run's right edge
/// (`last.x + last.advance`), so a value narrower than the honest
/// reservation leaves its slack on the left and a wider one grows
/// leftward — never extending past the content layout placed after
/// the run (Issue 418, the Issue 344 treatment).
///
/// `run` is never empty (the caller seeds it with the first tagged
/// glyph).
fn extend_with_resolved_glyphs(
    out: &mut Vec<Fragment>,
    run: &[PlacedGlyph],
    formatted: &str,
    font_provider: &dyn FontProvider,
) {
    let placed = &run[0];
    let last = &run[run.len() - 1];
    let glyphs = shape_value_with_font(
        formatted,
        placed.glyph.font_handle,
        placed.glyph.font_size_pt,
        font_provider,
    );
    let right_edge = last.x + last.glyph.advance;
    let total_width: f32 = glyphs.iter().map(|(_, advance, _)| advance).sum();
    let mut pen_x = right_edge - total_width;
    let y = placed.y;
    for (gid, advance, codepoint) in glyphs {
        out.push(Fragment::Glyph(PlacedGlyph {
            x: pen_x,
            y,
            glyph: GlyphFragment {
                x: pen_x,
                glyph_id: gid,
                advance,
                font_handle: placed.glyph.font_handle,
                // Issue 96 — `Color` is `Clone` not `Copy`.
                color: placed.glyph.color.clone(),
                font_size_pt: placed.glyph.font_size_pt,
                codepoint,
                // Issue 281 — substituted page-counter glyphs are
                // single-codepoint digits (or alpha numerals) with no
                // ligature cluster aggregation, so the additional-
                // codepoints seam stays empty.
                additional_codepoints: Vec::new(),
                // The substituted glyph is the *resolved* value — no
                // further substitution should fire on a second pass.
                page_counter: None,
                // Issue 329 — a page-counter placeholder is never also
                // a target-counter placeholder; the resolved value
                // carries no target tag.
                target_counter: None,
                // Inherit the placeholder's link membership (if any)
                // so a `counter(page)` reference inside an `<a href>`
                // still produces the matching link hit-rectangle on
                // every page.
                link_box: placed.glyph.link_box,
                // Issue 92 — preserve the placeholder's baseline shift
                // so a `counter(page)` inside a `vertical-align: super`
                // run keeps its raised baseline after substitution.
                baseline_shift_pt: placed.glyph.baseline_shift_pt,
                // Issue 174 — preserve the placeholder's per-line
                // alignment offset so a substituted page-counter glyph
                // shares the originating line's baseline.
                y_offset_pt: placed.glyph.y_offset_pt,
                // Issue 182 — preserve text-decoration so a substituted
                // page-counter glyph inherits the underline state of
                // the placeholder run.
                text_decoration: placed.glyph.text_decoration,
                // Issue 206 — preserve the per-longhand sub-fields so
                // a `counter(page)` under a decorated run inherits its
                // colour/style/thickness verbatim.
                text_decoration_color: placed.glyph.text_decoration_color.clone(),
                text_decoration_style: placed.glyph.text_decoration_style,
                text_decoration_thickness: placed.glyph.text_decoration_thickness,
                // Issue 227 — preserve the `text-underline-offset` so
                // a `counter(page)` substituted into a decorated run
                // keeps the same vertical offset as the surrounding
                // glyphs.
                text_underline_offset: placed.glyph.text_underline_offset,
                // Issue 330 — a page-counter placeholder is never the
                // synthesized break hyphen.
                is_break_hyphen: false,
                is_word_space: false,
                // Issue 362 — the substituted value is a fresh LTR run
                // of ASCII digits / alpha numerals; none carry GPOS
                // mark/cursive attachment, so the placement offsets
                // are zero by construction.
                gpos_x_offset_pt: 0.0,
                gpos_y_offset_pt: 0.0,
                // Issue 377 — substituted page-counter glyphs are never leaders.
                leader: None,
            },
            // Issue 77 — inherit the placeholder's overprint flag; the
            // substitution is purely glyph-level, the per-fragment
            // overprint policy doesn't change.
            overprint_fill: placed.overprint_fill,
        }));
        pen_x += advance;
    }
}

/// Shape `text` through the supplied font + size, returning one
/// `(glyph_id, advance_pt, codepoint)` triple per output glyph.
///
/// Mirrors the relevant slice of [`otisk_layout::inline::shape_segment_range`]
/// but pinned to a single segment of ASCII digits so we can keep the
/// signature simple — the substitution path doesn't need bidi runs,
/// hyphenation, or the K-P item stream.
fn shape_value_with_font(
    text: &str,
    handle: otisk_layout::inline::FontHandle,
    font_size_pt: f32,
    font_provider: &dyn FontProvider,
) -> Vec<(u32, f32, Option<u32>)> {
    let face_wrapper = font_provider.face(handle);
    // Issue 412 — use the cached rustybuzz face (parsed at the face's
    // recorded collection index) instead of re-opening the bytes at a
    // hardcoded index 0. For a `.ttc` whose selected face is index ≥ 1
    // the old re-parse shaped against the WRONG face's cmap/GSUB. The
    // substitution path needs no variation coordinates, so the shared
    // cached face (the inline.rs fast path) is correct here.
    let Some(rb_face) = face_wrapper.rb_face() else {
        return Vec::new();
    };
    let upem = f32::from(face_wrapper.face.units_per_em());
    let scale = font_size_pt / upem;

    let mut buf = rustybuzz::UnicodeBuffer::new();
    buf.push_str(text);
    buf.set_direction(rustybuzz::Direction::LeftToRight);
    buf.set_script(rustybuzz::script::LATIN);
    let glyph_buf = rustybuzz::shape(rb_face, &[], buf);

    let infos = glyph_buf.glyph_infos();
    let positions = glyph_buf.glyph_positions();
    let mut out: Vec<(u32, f32, Option<u32>)> = Vec::with_capacity(infos.len());
    let mut current_cluster: Option<u32> = None;
    for (info, pos) in infos.iter().zip(positions.iter()) {
        #[allow(clippy::cast_precision_loss)]
        let advance = pos.x_advance as f32 * scale;
        let is_new_cluster = Some(info.cluster) != current_cluster;
        let codepoint = if is_new_cluster {
            text.get((info.cluster as usize)..)
                .and_then(|s| s.chars().next())
                .map(|c| c as u32)
        } else {
            None
        };
        current_cluster = Some(info.cluster);
        out.push((info.glyph_id, advance, codepoint));
    }
    out
}

// Force `FontStyle` into scope so a future call to
// `font_provider.lookup` (when Phase 3 substitution wants the original
// family chain) doesn't trip a missing import. Used elsewhere in the
// engine, but referenced here defensively.
#[allow(dead_code)]
const _: fn() -> FontStyle = || FontStyle::Normal;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::PageSize;
    use crate::warning::PageWarning;
    use crate::Page;
    use otisk_layout::inline::{BundledFontProvider, FontHandle};
    use otisk_style::css::property::CounterStyle;
    use otisk_style::css::value::Rgb;
    use otisk_style::AtomString;
    use otisk_text::DEFAULT_FAMILY;

    /// Resolve a usable [`FontHandle`] through the bundled provider. The
    /// substitution path calls `provider.face(handle)` which panics if
    /// the handle wasn't issued by this provider, so unit tests must
    /// go through `lookup` first instead of constructing a raw
    /// `FontHandle::BUNDLED`.
    fn bundled_handle(provider: &BundledFontProvider) -> FontHandle {
        let family = AtomString::from(DEFAULT_FAMILY);
        provider
            .lookup(&[family], 400, FontStyle::Normal)
            .expect("bundled provider must resolve the default family")
    }

    fn make_page(fragments: Vec<Fragment>) -> Page {
        Page {
            fragments,
            ..Page::default()
        }
    }

    /// Issue 418 — full-tag placeholder constructor: declared style +
    /// byte offset within the honest-reservation run.
    fn make_placeholder_glyph_styled(
        x: f32,
        y: f32,
        kind: PageCounterKind,
        style: CounterStyle,
        placeholder_offset: usize,
        handle: FontHandle,
    ) -> Fragment {
        Fragment::Glyph(PlacedGlyph {
            x,
            y,
            glyph: GlyphFragment {
                x,
                glyph_id: 999,
                advance: 6.0,
                font_handle: handle,
                color: otisk_style::css::value::Color::Rgb(Rgb {
                    r: 0,
                    g: 0,
                    b: 0,
                    a: 255,
                }),
                font_size_pt: 12.0,
                codepoint: Some('0' as u32),
                additional_codepoints: Vec::new(),
                page_counter: Some(otisk_style::css::property::PageCounterTag {
                    kind,
                    style,
                    placeholder_offset,
                }),
                target_counter: None,
                link_box: None,
                baseline_shift_pt: 0.0,
                y_offset_pt: 0.0,
                text_decoration: otisk_style::computed::style::TextDecorationLine::None,
                text_decoration_color: None,
                text_decoration_style: otisk_style::css::property::TextDecorationStyleValue::Solid,
                text_decoration_thickness: None,
                text_underline_offset: None,
                is_break_hyphen: false,
                is_word_space: false,
                gpos_x_offset_pt: 0.0,
                gpos_y_offset_pt: 0.0,
                // Issue 377 — substituted page-counter glyphs are never leaders.
                leader: None,
            },
            overprint_fill: None,
        })
    }

    /// Pre-418 shape: a single-glyph decimal placeholder at offset 0.
    fn make_placeholder_glyph(
        x: f32,
        y: f32,
        kind: PageCounterKind,
        handle: FontHandle,
    ) -> Fragment {
        make_placeholder_glyph_styled(x, y, kind, CounterStyle::Decimal, 0, handle)
    }

    /// Issue 418 — an N-glyph honest-reservation placeholder run for
    /// `kind` / `style` starting at `x0` with a 6 pt advance per digit.
    fn make_placeholder_run(
        x0: f32,
        y: f32,
        kind: PageCounterKind,
        style: CounterStyle,
        digits: usize,
        handle: FontHandle,
    ) -> Vec<Fragment> {
        (0..digits)
            .map(|i| {
                #[allow(clippy::cast_precision_loss)]
                let x = x0 + i as f32 * 6.0;
                make_placeholder_glyph_styled(x, y, kind, style, i, handle)
            })
            .collect()
    }

    /// Right edge (`x + advance`) of the rightmost glyph fragment on
    /// `page`.
    fn rightmost_glyph_edge(doc: &Document, page: usize) -> f32 {
        doc.pages[page]
            .fragments
            .iter()
            .filter_map(|fr| match fr {
                Fragment::Glyph(p) => Some(p.x + p.glyph.advance),
                _ => None,
            })
            .fold(f32::NEG_INFINITY, f32::max)
    }

    fn codepoints_on(doc: &Document, page: usize) -> Vec<char> {
        let mut cps = Vec::new();
        for fr in &doc.pages[page].fragments {
            if let Fragment::Glyph(p) = fr {
                if let Some(cp) = p.glyph.codepoint {
                    cps.push(char::from_u32(cp).unwrap());
                }
            }
        }
        cps
    }

    fn make_plain_glyph(x: f32, y: f32, handle: FontHandle) -> Fragment {
        Fragment::Glyph(PlacedGlyph {
            x,
            y,
            glyph: GlyphFragment {
                x,
                glyph_id: 100,
                advance: 5.0,
                font_handle: handle,
                color: otisk_style::css::value::Color::Rgb(Rgb {
                    r: 0,
                    g: 0,
                    b: 0,
                    a: 255,
                }),
                font_size_pt: 12.0,
                codepoint: Some('a' as u32),
                additional_codepoints: Vec::new(),
                page_counter: None,
                target_counter: None,
                link_box: None,
                baseline_shift_pt: 0.0,
                y_offset_pt: 0.0,
                text_decoration: otisk_style::computed::style::TextDecorationLine::None,
                text_decoration_color: None,
                text_decoration_style: otisk_style::css::property::TextDecorationStyleValue::Solid,
                text_decoration_thickness: None,
                text_underline_offset: None,
                is_break_hyphen: false,
                is_word_space: false,
                gpos_x_offset_pt: 0.0,
                gpos_y_offset_pt: 0.0,
                // Issue 377 — substituted page-counter glyphs are never leaders.
                leader: None,
            },
            overprint_fill: None,
        })
    }

    #[test]
    fn resolved_value_page_is_one_based() {
        assert_eq!(resolved_value(PageCounterKind::Page, 0, 3), 1);
        assert_eq!(resolved_value(PageCounterKind::Page, 1, 3), 2);
        assert_eq!(resolved_value(PageCounterKind::Page, 2, 3), 3);
    }

    #[test]
    fn resolved_value_pages_returns_total() {
        assert_eq!(resolved_value(PageCounterKind::Pages, 0, 1), 1);
        assert_eq!(resolved_value(PageCounterKind::Pages, 0, 7), 7);
        assert_eq!(resolved_value(PageCounterKind::Pages, 4, 7), 7);
    }

    #[test]
    fn substitute_replaces_page_placeholder_on_page_one() {
        let provider = BundledFontProvider::new();
        let handle = bundled_handle(&provider);
        let pages = vec![make_page(vec![make_placeholder_glyph(
            10.0,
            20.0,
            PageCounterKind::Page,
            handle,
        )])];
        let mut doc = Document {
            pages,
            page_size: PageSize::A4,
            warnings: Vec::new(),
            string_set_node_pages: std::collections::BTreeMap::new(),
            element_positions: std::collections::BTreeMap::new(),
            outline: Vec::new(),
            baseline_grid_step_pt: 0.0,
        };
        substitute_page_counters(&mut doc, &provider);
        // Page 1's `counter(page)` resolves to "1" → one glyph (the
        // digit '1'). The substituted glyph has the same y / color /
        // size as the placeholder; `page_counter` is cleared. Issue
        // 418 — the substitution is right-anchored: the digit's right
        // edge coincides with the placeholder's right edge
        // (10.0 + 6.0 = 16.0).
        assert_eq!(doc.pages[0].fragments.len(), 1);
        match &doc.pages[0].fragments[0] {
            Fragment::Glyph(p) => {
                assert!(p.glyph.page_counter.is_none());
                assert_eq!(p.glyph.codepoint, Some('1' as u32));
                assert!(
                    (p.x + p.glyph.advance - 16.0).abs() < 1e-3,
                    "substituted digit must right-anchor at the placeholder's right edge (16.0); \
                     got x={} advance={}",
                    p.x,
                    p.glyph.advance
                );
                assert!((p.y - 20.0).abs() < 1e-3);
            }
            other => panic!("expected glyph fragment, got {other:?}"),
        }
    }

    #[test]
    fn substitute_replaces_page_placeholder_on_page_three() {
        let provider = BundledFontProvider::new();
        let handle = bundled_handle(&provider);
        // Three pages, only page 3 carries the placeholder.
        let pages = vec![
            make_page(Vec::new()),
            make_page(Vec::new()),
            make_page(vec![make_placeholder_glyph(
                50.0,
                100.0,
                PageCounterKind::Page,
                handle,
            )]),
        ];
        let mut doc = Document {
            pages,
            page_size: PageSize::A4,
            warnings: Vec::new(),
            string_set_node_pages: std::collections::BTreeMap::new(),
            element_positions: std::collections::BTreeMap::new(),
            outline: Vec::new(),
            baseline_grid_step_pt: 0.0,
        };
        substitute_page_counters(&mut doc, &provider);
        // counter(page) on page 3 → "3" → one glyph (the digit '3').
        assert_eq!(doc.pages[2].fragments.len(), 1);
        match &doc.pages[2].fragments[0] {
            Fragment::Glyph(p) => {
                assert_eq!(p.glyph.codepoint, Some('3' as u32));
            }
            other => panic!("expected glyph fragment, got {other:?}"),
        }
    }

    #[test]
    fn substitute_resolves_pages_to_total_count() {
        let provider = BundledFontProvider::new();
        let handle = bundled_handle(&provider);
        let pages = vec![
            make_page(Vec::new()),
            make_page(vec![make_placeholder_glyph(
                30.0,
                40.0,
                PageCounterKind::Pages,
                handle,
            )]),
            make_page(Vec::new()),
        ];
        let mut doc = Document {
            pages,
            page_size: PageSize::A4,
            warnings: Vec::new(),
            string_set_node_pages: std::collections::BTreeMap::new(),
            element_positions: std::collections::BTreeMap::new(),
            outline: Vec::new(),
            baseline_grid_step_pt: 0.0,
        };
        substitute_page_counters(&mut doc, &provider);
        // 3-page document, counter(pages) resolves to "3" → one glyph.
        assert_eq!(doc.pages[1].fragments.len(), 1);
        match &doc.pages[1].fragments[0] {
            Fragment::Glyph(p) => {
                assert_eq!(p.glyph.codepoint, Some('3' as u32));
            }
            other => panic!("expected glyph fragment, got {other:?}"),
        }
    }

    #[test]
    fn substitute_handles_multi_digit_page() {
        // 12-page document; counter(pages) resolves to "12" → two glyphs.
        let provider = BundledFontProvider::new();
        let handle = bundled_handle(&provider);
        let mut pages: Vec<Page> = (0..12).map(|_| make_page(Vec::new())).collect();
        pages[0].fragments.push(make_placeholder_glyph(
            10.0,
            20.0,
            PageCounterKind::Pages,
            handle,
        ));
        let mut doc = Document {
            pages,
            page_size: PageSize::A4,
            warnings: Vec::new(),
            string_set_node_pages: std::collections::BTreeMap::new(),
            element_positions: std::collections::BTreeMap::new(),
            outline: Vec::new(),
            baseline_grid_step_pt: 0.0,
        };
        substitute_page_counters(&mut doc, &provider);
        // One placeholder → two substitution glyphs.
        assert_eq!(doc.pages[0].fragments.len(), 2);
        let mut codepoints = Vec::new();
        for fr in &doc.pages[0].fragments {
            if let Fragment::Glyph(p) = fr {
                if let Some(cp) = p.glyph.codepoint {
                    codepoints.push(char::from_u32(cp).unwrap());
                }
            }
        }
        assert_eq!(codepoints, vec!['1', '2']);
    }

    #[test]
    fn substitute_leaves_plain_glyphs_alone() {
        let provider = BundledFontProvider::new();
        let handle = bundled_handle(&provider);
        let plain = make_plain_glyph(5.0, 10.0, handle);
        let pages = vec![make_page(vec![plain.clone()])];
        let mut doc = Document {
            pages,
            page_size: PageSize::A4,
            warnings: Vec::new(),
            string_set_node_pages: std::collections::BTreeMap::new(),
            element_positions: std::collections::BTreeMap::new(),
            outline: Vec::new(),
            baseline_grid_step_pt: 0.0,
        };
        substitute_page_counters(&mut doc, &provider);
        assert_eq!(doc.pages[0].fragments.len(), 1);
        assert_eq!(doc.pages[0].fragments[0], plain);
    }

    #[test]
    fn substitute_is_idempotent() {
        let provider = BundledFontProvider::new();
        let handle = bundled_handle(&provider);
        let pages = vec![make_page(vec![make_placeholder_glyph(
            10.0,
            20.0,
            PageCounterKind::Page,
            handle,
        )])];
        let mut doc = Document {
            pages,
            page_size: PageSize::A4,
            warnings: Vec::new(),
            string_set_node_pages: std::collections::BTreeMap::new(),
            element_positions: std::collections::BTreeMap::new(),
            outline: Vec::new(),
            baseline_grid_step_pt: 0.0,
        };
        substitute_page_counters(&mut doc, &provider);
        let snapshot: Vec<_> = doc.pages[0].fragments.clone();
        // Second invocation must be a no-op — the substituted glyphs
        // have `page_counter == None`, so the per-page short-circuit
        // fires before any rebuild.
        substitute_page_counters(&mut doc, &provider);
        assert_eq!(doc.pages[0].fragments, snapshot);
    }

    /// Issue 418 (closes DEVIATIONS Issue 49.1) — the declared counter
    /// style carried on the glyph tag drives the formatting:
    /// `counter(page, lower-roman)` on page 4 renders `iv`.
    #[test]
    fn issue_418_lower_roman_page_renders_roman_numerals() {
        let provider = BundledFontProvider::new();
        let handle = bundled_handle(&provider);
        let mut pages: Vec<Page> = (0..4).map(|_| make_page(Vec::new())).collect();
        pages[3].fragments = make_placeholder_run(
            10.0,
            20.0,
            PageCounterKind::Page,
            CounterStyle::LowerRoman,
            2,
            handle,
        );
        let mut doc = Document {
            pages,
            page_size: PageSize::A4,
            warnings: Vec::new(),
            string_set_node_pages: std::collections::BTreeMap::new(),
            element_positions: std::collections::BTreeMap::new(),
            outline: Vec::new(),
            baseline_grid_step_pt: 0.0,
        };
        substitute_page_counters(&mut doc, &provider);
        assert_eq!(
            codepoints_on(&doc, 3),
            vec!['i', 'v'],
            "counter(page, lower-roman) on page 4 must render `iv`, not `4`"
        );
    }

    /// Issue 418 — `upper-roman` and `lower-alpha` variants reach the
    /// shared `format_counter` core through the page path.
    #[test]
    fn issue_418_upper_roman_and_lower_alpha_styles() {
        let provider = BundledFontProvider::new();
        let handle = bundled_handle(&provider);
        // 3-page doc; upper-roman `counter(page)` on page 3 → "III",
        // lower-alpha `counter(pages)` on page 1 → "c" (3 → c).
        let mut pages: Vec<Page> = (0..3).map(|_| make_page(Vec::new())).collect();
        pages[2].fragments = make_placeholder_run(
            0.0,
            0.0,
            PageCounterKind::Page,
            CounterStyle::UpperRoman,
            3,
            handle,
        );
        pages[0].fragments = make_placeholder_run(
            0.0,
            0.0,
            PageCounterKind::Pages,
            CounterStyle::LowerAlpha,
            1,
            handle,
        );
        let mut doc = Document {
            pages,
            page_size: PageSize::A4,
            warnings: Vec::new(),
            string_set_node_pages: std::collections::BTreeMap::new(),
            element_positions: std::collections::BTreeMap::new(),
            outline: Vec::new(),
            baseline_grid_step_pt: 0.0,
        };
        substitute_page_counters(&mut doc, &provider);
        assert_eq!(
            codepoints_on(&doc, 2),
            vec!['I', 'I', 'I'],
            "counter(page, upper-roman) on page 3 must render `III`"
        );
        assert_eq!(
            codepoints_on(&doc, 0),
            vec!['c'],
            "counter(pages, lower-alpha) in a 3-page document must render `c`"
        );
    }

    /// Issue 418 — a multi-glyph honest-reservation run is consumed as
    /// ONE substitution: the value is emitted exactly once, not once
    /// per placeholder glyph.
    #[test]
    fn issue_418_multi_glyph_placeholder_run_substitutes_once() {
        let provider = BundledFontProvider::new();
        let handle = bundled_handle(&provider);
        let mut pages: Vec<Page> = (0..12).map(|_| make_page(Vec::new())).collect();
        pages[0].fragments = make_placeholder_run(
            0.0,
            0.0,
            PageCounterKind::Pages,
            CounterStyle::Decimal,
            3,
            handle,
        );
        let mut doc = Document {
            pages,
            page_size: PageSize::A4,
            warnings: Vec::new(),
            string_set_node_pages: std::collections::BTreeMap::new(),
            element_positions: std::collections::BTreeMap::new(),
            outline: Vec::new(),
            baseline_grid_step_pt: 0.0,
        };
        substitute_page_counters(&mut doc, &provider);
        assert_eq!(
            codepoints_on(&doc, 0),
            vec!['1', '2'],
            "the resolved value must be emitted exactly once for the whole run"
        );
    }

    /// Issue 418 — the substituted value is right-anchored at the run's
    /// right edge: a narrower value leaves slack on the left; a wider
    /// value grows leftward, never past the run's right edge.
    #[test]
    fn issue_418_substitution_is_right_anchored_at_run_right_edge() {
        let provider = BundledFontProvider::new();
        let handle = bundled_handle(&provider);

        // 3-digit reservation at x 0..18; `counter(page)` on page 1
        // resolves to "1" (one digit): the digit's right edge must sit
        // at 18, slack on the left.
        let pages = vec![make_page(make_placeholder_run(
            0.0,
            0.0,
            PageCounterKind::Page,
            CounterStyle::Decimal,
            3,
            handle,
        ))];
        let mut doc = Document {
            pages,
            page_size: PageSize::A4,
            warnings: Vec::new(),
            string_set_node_pages: std::collections::BTreeMap::new(),
            element_positions: std::collections::BTreeMap::new(),
            outline: Vec::new(),
            baseline_grid_step_pt: 0.0,
        };
        substitute_page_counters(&mut doc, &provider);
        assert_eq!(codepoints_on(&doc, 0), vec!['1']);
        let right = rightmost_glyph_edge(&doc, 0);
        assert!(
            (right - 18.0).abs() < 1e-3,
            "single-digit value must right-anchor at the run's right edge (18.0); got {right}"
        );

        // Single-glyph placeholder at x 10..16 on a 128-page document:
        // `counter(pages)` resolves to "128" (three digits) — the
        // right edge stays pinned at 16; the value grows LEFT.
        let mut pages: Vec<Page> = (0..128).map(|_| make_page(Vec::new())).collect();
        pages[0].fragments = vec![make_placeholder_glyph(
            10.0,
            0.0,
            PageCounterKind::Pages,
            handle,
        )];
        let mut doc = Document {
            pages,
            page_size: PageSize::A4,
            warnings: Vec::new(),
            string_set_node_pages: std::collections::BTreeMap::new(),
            element_positions: std::collections::BTreeMap::new(),
            outline: Vec::new(),
            baseline_grid_step_pt: 0.0,
        };
        substitute_page_counters(&mut doc, &provider);
        assert_eq!(codepoints_on(&doc, 0), vec!['1', '2', '8']);
        let right = rightmost_glyph_edge(&doc, 0);
        assert!(
            (right - 16.0).abs() < 1e-3,
            "wide value must keep the run's right edge (16.0); got {right}"
        );
    }

    /// Issue 418 — two ADJACENT placeholder runs of the same kind are
    /// kept apart by the `placeholder_offset` reset: each renders its
    /// own value.
    #[test]
    fn issue_418_adjacent_same_kind_placeholders_substitute_separately() {
        let provider = BundledFontProvider::new();
        let handle = bundled_handle(&provider);
        let mut fragments = make_placeholder_run(
            0.0,
            0.0,
            PageCounterKind::Page,
            CounterStyle::Decimal,
            2,
            handle,
        );
        fragments.extend(make_placeholder_run(
            12.0,
            0.0,
            PageCounterKind::Page,
            CounterStyle::Decimal,
            2,
            handle,
        ));
        let pages = vec![make_page(fragments)];
        let mut doc = Document {
            pages,
            page_size: PageSize::A4,
            warnings: Vec::new(),
            string_set_node_pages: std::collections::BTreeMap::new(),
            element_positions: std::collections::BTreeMap::new(),
            outline: Vec::new(),
            baseline_grid_step_pt: 0.0,
        };
        substitute_page_counters(&mut doc, &provider);
        assert_eq!(
            codepoints_on(&doc, 0),
            vec!['1', '1'],
            "adjacent same-kind placeholder runs must each render their own value"
        );
    }

    /// Issue 418 — a `counter(page)` placeholder directly followed by a
    /// `counter(pages)` placeholder (no separator glyph — `content:
    /// counter(page) counter(pages)`) stays TWO substitutions: the
    /// kind mismatch ends the first run.
    #[test]
    fn issue_418_kind_change_ends_the_placeholder_run() {
        let provider = BundledFontProvider::new();
        let handle = bundled_handle(&provider);
        let mut fragments = make_placeholder_run(
            0.0,
            0.0,
            PageCounterKind::Page,
            CounterStyle::Decimal,
            1,
            handle,
        );
        fragments.extend(make_placeholder_run(
            6.0,
            0.0,
            PageCounterKind::Pages,
            CounterStyle::Decimal,
            1,
            handle,
        ));
        let pages = vec![make_page(fragments), make_page(Vec::new())];
        let mut doc = Document {
            pages,
            page_size: PageSize::A4,
            warnings: Vec::new(),
            string_set_node_pages: std::collections::BTreeMap::new(),
            element_positions: std::collections::BTreeMap::new(),
            outline: Vec::new(),
            baseline_grid_step_pt: 0.0,
        };
        substitute_page_counters(&mut doc, &provider);
        assert_eq!(
            codepoints_on(&doc, 0),
            vec!['1', '2'],
            "page (1) then pages (2) must substitute independently"
        );
    }

    #[test]
    fn substitute_keeps_warnings_intact() {
        let provider = BundledFontProvider::new();
        let handle = bundled_handle(&provider);
        let mut page = make_page(vec![make_placeholder_glyph(
            10.0,
            20.0,
            PageCounterKind::Page,
            handle,
        )]);
        page.warnings.push(PageWarning::OverflowTruncated(3));
        let mut doc = Document {
            pages: vec![page],
            page_size: PageSize::A4,
            warnings: Vec::new(),
            string_set_node_pages: std::collections::BTreeMap::new(),
            element_positions: std::collections::BTreeMap::new(),
            outline: Vec::new(),
            baseline_grid_step_pt: 0.0,
        };
        substitute_page_counters(&mut doc, &provider);
        assert_eq!(doc.pages[0].warnings.len(), 1);
        assert!(matches!(
            doc.pages[0].warnings[0],
            PageWarning::OverflowTruncated(3)
        ));
    }

    // -----------------------------------------------------------------
    // Issue 412 — `.ttc#N` face-index threading in the re-shape helper
    // -----------------------------------------------------------------

    /// Minimal provider serving one pre-parsed face for every handle —
    /// lets the test hand the helper a collection face parsed at a
    /// non-zero index (the production `FontCacheProvider` does the same
    /// for a `url(...#1)` `@font-face` source).
    struct FixedFaceProvider {
        face: otisk_text::FontFace,
    }

    impl FontProvider for FixedFaceProvider {
        fn lookup(
            &self,
            _family: &[AtomString],
            _weight: u16,
            _style: FontStyle,
        ) -> Option<FontHandle> {
            Some(FontHandle::BUNDLED)
        }
        fn face(&self, _handle: FontHandle) -> &otisk_text::FontFace {
            &self.face
        }
    }

    /// Run [`shape_value_with_font`] against a single fixed face.
    fn shaped_via(face: otisk_text::FontFace, text: &str) -> Vec<(u32, f32, Option<u32>)> {
        let provider = FixedFaceProvider { face };
        shape_value_with_font(text, FontHandle::BUNDLED, 10.0, &provider)
    }

    /// Issue 412 (test a) — a handle resolved to face 1 of a two-face
    /// collection must shape with face 1's glyph space (== standalone
    /// Bold), not with the pre-412 hardcoded face 0 (== Regular).
    #[test]
    fn issue_412_shape_value_uses_selected_ttc_face() {
        let ttc = otisk_text::test_ttc::build_ttc(&[
            otisk_text::DEFAULT_FONT_BYTES,
            otisk_text::cache::BOLD_FONT_BYTES,
        ]);
        let via_face1 = shaped_via(
            otisk_text::FontFace::parse_indexed(ttc, 1).expect("face 1 parses"),
            "H1",
        );
        let bold = shaped_via(
            otisk_text::FontFace::from_static(otisk_text::cache::BOLD_FONT_BYTES).unwrap(),
            "H1",
        );
        let regular = shaped_via(
            otisk_text::FontFace::from_static(otisk_text::DEFAULT_FONT_BYTES).unwrap(),
            "H1",
        );
        assert_eq!(via_face1, bold, "face 1 must shape as standalone Bold");
        assert_ne!(
            via_face1, regular,
            "face 1 must differ from face 0 (the pre-412 hardcoded index)"
        );
    }

    /// Issue 412 (test c) — standalone-font regression pin: for
    /// `face_index == 0` the helper's output is identical to the old
    /// `Face::from_slice(&bytes, 0)` re-parse it replaced.
    #[test]
    fn issue_412_shape_value_face_zero_matches_pre_412_reshape() {
        let provider = BundledFontProvider::new();
        let handle = bundled_handle(&provider);
        let shaped: Vec<(u32, f32)> = shape_value_with_font("123", handle, 10.0, &provider)
            .into_iter()
            .map(|(gid, adv, _cp)| (gid, adv))
            .collect();

        // Pre-412 oracle: fresh index-0 re-parse of the same bytes.
        let face_wrapper = provider.face(handle);
        let rb_face = rustybuzz::Face::from_slice(&face_wrapper.bytes, 0).unwrap();
        let scale = 10.0 / f32::from(face_wrapper.face.units_per_em());
        let mut buf = rustybuzz::UnicodeBuffer::new();
        buf.push_str("123");
        buf.set_direction(rustybuzz::Direction::LeftToRight);
        buf.set_script(rustybuzz::script::LATIN);
        let glyph_buf = rustybuzz::shape(&rb_face, &[], buf);
        #[allow(clippy::cast_precision_loss)]
        let expected: Vec<(u32, f32)> = glyph_buf
            .glyph_infos()
            .iter()
            .zip(glyph_buf.glyph_positions())
            .map(|(info, pos)| (info.glyph_id, pos.x_advance as f32 * scale))
            .collect();
        assert_eq!(shaped, expected, "face_index 0 must stay byte-identical");
    }
}

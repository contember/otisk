//! Issue 329 — post-layout `target-counter()` substitution pass (auto
//! TOC folios).
//!
//! The sibling of [`super::page_counter`]. Where `counter(page)`
//! resolves to *the page the placeholder itself lands on*,
//! `target-counter(<target>, page)` resolves to *the page some other
//! element (the cross-reference target) lands on* — the canonical
//! table-of-contents folio ("on what page does this chapter start?").
//!
//! The resolution is split into the same two passes as Issue 49:
//!
//! 1. **Pass 1 (build / layout):** the box-tree builder resolves the
//!    target spec to a concrete fragment id (it has the originating
//!    element in hand, so `attr(href)` becomes a literal id), emits a
//!    run of ASCII digit `'0'` placeholder bytes — one per estimated
//!    folio digit, see
//!    [`otisk_box_tree::folio_placeholder_digits_for_max_pages`] — and
//!    records a [`otisk_style::css::property::TargetCounterRef`] on the
//!    originating [`otisk_box_tree::tree::Box::Text`]. The shape pass
//!    tags each resulting [`otisk_layout::inline::GlyphFragment`] with
//!    a [`otisk_style::css::property::TargetCounterTag`] carrying the
//!    glyph's byte offset within the placeholder run.
//! 2. **Pass 2 (this module):** walks the laid-out [`super::Document`]'s
//!    glyphs, groups consecutive tagged glyphs into placeholder runs
//!    (same target id + style, strictly increasing
//!    `placeholder_offset`), and for each run looks the tag's
//!    `target_id` up in [`super::Document::element_positions`] (the
//!    `id → (page_idx, x, y)` map the page-flow loop fills as it places
//!    boxes), computes the 1-based folio, re-shapes it through the same
//!    font provider, and substitutes the run **right-anchored** at the
//!    run's right edge.
//!
//! ## Resolution order
//!
//! This pass must run **after** the page-flow loop has populated
//! `element_positions` (i.e. after
//! [`super::assemble::layout_document_with_links`]). It is independent
//! of [`super::substitute_page_counters`] — a glyph carries at most one
//! of the two tags — so the two passes may run in either order.
//!
//! Issue 318's blank pages need no special handling here, and that is a
//! consequence of *where* they are inserted rather than luck. A
//! `break-before: recto | verso` that has to skip a page does so inside
//! the page-flow loop, so `element_positions` already carries the
//! post-insertion page index for every target and the 1-based folio this
//! pass computes from it is the folio the reader will see. An inserted
//! blank prints no folio of its own (`emit_margin_boxes` skips it) but
//! still spends one, which is exactly the arithmetic a TOC has to
//! reproduce.
//!
//! ## Width invariant — honest reservation + right anchor (Issue 344)
//!
//! The Issue 329 design reserved a *single* `'0'` digit and emitted the
//! resolved folio by pen-advance from the placeholder's left edge — a
//! 2-digit folio extended one digit-width into whatever followed on the
//! line (TOC leaders, the right margin), because the substitution never
//! re-measures the line. Issue 344 replaces that "short-string
//! assumption" with two composing guarantees, both **single-pass** (no
//! relayout loop — the Prince 15.3 infinite-loop class stays
//! structurally impossible):
//!
//! 1. **Honest reservation.** The build-time placeholder is as many
//!    `'0'` digits as the widest folio the document can produce (the
//!    decimal digit count of the `max_pages` resource limit; 100 pages
//!    → `"000"`). The K-P line breaker AND the flex-item measurement
//!    (the UA `.otisk-toc-entry { display: flex; justify-content:
//!    space-between }` TOC measures the folio cell from this text) both
//!    see the full width, so line breaks and the flex folio column are
//!    computed against the real worst case.
//! 2. **Right anchor.** The re-shaped folio is emitted so its *right*
//!    edge coincides with the placeholder run's right edge. A folio
//!    narrower than the reservation leaves its slack on the left —
//!    invisible in the flush-right TOC folio column (every entry's
//!    folio shares one right edge regardless of digit count) and
//!    bounded by the reservation, so the folio can never extend past
//!    the line content that the breaker placed after it.
//!
//! Non-decimal folio styles (e.g. `upper-roman`) can still exceed the
//! digit-based reservation; the right anchor then grows leftward into
//! the flex gap — degraded but never past the right margin. The UA TOC
//! machinery is decimal-only.
//!
//! ## Unresolved targets
//!
//! A `target-counter()` whose id is not in `element_positions` (a dangling
//! cross-reference — the author pointed at an id that does not exist, or
//! the target was pruned) resolves to **`0`**, matching the CSS GCPM
//! "missing target counter is 0" fallback. The placeholder glyph is
//! still replaced (with the digit `0`) so no stray `'0'` placeholder
//! survives into the PDF. Issue 344 — each dangling id is additionally
//! returned to the caller (deduplicated, sorted) so the pipeline can
//! surface one `W0023` warning per missing id instead of failing
//! silently.

use crate::fragment::{Fragment, PlacedGlyph};
use crate::Document;
use otisk_layout::inline::{FontProvider, GlyphFragment};
use otisk_style::computed::counters::format_counter;
use otisk_style::css::property::CounterStyle;
use std::collections::{BTreeMap, BTreeSet};

/// Walk [`Document::pages`] and substitute every placeholder glyph run
/// produced by `target-counter(<target>, page)` with the resolved folio
/// (the 1-based index of the page the target id landed on),
/// right-anchored at the run's right edge.
///
/// `font_provider` is the same provider used for the layout pass so the
/// substituted folio glyphs share font metrics with the surrounding
/// TOC text.
///
/// Returns the **dangling** target ids (referenced but absent from
/// [`Document::element_positions`]), deduplicated and sorted, so the
/// pipeline can surface one `W0023 TargetCounterTargetNotFound`
/// diagnostic per missing id. Empty for every document whose
/// cross-references all resolve (and for documents without any
/// `target-counter` content).
pub fn substitute_target_counters(
    document: &mut Document,
    font_provider: &dyn FontProvider,
) -> Vec<String> {
    // Snapshot the id → page-index map up front so we can read it while
    // mutating `document.pages` (split borrow). `element_positions` is a
    // `BTreeMap`, so the iteration — and therefore the substitution — is
    // deterministic.
    let id_to_page: BTreeMap<String, usize> = document
        .element_positions
        .iter()
        .map(|(id, pos)| (id.clone(), pos.page_idx))
        .collect();

    // BTreeSet → the returned dangling-id list is deduplicated AND
    // sorted independently of page/fragment order (deterministic
    // native↔WASM).
    let mut dangling: BTreeSet<String> = BTreeSet::new();
    for page in &mut document.pages {
        substitute_in_page(&id_to_page, page, font_provider, &mut dangling);
    }
    dangling.into_iter().collect()
}

/// Per-page substitution. Quick-gates on the presence of any
/// target-counter tag so the byte-identical no-target-counter path
/// (every existing fixture) skips the rebuild entirely.
fn substitute_in_page(
    id_to_page: &BTreeMap<String, usize>,
    page: &mut crate::Page,
    font_provider: &dyn FontProvider,
    dangling: &mut BTreeSet<String>,
) {
    let has_any = page.fragments.iter().any(|f| {
        matches!(
            f,
            Fragment::Glyph(PlacedGlyph {
                glyph: GlyphFragment {
                    target_counter: Some(_),
                    ..
                },
                ..
            })
        )
    });
    if !has_any {
        return;
    }

    // Issue 482 — `mem::take` rather than `drain(..).collect()`: identical
    // semantics (the page's vec ends up empty, `fragments` owns every element
    // in order) with one allocation instead of two. `clippy::drain_collect`,
    // which reaches field expressions as of clippy 1.98.
    let fragments: Vec<Fragment> = std::mem::take(&mut page.fragments);
    let mut out: Vec<Fragment> = Vec::with_capacity(fragments.len());
    let mut iter = fragments.into_iter().peekable();
    while let Some(fragment) = iter.next() {
        let first = match fragment {
            Fragment::Glyph(placed) if placed.glyph.target_counter.is_some() => placed,
            other => {
                out.push(other);
                continue;
            }
        };
        // Issue 344 — collect the rest of this placeholder's glyph run:
        // consecutive `Fragment::Glyph`s carrying the same target tag
        // with strictly increasing `placeholder_offset`. An offset
        // reset (or any other fragment) ends the run — that is how two
        // *adjacent* placeholders for the same target id stay two
        // independent substitutions.
        let tag = first
            .glyph
            .target_counter
            .clone()
            .expect("matched Some above");
        let mut run: Vec<PlacedGlyph> = vec![first];
        let mut last_offset = tag.placeholder_offset;
        while let Some(Fragment::Glyph(next)) = iter.peek() {
            let continues = next.glyph.target_counter.as_ref().is_some_and(|t| {
                t.target_id == tag.target_id
                    && t.style == tag.style
                    && t.placeholder_offset > last_offset
            });
            if !continues {
                break;
            }
            let Some(Fragment::Glyph(next)) = iter.next() else {
                unreachable!("peeked Fragment::Glyph above");
            };
            last_offset = next
                .glyph
                .target_counter
                .as_ref()
                .expect("continuation carries a tag")
                .placeholder_offset;
            run.push(next);
        }

        let value = match id_to_page.get(&tag.target_id) {
            #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
            Some(page_idx) => (*page_idx as i32).saturating_add(1),
            None => {
                // CSS GCPM fallback — render `0`, but surface the
                // dangling id to the caller (Issue 344 / W0023).
                dangling.insert(tag.target_id.clone());
                0
            }
        };
        let formatted = format_counter(value, tag.style);
        extend_with_resolved_glyphs(&mut out, &run, &formatted, font_provider);
    }
    page.fragments = out;
}

/// Re-shape `formatted` through the same font + style as the
/// placeholder run's first glyph and push one [`Fragment::Glyph`] per
/// resulting glyph at advancing pen positions, **right-anchored**: the
/// emitted folio's right edge coincides with the run's right edge
/// (`last.x + last.advance`), so the flush-right TOC folio column keeps
/// one shared right edge regardless of digit count and a folio narrower
/// than the reservation leaves its slack on the left (Issue 344).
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
                color: placed.glyph.color.clone(),
                font_size_pt: placed.glyph.font_size_pt,
                codepoint,
                additional_codepoints: Vec::new(),
                page_counter: None,
                // The substituted glyph is the *resolved* folio — no
                // further substitution should fire on a second pass.
                target_counter: None,
                // Inherit the placeholder's link membership so a folio
                // inside the TOC's `<a href>` keeps the link hit-rect.
                link_box: placed.glyph.link_box,
                baseline_shift_pt: placed.glyph.baseline_shift_pt,
                y_offset_pt: placed.glyph.y_offset_pt,
                text_decoration: placed.glyph.text_decoration,
                text_decoration_color: placed.glyph.text_decoration_color.clone(),
                text_decoration_style: placed.glyph.text_decoration_style,
                text_decoration_thickness: placed.glyph.text_decoration_thickness,
                text_underline_offset: placed.glyph.text_underline_offset,
                // Issue 330 — a target-counter placeholder is never the
                // synthesized break hyphen.
                is_break_hyphen: false,
                is_word_space: false,
                // Issue 362 — the substituted folio is a fresh LTR run
                // of ASCII digits / alpha numerals; none carry GPOS
                // mark/cursive attachment, so the placement offsets
                // are zero by construction.
                gpos_x_offset_pt: 0.0,
                gpos_y_offset_pt: 0.0,
                // Issue 377 — substituted folio glyphs are never leaders.
                leader: None,
            },
            overprint_fill: placed.overprint_fill,
        }));
        pen_x += advance;
    }
}

/// Shape `text` through the supplied font + size, returning one
/// `(glyph_id, advance_pt, codepoint)` triple per output glyph. A
/// verbatim sibling of [`super::page_counter`]'s helper — folios are a
/// single LTR run of ASCII digits (or alpha numerals).
fn shape_value_with_font(
    text: &str,
    handle: otisk_layout::inline::FontHandle,
    font_size_pt: f32,
    font_provider: &dyn FontProvider,
) -> Vec<(u32, f32, Option<u32>)> {
    let face_wrapper = font_provider.face(handle);
    // Issue 412 — cached rustybuzz face at the recorded collection
    // index, not a fresh index-0 re-parse (wrong face for `.ttc#N`).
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

// Reference `CounterStyle` so a future non-decimal folio style lights up
// here without a missing import (mirrors the Issue 49 module's defensive
// `FontStyle` anchor).
#[allow(dead_code)]
const _: fn() -> CounterStyle = || CounterStyle::Decimal;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::ElementPosition;
    use crate::geometry::PageSize;
    use crate::Page;
    use otisk_layout::inline::{BundledFontProvider, FontHandle, FontStyle};
    use otisk_style::css::value::Rgb;
    use otisk_style::AtomString;
    use otisk_text::DEFAULT_FAMILY;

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

    fn make_target_glyph_at_offset(
        x: f32,
        y: f32,
        id: &str,
        handle: FontHandle,
        placeholder_offset: usize,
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
                page_counter: None,
                target_counter: Some(otisk_style::css::property::TargetCounterTag {
                    target_id: id.to_owned(),
                    style: CounterStyle::Decimal,
                    placeholder_offset,
                }),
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
                // Issue 377 — substituted folio glyphs are never leaders.
                leader: None,
            },
            overprint_fill: None,
        })
    }

    fn make_target_glyph(x: f32, y: f32, id: &str, handle: FontHandle) -> Fragment {
        make_target_glyph_at_offset(x, y, id, handle, 0)
    }

    /// A 3-digit placeholder run (`"000"`) for `id` starting at `x0`
    /// with a 6 pt advance per digit — the shape the box-tree builder
    /// emits under the default 100-page cap.
    fn make_placeholder_run(x0: f32, y: f32, id: &str, handle: FontHandle) -> Vec<Fragment> {
        (0..3)
            .map(|i| {
                #[allow(clippy::cast_precision_loss)]
                let x = x0 + i as f32 * 6.0;
                make_target_glyph_at_offset(x, y, id, handle, i)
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

    fn doc_with(pages: Vec<Page>, positions: &[(&str, usize)]) -> Document {
        let mut element_positions = BTreeMap::new();
        for (id, page_idx) in positions {
            element_positions.insert(
                (*id).to_owned(),
                ElementPosition {
                    page_idx: *page_idx,
                    x: 0.0,
                    y: 0.0,
                },
            );
        }
        Document {
            pages,
            page_size: PageSize::A4,
            warnings: Vec::new(),
            string_set_node_pages: BTreeMap::new(),
            element_positions,
            outline: Vec::new(),
            baseline_grid_step_pt: 0.0,
        }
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

    #[test]
    fn resolves_target_on_its_landing_page() {
        let provider = BundledFontProvider::new();
        let handle = bundled_handle(&provider);
        // The TOC placeholder is on page 0; its target "ch1" lands on
        // page index 10 → folio "11".
        let pages = vec![make_page(vec![make_target_glyph(
            10.0, 20.0, "ch1", handle,
        )])];
        let mut doc = doc_with(pages, &[("ch1", 10)]);
        let dangling = substitute_target_counters(&mut doc, &provider);
        assert!(dangling.is_empty(), "resolved target must not be dangling");
        assert_eq!(codepoints_on(&doc, 0), vec!['1', '1']);
        // The folio tag is cleared so a second pass is a no-op.
        match &doc.pages[0].fragments[0] {
            Fragment::Glyph(p) => assert!(p.glyph.target_counter.is_none()),
            other => panic!("expected glyph, got {other:?}"),
        }
    }

    #[test]
    fn single_digit_folio_keeps_one_glyph() {
        let provider = BundledFontProvider::new();
        let handle = bundled_handle(&provider);
        let pages = vec![make_page(vec![make_target_glyph(0.0, 0.0, "ch1", handle)])];
        let mut doc = doc_with(pages, &[("ch1", 3)]); // page idx 3 → folio "4"
        substitute_target_counters(&mut doc, &provider);
        assert_eq!(codepoints_on(&doc, 0), vec!['4']);
    }

    #[test]
    fn dangling_target_resolves_to_zero() {
        let provider = BundledFontProvider::new();
        let handle = bundled_handle(&provider);
        // No "missing" id in element_positions → folio "0", placeholder
        // still consumed.
        let pages = vec![make_page(vec![make_target_glyph(
            0.0, 0.0, "missing", handle,
        )])];
        let mut doc = doc_with(pages, &[("ch1", 2)]);
        let dangling = substitute_target_counters(&mut doc, &provider);
        assert_eq!(codepoints_on(&doc, 0), vec!['0']);
        // Issue 344 — the dangling id is surfaced for the W0023
        // pipeline diagnostic.
        assert_eq!(dangling, vec!["missing".to_owned()]);
    }

    /// Issue 344 — two placeholders pointing at the same missing id
    /// surface ONE dangling entry (deduplicated, sorted).
    #[test]
    fn dangling_ids_are_deduplicated_and_sorted() {
        let provider = BundledFontProvider::new();
        let handle = bundled_handle(&provider);
        let pages = vec![
            make_page(vec![
                make_target_glyph(0.0, 0.0, "zeta", handle),
                make_target_glyph(40.0, 0.0, "alpha", handle),
            ]),
            make_page(vec![make_target_glyph(0.0, 0.0, "zeta", handle)]),
        ];
        let mut doc = doc_with(pages, &[]);
        let dangling = substitute_target_counters(&mut doc, &provider);
        assert_eq!(dangling, vec!["alpha".to_owned(), "zeta".to_owned()]);
    }

    #[test]
    fn leaves_untagged_glyphs_and_other_pages_alone() {
        let provider = BundledFontProvider::new();
        let handle = bundled_handle(&provider);
        let plain = make_page(vec![Fragment::Glyph(PlacedGlyph {
            x: 1.0,
            y: 1.0,
            glyph: GlyphFragment {
                x: 1.0,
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
                // Issue 377 — substituted folio glyphs are never leaders.
                leader: None,
            },
            overprint_fill: None,
        })]);
        let snapshot = plain.fragments.clone();
        let mut doc = doc_with(vec![plain], &[("ch1", 2)]);
        substitute_target_counters(&mut doc, &provider);
        assert_eq!(doc.pages[0].fragments, snapshot);
    }

    #[test]
    fn substitute_is_idempotent() {
        let provider = BundledFontProvider::new();
        let handle = bundled_handle(&provider);
        let pages = vec![make_page(vec![make_target_glyph(0.0, 0.0, "ch1", handle)])];
        let mut doc = doc_with(pages, &[("ch1", 11)]); // folio "12"
        substitute_target_counters(&mut doc, &provider);
        let snapshot: Vec<_> = doc.pages[0].fragments.clone();
        substitute_target_counters(&mut doc, &provider);
        assert_eq!(doc.pages[0].fragments, snapshot);
    }

    /// Issue 344 — a multi-glyph placeholder run (the honest 3-digit
    /// reservation) is consumed as ONE substitution: the folio is
    /// emitted exactly once, not once per placeholder glyph.
    #[test]
    fn multi_glyph_placeholder_run_substitutes_once() {
        let provider = BundledFontProvider::new();
        let handle = bundled_handle(&provider);
        let pages = vec![make_page(make_placeholder_run(0.0, 0.0, "ch1", handle))];
        let mut doc = doc_with(pages, &[("ch1", 11)]); // folio "12"
        let dangling = substitute_target_counters(&mut doc, &provider);
        assert!(dangling.is_empty());
        assert_eq!(
            codepoints_on(&doc, 0),
            vec!['1', '2'],
            "the folio must be emitted exactly once for the whole run"
        );
    }

    /// Issue 344 — the substituted folio is right-anchored: its right
    /// edge coincides with the placeholder run's right edge, both when
    /// the folio is narrower than the reservation (slack on the left)
    /// and when the run is a single glyph (folio grows leftward, never
    /// past the run's right edge).
    #[test]
    fn substitution_is_right_anchored_at_the_run_right_edge() {
        let provider = BundledFontProvider::new();
        let handle = bundled_handle(&provider);

        // 3-digit reservation at x 0..18, folio "4" (one digit): the
        // emitted digit's right edge must sit at 18, slack on the left.
        let pages = vec![make_page(make_placeholder_run(0.0, 0.0, "ch1", handle))];
        let mut doc = doc_with(pages, &[("ch1", 3)]);
        substitute_target_counters(&mut doc, &provider);
        assert_eq!(codepoints_on(&doc, 0), vec!['4']);
        let right = rightmost_glyph_edge(&doc, 0);
        assert!(
            (right - 18.0).abs() < 1e-3,
            "single-digit folio must right-anchor at the run's right edge (18.0); got {right}"
        );

        // Single-glyph placeholder at x 10..16, folio "128" (three
        // digits): the right edge stays pinned at 16 — the folio grows
        // LEFT, never extending past what follows on the line.
        let pages = vec![make_page(vec![make_target_glyph(10.0, 0.0, "ch1", handle)])];
        let mut doc = doc_with(pages, &[("ch1", 127)]);
        substitute_target_counters(&mut doc, &provider);
        assert_eq!(codepoints_on(&doc, 0), vec!['1', '2', '8']);
        let right = rightmost_glyph_edge(&doc, 0);
        assert!(
            (right - 16.0).abs() < 1e-3,
            "wide folio must keep the run's right edge (16.0); got {right}"
        );
    }

    /// Issue 344 — two ADJACENT placeholders for the same target are
    /// kept apart by the `placeholder_offset` reset: each gets its own
    /// folio.
    #[test]
    fn adjacent_same_target_placeholders_substitute_separately() {
        let provider = BundledFontProvider::new();
        let handle = bundled_handle(&provider);
        let mut fragments = make_placeholder_run(0.0, 0.0, "ch1", handle);
        fragments.extend(make_placeholder_run(18.0, 0.0, "ch1", handle));
        let pages = vec![make_page(fragments)];
        let mut doc = doc_with(pages, &[("ch1", 6)]); // folio "7"
        substitute_target_counters(&mut doc, &provider);
        assert_eq!(
            codepoints_on(&doc, 0),
            vec!['7', '7'],
            "adjacent same-target placeholders must each render their own folio"
        );
    }

    /// Issue 344 — idempotence holds for the multi-glyph run shape too
    /// (the substituted glyphs carry no tag, so a second pass is a
    /// byte-identical no-op).
    #[test]
    fn substitute_is_idempotent_for_multi_glyph_runs() {
        let provider = BundledFontProvider::new();
        let handle = bundled_handle(&provider);
        let pages = vec![make_page(make_placeholder_run(0.0, 0.0, "ch1", handle))];
        let mut doc = doc_with(pages, &[("ch1", 101)]); // folio "102"
        substitute_target_counters(&mut doc, &provider);
        let snapshot: Vec<_> = doc.pages[0].fragments.clone();
        let dangling = substitute_target_counters(&mut doc, &provider);
        assert!(dangling.is_empty());
        assert_eq!(doc.pages[0].fragments, snapshot);
    }

    // -----------------------------------------------------------------
    // Issue 412 — `.ttc#N` face-index threading in the re-shape helper
    // -----------------------------------------------------------------

    /// Minimal provider serving one pre-parsed face for every handle.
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

    fn shaped_via(face: otisk_text::FontFace, text: &str) -> Vec<(u32, f32, Option<u32>)> {
        let provider = FixedFaceProvider { face };
        shape_value_with_font(text, FontHandle::BUNDLED, 10.0, &provider)
    }

    /// Issue 412 (test a) — the folio re-shape must use the collection
    /// face the handle resolved to (face 1 == Bold), not face 0.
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

    /// Issue 412 (test c) — standalone-font regression pin: identical
    /// to the old index-0 re-parse for `face_index == 0`.
    #[test]
    fn issue_412_shape_value_face_zero_matches_pre_412_reshape() {
        let provider = BundledFontProvider::new();
        let handle = bundled_handle(&provider);
        let shaped: Vec<(u32, f32)> = shape_value_with_font("123", handle, 10.0, &provider)
            .into_iter()
            .map(|(gid, adv, _cp)| (gid, adv))
            .collect();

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

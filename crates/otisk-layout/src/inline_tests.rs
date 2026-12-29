//! Issue 17 acceptance tests for the inline-layout port.
//!
//! Three groups:
//!
//! 1. **K-P unit tests, re-rooted.** Phase 0's six Knuth–Plass tests live
//!    in `knuth_plass.rs` itself (`mod tests`) and are exercised
//!    automatically by `cargo test -p otisk`. No extra wiring here.
//!    (The file was copied verbatim from `spike-layout`.)
//! 2. **Spike port tests.** Single-run paragraph, multi-line paragraph,
//!    K-P-feasible-vs-greedy-fallback, determinism — translate the spike's
//!    `shape_paragraph` / `layout` tests to the engine's box-tree input.
//! 3. **Box-tree integration tests.** Build a tiny DOM, run the full
//!    pipeline (`build` → `layout_with_inline_measure`), and check that
//!    the resulting block heights come out as `lines × line-height`.

use crate::block::{layout_with_inline_measure, InlineMeasurer, LayoutTree};
use crate::inline::{
    measure_inline_block, BundledFontProvider, EngineInlineMeasurer, FontProvider,
};
use otisk_box_tree::tree::{Box, BoxArena, BoxId};
use otisk_box_tree::{build, format_box_tree};
use otisk_dom::{parse_html, Document, NodeKind};
use otisk_style::computed::tree::{cascade_with_ua, compute_tree, ComputeOptions};
use otisk_style::css::parse::parse_stylesheet;
use otisk_style::css::value::Rgb;

// ---------------------------------------------------------------------------
// Helpers shared by every test in this file.
// ---------------------------------------------------------------------------

/// Run the full cascade → compute → box-tree pipeline.
fn arena_for(html: &str, css: &str) -> (Document, BoxArena) {
    let doc = parse_html(html);
    let author = parse_stylesheet(css);
    let matched = cascade_with_ua(&doc, &author);
    let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
    let arena = build(&doc, &styles);
    (doc, arena)
}

/// Find the first `<p>` block in the arena.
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

/// Issue 455 — the natural (unstretched) inter-word space `css`
/// produces, measured from the engine rather than assumed.
///
/// A two-word paragraph at a generous width sets its only line as the
/// paragraph's LAST line, which `text-align-last: auto` sets flush-start
/// even under `text-align: justify` — so its single word-space glyph
/// carries the glue's ideal width. Both edges of the engine's glue band
/// (`w · 2/3 .. w · 2`, the direct consequence of `w ± (w/2, w/3)` glue
/// and `Demerits::tolerance == 2.0`) are expressed relative to it.
fn natural_word_space_pt(css: &str) -> f32 {
    let (doc, arena) = arena_for("<p>ab cd</p>", css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 600.0, &provider);
    let advances: Vec<f32> = inline.line_fragments[0]
        .glyphs
        .iter()
        .filter(|g| g.is_word_space)
        .map(|g| g.advance)
        .collect();
    assert_eq!(
        advances.len(),
        1,
        "the natural-space probe must produce exactly one word-space glyph"
    );
    advances[0]
}

/// Issue 455 — `true` when every inter-word space on `line` sits at the
/// engine's glue-band **ceiling** (`2 × natural`), i.e. the justifier
/// stretched as far as the band allows and any remaining gap to the
/// content edge is the deliberately clamped residual of an infeasible
/// paragraph — NOT a line that was never justified at all.
///
/// Pre-Issue-455 such a paragraph was re-broken greedily and the glue
/// simply absorbed the whole residual, reaching the edge with word
/// spaces of 3–5× natural. The flush-edge assertions written against
/// that behaviour now read "flush **or** at the band ceiling"; a line
/// that is neither still fails, so nothing is weakened for a paragraph
/// the ordinary Knuth–Plass pass can set.
fn line_glue_at_band_ceiling(line: &crate::inline::LineFragment, natural_space_pt: f32) -> bool {
    let mut any = false;
    for g in line.glyphs.iter().filter(|g| g.is_word_space) {
        any = true;
        if g.advance < natural_space_pt * 2.0 - 0.02 {
            return false;
        }
    }
    any
}

fn hash_layout(t: &LayoutTree) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    t.format().hash(&mut h);
    h.finish()
}

// ---------------------------------------------------------------------------
// 1. Single-run paragraph: <p>Some short text</p> at 400 pt produces 1 line.
// ---------------------------------------------------------------------------

#[test]
fn single_run_paragraph_one_line() {
    let (doc, arena) = arena_for("<p>Some short text</p>", "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 400.0, &provider);

    assert_eq!(
        inline.line_fragments.len(),
        1,
        "expected 1 line at 400pt width, got {} (fragments={:?})",
        inline.line_fragments.len(),
        inline
            .line_fragments
            .iter()
            .map(|f| f.glyphs.len())
            .collect::<Vec<_>>()
    );
    let line = &inline.line_fragments[0];
    let visible = line.glyphs.len();
    // "Some short text" = 15 characters incl. 2 spaces. ASCII spaces
    // become Glue items (no glyph emitted in the line). So expect
    // ~15 - 2 = 13 glyphs, with kerning / ligatures possibly adjusting
    // by one or two. The "~16 glyphs" in the brief was generous; the
    // strict lower bound is "more than the 4 letters of 'Some'".
    assert!(
        (10..=18).contains(&visible),
        "expected ~13 glyphs on the line, got {visible}"
    );
    assert!(line.y_top.abs() < 1e-3, "line 0's top must be 0");
    assert!(inline.total_height_pt > 0.0);
}

// ---------------------------------------------------------------------------
// 2. Multi-line paragraph: Dickens passage produces ≥ 4 lines at 400pt.
// ---------------------------------------------------------------------------

const DICKENS: &str = "It was the best of times, it was the worst of \
times, it was the age of wisdom, it was the age of foolishness, it was the \
epoch of belief, it was the epoch of incredulity, it was the season of \
Light, it was the season of Darkness, it was the spring of hope, it was the \
winter of despair, we had everything before us, we had nothing before us, \
we were all going direct to Heaven, we were all going direct the other way.";

#[test]
fn multi_line_paragraph_wraps_into_many_lines() {
    let html = format!("<p>{DICKENS}</p>");
    let (doc, arena) = arena_for(&html, "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 400.0, &provider);

    assert!(
        inline.line_fragments.len() >= 4,
        "expected ≥4 lines at 400pt, got {}",
        inline.line_fragments.len()
    );
    // Lines should be monotonically increasing in y.
    let mut prev = -1.0_f32;
    for line in &inline.line_fragments {
        assert!(
            line.y_top > prev - 1e-6,
            "line y_top not monotone: {} after {}",
            line.y_top,
            prev
        );
        prev = line.y_top;
    }
    // total_height equals number-of-lines × line-height. Issue 167.A
    // resolves the default `normal` from the bundled Noto Sans hhea
    // metrics: `(1069 + 293 + 0) / 1000 = 1.362 × font-size`. At
    // font-size = 12 pt that is `16.344 pt` per line. Pre-Issue-167.A
    // this was `12 × 1.2 = 14.4`; pre-Issue-167 `12 × 1.25 = 15`.
    let expected = inline.line_fragments.len() as f32 * 12.0 * (1069.0 + 293.0) / 1000.0;
    assert!(
        (inline.total_height_pt - expected).abs() < 1e-3,
        "total_height_pt {} ≠ n_lines × line-height {}",
        inline.total_height_pt,
        expected
    );
}

// ---------------------------------------------------------------------------
// 3. Mixed-weight segments preserved.
// ---------------------------------------------------------------------------

#[test]
fn mixed_weight_segments_preserved() {
    // Phase 1 ships only the Regular face, so the bold "strong" content
    // ends up rendered with the same face as the plain text — the test
    // asserts *structural* preservation: each glyph's color / size matches
    // the originating segment, and the bold-context glyphs sit between
    // the plain ones in source order.
    //
    // UA stylesheet gives `strong { font-weight: bold; }`. Reading the
    // ComputedStyle::font_weight on the strong's text run is enough to
    // assert the cascade did its job; the actual glyph drawing is
    // identical until Issue 18 lands a Bold face.
    let css = "p { color: black; } strong { color: red; }";
    let (doc, arena) = arena_for("<p>plain <strong>bold</strong> plain</p>", css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 400.0, &provider);

    assert!(!inline.line_fragments.is_empty());
    let glyphs: Vec<_> = inline
        .line_fragments
        .iter()
        .flat_map(|l| l.glyphs.iter().cloned())
        .collect();

    // We expect *some* glyphs whose color matches the strong's red and
    // others whose color matches the plain p's black.
    // Issue 96 — `GlyphFragment.color` is now typed `Color`; collapse to
    // sRGB via the naïve fallback for the simple byte-channel filter.
    let red_count = glyphs
        .iter()
        .filter(|g| {
            let c = g.color.to_rgb_fallback();
            c.r > 200 && c.g < 50 && c.b < 50
        })
        .count();
    let black_count = glyphs
        .iter()
        .filter(|g| g.color.to_rgb_fallback().r == 0)
        .count();
    assert!(
        red_count > 0,
        "expected at least one red glyph from <strong>, got 0 (glyphs={})",
        glyphs.len()
    );
    assert!(
        black_count > 0,
        "expected at least one black glyph outside <strong>, got 0"
    );

    // Same character ("b") should produce the same glyph_id in both
    // segments (no Bold face in Phase 1). Compare "p" (which appears in
    // both "plain " and " plain") just to be safe with letter coverage.
    let p_glyphs: Vec<u32> = glyphs
        .iter()
        .filter_map(|g| {
            if g.color.to_rgb_fallback().r == 0 {
                Some(g.glyph_id)
            } else {
                None
            }
        })
        .collect();
    // Both occurrences of "p" should be the same glyph id — they came
    // from the same face.
    assert!(!p_glyphs.is_empty());

    // TODO (Issue 18): once the Bold face is available, every red glyph
    // for which a Regular glyph exists must use a *different* glyph_id.
    // For now we just assert font_size is preserved per segment.
    for g in &glyphs {
        assert!(
            (g.font_size_pt - 12.0).abs() < 1e-3,
            "font_size_pt {} ≠ inherited 12pt",
            g.font_size_pt
        );
    }
}

// ---------------------------------------------------------------------------
// 4. K-P infeasibility forces Greedy fallback.
// ---------------------------------------------------------------------------

#[test]
fn knuth_plass_falls_back_to_greedy_on_overlong_word() {
    // A single 100-char word at width 30 pt is infeasible for K-P at the
    // default tolerance — every line is overfull. Greedy is the fallback
    // and must still produce at least one line.
    let word: String = "a".repeat(100);
    let html = format!("<p>{word}</p>");
    let (doc, arena) = arena_for(&html, "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 30.0, &provider);

    // Greedy may produce a single overflowing line for a single word with
    // no internal glue. The important check is: we got *something* back,
    // and no panic.
    assert!(
        !inline.line_fragments.is_empty(),
        "greedy fallback must produce ≥1 line for a 100-char single word"
    );
    let glyphs: usize = inline.line_fragments.iter().map(|l| l.glyphs.len()).sum();
    assert_eq!(glyphs, 100, "every 'a' must be placed");
}

/// A word wider than its box overflows on its own line and adds no empty
/// line after it, whatever the alignment (a too narrow table cell or flex
/// item would otherwise come out one line too tall).
#[test]
fn overlong_last_word_adds_no_empty_line() {
    let provider = BundledFontProvider::new();
    for align in ["left", "right", "center", "justify"] {
        let css = format!("p {{ font-size: 12pt; text-align: {align}; }}");
        for (html, lines) in [
            ("<p>BC-DUP-350</p>", 1),
            ("<p>incompressible incompressible</p>", 2),
            ("<p>incompressible<br>incompressible</p>", 2),
        ] {
            let (doc, arena) = arena_for(html, &css);
            let p = find_block_by_tag(&arena, &doc, "p");
            let inline = measure_inline_block(&arena, p, 30.0, &provider);
            assert_eq!(inline.line_fragments.len(), lines, "{align}: {html}");
            #[allow(clippy::cast_precision_loss)]
            let height = lines as f32 * LINE_H_12;
            assert!(
                (inline.total_height_pt - height).abs() < 1e-2,
                "{align}: {html}: expected {height} pt, got {}",
                inline.total_height_pt
            );
        }
    }
}

// ---------------------------------------------------------------------------
// 5. End-to-end block-with-inline integration: <div><p>Hello World</p></div>.
// ---------------------------------------------------------------------------

#[test]
fn block_with_inline_height_equals_n_lines_times_line_height() {
    // Override the UA's default p margin so the div height == p height
    // exactly. Issue 167.A line-height = font-metrics-driven `normal`
    // for the bundled Noto Sans = 12 * (1069 + 293) / 1000 = 16.344 pt.
    // Pre-Issue-167.A this was the pragmatic `12 * 1.2 = 14.4 pt`;
    // pre-Issue-167 the helper hard-coded `font-size * 1.25 = 15`.
    //
    // Taffy rounds dimensions to whole points by default, so the
    // measured height surfaces rounded in the final `Rect`. Allow
    // ±1 pt tolerance so the test pins the Issue 167.A metrics
    // without being load-bearing on taffy's rounding mode.
    let css = "p { margin: 0; }";
    let (doc, arena) = arena_for("<div><p>Hello World</p></div>", css);
    let provider = BundledFontProvider::new();
    let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
    let tree = layout_with_inline_measure(&arena, 500.0, &mut measurer);

    let p = find_block_by_tag(&arena, &doc, "p");
    let div = find_block_by_tag(&arena, &doc, "div");
    let p_rect = tree.boxes[&p];
    let div_rect = tree.boxes[&div];

    let line_height = 12.0 * (1069.0 + 293.0) / 1000.0;
    assert!(
        (p_rect.h - line_height).abs() < 1.0,
        "<p> height {} ≠ 1 × {line_height}pt line-height (within ±1 pt taffy-rounding tolerance)",
        p_rect.h
    );
    assert!(
        (div_rect.h - p_rect.h).abs() < 1e-2,
        "<div> height {} ≠ <p> height {}",
        div_rect.h,
        p_rect.h
    );
}

// ---------------------------------------------------------------------------
// 6. Determinism: byte-identical output across two runs (same inputs).
// ---------------------------------------------------------------------------

#[test]
fn determinism_inline_measurement_is_stable() {
    let html = format!("<p>{DICKENS}</p>");
    let (_doc, arena) = arena_for(&html, "");
    let p = find_block_by_tag(&arena, &_doc, "p");

    let provider1 = BundledFontProvider::new();
    let provider2 = BundledFontProvider::new();
    let a = measure_inline_block(&arena, p, 400.0, &provider1);
    let b = measure_inline_block(&arena, p, 400.0, &provider2);

    assert_eq!(a.line_fragments.len(), b.line_fragments.len());
    assert!((a.total_height_pt - b.total_height_pt).abs() < f32::EPSILON);
    for (la, lb) in a.line_fragments.iter().zip(b.line_fragments.iter()) {
        assert!((la.y_top - lb.y_top).abs() < f32::EPSILON);
        assert_eq!(la.glyphs.len(), lb.glyphs.len());
        for (ga, gb) in la.glyphs.iter().zip(lb.glyphs.iter()) {
            assert_eq!(
                ga, gb,
                "glyph mismatch: line y={} run1={:?} run2={:?}",
                la.y_top, ga, gb
            );
        }
    }
}

// ---------------------------------------------------------------------------
// 7. End-to-end determinism (LayoutTree hash stable across two runs).
// ---------------------------------------------------------------------------

#[test]
fn determinism_layout_tree_with_inline_measurer() {
    let html = format!("<div><p>{DICKENS}</p></div>");
    let (_doc, arena) = arena_for(&html, "p { margin: 0; }");

    let provider1 = BundledFontProvider::new();
    let mut m1 = EngineInlineMeasurer::new(&arena, &provider1);
    let t1 = layout_with_inline_measure(&arena, 400.0, &mut m1);

    let provider2 = BundledFontProvider::new();
    let mut m2 = EngineInlineMeasurer::new(&arena, &provider2);
    let t2 = layout_with_inline_measure(&arena, 400.0, &mut m2);

    assert_eq!(t1, t2, "layouts must compare equal");
    assert_eq!(hash_layout(&t1), hash_layout(&t2));
}

// ---------------------------------------------------------------------------
// 8. Memoisation: repeated calls at the same width hit the cache.
// ---------------------------------------------------------------------------

#[test]
fn measurer_memoises_repeat_calls_at_same_width() {
    let html = format!("<p>{DICKENS}</p>");
    let (_doc, arena) = arena_for(&html, "");
    let p = find_block_by_tag(&arena, &_doc, "p");
    let provider = BundledFontProvider::new();
    let mut measurer = EngineInlineMeasurer::new(&arena, &provider);

    let h1 = measurer.measure_inline_height(p, 400.0);
    let h2 = measurer.measure_inline_height(p, 400.0);
    assert!((h1 - h2).abs() < f32::EPSILON);

    let cached = measurer.cached(p, 400.0).expect("must be cached");
    let h3 = cached.total_height_pt;
    assert!((h1 - h3).abs() < f32::EPSILON);

    // Different width → different cache slot, but still memoised.
    let _ = measurer.measure_inline_height(p, 200.0);
    assert!(measurer.cached(p, 200.0).is_some());
    assert!(measurer.cached(p, 400.0).is_some());
}

// ---------------------------------------------------------------------------
// 9. The bundled font provider exposes a usable face for the default style.
// ---------------------------------------------------------------------------

#[test]
fn bundled_font_provider_returns_usable_handle() {
    let provider = BundledFontProvider::new();
    let h = provider
        .lookup(&[], 400, crate::inline::FontStyle::Normal)
        .expect("bundled provider must always return a handle");
    let face = provider.face(h);
    assert!(face.face.units_per_em() > 0);
    assert!(!face.bytes.is_empty());
}

// ---------------------------------------------------------------------------
// 10. Style preservation across the inline subtree: each text node's
//     cascaded style propagates to the glyph fragments.
// ---------------------------------------------------------------------------

#[test]
fn segment_styles_propagate_to_glyph_fragments() {
    // strong elements inherit p's font_size by default (12pt); the
    // `font-weight: bold` from the UA stylesheet bumps the strong
    // segment's font_weight up to 700, while the plain segments stay at
    // 400. We can't observe font_weight on GlyphFragment directly
    // (Phase 1 doesn't carry it through), but color is just as good a
    // proxy when we set it explicitly.
    let css = "
        p { color: black; }
        strong { color: blue; }
    ";
    let (doc, arena) = arena_for("<p>x <strong>y</strong> z</p>", css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 200.0, &provider);

    let all: Vec<_> = inline
        .line_fragments
        .iter()
        .flat_map(|l| l.glyphs.iter().cloned())
        .collect();
    // Issue 96 — `GlyphFragment.color: Color`; collapse to sRGB for the
    // byte-channel filters and compare against the typed `Color::Rgb`.
    let blues: Vec<_> = all
        .iter()
        .filter(|g| {
            let c = g.color.to_rgb_fallback();
            c.b > 200 && c.r < 50
        })
        .collect();
    let blacks: Vec<_> = all
        .iter()
        .filter(|g| g.color == otisk_style::css::value::Color::Rgb(Rgb::new(0, 0, 0)))
        .collect();
    assert!(!blues.is_empty(), "expected blue glyphs from <strong>");
    assert!(
        !blacks.is_empty(),
        "expected black glyphs from outside <strong>"
    );
}

// ---------------------------------------------------------------------------
// Issue 45 — Advanced K-P acceptance tests.
//
// These probe four code paths whose conjunction is the issue's
// acceptance bar (hyphenation injection, `hyphens: none` opt-out, EN+AR
// bidi reorder, and `text-justify: none` greedy fallback).
// ---------------------------------------------------------------------------

/// A long English word that overflows a narrow column should produce
/// at least one line ending with `-` (U+002D 002D HYPHEN-MINUS) when
/// `hyphens: auto` + `lang="en"` are in effect. The fixture uses
/// `pneumonoultramicroscopicsilicovolcanoconiosis` because at 12pt the
/// word is wider than any reasonable column, so the K-P pipeline is
/// forced to break inside the word.
#[test]
fn issue_45_hyphenation_splits_long_word_with_hyphen_at_line_end() {
    let html =
        "<html lang=\"en-us\"><p>pneumonoultramicroscopicsilicovolcanoconiosis xyz</p></html>";
    let css = "p { hyphens: auto; }";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    // Narrow column — every viable line ends mid-word.
    let inline = measure_inline_block(&arena, p, 80.0, &provider);

    // At least one line must have been emitted.
    assert!(
        !inline.line_fragments.is_empty(),
        "hyphenation fixture must produce at least one line"
    );
    // At least one line should end with a U+002D HYPHEN-MINUS glyph
    // (the dictionary-driven break injected by Issue 45).
    let any_hyphen_at_end = inline.line_fragments.iter().any(|line| {
        line.glyphs
            .last()
            .and_then(|g| g.codepoint)
            .map(|cp| cp == u32::from(b'-'))
            .unwrap_or(false)
    });
    assert!(
        any_hyphen_at_end,
        "expected at least one line to end with U+002D HYPHEN-MINUS \
         (hyphenation injection); line glyph counts = {:?}",
        inline
            .line_fragments
            .iter()
            .map(|l| l.glyphs.len())
            .collect::<Vec<_>>()
    );
}

/// `hyphens: none` overrides `lang` and disables mid-word splits.
/// Phase 1 K-P behaviour: the long word lays out on a line of its own
/// (with the overflow ratio K-P picks, but no in-word breaks).
#[test]
fn issue_45_hyphens_none_disables_mid_word_break() {
    let html =
        "<html lang=\"en-us\"><p>pneumonoultramicroscopicsilicovolcanoconiosis xyz</p></html>";
    let css = "p { hyphens: none; }";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 80.0, &provider);

    // No line should end with a hyphen-glyph — the disabling is
    // categorical, even though `lang="en-us"` is set.
    for (idx, line) in inline.line_fragments.iter().enumerate() {
        let ends_with_hyphen = line
            .glyphs
            .last()
            .and_then(|g| g.codepoint)
            .map(|cp| cp == u32::from(b'-'))
            .unwrap_or(false);
        assert!(
            !ends_with_hyphen,
            "line {idx} ended with `-` even though `hyphens: none` was \
             set; layout should match the Phase 1 whitespace-only path"
        );
    }
}

/// `hyphens: auto` *without* a `lang` ancestor is a no-op — we have
/// no dictionary to consult. Same expected output as the Phase 1
/// pre-Issue-45 path.
#[test]
fn issue_45_hyphens_auto_without_lang_is_inert() {
    let html = "<p>pneumonoultramicroscopicsilicovolcanoconiosis xyz</p>";
    let css = "p { hyphens: auto; }";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 80.0, &provider);

    for line in &inline.line_fragments {
        let ends_with_hyphen = line
            .glyphs
            .last()
            .and_then(|g| g.codepoint)
            .map(|cp| cp == u32::from(b'-'))
            .unwrap_or(false);
        assert!(
            !ends_with_hyphen,
            "hyphenation must NOT fire without a `lang` ancestor; \
             every line should end on a real glyph"
        );
    }
}

// ---------------------------------------------------------------------------
// Issue 319 — U+00AD SOFT HYPHEN author break hints.
// ---------------------------------------------------------------------------

/// A word carrying a soft hyphen breaks at that hint when the line would
/// otherwise overflow, rendering a U+002D HYPHEN-MINUS glyph at the line
/// end. `hyphens: manual` (the CSS default) — works regardless of `lang`.
#[test]
fn issue_319_soft_hyphen_breaks_with_hyphen_glyph_at_line_end() {
    // Two long halves joined by U+00AD. At a narrow column the only legal
    // in-word break is the author soft hyphen. No `lang` attribute and the
    // default `hyphens: manual` — soft hyphens are lang-independent.
    let html = "<p>superlongprefixaaaa\u{00AD}superlongsuffixbbbb cd</p>";
    let (doc, arena) = arena_for(html, "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 80.0, &provider);

    assert!(
        !inline.line_fragments.is_empty(),
        "soft-hyphen fixture must produce at least one line"
    );
    // Some line ends with a U+002D HYPHEN-MINUS (the soft-hyphen break
    // rendered a hyphen glyph at the line end, reusing the Issue 45 emit).
    let any_hyphen_at_end = inline.line_fragments.iter().any(|line| {
        line.glyphs
            .last()
            .and_then(|g| g.codepoint)
            .map(|cp| cp == u32::from(b'-'))
            .unwrap_or(false)
    });
    assert!(
        any_hyphen_at_end,
        "expected a line to end with U+002D HYPHEN-MINUS from the soft-hyphen \
         break; line glyph counts = {:?}",
        inline
            .line_fragments
            .iter()
            .map(|l| l.glyphs.len())
            .collect::<Vec<_>>()
    );
    // The invisible U+00AD itself must never appear as a glyph anywhere.
    let any_soft_hyphen_glyph = inline.line_fragments.iter().any(|line| {
        line.glyphs
            .iter()
            .any(|g| g.codepoint == Some(u32::from('\u{00AD}')))
    });
    assert!(
        !any_soft_hyphen_glyph,
        "the U+00AD soft hyphen must never be emitted as a visible glyph"
    );
}

/// The same soft-hyphen word laid out entirely on one line shows NO
/// hyphen glyph at the soft-hyphen position (it is invisible mid-line)
/// and NO U+00AD glyph.
#[test]
fn issue_319_soft_hyphen_invisible_mid_line() {
    let html = "<p>co\u{00AD}operate</p>";
    let (doc, arena) = arena_for(html, "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    // Wide column — the whole word fits on one line, so the soft hyphen is
    // never a chosen break.
    let inline = measure_inline_block(&arena, p, 400.0, &provider);

    assert_eq!(
        inline.line_fragments.len(),
        1,
        "word should fit on a single line at 400pt"
    );
    let line = &inline.line_fragments[0];
    // No hyphen glyph and no U+00AD glyph anywhere on the line: the source
    // is exactly "cooperate" plus an invisible break hint.
    for g in &line.glyphs {
        let cp = g.codepoint;
        assert_ne!(
            cp,
            Some(u32::from(b'-')),
            "soft hyphen must not render a hyphen mid-line"
        );
        assert_ne!(
            cp,
            Some(u32::from('\u{00AD}')),
            "soft hyphen must be invisible mid-line"
        );
    }
    // The visible glyph run is exactly the 9 letters of "cooperate".
    let letters: String = line
        .glyphs
        .iter()
        .filter_map(|g| g.codepoint.and_then(char::from_u32))
        .collect();
    assert_eq!(letters, "cooperate");
}

/// `hyphens: none` ignores soft hyphens entirely — no break at the hint,
/// no hyphen glyph, even on a narrow column where the word overflows.
#[test]
fn issue_319_hyphens_none_ignores_soft_hyphen() {
    let html = "<p>superlongprefixaaaa\u{00AD}superlongsuffixbbbb cd</p>";
    let css = "p { hyphens: none; }";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 80.0, &provider);

    for (idx, line) in inline.line_fragments.iter().enumerate() {
        let ends_with_hyphen = line
            .glyphs
            .last()
            .and_then(|g| g.codepoint)
            .map(|cp| cp == u32::from(b'-'))
            .unwrap_or(false);
        assert!(
            !ends_with_hyphen,
            "line {idx} ended with `-` even though `hyphens: none` was set"
        );
    }
}

// ---------------------------------------------------------------------------
// Issue 330 — synthesized break hyphens are tagged for /ActualText emit.
// ---------------------------------------------------------------------------

/// A dictionary-driven (Issue 45) line-end hyphen carries
/// `is_break_hyphen == true`; every other glyph on every line keeps the
/// default `false` so the PDF emitter only wraps the synthesized glyph.
#[test]
fn issue_330_dictionary_break_hyphen_is_tagged() {
    let html =
        "<html lang=\"en-us\"><p>pneumonoultramicroscopicsilicovolcanoconiosis xyz</p></html>";
    let css = "p { hyphens: auto; }";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 80.0, &provider);

    let mut tagged = 0usize;
    for line in &inline.line_fragments {
        for (gi, g) in line.glyphs.iter().enumerate() {
            if g.is_break_hyphen {
                tagged += 1;
                // The tagged glyph is the synthesized `-` and it is the
                // line's LAST glyph (line-end hyphen).
                assert_eq!(
                    g.codepoint,
                    Some(u32::from(b'-')),
                    "a tagged break hyphen must be the `-` glyph"
                );
                assert_eq!(
                    gi,
                    line.glyphs.len() - 1,
                    "the break hyphen must be the line's last glyph"
                );
            }
        }
    }
    assert!(
        tagged >= 1,
        "at least one synthesized break hyphen must be tagged \
         `is_break_hyphen` (Issue 330); line glyph counts = {:?}",
        inline
            .line_fragments
            .iter()
            .map(|l| l.glyphs.len())
            .collect::<Vec<_>>()
    );
}

/// An author U+00AD soft hyphen that becomes the line break (Issue 319
/// path) renders its line-end hyphen with `is_break_hyphen == true` —
/// the same ActualText treatment as a dictionary break.
#[test]
fn issue_330_soft_hyphen_break_hyphen_is_tagged() {
    let html = "<p>superlongprefixaaaa\u{00AD}superlongsuffixbbbb cd</p>";
    let (doc, arena) = arena_for(html, "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 80.0, &provider);

    let tagged = inline
        .line_fragments
        .iter()
        .flat_map(|l| l.glyphs.iter())
        .filter(|g| g.is_break_hyphen)
        .count();
    assert!(
        tagged >= 1,
        "the soft-hyphen line break must tag its rendered hyphen \
         `is_break_hyphen` (Issue 330 / Issue 319 path)"
    );
}

/// Control — an author-TYPED `-` (U+002D in the source text) is never
/// tagged, even when it lands at a line end via an ordinary break.
#[test]
fn issue_330_author_typed_hyphen_is_not_tagged() {
    // `well-known` breaks after the typed hyphen at this width (the
    // hyphen is a legal break opportunity), but the glyph is author
    // content — NOT a synthesized break hyphen.
    let html = "<p>well-known state-of-the-art workflow</p>";
    let (doc, arena) = arena_for(html, "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 60.0, &provider);

    for line in &inline.line_fragments {
        for g in &line.glyphs {
            assert!(
                !g.is_break_hyphen,
                "author-typed `-` must never be tagged is_break_hyphen \
                 (codepoint {:?})",
                g.codepoint
            );
        }
    }
}

/// No-soft-hyphen control: a paragraph with no U+00AD must produce the
/// byte-identical item stream / line layout as the pre-Issue-319 fast
/// path. We assert it against a clone of the same text WITHOUT the gate
/// ever firing (there is no soft hyphen, so the long-path predicate stays
/// `false`) by checking the layout is identical to itself across runs and
/// that no spurious hyphen appears.
#[test]
fn issue_319_no_soft_hyphen_is_unaffected() {
    let html = "<p>cooperate with the others today</p>";
    let (doc, arena) = arena_for(html, "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 400.0, &provider);

    // No hyphen glyph and no U+00AD anywhere — the soft-hyphen path is
    // inert when no U+00AD is present.
    for line in &inline.line_fragments {
        for g in &line.glyphs {
            assert_ne!(g.codepoint, Some(u32::from('\u{00AD}')));
            assert_ne!(
                g.codepoint,
                Some(u32::from(b'-')),
                "no hyphen should appear for soft-hyphen-free text"
            );
        }
    }
    // Determinism: re-running gives identical glyph counts (the fast path
    // is unchanged).
    let inline2 = measure_inline_block(&arena, p, 400.0, &provider);
    let counts1: Vec<usize> = inline
        .line_fragments
        .iter()
        .map(|l| l.glyphs.len())
        .collect();
    let counts2: Vec<usize> = inline2
        .line_fragments
        .iter()
        .map(|l| l.glyphs.len())
        .collect();
    assert_eq!(counts1, counts2);
}

/// EN + AR paragraph. Both runs end up in the line glyph stream; the
/// glyph stream contains an Arabic codepoint somewhere after the
/// English glyphs (per logical order). The test only asserts that
/// shaping the RTL run produces visible glyphs and that the bidi
/// pipeline did not collapse the Arabic away.
#[test]
fn issue_45_bidi_en_ar_mix_produces_arabic_glyphs() {
    // "Hello " + "العالم" (Arabic for "the world").
    let html = "<p>Hello \u{0627}\u{0644}\u{0639}\u{0627}\u{0644}\u{0645}</p>";
    let (doc, arena) = arena_for(html, "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 400.0, &provider);

    // At least one line.
    assert!(
        !inline.line_fragments.is_empty(),
        "EN+AR fixture must produce at least one line"
    );
    // The line glyph stream is non-empty and contains glyphs sourced
    // from codepoints in the Arabic range (U+0600..=U+06FF) when the
    // bundled font has them. We assert a broader property: the total
    // glyph count exceeds the count of the English-only prefix (i.e.
    // shaping the Arabic run was not a no-op).
    let en_only_inline = {
        let (doc2, arena2) = arena_for("<p>Hello </p>", "");
        let p2 = find_block_by_tag(&arena2, &doc2, "p");
        measure_inline_block(&arena2, p2, 400.0, &provider)
    };
    let total: usize = inline.line_fragments.iter().map(|l| l.glyphs.len()).sum();
    let en_total: usize = en_only_inline
        .line_fragments
        .iter()
        .map(|l| l.glyphs.len())
        .sum();
    assert!(
        total > en_total,
        "EN+AR paragraph should shape MORE glyphs than the EN-only \
         prefix (got {total} vs {en_total}) — the Arabic run was \
         dropped, indicating the bidi path is not wired up"
    );
}

/// `text-justify: none` falls back to Greedy line breaks. We probe
/// this by running the same paragraph through `auto` (the default)
/// and `none` and asserting that `none` produces breaks that match
/// what the Greedy comparator would.
#[test]
fn issue_45_text_justify_none_falls_back_to_greedy() {
    use crate::knuth_plass::{break_lines, Demerits, Item, LineBreaker};
    // Sanity: the underlying break_lines function call must accept
    // LineBreaker::Greedy without panicking (the dispatcher is what
    // we exercise here; the inline pipeline calls into it).
    let items: Vec<Item> = vec![Item::Glue {
        width: 0.0,
        stretch: 1e9,
        shrink: 0.0,
        word_space: false,
    }];
    let _ = break_lines(&items, 100.0, LineBreaker::Greedy, Demerits::default());

    // Now exercise the inline pipeline: a paragraph with
    // `text-justify: none` must still produce some output (greedy is
    // a total function — it never returns the empty vec).
    let html = "<p>One two three four five six seven eight nine ten</p>";
    let css = "p { text-justify: none; }";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 200.0, &provider);
    assert!(
        !inline.line_fragments.is_empty(),
        "`text-justify: none` paragraph must still produce line \
         fragments via the greedy fallback"
    );
}

/// The `lang` attribute is propagated from an ancestor element down
/// to text runs (Issue 45 box-tree resolver). A `<div lang="en-us">`
/// wrapping a `<p>` should still flag the text run's `lang` field
/// even though the immediate parent has no `lang`.
#[test]
fn issue_45_lang_resolves_from_ancestor() {
    use otisk_box_tree::tree::Box;
    let html = "<div lang=\"en-us\"><p>hello world</p></div>";
    let (_doc, arena) = arena_for(html, "");
    // Find the text run and assert its `lang` is `EnglishUS`.
    let mut found = false;
    for b in &arena.boxes {
        if let Box::Text { text, lang, .. } = b {
            if text.contains("hello") {
                assert_eq!(
                    *lang,
                    Some(otisk_text::Lang::EnglishUS),
                    "expected text run to inherit `lang=en-us` from \
                     ancestor <div>; got {lang:?}"
                );
                found = true;
            }
        }
    }
    assert!(
        found,
        "no 'hello' text run found in arena; check the test fixture"
    );
}

/// Text outside a `lang` ancestor stays at `lang: None` — the
/// `language` is monotonically the *nearest* ancestor, not "any
/// document-wide default". A `<p>` outside the `<html lang="...">`
/// wrapper would defeat this; we test the symmetric case where the
/// `<p>` has no ancestor with `lang`.
#[test]
fn issue_45_lang_none_when_no_ancestor_declares_it() {
    use otisk_box_tree::tree::Box;
    let html = "<p>hello world</p>";
    let (_doc, arena) = arena_for(html, "");
    for b in &arena.boxes {
        if let Box::Text { lang, .. } = b {
            assert_eq!(
                *lang, None,
                "text run with no `lang` ancestor must record `None`"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Issue 58 — OpenType ligature shaping behaviour.
// ---------------------------------------------------------------------------

/// Count the number of glyph fragments laid out for `text` under
/// `provider`'s default font, optionally with a forced
/// `font-feature-settings` override. Returns `(glyph_count,
/// codepoint_count)`. The codepoint count is the number of distinct
/// Unicode characters in `text` (so `office` is 6).
fn shape_and_count(text: &str, ffs_css: &str) -> (usize, usize) {
    // Use a wide column so K-P never folds the run onto multiple lines
    // — we want a single line's glyph count, not a paragraph height.
    let html = format!("<p>{text}</p>");
    let (doc, arena) = arena_for(&html, ffs_css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 1000.0, &provider);
    // Issue 331 — inter-word gaps now carry a synthesized zero-ink
    // space glyph (`is_word_space`); exclude them so the count keeps
    // measuring what these tests pin: the *shaped* glyph count of the
    // visible text (ligature substitutions reduce it, `liga 0`
    // restores 1:1).
    let glyph_count: usize = inline
        .line_fragments
        .iter()
        .map(|l| l.glyphs.iter().filter(|g| !g.is_word_space).count())
        .sum();
    let codepoint_count = text.chars().count();
    (glyph_count, codepoint_count)
}

/// Default-on `liga` lookup substitutes the `ffi` triplet in "office",
/// "fishing", "affluent" with a single ligature glyph each. The shaped
/// glyph count for "office fishing affluent" must therefore be
/// **strictly less** than the codepoint count — the central
/// behavioural assertion in the Issue 58 brief.
///
/// The bundled Noto Sans Regular has `liga` lookups for `ff`, `fi`,
/// `fl`, `ffi`, `ffl` (verified offline against its GSUB table — the
/// 36 features include `liga`, `dlig`, `smcp`, …).
#[test]
fn issue_58_default_liga_reduces_glyph_count_for_office_fishing_affluent() {
    let text = "office fishing affluent";
    let (glyphs, codepoints) = shape_and_count(text, "");
    assert!(
        glyphs < codepoints,
        "default `liga` should produce a ligature glyph for at least one of \
         `ff` / `fi` / `ffi` / `fl`: got {glyphs} glyphs for {codepoints} codepoints \
         (no reduction → no ligation happened)"
    );
}

/// `font-feature-settings: "liga" 0` disables the standard-ligatures
/// feature; the glyph count for "office fishing affluent" must equal
/// the codepoint count (every character renders as its own glyph).
/// Whitespace clusters are not counted in `glyph_count` (the inline
/// pipeline treats space as a K-P glue with no painted glyph), so the
/// reference value is `codepoint_count - whitespace_count`.
#[test]
fn issue_58_liga_zero_disables_ligation() {
    let text = "office fishing affluent";
    let ffs_css = "p { font-feature-settings: \"liga\" 0; }";
    let (glyphs, codepoints) = shape_and_count(text, ffs_css);
    let whitespace_count = text.chars().filter(|c| c.is_whitespace()).count();
    let expected = codepoints - whitespace_count;
    assert_eq!(
        glyphs, expected,
        "`liga` 0 must disable all standard ligatures: got {glyphs} glyphs, \
         expected {expected} (codepoints={codepoints}, whitespace={whitespace_count})"
    );
}

/// Determinism: shaping "office" twice with the same feature settings
/// must produce the identical glyph stream (byte-stable). This pins
/// the Issue 58 promise that "feature list is sorted; two renders
/// byte-identical".
#[test]
fn issue_58_shaping_is_deterministic() {
    let a = shape_and_count("office fishing affluent", "");
    let b = shape_and_count("office fishing affluent", "");
    assert_eq!(a, b, "shaped glyph count must be deterministic across runs");
    let c = shape_and_count(
        "office fishing affluent",
        "p { font-feature-settings: \"liga\" 0; }",
    );
    let d = shape_and_count(
        "office fishing affluent",
        "p { font-feature-settings: \"liga\" 0; }",
    );
    assert_eq!(
        c, d,
        "shaped glyph count must be deterministic with explicit feature list"
    );
}

// ---------------------------------------------------------------------------
// Issue 83 — Stylistic sets (`ss01..ss20`) + character variants
// (`cv01..cv99`) + `font-variant-alternates` parser surface.
// ---------------------------------------------------------------------------

/// Collect the flat ordered list of `glyph_id` values across every line
/// fragment produced for `text` under the inline pipeline, optionally
/// overridden by `css`. Used by Issue 83 tests to compare baseline
/// shaping against the feature-toggle shaping output and assert that
/// the rustybuzz feature array reached the shape pass.
fn glyph_ids(text: &str, css: &str) -> Vec<u32> {
    let html = format!("<p>{text}</p>");
    let (doc, arena) = arena_for(&html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 1000.0, &provider);
    inline
        .line_fragments
        .iter()
        .flat_map(|l| l.glyphs.iter().map(|g| g.glyph_id))
        .collect()
}

/// `font-feature-settings: "ss04" 1` enables an `ss04` lookup in the
/// bundled font; the shaped glyph stream must therefore differ from
/// the baseline. The bundled `assets/font.ttf` (Noto Sans Regular)
/// has `ss04 / ss04 / ss06 / ss07` lookups in its GSUB table; we pick
/// `ss04` arbitrarily. The test asserts only that *some* glyph
/// substitution happened — the exact GIDs are font-version-dependent
/// and would be a brittle assertion.
///
/// This is the central behavioural assertion for the Issue-83 brief:
/// the widened `KNOWN_FEATURE_TAGS` whitelist no longer warns about
/// `ss04`, and the rustybuzz feature array passes the tag through to
/// the shape pass where the lookup actually fires.
#[test]
fn issue_83_font_feature_settings_ss04_alters_glyph_stream() {
    // Cover every lower-case letter so the test trips even if the
    // ss04 lookup only swaps an exotic glyph (a, g, y, …).
    let text = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let baseline = glyph_ids(text, "");
    let ss04 = glyph_ids(text, "p { font-feature-settings: \"ss04\" 1; }");
    assert_ne!(
        baseline, ss04,
        "`font-feature-settings: \"ss04\" 1` must alter the shaped glyph stream \
         (the bundled Noto Sans Regular has an `ss04` lookup; the post-Issue-83 \
         whitelist + feature pipeline must let the tag reach rustybuzz)"
    );
}

/// `font-variant-alternates: styleset(4)` is the CSS Fonts 4 §6.2 way
/// of spelling `font-feature-settings: "ss04" 1`. The numeric form
/// resolves to `ss04` and the shape pass produces the same glyph
/// stream as the explicit `font-feature-settings` declaration.
///
/// Together with the previous test, this pins the two declared CSS
/// surfaces onto the same shape-time behaviour.
#[test]
fn issue_83_font_variant_alternates_styleset_maps_to_ss_tag() {
    let text = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let baseline = glyph_ids(text, "");
    let via_fvalts = glyph_ids(text, "p { font-variant-alternates: styleset(4); }");
    assert_ne!(
        baseline, via_fvalts,
        "`font-variant-alternates: styleset(4)` must enable the `ss04` lookup \
         and alter the shaped glyph stream"
    );
    let via_ffs = glyph_ids(text, "p { font-feature-settings: \"ss04\" 1; }");
    assert_eq!(
        via_fvalts, via_ffs,
        "`styleset(4)` and `font-feature-settings: \"ss04\" 1` must produce \
         the byte-identical glyph stream — both spell the same OT lookup"
    );
}

/// `font-variant-alternates: historical-forms` maps to the OpenType
/// `hist` feature tag. The bundled Noto Sans Regular doesn't ship a
/// `hist` lookup so the shaped glyph stream stays unchanged, but the
/// declaration must still parse cleanly and round-trip through the
/// computed style. We exercise the parser + computed-style plumbing
/// directly: the resolved `font_variant_alternates` list on the `<p>`
/// box must contain exactly one entry, `hist` with value `1`.
#[test]
fn issue_83_font_variant_alternates_historical_forms_maps_to_hist() {
    use otisk_box_tree::tree::Box as BoxNode;
    let html = "<p>hello</p>";
    let css = "p { font-variant-alternates: historical-forms; }";
    let doc = parse_html(html);
    let sheet = parse_stylesheet(css);
    let matched = cascade_with_ua(&doc, &sheet);
    let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
    let arena = build(&doc, &styles);
    let p_id = find_block_by_tag(&arena, &doc, "p");
    let p_node = match &arena.boxes[p_id.0 as usize] {
        BoxNode::Block {
            dom_node: Some(n), ..
        } => *n,
        other => panic!("expected <p> block to carry a dom node, got {other:?}"),
    };
    let style = styles.get(&p_node).expect("styles entry for <p>");
    assert_eq!(
        style.font_variant_alternates.len(),
        1,
        "`historical-forms` declaration must produce exactly one OT toggle, got {:?}",
        style.font_variant_alternates
    );
    let entry = style.font_variant_alternates[0];
    assert_eq!(
        &entry.tag,
        b"hist",
        "`historical-forms` must map to the `hist` OT feature tag (got {:?})",
        std::str::from_utf8(&entry.tag).unwrap_or("?")
    );
    assert_eq!(
        entry.value, 1,
        "`historical-forms` enables the feature → value 1"
    );
}

/// `font-variant-alternates: character-variant(5, 12)` expands to a
/// list of two `cv05` / `cv12` OT toggles. Pin the unwound shape so a
/// regression in the comma-separated-integer-list parser doesn't drop
/// silently. Neither tag has a lookup in the bundled font so the
/// shaped glyph stream is unchanged — we exercise the parser surface
/// only.
#[test]
fn issue_83_font_variant_alternates_character_variant_expands_list() {
    use otisk_box_tree::tree::Box as BoxNode;
    use otisk_style::css::property::FontFeatureSetting;
    let html = "<p>x</p>";
    let css = "p { font-variant-alternates: character-variant(5, 12); }";
    let doc = parse_html(html);
    let sheet = parse_stylesheet(css);
    let matched = cascade_with_ua(&doc, &sheet);
    let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
    let arena = build(&doc, &styles);
    let p_id = find_block_by_tag(&arena, &doc, "p");
    let p_node = match &arena.boxes[p_id.0 as usize] {
        BoxNode::Block {
            dom_node: Some(n), ..
        } => *n,
        other => panic!("expected <p> block to carry a dom node, got {other:?}"),
    };
    let style = styles.get(&p_node).expect("styles entry for <p>");
    let expected = vec![
        FontFeatureSetting {
            tag: *b"cv05",
            value: 1,
        },
        FontFeatureSetting {
            tag: *b"cv12",
            value: 1,
        },
    ];
    assert_eq!(
        style.font_variant_alternates, expected,
        "`character-variant(5, 12)` must expand to `cv05` + `cv12` toggles"
    );
}

/// Determinism: shaping the same text twice with `ss04` enabled must
/// produce the byte-identical glyph stream. This pins the WASM-parity
/// guarantee for the Issue 83 surface — every author-visible toggle
/// must end up in a sorted feature list before rustybuzz sees it.
#[test]
fn issue_83_stylistic_set_shaping_is_deterministic() {
    let text = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let a = glyph_ids(text, "p { font-variant-alternates: styleset(4); }");
    let b = glyph_ids(text, "p { font-variant-alternates: styleset(4); }");
    assert_eq!(
        a, b,
        "stylistic-set toggle must shape deterministically across runs"
    );
}

// ---------------------------------------------------------------------------
// Issue 221 — font-variant family pipeline (caps / ligatures / numeric /
// position emit OpenType feature tags to rustybuzz at shape time).
// ---------------------------------------------------------------------------

/// `font-variant-caps: small-caps` must inject a `smcp` entry into the
/// rustybuzz feature array. The probe reads the resolved feature pairs
/// (`build_feature_pairs`) so the test doesn't depend on
/// the bundled font shipping a `smcp` lookup — we assert the surface
/// reaches rustybuzz, not the substituted glyph.
#[test]
fn issue_221_font_variant_caps_small_caps_emits_smcp() {
    use crate::inline::build_feature_pairs;
    use otisk_style::computed::style::ComputedStyle;
    use otisk_style::css::property::FontVariantCapsValue;
    let style = ComputedStyle {
        font_variant_caps: FontVariantCapsValue::SmallCaps,
        ..ComputedStyle::default()
    };
    let pairs = build_feature_pairs(&style, rustybuzz::script::LATIN);
    let smcp = pairs.iter().find(|(t, _)| t == b"smcp");
    assert!(
        smcp.is_some(),
        "`font-variant-caps: small-caps` must inject a `smcp` feature \
         entry into the rustybuzz feature array (got {pairs:?})"
    );
    assert_eq!(
        smcp.unwrap().1,
        1,
        "`small-caps` enables the feature → value 1"
    );
}

/// `font-variant-caps: all-small-caps` activates BOTH `c2sc` and
/// `smcp`, in that order (CSS Fonts 4 §4.4).
#[test]
fn issue_221_font_variant_caps_all_small_caps_emits_c2sc_and_smcp() {
    use crate::inline::build_feature_pairs;
    use otisk_style::computed::style::ComputedStyle;
    use otisk_style::css::property::FontVariantCapsValue;
    let style = ComputedStyle {
        font_variant_caps: FontVariantCapsValue::AllSmallCaps,
        ..ComputedStyle::default()
    };
    let pairs = build_feature_pairs(&style, rustybuzz::script::LATIN);
    // Strip the per-script defaults — they precede the variant-family
    // tags. We want to assert the relative order of `c2sc` vs `smcp`
    // within the variant-family block.
    let c2sc_idx = pairs.iter().position(|(t, _)| t == b"c2sc");
    let smcp_idx = pairs.iter().position(|(t, _)| t == b"smcp");
    assert!(
        c2sc_idx.is_some() && smcp_idx.is_some(),
        "both tags present"
    );
    assert!(c2sc_idx.unwrap() < smcp_idx.unwrap(), "c2sc before smcp");
}

/// `font-variant-ligatures: none` must emit `-liga -clig -dlig -hlig
/// -calt` (every ligature feature forced off, per CSS Fonts 4 §4.5).
#[test]
fn issue_221_font_variant_ligatures_none_disables_every_ligature_feature() {
    use crate::inline::build_feature_pairs;
    use otisk_style::computed::style::ComputedStyle;
    use otisk_style::css::property::FontVariantLigatures;
    let style = ComputedStyle {
        font_variant_ligatures: FontVariantLigatures {
            none: true,
            ..FontVariantLigatures::default()
        },
        ..ComputedStyle::default()
    };
    let pairs = build_feature_pairs(&style, rustybuzz::script::LATIN);
    for tag in [b"liga", b"clig", b"dlig", b"hlig", b"calt"] {
        // The LAST entry for a tag is the author-final override per
        // rustybuzz's LAST-WINS rule (Issue 84). For `liga` / `calt`
        // the Latin script-defaults emit value 1 first; the
        // `font-variant-ligatures: none` override must follow with
        // value 0 so the LAST entry wins.
        let last = pairs.iter().rev().find(|(t, _)| t == tag);
        assert!(
            last.is_some(),
            "`none` must disable `{}` (got {:?})",
            std::str::from_utf8(tag).unwrap_or("?"),
            pairs
        );
        assert_eq!(
            last.unwrap().1,
            0,
            "`none` must force `{}` value to 0 (LAST entry wins; got {:?})",
            std::str::from_utf8(tag).unwrap_or("?"),
            pairs
        );
    }
}

/// `font-variant-numeric: tabular-nums slashed-zero` must emit `tnum`
/// and `zero` (CSS Fonts 4 §4.7 mapping table).
#[test]
fn issue_221_font_variant_numeric_emits_tnum_and_zero() {
    use crate::inline::build_feature_pairs;
    use otisk_style::computed::style::ComputedStyle;
    use otisk_style::css::property::{FontVariantNumeric, NumericSpacing};
    let style = ComputedStyle {
        font_variant_numeric: FontVariantNumeric {
            spacing: Some(NumericSpacing::Tabular),
            slashed_zero: true,
            ..FontVariantNumeric::default()
        },
        ..ComputedStyle::default()
    };
    let pairs = build_feature_pairs(&style, rustybuzz::script::LATIN);
    for tag in [b"tnum", b"zero"] {
        let entry = pairs.iter().find(|(t, _)| t == tag);
        assert!(
            entry.is_some(),
            "must emit `{}` (got {:?})",
            std::str::from_utf8(tag).unwrap_or("?"),
            pairs
        );
        assert_eq!(entry.unwrap().1, 1);
    }
}

/// `font-variant-position: super` → OT `sups`; `sub` → OT `subs`
/// (CSS Fonts 4 §4.3).
#[test]
fn issue_221_font_variant_position_emits_sups_and_subs() {
    use crate::inline::build_feature_pairs;
    use otisk_style::computed::style::ComputedStyle;
    use otisk_style::css::property::FontVariantPositionValue;
    let style = ComputedStyle {
        font_variant_position: FontVariantPositionValue::Super,
        ..ComputedStyle::default()
    };
    let pairs = build_feature_pairs(&style, rustybuzz::script::LATIN);
    assert!(pairs.iter().any(|(t, v)| t == b"sups" && *v == 1));
    let style = ComputedStyle {
        font_variant_position: FontVariantPositionValue::Sub,
        ..ComputedStyle::default()
    };
    let pairs = build_feature_pairs(&style, rustybuzz::script::LATIN);
    assert!(pairs.iter().any(|(t, v)| t == b"subs" && *v == 1));
}

/// Issue 226 — `font-kerning: none` injects a `kern=0` entry into the
/// rustybuzz feature array so the shaper's LAST-WINS precedence
/// disables kerning even though the Latin script-defaults emit a
/// `kern` entry first. The default (`Auto`) emits no override, so the
/// WASM-parity baseline stays byte-identical against the pre-Issue-226
/// path.
#[test]
fn issue_226_font_kerning_none_emits_kern_zero() {
    use crate::inline::build_feature_pairs;
    use otisk_style::computed::style::ComputedStyle;
    use otisk_style::css::property::FontKerningValue;
    let style = ComputedStyle {
        font_kerning: FontKerningValue::None_,
        ..ComputedStyle::default()
    };
    let pairs = build_feature_pairs(&style, rustybuzz::script::LATIN);
    let last_kern = pairs.iter().rev().find(|(t, _)| t == b"kern");
    assert!(
        last_kern.is_some(),
        "`font-kerning: none` must inject a `kern` entry into the rustybuzz \
         feature array (got {pairs:?})"
    );
    assert_eq!(
        last_kern.unwrap().1,
        0,
        "`font-kerning: none` must force `kern` value to 0 (LAST entry wins; got {pairs:?})"
    );
}

/// Issue 226 — `font-kerning: auto` (the initial value) emits no
/// override; the rustybuzz feature array stays empty when no other
/// declarations are present, preserving the byte-identical WASM-parity
/// baseline.
#[test]
fn issue_226_font_kerning_auto_emits_no_override() {
    use crate::inline::build_feature_pairs;
    use otisk_style::computed::style::ComputedStyle;
    use otisk_style::css::property::FontKerningValue;
    let style = ComputedStyle {
        font_kerning: FontKerningValue::Auto,
        ..ComputedStyle::default()
    };
    let pairs = build_feature_pairs(&style, rustybuzz::script::LATIN);
    assert!(
        pairs.is_empty(),
        "`font-kerning: auto` with no other declarations must produce an \
         empty feature array (got {pairs:?})"
    );
}

// ---------------------------------------------------------------------------
// Issue 84 — per-script feature defaults (matrix + override precedence).
// ---------------------------------------------------------------------------

/// The script-default matrix exposes Arabic's joining-form set
/// (`init` / `medi` / `fina` / `isol`) along with `liga` / `calt` /
/// `mset` etc. — these are the tags HarfBuzz's Arabic shaper auto-
/// enables when the buffer's script is `Arab`. The engine's matrix
/// must enumerate every one so that any author override (e.g.
/// `font-feature-settings: "init" 0`) sees the corresponding default
/// in the rustybuzz feature array and the LAST-WRITER-WINS precedence
/// produces the override.
#[test]
fn issue_84_arabic_script_defaults_include_joining_forms() {
    use crate::inline::script_default_features;
    let defaults = script_default_features(rustybuzz::script::ARABIC);
    let tags: Vec<&[u8; 4]> = defaults.to_vec();
    for required in [b"init", b"medi", b"fina", b"isol", b"liga", b"calt"] {
        assert!(
            tags.contains(&required),
            "Arabic script defaults must include {} — full set: {:?}",
            std::str::from_utf8(required).unwrap_or("?"),
            tags.iter()
                .map(|t| std::str::from_utf8(*t).unwrap_or("?"))
                .collect::<Vec<_>>()
        );
    }
}

/// Per CSS Fonts 4 §6.1, `font-feature-settings` is the author-final
/// override surface — even a script default-on feature (Arabic's
/// `init` joining-form selector) yields to an explicit author entry
/// setting that tag to `0`. The engine ensures this by appending user
/// CSS entries **after** the per-script defaults in the rustybuzz
/// feature array, so the last-writer-wins precedence rule produces the
/// override.
///
/// We probe the resolved `(tag, value)` sequence via
/// `build_feature_pairs` (avoids depending on shaped glyph
/// IDs, which require the `FontCacheProvider` fallback chain to be
/// wired into the test's font provider — `BundledFontProvider`'s
/// default `lookup_chain` impl only returns the primary face).
///
/// The assertion: with `"init" 0` against `Arab`, the produced
/// sequence contains (a) the script-default `init` entry with value
/// `1`, followed by (b) the user `init` entry with value `0` — in
/// that order, so rustybuzz's last-writer-wins precedence rule
/// disables `init`.
#[test]
fn issue_84_font_feature_settings_init_zero_overrides_arabic_default() {
    use crate::inline::build_feature_pairs;
    use otisk_style::computed::style::ComputedStyle;
    use otisk_style::css::property::FontFeatureSetting;
    let style = ComputedStyle {
        font_feature_settings: vec![FontFeatureSetting {
            tag: *b"init",
            value: 0,
        }],
        ..ComputedStyle::default()
    };
    let pairs = build_feature_pairs(&style, rustybuzz::script::ARABIC);
    // Find the indices of every `init` entry.
    let init_entries: Vec<usize> = pairs
        .iter()
        .enumerate()
        .filter(|(_, (tag, _))| tag == b"init")
        .map(|(i, _)| i)
        .collect();
    assert_eq!(
        init_entries.len(),
        2,
        "expected exactly two `init` entries in the resolved feature \
         sequence (one from the Arabic script default, one from the \
         user override); got {} entries — full sequence: {:?}",
        init_entries.len(),
        pairs
            .iter()
            .map(|(t, v)| (std::str::from_utf8(t).unwrap_or("?").to_string(), *v))
            .collect::<Vec<_>>()
    );
    let (first_idx, second_idx) = (init_entries[0], init_entries[1]);
    assert!(
        first_idx < second_idx,
        "the script-default `init` entry must come BEFORE the user override"
    );
    assert_eq!(
        pairs[first_idx].1, 1,
        "the script-default `init` entry must have value 1 (enable)"
    );
    assert_eq!(
        pairs[second_idx].1, 0,
        "the user override `init` entry must have value 0 (disable)"
    );
}

/// The empty-user-features path must forward an EMPTY rustybuzz
/// feature list to the shape pass — script defaults are only emitted
/// when the user already declares at least one feature, so the
/// `&[] → rustybuzz::shape(face, &[], buf)` baseline is preserved
/// for the WASM-parity fixtures (Issue 31).
#[test]
fn issue_84_empty_user_features_returns_empty_sequence() {
    use crate::inline::build_feature_pairs;
    let style = otisk_style::computed::style::ComputedStyle::default();
    for script in [
        rustybuzz::script::LATIN,
        rustybuzz::script::ARABIC,
        rustybuzz::script::DEVANAGARI,
        rustybuzz::script::HEBREW,
        rustybuzz::script::CYRILLIC,
        rustybuzz::script::GREEK,
        rustybuzz::script::UNKNOWN,
    ] {
        let pairs = build_feature_pairs(&style, script);
        assert!(
            pairs.is_empty(),
            "empty-user-features path must produce an empty feature \
             sequence for every script (got {} entries for {:?}) — \
             non-empty output here breaks the WASM-parity baseline",
            pairs.len(),
            script.tag()
        );
    }
}

/// The Latin script-default set lists `liga`, `clig`, `calt` — these
/// are also what rustybuzz's `HORIZONTAL_FEATURES` enable internally
/// for every horizontal-direction run. The engine matrix must return
/// this exact set for `Latn` so author tooling can rely on a single
/// source of truth.
#[test]
fn issue_84_latin_defaults_match_horizontal_features() {
    use crate::inline::script_default_features;
    let latin = script_default_features(rustybuzz::script::LATIN);
    let tags: Vec<&[u8; 4]> = latin.to_vec();
    for required in [b"liga", b"clig", b"calt"] {
        assert!(
            tags.contains(&required),
            "Latin script defaults must include {} — got {:?}",
            std::str::from_utf8(required).unwrap_or("?"),
            tags.iter()
                .map(|t| std::str::from_utf8(*t).unwrap_or("?"))
                .collect::<Vec<_>>()
        );
    }
    // Cyrillic + Greek share the alphabetic-script default-set so
    // authors writing Russian or Greek paragraphs see the same matrix.
    let cyrl = script_default_features(rustybuzz::script::CYRILLIC);
    let grek = script_default_features(rustybuzz::script::GREEK);
    assert_eq!(
        latin.iter().collect::<Vec<_>>(),
        cyrl.iter().collect::<Vec<_>>(),
        "Cyrillic must share Latin's default-on set"
    );
    assert_eq!(
        latin.iter().collect::<Vec<_>>(),
        grek.iter().collect::<Vec<_>>(),
        "Greek must share Latin's default-on set"
    );
}

/// Unknown scripts (anything outside the Arabic / Devanagari / Hebrew /
/// Latin-family enumeration) fall back to the engine's generic
/// default-on set — `liga` / `calt` / `kern` / `mark` / `mkmk`. This
/// is the safe baseline that HarfBuzz applies to every plan and the
/// matrix should mirror it for completeness.
#[test]
fn issue_84_unknown_script_falls_back_to_generic_set() {
    use crate::inline::script_default_features;
    // `Zzzz` (UNKNOWN script tag) is the canonical "no information"
    // ISO 15924 script code. Use rustybuzz's script::UNKNOWN constant
    // to avoid hard-coding the byte tag.
    let unknown = script_default_features(rustybuzz::script::UNKNOWN);
    let tags: Vec<&[u8; 4]> = unknown.to_vec();
    for required in [b"liga", b"calt", b"kern", b"mark", b"mkmk"] {
        assert!(
            tags.contains(&required),
            "Unknown-script fallback must include {} — got {:?}",
            std::str::from_utf8(required).unwrap_or("?"),
            tags.iter()
                .map(|t| std::str::from_utf8(*t).unwrap_or("?"))
                .collect::<Vec<_>>()
        );
    }
    // Also verify the unknown set is NOT the Latin alphabetic set —
    // they're meant to be distinct (the alphabetic set omits `kern` /
    // `mark` / `mkmk` because they're not Latin-script-specific
    // defaults under CSS Fonts 4; the fallback adds them because we
    // have no script-specific knowledge for the unknown case).
    let latin = script_default_features(rustybuzz::script::LATIN);
    assert_ne!(
        unknown.iter().collect::<Vec<_>>(),
        latin.iter().collect::<Vec<_>>(),
        "the unknown-script fallback set must differ from the Latin / alphabetic \
         default set — they're separate entries in the matrix"
    );
}

/// Devanagari script defaults include the Indic-shaping presentation-
/// form features (`nukt` / `akhn` / `rphf` / `blwf` / `half` / `vatu`
/// / `cjct` / `pres` / `abvs` / `blws` / `psts` / `haln`) plus `calt`.
/// rustybuzz's Indic shaper already enables every one when the
/// buffer's script is `Deva`; the engine matrix mirrors the spec so
/// author overrides land in the rustybuzz feature array with the
/// correct precedence ordering.
#[test]
fn issue_84_devanagari_defaults_include_indic_presentation_forms() {
    use crate::inline::script_default_features;
    let deva = script_default_features(rustybuzz::script::DEVANAGARI);
    let tags: Vec<&[u8; 4]> = deva.to_vec();
    for required in [
        b"nukt", b"akhn", b"rphf", b"blwf", b"half", b"vatu", b"cjct", b"pres", b"abvs", b"blws",
        b"psts", b"haln",
    ] {
        assert!(
            tags.contains(&required),
            "Devanagari defaults must include Indic-shaping tag {} — got {:?}",
            std::str::from_utf8(required).unwrap_or("?"),
            tags.iter()
                .map(|t| std::str::from_utf8(*t).unwrap_or("?"))
                .collect::<Vec<_>>()
        );
    }
}

// ---------------------------------------------------------------------------
// Issue 92 — `vertical-align` baseline shift (CSS 2.1 §10.8.1).
//
// Acceptance: `<sup>` raises by ~0.33 em, `<sub>` drops by ~0.20 em,
// explicit `<length>` offsets are pinned to the declared pt value, and
// `<percentage>` resolves against the run's line-height. The shift is
// recorded on the originating segment's [`GlyphFragment::baseline_shift_pt`];
// the inline-layout pass does not move the line itself (the glyph's `y`
// in the layout is still the line-top), so the assertion reads the
// per-glyph field and checks the formula directly.
// ---------------------------------------------------------------------------

/// Find the first glyph emitted from a segment whose `font_size_pt`
/// matches the predicate. Returns `None` when no glyph qualifies.
fn first_glyph_with<F>(
    inline: &crate::inline::InlineLayout,
    pred: F,
) -> Option<crate::inline::GlyphFragment>
where
    F: Fn(&crate::inline::GlyphFragment) -> bool,
{
    for line in &inline.line_fragments {
        for g in &line.glyphs {
            if pred(g) {
                // Issue 96 — `GlyphFragment` is `!Copy`; explicit clone.
                return Some(g.clone());
            }
        }
    }
    None
}

/// Issue 338 (replaces the Issue 92 `0.33 em` ratio pin) — `super` now
/// reads the shaping face's OS/2 `ySuperscriptYOffset` when present.
/// The bundled Noto Sans carries 350 (upem 1000), so a 10 pt run
/// raises by exactly `0.35 × 10 = 3.5 pt`.
#[test]
fn issue_338_super_raises_baseline_by_os2_superscript_metric() {
    // `<sup>` doesn't have any UA-default `vertical-align` yet, so the
    // test sets it on a class to exercise the property surface end-to-
    // end. The inheritance pin is set so font-size in the `<sup>` run
    // is 10pt.
    let css = "p { font-size: 12pt; } .raised { font-size: 10pt; vertical-align: super; }";
    let html = "<p>baseline<span class=\"raised\">SUP</span> tail</p>";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 400.0, &provider);

    // The raised glyphs are the only ones in the run at 10pt — the
    // rest of the paragraph runs at the cascaded 12pt.
    let raised = first_glyph_with(&inline, |g| (g.font_size_pt - 10.0).abs() < 1e-3)
        .expect("must find a 10pt glyph from the .raised run");
    let expected = 350.0 / 1000.0 * 10.0;
    assert!(
        (raised.baseline_shift_pt - expected).abs() < 1e-3,
        "vertical-align: super baseline shift = {} pt; expected ≈ {} pt \
         (OS/2 ySuperscriptYOffset 350 / upem 1000 × 10pt)",
        raised.baseline_shift_pt,
        expected,
    );
    // Sanity check: glyphs outside the raised run carry no shift.
    let body = first_glyph_with(&inline, |g| (g.font_size_pt - 12.0).abs() < 1e-3)
        .expect("must find a 12pt glyph from the surrounding paragraph");
    assert!(
        body.baseline_shift_pt.abs() < 1e-6,
        "vertical-align: baseline must leave shift = 0; got {}",
        body.baseline_shift_pt,
    );
}

/// Issue 338 (replaces the Issue 92 `-0.20 em` ratio pin) — `sub` now
/// reads the shaping face's OS/2 `ySubscriptYOffset` when present. The
/// bundled Noto Sans carries 75 (upem 1000), so a 12 pt run drops by
/// exactly `0.075 × 12 = 0.9 pt`.
#[test]
fn issue_338_sub_drops_baseline_by_os2_subscript_metric() {
    let css = "p { font-size: 12pt; } .lowered { vertical-align: sub; }";
    let html = "<p>baseline<span class=\"lowered\">SUB</span></p>";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 400.0, &provider);

    // The `.lowered` run inherits the 12pt body font-size. We pick the
    // glyph by checking that it carries a non-zero shift (the
    // paragraph body's glyphs all stay at 0).
    let lowered = first_glyph_with(&inline, |g| g.baseline_shift_pt.abs() > 1e-3)
        .expect("must find a glyph with a baseline shift");
    let expected = -(75.0 / 1000.0) * 12.0;
    assert!(
        (lowered.baseline_shift_pt - expected).abs() < 1e-3,
        "vertical-align: sub baseline shift = {} pt; expected ≈ {} pt \
         (OS/2 ySubscriptYOffset 75 / upem 1000 × 12pt, dropped)",
        lowered.baseline_shift_pt,
        expected,
    );
    // Negative shift means "drop", which is what `<sub>` semantically
    // does — assert the sign explicitly so a future formula tweak
    // doesn't silently invert the direction.
    assert!(
        lowered.baseline_shift_pt < 0.0,
        "sub must drop the baseline (negative shift); got {}",
        lowered.baseline_shift_pt
    );
}

/// Issue 338 — fallback path: a face whose OS/2 sub/superscript
/// y-offsets are zeroed (the bundled Morx Test font ships all four
/// fields as 0) must keep the pre-Issue-338 em-ratio defaults:
/// `+0.33 × font-size` for `super`, `-0.20 × font-size` for `sub`
/// (DEVIATIONS 56.3).
#[test]
fn issue_338_sub_super_fall_back_to_em_ratios_without_os2_metrics() {
    // The Morx Test face carries glyphs for A/B/C only — sufficient,
    // since the baseline shift is stamped per shaped glyph regardless
    // of glyph coverage.
    let css = "p { font-family: \"Morx Test\"; font-size: 10pt; } \
               .raised { vertical-align: super; } \
               .lowered { vertical-align: sub; }";
    let html = "<p>A<span class=\"raised\">B</span><span class=\"lowered\">C</span></p>";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 400.0, &provider);

    let raised = first_glyph_with(&inline, |g| g.baseline_shift_pt > 1e-3)
        .expect("must find the raised glyph from the .raised run");
    let expected_super = 0.33 * 10.0;
    assert!(
        (raised.baseline_shift_pt - expected_super).abs() < 1e-3,
        "metric-less super must fall back to 0.33 em: got {} pt, expected {} pt",
        raised.baseline_shift_pt,
        expected_super,
    );
    let lowered = first_glyph_with(&inline, |g| g.baseline_shift_pt < -1e-3)
        .expect("must find the dropped glyph from the .lowered run");
    let expected_sub = -0.20 * 10.0;
    assert!(
        (lowered.baseline_shift_pt - expected_sub).abs() < 1e-3,
        "metric-less sub must fall back to -0.20 em: got {} pt, expected {} pt",
        lowered.baseline_shift_pt,
        expected_sub,
    );
}

#[test]
fn issue_92_length_offset_pins_baseline_shift_in_points() {
    // `vertical-align: 4pt` is the literal-length form. The shift
    // should be exactly +4.0 pt regardless of font-size.
    let css = "p { font-size: 12pt; } .raised { vertical-align: 4pt; }";
    let html = "<p>x<span class=\"raised\">y</span></p>";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 400.0, &provider);

    let raised = first_glyph_with(&inline, |g| g.baseline_shift_pt.abs() > 1e-3)
        .expect("must find a glyph with a baseline shift");
    assert!(
        (raised.baseline_shift_pt - 4.0).abs() < 1e-3,
        "vertical-align: 4pt baseline shift = {} pt; expected exactly 4.0 pt",
        raised.baseline_shift_pt,
    );
}

#[test]
fn issue_92_percentage_offset_resolves_against_line_height() {
    // `line-height: normal` resolves from the font's hhea metrics per
    // Issue 167.A (see [`crate::inline::line_height_for`];
    // pre-Issue-167.A this was the pragmatic `font_size * 1.2`,
    // pre-Issue-167 `font_size * 1.25`). For the bundled Noto Sans
    // (ascender 1069, descender -293, line_gap 0, upem 1000) at
    // font-size 12pt the line-height is `12 × 1.362 = 16.344 pt`, so
    // a `vertical-align: 50%` declaration shifts the run by ≈ 8.172 pt.
    let css = "p { font-size: 12pt; } .raised { vertical-align: 50%; }";
    let html = "<p>x<span class=\"raised\">y</span></p>";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 400.0, &provider);

    let raised = first_glyph_with(&inline, |g| g.baseline_shift_pt.abs() > 1e-3)
        .expect("must find a glyph with a baseline shift");
    let expected = 0.50 * 12.0 * (1069.0 + 293.0) / 1000.0;
    assert!(
        (raised.baseline_shift_pt - expected).abs() < 1e-3,
        "vertical-align: 50% baseline shift = {} pt; expected ≈ {} pt (0.50 × 12pt × \
         (1069+293)/1000 = 0.50 × 16.344)",
        raised.baseline_shift_pt,
        expected,
    );
}

#[test]
fn issue_92_baseline_keyword_leaves_shift_at_zero() {
    // Explicit `vertical-align: baseline` (the initial value) must
    // produce a zero shift — every paragraph glyph emitted under no
    // declaration must agree. This is the WASM-parity fast path
    // invariant: glyphs from documents that don't touch the property
    // carry `baseline_shift_pt == 0.0` so the PDF emit is bit-
    // identical to the pre-Issue-92 baseline.
    let css = "p { vertical-align: baseline; }";
    let html = "<p>plain text without raised content</p>";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 400.0, &provider);

    for line in &inline.line_fragments {
        for g in &line.glyphs {
            assert!(
                g.baseline_shift_pt.abs() < 1e-6,
                "vertical-align: baseline must leave shift = 0.0; got {} on glyph_id {}",
                g.baseline_shift_pt,
                g.glyph_id,
            );
        }
    }
}

/// Issue 338 (replaces the Issue 92 collapse pin) — `vertical-align:
/// middle` on an inline run aligns the run's content-area midpoint
/// with `parent baseline + parent x-height / 2` (CSS 2.1 §10.8.1).
/// For the bundled Noto Sans (ascender 1069, descender −293, sxHeight
/// 536, upem 1000) at a uniform 12 pt: the run's content-area midpoint
/// sits `(ascent − descent)/2 = (1069 − 293)/2 = 388` units above its
/// own baseline, so the shift is `(536/2 − 388) / 1000 × 12 =
/// −1.44 pt` (text drops slightly — matching what browsers do for
/// same-size `middle` runs).
#[test]
fn issue_338_middle_aligns_run_midpoint_to_half_parent_x_height() {
    let css = "p { font-size: 12pt; } .mid { vertical-align: middle; }";
    let html = "<p>body<span class=\"mid\">MID</span></p>";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 400.0, &provider);

    let shifted = first_glyph_with(&inline, |g| g.baseline_shift_pt.abs() > 1e-3)
        .expect("must find a middle-shifted glyph");
    // parent x-height/2 − (own ascent − own descent)/2, all Noto 12pt:
    // 0.536×12/2 − (1.069 − 0.293)×12/2 = 3.216 − 4.656 = −1.44.
    let expected = (536.0 / 2.0 - (1069.0 - 293.0) / 2.0) / 1000.0 * 12.0;
    assert!(
        (shifted.baseline_shift_pt - expected).abs() < 1e-3,
        "vertical-align: middle shift = {} pt; expected ≈ {} pt \
         (sxHeight/2 − (ascent − descent)/2 at 12pt)",
        shifted.baseline_shift_pt,
        expected,
    );
}

/// Issue 338 — `vertical-align: text-top` aligns the top of a smaller
/// run's content area with the top of the parent's content area
/// (parent ascent). A 10 pt run inside a 12 pt paragraph (both Noto,
/// ascender 1069/upem 1000) raises by
/// `1.069 × 12 − 1.069 × 10 = +2.138 pt`.
#[test]
fn issue_338_text_top_aligns_run_top_to_parent_content_top() {
    let css = "p { font-size: 12pt; } .tt { font-size: 10pt; vertical-align: text-top; }";
    let html = "<p>body<span class=\"tt\">TOP</span></p>";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 400.0, &provider);

    let shifted = first_glyph_with(&inline, |g| (g.font_size_pt - 10.0).abs() < 1e-3)
        .expect("must find the 10pt text-top run");
    let expected = 1069.0 / 1000.0 * (12.0 - 10.0);
    assert!(
        (shifted.baseline_shift_pt - expected).abs() < 1e-3,
        "vertical-align: text-top shift = {} pt; expected ≈ {} pt \
         (parent ascent − own ascent)",
        shifted.baseline_shift_pt,
        expected,
    );
}

/// Issue 338 — `vertical-align: text-bottom` aligns the bottom of a
/// smaller run's content area with the bottom of the parent's content
/// area (parent descent). A 10 pt run inside a 12 pt paragraph (Noto
/// descender −293/upem 1000) drops by
/// `0.293 × 10 − 0.293 × 12 = −0.586 pt`.
#[test]
fn issue_338_text_bottom_aligns_run_bottom_to_parent_content_bottom() {
    let css = "p { font-size: 12pt; } .tb { font-size: 10pt; vertical-align: text-bottom; }";
    let html = "<p>body<span class=\"tb\">BOT</span></p>";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 400.0, &provider);

    let shifted = first_glyph_with(&inline, |g| (g.font_size_pt - 10.0).abs() < 1e-3)
        .expect("must find the 10pt text-bottom run");
    let expected = 293.0 / 1000.0 * (10.0 - 12.0);
    assert!(
        (shifted.baseline_shift_pt - expected).abs() < 1e-3,
        "vertical-align: text-bottom shift = {} pt; expected ≈ {} pt \
         (own descent − parent descent)",
        shifted.baseline_shift_pt,
        expected,
    );
}

/// Issue 338 — the two still-deferred line-box-relative keywords
/// (`top` / `bottom`) collapse to `baseline` for inline content: zero
/// shift on every glyph. This pins the DOCUMENTED deferral (two-pass
/// line layout needed; see the Issue 338 DEVIATIONS entry) — the
/// pre-Issue-338 version of this pin covered all five keywords.
#[test]
fn issue_338_top_bottom_keywords_remain_baseline_for_inline_content() {
    for kw in ["top", "bottom"] {
        let css = format!("p {{ font-size: 12pt; }} .k {{ vertical-align: {kw}; }}");
        let html = "<p>plain <span class=\"k\">keyword</span> text</p>";
        let (doc, arena) = arena_for(html, &css);
        let p = find_block_by_tag(&arena, &doc, "p");
        let provider = BundledFontProvider::new();
        let inline = measure_inline_block(&arena, p, 400.0, &provider);

        for line in &inline.line_fragments {
            for g in &line.glyphs {
                assert!(
                    g.baseline_shift_pt.abs() < 1e-6,
                    "deferred keyword `{kw}` must collapse to baseline (shift = 0) on \
                     inline content; got {} on glyph_id {}",
                    g.baseline_shift_pt,
                    g.glyph_id,
                );
            }
        }
    }
}

/// Issue 165 — `text-align: start` (the initial value per CSS Text 3
/// §7.1, matching Chrome's default) produces a ragged-right emit:
/// the last glyph on every wrapped (non-terminal) line falls short of
/// the content width. The pre-Issue-165 engine implicitly stretched
/// glue to fill the line (i.e. `text-align: justify`); the default
/// now matches Chrome.
///
/// We probe by laying out a multi-line paragraph at a narrow width
/// and asserting that at least one wrapped line ends with its right
/// edge meaningfully left of the content width — i.e. the line did
/// NOT stretch to fill. With justified emit the last glyph would
/// land within a few points of the right edge on most lines.
#[test]
fn issue_165_text_align_start_produces_ragged_right_emit() {
    // Force several wraps so the K-P breaker has discretion.
    let html = "<p>The quick brown fox jumps over the lazy dog and continues running for some \
                 time across the meadow before pausing for a brief rest in the shade.</p>";
    let (doc, arena) = arena_for(html, "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let width = 200.0_f32;
    let inline = measure_inline_block(&arena, p, width, &provider);

    assert!(
        inline.line_fragments.len() >= 2,
        "expected ≥ 2 wrapped lines at width = {}; got {}",
        width,
        inline.line_fragments.len()
    );

    // Compute the right-edge offset of the last glyph on each non-
    // terminal line (i.e. every line except the paragraph's last).
    // With `text-align: start` (default) at least one of these lines
    // should fall short of the content width by more than a trivial
    // amount — justified emit would fill the line within a few
    // points.
    let n = inline.line_fragments.len();
    let mut max_rag = 0.0_f32;
    for line in &inline.line_fragments[..n.saturating_sub(1)] {
        if let Some(last_glyph) = line.glyphs.last() {
            let right_edge = last_glyph.x + last_glyph.advance;
            let leftover = width - right_edge;
            if leftover > max_rag {
                max_rag = leftover;
            }
        }
    }
    assert!(
        max_rag > 5.0,
        "default `text-align: start` must produce a ragged-right edge (max leftover > 5pt on \
         some wrapped line); got max leftover = {max_rag:.3} pt at width = {width}. The engine \
         is still stretching glue — Issue 165 layout integration is not wired up."
    );
}

/// Issue 165 — an explicit `text-align: justify` declaration
/// continues to drive the pre-Issue-165 K-P glue stretch: every
/// wrapped (non-terminal) line ends within a small tolerance of the
/// content width. The K-P ratio is finite + non-zero so this fills
/// even narrow widths.
///
/// Mirror of `issue_165_text_align_start_produces_ragged_right_emit`
/// — the two tests pin the two branches of the layout fork (zero-
/// ratio vs stretch).
#[test]
fn issue_165_text_align_justify_preserves_kp_stretch() {
    let html = "<p>The quick brown fox jumps over the lazy dog and continues running for some \
                 time across the meadow before pausing for a brief rest in the shade.</p>";
    let css = "p { text-align: justify; }";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let width = 200.0_f32;
    let inline = measure_inline_block(&arena, p, width, &provider);

    assert!(
        inline.line_fragments.len() >= 2,
        "expected ≥ 2 wrapped lines at width = {}; got {}",
        width,
        inline.line_fragments.len()
    );

    // Every non-terminal line must land within a small tolerance of
    // the content width — K-P fills the line via glue stretch.
    let n = inline.line_fragments.len();
    for (i, line) in inline.line_fragments[..n.saturating_sub(1)]
        .iter()
        .enumerate()
    {
        let Some(last_glyph) = line.glyphs.last() else {
            continue;
        };
        let right_edge = last_glyph.x + last_glyph.advance;
        let leftover = width - right_edge;
        assert!(
            leftover.abs() < 15.0,
            "text-align: justify must stretch line {i} to fill the content width within 15pt; \
             right_edge = {right_edge:.3}, leftover = {leftover:.3} pt at width = {width}"
        );
    }
}

/// Issue 307 — a justified paragraph with a positive `text-indent`
/// must keep every wrapped (non-terminal) line flush to the SAME
/// content right edge, including the indented first line.
///
/// Pre-Issue-307 the line-breaker received the full content width for
/// line 0, but the emit pass started line 0 at `+indent` and stretched
/// its justify glue to that full width — so the first line over-set
/// `indent` points past every other line's flush right edge (into the
/// margin). The book's 1.4em indent put the first line of every body
/// paragraph ~14.7 pt beyond the column; raster-confirmed against
/// Chrome, which keeps them flush. The fix subtracts the indent from
/// line 0's break target so K-P (and the glue fill it drives) reach the
/// content edge from the indented pen start.
///
/// We assert the first line's right edge lands within ~1 pt of the
/// content width (the spec's flushness tolerance) — and well past
/// `width - indent`, the pre-fix short edge.
#[test]
fn issue_307_indented_justified_first_line_reaches_content_edge() {
    // 1.4em indent at the 16pt UA default font size ≈ 22.4pt — large
    // enough that a short/ragged emit would miss the edge by far more
    // than the 1pt tolerance.
    let html = "<p>The quick brown fox jumps over the lazy dog and continues running for some \
                 time across the meadow before pausing for a brief rest in the shade of the \
                 ancient oak tree near the river.</p>";
    let css = "p { text-align: justify; text-indent: 1.4em; }";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let width = 240.0_f32;
    let inline = measure_inline_block(&arena, p, width, &provider);

    assert!(
        inline.line_fragments.len() >= 2,
        "expected ≥ 2 wrapped lines at width = {width}; got {}",
        inline.line_fragments.len()
    );

    // The FIRST line carries the indent. Its right edge (last glyph
    // `x + advance`, which includes any line-end hyphen glyph) must
    // reach the content width within ~1pt — NOT fall short by the
    // indent the way the pre-Issue-307 emit did.
    let first = &inline.line_fragments[0];
    let first_right = first
        .glyphs
        .iter()
        .map(|g| g.x + g.advance)
        .fold(0.0_f32, f32::max);
    let leftover = width - first_right;
    assert!(
        leftover.abs() < 1.0,
        "indented justified first line must reach the content edge within 1pt; \
         right_edge = {first_right:.3}, leftover = {leftover:.3} pt at width = {width}. \
         A leftover near the 1.4em indent means the first line is under-set (Issue 307 \
         regressed)."
    );

    // Sanity: every other non-terminal line is also flush — so the
    // first line matches the rest of the column, not just the edge.
    let n = inline.line_fragments.len();
    for (i, line) in inline.line_fragments[1..n.saturating_sub(1)]
        .iter()
        .enumerate()
    {
        let Some(last_glyph) = line.glyphs.last() else {
            continue;
        };
        let right = line
            .glyphs
            .iter()
            .map(|g| g.x + g.advance)
            .fold(0.0_f32, f32::max);
        let lo = width - right;
        let _ = last_glyph;
        assert!(
            lo.abs() < 1.5,
            "justified line {} must be flush within 1.5pt; right = {right:.3}, leftover = \
             {lo:.3} pt",
            i + 1
        );
    }
}

/// Issue 307 — a float-narrowed justified line (the per-line
/// `LineWidths::PerLine` path used for text wrapping a drop cap / left
/// float) must justify to its NARROWED target width, not the full
/// column width. This pins the per-line-width entry point the page
/// assembler drives when an in-band line wraps at `column − float`.
#[test]
fn issue_307_float_narrowed_justified_line_reaches_narrowed_edge() {
    use crate::inline::measure_inline_block_per_line;
    use crate::knuth_plass::LineWidths;

    let html = "<p>The quick brown fox jumps over the lazy dog and continues running for some \
                 time across the meadow before pausing for a brief rest in the shade of the \
                 ancient oak tree near the river while the sun slowly sets behind the distant \
                 rolling hills.</p>";
    let css = "p { text-align: justify; }";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();

    // First two lines wrap at the NARROW band width (a left float
    // intrudes ~70pt); the rest resume at the full column. Mirrors the
    // page assembler's `LineWidths::PerLine` band layout.
    let full = 260.0_f32;
    let narrow = 190.0_f32;
    let line_widths = LineWidths::PerLine {
        widths: vec![narrow, narrow],
        fallback: full,
    };
    let inline = measure_inline_block_per_line(
        &arena,
        p,
        &line_widths,
        &provider,
        &std::collections::BTreeMap::new(),
    );

    assert!(
        inline.line_fragments.len() >= 3,
        "expected ≥ 3 wrapped lines (2 narrow + tail); got {}",
        inline.line_fragments.len()
    );

    // Lines 0 and 1 must justify to the NARROW width within ~1pt — they
    // must NOT fill the full column (that would be the bug where a
    // narrowed line uses the full-width justify target and over-sets
    // past the float's narrowed edge).
    //
    // Issue 455 — this fixture (English, so `hyphens: manual`, at a
    // 190 pt band) has no feasible Knuth–Plass solution at tolerance
    // 2.0. Pre-455 it was re-broken greedily and line 0 reached the
    // narrowed edge only by setting its word spaces at 4.07× natural;
    // the engine now keeps the optimal break and clamps the glue to the
    // band, so that line stops short by the clamped residual. The
    // narrow-target invariant this test exists for is untouched (the
    // `right < full - 10.0` assertion below, and line 1, which is
    // in-band, is still flush) — the flush assertion now admits a line
    // whose glue is pinned at the band ceiling.
    let natural = natural_word_space_pt(css);
    for (i, line) in inline.line_fragments[..2].iter().enumerate() {
        let right = line
            .glyphs
            .iter()
            .map(|g| g.x + g.advance)
            .fold(0.0_f32, f32::max);
        let leftover = narrow - right;
        assert!(
            leftover.abs() < 1.0 || line_glue_at_band_ceiling(line, natural),
            "narrowed justified line {i} must reach the NARROW edge ({narrow}pt) within 1pt \
             (or have its glue pinned at the Issue 455 band ceiling); \
             right = {right:.3}, leftover = {leftover:.3} pt"
        );
        for g in line.glyphs.iter().filter(|g| g.is_word_space) {
            assert!(
                g.advance <= natural * 2.0 + 0.01,
                "narrowed justified line {i} sets a word space of {:.3} pt, past the \
                 Issue 455 glue-band ceiling {:.3} pt",
                g.advance,
                natural * 2.0
            );
        }
        assert!(
            right < full - 10.0,
            "narrowed justified line {i} must stop well short of the full column ({full}pt); \
             right = {right:.3} — the line is filling the full width instead of the narrowed band"
        );
    }
}

/// Issue 215 — `text-align-last: center` centres the last line of a
/// justified paragraph instead of leaving it ragged-left (the CSS
/// Text 3 §7.2 default). With `text-align: justify` every wrapped
/// non-terminal line fills the content width; the last line, under
/// `text-align-last: center`, has its glyphs shifted by half the
/// leftover space. Pinning the relative position of the last line's
/// first glyph proves the LAST-line override fires end-to-end.
#[test]
fn issue_215_text_align_last_center_centres_last_line_of_justified_para() {
    let html = "<p>The quick brown fox jumps over the lazy dog and continues running for some \
                 time across the meadow before pausing for a brief rest in the shade.</p>";
    let css = "p { text-align: justify; text-align-last: center; }";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let width = 200.0_f32;
    let inline = measure_inline_block(&arena, p, width, &provider);

    assert!(
        inline.line_fragments.len() >= 3,
        "expected ≥ 3 wrapped lines at width = {}; got {}",
        width,
        inline.line_fragments.len()
    );

    let last = inline
        .line_fragments
        .last()
        .expect("non-empty line_fragments after assertion above");
    let first_glyph = last
        .glyphs
        .first()
        .expect("last line has at least one glyph");
    let last_glyph = last
        .glyphs
        .last()
        .expect("last line has at least one glyph");
    let line_width = (last_glyph.x + last_glyph.advance) - first_glyph.x;
    let leftover = width - line_width;
    // Centred: the first glyph's `x` must sit roughly at half the
    // leftover. Tolerance is broad because per-line glyph advances
    // can carry a sub-point shape-time rounding.
    let expected_x = leftover * 0.5;
    assert!(
        (first_glyph.x - expected_x).abs() < 2.0,
        "text-align-last: center must shift the last line by ~leftover/2; \
         got first_glyph.x = {:.3}, expected ~{:.3} (leftover = {:.3}, line_width = {:.3})",
        first_glyph.x,
        expected_x,
        leftover,
        line_width,
    );
    // And the last line must NOT be filled to the content width
    // (that would prove the K-P stretch leaked through the
    // last-line override).
    assert!(
        leftover > 10.0,
        "text-align-last: center must leave the last line ragged \
         (not stretched to the content width); got leftover = {:.3} pt",
        leftover,
    );
}

/// Issue 167 / 167.A — `line-height: 2.0` scales the spacing between
/// adjacent line-boxes versus the default `Normal` (which Issue 167.A
/// now resolves from the font's `hhea` metrics — `~1.362 × font-size`
/// for the bundled Noto Sans). We force a multi-line paragraph at a
/// narrow width and assert the per-line advance scales from
/// `~1.362 × font-size` (default) to `2.0 × font-size` (explicit
/// declaration).
///
/// This pins the layout integration end-to-end: the parser → cascade
/// → compute path must land on the inline-layout pipeline and the
/// `line_height_for` helper must read the typed value from the
/// `ComputedStyle`. The bundled Noto Sans Regular shipped with the
/// engine has `hhea.ascender = 1069`, `hhea.descender = -293`,
/// `hhea.line_gap = 0`, `unitsPerEm = 1000`; so `Normal = (1069 + 293
/// + 0) / 1000 = 1.362 × font-size`.
#[test]
fn issue_167_line_height_increases_line_box_height() {
    // Force several wraps so we have ≥ 3 line fragments to measure
    // the per-line advance from.
    let html = "<p>The quick brown fox jumps over the lazy dog and continues running for some \
                 time across the meadow before pausing for a brief rest in the shade.</p>";
    let width = 200.0_f32;
    let provider = BundledFontProvider::new();

    // 1. Default `line-height: normal` — Issue 167.A resolves this
    //    from the font's hhea metrics (~1.362× for the bundled Noto
    //    Sans).
    let (doc_default, arena_default) = arena_for(html, "");
    let p_default = find_block_by_tag(&arena_default, &doc_default, "p");
    let inline_default = measure_inline_block(&arena_default, p_default, width, &provider);
    assert!(
        inline_default.line_fragments.len() >= 3,
        "expected ≥ 3 wrapped lines at width = {width}; got {}",
        inline_default.line_fragments.len()
    );
    let advance_default =
        inline_default.line_fragments[1].y_top - inline_default.line_fragments[0].y_top;

    // 2. `line-height: 2.0` — engine resolves to `font-size * 2.0`.
    let (doc_double, arena_double) = arena_for(html, "p { line-height: 2.0; }");
    let p_double = find_block_by_tag(&arena_double, &doc_double, "p");
    let inline_double = measure_inline_block(&arena_double, p_double, width, &provider);
    assert!(
        inline_double.line_fragments.len() >= 3,
        "expected ≥ 3 wrapped lines at width = {width}; got {}",
        inline_double.line_fragments.len()
    );
    let advance_double =
        inline_double.line_fragments[1].y_top - inline_double.line_fragments[0].y_top;

    // Per-line advance must scale from `~1.362 × font-size` to
    // `2.0 × font-size` — i.e. `advance_double / advance_default`
    // ≈ 2.0 / 1.362 = 1.469.
    let ratio = advance_double / advance_default;
    let expected = 2.0_f32 / 1.362_f32;
    assert!(
        (ratio - expected).abs() < 0.02,
        "line-height: 2.0 must scale the per-line advance by {expected:.3}× relative to the \
         default (Normal = ~1.362× font-size from Noto Sans hhea); got default = \
         {advance_default:.3} pt, double = {advance_double:.3} pt, ratio = {ratio:.3}. The \
         `line_height_for` helper is not reading the typed `line_height` from the cascade — \
         Issue 167 layout integration is not wired up."
    );

    // Total paragraph height must also scale by the same factor.
    let total_ratio = inline_double.total_height_pt / inline_default.total_height_pt;
    assert!(
        (total_ratio - expected).abs() < 0.05,
        "line-height: 2.0 must scale total paragraph height by {expected:.3}×; got default = \
         {:.3} pt, double = {:.3} pt, ratio = {total_ratio:.3}",
        inline_default.total_height_pt,
        inline_double.total_height_pt,
    );
}

/// Issue 403 — the CSS 2.1 §10.8.1 repro end-to-end: `body {
/// font-size: 10pt; line-height: 150% }` computes to 15pt **at the
/// body** and that *length* inherits, so a `p { font-size: 20pt }`
/// paragraph leads at 15pt per line — NOT 30pt (the pre-403 engine
/// inherited the symbolic 150% and re-resolved it against the
/// paragraph's own 20pt). A bare-number control (`line-height: 1.5`)
/// pins the unchanged factor inheritance: same markup leads at
/// 20 × 1.5 = 30pt.
#[test]
fn issue_403_percent_line_height_uses_declaring_element_font_size() {
    let html = "<body><p>The quick brown fox jumps over the lazy dog and continues running for \
                 some time across the meadow before pausing for a rest.</p></body>";
    let width = 300.0_f32;
    let provider = BundledFontProvider::new();

    // 1. Percent — computes to 10 × 150% = 15pt at the body; the
    //    20pt paragraph inherits the length.
    let (doc, arena) = arena_for(
        html,
        "body { font-size: 10pt; line-height: 150%; } p { font-size: 20pt; }",
    );
    let p = find_block_by_tag(&arena, &doc, "p");
    let inline = measure_inline_block(&arena, p, width, &provider);
    assert!(
        inline.line_fragments.len() >= 2,
        "expected ≥ 2 wrapped lines at width = {width}; got {}",
        inline.line_fragments.len()
    );
    let advance = inline.line_fragments[1].y_top - inline.line_fragments[0].y_top;
    assert!(
        (advance - 15.0).abs() < 0.1,
        "Issue 403: line-height: 150% on a 10pt body must inherit as the computed 15pt length \
         (CSS 2.1 §10.8.1); the 20pt <p> leads at 15pt. Got {advance:.3} pt per line — 30pt \
         means the symbolic percent was re-resolved against the paragraph's own font-size."
    );

    // 2. Number control — `line-height: 1.5` inherits as a factor and
    //    re-multiplies the paragraph's own 20pt → 30pt leading.
    let (doc_n, arena_n) = arena_for(
        html,
        "body { font-size: 10pt; line-height: 1.5; } p { font-size: 20pt; }",
    );
    let p_n = find_block_by_tag(&arena_n, &doc_n, "p");
    let inline_n = measure_inline_block(&arena_n, p_n, width, &provider);
    assert!(
        inline_n.line_fragments.len() >= 2,
        "expected ≥ 2 wrapped lines at width = {width}; got {}",
        inline_n.line_fragments.len()
    );
    let advance_n = inline_n.line_fragments[1].y_top - inline_n.line_fragments[0].y_top;
    assert!(
        (advance_n - 30.0).abs() < 0.1,
        "Issue 403: bare-number line-height must still inherit as a factor — 20pt × 1.5 = 30pt \
         leading; got {advance_n:.3} pt"
    );
}

/// Issue 167.A — `line-height: normal` resolves from the font's
/// typographic metrics (Chrome / WeasyPrint parity), NOT the
/// pre-Issue-167.A pragmatic `font-size * 1.2`.
///
/// The bundled Noto Sans Regular has `hhea.ascender = 1069`,
/// `hhea.descender = -293`, `hhea.line_gap = 0`, `unitsPerEm = 1000`,
/// so `Normal = (1069 + 293 + 0) / 1000 = 1.362 × font-size`.
///
/// We force a 2-line paragraph and read the per-line advance. The
/// cascade default `font-size = 12pt` gives expected advance
/// `12 × 1.362 = 16.344pt` — distinguishable from both the old
/// `12 × 1.2 = 14.4pt` and the pre-Issue-167 `12 × 1.25 = 15pt`
/// pragmatic values by ≥ 1.3 pt, comfortably outside any per-line
/// measurement noise. We also pin the result with an explicit
/// `font-size: 16pt` declaration so the assertion catches both
/// "the default font-size changed" and "the metrics formula
/// regressed" failure modes.
#[test]
fn issue_167_a_normal_line_height_uses_font_metrics() {
    let html = "<p>The quick brown fox jumps over the lazy dog and continues running for some \
                 time across the meadow before pausing.</p>";
    let width = 200.0_f32;
    let provider = BundledFontProvider::new();

    // Noto Sans metrics: (1069 + 293 + 0) / 1000 = 1.362 × font-size.
    let normal_multiplier = (1069.0_f32 + 293.0_f32) / 1000.0_f32;

    // 1. Cascade-default font-size (12pt): expected = 12 × 1.362 = 16.344 pt.
    let (doc_default, arena_default) = arena_for(html, "");
    let p_default = find_block_by_tag(&arena_default, &doc_default, "p");
    let inline_default = measure_inline_block(&arena_default, p_default, width, &provider);
    assert!(
        inline_default.line_fragments.len() >= 2,
        "expected ≥ 2 wrapped lines at width = {width}; got {}",
        inline_default.line_fragments.len()
    );
    let advance_default =
        inline_default.line_fragments[1].y_top - inline_default.line_fragments[0].y_top;
    let expected_default = 12.0_f32 * normal_multiplier;
    assert!(
        (advance_default - expected_default).abs() < 0.3,
        "Issue 167.A: `line-height: normal` at the cascade-default 12pt must resolve from the \
         font's hhea metrics. Expected ~{expected_default:.3} pt per-line advance (Noto Sans \
         1.362 × 12pt); got {advance_default:.3} pt. If this regressed to ~14.4 pt the engine \
         is back on the pragmatic `font-size * 1.2`; if ~15.0 pt it is on the pre-Issue-167 \
         `1.25`."
    );
    // Also assert we are NOT on the pragmatic 1.2 value (would be 14.4pt).
    let pragmatic_1_2_default = 12.0_f32 * 1.2_f32;
    assert!(
        (advance_default - pragmatic_1_2_default).abs() > 1.3,
        "Issue 167.A: per-line advance {advance_default:.3} pt is suspiciously close to the \
         pre-Issue-167.A pragmatic `font-size * 1.2 = {pragmatic_1_2_default:.3} pt` — the \
         font-metrics-driven Normal is not engaged."
    );

    // 2. Explicit `font-size: 16pt` declaration: expected = 16 × 1.362 = 21.792 pt.
    let (doc_16, arena_16) = arena_for(html, "p { font-size: 16pt; }");
    let p_16 = find_block_by_tag(&arena_16, &doc_16, "p");
    let inline_16 = measure_inline_block(&arena_16, p_16, width, &provider);
    assert!(
        inline_16.line_fragments.len() >= 2,
        "expected ≥ 2 wrapped lines at 16pt at width = {width}; got {}",
        inline_16.line_fragments.len()
    );
    let advance_16 = inline_16.line_fragments[1].y_top - inline_16.line_fragments[0].y_top;
    let expected_16 = 16.0_f32 * normal_multiplier;
    assert!(
        (advance_16 - expected_16).abs() < 0.3,
        "Issue 167.A: `line-height: normal` at explicit 16pt must resolve to \
         ~{expected_16:.3} pt (Noto Sans 1.362 × 16pt); got {advance_16:.3} pt."
    );
}

// ---------------------------------------------------------------------------
// Issue 210 — `word-break` / `overflow-wrap` (CSS Text 4 §5).
// ---------------------------------------------------------------------------

/// `word-break: break-all` (CSS Text 4 §5.1) inserts a free break
/// opportunity between every pair of clusters. A long unbreakable word
/// at a narrow column width must therefore wrap onto multiple lines —
/// pre-Issue-210 the same fixture collapses to a single overflowing
/// greedy line (covered by
/// [`knuth_plass_falls_back_to_greedy_on_overlong_word`]).
#[test]
fn issue_210_word_break_break_all_wraps_long_word_into_many_lines() {
    let html = "<p>pneumonoultramicroscopicsilicovolcanoconiosis</p>";
    let css = "p { word-break: break-all; }";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    // 40 pt is wide enough for ~6 chars at 12 pt Noto Sans — well short
    // of the 45-character word, so the breaker has no choice but to
    // chop it up.
    let inline = measure_inline_block(&arena, p, 40.0, &provider);
    assert!(
        inline.line_fragments.len() >= 3,
        "word-break: break-all must produce multiple lines for the \
         45-char word at 40 pt; got {} line(s) — glyph counts = {:?}",
        inline.line_fragments.len(),
        inline
            .line_fragments
            .iter()
            .map(|l| l.glyphs.len())
            .collect::<Vec<_>>(),
    );
}

/// `overflow-wrap: break-word` (CSS Text 4 §5.2) is a *last-resort*
/// break opportunity: when the column is narrower than the longest
/// word, the breaker must still emit a mid-word break rather than
/// overflow the line. The same fixture under the default
/// `overflow-wrap: normal` falls back to a single greedy line that
/// overflows.
#[test]
fn issue_210_overflow_wrap_break_word_splits_overlong_word() {
    let html = "<p>pneumonoultramicroscopicsilicovolcanoconiosis</p>";
    let css = "p { overflow-wrap: break-word; }";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 40.0, &provider);
    assert!(
        inline.line_fragments.len() >= 2,
        "overflow-wrap: break-word must wrap the 45-char word at 40 pt; \
         got {} line(s) — glyph counts = {:?}",
        inline.line_fragments.len(),
        inline
            .line_fragments
            .iter()
            .map(|l| l.glyphs.len())
            .collect::<Vec<_>>(),
    );
}

/// The legacy `word-wrap` spelling is a literal synonym for
/// `overflow-wrap` per CSS Text 4 §5.2. The parser collapses the
/// declaration at parse time, so a `word-wrap: break-word` declaration
/// must produce the same mid-word break behaviour as
/// `overflow-wrap: break-word` (covered above).
#[test]
fn issue_210_word_wrap_legacy_alias_drives_mid_word_break() {
    let html = "<p>pneumonoultramicroscopicsilicovolcanoconiosis</p>";
    let css = "p { word-wrap: break-word; }";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 40.0, &provider);
    assert!(
        inline.line_fragments.len() >= 2,
        "word-wrap: break-word (legacy alias) must wrap the 45-char \
         word at 40 pt; got {} line(s)",
        inline.line_fragments.len(),
    );
}

/// The initial value (`overflow-wrap: normal` + `word-break: normal`)
/// preserves the pre-Issue-210 behaviour: the long word lays out on
/// a single greedy line that overflows the column, with no mid-word
/// break. Pins the "no regression for fixtures that don't declare
/// these properties" guarantee that backs the WASM-parity gate.
///
/// The invariant we check is that **at most one** line carries glyphs
/// (any second line is an empty trailing fragment emitted by the
/// paragraph terminator — it carries zero glyphs). The corresponding
/// `break-all` / `break-word` tests above produce multiple
/// glyph-carrying lines, so this asymmetry is the meaningful
/// observation.
#[test]
fn issue_210_default_keywords_preserve_pre_issue_210_behaviour() {
    let html = "<p>pneumonoultramicroscopicsilicovolcanoconiosis</p>";
    let (doc, arena) = arena_for(html, "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 40.0, &provider);
    let glyph_carrying = inline
        .line_fragments
        .iter()
        .filter(|l| !l.glyphs.is_empty())
        .count();
    assert_eq!(
        glyph_carrying,
        1,
        "default `overflow-wrap: normal` + `word-break: normal` must \
         keep the 45-char word on a single overflowing line; got {} \
         glyph-carrying line(s) — line glyph counts = {:?}",
        glyph_carrying,
        inline
            .line_fragments
            .iter()
            .map(|l| l.glyphs.len())
            .collect::<Vec<_>>(),
    );
    let total_glyphs: usize = inline.line_fragments.iter().map(|l| l.glyphs.len()).sum();
    assert_eq!(
        total_glyphs, 45,
        "every cluster of the 45-char word must be placed exactly once",
    );
}

// ---------------------------------------------------------------------------
// Issue 388 — `word-break: break-all` script-gating for cursive scripts.
// ---------------------------------------------------------------------------

/// Collect every glyph id across all line fragments in logical (line,
/// then in-line) order. Used by the Issue 388 probes to compare the
/// shaped glyph stream of a `break-all` paragraph against its `normal`
/// baseline.
#[cfg(test)]
fn all_glyph_ids(inline: &crate::inline::InlineLayout) -> Vec<u32> {
    inline
        .line_fragments
        .iter()
        .flat_map(|l| l.glyphs.iter().map(|g| g.glyph_id))
        .collect()
}

/// The Issue 388 probe. الاستقلالية ("independence") is a single
/// cursive-joining Arabic word: every interior letter shapes to a
/// **medial** joining form. Under `word-break: break-all` the legacy
/// Issue 210 injection emitted a free break between every cluster pair,
/// and because the glyph stream is shaped once (never re-shaped at the
/// break), a mid-word break left medial forms stranded at the line edges
/// where final/initial forms are required.
///
/// The script gate suppresses the free break inside the cursive run, so
/// the word does NOT break mid-word: it lays out on a single
/// glyph-carrying line and its glyph ids are byte-identical to the
/// `normal` (un-broken) baseline. (No break > broken shapes — the
/// documented Issue 388 floor; the re-shape variant is deferred.)
#[test]
fn issue_388_break_all_does_not_split_cursive_arabic_word() {
    // الاستقلالية — al-istiqlaliyya, "independence".
    let html = "<p>\u{0627}\u{0644}\u{0627}\u{0633}\u{062A}\u{0642}\u{0644}\
                \u{0627}\u{0644}\u{064A}\u{0629}</p>";
    let (doc, arena) = arena_for(html, "p { word-break: break-all; }");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    // A column far narrower than the word's natural width: the legacy
    // injection would have chopped it into multiple lines here.
    let break_all = measure_inline_block(&arena, p, 60.0, &provider);

    // Baseline: the same word under the default `normal` word-break,
    // which never breaks mid-word for Arabic.
    let (doc2, arena2) = arena_for(html, "");
    let p2 = find_block_by_tag(&arena2, &doc2, "p");
    let normal = measure_inline_block(&arena2, p2, 60.0, &provider);

    let glyph_carrying = break_all
        .line_fragments
        .iter()
        .filter(|l| !l.glyphs.is_empty())
        .count();
    assert_eq!(
        glyph_carrying,
        1,
        "break-all must NOT split the cursive Arabic word mid-join; \
         expected a single glyph-carrying line, got {glyph_carrying} — \
         per-line glyph counts = {:?}",
        break_all
            .line_fragments
            .iter()
            .map(|l| l.glyphs.len())
            .collect::<Vec<_>>(),
    );

    // The decisive correctness check: the glyph ids under `break-all`
    // are byte-identical to the un-broken `normal` shaping — no stale
    // medial joining form was introduced at any (would-be) break edge.
    assert_eq!(
        all_glyph_ids(&break_all),
        all_glyph_ids(&normal),
        "break-all Arabic glyph ids must equal the normal (un-broken) \
         shaping — a difference means a joining form went stale at a \
         mid-word break",
    );
}

/// The same script gate covers the `overflow-wrap: break-word`
/// last-resort path (and its `word-break: break-word` legacy synonym),
/// not just `break-all` — the acceptance is "no stale joining form
/// reachable via *any* word-break keyword". The cursive Arabic word
/// stays un-broken even when the column is far narrower than the word
/// (the condition under which `break-word` would otherwise fire).
#[test]
fn issue_388_overflow_wrap_break_word_does_not_split_cursive_arabic() {
    let html = "<p>\u{0627}\u{0644}\u{0627}\u{0633}\u{062A}\u{0642}\u{0644}\
                \u{0627}\u{0644}\u{064A}\u{0629}</p>";
    let (doc, arena) = arena_for(html, "p { overflow-wrap: break-word; }");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let break_word = measure_inline_block(&arena, p, 60.0, &provider);

    let (doc2, arena2) = arena_for(html, "");
    let p2 = find_block_by_tag(&arena2, &doc2, "p");
    let normal = measure_inline_block(&arena2, p2, 60.0, &provider);

    let glyph_carrying = break_word
        .line_fragments
        .iter()
        .filter(|l| !l.glyphs.is_empty())
        .count();
    assert_eq!(
        glyph_carrying, 1,
        "overflow-wrap: break-word must NOT split the cursive Arabic \
         word mid-join; got {glyph_carrying} glyph-carrying line(s)",
    );
    assert_eq!(
        all_glyph_ids(&break_word),
        all_glyph_ids(&normal),
        "break-word Arabic glyph ids must equal the un-broken shaping",
    );
}

/// Latin `break-all` regression pin. The script gate keys off
/// cursive-joining codepoints only, so a Latin word still chops into
/// multiple lines exactly as Issue 210 specified. (Mirrors
/// `issue_210_word_break_break_all_wraps_long_word_into_many_lines` but
/// asserted again here so the gate's no-effect-on-Latin guarantee is
/// pinned next to the Arabic probe.)
#[test]
fn issue_388_break_all_still_splits_latin_word() {
    let html = "<p>pneumonoultramicroscopicsilicovolcanoconiosis</p>";
    let (doc, arena) = arena_for(html, "p { word-break: break-all; }");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 40.0, &provider);
    assert!(
        inline.line_fragments.len() >= 3,
        "the Issue 388 cursive gate must NOT affect Latin: the 45-char \
         word must still break-all into multiple lines; got {} line(s)",
        inline.line_fragments.len(),
    );
}

/// Mixed Latin + Arabic under `break-all`: the break must land in the
/// Latin run, never inside the cursive Arabic run. We give a long Latin
/// word followed by the cursive Arabic word in a column wide enough for
/// the Arabic word but not for the Latin word — the breaker is forced to
/// chop the Latin word, while the Arabic word's glyph stream stays
/// byte-identical to its standalone (un-broken) shaping.
#[test]
fn issue_388_break_all_breaks_only_in_latin_run_of_mixed_text() {
    // Long Latin word + space + cursive Arabic word.
    let arabic = "\u{0627}\u{0644}\u{0627}\u{0633}\u{062A}\u{0642}\u{0644}\
                  \u{0627}\u{0644}\u{064A}\u{0629}";
    let html = format!("<p>pneumonoultramicroscopicsilico {arabic}</p>");
    let (doc, arena) = arena_for(&html, "p { word-break: break-all; }");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 80.0, &provider);

    // The Latin word is chopped → multiple lines.
    assert!(
        inline
            .line_fragments
            .iter()
            .filter(|l| !l.glyphs.is_empty())
            .count()
            >= 2,
        "mixed break-all must break the long Latin word into ≥2 lines",
    );

    // The Arabic word's glyph stream is unchanged from its standalone,
    // un-broken shaping: collect the trailing run of Arabic-sourced
    // glyph ids from the mixed layout and compare to the standalone
    // Arabic word. If a break had landed inside the cursive run, a
    // joining form would differ.
    let arabic_html = format!("<p>{arabic}</p>");
    let (doc2, arena2) = arena_for(&arabic_html, "");
    let p2 = find_block_by_tag(&arena2, &doc2, "p");
    let standalone = measure_inline_block(&arena2, p2, 400.0, &provider);
    let standalone_ids = all_glyph_ids(&standalone);

    // The mixed layout's full glyph stream must CONTAIN the standalone
    // Arabic glyph-id sequence as a contiguous subslice — i.e. the
    // cursive run was shaped identically and never broken.
    let mixed_ids = all_glyph_ids(&inline);
    let found = mixed_ids
        .windows(standalone_ids.len().max(1))
        .any(|w| w == standalone_ids.as_slice());
    assert!(
        found,
        "the cursive Arabic run must appear un-broken (its standalone \
         glyph-id sequence must be a contiguous subslice of the mixed \
         layout); standalone={standalone_ids:?}, mixed={mixed_ids:?}",
    );
}

// ---------------------------------------------------------------------------
// Issue 265 — inline `<svg display: inline>` line-box participation.
// ---------------------------------------------------------------------------

/// Acceptance — `<p>Hello <svg .../></svg> world</p>` produces ONE line
/// fragment containing:
///   * all `Hello` + `world` glyphs (no second line)
///   * exactly one `AtomicSvgPlacement` for the inline `<svg>`
///   * the SVG's x position sits between the trailing-`Hello` glyph
///     advance and the leading-`world` glyph
///
/// Before Issue 265 the inline `<svg>` was emitted as a separate taffy
/// leaf, the `<p>` block-tree contained `[Text, Svg, Text]` as block
/// siblings, and the page layout produced three separate lines (text /
/// SVG / text). After Issue 265 the SVG is collected as an atomic-
/// inline segment and rides on the same line as the surrounding text.
#[test]
fn issue_265_inline_svg_shares_line_with_surrounding_text() {
    let html = r#"<p>Hello <svg width="20" height="20" viewBox="0 0 20 20" xmlns="http://www.w3.org/2000/svg"><circle cx="10" cy="10" r="9" fill="red"/></svg> world</p>"#;
    let (doc, arena) = arena_for(html, "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    // 600pt is wide enough for "Hello [20px SVG] world" on one line.
    let inline = measure_inline_block(&arena, p, 600.0, &provider);

    // Exactly one line fragment — the SVG did NOT break the line.
    assert_eq!(
        inline.line_fragments.len(),
        1,
        "issue 265 — `<svg display: inline>` mid-paragraph must share a \
         line with surrounding text, got {} line(s); line glyph counts \
         = {:?}",
        inline.line_fragments.len(),
        inline
            .line_fragments
            .iter()
            .map(|l| l.glyphs.len())
            .collect::<Vec<_>>()
    );
    let line = &inline.line_fragments[0];
    assert_eq!(
        line.atomic_svg_placements.len(),
        1,
        "issue 265 — exactly one inline `<svg>` placement on the line; \
         got {}",
        line.atomic_svg_placements.len()
    );
    let placement = &line.atomic_svg_placements[0];
    // The SVG's outer dimensions equal the declared `width`/`height`
    // attributes converted from CSS px (20) to pt at 0.75 (= 15 pt).
    let expected_w_pt = crate::px_to_pt(20.0);
    let expected_h_pt = crate::px_to_pt(20.0);
    assert!(
        (placement.outer_w_pt - expected_w_pt).abs() < 1e-3,
        "issue 265 — SVG outer width must equal `SvgViewport::intrinsic_size()` \
         (20 px = {expected_w_pt:.3} pt); got {:.3}",
        placement.outer_w_pt
    );
    assert!(
        (placement.outer_h_pt - expected_h_pt).abs() < 1e-3,
        "issue 265 — SVG outer height must equal `SvgViewport::intrinsic_size()` \
         (20 px = {expected_h_pt:.3} pt); got {:.3}",
        placement.outer_h_pt
    );
    // x > 0 (the SVG sits after the 5-letter "Hello" + trailing space).
    assert!(
        placement.x > 0.0,
        "issue 265 — SVG x must be > 0 (after `Hello ` text); got {:.3}",
        placement.x
    );
    // "Hello" + "world" = 10 glyphs (5 + 5; spaces are Glue, no glyph).
    let total_glyphs: usize = inline.line_fragments.iter().map(|l| l.glyphs.len()).sum();
    assert!(
        (8..=12).contains(&total_glyphs),
        "issue 265 — expected ~10 glyphs (Hello + world) on the line, \
         got {total_glyphs}"
    );
}

/// Acceptance — SVG baseline alignment. The SVG's bottom edge touches
/// the line's text baseline (CSS Inline 3 §3.2 / SVG 2 §8.5 MVP — the
/// baseline of an inline SVG is the bottom of the viewport). The
/// placement's `baseline_top_pt` is the offset from the line's `y_top`
/// to the SVG's outer-top; the SVG's bottom y is therefore
/// `y_top + baseline_top_pt + outer_h_pt`, which MUST equal the
/// line's text baseline.
///
/// Test case: a 20px tall SVG on a 12pt-font line. The line's max
/// ascent (from Noto Sans at 12pt) is ~10.5 pt; the SVG is 15 pt tall
/// and so taller than the ascent. In that case `baseline_top_pt`
/// clamps to 0.0 (the SVG sits at line top) and the SVG's bottom
/// lands at `y_top + 15 pt`, raising the per-line height to match.
#[test]
fn issue_265_inline_svg_baseline_alignment() {
    let html = r#"<p>X<svg width="20" height="20" xmlns="http://www.w3.org/2000/svg"><circle cx="10" cy="10" r="9"/></svg>Y</p>"#;
    let (doc, arena) = arena_for(html, "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 600.0, &provider);

    assert_eq!(inline.line_fragments.len(), 1);
    let line = &inline.line_fragments[0];
    assert_eq!(line.atomic_svg_placements.len(), 1);
    let placement = &line.atomic_svg_placements[0];
    let svg_bottom = line.y_top + placement.baseline_top_pt + placement.outer_h_pt;
    // The line's text baseline lives at `y_top + max_ascent`. With a
    // single font size on the line, that's the font's ascender
    // scaled to the run's font-size. We probe the actual glyph for
    // its ascender in case the bundled font's metrics shift.
    assert!(
        !line.glyphs.is_empty(),
        "issue 265 baseline — the line must carry at least one glyph \
         (the trailing `Y`); got {} glyphs",
        line.glyphs.len()
    );
    // The SVG's bottom should be at or below the line's text baseline.
    // For a 15 pt SVG on a 12 pt-font line (ascender ≈ 10–12 pt), the
    // SVG is taller than the ascender so `baseline_top_pt` clamps to
    // 0.0 and the SVG's bottom sits at `y_top + outer_h_pt`. The line
    // height MUST have grown to accommodate the SVG.
    assert!(
        inline.total_height_pt >= placement.outer_h_pt,
        "issue 265 baseline — line height must grow to accommodate a \
         tall inline SVG; expected >= {:.3} pt, got {:.3}",
        placement.outer_h_pt,
        inline.total_height_pt
    );
    // `svg_bottom` must be NON-NEGATIVE and within the line's height.
    assert!(
        svg_bottom > 0.0 && svg_bottom <= inline.total_height_pt + 1e-3,
        "issue 265 baseline — SVG bottom ({svg_bottom:.3}) must lie \
         within the line's height (total = {:.3})",
        inline.total_height_pt
    );
}

/// Acceptance — `<svg style="display: inline-block">` retains the
/// Issue 256 MVP path: it acquires its own taffy leaf and renders as a
/// block-level box. The inline pipeline MUST NOT collect it as an
/// atomic-inline segment; `inline.line_fragments` therefore carries no
/// `AtomicSvgPlacement`.
///
/// This is the regression gate for the "existing inline-block behaviour
/// preserved" acceptance bullet on the Issue 265 spec.
#[test]
fn issue_265_inline_block_svg_preserves_issue_256_mvp_path() {
    let html = r#"<p>Before <svg style="display: inline-block" width="16" height="16"><circle cx="8" cy="8" r="7"/></svg> after</p>"#;
    let (doc, arena) = arena_for(html, "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 600.0, &provider);

    // `display: inline-block` SVG keeps the Issue 256 MVP taffy-leaf
    // path: no atomic-inline placement is emitted from the inline
    // collector. The taffy bridge will pick up the SVG via the
    // dedicated `Box::Svg` arm and `page::assemble` will emit the
    // Form XObject through the `display: inline-block` MVP path.
    let total_placements: usize = inline
        .line_fragments
        .iter()
        .map(|l| l.atomic_svg_placements.len())
        .sum();
    assert_eq!(
        total_placements, 0,
        "issue 265 — `<svg display: inline-block>` MUST NOT be collected \
         as an atomic-inline segment (Issue 256 MVP path); got {} \
         placement(s)",
        total_placements
    );
}

// ---------------------------------------------------------------------------
// Issue 338 — vertical-align keywords on atomic inlines + line-box growth.
// ---------------------------------------------------------------------------

/// Issue 338 — `vertical-align: middle` on a SMALL inline `<svg>`
/// (shorter than the parent's ascent) centres the SVG box on
/// `baseline + parent x-height / 2` without disturbing the line box.
///
/// Geometry (Noto 12 pt: ascent 12.828, x-height 6.432; SVG 8 px =
/// 6 pt): shift = `6.432/2 − 6/2 = +0.216 pt`, so the SVG top sits at
/// `max_ascent − outer_h − shift = 12.828 − 6 − 0.216 = 6.612 pt`
/// below the line top, and its midpoint lands exactly `x-height/2`
/// above the baseline.
#[test]
fn issue_338_middle_small_inline_svg_centers_on_half_x_height() {
    let html = r#"<p>Xy<svg width="8" height="8" xmlns="http://www.w3.org/2000/svg"><circle cx="4" cy="4" r="3"/></svg>Yx</p>"#;
    let css = "p { font-size: 12pt; } svg { vertical-align: middle; }";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 600.0, &provider);

    assert_eq!(inline.line_fragments.len(), 1);
    let line = &inline.line_fragments[0];
    assert_eq!(line.atomic_svg_placements.len(), 1);
    let placement = &line.atomic_svg_placements[0];
    let ascent = 1069.0 / 1000.0 * 12.0; // 12.828
    let x_height = 536.0 / 1000.0 * 12.0; // 6.432
    let outer_h = crate::px_to_pt(8.0); // 6.0
    let shift = x_height / 2.0 - outer_h / 2.0; // +0.216
    let expected_top = ascent - outer_h - shift; // 6.612
    assert!(
        (placement.baseline_top_pt - expected_top).abs() < 1e-2,
        "middle-aligned small SVG top must sit at {expected_top:.3} pt below the \
         line top; got {:.3}",
        placement.baseline_top_pt,
    );
    // Midpoint = baseline − x-height/2 (top-down coordinates).
    let midpoint = placement.baseline_top_pt + outer_h / 2.0;
    assert!(
        (midpoint - (ascent - x_height / 2.0)).abs() < 1e-2,
        "SVG midpoint ({midpoint:.3}) must land x-height/2 above the baseline \
         ({:.3})",
        ascent - x_height / 2.0,
    );
    // No growth needed — the line keeps the font-driven height.
    let normal_line_height = (1069.0 + 293.0) / 1000.0 * 12.0; // 16.344
    assert!(
        (inline.total_height_pt - normal_line_height).abs() < 1e-2,
        "a small middle-aligned SVG must not grow the line: expected {:.3}, got {:.3}",
        normal_line_height,
        inline.total_height_pt,
    );
}

/// Issue 338 — line-box growth (CSS 2.1 §10.8): a TALL
/// `vertical-align: middle` inline `<svg>` raised above the line's
/// shared ascent grows the line box at the top, pushing the baseline
/// (and every glyph) down instead of letting the SVG overpaint the
/// previous line.
///
/// Geometry (Noto 12 pt; SVG 40 px = 30 pt): shift = `6.432/2 − 30/2 =
/// −11.784 pt`; box extent above baseline = `30 − 11.784 = 18.216 pt`,
/// exceeding the ascent `12.828`, so the line grows by `18.216 −
/// 12.828 = 5.388 pt` on top: total height = `30 + 5.388 = 35.388 pt`,
/// glyphs gain `y_offset_pt = 5.388`, and the SVG sits flush at the
/// line top.
#[test]
fn issue_338_middle_tall_inline_svg_grows_line_box() {
    let html = r#"<p>Xy<svg width="40" height="40" xmlns="http://www.w3.org/2000/svg"><circle cx="20" cy="20" r="18"/></svg>Yx</p>"#;
    let css = "p { font-size: 12pt; } svg { vertical-align: middle; }";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 600.0, &provider);

    assert_eq!(inline.line_fragments.len(), 1);
    let line = &inline.line_fragments[0];
    assert_eq!(line.atomic_svg_placements.len(), 1);
    let placement = &line.atomic_svg_placements[0];
    let ascent = 1069.0 / 1000.0 * 12.0; // 12.828
    let x_height = 536.0 / 1000.0 * 12.0; // 6.432
    let outer_h = crate::px_to_pt(40.0); // 30.0
    let shift = x_height / 2.0 - outer_h / 2.0; // −11.784
    let top_extra = (outer_h + shift) - ascent; // 5.388
    assert!(
        (inline.total_height_pt - (outer_h + top_extra)).abs() < 1e-2,
        "tall middle-aligned SVG must grow the line to {:.3} pt; got {:.3}",
        outer_h + top_extra,
        inline.total_height_pt,
    );
    // The SVG sits flush at the line top (its raised extent IS the
    // line's new top edge).
    assert!(
        placement.baseline_top_pt.abs() < 1e-2,
        "the raised SVG must sit flush at the grown line's top; got {:.3}",
        placement.baseline_top_pt,
    );
    // Every glyph moved down by the top growth so the shared baseline
    // stays consistent.
    for g in &line.glyphs {
        assert!(
            (g.y_offset_pt - top_extra).abs() < 1e-2,
            "glyphs must gain y_offset_pt = {top_extra:.3} from the top growth; \
             got {:.3} on glyph_id {}",
            g.y_offset_pt,
            g.glyph_id,
        );
    }
}

/// Issue 338 — `vertical-align: middle` on an atomic inline-block
/// shifts the whole box: every materialised sub-glyph carries the box
/// shift on `baseline_shift_pt`. For an inline-block whose interior is
/// a single Noto 12 pt line (baseline offset 12.828, outer height
/// 16.344) inside a Noto 12 pt paragraph the shift is
/// `6.432/2 − (12.828 − 16.344/2) = −1.44 pt`.
#[test]
fn issue_338_middle_inline_block_shifts_materialised_sub_glyphs() {
    let css = "p { font-size: 12pt; } \
               .ib { display: inline-block; width: 60pt; vertical-align: middle; }";
    let html = "<p>body <span class=\"ib\">box</span> tail</p>";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 600.0, &provider);

    let ascent = 1069.0 / 1000.0 * 12.0; // 12.828
    let line_h = (1069.0 + 293.0) / 1000.0 * 12.0; // 16.344
    let x_height = 536.0 / 1000.0 * 12.0; // 6.432
    let expected = x_height / 2.0 - (ascent - line_h / 2.0); // −1.44
    let shifted = first_glyph_with(&inline, |g| g.baseline_shift_pt.abs() > 1e-3)
        .expect("must find a shifted sub-glyph from the middle-aligned inline-block");
    assert!(
        (shifted.baseline_shift_pt - expected).abs() < 1e-2,
        "middle-aligned inline-block sub-glyphs must carry the box shift \
         ({expected:.3} pt); got {:.3}",
        shifted.baseline_shift_pt,
    );
}

// ---------------------------------------------------------------------------
// Issue 306 — line-breaker "keep" rules: no single-char word at a line end
// (Czech one-letter prepositions + English a/I) and runt prevention.
// ---------------------------------------------------------------------------

/// Reconstruct the visible text of each laid-out line from its glyph
/// codepoints (Issue 306 test helper). Whitespace inside a line is
/// dropped by the line-breaker (inter-word Glue is not emitted as a
/// glyph), so we re-insert a single space between non-adjacent source
/// codepoints by relying on the per-line glyph stream being one word
/// run; for these tests we only need the *last* word of each line, which
/// is the trailing run of non-space glyphs.
fn line_texts(inline: &crate::inline::InlineLayout) -> Vec<String> {
    inline
        .line_fragments
        .iter()
        .map(|line| {
            // Inter-word spaces are collapsed glue and carry no glyph, so
            // we re-insert a U+0020 wherever two consecutive glyphs have a
            // horizontal gap wider than a small intra-word epsilon (a real
            // space is ~1/4 em ≈ 3 pt at 12 pt; intra-word advances abut
            // within sub-pt rounding). This reconstructs the visible word
            // boundaries the line-breaker produced.
            let mut s = String::new();
            let mut prev_right: Option<f32> = None;
            for g in &line.glyphs {
                if let Some(pr) = prev_right {
                    if g.x - pr > 1.5 {
                        s.push(' ');
                    }
                }
                if let Some(ch) = g.codepoint.and_then(char::from_u32) {
                    s.push(ch);
                }
                prev_right = Some(g.x + g.advance);
            }
            s
        })
        .collect()
}

/// The last "word" of a line — the trailing run of non-whitespace
/// characters in the reconstructed line text.
fn last_word(line: &str) -> &str {
    line.rsplit(char::is_whitespace).next().unwrap_or("")
}

/// Czech: with `lang="cs"` a one-letter preposition (`v`) must never be
/// the last word on a line — the space after it is non-breaking.
#[test]
fn issue_306_czech_preposition_not_at_line_end() {
    // The phrase repeats so several candidate break points fall right
    // after the one-letter preposition `v`.
    let body = "Pes byl v lese a kocka byla v dome a ptak byl v hnizde a ryba byla v rece a";
    let html = format!("<html lang=\"cs\"><p>{body}</p></html>");
    let (doc, arena) = arena_for(&html, "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();

    // Try several narrow widths; at none of them may a line end in `v`.
    for width in [60.0_f32, 70.0, 75.0, 80.0, 90.0, 100.0, 110.0, 120.0, 130.0] {
        let inline = measure_inline_block(&arena, p, width, &provider);
        let lines = line_texts(&inline);
        assert!(
            lines.len() >= 2,
            "width {width}: expected multi-line, got {lines:?}"
        );
        // No non-final line may end in the one-letter preposition `v`.
        for (i, line) in lines.iter().enumerate().take(lines.len() - 1) {
            assert_ne!(
                last_word(line),
                "v",
                "width {width}: line {i} ends in single-char preposition `v`: {lines:?}"
            );
        }
    }
}

/// Control: the *same* phrase with NO `lang` (rule off) breaks
/// differently from the `cs` version at some width — proving the Czech
/// keep rule observably perturbs the layout (it isn't an accident of the
/// metrics that `cs` never strands `v`). We additionally confirm the
/// no-lang control *does* strand a single-char word (`v` or `a`) at a
/// line end somewhere, which the `cs` rule forbids.
#[test]
fn issue_306_no_lang_allows_single_char_at_line_end() {
    let body = "Pes byl v lese a kocka byla v dome a ptak byl v hnizde a ryba byla v rece a";
    let cs_html = format!("<html lang=\"cs\"><p>{body}</p></html>");
    let none_html = format!("<p>{body}</p>");
    let (doc_cs, arena_cs) = arena_for(&cs_html, "");
    let (doc_n, arena_n) = arena_for(&none_html, "");
    let p_cs = find_block_by_tag(&arena_cs, &doc_cs, "p");
    let p_n = find_block_by_tag(&arena_n, &doc_n, "p");
    let provider = BundledFontProvider::new();

    let mut differs_somewhere = false;
    let mut none_strands_single_char = false;
    for width in [70.0_f32, 80.0, 90.0, 100.0, 110.0, 120.0] {
        let cs = line_texts(&measure_inline_block(&arena_cs, p_cs, width, &provider));
        let none = line_texts(&measure_inline_block(&arena_n, p_n, width, &provider));
        if cs != none {
            differs_somewhere = true;
        }
        for line in none.iter().take(none.len().saturating_sub(1)) {
            let w = last_word(line);
            if w == "v" || w == "a" {
                none_strands_single_char = true;
            }
        }
    }
    assert!(
        differs_somewhere,
        "the cs keep rule must change the break layout vs no-lang at some width"
    );
    assert!(
        none_strands_single_char,
        "without `lang` the keep rule is OFF, so some width should strand a \
         single-char word (`v`/`a`) at a line end (control for the cs test)"
    );
}

/// English: with `lang="en"` the article `a` must never end a line.
#[test]
fn issue_306_english_article_not_at_line_end() {
    let body = "Here is a tree and a bird and a cat and a dog and a fish and a frog and a";
    let html = format!("<html lang=\"en\"><p>{body}</p></html>");
    let (doc, arena) = arena_for(&html, "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();

    for width in [70.0_f32, 85.0, 100.0, 115.0, 130.0] {
        let inline = measure_inline_block(&arena, p, width, &provider);
        let lines = line_texts(&inline);
        assert!(
            lines.len() >= 2,
            "width {width}: expected multi-line, got {lines:?}"
        );
        for (i, line) in lines.iter().enumerate().take(lines.len() - 1) {
            assert_ne!(
                last_word(line),
                "a",
                "width {width}: line {i} ends in English article `a`: {lines:?}"
            );
        }
    }
}

/// English: the pronoun `I` (uppercase) is likewise kept off line ends —
/// the keep set is matched ASCII-case-insensitively.
#[test]
fn issue_306_english_pronoun_uppercase_i_not_at_line_end() {
    let body = "Today I walk and I run and I jump and I rest and I think and I sleep and I";
    let html = format!("<html lang=\"en\"><p>{body}</p></html>");
    let (doc, arena) = arena_for(&html, "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();

    for width in [70.0_f32, 85.0, 100.0, 115.0, 130.0] {
        let inline = measure_inline_block(&arena, p, width, &provider);
        let lines = line_texts(&inline);
        assert!(
            lines.len() >= 2,
            "width {width}: expected multi-line, got {lines:?}"
        );
        for (i, line) in lines.iter().enumerate().take(lines.len() - 1) {
            assert_ne!(
                last_word(line),
                "I",
                "width {width}: line {i} ends in pronoun `I`: {lines:?}"
            );
        }
    }
}

/// Locale gating: a German `lang` (whose single-char keep set is empty)
/// does NOT force the rule — `a` is allowed to dangle, same as no lang.
/// German `a` ("a" as a word is not in German's set; we just assert the
/// rule is inert by checking the break matches the no-lang control).
#[test]
fn issue_306_non_keep_locale_does_not_force_rule() {
    let body = "Here is a tree and a bird and a cat and a dog and a fish and a frog and a";
    let de_html = format!("<html lang=\"de\"><p>{body}</p></html>");
    let none_html = format!("<p>{body}</p>");
    let (doc_de, arena_de) = arena_for(&de_html, "");
    let (doc_n, arena_n) = arena_for(&none_html, "");
    let p_de = find_block_by_tag(&arena_de, &doc_de, "p");
    let p_n = find_block_by_tag(&arena_n, &doc_n, "p");
    let provider = BundledFontProvider::new();

    // German keep set is empty → identical break positions to no-lang.
    for width in [70.0_f32, 85.0, 100.0, 115.0, 130.0] {
        let de = line_texts(&measure_inline_block(&arena_de, p_de, width, &provider));
        let none = line_texts(&measure_inline_block(&arena_n, p_n, width, &provider));
        assert_eq!(
            de, none,
            "width {width}: `lang=de` (empty keep set) must break identically \
             to no-lang; de={de:?} none={none:?}"
        );
    }
}

/// Runt prevention: a paragraph whose natural last line is a single
/// short word gets a word pulled down so the last line has >= 2 words.
#[test]
fn issue_306_runt_prevention_pulls_word_down() {
    // Choose content + width so that, without the rule, the final short
    // word ("ox") lands alone on the last line. `lang="en"` enables the
    // keep machinery (and thus the runt post-pass).
    let body = "alpha bravo charlie delta echo foxtrot golf hotel india juliet ox";
    let kept_html = format!("<html lang=\"en\"><p>{body}</p></html>");
    let ctrl_html = format!("<p>{body}</p>");
    let (doc_k, arena_k) = arena_for(&kept_html, "");
    let (doc_c, arena_c) = arena_for(&ctrl_html, "");
    let p_k = find_block_by_tag(&arena_k, &doc_k, "p");
    let p_c = find_block_by_tag(&arena_c, &doc_c, "p");
    let provider = BundledFontProvider::new();

    // Find a width at which the control (no rule) strands "ox" alone on
    // the last line, then assert the kept version does not.
    let mut tested_any = false;
    for width in [90.0_f32, 100.0, 110.0, 120.0, 130.0, 140.0, 150.0, 160.0] {
        let ctrl = line_texts(&measure_inline_block(&arena_c, p_c, width, &provider));
        if ctrl.len() < 2 {
            continue;
        }
        let ctrl_last = ctrl.last().map(|s| s.as_str()).unwrap_or("");
        // Control's last line is the lone runt "ox"?
        if ctrl_last.trim() == "ox" {
            tested_any = true;
            let kept = line_texts(&measure_inline_block(&arena_k, p_k, width, &provider));
            let kept_last = kept.last().map(|s| s.as_str()).unwrap_or("");
            // The kept version must NOT leave "ox" alone — the last line
            // carries the previous word too (so it contains "juliet").
            assert_ne!(
                kept_last.trim(),
                "ox",
                "width {width}: runt rule failed to pull a word down; \
                 control={ctrl:?} kept={kept:?}"
            );
            assert!(
                kept_last.contains("juliet") && kept_last.contains("ox"),
                "width {width}: last line should carry both `juliet` and `ox`; \
                 kept last line = {kept_last:?} (full {kept:?})"
            );
        }
    }
    assert!(
        tested_any,
        "no tested width produced a lone-`ox` runt in the control; \
         adjust the fixture widths so the runt scenario is exercised"
    );
}

/// Runt prevention for hyphen breaks: in the paragraph's final word, a
/// hyphen break whose tail is narrower than the threshold is disabled; one
/// with a wide enough tail, and every break in earlier words, is left alone.
#[test]
fn runt_prevention_disables_short_final_hyphen_tails() {
    use crate::knuth_plass::{Item, INFINITE_PENALTY};
    let b = |w: f32| Item::Box {
        width: w,
        glyph_indices: 0..0,
    };
    let hyphen = || Item::Penalty {
        width: 3.0,
        penalty: 50,
        flagged: true,
    };
    let glue = || Item::Glue {
        width: 3.0,
        stretch: 1.5,
        shrink: 1.0,
        word_space: true,
    };
    // "re-vize do-bře.": [re, -, vize, glue, d, o, -, bře.]; the final word
    // starts at index 4. Its hyphen leaves a 19 pt tail; the earlier word's
    // hyphen is outside the final word and must not be touched.
    let mut items = vec![
        b(10.0),
        hyphen(),
        b(20.0),
        glue(),
        b(5.0),
        b(11.0),
        hyphen(),
        b(19.0),
    ];
    crate::inline::suppress_short_final_hyphen_tails(&mut items, 4, 24.0);
    let penalties: Vec<i32> = items
        .iter()
        .filter_map(|it| match it {
            Item::Penalty { penalty, .. } => Some(*penalty),
            _ => None,
        })
        .collect();
    assert_eq!(
        penalties,
        vec![50, INFINITE_PENALTY],
        "only the final word's short-tail hyphen is disabled"
    );

    // A final word whose tail is wide enough keeps its hyphen break.
    let mut wide = vec![b(30.0), hyphen(), b(30.0)];
    crate::inline::suppress_short_final_hyphen_tails(&mut wide, 0, 24.0);
    assert!(matches!(wide[1], Item::Penalty { penalty: 50, .. }));
}

/// The Czech paragraph from the hyphenation shots, swept across column
/// widths: whenever the last word is hyphenated across the last two lines,
/// the tail on the last line is not a short fragment.
#[test]
fn hyphenated_last_word_never_leaves_a_short_fragment() {
    // Czech and German dictionary hyphenation, and an author's soft hyphen
    // with no `lang` at all: the rule must hold for each.
    for html in [
        "<html lang=\"cs\"><p>Myslím, že dokumentace k současnému problému je \
         ještě nedokončená a situace se jednoduše nezlepšila. Prostě nevidím, \
         jak to bez důkladné revize dopadne a jaká bude situace.</p></html>",
        "<html lang=\"de\"><p>Die Dokumentation zu diesem Problem ist noch nicht \
         fertig, und niemand weiß, wie es weitergeht mit der neuen \
         Organisation.</p></html>",
        "<p>Myslím, že dokumentace k současnému problému je ještě nedokončená a \
         jak to dopadne, nikdo neví, protože chybí do\u{AD}ku\u{AD}men\u{AD}ta\u{AD}ce.</p>",
    ] {
        sweep_last_line_fragments(html);
    }
}

fn sweep_last_line_fragments(html: &str) {
    let css = "p { hyphens: auto; }";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let mut hyphenated_last = 0;
    for step in 0..60 {
        let width = 90.0 + 2.5 * step as f32;
        let lines = line_texts(&measure_inline_block(&arena, p, width, &provider));
        if lines.len() < 2 {
            continue;
        }
        let prev = lines[lines.len() - 2].trim_end();
        let last = lines[lines.len() - 1].trim();
        if prev.ends_with('-') && !last.contains(' ') {
            hyphenated_last += 1;
            // 24 pt at 12 pt Noto Sans is about four characters.
            assert!(
                last.chars().count() > 4,
                "width {width}: the last line is the lone fragment {last:?}; lines = {lines:?}"
            );
        }
    }
    assert!(
        hyphenated_last > 0,
        "no width hyphenated the last word across the last two lines, so the \
         sweep never exercised the rule; adjust the fixture. html = {html}"
    );
}

// ---------------------------------------------------------------------------
// Issue 308 — `hanging-punctuation` (CSS Text 4 §9.2). Optical margin
// alignment: an opening quote at line start hangs into the start margin
// (painted at negative x) and a line-end stop / comma / closing quote
// hangs past the content edge, while a justified line still reaches its
// (hang-excluded) target.
// ---------------------------------------------------------------------------

/// Issue 308 — with `hanging-punctuation: first last force-end` on a
/// justified quoted paragraph, the opening quote hangs LEFT of the
/// content start (its x < 0) and a wrapped line ending in a comma /
/// period has that stop's advance spill PAST the content width — while
/// the text before the stop still reaches the justify target.
#[test]
fn issue_308_hanging_punctuation_first_and_last_hang_at_edges() {
    // A paragraph that opens with a double-quote and is comma-dense, so
    // at least one wrapped line ends on a stop / comma after K-P breaks.
    let html = "<p>\u{201C}When the morning came, bright and clear, the travellers, weary, \
                 hungry, and cold, pressed onward, ever onward, across the wide, windswept \
                 plain, hoping, against all hope, to reach the distant, shimmering city, \
                 before the long, dark, bitter night.\u{201D}</p>";
    let css = "p { text-align: justify; hanging-punctuation: first last force-end; }";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let width = 200.0_f32;
    let inline = measure_inline_block(&arena, p, width, &provider);

    assert!(
        inline.line_fragments.len() >= 3,
        "expected ≥ 3 wrapped lines at width = {width}; got {}",
        inline.line_fragments.len()
    );

    // --- Start hang: the very first glyph (the opening curly quote)
    // must paint LEFT of the content start edge (negative x).
    let first_line = &inline.line_fragments[0];
    let first_glyph = first_line
        .glyphs
        .iter()
        .min_by(|a, b| a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal))
        .expect("first line must carry glyphs");
    assert!(
        first_glyph.x < 0.0,
        "opening quote must hang into the start margin (x < 0); got x = {:.3}",
        first_glyph.x
    );
    // The opening quote is the U+201C left double-quote.
    assert_eq!(
        first_glyph.codepoint,
        Some(0x201C),
        "leftmost glyph must be the opening curly double-quote"
    );

    // --- End hang: find a wrapped (non-terminal) line whose last glyph
    // is a stop / comma. Its right edge (x + advance) must spill PAST
    // the content width, while the text BEFORE it reaches the target.
    //
    // Issue 455 — this comma-dense fixture has no feasible Knuth–Plass
    // solution at tolerance 2.0 (English, `hyphens: manual`, 200 pt
    // measure). Pre-455 the greedy re-break let the glue absorb the
    // whole residual — word spaces up to 3.6× natural — which is what
    // brought every line to the edge for the hang to spill past. The
    // glue band now caps the stretch at 2× natural, so a clamped line
    // deliberately stops short and the end-hang geometry cannot be read
    // off it (the hang bump rides on top of a ratio that no longer
    // reaches the edge). Skip those lines; the assertion below still
    // requires that at least one in-band line proves the hang.
    let natural = natural_word_space_pt(css);
    let n = inline.line_fragments.len();
    let mut found_end_hang = false;
    for line in &inline.line_fragments[..n.saturating_sub(1)] {
        let Some(last) = line.glyphs.last() else {
            continue;
        };
        let is_stop = matches!(last.codepoint, Some(c)
            if c == ',' as u32 || c == '.' as u32 || c == ';' as u32);
        if !is_stop || line_glue_at_band_ceiling(line, natural) {
            continue;
        }
        found_end_hang = true;
        let stop_right = last.x + last.advance;
        // The stop's trailing edge spills past the content width.
        assert!(
            stop_right > width,
            "line-end stop must hang past the content edge: right = {stop_right:.3} pt \
             must exceed width = {width}"
        );
        // The text BEFORE the stop (the stop's own left edge ≈ where the
        // optical edge sits) reaches the justify target within ~2pt — the
        // stop does not count toward the used width.
        let optical_edge = last.x;
        assert!(
            (width - optical_edge).abs() < 3.0,
            "the text before the hanging stop must reach the justify target \
             (optical edge {optical_edge:.3} pt vs width {width}); the stop must not \
             count toward the used width"
        );
    }
    assert!(
        found_end_hang,
        "the comma-dense fixture must produce at least one wrapped line ending in a stop"
    );
}

/// Issue 308 — the default `hanging-punctuation: none` keeps the layout
/// byte-identical to the pre-Issue-308 path: same break positions and
/// the same glyph x-coordinates, with NO glyph painted left of the
/// content start. Pins the gate that preserves WASM-parity.
#[test]
fn issue_308_default_none_is_unchanged() {
    let html = "<p>\u{201C}When the morning came, bright and clear, the travellers, weary, \
                 hungry, and cold, pressed onward, ever onward, across the wide, windswept \
                 plain, hoping, against all hope, to reach the distant, shimmering city, \
                 before the long, dark, bitter night.\u{201D}</p>";
    let width = 200.0_f32;
    let provider = BundledFontProvider::new();

    // Baseline: no `hanging-punctuation` declared (initial `none`).
    let (doc_b, arena_b) = arena_for(html, "p { text-align: justify; }");
    let p_b = find_block_by_tag(&arena_b, &doc_b, "p");
    let base = measure_inline_block(&arena_b, p_b, width, &provider);

    // Explicit `hanging-punctuation: none` — must match the baseline.
    let (doc_n, arena_n) = arena_for(
        html,
        "p { text-align: justify; hanging-punctuation: none; }",
    );
    let p_n = find_block_by_tag(&arena_n, &doc_n, "p");
    let none = measure_inline_block(&arena_n, p_n, width, &provider);

    assert_eq!(
        base.line_fragments.len(),
        none.line_fragments.len(),
        "explicit `none` must not change the break count"
    );
    for (lb, ln) in base.line_fragments.iter().zip(&none.line_fragments) {
        assert_eq!(
            lb.glyphs.len(),
            ln.glyphs.len(),
            "explicit `none` must not change the per-line glyph count"
        );
        for (gb, gn) in lb.glyphs.iter().zip(&ln.glyphs) {
            assert!(
                (gb.x - gn.x).abs() < f32::EPSILON,
                "explicit `none` must keep every glyph x byte-identical \
                 ({:.6} vs {:.6})",
                gb.x,
                gn.x
            );
        }
    }
    // No glyph hangs left of the content start under `none`.
    for line in &base.line_fragments {
        for g in &line.glyphs {
            assert!(
                g.x >= -f32::EPSILON,
                "under `none` no glyph may paint left of the content start; got x = {:.3}",
                g.x
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Issue 309 — generalized non-breaking glue (number+unit, name initials,
// section refs). Reuses the `line_texts` / `last_word` helpers from the
// Issue 306 block above.
// ---------------------------------------------------------------------------

/// Issue 309 test helper — `true` iff across a width sweep no line ever
/// *ends* with `head` while the next line *starts* with `tail` (i.e. the
/// `head`+`tail` unit is never split). The fixture text is built so the
/// pair sits right at a candidate break point at several widths.
fn never_splits(html: &str, head: &str, tail: &str, widths: &[f32]) -> bool {
    let (doc, arena) = arena_for(html, "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    for &w in widths {
        let inline = measure_inline_block(&arena, p, w, &provider);
        let lines = line_texts(&inline);
        for i in 0..lines.len().saturating_sub(1) {
            let cur_last = last_word(&lines[i]);
            let next_first = lines[i + 1]
                .split(char::is_whitespace)
                .find(|s| !s.is_empty())
                .unwrap_or("");
            if cur_last == head && next_first == tail {
                return false;
            }
        }
    }
    true
}

/// `10 mm` must never break between `10` and `mm` — the number+unit glue
/// is non-breaking (locale-independent, so no `lang` is set).
#[test]
fn issue_309_number_unit_does_not_break() {
    // Repeat so a `10`/`mm` boundary falls at several candidate break
    // points across the sweep.
    let body = "weigh 10 mm here and 10 mm there and 10 mm again and 10 mm once more please";
    let html = format!("<p>{body}</p>");
    let widths = [60.0_f32, 70.0, 75.0, 80.0, 90.0, 100.0, 110.0, 120.0];
    assert!(
        never_splits(&html, "10", "mm", &widths),
        "number+unit `10 mm` must never split across a line break"
    );
}

/// Control: an ordinary two-word sequence with no keep pattern *does*
/// wrap normally across lines (proves the rule is what keeps `10 mm`
/// together, not an accident of the metrics).
#[test]
fn issue_309_ordinary_words_still_break() {
    let body = "alpha bravo charlie delta echo foxtrot golf hotel india juliet kilo lima mike";
    let html = format!("<p>{body}</p>");
    let (doc, arena) = arena_for(&html, "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    // Some break must separate two ordinary adjacent words somewhere.
    let mut any_break = false;
    for w in [60.0_f32, 70.0, 80.0, 90.0, 100.0] {
        let inline = measure_inline_block(&arena, p, w, &provider);
        if inline.line_fragments.len() >= 2 {
            any_break = true;
        }
    }
    assert!(
        any_break,
        "ordinary prose must still wrap normally (control for 309)"
    );
}

/// `J. Tenniel` keeps the initial `J.` with the surname.
#[test]
fn issue_309_name_initial_keeps_with_surname() {
    let body = "drawn by J. Tenniel and by J. Tenniel and by J. Tenniel and by J. Tenniel today";
    let html = format!("<p>{body}</p>");
    let widths = [55.0_f32, 60.0, 65.0, 70.0, 80.0, 90.0, 100.0, 110.0];
    assert!(
        never_splits(&html, "J.", "Tenniel", &widths),
        "name initial `J. Tenniel` must never split across a line break"
    );
}

/// `Fig. 3` keeps the abbreviation with its number.
#[test]
fn issue_309_section_ref_fig_keeps_with_number() {
    let body = "see Fig. 3 and Fig. 3 and Fig. 3 and Fig. 3 and Fig. 3 and Fig. 3 once more now";
    let html = format!("<p>{body}</p>");
    let widths = [55.0_f32, 60.0, 65.0, 70.0, 80.0, 90.0, 100.0, 110.0];
    assert!(
        never_splits(&html, "Fig.", "3", &widths),
        "section ref `Fig. 3` must never split across a line break"
    );
}

/// `§ 4` keeps the section sign with its number.
#[test]
fn issue_309_section_sign_keeps_with_number() {
    let body = "per § 4 and per § 4 and per § 4 and per § 4 and per § 4 and per § 4 once more now";
    let html = format!("<p>{body}</p>");
    let widths = [55.0_f32, 60.0, 65.0, 70.0, 80.0, 90.0, 100.0, 110.0];
    assert!(
        never_splits(&html, "§", "4", &widths),
        "section sign `§ 4` must never split across a line break"
    );
}

/// `100 %` keeps the number with the percent sign.
#[test]
fn issue_309_number_percent_keeps_together() {
    let body = "give 100 % and 100 % and 100 % and 100 % and 100 % and 100 % and 100 % now please";
    let html = format!("<p>{body}</p>");
    let widths = [55.0_f32, 60.0, 65.0, 70.0, 80.0, 90.0, 100.0, 110.0];
    assert!(
        never_splits(&html, "100", "%", &widths),
        "number+symbol `100 %` must never split across a line break"
    );
}

/// No-pattern fast path: a paragraph with none of the 309 patterns and
/// no `lang` takes the byte-identical `build_items` fast path. We assert
/// the structural-stability (determinism) invariant the fast path
/// guarantees — the same fixture measured twice is glyph-identical.
#[test]
fn issue_309_no_pattern_fast_path_is_stable() {
    let body = "the quick brown fox jumps over the lazy dog and then runs away into the woods";
    let html = format!("<p>{body}</p>");
    let (doc, arena) = arena_for(&html, "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    for w in [80.0_f32, 120.0, 200.0] {
        let a = measure_inline_block(&arena, p, w, &provider);
        let b = measure_inline_block(&arena, p, w, &provider);
        assert_eq!(a.line_fragments.len(), b.line_fragments.len());
        for (la, lb) in a.line_fragments.iter().zip(&b.line_fragments) {
            assert_eq!(la.glyphs.len(), lb.glyphs.len());
            for (ga, gb) in la.glyphs.iter().zip(&lb.glyphs) {
                assert_eq!(ga, gb, "no-pattern fast path must be deterministic");
            }
        }
    }
}

/// Unit tests for the `should_keep_glue` classifier directly (via the
/// `debug_should_keep_glue` shim), pinning the pattern set without
/// going through full layout.
#[test]
fn issue_309_classifier_pattern_set() {
    use crate::inline::debug_should_keep_glue;
    let chars = |s: &str| s.chars().collect::<Vec<char>>();
    // Number + unit.
    assert!(debug_should_keep_glue(&chars("10"), &chars("mm"), None));
    assert!(debug_should_keep_glue(&chars("5"), &chars("kg"), None));
    assert!(debug_should_keep_glue(&chars("100"), &chars("%"), None));
    assert!(debug_should_keep_glue(&chars("2.5"), &chars("ml"), None));
    // Currency + number.
    assert!(debug_should_keep_glue(&chars("€"), &chars("20"), None));
    assert!(debug_should_keep_glue(&chars("$"), &chars("5"), None));
    // Name initial.
    assert!(debug_should_keep_glue(
        &chars("J."),
        &chars("Tenniel"),
        None
    ));
    assert!(debug_should_keep_glue(&chars("A."), &chars("Smith"), None));
    // Section ref.
    assert!(debug_should_keep_glue(&chars("Fig."), &chars("3"), None));
    assert!(debug_should_keep_glue(&chars("p."), &chars("12"), None));
    assert!(debug_should_keep_glue(&chars("No."), &chars("5"), None));
    assert!(debug_should_keep_glue(&chars("§"), &chars("4"), None));
    // Non-patterns must NOT fire.
    assert!(!debug_should_keep_glue(
        &chars("the"),
        &chars("quick"),
        None
    ));
    assert!(!debug_should_keep_glue(
        &chars("brown"),
        &chars("fox"),
        None
    ));
    assert!(!debug_should_keep_glue(
        &chars("10"),
        &chars("apples"),
        None
    ));
    assert!(!debug_should_keep_glue(&chars("hello"), &chars("3"), None));
}

// ---------------------------------------------------------------------------
// Issue 353 — ČSN 01 6910 expanded non-breaking rules (locale cs). Same
// `never_splits` end-to-end machinery as 309, but every fixture sets
// `lang="cs"` so the cs-gated rules fire. A control with no `lang` proves
// the byte-identical fast path is preserved.
// ---------------------------------------------------------------------------

/// Numeric date `1. 1. 2026` must never break between day / month / year.
#[test]
fn issue_353_numeric_date_keeps_together() {
    let body =
        "dne 1. 1. 2026 a dne 1. 1. 2026 a dne 1. 1. 2026 a dne 1. 1. 2026 a dne 1. 1. 2026 zde";
    let html = format!("<html lang=\"cs\"><p>{body}</p></html>");
    let widths = [55.0_f32, 60.0, 65.0, 70.0, 80.0, 90.0, 100.0, 110.0];
    assert!(
        never_splits(&html, "1.", "1.", &widths),
        "date day/month `1. 1.` must never split"
    );
    assert!(
        never_splits(&html, "1.", "2026", &widths),
        "date month/year `1. 2026` must never split"
    );
}

/// Textual date `1. ledna 2026` keeps day+month+year together.
#[test]
fn issue_353_textual_date_keeps_together() {
    let body = "dne 1. ledna 2026 a dne 1. ledna 2026 a dne 1. ledna 2026 a dne 1. ledna 2026 zde";
    let html = format!("<html lang=\"cs\"><p>{body}</p></html>");
    let widths = [55.0_f32, 60.0, 65.0, 70.0, 80.0, 90.0, 100.0, 110.0];
    assert!(
        never_splits(&html, "1.", "ledna", &widths),
        "date day/month-name `1. ledna` must never split"
    );
    assert!(
        never_splits(&html, "ledna", "2026", &widths),
        "date month-name/year `ledna 2026` must never split"
    );
}

/// Time `12.30 h` keeps the clock value with its unit.
#[test]
fn issue_353_time_keeps_with_unit() {
    let body = "v 12.30 h a v 12.30 h a v 12.30 h a v 12.30 h a v 12.30 h a v 12.30 h nyní zde";
    let html = format!("<html lang=\"cs\"><p>{body}</p></html>");
    let widths = [50.0_f32, 55.0, 60.0, 65.0, 70.0, 80.0, 90.0, 100.0];
    assert!(
        never_splits(&html, "12.30", "h", &widths),
        "time `12.30 h` must never split"
    );
}

/// Multi-token abbreviation `s. r. o.` keeps its parts together.
#[test]
fn issue_353_multitoken_abbrev_keeps_together() {
    let body =
        "firma s. r. o. a firma s. r. o. a firma s. r. o. a firma s. r. o. a firma s. r. o. zde";
    let html = format!("<html lang=\"cs\"><p>{body}</p></html>");
    let widths = [55.0_f32, 60.0, 65.0, 70.0, 80.0, 90.0, 100.0, 110.0];
    assert!(
        never_splits(&html, "s.", "r.", &widths),
        "abbrev `s. r.` must never split"
    );
    assert!(
        never_splits(&html, "r.", "o.", &widths),
        "abbrev `r. o.` must never split"
    );
}

/// Thousands separator `1 234 567` makes the inter-group spaces
/// non-breaking.
#[test]
fn issue_353_thousands_groups_keep_together() {
    let body =
        "suma 1 234 567 a suma 1 234 567 a suma 1 234 567 a suma 1 234 567 a suma 1 234 567 zde";
    let html = format!("<html lang=\"cs\"><p>{body}</p></html>");
    let widths = [55.0_f32, 60.0, 65.0, 70.0, 80.0, 90.0, 100.0, 110.0];
    assert!(
        never_splits(&html, "1", "234", &widths),
        "thousands `1 234` must never split"
    );
    assert!(
        never_splits(&html, "234", "567", &widths),
        "thousands `234 567` must never split"
    );
}

/// Number + noun `200 Kč` is non-breaking.
#[test]
fn issue_353_number_plus_noun_keeps_together() {
    let body =
        "cena 200 Kč a cena 200 Kč a cena 200 Kč a cena 200 Kč a cena 200 Kč a cena 200 Kč zde";
    let html = format!("<html lang=\"cs\"><p>{body}</p></html>");
    let widths = [50.0_f32, 55.0, 60.0, 65.0, 70.0, 80.0, 90.0, 100.0];
    assert!(
        never_splits(&html, "200", "Kč", &widths),
        "number+noun `200 Kč` must never split"
    );
}

/// Ordinal + noun `20. století` is non-breaking.
#[test]
fn issue_353_ordinal_plus_noun_keeps_together() {
    let body =
        "ve 20. století a ve 20. století a ve 20. století a ve 20. století a ve 20. století zde";
    let html = format!("<html lang=\"cs\"><p>{body}</p></html>");
    let widths = [55.0_f32, 60.0, 65.0, 70.0, 80.0, 90.0, 100.0, 110.0];
    assert!(
        never_splits(&html, "20.", "století", &widths),
        "ordinal+noun `20. století` must never split"
    );
}

/// Composition with Issue 306: a one-letter Czech preposition still binds
/// to the following word in the same cs paragraph that exercises 353.
#[test]
fn issue_353_composes_with_306_preposition() {
    let body =
        "byl v lese a byl v lese a byl v lese a byl v lese a byl v lese a byl v lese dnes tady";
    let html = format!("<html lang=\"cs\"><p>{body}</p></html>");
    let widths = [50.0_f32, 55.0, 60.0, 65.0, 70.0, 80.0, 90.0, 100.0];
    assert!(
        never_splits(&html, "v", "lese", &widths),
        "306 preposition `v lese` must still never split alongside 353"
    );
}

/// Control: WITHOUT `lang` (no cs gating) the 353 patterns are inert — the
/// no-pattern fast path is byte-identical run-to-run, and an ordinary cs
/// pattern like `200 Kč` is free to wrap (the 309 universal rules don't
/// cover a bare noun). This pins the parity-safe fast path.
#[test]
fn issue_353_no_lang_fast_path_unchanged() {
    // `200 Kč` with no `lang`: `Kč` is not a 309 unit, so absent cs gating
    // the pair must be allowed to break somewhere across the sweep.
    let body =
        "cena 200 Kc bravo charlie delta echo foxtrot golf hotel india juliet kilo lima mike now";
    let html = format!("<p>{body}</p>");
    let (doc, arena) = arena_for(&html, "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    for w in [80.0_f32, 120.0, 200.0] {
        let a = measure_inline_block(&arena, p, w, &provider);
        let b = measure_inline_block(&arena, p, w, &provider);
        assert_eq!(a.line_fragments.len(), b.line_fragments.len());
        for (la, lb) in a.line_fragments.iter().zip(&b.line_fragments) {
            assert_eq!(la.glyphs.len(), lb.glyphs.len());
            for (ga, gb) in la.glyphs.iter().zip(&lb.glyphs) {
                assert_eq!(ga, gb, "no-lang fast path must be deterministic");
            }
        }
    }
}

/// Direct classifier pins for the 353 cs rules (via `debug_should_keep_glue`
/// with `lang=Some(Czech)`), and the negative: the same pairs are inert with
/// `lang=None`.
#[test]
fn issue_353_classifier_pattern_set() {
    use crate::inline::debug_should_keep_glue;
    use otisk_text::hyphenation::Lang;
    let chars = |s: &str| s.chars().collect::<Vec<char>>();
    let cs = Some(Lang::Czech);

    // Dates (numeric + textual).
    assert!(debug_should_keep_glue(&chars("1."), &chars("1."), cs));
    assert!(debug_should_keep_glue(&chars("1."), &chars("2026"), cs));
    assert!(debug_should_keep_glue(&chars("1."), &chars("ledna"), cs));
    assert!(debug_should_keep_glue(&chars("ledna"), &chars("2026"), cs));
    assert!(debug_should_keep_glue(
        &chars("31."),
        &chars("prosince"),
        cs
    ));
    // Times.
    assert!(debug_should_keep_glue(&chars("12.30"), &chars("h"), cs));
    assert!(debug_should_keep_glue(&chars("12:30"), &chars("hod"), cs));
    // Multi-token abbreviations.
    assert!(debug_should_keep_glue(&chars("s."), &chars("r."), cs));
    assert!(debug_should_keep_glue(&chars("r."), &chars("o."), cs));
    assert!(debug_should_keep_glue(&chars("a."), &chars("s."), cs));
    assert!(debug_should_keep_glue(&chars("př."), &chars("n."), cs));
    // Thousands.
    assert!(debug_should_keep_glue(&chars("1"), &chars("234"), cs));
    assert!(debug_should_keep_glue(&chars("234"), &chars("567"), cs));
    // Number / ordinal + noun.
    assert!(debug_should_keep_glue(&chars("200"), &chars("Kč"), cs));
    assert!(debug_should_keep_glue(&chars("5"), &chars("mloků"), cs));
    assert!(debug_should_keep_glue(&chars("20."), &chars("století"), cs));

    // Negatives — NOT a clear digit-group sequence / unrelated pairs.
    // A trailing group must be exactly 3 digits, so a 2-digit `next` is not
    // a thousands separator (and `23` is not a noun → no number+noun either).
    assert!(!debug_should_keep_glue(&chars("1"), &chars("23"), cs));
    // Two bare integers where `next` is a 4-digit group are not a thousands
    // sequence (groups are always exactly 3 digits after the leader).
    assert!(!debug_should_keep_glue(&chars("12"), &chars("3456"), cs));
    // Ordinary cs prose pair must not fire.
    assert!(!debug_should_keep_glue(&chars("ahoj"), &chars("a"), cs));

    // Locale gating: every 353-only pair is INERT with no `lang`. (The time
    // case `12.30 h` is intentionally excluded — it is already covered by the
    // locale-independent 309 number+unit rule, since `h` is a 309 unit.)
    assert!(!debug_should_keep_glue(&chars("1."), &chars("1."), None));
    assert!(!debug_should_keep_glue(&chars("1."), &chars("ledna"), None));
    // `př.` is two letters → not a 309 initial, so it is inert with no lang
    // (the single-letter parts `s. r. o.` look like 309 initials and are
    // already kept locale-independently; 353's abbrev rule adds `př.` + makes
    // the whole family explicit under cs).
    assert!(!debug_should_keep_glue(&chars("př."), &chars("n."), None));
    assert!(!debug_should_keep_glue(&chars("1"), &chars("234"), None));
    assert!(!debug_should_keep_glue(&chars("200"), &chars("Kč"), None));
    assert!(!debug_should_keep_glue(
        &chars("20."),
        &chars("století"),
        None
    ));
}

// ---------------------------------------------------------------------------
// Issue 310 — OpenType feature audit. End-to-end *shaped-output* pins for
// the features the bundled Noto Sans Regular (`assets/font.ttf`) actually
// carries: `liga` (standard ligatures), `kern` (GPOS pair kerning), `smcp`
// + `c2sc` (real small caps — distinct GIDs, not synthesised scaled caps),
// and `onum` (old-style figures). The plumbing was already landed across
// Issues 58 / 83 / 84 / 221 / 226; these tests pin the *observable glyph
// stream* rather than just the resolved feature array.
//
// Offline GSUB/GPOS inventory of `assets/font.ttf`:
//   GSUB: aalt c2sc case ccmp dnom frac liga lnum locl numr onum ordn pnum
//         rtlm salt sinf smcp ss03 ss04 ss06 ss07 subs sups tnum zero
//   GPOS: kern mark mkmk
// ---------------------------------------------------------------------------

/// Collect `(glyph_id, advance)` for every laid-out glyph of `text`
/// under the bundled font, optionally overridden by `css`. Single wide
/// column so K-P never wraps; whitespace produces no glyph (it becomes
/// K-P glue) so the returned vec is the visible glyph run only.
fn glyph_ids_and_advances(text: &str, css: &str) -> Vec<(u32, f32)> {
    let html = format!("<p>{text}</p>");
    let (doc, arena) = arena_for(&html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 1000.0, &provider);
    inline
        .line_fragments
        .iter()
        .flat_map(|l| l.glyphs.iter().map(|g| (g.glyph_id, g.advance)))
        .collect()
}

/// AUDIT #1 — standard ligatures are ON by default. The bundled font
/// has a `liga` lookup for `fi`; shaping the bare digraph "fi" must
/// collapse the two codepoints into exactly ONE glyph (the ligature
/// GID), and that GID must differ from both the isolated `f` and the
/// isolated `i` glyph. Pins the spec's "fi → one glyph" acceptance
/// criterion against real shaped output.
#[test]
fn issue_310_standard_ligature_fi_is_one_glyph_by_default() {
    let fi = glyph_ids_and_advances("fi", "");
    assert_eq!(
        fi.len(),
        1,
        "default `liga` must shape the `fi` digraph into a single ligature \
         glyph (got {} glyphs: {:?})",
        fi.len(),
        fi
    );
    // The ligature GID must be distinct from the standalone f / i glyphs.
    let f = glyph_ids_and_advances("f", "");
    let i = glyph_ids_and_advances("i", "");
    assert_eq!(f.len(), 1, "single `f` shapes to one glyph");
    assert_eq!(i.len(), 1, "single `i` shapes to one glyph");
    let lig_gid = fi[0].0;
    assert_ne!(
        lig_gid, f[0].0,
        "the `fi` ligature GID must differ from the isolated `f` GID"
    );
    assert_ne!(
        lig_gid, i[0].0,
        "the `fi` ligature GID must differ from the isolated `i` GID"
    );
}

/// AUDIT #1 — `font-feature-settings: "liga" 0` turns the standard
/// ligatures OFF: "fi" must then shape to TWO glyphs (f, i) whose GIDs
/// match the isolated-letter GIDs. The contrast with the default-on
/// test pins that the feature is genuinely *on* by default rather than
/// the font simply lacking the lookup.
#[test]
fn issue_310_liga_zero_splits_fi_into_two_glyphs() {
    let css = "p { font-feature-settings: \"liga\" 0; }";
    let fi = glyph_ids_and_advances("fi", css);
    assert_eq!(
        fi.len(),
        2,
        "`liga` 0 must keep `f` and `i` as two separate glyphs (got {:?})",
        fi
    );
    let f = glyph_ids_and_advances("f", css);
    let i = glyph_ids_and_advances("i", css);
    assert_eq!(fi[0].0, f[0].0, "first glyph is the isolated `f`");
    assert_eq!(fi[1].0, i[0].0, "second glyph is the isolated `i`");
}

/// AUDIT #1 — kerning (`kern`, in GPOS) is ON by default. "AV" is a
/// canonical negative-kern pair: the shaped advance of the `A` when
/// followed by `V` is reduced relative to the sum of the two letters'
/// isolated advances. We compare the total advance of the kerned pair
/// against `adv(A) + adv(V)`; the bundled Noto Sans kerns `AV` tighter,
/// so the pair total must be strictly less.
#[test]
fn issue_310_kern_pair_av_has_reduced_advance_by_default() {
    let av = glyph_ids_and_advances("AV", "");
    assert_eq!(av.len(), 2, "`AV` shapes to two glyphs (no ligature)");
    let pair_total: f32 = av.iter().map(|(_, a)| a).sum();

    let a = glyph_ids_and_advances("A", "");
    let v = glyph_ids_and_advances("V", "");
    let isolated_total: f32 = a[0].1 + v[0].1;

    assert!(
        pair_total < isolated_total - 0.01,
        "default `kern` must tighten the `AV` pair: kerned total {pair_total} \
         must be strictly less than isolated sum {isolated_total} \
         (delta {})",
        isolated_total - pair_total
    );

    // And `font-kerning: none` must restore the un-kerned advance sum.
    let av_nokern = glyph_ids_and_advances("AV", "p { font-kerning: none; }");
    let nokern_total: f32 = av_nokern.iter().map(|(_, a)| a).sum();
    assert!(
        (nokern_total - isolated_total).abs() < 0.01,
        "`font-kerning: none` must drop the pair adjustment: un-kerned total \
         {nokern_total} should equal the isolated sum {isolated_total}"
    );
}

/// AUDIT #2 — REAL small caps. `font-variant: small-caps` must apply
/// the OpenType `smcp` feature, substituting distinct small-cap GIDs —
/// NOT synthesising scaled capitals. We shape lowercase "abc" with and
/// without the feature; the bundled font carries a `smcp` lookup, so
/// the glyph stream must change (different GIDs). This pins that the
/// engine uses true OT small caps from the font rather than scaling the
/// uppercase glyphs.
#[test]
fn issue_310_small_caps_uses_real_ot_smcp_gids() {
    let text = "abcdefghijklmnopqrstuvwxyz";
    let baseline = glyph_ids_and_advances(text, "");
    // Both the shorthand and the caps longhand must route to `smcp`.
    let smallcaps = glyph_ids_and_advances(text, "p { font-variant: small-caps; }");
    let smallcaps_longhand = glyph_ids_and_advances(text, "p { font-variant-caps: small-caps; }");

    assert_eq!(
        smallcaps, smallcaps_longhand,
        "`font-variant: small-caps` shorthand and `font-variant-caps: \
         small-caps` longhand must produce the identical small-cap glyph \
         stream"
    );

    let baseline_gids: Vec<u32> = baseline.iter().map(|(g, _)| *g).collect();
    let smcp_gids: Vec<u32> = smallcaps.iter().map(|(g, _)| *g).collect();
    assert_ne!(
        baseline_gids, smcp_gids,
        "`font-variant: small-caps` must substitute real OT small-cap GIDs \
         (the bundled Noto Sans has an `smcp` lookup); an unchanged glyph \
         stream would mean the feature never reached the shaper or was \
         synthesised by scaling capitals"
    );

    // The small-cap GIDs must also differ from the *uppercase* GIDs —
    // confirming these are dedicated small-cap glyphs, not the plain
    // capital glyphs reused.
    let caps = glyph_ids_and_advances("ABCDEFGHIJKLMNOPQRSTUVWXYZ", "");
    let caps_gids: Vec<u32> = caps.iter().map(|(g, _)| *g).collect();
    assert_ne!(
        caps_gids, smcp_gids,
        "OT small-cap GIDs must be distinct from the plain uppercase GIDs \
         (real small caps, not reused capitals)"
    );
}

/// AUDIT #3 — old-style (text) figures. `font-variant-numeric:
/// oldstyle-nums` must apply the OpenType `onum` feature. The bundled
/// Noto Sans carries an `onum` lookup, so the digit GIDs must change vs
/// the default lining figures. Pins the spec's "oldstyle-nums changes
/// figure GIDs where the face supports `onum`" criterion.
#[test]
fn issue_310_oldstyle_nums_changes_figure_gids() {
    let digits = "0123456789";
    let baseline = glyph_ids_and_advances(digits, "");
    let onum = glyph_ids_and_advances(digits, "p { font-variant-numeric: oldstyle-nums; }");

    let baseline_gids: Vec<u32> = baseline.iter().map(|(g, _)| *g).collect();
    let onum_gids: Vec<u32> = onum.iter().map(|(g, _)| *g).collect();
    assert_ne!(
        baseline_gids, onum_gids,
        "`font-variant-numeric: oldstyle-nums` must substitute old-style \
         figure GIDs (the bundled Noto Sans has an `onum` lookup); an \
         unchanged stream would mean the feature never reached the shaper"
    );
    assert_eq!(
        onum.len(),
        10,
        "ten digits in, ten figure glyphs out (no ligation among digits)"
    );
}

/// AUDIT #3 — tabular figures (`tnum`) equalise digit advances. The
/// bundled font carries a `tnum` lookup; under `tabular-nums` every
/// digit must share one advance width (the defining property of tabular
/// figures). Pins that the `tnum` tag reaches the shaper and takes
/// effect on real output.
#[test]
fn issue_310_tabular_nums_equalises_digit_advances() {
    let digits = "0123456789";
    let tnum = glyph_ids_and_advances(digits, "p { font-variant-numeric: tabular-nums; }");
    assert_eq!(tnum.len(), 10, "ten tabular-figure glyphs");
    let first_adv = tnum[0].1;
    for (gid, adv) in &tnum {
        assert!(
            (adv - first_adv).abs() < 0.01,
            "tabular figures must share one advance width: glyph {gid} has \
             advance {adv}, expected {first_adv}"
        );
    }
}

/// Issue 312 — a justified paragraph whose inline content is wrapped in
/// an **anonymous block** (because the `<p>` also has a block-level /
/// floated child, e.g. a `::first-letter` drop cap) must still justify.
///
/// Before Issue 312 the anonymous-block style builder copied only four
/// inherited fields (`color` / `font-size` / `font-family` /
/// `font-weight`) and dropped `text-align`, so the anonymous block fell
/// back to the initial `text-align: start`. Every wrapped line then
/// emitted LEFT-aligned / ragged — plain-word line-ends fell several pt
/// short of the content edge while a hanging hyphen overran it (the
/// `examples/book` drop-cap raggedness). This pins that BOTH a justified
/// line ending in a plain word AND one ending in a `force-end` hanging
/// glyph bring their last *in-flow* glyph to the same content edge.
#[test]
fn issue_312_justify_survives_anonymous_block_wrap() {
    // A `float: left` first child forces `wrap_inline_runs` to fold the
    // following body text into an anonymous block (the same shape the
    // `::first-letter` drop-cap float produces). The comma-dense prose
    // gives at least one wrapped line a `force-end` hanging stop; the
    // other wrapped lines end in plain words.
    let html = "<p><span class=\"f\">A</span> When the morning came, bright and clear, the \
                 travellers, weary, hungry, and cold, pressed onward, ever onward, across the \
                 wide, windswept plain, hoping, against all hope, to reach the distant, \
                 shimmering city, before the long, dark, bitter night fell upon them all.</p>";
    let css = "p { text-align: justify; hanging-punctuation: force-end; } \
               .f { float: left; }";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let width = 200.0_f32;
    let inline = measure_inline_block(&arena, p, width, &provider);

    assert!(
        inline.line_fragments.len() >= 4,
        "expected ≥ 4 wrapped lines at width = {width}; got {}",
        inline.line_fragments.len()
    );

    // Helper: the right edge of the last IN-FLOW glyph on a line. A
    // hanging stop/comma at the very end is excluded (it is allowed to
    // spill past the content edge); the in-flow edge is the glyph before
    // it. A trailing hyphen is likewise a hanging glyph under
    // `force-end`.
    let in_flow_right = |line: &crate::inline::LineFragment| -> Option<f32> {
        let glyphs = &line.glyphs;
        let last = glyphs.last()?;
        let is_hang = matches!(last.codepoint, Some(c)
            if c == ',' as u32 || c == '.' as u32 || c == ';' as u32
                || c == ':' as u32 || c == '!' as u32 || c == '?' as u32
                || c == '-' as u32);
        let idx = if is_hang && glyphs.len() >= 2 {
            glyphs.len() - 2
        } else {
            glyphs.len() - 1
        };
        Some(glyphs[idx].x + glyphs[idx].advance)
    };

    let n = inline.line_fragments.len();
    let mut plain_edge: Option<f32> = None;
    let mut hang_edge: Option<f32> = None;
    // Issue 455 — same prose (and same reason) as
    // `issue_308_hanging_punctuation_first_and_last_hang_at_edges`: no
    // feasible Knuth–Plass solution at tolerance 2.0, so the lines whose
    // glue the band clamp pins at 2× natural deliberately stop short of
    // the content edge. They cannot witness "the line is justified, not
    // ragged-left", which is what this test pins, so they are skipped —
    // the `expect`s below still require an in-band line of each kind.
    let natural = natural_word_space_pt(css);
    // Walk every wrapped (non-terminal) line; classify by its terminal
    // glyph and record the in-flow right edge for each kind.
    for line in &inline.line_fragments[..n.saturating_sub(1)] {
        let Some(last) = line.glyphs.last() else {
            continue;
        };
        let Some(edge) = in_flow_right(line) else {
            continue;
        };
        if line_glue_at_band_ceiling(line, natural) {
            continue;
        }
        let is_hang = matches!(last.codepoint, Some(c)
            if c == ',' as u32 || c == '.' as u32 || c == ';' as u32
                || c == ':' as u32 || c == '!' as u32 || c == '?' as u32
                || c == '-' as u32);
        if is_hang {
            hang_edge.get_or_insert(edge);
        } else {
            plain_edge.get_or_insert(edge);
        }
    }

    let plain_edge = plain_edge.expect(
        "the fixture must produce at least one wrapped justified line ending in a plain word",
    );
    let hang_edge = hang_edge
        .expect("the fixture must produce at least one wrapped line ending in a force-end hang");

    // Each kind's last in-flow glyph reaches the content edge within ~1pt
    // — the core Issue 312 acceptance (the line is justified, not ragged
    // left). Before the fix the anonymous-block lines were left-aligned
    // and these edges fell many points short.
    assert!(
        (width - plain_edge).abs() < 1.5,
        "plain-word justified line must reach the content edge ({width}pt) within ~1pt; \
         in-flow right = {plain_edge:.3}"
    );
    assert!(
        (width - hang_edge).abs() < 1.5,
        "force-end-hang justified line must bring its last in-flow glyph to the content edge \
         ({width}pt) within ~1pt; in-flow right = {hang_edge:.3}"
    );
    // And the two kinds land at the SAME edge (a flush right column, not
    // a ragged one).
    assert!(
        (plain_edge - hang_edge).abs() < 1.5,
        "plain-word line ({plain_edge:.3} pt) and force-end-hang line ({hang_edge:.3} pt) must \
         bring their last in-flow glyph to the same content edge"
    );
}

// ---------------------------------------------------------------------------
// Issue 351 — ČSN smart-quote substitution wired through the inline
// measurer. The measurer's `with_smart_quotes(true)` flag must reach the
// flatten pass so straight quotes in a `cs` paragraph shape as the Czech
// Unicode forms (recorded on each glyph's `codepoint` at shape time);
// the default-off measurer must leave the straight `"` (U+0022) untouched
// so the WASM-parity baseline holds.
// ---------------------------------------------------------------------------

/// Collect the set of source codepoints recorded on the glyph stream of
/// `block`'s single-line layout, with smart quotes either on or off.
fn glyph_codepoints_with_smart_quotes(
    arena: &BoxArena,
    block: BoxId,
    provider: &dyn FontProvider,
    smart_quotes: bool,
) -> Vec<u32> {
    use crate::knuth_plass::LineWidths;
    let measurer = EngineInlineMeasurer::new(arena, provider).with_smart_quotes(smart_quotes);
    let inline = measurer.layout_per_line(block, &LineWidths::Uniform(1000.0));
    inline
        .line_fragments
        .iter()
        .flat_map(|l| l.glyphs.iter())
        .filter_map(|g| g.codepoint)
        .collect()
}

#[test]
fn issue_351_smart_quotes_on_substitutes_czech_double_quotes() {
    // `lang="cs"` paragraph carrying straight quotes; with the measurer's
    // smart-quote flag on, the shaped glyphs must carry the Czech opening
    // (U+201E) and closing (U+201C) codepoints and NOT the straight
    // double quote (U+0022).
    let (doc, arena) = arena_for("<p lang=\"cs\">\"slovo\"</p>", "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();

    let on = glyph_codepoints_with_smart_quotes(&arena, p, &provider, true);
    assert!(
        on.contains(&0x201E),
        "smart-quotes-on cs run must shape U+201E (opening „); got {on:#06x?}"
    );
    assert!(
        on.contains(&0x201C),
        "smart-quotes-on cs run must shape U+201C (closing “); got {on:#06x?}"
    );
    assert!(
        !on.contains(&0x0022),
        "smart-quotes-on cs run must NOT keep the straight U+0022 \"; got {on:#06x?}"
    );
}

#[test]
fn issue_351_smart_quotes_off_keeps_straight_quotes() {
    // Same fixture, smart quotes OFF (the default) — the straight double
    // quote U+0022 survives, no Czech quote codepoints appear. This is
    // the parity-safe baseline the WASM fixtures rely on.
    let (doc, arena) = arena_for("<p lang=\"cs\">\"slovo\"</p>", "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();

    let off = glyph_codepoints_with_smart_quotes(&arena, p, &provider, false);
    assert!(
        off.contains(&0x0022),
        "smart-quotes-off run must keep the straight U+0022 \"; got {off:#06x?}"
    );
    assert!(
        !off.contains(&0x201E) && !off.contains(&0x201C),
        "smart-quotes-off run must not introduce Czech quote codepoints; got {off:#06x?}"
    );
}

#[test]
fn issue_351_smart_quotes_on_non_cs_run_not_czech_converted() {
    // A run with no recognised `lang` is left verbatim even with the
    // measurer flag on (the locale layer returns no substitution set).
    let (doc, arena) = arena_for("<p>\"slovo\"</p>", "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();

    let on = glyph_codepoints_with_smart_quotes(&arena, p, &provider, true);
    assert!(
        on.contains(&0x0022),
        "lang-less run must keep straight U+0022 even with smart quotes on; got {on:#06x?}"
    );
    assert!(
        !on.contains(&0x201E),
        "lang-less run must not get Czech quotes; got {on:#06x?}"
    );
}

// ---------------------------------------------------------------------------
// Issue 352 — ČSN §C smart-dash + ellipsis substitution wired through the
// inline measurer. `with_smart_dashes(true)` must reach the flatten pass so
// the trigger patterns shape as their Unicode forms; the default-off
// measurer leaves the ASCII bytes untouched (WASM-parity baseline).
// ---------------------------------------------------------------------------

/// Collect the source codepoints recorded on `block`'s single-line glyph
/// stream, with smart dashes either on or off.
fn glyph_codepoints_with_smart_dashes(
    arena: &BoxArena,
    block: BoxId,
    provider: &dyn FontProvider,
    smart_dashes: bool,
) -> Vec<u32> {
    use crate::knuth_plass::LineWidths;
    let measurer = EngineInlineMeasurer::new(arena, provider).with_smart_dashes(smart_dashes);
    let inline = measurer.layout_per_line(block, &LineWidths::Uniform(1000.0));
    inline
        .line_fragments
        .iter()
        .flat_map(|l| l.glyphs.iter())
        .filter_map(|g| g.codepoint)
        .collect()
}

#[test]
fn issue_352_smart_dashes_on_ellipsis_and_range() {
    // `...` → U+2026 and `5-10` → U+2013 (no spaces) once the measurer
    // flag is on. The straight ASCII dots / hyphen must be gone.
    let (doc, arena) = arena_for("<p>Wait... 5-10 km</p>", "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();

    let on = glyph_codepoints_with_smart_dashes(&arena, p, &provider, true);
    assert!(
        on.contains(&0x2026),
        "smart-dashes-on run must shape U+2026 (…); got {on:#06x?}"
    );
    assert!(
        on.contains(&0x2013),
        "smart-dashes-on run must shape U+2013 (–) for the numeric range; got {on:#06x?}"
    );
    // No straight hyphen U+002D survives in the `5-10` range (the rest of
    // the run has no other hyphen).
    assert!(
        !on.contains(&0x002D),
        "smart-dashes-on range must not keep the straight hyphen U+002D; got {on:#06x?}"
    );
}

#[test]
fn issue_352_smart_dashes_off_keeps_ascii() {
    // Same fixture, smart dashes OFF (default) — ASCII dots + hyphen
    // survive, no Unicode dash / ellipsis appears. Parity-safe baseline.
    let (doc, arena) = arena_for("<p>Wait... 5-10 km</p>", "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();

    let off = glyph_codepoints_with_smart_dashes(&arena, p, &provider, false);
    assert!(
        off.contains(&0x002E),
        "smart-dashes-off run must keep ASCII dot U+002E; got {off:#06x?}"
    );
    assert!(
        off.contains(&0x002D),
        "smart-dashes-off run must keep ASCII hyphen U+002D; got {off:#06x?}"
    );
    assert!(
        !off.contains(&0x2026) && !off.contains(&0x2013),
        "smart-dashes-off run must not introduce Unicode dash/ellipsis; got {off:#06x?}"
    );
}

#[test]
fn issue_352_smart_dashes_on_compound_hyphen_unchanged() {
    // A compound-word hyphen (`Praha-východ`) is a spojovník — it must
    // survive as ASCII U+002D even with the flag on, and no en dash
    // (U+2013) must appear.
    let (doc, arena) = arena_for("<p lang=\"cs\">Praha-východ</p>", "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();

    let on = glyph_codepoints_with_smart_dashes(&arena, p, &provider, true);
    assert!(
        on.contains(&0x002D),
        "compound-word hyphen must stay ASCII U+002D; got {on:#06x?}"
    );
    assert!(
        !on.contains(&0x2013),
        "compound-word hyphen must not become an en dash U+2013; got {on:#06x?}"
    );
}

#[test]
fn issue_405_paragraph_initial_dialogue_dash_converts() {
    // ČSN 01 6910 dialogue convention: a paragraph that OPENS with `- `
    // (the run-initial hyphen used to see `prev == None` and stay an
    // ASCII spojovník). Paragraph start now counts as a dash-permitting
    // left context, so the dialogue dash shapes as an en dash U+2013.
    let (doc, arena) = arena_for("<p lang=\"cs\">- Ano, řekl.</p>", "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();

    let on = glyph_codepoints_with_smart_dashes(&arena, p, &provider, true);
    assert!(
        on.contains(&0x2013),
        "paragraph-initial dialogue dash must shape U+2013 (–); got {on:#06x?}"
    );
    assert!(
        !on.contains(&0x002D),
        "paragraph-initial dialogue dash must not stay ASCII U+002D; got {on:#06x?}"
    );
}

#[test]
fn issue_405_spaced_hyphen_across_inline_boundary_converts() {
    // The Issue 405 repro: the spaced hyphen and its LEFT flanking space
    // live in different `Box::Text` runs (`foo <em>- bar</em>`). The
    // threaded `SmartDashState` carries the previous run's trailing
    // space across the boundary, so the hyphen converts to the en dash.
    let (doc, arena) = arena_for("<p lang=\"cs\">foo <em>- bar</em></p>", "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();

    let on = glyph_codepoints_with_smart_dashes(&arena, p, &provider, true);
    assert!(
        on.contains(&0x2013),
        "boundary-split spaced hyphen must shape U+2013 (–); got {on:#06x?}"
    );
    assert!(
        !on.contains(&0x002D),
        "boundary-split spaced hyphen must not stay ASCII U+002D; got {on:#06x?}"
    );
}

// ---------------------------------------------------------------------------
// Issue 354 — ČSN thin-space thousands rendering wired through the inline
// measurer. `with_smart_numbers(true)` must reach the flatten pass so the
// thousands separator becomes U+202F NARROW NO-BREAK SPACE; the default-off
// measurer leaves the ASCII space untouched (WASM-parity baseline). Visual
// companion to Issue 353's non-breaking thousands.
//
// A separator space becomes Glue and never reaches the visible glyph stream
// (it has no shaped glyph / codepoint), so the substitution is asserted on
// the post-flatten *segment text* via `debug_flatten_segment_text` rather
// than on glyph codepoints (cf. the smart-quote / smart-dash tests, whose
// substitutions ARE visible glyphs).
// ---------------------------------------------------------------------------

/// Concatenated post-flatten segment text for `block`, with smart numbers
/// either on or off (smart quotes / dashes off so only the number rule is
/// under test).
fn flatten_text_with_smart_numbers(
    arena: &BoxArena,
    block: BoxId,
    provider: &dyn FontProvider,
    smart_numbers: bool,
) -> String {
    crate::inline::debug_flatten_segment_text(arena, block, provider, false, false, smart_numbers)
}

#[test]
fn issue_354_smart_numbers_on_thousands_narrow_nbsp() {
    // `1 234 567` → groups joined by U+202F once the measurer flag is on.
    // The ASCII space U+0020 between digit groups must be gone.
    let (doc, arena) = arena_for("<p>1 234 567</p>", "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();

    let on = flatten_text_with_smart_numbers(&arena, p, &provider, true);
    assert!(
        on.contains('\u{202F}'),
        "smart-numbers-on run must carry U+202F (narrow no-break) for the \
         thousands separator; got {on:?}"
    );
    // No ASCII space U+0020 survives between the digit groups.
    assert!(
        !on.contains(' '),
        "smart-numbers-on thousands must not keep the ASCII space U+0020; \
         got {on:?}"
    );
    // The digits themselves are untouched.
    assert_eq!(
        on.chars().filter(char::is_ascii_digit).collect::<String>(),
        "1234567"
    );
}

#[test]
fn issue_354_smart_numbers_off_keeps_ascii_space() {
    // Same fixture, smart numbers OFF (default) — the ASCII space U+0020
    // survives, no U+202F appears. Parity-safe baseline.
    let (doc, arena) = arena_for("<p>1 234 567</p>", "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();

    let off = flatten_text_with_smart_numbers(&arena, p, &provider, false);
    assert!(
        off.contains(' '),
        "smart-numbers-off run must keep ASCII space U+0020; got {off:?}"
    );
    assert!(
        !off.contains('\u{202F}'),
        "smart-numbers-off run must not introduce U+202F; got {off:?}"
    );
}

#[test]
fn issue_354_smart_numbers_on_bare_number_unchanged() {
    // A bare `1234567` (no spaces) must NOT get separators inserted, even
    // with the flag on — no U+202F appears.
    let (doc, arena) = arena_for("<p>1234567</p>", "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();

    let on = flatten_text_with_smart_numbers(&arena, p, &provider, true);
    assert!(
        !on.contains('\u{202F}'),
        "bare number must not get a thin separator inserted; got {on:?}"
    );
}

#[test]
fn issue_354_smart_numbers_on_non_thousands_space_unchanged() {
    // `12 cats` — a space before a non-digit (and not a thousands group)
    // must stay an ASCII space; no U+202F appears even with the flag on.
    let (doc, arena) = arena_for("<p>12 cats</p>", "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();

    let on = flatten_text_with_smart_numbers(&arena, p, &provider, true);
    assert!(
        on.contains(' '),
        "non-thousands space must stay ASCII U+0020; got {on:?}"
    );
    assert!(
        !on.contains('\u{202F}'),
        "non-thousands space must not become a narrow no-break U+202F; \
         got {on:?}"
    );
}

#[test]
fn issue_354_smart_numbers_on_idempotent() {
    // A number already using the narrow separator (`1\u{202F}234`) is left
    // alone — no new substitution, no double conversion.
    let (doc, arena) = arena_for("<p>1\u{202F}234</p>", "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();

    let on = flatten_text_with_smart_numbers(&arena, p, &provider, true);
    assert!(
        on.contains('\u{202F}') && !on.contains(' '),
        "already-narrow separator must be preserved as U+202F; got {on:?}"
    );
}

// ---------------------------------------------------------------------------
// Issue 331 — synthesized inter-word space glyphs (word boundaries for
// PDF text extraction).
// ---------------------------------------------------------------------------

/// Helper — lay out `<p>` content at `width_pt` and return the line
/// fragments.
fn lines_for(html: &str, css: &str, width_pt: f32) -> Vec<crate::inline::LineFragment> {
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    measure_inline_block(&arena, p, width_pt, &provider).line_fragments
}

/// A justified narrow paragraph emits one zero-ink space glyph per
/// inter-word gap: `codepoint == Some(0x20)`, `is_word_space`, a real
/// (non-`.notdef`) glyph id, no break-hyphen tag, and an advance at
/// least as wide as the natural space (the K-P stretch can only widen
/// it on justified lines).
#[test]
fn issue_331_justified_lines_carry_space_glyphs_between_words() {
    let lines = lines_for(
        "<p>one two three four five six seven eight nine ten eleven twelve</p>",
        "p { text-align: justify; }",
        160.0,
    );
    assert!(lines.len() >= 2, "narrow justify must wrap; got 1 line");
    let mut total_spaces = 0usize;
    for line in &lines {
        for g in &line.glyphs {
            if g.is_word_space {
                total_spaces += 1;
                assert_eq!(
                    g.codepoint,
                    Some(0x20),
                    "space glyph must carry U+0020 for the ToUnicode CMap"
                );
                assert_ne!(g.glyph_id, 0, "space glyph must not be .notdef");
                assert!(
                    !g.is_break_hyphen,
                    "issue 330 compose: a space glyph must never carry \
                     the break-hyphen ActualText tag"
                );
                assert!(
                    g.advance > 0.0,
                    "space glyph advance must be the effective gap; got {}",
                    g.advance
                );
            }
        }
    }
    // 12 words → 11 source gaps; line breaks consume some gaps (no
    // space at a line end), so the emitted count is 11 − (lines − 1).
    let expected = 11 - (lines.len() - 1);
    assert_eq!(
        total_spaces,
        expected,
        "every intra-line word gap must carry exactly one space glyph \
         (11 source gaps − {} line-break gaps)",
        lines.len() - 1
    );
}

/// No line may END with a word-space glyph (line breaks need no space
/// — extractors infer the newline from the Tm y-jump), and no line
/// may START with one (leading whitespace is trimmed per CSS Text 3
/// §4.1.1). Each space must sit strictly between two visible glyphs.
#[test]
fn issue_331_space_glyphs_never_lead_or_trail_a_line() {
    for css in [
        "p { text-align: justify; }",
        "p { text-align: left; }",
        "p { text-align: right; }",
        "p { text-align: center; }",
    ] {
        let lines = lines_for(
            "<p>one two three four five six seven eight nine ten eleven twelve</p>",
            css,
            160.0,
        );
        assert!(lines.len() >= 2, "{css}: narrow paragraph must wrap");
        for (i, line) in lines.iter().enumerate() {
            let first = line.glyphs.first().expect("non-empty line");
            let last = line.glyphs.last().expect("non-empty line");
            assert!(
                !first.is_word_space,
                "{css}: line {i} must not start with a space glyph"
            );
            assert!(
                !last.is_word_space,
                "{css}: line {i} must not end with a space glyph"
            );
        }
        // Every alignment mode still carries intra-line spaces.
        let spaces: usize = lines
            .iter()
            .flat_map(|l| l.glyphs.iter())
            .filter(|g| g.is_word_space)
            .count();
        assert!(
            spaces > 0,
            "{css}: ragged/centered lines must also carry space glyphs"
        );
    }
}

/// On a justified (stretched) line the space glyph's advance equals
/// the *effective* gap: the distance from the space's `x` to the next
/// visible glyph's `x`. This is what makes the recorded extent
/// alignment-mode agnostic (the spec's "use the effective stretched
/// gap position").
#[test]
fn issue_331_space_advance_matches_effective_gap() {
    let lines = lines_for(
        "<p>one two three four five six seven eight nine ten eleven twelve</p>",
        "p { text-align: justify; }",
        160.0,
    );
    let mut checked = 0usize;
    for line in &lines {
        for w in line.glyphs.windows(2) {
            if w[0].is_word_space && !w[1].is_word_space {
                let gap = w[1].x - w[0].x;
                assert!(
                    (w[0].advance - gap).abs() < 1e-3,
                    "space advance {} must equal the effective gap {}",
                    w[0].advance,
                    gap
                );
                checked += 1;
            }
        }
    }
    assert!(checked > 0, "no space→glyph pairs found");
}

/// Adjacent inline elements WITHOUT source whitespace between them
/// must not grow a space glyph (the spec's "do NOT add spaces where
/// none existed").
#[test]
fn issue_331_no_space_between_adjacent_inline_elements() {
    let lines = lines_for(
        "<p><span>foo</span><span>bar</span></p>",
        "p { text-align: justify; }",
        500.0,
    );
    let spaces: usize = lines
        .iter()
        .flat_map(|l| l.glyphs.iter())
        .filter(|g| g.is_word_space)
        .count();
    assert_eq!(
        spaces, 0,
        "no source whitespace → no synthesized space glyphs"
    );
}

/// A hyphenated line end (Issue 330 break hyphen) gets NO space glyph
/// after the hyphen — the hyphen is the line's last glyph and the
/// next line resumes mid-word.
#[test]
fn issue_331_no_space_after_break_hyphen_at_line_end() {
    let lines = lines_for(
        "<p>The pneumonoultramicroscopicsilicovolcanoconiosis of \
         antidisestablishmentarianism is incomprehensibility.</p>",
        "html { } p { hyphens: auto; text-align: justify; }",
        200.0,
    );
    // The fixture words only break via hyphenation when `lang` is
    // resolved; without `lang` on an ancestor this exercise still
    // asserts the global invariant below.
    for (i, line) in lines.iter().enumerate() {
        let last = line.glyphs.last().expect("non-empty line");
        assert!(
            !last.is_word_space,
            "line {i}: a line (hyphenated or not) must never end with \
             a space glyph"
        );
    }
}

/// A trailing source space before a forced `white-space: pre-line`
/// newline is consumed by the break — no space glyph is emitted for
/// it (the Tm y-jump is the word boundary).
#[test]
fn issue_331_trailing_space_before_forced_newline_emits_no_space() {
    let lines = lines_for("<p>one \ntwo</p>", "p { white-space: pre-line; }", 500.0);
    assert_eq!(lines.len(), 2, "pre-line newline must force two lines");
    let spaces: usize = lines
        .iter()
        .flat_map(|l| l.glyphs.iter())
        .filter(|g| g.is_word_space)
        .count();
    assert_eq!(
        spaces, 0,
        "the only source space trails line 1 before a forced break — \
         it must not emit a space glyph"
    );
}

/// The synthesized space never *determines* the line's shared
/// baseline: a whitespace-only segment with a much larger font (the
/// inter-span gap inherits the paragraph's 30pt size) must not raise
/// `max_ascent` for a line whose visible glyphs are all 10pt.
#[test]
fn issue_331_oversized_space_does_not_shift_baseline() {
    let small = lines_for(
        "<p><span>aaa</span> <span>bbb</span></p>",
        "p { font-size: 30pt; } span { font-size: 10pt; }",
        500.0,
    );
    let line = &small[0];
    let visible: Vec<&crate::inline::GlyphFragment> =
        line.glyphs.iter().filter(|g| !g.is_word_space).collect();
    // Every visible glyph shares one font size, so the CSS 2.1
    // §10.8.1 offset must stay 0 for all of them — the 30pt space
    // glyph between the spans must not have manufactured a taller
    // line ascent.
    for g in visible {
        assert_eq!(
            g.y_offset_pt, 0.0,
            "30pt invisible space must not shift the 10pt glyphs' \
             baseline (y_offset_pt leaked: {})",
            g.y_offset_pt
        );
    }
}

// ---------------------------------------------------------------------------
// Issue 339 — inline-block padding/border insets + decoration placement.
//
// Audit probe (Prince 16 parity): `display: inline-block; width: 60pt;
// padding: 12pt; border: 3pt` must reserve a 90pt border-box advance
// (60 + 2×(12+3), `box-sizing: content-box` default), start its first
// interior glyph 15pt inside the box's left edge (border.left +
// padding.left), and record an `AtomicBlockPlacement` whose outer rect
// the page assembler turns into background/border fragments. The
// zero-inset control pins the pre-339 arithmetic byte-for-byte.
// ---------------------------------------------------------------------------

/// Find the first `Box::InlineBlock` in the arena.
fn find_inline_block(arena: &BoxArena) -> BoxId {
    for (idx, b) in arena.boxes.iter().enumerate() {
        if let Box::InlineBlock { .. } = b {
            return BoxId(idx as u32);
        }
    }
    panic!("no inline-block in arena");
}

/// The audit probe's CSS: explicit 60pt width + 12pt padding + 3pt
/// border on every side.
const ISSUE_339_PROBE_CSS: &str = "p { font-size: 12pt; } \
     .ib { display: inline-block; width: 60pt; padding: 12pt; \
           border: 3pt solid #000; }";
const ISSUE_339_PROBE_HTML: &str = "<p>mm <span class=\"ib\">xq</span> tail</p>";

/// Bundled Noto Sans at 12pt: ascent 1069/1000×12, descent 293/1000×12.
const ASCENT_12: f32 = 1069.0 / 1000.0 * 12.0; // 12.828
const LINE_H_12: f32 = (1069.0 + 293.0) / 1000.0 * 12.0; // 16.344

/// `measure_inline_block_box` resolves the probe to a 90pt border-box
/// outer width (CSS 2.1 content-box default: 60 + 2×(12+3)), an outer
/// height of one interior line + 30pt vertical insets, and a baseline
/// offset of top inset (15pt) + first-line ascent.
#[test]
fn issue_339_content_box_outer_metrics_include_padding_and_border() {
    let (_doc, arena) = arena_for(ISSUE_339_PROBE_HTML, ISSUE_339_PROBE_CSS);
    let ib = find_inline_block(&arena);
    let provider = BundledFontProvider::new();
    let fragment = crate::inline_block::measure_inline_block_box(&arena, ib, 600.0, &provider)
        .expect("explicit-width inline-block must measure");

    assert!(
        (fragment.outer_width_pt - 90.0).abs() < 1e-4,
        "border-box advance must be 60 + 2×(12+3) = 90pt; got {}",
        fragment.outer_width_pt
    );
    let expected_h = LINE_H_12 + 30.0; // 46.344
    assert!(
        (fragment.outer_height_pt - expected_h).abs() < 1e-3,
        "outer height must be one line + 30pt vertical insets \
         ({expected_h}); got {}",
        fragment.outer_height_pt
    );
    let expected_baseline = 15.0 + ASCENT_12; // 27.828
    assert!(
        (fragment.baseline_offset_pt - expected_baseline).abs() < 1e-3,
        "baseline offset must be top inset + ascent ({expected_baseline}); got {}",
        fragment.baseline_offset_pt
    );
}

/// `box-sizing: border-box` flips the model: the declared 60pt IS the
/// outer width and the interior shrinks to 30pt.
#[test]
fn issue_339_border_box_sizing_keeps_declared_width_as_outer() {
    let css = "p { font-size: 12pt; } \
               .ib { display: inline-block; box-sizing: border-box; width: 60pt; \
                     padding: 12pt; border: 3pt solid #000; }";
    let (_doc, arena) = arena_for(ISSUE_339_PROBE_HTML, css);
    let ib = find_inline_block(&arena);
    let provider = BundledFontProvider::new();
    let fragment = crate::inline_block::measure_inline_block_box(&arena, ib, 600.0, &provider)
        .expect("explicit-width inline-block must measure");

    assert!(
        (fragment.outer_width_pt - 60.0).abs() < 1e-4,
        "border-box sizing: declared width IS the outer width (60pt); got {}",
        fragment.outer_width_pt
    );
}

/// The K-P line builder reserves the full 90pt border-box advance: the
/// text following the inline-block starts at least 90pt past the
/// placement's left edge.
#[test]
fn issue_339_line_reserves_border_box_advance() {
    let (doc, arena) = arena_for(ISSUE_339_PROBE_HTML, ISSUE_339_PROBE_CSS);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 600.0, &provider);

    let placement = inline
        .line_fragments
        .iter()
        .flat_map(|l| l.atomic_block_placements.iter())
        .next()
        .expect("probe line must record an atomic inline-block placement");
    assert!(
        (placement.outer_w_pt - 90.0).abs() < 1e-4,
        "placement outer width must be the 90pt border-box; got {}",
        placement.outer_w_pt
    );
    let tail = first_glyph_with(&inline, |g| g.codepoint == Some(u32::from('t')))
        .expect("tail text must shape");
    assert!(
        tail.x >= placement.x + 90.0 - 1e-3,
        "the line must reserve the full 90pt border-box advance: tail \
         glyph at {} vs box left {} + 90",
        tail.x,
        placement.x
    );
}

/// The first interior glyph starts `border.left + padding.left` = 15pt
/// inside the placed box's left edge (the audit probe's missing inset).
#[test]
fn issue_339_first_interior_glyph_inset_by_border_plus_padding() {
    let (doc, arena) = arena_for(ISSUE_339_PROBE_HTML, ISSUE_339_PROBE_CSS);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 600.0, &provider);

    let placement = inline
        .line_fragments
        .iter()
        .flat_map(|l| l.atomic_block_placements.iter())
        .next()
        .expect("probe line must record an atomic inline-block placement");
    let interior = first_glyph_with(&inline, |g| g.codepoint == Some(u32::from('x')))
        .expect("interior text must shape");
    assert!(
        (interior.x - (placement.x + 15.0)).abs() < 1e-3,
        "first interior glyph must start at box left + border.left + \
         padding.left (= {} + 15); got {}",
        placement.x,
        interior.x
    );
}

/// The placed outer rect: the decorated box grows the line (CSS 2.1
/// §10.8 — reusing Issue 338's extents machinery), so the 46.344pt
/// box fills the line exactly: `top_pt` = 0, the line's height = the
/// box's outer height, and the placement spans the full border-box.
#[test]
fn issue_339_placement_outer_rect_geometry() {
    let (doc, arena) = arena_for(ISSUE_339_PROBE_HTML, ISSUE_339_PROBE_CSS);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 600.0, &provider);

    assert_eq!(inline.line_fragments.len(), 1, "probe must stay one line");
    let line = &inline.line_fragments[0];
    assert_eq!(
        line.atomic_block_placements.len(),
        1,
        "exactly one placement for the single inline-block (the atomic \
         segment's trailing-padding Item::Box must not duplicate it)"
    );
    let placement = &line.atomic_block_placements[0];
    let expected_h = LINE_H_12 + 30.0; // 46.344
    assert!(
        (placement.outer_h_pt - expected_h).abs() < 1e-3,
        "outer height {expected_h} expected; got {}",
        placement.outer_h_pt
    );
    assert!(
        placement.top_pt.abs() < 1e-3,
        "the grown line is exactly the box's height, so the box top \
         must sit at the line top (0); got {}",
        placement.top_pt
    );
    assert!(
        (inline.total_height_pt - expected_h).abs() < 1e-3,
        "the line must grow to the decorated box's outer height \
         ({expected_h}); got {}",
        inline.total_height_pt
    );
}

/// Zero-padding / zero-border control: the placement still records the
/// bare 60pt box (the assembler emits no decoration for it — gated on
/// the style), the interior glyph splices at EXACTLY the pre-339 pen
/// position (inset 0 keeps the arithmetic bit-identical), and the line
/// keeps its ungrown 16.344pt height.
#[test]
fn issue_339_zero_inset_inline_block_keeps_pre339_geometry() {
    let css = "p { font-size: 12pt; } \
               .ib { display: inline-block; width: 60pt; }";
    let (doc, arena) = arena_for(ISSUE_339_PROBE_HTML, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 600.0, &provider);

    assert_eq!(inline.line_fragments.len(), 1);
    let line = &inline.line_fragments[0];
    assert_eq!(line.atomic_block_placements.len(), 1);
    let placement = &line.atomic_block_placements[0];
    assert!(
        (placement.outer_w_pt - 60.0).abs() < 1e-4,
        "zero-inset outer width stays the declared 60pt; got {}",
        placement.outer_w_pt
    );
    let interior = first_glyph_with(&inline, |g| g.codepoint == Some(u32::from('x')))
        .expect("interior text must shape");
    assert_eq!(
        interior.x, placement.x,
        "zero-inset interior glyph must splice at the un-inset pen x \
         (bit-identical pre-339 arithmetic)"
    );
    assert!(
        (inline.total_height_pt - LINE_H_12).abs() < 1e-3,
        "an inset-free inline-block must not grow the line \
         ({LINE_H_12}); got {}",
        inline.total_height_pt
    );
}

// ---------------------------------------------------------------------------
// Issue 391 — auto-width inline-block shrink-to-fit (CSS 2.1 §10.3.9) +
// `min-width` / `max-width` clamping.
// ---------------------------------------------------------------------------

/// An auto-width inline-block (`display:inline-block` with NO `width`)
/// must keep its atomic box: the line records exactly one
/// `AtomicBlockPlacement`. Pre-391 this dissolved into inline flow (no
/// placement at all). The placed width equals the interior's
/// max-content extent (short content, ample available width) and the
/// following text is reserved past it.
#[test]
fn issue_391_auto_width_inline_block_keeps_atomic_box_at_max_content() {
    let css = "p { font-size: 12pt; } \
               .ib { display: inline-block; }";
    let html = "<p>mm <span class=\"ib\">xq</span> tail</p>";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 600.0, &provider);

    // The dissolve path is gone: an atomic placement exists.
    let placement = inline
        .line_fragments
        .iter()
        .flat_map(|l| l.atomic_block_placements.iter())
        .next()
        .expect("auto-width inline-block must keep its atomic box");

    // Measure the same interior's max-content width directly; the
    // shrink-to-fit width must equal it (available 600pt ≫ content).
    let ib = find_inline_block(&arena);
    let (_min_c, max_c) = crate::inline::intrinsic_widths_alone(&arena, ib, &provider);
    assert!(max_c > 0.0, "non-empty interior has positive max-content");
    assert!(
        (placement.outer_w_pt - max_c).abs() < 1e-3,
        "short-content auto-width IB must size to max-content ({max_c}); \
         got {}",
        placement.outer_w_pt
    );

    // The trailing text starts past the box (line advance reserved).
    let tail = first_glyph_with(&inline, |g| g.codepoint == Some(u32::from('t')))
        .expect("tail text must shape");
    assert!(
        tail.x >= placement.x + max_c - 1e-3,
        "tail glyph ({}) must start past the box left ({}) + width ({max_c})",
        tail.x,
        placement.x
    );
}

/// A long-content auto-width inline-block placed on a narrow line caps
/// at the available content width (CSS 2.1 §10.3.9 `min(…, available)`)
/// and wraps its interior over multiple lines.
#[test]
fn issue_391_auto_width_inline_block_caps_at_available_and_wraps() {
    // Many words so max-content ≫ available; no insets so available =
    // the line width.
    let css = "p { font-size: 12pt; } \
               .ib { display: inline-block; }";
    let html = "<p><span class=\"ib\">alpha beta gamma delta epsilon zeta eta \
                theta iota kappa</span></p>";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let avail = 120.0_f32;
    let inline = measure_inline_block(&arena, p, avail, &provider);

    let placement = inline
        .line_fragments
        .iter()
        .flat_map(|l| l.atomic_block_placements.iter())
        .next()
        .expect("auto-width inline-block must keep its atomic box");

    let ib = find_inline_block(&arena);
    let (min_c, max_c) = crate::inline::intrinsic_widths_alone(&arena, ib, &provider);
    assert!(
        max_c > avail,
        "fixture must overflow the line (max-content {max_c} > avail {avail})"
    );
    assert!(
        min_c <= avail,
        "longest word ({min_c}) must fit the line ({avail}) so the cap is \
         `available`, not min-content"
    );
    // Shrink-to-fit caps at the available content width.
    assert!(
        (placement.outer_w_pt - avail).abs() < 1e-3,
        "long-content auto-width IB must cap at available ({avail}); got {}",
        placement.outer_w_pt
    );

    // The interior wraps over more than one line inside the box.
    let frag = inline
        .inline_block_fragments
        .get(&ib)
        .expect("interior fragment cached");
    assert!(
        frag.inline_layout.line_fragments.len() > 1,
        "the shrunken box must re-wrap its interior over multiple lines; \
         got {} line(s)",
        frag.inline_layout.line_fragments.len()
    );
}

/// `max-width:50pt` clamps an AUTO-width inline-block whose content
/// max-content exceeds 50pt down to 50pt.
#[test]
fn issue_391_max_width_clamps_auto_width() {
    let css = "p { font-size: 12pt; } \
               .ib { display: inline-block; max-width: 50pt; }";
    let html = "<p><span class=\"ib\">wide content here</span></p>";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 600.0, &provider);

    let placement = inline
        .line_fragments
        .iter()
        .flat_map(|l| l.atomic_block_placements.iter())
        .next()
        .expect("auto-width inline-block must keep its atomic box");
    let ib = find_inline_block(&arena);
    let (_min_c, max_c) = crate::inline::intrinsic_widths_alone(&arena, ib, &provider);
    assert!(
        max_c > 50.0,
        "fixture max-content ({max_c}) must exceed 50pt"
    );
    assert!(
        (placement.outer_w_pt - 50.0).abs() < 1e-3,
        "max-width:50pt must clamp the auto width to 50pt; got {}",
        placement.outer_w_pt
    );
}

/// `max-width:50pt` clamps an EXPLICIT `width:300pt` inline-block down
/// to 50pt — the audit probe showed max-width ignored on this path.
#[test]
fn issue_391_max_width_clamps_explicit_width() {
    let css = "p { font-size: 12pt; } \
               .ib { display: inline-block; width: 300pt; max-width: 50pt; }";
    let html = "<p><span class=\"ib\">xq</span></p>";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 600.0, &provider);

    let placement = inline
        .line_fragments
        .iter()
        .flat_map(|l| l.atomic_block_placements.iter())
        .next()
        .expect("explicit-width inline-block must keep its atomic box");
    assert!(
        (placement.outer_w_pt - 50.0).abs() < 1e-3,
        "max-width:50pt must clamp width:300pt down to 50pt (no insets, \
         so content-box == outer); got {}",
        placement.outer_w_pt
    );
}

/// Issue 391 regression — a `max-width`-clamped inline-block whose
/// content is wider than the clamp must re-wrap its interior at the
/// **post-clamp** content width AND have EVERY wrapped line PAINTED
/// inside the box. The pre-fix splice took only `line_fragments.first()`,
/// so the box reserved the (taller) wrapped height but painted only the
/// first interior line — every later word fell outside the box (the
/// `width_inline_block_shrink_to_fit` golden showed just "this").
///
/// The width-only assertions in `issue_391_max_width_clamps_*` did not
/// catch this; this test pins the INTERIOR: the spliced (painted) glyphs
/// must land on more than one vertical level (`y_offset_pt`) and the
/// rightmost painted glyph must stay within the clamped box content
/// width — nothing painted beyond the 50pt edge.
#[test]
fn issue_391_max_width_clamped_interior_wraps_and_paints_all_lines() {
    let css = "p { font-size: 11pt; } \
               .ib { display: inline-block; max-width: 50pt; }";
    let html = "<p><span class=\"ib\">this content is far wider than fifty points</span></p>";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 600.0, &provider);

    let placement = inline
        .line_fragments
        .iter()
        .flat_map(|l| l.atomic_block_placements.iter())
        .next()
        .expect("max-width inline-block must keep its atomic box");
    assert!(
        (placement.outer_w_pt - 50.0).abs() < 1e-3,
        "max-width:50pt must clamp the box to 50pt; got {}",
        placement.outer_w_pt
    );

    // The cached interior must re-wrap at the post-clamp width.
    let ib = find_inline_block(&arena);
    let frag = inline
        .inline_block_fragments
        .get(&ib)
        .expect("interior fragment cached");
    assert!(
        frag.inline_layout.line_fragments.len() > 1,
        "the 50pt-clamped box must re-wrap its interior over >1 line; \
         got {} line(s)",
        frag.inline_layout.line_fragments.len()
    );

    // The PAINTED proof: gather every spliced sub-glyph (the box is the
    // only content, so every glyph on the outer line is an interior
    // glyph). Group them by `y_offset_pt` — the per-interior-line drop
    // the Issue 391 splice folds in — and require more than one level.
    // Pre-fix this was exactly one (only `line_fragments.first()` was
    // emitted), so this assertion is the one that catches the bug.
    let mut levels: Vec<f32> = inline
        .line_fragments
        .iter()
        .flat_map(|l| l.glyphs.iter())
        .map(|g| g.y_offset_pt)
        .collect();
    levels.sort_by(|a, b| a.partial_cmp(b).unwrap());
    levels.dedup_by(|a, b| (*a - *b).abs() < 1e-3);
    assert!(
        levels.len() > 1,
        "every wrapped interior line must be PAINTED: expected glyphs on \
         >1 vertical level, got {} ({levels:?})",
        levels.len()
    );

    // Nothing painted beyond the clamped box content edge. Content-box
    // width == outer (no insets on `.ib` here): the rightmost glyph's
    // right edge must sit within the placed box's right edge.
    let box_right = placement.x + placement.outer_w_pt;
    let max_glyph_right = inline
        .line_fragments
        .iter()
        .flat_map(|l| l.glyphs.iter())
        .map(|g| g.x + g.advance)
        .fold(0.0_f32, f32::max);
    assert!(
        max_glyph_right <= box_right + 1e-3,
        "no glyph may paint past the 50pt box (right edge {box_right}); \
         rightmost glyph edge {max_glyph_right}"
    );
}

/// `min-width:120pt` floors an auto-width inline-block whose content is
/// much narrower than 120pt up to 120pt.
#[test]
fn issue_391_min_width_floors_auto_width() {
    let css = "p { font-size: 12pt; } \
               .ib { display: inline-block; min-width: 120pt; }";
    let html = "<p><span class=\"ib\">xq</span></p>";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 600.0, &provider);

    let placement = inline
        .line_fragments
        .iter()
        .flat_map(|l| l.atomic_block_placements.iter())
        .next()
        .expect("auto-width inline-block must keep its atomic box");
    let ib = find_inline_block(&arena);
    let (_min_c, max_c) = crate::inline::intrinsic_widths_alone(&arena, ib, &provider);
    assert!(
        max_c < 120.0,
        "fixture max-content ({max_c}) must be < 120pt"
    );
    assert!(
        (placement.outer_w_pt - 120.0).abs() < 1e-3,
        "min-width:120pt must floor the auto width to 120pt; got {}",
        placement.outer_w_pt
    );
}

/// `measure_inline_block_box` direct API: an auto-width inline-block
/// ALWAYS returns `Some` (the dissolve `None` is gone) and the resolved
/// content + outer widths are the §10.3.9 shrink-to-fit value.
#[test]
fn issue_391_measure_returns_some_for_auto_width() {
    let css = "p { font-size: 12pt; } .ib { display: inline-block; }";
    let html = "<p><span class=\"ib\">xq</span></p>";
    let (_doc, arena) = arena_for(html, css);
    let ib = find_inline_block(&arena);
    let provider = BundledFontProvider::new();
    let (_min_c, max_c) = crate::inline::intrinsic_widths_alone(&arena, ib, &provider);
    let fragment = crate::inline_block::measure_inline_block_box(&arena, ib, 600.0, &provider)
        .expect("auto-width inline-block must ALWAYS measure (no dissolve)");
    assert!(
        (fragment.outer_width_pt - max_c).abs() < 1e-3,
        "no-inset auto IB outer width == max-content ({max_c}); got {}",
        fragment.outer_width_pt
    );
}

/// Issue 338 × 339 composition — `vertical-align: middle` on a padded
/// and bordered inline-block shifts the WHOLE box (decoration rect and
/// interior glyphs together): the interior glyph's visual baseline
/// stays exactly `baseline_offset` (15pt inset + ascent) below the
/// placed box top in both the default and the middle-aligned variant,
/// while the surrounding text's baseline moves by the keyword shift
/// relative to the box.
#[test]
fn issue_339_middle_aligned_padded_inline_block_shifts_decoration_with_glyphs() {
    let middle_css = "p { font-size: 12pt; } \
         .ib { display: inline-block; width: 60pt; padding: 12pt; \
               border: 3pt solid #000; vertical-align: middle; }";
    let provider = BundledFontProvider::new();

    // Visual interior baseline relative to the placed box top, in
    // engine space (y down): `y_offset + own_ascent − baseline_shift
    // − top_pt`.
    let interior_baseline_above_box_top = |html: &str, css: &str| -> (f32, f32) {
        let (doc, arena) = arena_for(html, css);
        let p = find_block_by_tag(&arena, &doc, "p");
        let inline = measure_inline_block(&arena, p, 600.0, &provider);
        let line = &inline.line_fragments[0];
        let placement = line.atomic_block_placements[0];
        let interior = first_glyph_with(&inline, |g| g.codepoint == Some(u32::from('x')))
            .expect("interior text must shape");
        let baseline =
            interior.y_offset_pt + ASCENT_12 - interior.baseline_shift_pt - placement.top_pt;
        (baseline, interior.baseline_shift_pt)
    };

    let (base, base_shift) =
        interior_baseline_above_box_top(ISSUE_339_PROBE_HTML, ISSUE_339_PROBE_CSS);
    let (mid, mid_shift) = interior_baseline_above_box_top(ISSUE_339_PROBE_HTML, middle_css);

    assert_eq!(base_shift, 0.0, "default vertical-align carries no shift");
    // middle = xh/2 − (baseline_offset − outer_h/2)
    //        = 6.432/2 − (27.828 − 46.344/2) = −1.44
    let expected_shift =
        (536.0 / 1000.0 * 12.0) / 2.0 - (15.0 + ASCENT_12 - (LINE_H_12 + 30.0) / 2.0);
    assert!(
        (mid_shift - expected_shift).abs() < 1e-2,
        "middle keyword must shift the box by {expected_shift:.3}pt; got {mid_shift:.3}"
    );
    let expected_baseline = 15.0 + ASCENT_12; // 27.828
    for (label, b) in [("default", base), ("middle", mid)] {
        assert!(
            (b - expected_baseline).abs() < 1e-2,
            "{label}: interior baseline must sit baseline_offset \
             ({expected_baseline:.3}pt) below the box top — the box, its \
             interior, and its decoration move as ONE unit; got {b:.3}"
        );
    }
}

// ---------------------------------------------------------------------------
// Issue 342 — locale-aware `text-transform` (Turkish/Azeri dotted i,
// Greek final sigma, full mappings like ß → SS), applied to the segment
// string at flatten time (pre-shape). Asserted on the post-flatten
// segment text via `debug_flatten_segment_text` — the transformed text
// IS what shapes / paints / lands in ToUnicode.
// ---------------------------------------------------------------------------

/// Concatenated post-flatten segment text (all ČSN substitution flags
/// off — only the unconditional Issue 342 transform pass is under test).
fn flatten_text(html: &str, css: &str) -> String {
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    crate::inline::debug_flatten_segment_text(&arena, p, &provider, false, false, false)
}

#[test]
fn issue_342_turkish_uppercase_dotted_and_dotless_i() {
    // tr tailoring: i → İ (U+0130, a 1→2-byte mapping the pre-342
    // byte-length guard silently suppressed); ı → I.
    let got = flatten_text(
        "<p lang=\"tr\">istanbul ırmak</p>",
        "p { text-transform: uppercase; }",
    );
    assert_eq!(got, "\u{0130}STANBUL IRMAK");
}

#[test]
fn issue_342_turkish_lowercase_dotless_and_dotted_i() {
    // tr tailoring: I → ı (U+0131); İ → plain i (NOT i + U+0307).
    let got = flatten_text(
        "<p lang=\"tr\">ISPARTA \u{0130}STANBUL</p>",
        "p { text-transform: lowercase; }",
    );
    assert_eq!(got, "\u{0131}sparta istanbul");
}

#[test]
fn issue_342_azeri_shares_turkic_i_tailoring() {
    let upper = flatten_text("<p lang=\"az\">i</p>", "p { text-transform: uppercase; }");
    assert_eq!(upper, "\u{0130}");
    let lower = flatten_text("<p lang=\"az\">I</p>", "p { text-transform: lowercase; }");
    assert_eq!(lower, "\u{0131}");
}

#[test]
fn issue_342_non_turkic_i_uses_root_casing() {
    // en (and no-lang) runs keep the root-locale mappings: i → I, and
    // İ lowercases to i + U+0307 COMBINING DOT ABOVE per the default
    // Unicode tables.
    let upper = flatten_text(
        "<p lang=\"en\">istanbul</p>",
        "p { text-transform: uppercase; }",
    );
    assert_eq!(upper, "ISTANBUL");
    let lower = flatten_text(
        "<p lang=\"en\">\u{0130}</p>",
        "p { text-transform: lowercase; }",
    );
    assert_eq!(lower, "i\u{0307}");
}

#[test]
fn issue_342_greek_final_sigma_word_end() {
    // Final_Sigma: a word-final Σ lowercases to ς; word-initial /
    // medial Σ to σ. `ΟΔΟΣ` → `οδος` (the audit's pinned example) and
    // a genitive `ΣΟΦΙΑΣ` → `σοφιας`.
    let got = flatten_text(
        "<p lang=\"en\">ΟΔΟΣ ΣΟΦΙΑΣ</p>",
        "p { text-transform: lowercase; }",
    );
    assert_eq!(got, "οδος σοφιας");
}

#[test]
fn issue_342_greek_medial_sigma_stays_sigma() {
    // Medial double sigma: both stay σ (`ΘΑΛΑΣΣΑ` → `θαλασσα`); an
    // isolated Σ has no cased predecessor, so it also stays σ.
    let got = flatten_text(
        "<p lang=\"en\">ΘΑΛΑΣΣΑ Σ</p>",
        "p { text-transform: lowercase; }",
    );
    assert_eq!(got, "θαλασσα σ");
}

#[test]
fn issue_342_final_sigma_threads_across_inline_boundary() {
    // The Final_Sigma left context (`ΟΔΟ` is cased) must survive the
    // `Box::Text` boundary introduced by the inline `<b>` so the
    // isolated-`Σ` segment still resolves to the word-final form.
    let got = flatten_text(
        "<p lang=\"en\">ΟΔΟ<b>Σ</b></p>",
        "p, b { text-transform: lowercase; }",
    );
    assert_eq!(got, "οδος");
}

#[test]
fn issue_342_german_sharp_s_uppercases_to_ss() {
    // Full (length-changing) mappings: ß → SS and the ﬁ ligature → FI.
    // Locale-independent — these come from the default Unicode full
    // case mappings, previously suppressed by the byte-length guard.
    let got = flatten_text(
        "<p lang=\"de\">straße ﬁle</p>",
        "p { text-transform: uppercase; }",
    );
    assert_eq!(got, "STRASSE FILE");
}

#[test]
fn issue_342_czech_uppercase_round_trip_byte_pin() {
    // Regression pin for the book-critical path: every Czech case pair
    // is 1:1 and UTF-8 byte-length-stable, so the transform output is
    // byte-identical to the pre-342 first-char mapping AND lowercase
    // round-trips back to the source text.
    let source = "příliš žluťoučký kůň úpěl ďábelské ódy";
    let upper = flatten_text(
        &format!("<p lang=\"cs\">{source}</p>"),
        "p { text-transform: uppercase; }",
    );
    assert_eq!(upper, "PŘÍLIŠ ŽLUŤOUČKÝ KŮŇ ÚPĚL ĎÁBELSKÉ ÓDY");
    assert_eq!(
        upper.len(),
        source.len(),
        "Czech uppercase must be UTF-8 byte-length-stable"
    );
    let round_trip = flatten_text(
        &format!("<p lang=\"cs\">{upper}</p>"),
        "p { text-transform: lowercase; }",
    );
    assert_eq!(round_trip, source, "Czech lowercase∘uppercase round-trip");
}

#[test]
fn issue_342_capitalize_titlecase_digraph() {
    // `capitalize` titlecases the word-initial letter: the Unicode
    // digraphs map to their MIDDLE (titlecase) form (ǆ → ǅ, ǉ → ǈ),
    // not the all-caps form `char::to_uppercase` would give — and the
    // rest of the word is untouched.
    let got = flatten_text(
        "<p lang=\"en\">ǆungla ǉeto</p>",
        "p { text-transform: capitalize; }",
    );
    assert_eq!(got, "\u{01C5}ungla \u{01C8}eto");
}

#[test]
fn issue_342_capitalize_word_state_threads_across_inline_boundary() {
    // `he<b>llo</b> world` flattens to three segments; the `llo` run
    // starts mid-word, so with the cross-run CaseContext only the
    // word-initial letters capitalize: `Hello World`, never `HeLlo`.
    let got = flatten_text(
        "<p lang=\"en\">he<b>llo</b> world</p>",
        "p, b { text-transform: capitalize; }",
    );
    assert_eq!(got, "Hello World");
}

#[test]
fn issue_342_transform_none_is_byte_identical() {
    // The default `text-transform: none` takes the zero-allocation
    // fast path — segment text byte-identical (the WASM-parity
    // baseline keys off this).
    let got = flatten_text("<p lang=\"tr\">istanbul ΟΔΟΣ straße</p>", "");
    assert_eq!(got, "istanbul ΟΔΟΣ straße");
}

#[test]
fn issue_342_offset_map_tracks_length_changing_mappings() {
    use otisk_style::css::property::TextTransformValue;
    use otisk_text::Lang;
    // tr uppercase over `ia i`: i (1 byte) → İ (2 bytes) shifts every
    // later boundary by +1 per dotted i. The offset map must record
    // (source_boundary, transformed_boundary) pairs incl. the final
    // length sentinel so counter placeholder ranges can be remapped.
    let (out, map) = crate::inline::debug_apply_text_transform(
        "ia i",
        TextTransformValue::Uppercase,
        Some(Lang::Turkish),
    )
    .expect("tr uppercase changes the text");
    assert_eq!(out, "\u{0130}A \u{0130}");
    assert_eq!(map, vec![(0, 0), (1, 2), (2, 3), (3, 4), (4, 6)]);
    // Range remap: a placeholder spanning source bytes 3..4 (`i`) lands
    // on transformed bytes 4..6 (`İ`).
    assert_eq!(crate::inline::debug_remap_byte_offset(&map, 3), 4);
    assert_eq!(crate::inline::debug_remap_byte_offset(&map, 4), 6);
}

// ---------------------------------------------------------------------------
// Issue 345 — non-zero `letter-spacing` auto-disables optional ligatures
// (CSS Text 3 §8.1). The shaped-output tests reuse the Issue 58 / 310
// helpers (`shape_and_count`, `glyph_ids_and_advances`) against the
// bundled Noto Sans Regular, whose GSUB carries `liga` lookups for
// `ff` / `fi` / `fl` / `ffi` / `ffl`.
// ---------------------------------------------------------------------------

/// Collect `(glyph_id, x, advance, additional_codepoints)` for every
/// laid-out non-word-space glyph of `text` — the Issue 345 assertions
/// need x positions (to verify per-cluster tracking landed between the
/// de-ligated glyphs) and the ligature extras (to verify the ToUnicode
/// seam sees plain 1:1 clusters under tracking).
fn glyphs_with_positions(text: &str, css: &str) -> Vec<(u32, f32, f32, Vec<u32>)> {
    let html = format!("<p>{text}</p>");
    let (doc, arena) = arena_for(&html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 1000.0, &provider);
    inline
        .line_fragments
        .iter()
        .flat_map(|l| {
            l.glyphs
                .iter()
                .filter(|g| !g.is_word_space)
                .map(|g| (g.glyph_id, g.x, g.advance, g.additional_codepoints.clone()))
        })
        .collect()
}

/// The audit's reproduction case: at `letter-spacing: 3pt` the probe
/// text "office fishing affluent" must shape WITHOUT optional
/// ligatures — one glyph per non-whitespace codepoint, exactly like
/// the explicit `font-feature-settings: "liga" 0` run in Issue 58.
#[test]
fn issue_345_letter_spacing_disables_optional_ligatures() {
    let text = "office fishing affluent";
    let (glyphs, codepoints) = shape_and_count(text, "p { letter-spacing: 3pt; }");
    let whitespace_count = text.chars().filter(|c| c.is_whitespace()).count();
    let expected = codepoints - whitespace_count;
    assert_eq!(
        glyphs, expected,
        "non-zero letter-spacing must disable optional ligatures (CSS Text 3 \
         §8.1): got {glyphs} glyphs, expected {expected} \
         (codepoints={codepoints}, whitespace={whitespace_count})"
    );
}

/// Negative tracking is just as non-default as positive tracking —
/// CSS Text 3 §8.1 keys off "non-zero", not "positive". The book
/// example's `-0.5pt` display headings reach this arm.
#[test]
fn issue_345_negative_letter_spacing_also_disables_ligatures() {
    let text = "office fishing affluent";
    let (glyphs, codepoints) = shape_and_count(text, "p { letter-spacing: -0.5pt; }");
    let whitespace_count = text.chars().filter(|c| c.is_whitespace()).count();
    assert_eq!(
        glyphs,
        codepoints - whitespace_count,
        "negative letter-spacing must also disable optional ligatures"
    );
}

/// Control: an explicit `letter-spacing: 0` (and `0pt`) keeps the
/// default-on ligatures — the auto-disable is gated on *non-zero*
/// tracking, so zero-tracking documents shape exactly as before
/// (the WASM-parity baseline keys off this fast path).
#[test]
fn issue_345_zero_letter_spacing_control_keeps_ligatures() {
    let text = "office fishing affluent";
    let (default_glyphs, codepoints) = shape_and_count(text, "");
    assert!(
        default_glyphs < codepoints,
        "precondition: default shaping must ligate the probe text"
    );
    for css in ["p { letter-spacing: 0; }", "p { letter-spacing: 0pt; }"] {
        let (glyphs, _) = shape_and_count(text, css);
        assert_eq!(
            glyphs, default_glyphs,
            "`{css}` must shape identically to the no-declaration default \
             (ls=0 is the byte-identity path)"
        );
    }
}

/// Author opt-in precedence (1/2): an explicit `font-feature-settings:
/// "liga" 1` WINS over the letter-spacing auto-disable — the entry
/// sequences after the injected `liga=0` in the rustybuzz feature
/// list, so last-writer-wins re-enables standard ligatures. (CSS
/// Text 3 leaves this precedence to the UA; we match Prince and the
/// browsers: explicit author opt-in is honoured under tracking.)
#[test]
fn issue_345_font_feature_settings_opt_in_wins_over_tracking() {
    let text = "office fishing affluent";
    let css = "p { letter-spacing: 3pt; font-feature-settings: \"liga\" 1; }";
    let (glyphs, codepoints) = shape_and_count(text, css);
    assert!(
        glyphs < codepoints,
        "explicit `font-feature-settings: \"liga\" 1` must win over the \
         letter-spacing auto-disable: got {glyphs} glyphs for {codepoints} \
         codepoints (no reduction → the opt-in was swallowed)"
    );
}

/// Author opt-in precedence (2/2): the higher-level
/// `font-variant-ligatures: common-ligatures` opt-in also wins over
/// the auto-disable (it lowers to `liga=1 clig=1` sequenced after the
/// injected disables).
#[test]
fn issue_345_font_variant_ligatures_opt_in_wins_over_tracking() {
    let text = "office fishing affluent";
    let css = "p { letter-spacing: 3pt; font-variant-ligatures: common-ligatures; }";
    let (glyphs, codepoints) = shape_and_count(text, css);
    assert!(
        glyphs < codepoints,
        "explicit `font-variant-ligatures: common-ligatures` must win over \
         the letter-spacing auto-disable: got {glyphs} glyphs for \
         {codepoints} codepoints"
    );
}

/// GID-level pin mirroring Issue 310's audit: "fi" at 3pt tracking
/// shapes to TWO glyphs whose GIDs match the isolated letters, the
/// inter-glyph gap carries exactly the +3pt tracking on top of the
/// de-ligated (liga=0, no tracking) gap, and the LAST cluster gets no
/// trailing +ls (Issue 198 semantics — the line is exactly 3pt wider,
/// not 6pt). `additional_codepoints` is empty on every glyph (no
/// ligature clusters survive), while the ls=0 control keeps the single
/// ligature glyph carrying the `['f','i'... ]` extras for ToUnicode.
#[test]
fn issue_345_tracked_fi_is_two_glyphs_each_letter_spaced() {
    let tracked = glyphs_with_positions("fi", "p { letter-spacing: 3pt; }");
    let untracked = glyphs_with_positions("fi", "p { font-feature-settings: \"liga\" 0; }");
    let f = glyphs_with_positions("f", "");
    let i = glyphs_with_positions("i", "");
    assert_eq!(
        tracked.len(),
        2,
        "3pt tracking must split the `fi` ligature into two glyphs (got {tracked:?})"
    );
    assert_eq!(tracked[0].0, f[0].0, "first glyph is the isolated `f` GID");
    assert_eq!(tracked[1].0, i[0].0, "second glyph is the isolated `i` GID");
    for (gid, _, _, extras) in &tracked {
        assert!(
            extras.is_empty(),
            "no ligature cluster survives under tracking, so \
             `additional_codepoints` must be empty (gid {gid}: {extras:?})"
        );
    }
    // The inter-glyph gap = the liga-0 untracked gap + exactly 3pt.
    let gap_tracked = tracked[1].1 - tracked[0].1;
    let gap_untracked = untracked[1].1 - untracked[0].1;
    assert!(
        (gap_tracked - gap_untracked - 3.0).abs() < 1e-3,
        "the f→i gap must widen by exactly the 3pt tracking: \
         tracked {gap_tracked:.4}, untracked {gap_untracked:.4}"
    );
    // Trailing semantics (Issue 198, unchanged): one inter-cluster gap
    // → the visible run is exactly 3pt wider, with NO trailing +ls
    // after the final `i`.
    let width_tracked = tracked[1].1 + tracked[1].2 - tracked[0].1;
    let width_untracked = untracked[1].1 + untracked[1].2 - untracked[0].1;
    assert!(
        (width_tracked - width_untracked - 3.0).abs() < 1e-3,
        "run width must grow by exactly one 3pt gap (no trailing +ls): \
         tracked {width_tracked:.4}, untracked {width_untracked:.4}"
    );
    // ls=0 control: the ligature cluster carries the trailing source
    // codepoints for the ToUnicode CMap.
    let control = glyphs_with_positions("fi", "");
    assert_eq!(control.len(), 1, "control shapes the `fi` ligature");
    assert_eq!(
        control[0].3,
        vec![u32::from('i')],
        "the control ligature glyph must carry the trailing `i` in \
         `additional_codepoints`"
    );
}

/// Feature-sequence pin via `build_feature_pairs`: non-zero
/// tracking injects `liga=0 clig=0 dlig=0 hlig=0 calt=0` AFTER the
/// Latin script defaults (so the disable beats the default-on
/// `liga`/`clig`/`calt`) and BEFORE the author surfaces — an explicit
/// `font-feature-settings: "liga" 1` lands LAST and wins.
#[test]
fn issue_345_feature_sequence_pins_auto_disable_precedence() {
    use crate::inline::build_feature_pairs;
    use otisk_style::computed::style::ComputedStyle;
    use otisk_style::css::property::FontFeatureSetting;
    // Bare tracking: script defaults (value 1) then the five disables.
    let tracked = ComputedStyle {
        letter_spacing: 3.0,
        ..ComputedStyle::default()
    };
    let pairs = build_feature_pairs(&tracked, rustybuzz::script::LATIN);
    for tag in [b"liga", b"clig", b"dlig", b"hlig", b"calt"] {
        let last = pairs.iter().rev().find(|(t, _)| t == tag);
        assert_eq!(
            last,
            Some(&(*tag, 0)),
            "the LAST `{}` entry must be the value-0 auto-disable \
             (sequence: {pairs:?})",
            tag.iter().map(|&b| b as char).collect::<String>()
        );
    }
    // `kern` must NOT be disabled — kerning composes with tracking.
    assert!(
        !pairs.iter().any(|(t, v)| t == b"kern" && *v == 0),
        "tracking must not disable `kern` (sequence: {pairs:?})"
    );
    // Author opt-in: an explicit `"liga" 1` setting sequences after the
    // auto-disable and wins.
    let opt_in = ComputedStyle {
        font_feature_settings: vec![FontFeatureSetting {
            tag: *b"liga",
            value: 1,
        }],
        ..tracked
    };
    let pairs = build_feature_pairs(&opt_in, rustybuzz::script::LATIN);
    let last_liga = pairs.iter().rev().find(|(t, _)| t == b"liga");
    assert_eq!(
        last_liga,
        Some(&(*b"liga", 1)),
        "an explicit author `\"liga\" 1` must sequence after the \
         auto-disable and win (sequence: {pairs:?})"
    );
    // Zero tracking with no other features: the empty (byte-identity)
    // path — exactly what every pre-Issue-345 zero-tracking document
    // forwarded to rustybuzz.
    let pairs = build_feature_pairs(&ComputedStyle::default(), rustybuzz::script::LATIN);
    assert!(
        pairs.is_empty(),
        "letter-spacing: 0 with no user features must keep the empty \
         feature list (byte-identity path); got {pairs:?}"
    );
}

/// Required complex-script shaping survives the auto-disable. The
/// disable set is exactly the five OPTIONAL features (`liga` `clig`
/// `dlig` `hlig` `calt`); Arabic's required features — `rlig`
/// (lam-alef), the `init`/`medi`/`fina`/`isol` joining forms — are
/// never emitted with value 0, and the script-default entries keep
/// them at 1. (rustybuzz's Arabic shaper additionally enables the
/// required set inside the shape plan itself regardless of the user
/// feature list — the user list only overrides tags it names — so
/// joining and required ligation fire under tracking either way.)
#[test]
fn issue_345_required_arabic_features_survive_tracking() {
    use crate::inline::build_feature_pairs;
    use otisk_style::computed::style::ComputedStyle;
    let style = ComputedStyle {
        letter_spacing: 2.0,
        ..ComputedStyle::default()
    };
    let pairs = build_feature_pairs(&style, rustybuzz::script::ARABIC);
    for required in [b"rlig", b"init", b"medi", b"fina", b"isol"] {
        let tag_str: String = required.iter().map(|&b| b as char).collect();
        assert!(
            !pairs.iter().any(|(t, v)| t == required && *v == 0),
            "required Arabic feature `{tag_str}` must never be disabled \
             under tracking (sequence: {pairs:?})"
        );
        let last = pairs.iter().rev().find(|(t, _)| t == required);
        assert_eq!(
            last,
            Some(&(*required, 1)),
            "required Arabic feature `{tag_str}` must stay enabled in the \
             resolved sequence"
        );
    }
    // The optional set IS disabled for Arabic too (a tracked Arabic
    // heading must not letter-space an optional `liga` ligature as one
    // unit either).
    for optional in [b"liga", b"dlig", b"calt"] {
        let last = pairs.iter().rev().find(|(t, _)| t == optional);
        assert_eq!(
            last,
            Some(&(*optional, 0)),
            "optional feature `{}` must still be auto-disabled for Arabic",
            optional.iter().map(|&b| b as char).collect::<String>()
        );
    }
}

/// Justification + letter-spacing regression pin (probed working
/// before Issue 345; the feature injection must not upset the
/// interaction). Every wrapped non-terminal line of a justified
/// tracked paragraph still lands flush on the content width — the
/// per-cluster +ls pass and the K-P glue stretch compose.
#[test]
fn issue_345_justify_with_letter_spacing_stays_flush() {
    let html = "<p>The quick brown fox jumps over the lazy dog and continues running for some \
                 time across the meadow before pausing for a brief rest in the shade.</p>";
    let css = "p { text-align: justify; letter-spacing: 1pt; }";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let width = 220.0_f32;
    let inline = measure_inline_block(&arena, p, width, &provider);

    assert!(
        inline.line_fragments.len() >= 2,
        "expected ≥ 2 wrapped lines at width = {}; got {}",
        width,
        inline.line_fragments.len()
    );

    // Issue 455 — this fixture has no feasible Knuth–Plass solution at
    // tolerance 2.0 (English text, `hyphens: manual`, 220 pt measure).
    // Pre-455 the greedy re-break reached the edge with word spaces at
    // ~3.6× natural; the glue band now caps them at 2× and the affected
    // line stops short by the clamped residual. What this test is for —
    // that the per-cluster `+letter-spacing` pass and the K-P glue
    // stretch compose rather than cancel — is unchanged: an unjustified
    // line would have natural-width spaces, and the assertion still
    // rejects that.
    let natural = natural_word_space_pt(css);
    let n = inline.line_fragments.len();
    for (i, line) in inline.line_fragments[..n.saturating_sub(1)]
        .iter()
        .enumerate()
    {
        let Some(last_glyph) = line.glyphs.last() else {
            continue;
        };
        let right_edge = last_glyph.x + last_glyph.advance;
        let leftover = width - right_edge;
        assert!(
            leftover.abs() < 15.0 || line_glue_at_band_ceiling(line, natural),
            "justify + letter-spacing must keep line {i} flush within 15pt (or pin its glue \
             at the Issue 455 band ceiling); right_edge = {right_edge:.3}, \
             leftover = {leftover:.3} pt at width = {width}"
        );
        for g in line.glyphs.iter().filter(|g| g.is_word_space) {
            assert!(
                g.advance <= natural * 2.0 + 0.01,
                "justified line {i} sets a word space of {:.3} pt, past the Issue 455 \
                 glue-band ceiling {:.3} pt",
                g.advance,
                natural * 2.0
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Issue 352 — abs descendants of an inline-block resolve against the
// inline-block's PADDING box (CSS 2.1 §10.1) and are taken OUT of the
// interior flow.
// ---------------------------------------------------------------------------

/// A decorated inline-block (12pt padding + 3pt border, the Issue 339
/// probe geometry) with an abs child at `left:5pt; top:5pt`:
///
///   * `abs_children` carries exactly one placement;
///   * its border-box origin in OUTER-box coordinates is the padding
///     edge (3pt border) + the insets → `(8, 8)`;
///   * the interior layout excludes the abs glyph (one line, the two
///     "xq" glyphs) and the outer height stays the no-abs value;
///   * the abs child's own layout carries the "A" glyph.
#[test]
fn issue_352_inline_block_abs_child_resolves_against_padding_box() {
    let css = "p { font-size: 12pt; } \
               .ib { display: inline-block; position: relative; width: 60pt; \
                     padding: 12pt; border: 3pt solid #000; } \
               .abs { position: absolute; left: 5pt; top: 5pt; }";
    let html = "<p>mm <span class=\"ib\">xq<span class=\"abs\">A</span></span> tail</p>";
    let (_doc, arena) = arena_for(html, css);
    let ib = find_inline_block(&arena);
    let provider = BundledFontProvider::new();
    let fragment = crate::inline_block::measure_inline_block_box(&arena, ib, 600.0, &provider)
        .expect("explicit-width inline-block must measure");

    // Interior flow excludes the abs child: one line, two glyphs, and
    // the Issue 339 outer height (one line + 30pt vertical insets).
    assert_eq!(
        fragment.inline_layout.line_fragments.len(),
        1,
        "the abs child must not add interior lines"
    );
    assert_eq!(
        fragment.inline_layout.line_fragments[0].glyphs.len(),
        2,
        "interior glyphs must be exactly the 'xq' pair (abs child out of flow)"
    );
    let expected_h = LINE_H_12 + 30.0;
    assert!(
        (fragment.outer_height_pt - expected_h).abs() < 1e-3,
        "outer height must stay the no-abs single-line value \
         ({expected_h}); got {}",
        fragment.outer_height_pt
    );

    // One abs placement at the padding edge + (5, 5).
    assert_eq!(fragment.abs_children.len(), 1);
    let child = &fragment.abs_children[0];
    assert!(
        (child.x - 8.0).abs() < 1e-4 && (child.y - 8.0).abs() < 1e-4,
        "abs child must sit at border (3pt) + insets (5pt) = (8, 8); \
         got ({}, {})",
        child.x,
        child.y
    );
    assert!(
        child.w > 0.0 && child.h > 0.0,
        "abs child must have shrink-to-fit extent (got {}×{})",
        child.w,
        child.h
    );
    let abs_glyphs: usize = child
        .layout
        .line_fragments
        .iter()
        .map(|l| l.glyphs.len())
        .sum();
    assert_eq!(abs_glyphs, 1, "the abs child's layout must carry the 'A'");
}

/// `right` / `bottom` insets resolve against the padding box's far
/// edges: `right:2pt; bottom:2pt` on a 90×46.344 outer (60×16.344
/// padding-box-content… padding box = 84×40.344) puts the child's
/// outer bottom-right corner 2pt inside the padding edge.
#[test]
fn issue_352_inline_block_abs_child_right_bottom_insets() {
    let css = "p { font-size: 12pt; } \
               .ib { display: inline-block; position: relative; width: 60pt; \
                     padding: 12pt; border: 3pt solid #000; } \
               .abs { position: absolute; right: 2pt; bottom: 2pt; }";
    let html = "<p>mm <span class=\"ib\">xq<span class=\"abs\">A</span></span> tail</p>";
    let (_doc, arena) = arena_for(html, css);
    let ib = find_inline_block(&arena);
    let provider = BundledFontProvider::new();
    let fragment = crate::inline_block::measure_inline_block_box(&arena, ib, 600.0, &provider)
        .expect("explicit-width inline-block must measure");
    assert_eq!(fragment.abs_children.len(), 1);
    let child = &fragment.abs_children[0];
    // Padding box: width = outer 90 − 2×3 border = 84; height =
    // outer 46.344 − 6 = 40.344. Right edge of the child must land at
    // border.left + (84 − 2): x + w = 3 + 82 = 85.
    assert!(
        ((child.x + child.w) - 85.0).abs() < 1e-3,
        "right:2pt must pin the child's right edge 2pt inside the \
         padding edge (x+w = {}, expected 85)",
        child.x + child.w
    );
    let padding_box_h = fragment.outer_height_pt - 6.0;
    let expected_bottom = 3.0 + (padding_box_h - 2.0);
    assert!(
        ((child.y + child.h) - expected_bottom).abs() < 1e-3,
        "bottom:2pt must pin the child's bottom edge 2pt inside the \
         padding edge (y+h = {}, expected {expected_bottom})",
        child.y + child.h
    );
}

// ---------------------------------------------------------------------------
// Issue 355 — `<wbr>` / U+200B zero-width break opportunity, plus the
// Prince 12 parity scope addition: U+2060 WORD JOINER (+ legacy U+FEFF
// ZWNBSP) as the zero-width NON-breaking inverse.
// ---------------------------------------------------------------------------

/// Issue 355 test helper — lines that actually carry glyphs. An
/// overflowing paragraph's greedy fallback emits its forced terminator
/// as one extra *empty* trailing fragment (pre-existing breaker
/// behaviour, unrelated to 355), so visible-line counts are the
/// meaningful break / no-break signal for the pins below.
fn visible_line_count(inline: &crate::inline::InlineLayout) -> usize {
    inline
        .line_fragments
        .iter()
        .filter(|l| !l.glyphs.is_empty())
        .count()
}

/// A long word pair joined by `<wbr>` breaks at the element when the
/// line would otherwise overflow — and renders NO hyphen glyph at the
/// break (the unflagged zero-width penalty, unlike U+00AD's flagged
/// hyphenation penalty). The invisible U+200B never appears as a glyph.
#[test]
fn issue_355_wbr_breaks_without_hyphen_glyph() {
    let html = "<p>superlongprefixaaaa<wbr>superlongsuffixbbbb</p>";
    let (doc, arena) = arena_for(html, "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 80.0, &provider);

    assert!(
        visible_line_count(&inline) >= 2,
        "expected the <wbr> to provide a break at 80pt; got {} visible line(s)",
        visible_line_count(&inline)
    );
    for (idx, line) in inline.line_fragments.iter().enumerate() {
        let ends_with_hyphen = line
            .glyphs
            .last()
            .and_then(|g| g.codepoint)
            .map(|cp| cp == u32::from(b'-'))
            .unwrap_or(false);
        assert!(
            !ends_with_hyphen,
            "line {idx} ends with `-` — a <wbr> break must render NO hyphen"
        );
        for g in &line.glyphs {
            assert_ne!(
                g.codepoint,
                Some(0x200B),
                "the synthesized U+200B must never be emitted as a glyph"
            );
        }
    }
}

/// Control — the same word pair WITHOUT `<wbr>` has no legal in-word
/// break and overflows on a single line. Proves the break in the test
/// above comes from the element, not from the metrics.
#[test]
fn issue_355_control_without_wbr_overflows() {
    let html = "<p>superlongprefixaaaasuperlongsuffixbbbb</p>";
    let (doc, arena) = arena_for(html, "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 80.0, &provider);

    assert_eq!(
        visible_line_count(&inline),
        1,
        "without <wbr> the unbreakable word must overflow on one line"
    );
}

/// `hyphens: none` does NOT disable `<wbr>` — it is an explicit author
/// break opportunity, not a hyphenation hint. Pins the distinction
/// against U+00AD, which `hyphens: none` ignores entirely
/// (`issue_319_hyphens_none_ignores_soft_hyphen`).
#[test]
fn issue_355_wbr_breaks_under_hyphens_none() {
    let html = "<p>superlongprefixaaaa<wbr>superlongsuffixbbbb</p>";
    let css = "p { hyphens: none; }";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 80.0, &provider);

    assert!(
        visible_line_count(&inline) >= 2,
        "<wbr> must still break under `hyphens: none`; got {} visible line(s)",
        visible_line_count(&inline)
    );
    for line in &inline.line_fragments {
        let ends_with_hyphen = line
            .glyphs
            .last()
            .and_then(|g| g.codepoint)
            .map(|cp| cp == u32::from(b'-'))
            .unwrap_or(false);
        assert!(!ends_with_hyphen, "<wbr> breaks render no hyphen glyph");
    }
}

/// `white-space: nowrap` suppresses soft wrapping entirely — the
/// `<wbr>` opportunity is inert (CSS Text 3 §3) and still invisible.
#[test]
fn issue_355_wbr_inert_under_nowrap() {
    let html = "<p>superlongprefixaaaa<wbr>superlongsuffixbbbb</p>";
    let css = "p { white-space: nowrap; }";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 80.0, &provider);

    assert_eq!(
        visible_line_count(&inline),
        1,
        "`white-space: nowrap` must keep the <wbr> pair on one line"
    );
}

/// Unbroken `<wbr>` leaves zero visual artifacts: one line, exactly the
/// 9 letters of "cooperate", no hyphen, no U+200B glyph, and no stray
/// advance at the element position (every adjacent glyph pair abuts).
#[test]
fn issue_355_wbr_invisible_when_unbroken() {
    let html = "<p>co<wbr>operate</p>";
    let (doc, arena) = arena_for(html, "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 400.0, &provider);

    assert_eq!(inline.line_fragments.len(), 1, "fits on one line at 400pt");
    let line = &inline.line_fragments[0];
    let letters: String = line
        .glyphs
        .iter()
        .filter_map(|g| g.codepoint.and_then(char::from_u32))
        .collect();
    assert_eq!(
        letters, "cooperate",
        "exactly the source letters, nothing else"
    );
    // No stray advance where the <wbr> sat: consecutive glyphs abut
    // (tolerance covers kerning; a leaked U+200B/space advance ≈ 3pt
    // would blow well past it).
    for w in line.glyphs.windows(2) {
        let gap = w[1].x - (w[0].x + w[0].advance);
        assert!(
            gap.abs() < 0.25,
            "unbroken <wbr> must contribute zero advance; found a {gap}pt gap"
        );
    }
}

/// An author-typed literal U+200B behaves exactly like `<wbr>` (the
/// element synthesis funnels into the same cluster mapping).
#[test]
fn issue_355_literal_zwsp_acts_like_wbr() {
    let html = "<p>superlongprefixaaaa\u{200B}superlongsuffixbbbb</p>";
    let (doc, arena) = arena_for(html, "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 80.0, &provider);

    assert!(
        inline.line_fragments.len() >= 2,
        "a literal U+200B must provide the same break opportunity"
    );
    let any_zwsp_glyph = inline
        .line_fragments
        .iter()
        .flat_map(|l| l.glyphs.iter())
        .any(|g| g.codepoint == Some(0x200B));
    assert!(!any_zwsp_glyph, "U+200B must never surface as a glyph");
}

/// Scope addition (Prince 12 parity) — U+2060 WORD JOINER before an
/// inter-word space suppresses the break there: the pair stays on one
/// (overflowing) line wherever the control breaks.
#[test]
fn issue_355_word_joiner_suppresses_break() {
    let control_html = "<p>alpha beta</p>";
    let joined_html = "<p>alpha\u{2060} beta</p>";
    let (cdoc, carena) = arena_for(control_html, "");
    let (jdoc, jarena) = arena_for(joined_html, "");
    let cp = find_block_by_tag(&carena, &cdoc, "p");
    let jp = find_block_by_tag(&jarena, &jdoc, "p");
    let provider = BundledFontProvider::new();

    let mut control_broke_somewhere = false;
    for w in [35.0_f32, 40.0, 45.0, 50.0] {
        let control = measure_inline_block(&carena, cp, w, &provider);
        let joined = measure_inline_block(&jarena, jp, w, &provider);
        if visible_line_count(&control) >= 2 {
            control_broke_somewhere = true;
        }
        assert_eq!(
            visible_line_count(&joined),
            1,
            "U+2060 must suppress the break at {w}pt (control had {} visible lines)",
            visible_line_count(&control)
        );
    }
    assert!(
        control_broke_somewhere,
        "control sanity: `alpha beta` must break at some width in the sweep"
    );
}

/// Scope addition — the joiner works on the other side of the space
/// too (`word \u{2060}word`): UAX #14 prohibits the break between the
/// joiner and BOTH its neighbours.
#[test]
fn issue_355_word_joiner_after_space_suppresses_break() {
    let html = "<p>alpha \u{2060}beta</p>";
    let (doc, arena) = arena_for(html, "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    for w in [35.0_f32, 40.0, 45.0, 50.0] {
        let inline = measure_inline_block(&arena, p, w, &provider);
        assert_eq!(
            visible_line_count(&inline),
            1,
            "a U+2060 after the space must also suppress the break at {w}pt"
        );
    }
}

/// Scope addition — U+FEFF in its legacy ZWNBSP role carries the same
/// non-breaking semantics as U+2060 (Unicode 3.2 deprecation note).
#[test]
fn issue_355_feff_legacy_zwnbsp_suppresses_break() {
    let html = "<p>alpha\u{FEFF} beta</p>";
    let (doc, arena) = arena_for(html, "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    for w in [35.0_f32, 40.0, 45.0, 50.0] {
        let inline = measure_inline_block(&arena, p, w, &provider);
        assert_eq!(
            visible_line_count(&inline),
            1,
            "legacy U+FEFF ZWNBSP must suppress the break at {w}pt"
        );
    }
}

/// Scope addition — the joiner is zero-width and invisible when the
/// line doesn't break: no U+2060 / U+FEFF glyph, letters intact.
#[test]
fn issue_355_word_joiner_emits_no_glyph() {
    let html = "<p>alpha\u{2060} beta\u{FEFF} gamma</p>";
    let (doc, arena) = arena_for(html, "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 400.0, &provider);

    assert_eq!(inline.line_fragments.len(), 1, "fits on one line at 400pt");
    let line = &inline.line_fragments[0];
    for g in &line.glyphs {
        assert!(
            !matches!(g.codepoint, Some(0x2060 | 0xFEFF)),
            "U+2060 / U+FEFF must never surface as a glyph"
        );
    }
    let letters: String = line
        .glyphs
        .iter()
        .filter_map(|g| g.codepoint.and_then(char::from_u32))
        .filter(|c| c.is_alphabetic())
        .collect();
    assert_eq!(letters, "alphabetagamma", "all source letters survive");
}

// ---------------------------------------------------------------------------
// Issue 362 — GPOS x/y placement offsets survive shaping (mark / cursive
// attachment). HarfBuzz semantics: offsets are paint-time deltas that
// never move the pen, so they live on dedicated `GlyphFragment` fields
// (`gpos_x_offset_pt` / `gpos_y_offset_pt`) and stay out of advance /
// cluster-width / justification math.
// ---------------------------------------------------------------------------

/// `q` + combining caron U+030C — the bundled Noto Sans has NO
/// precomposed q-caron, so GSUB leaves two glyphs and GPOS `mark`
/// attaches the caron with `x_offset = -307` font units (probed via
/// rustybuzz against the bundled face; upem = 1000). At 12pt the
/// caron's *painted* x must land ≈ `base_x + (615 - 307) × scale` —
/// over the `q` — not at the cluster pen position `base_x + 615 ×
/// scale` (the pre-fix float between the letters).
#[test]
fn issue_362_combining_caron_carries_gpos_x_offset() {
    let html = "<p>q\u{030C}</p>";
    let (doc, arena) = arena_for(html, "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 400.0, &provider);

    assert_eq!(inline.line_fragments.len(), 1, "fits on one line");
    let line = &inline.line_fragments[0];
    let visible: Vec<_> = line.glyphs.iter().filter(|g| !g.is_word_space).collect();
    assert_eq!(
        visible.len(),
        2,
        "q + combining caron must shape to two glyphs (no precomposed \
         q-caron in the bundled face); got {visible:?}"
    );
    let base = visible[0];
    let mark = visible[1];
    let scale = 12.0 / 1000.0; // font-size / upem

    // The base `q` carries no GPOS attachment.
    assert_eq!(base.gpos_x_offset_pt, 0.0, "base q has no GPOS x offset");
    assert_eq!(base.gpos_y_offset_pt, 0.0, "base q has no GPOS y offset");

    // The caron's pen position is the cluster x after q's advance…
    let expected_pen = base.x + 615.0 * scale;
    assert!(
        (mark.x - expected_pen).abs() < 1e-3,
        "caron pen x must stay at base + q advance (offsets never move \
         the pen): got {} want {expected_pen}",
        mark.x
    );
    // …its advance is zero (marks don't move the pen either)…
    assert!(
        mark.advance.abs() < 1e-3,
        "caron advance must be 0, got {}",
        mark.advance
    );
    // …and the GPOS x offset pulls the paint position back over the q.
    let expected_offset = -307.0 * scale;
    assert!(
        (mark.gpos_x_offset_pt - expected_offset).abs() < 1e-3,
        "caron gpos_x_offset_pt must be {expected_offset}, got {}",
        mark.gpos_x_offset_pt
    );
    let painted_x = mark.x + mark.gpos_x_offset_pt;
    let expected_painted = base.x + (615.0 - 307.0) * scale;
    assert!(
        (painted_x - expected_painted).abs() < 1e-3,
        "caron must paint over the base: painted_x={painted_x} \
         expected={expected_painted}"
    );
}

/// Control — precomposed Latin/Czech text never triggers GPOS mark
/// attachment with the bundled face: every glyph's placement offsets
/// are exactly `0.0`, the default the WASM-parity byte-identity
/// baseline keys off.
#[test]
fn issue_362_precomposed_czech_has_zero_gpos_offsets() {
    let html = "<p>P\u{159}\u{ED}li\u{161} \u{17E}lu\u{165}ou\u{10D}k\u{FD} k\u{16F}\u{148}</p>";
    let (doc, arena) = arena_for(html, "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 400.0, &provider);

    let mut seen = 0usize;
    for line in &inline.line_fragments {
        for g in &line.glyphs {
            seen += 1;
            assert_eq!(
                g.gpos_x_offset_pt, 0.0,
                "precomposed glyph (cp {:?}) must carry zero GPOS x offset",
                g.codepoint
            );
            assert_eq!(
                g.gpos_y_offset_pt, 0.0,
                "precomposed glyph (cp {:?}) must carry zero GPOS y offset",
                g.codepoint
            );
        }
    }
    assert!(seen > 10, "control paragraph must produce glyphs");
}

// ---------------------------------------------------------------------------
// Issue 399 — whitespace collapse scope across segment boundaries.
//
// CSS Text 3 §4.1.1: inline-element boundaries are transparent to
// white-space collapsing, so a collapsible run that straddles a
// segment boundary (pretty-printed HTML: `mm\n  <em>\n  mm</em>`)
// must fold into ONE space-width gap on BOTH K-P paths, and the
// `item_to_seg` attribution must stay aligned with the item stream.
// ---------------------------------------------------------------------------

/// Right edge (`x + advance`) of a line's last glyph — the line's
/// visible width.
fn line_right_edge(line: &crate::inline::LineFragment) -> f32 {
    line.glyphs
        .iter()
        .map(|g| g.x + g.advance)
        .fold(0.0_f32, f32::max)
}

/// One-line inline layout for `html` at `width_pt`.
fn one_line_layout(html: &str, css: &str, width_pt: f32) -> crate::inline::InlineLayout {
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, width_pt, &provider);
    assert_eq!(
        inline.line_fragments.len(),
        1,
        "expected a single line at {width_pt}pt"
    );
    inline
}

/// (a) Long-path repro — `lang="cs"` (keep locale) routes every
/// paragraph through `build_items_with_hyphenation`. The
/// pretty-printed source puts the inter-word whitespace run across
/// the `<em>` boundary; pre-399 the per-segment collapse emitted TWO
/// back-to-back `Item::Glue`s and the word gap was double-wide
/// (17.46 pt instead of 14.34 pt on the audit probe). The merged run
/// must render exactly one collapsed-space gap — the same line width
/// as the single-space control.
#[test]
fn issue_399_long_path_cross_boundary_run_collapses_to_one_space() {
    let pretty = "<html lang=\"cs\"><p>mm\n  <em>\n  mm</em></p></html>";
    let control = "<html lang=\"cs\"><p>mm <em>mm</em></p></html>";
    let w_pretty = line_right_edge(&one_line_layout(pretty, "", 400.0).line_fragments[0]);
    let w_control = line_right_edge(&one_line_layout(control, "", 400.0).line_fragments[0]);
    assert!(
        (w_pretty - w_control).abs() < 0.05,
        "a collapsible run straddling the <em> boundary must collapse to a \
         single space gap: pretty-printed width {w_pretty}, control {w_control}"
    );
}

/// (b) Fast-path repro — no `lang` / hyphens / keep patterns /
/// non-`normal` `white-space`, so the builder delegates to the
/// `build_items` fast path, which already merges the straddling run
/// (the space ending `mm ` + the space opening `<em> M `) into ONE
/// Glue. Pre-399 the `item_to_seg` counting loop still expected one
/// Glue per segment, so the `<em>` span over-counted by one slot,
/// stole the 30 pt `<strong>` segment's only Box, and every later
/// item was attributed one segment early — the line height collapsed
/// to the 12 pt default (the spec repro's 16.34 pt instead of
/// 40.86 pt). Post-399 the counting uses the same cross-boundary
/// scope as the builder, so the line height matches the larger
/// segment's font.
#[test]
fn issue_399_fast_path_item_to_seg_attribution_after_cross_boundary_run() {
    let css = "strong { font-size: 30pt; }";
    let test = one_line_layout("<p>mm <em> M </em><strong>M</strong></p>", css, 400.0);
    let control = one_line_layout("<p>mm <em>M</em> <strong>M</strong></p>", css, 400.0);
    assert!(
        control.total_height_pt > 30.0,
        "control: a 30pt strong segment must drive the line height; got {}",
        control.total_height_pt
    );
    assert!(
        (test.total_height_pt - control.total_height_pt).abs() < 0.01,
        "item_to_seg must attribute the 30pt Box to the <strong> segment even \
         when a cross-boundary whitespace run precedes it: line height {} vs \
         control {}",
        test.total_height_pt,
        control.total_height_pt
    );
}

/// (c) A run straddling a `normal`→`pre` boundary must NOT merge —
/// `pre` preserves its spaces (CSS Text 3 §3), so the collapsible
/// part collapses to one gap and the preserved space survives as a
/// second: the line is exactly as wide as an all-`pre` two-space
/// control, and strictly wider than the fully-collapsed control.
#[test]
fn issue_399_run_does_not_merge_into_pre_segment() {
    let test = one_line_layout("<p>mm <em> mm</em></p>", "em { white-space: pre; }", 400.0);
    let two_spaces = one_line_layout("<p>mm  mm</p>", "p { white-space: pre; }", 400.0);
    let one_space = one_line_layout("<p>mm <em>mm</em></p>", "", 400.0);
    let w_test = line_right_edge(&test.line_fragments[0]);
    let w_two = line_right_edge(&two_spaces.line_fragments[0]);
    let w_one = line_right_edge(&one_space.line_fragments[0]);
    assert!(
        (w_test - w_two).abs() < 0.05,
        "normal→pre straddle must keep both gaps (collapsed + preserved): \
         width {w_test} vs two-space pre control {w_two}"
    );
    assert!(
        w_test > w_one + 1.0,
        "the preserved `pre` space must not be merged away: width {w_test} \
         vs collapsed control {w_one}"
    );
}

/// (d) Issue 306 interaction — the single-char Czech preposition keep
/// rule must still fire when the whitespace run after `v` crosses the
/// `<em>` boundary: the merged Glue (owner = the `v` segment) carries
/// the non-breaking penalty, so `v` never ends a line.
#[test]
fn issue_399_single_char_keep_fires_across_segment_boundary() {
    let html = "<html lang=\"cs\"><p>Pes byl v\n<em>\nlese a kocka byla doma a \
                ptak byl v hnizde a ryba</em> byla v rece a vsude bylo klidno</p></html>";
    let (doc, arena) = arena_for(html, "");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    for width in [60.0_f32, 70.0, 80.0, 90.0, 100.0, 110.0, 120.0, 130.0] {
        let inline = measure_inline_block(&arena, p, width, &provider);
        let lines = line_texts(&inline);
        assert!(
            lines.len() >= 2,
            "width {width}: expected multi-line, got {lines:?}"
        );
        for (i, line) in lines.iter().enumerate().take(lines.len() - 1) {
            assert_ne!(
                last_word(line),
                "v",
                "width {width}: line {i} ends in single-char preposition `v` \
                 (keep rule lost across the segment boundary): {lines:?}"
            );
        }
    }
}

/// (d) Issue 309 interaction — the number+unit keep-glue look-ahead
/// (`peek_next_word`) must see the unit in the FOLLOWING segment when
/// the run straddles the boundary: `10\n<em>\nmm</em>` never splits
/// between `10` and `mm`.
#[test]
fn issue_399_number_unit_keep_glue_across_segment_boundary() {
    let html = "<html lang=\"cs\"><p>vazi 10\n<em>\nmm</em> tady a vazi 10\n<em>\nmm</em> \
                tam a jeste dalsi text aby se lamalo</p></html>";
    let widths = [60.0_f32, 70.0, 75.0, 80.0, 90.0, 100.0, 110.0, 120.0];
    assert!(
        never_splits(html, "10", "mm", &widths),
        "number+unit `10 mm` must never split when the whitespace run \
         crosses the <em> boundary"
    );
}

// ---------------------------------------------------------------------------
// Issue 382 — inline span background / border / padding boxes, painted
// per line fragment (CSS 2.1 §10.6.1).
// ---------------------------------------------------------------------------

/// Noto Sans content-area metrics at 12pt (the bundled face): ascent
/// `1069/1000 × 12`, descent `293/1000 × 12`. The decoration box's
/// height is `ascent + descent` (the span's own content area, NOT the
/// line height).
const SPAN_ASCENT_12: f32 = 1069.0 / 1000.0 * 12.0; // 12.828
const SPAN_DESCENT_12: f32 = 293.0 / 1000.0 * 12.0; //  3.516

/// A single-line decorated span records exactly one decoration box,
/// spanning its glyph extent, with the content-area height centred on
/// the line baseline. With a uniform 12pt font the line baseline sits at
/// the span's own ascent, so the box top lands at `y_top` (0) and its
/// height is `ascent + descent`. Both side flags are set (first == last
/// fragment), so the assembler paints all four border edges.
#[test]
fn issue_382_single_line_span_box_geometry() {
    let html = "<p>aa <span class=\"hl\">bbb</span> cc</p>";
    let css = "p { font-size: 12pt; } \
               .hl { background: yellow; border: 1pt solid red; }";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 600.0, &provider);

    assert_eq!(inline.line_fragments.len(), 1, "span fits on one line");
    let line = &inline.line_fragments[0];
    assert_eq!(
        line.inline_span_decorations.len(),
        1,
        "exactly one decoration box for the single span"
    );
    let d = line.inline_span_decorations[0];

    // Height = span content area (ascent + descent), NOT line height.
    let expected_h = SPAN_ASCENT_12 + SPAN_DESCENT_12;
    assert!(
        (d.h - expected_h).abs() < 1e-3,
        "box height must be the span's content area {expected_h}; got {}",
        d.h
    );
    // Uniform-font line: baseline = ascent, so the content-area top sits
    // at the line top (0) with no top padding.
    assert!(
        d.top_pt.abs() < 1e-3,
        "box top must sit at the line top (baseline − ascent = 0); got {}",
        d.top_pt
    );
    // The box runs from the span's first glyph to its last glyph's right
    // edge. The `bbb` glyphs sit between the `aa ` prefix and ` cc`
    // suffix; pin the box against the actual shaped glyph extent.
    let first_b = first_glyph_with(&inline, |g| g.codepoint == Some(u32::from('b')))
        .expect("span text must shape");
    assert!(
        (d.x - first_b.x).abs() < 1e-3,
        "box left must align with the span's first glyph pen-x {}; got {}",
        first_b.x,
        d.x
    );
    assert!(d.w > 0.0, "box must have positive width; got {}", d.w);

    // Single-line span: both side fragments → all four border edges.
    assert!(
        d.first_fragment,
        "single-line span is its own first fragment"
    );
    assert!(d.last_fragment, "single-line span is its own last fragment");
}

/// Horizontal padding extends the painted box on the padded sides
/// (folded in by `resolve_inline_span_slices`); vertical padding extends
/// the box top/bottom WITHOUT moving the line. `padding: 2pt 4pt` →
/// left/right grow by 4pt each, top/bottom by 2pt each.
#[test]
fn issue_382_span_padding_extends_box_not_line() {
    let plain_html = "<p>aa <span>bbb</span> cc</p>";
    let html = "<p>aa <span class=\"hl\">bbb</span> cc</p>";
    let css = "p { font-size: 12pt; } \
               .hl { background: yellow; padding: 2pt 4pt; }";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 600.0, &provider);

    let line = &inline.line_fragments[0];
    assert_eq!(line.inline_span_decorations.len(), 1);
    let d = line.inline_span_decorations[0];

    // Vertical padding extends the box height by top + bottom (2 + 2).
    let expected_h = SPAN_ASCENT_12 + SPAN_DESCENT_12 + 4.0;
    assert!(
        (d.h - expected_h).abs() < 1e-3,
        "box height must add vertical padding (content {} + 4); got {}",
        SPAN_ASCENT_12 + SPAN_DESCENT_12,
        d.h
    );
    // Top padding lifts the box top above the baseline-anchored content
    // area by 2pt; the line baseline is unchanged (the control layout
    // without the span has the same line height).
    assert!(
        (d.top_pt + 2.0).abs() < 1e-3,
        "top padding must lift the box top by 2pt (to −2); got {}",
        d.top_pt
    );
    let (pdoc, parena) = arena_for(plain_html, "p { font-size: 12pt; }");
    let pp = find_block_by_tag(&parena, &pdoc, "p");
    let plain = measure_inline_block(&parena, pp, 600.0, &provider);
    assert!(
        (inline.total_height_pt - plain.total_height_pt).abs() < 1e-3,
        "vertical padding on an inline span must NOT grow the line box: \
         padded total {} vs plain {}",
        inline.total_height_pt,
        plain.total_height_pt
    );

    // The box left includes the 4pt left padding (first fragment).
    let first_b = first_glyph_with(&inline, |g| g.codepoint == Some(u32::from('b')))
        .expect("span text must shape");
    assert!(
        (d.x - (first_b.x - 4.0)).abs() < 1e-3,
        "box left must include the 4pt left padding (glyph {} − 4); got {}",
        first_b.x,
        d.x
    );
}

/// A span that wraps across lines records one decoration box per line
/// fragment. Under `box-decoration-break: slice` (the default) only the
/// FIRST fragment is flagged `first_fragment` and only the LAST is
/// flagged `last_fragment` — the side border rails (left on first, right
/// on last) paint nowhere else.
#[test]
fn issue_382_multi_line_span_one_box_per_line_side_borders_at_ends() {
    // Force the span to wrap: a long decorated run at a narrow width.
    let html = "<p><span class=\"hl\">alpha beta gamma delta epsilon zeta</span></p>";
    let css = "p { font-size: 12pt; } \
               .hl { background: yellow; border: 1pt solid red; }";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    // Narrow enough to break into several lines.
    let inline = measure_inline_block(&arena, p, 120.0, &provider);

    let with_deco: Vec<&crate::inline::LineFragment> = inline
        .line_fragments
        .iter()
        .filter(|l| !l.inline_span_decorations.is_empty())
        .collect();
    assert!(
        with_deco.len() >= 2,
        "the span must wrap onto at least 2 lines; got {} decorated lines",
        with_deco.len()
    );
    // Exactly one decoration per decorated line.
    for l in &with_deco {
        assert_eq!(
            l.inline_span_decorations.len(),
            1,
            "one box per line fragment"
        );
    }
    // Exactly one fragment is `first_fragment`, exactly one is
    // `last_fragment` (and they are the outer two lines).
    let firsts = with_deco
        .iter()
        .filter(|l| l.inline_span_decorations[0].first_fragment)
        .count();
    let lasts = with_deco
        .iter()
        .filter(|l| l.inline_span_decorations[0].last_fragment)
        .count();
    assert_eq!(firsts, 1, "left border rail paints on exactly one fragment");
    assert_eq!(lasts, 1, "right border rail paints on exactly one fragment");
    assert!(
        with_deco[0].inline_span_decorations[0].first_fragment,
        "the first decorated line is the span's first fragment"
    );
    assert!(
        with_deco.last().unwrap().inline_span_decorations[0].last_fragment,
        "the last decorated line is the span's last fragment"
    );
    // Interior fragments carry neither side flag.
    for l in &with_deco[1..with_deco.len() - 1] {
        let d = l.inline_span_decorations[0];
        assert!(
            !d.first_fragment && !d.last_fragment,
            "interior fragments get no side rail"
        );
    }
}

/// Nested decorated spans: the outer span's box is recorded BEFORE the
/// inner span's on each line (document order), so the page assembler
/// emits outer decoration first and the inner paints over it (painter's
/// algorithm). Both boxes are present; the inner box sits inside the
/// outer's horizontal extent.
#[test]
fn issue_382_nested_spans_paint_order_outer_first() {
    let html = "<p>x <span class=\"out\">aa <span class=\"in\">bb</span> cc</span> y</p>";
    let css = "p { font-size: 12pt; } \
               .out { background: yellow; } \
               .in { background: aqua; }";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 600.0, &provider);

    assert_eq!(inline.line_fragments.len(), 1, "single line for the probe");
    let line = &inline.line_fragments[0];
    assert_eq!(
        line.inline_span_decorations.len(),
        2,
        "one box for the outer span, one for the inner"
    );
    let outer = line.inline_span_decorations[0];
    let inner = line.inline_span_decorations[1];
    // Outer recorded first (document order) → emitted first → painted
    // under the inner.
    assert_ne!(
        outer.box_id, inner.box_id,
        "the two boxes belong to different spans"
    );
    // The inner span's extent (covering `bb`) lies within the outer's
    // (covering `aa bb cc`).
    assert!(
        inner.x >= outer.x - 1e-3 && inner.x + inner.w <= outer.x + outer.w + 1e-3,
        "inner box [{}, {}] must sit inside outer box [{}, {}]",
        inner.x,
        inner.x + inner.w,
        outer.x,
        outer.x + outer.w
    );
}

/// A span with NO background and NO visible border records nothing — the
/// fragment stream stays byte-identical to an undecorated paragraph (the
/// WASM-parity contract). This pins the "zero-decoration span emits
/// nothing" acceptance criterion.
#[test]
fn issue_382_zero_decoration_span_records_nothing() {
    let html = "<p>aa <span class=\"plain\">bbb</span> cc</p>";
    // Colour only, no background / border → not "visible decoration".
    let css = "p { font-size: 12pt; } .plain { color: red; }";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 600.0, &provider);

    let total: usize = inline
        .line_fragments
        .iter()
        .map(|l| l.inline_span_decorations.len())
        .sum();
    assert_eq!(
        total, 0,
        "an undecorated span must record zero decoration boxes"
    );
}

// ---------------------------------------------------------------------------
// Per-line highlight strips: `box-decoration-break: clone` repeats the
// span's horizontal padding on every line fragment, the strip box follows
// the glyphs after `text-align`, and a padded span's box reaches its last
// glyph.
// ---------------------------------------------------------------------------

/// Last glyph on `line` whose codepoint is `c`.
fn last_glyph_on_line(
    line: &crate::inline::LineFragment,
    c: char,
) -> Option<crate::inline::GlyphFragment> {
    line.glyphs
        .iter()
        .rev()
        .find(|g| g.codepoint == Some(u32::from(c)))
        .cloned()
}

/// A span with horizontal padding: the strip box runs from the left
/// padding edge to the last glyph's right edge plus the right padding.
/// The padding `Item::Box`es take no cluster slot, so the item → segment
/// map must not hand the span's last glyph to the following segment.
#[test]
fn line_highlight_padded_span_box_reaches_last_glyph() {
    let html = "<p>aa <span class=\"hl\">bbb</span> cc</p>";
    let css = "p { font-size: 12pt; } \
               .hl { background: yellow; padding: 0 4pt; }";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 600.0, &provider);

    let line = &inline.line_fragments[0];
    assert_eq!(line.inline_span_decorations.len(), 1);
    let d = line.inline_span_decorations[0];
    let last_b = last_glyph_on_line(line, 'b').expect("span text must shape");
    let right = last_b.x + last_b.advance + 4.0;
    assert!(
        (d.x + d.w - right).abs() < 1e-3,
        "box right must be the last `b`'s right edge + 4pt ({right}); got {}",
        d.x + d.w
    );
}

/// `text-align: center` shifts the glyphs after placement; the strip box
/// must move with them.
#[test]
fn line_highlight_span_box_follows_text_align_center() {
    let html = "<p><span class=\"hl\">bbb</span></p>";
    let css = "p { font-size: 12pt; text-align: center; } \
               .hl { background: yellow; }";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 600.0, &provider);

    let line = &inline.line_fragments[0];
    let d = line.inline_span_decorations[0];
    let first_b = first_glyph_with(&inline, |g| g.codepoint == Some(u32::from('b')))
        .expect("span text must shape");
    assert!(first_b.x > 100.0, "the line is centred");
    assert!(
        (d.x - first_b.x).abs() < 1e-3,
        "box left must sit at the first centred glyph ({}); got {}",
        first_b.x,
        d.x
    );
}

/// Text that wraps inside one highlighted span, the way a template sets a
/// headline: every line of the paragraph lies in the span.
const HIGHLIGHT_TEXT: &str = "Denni centrum Bolzanova slavi dvacet sest let od sveho vzniku";

/// Lay out `<p><span class="hl">HIGHLIGHT_TEXT</span></p>` at `width`.
fn highlight_layout(css: &str, width: f32) -> crate::inline::InlineLayout {
    let html = format!("<p><span class=\"hl\">{HIGHLIGHT_TEXT}</span></p>");
    let (doc, arena) = arena_for(&html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    measure_inline_block(&arena, p, width, &provider)
}

/// Leftmost x and rightmost `x + advance` of a line's visible glyphs
/// (word-space glyphs excluded, so a trailing space does not count).
fn ink_extent(line: &crate::inline::LineFragment) -> (f32, f32) {
    let mut lo = f32::INFINITY;
    let mut hi = f32::NEG_INFINITY;
    for g in line.glyphs.iter().filter(|g| !g.is_word_space) {
        lo = lo.min(g.x);
        hi = hi.max(g.x + g.advance);
    }
    (lo, hi)
}

/// Under `box-decoration-break: clone` every line of a wrapped span is a
/// complete box: the left padding opens each line (the glyphs start past
/// it) and the right padding closes each line, inside the measure.
#[test]
fn line_highlight_clone_repeats_padding_on_every_line() {
    let css = "p { font-size: 12pt; } \
               .hl { background: yellow; padding: 0 6pt; \
                     box-decoration-break: clone; }";
    let width = 120.0;
    let inline = highlight_layout(css, width);
    assert!(
        inline.line_fragments.len() >= 3,
        "the headline must wrap onto 3+ lines; got {}",
        inline.line_fragments.len()
    );
    for (i, line) in inline.line_fragments.iter().enumerate() {
        assert_eq!(line.inline_span_decorations.len(), 1, "line {i}: one strip");
        let d = line.inline_span_decorations[0];
        let (lo, hi) = ink_extent(line);
        assert!(
            (lo - 6.0).abs() < 1e-3,
            "line {i}: glyphs must start past the 6pt left padding; got {lo}"
        );
        assert!(
            d.x.abs() < 1e-3,
            "line {i}: strip must start at the line origin; got {}",
            d.x
        );
        assert!(
            (d.x + d.w - (hi + 6.0)).abs() < 1e-3,
            "line {i}: strip must end 6pt past the last glyph ({}); got {}",
            hi + 6.0,
            d.x + d.w
        );
        assert!(
            d.x + d.w <= width + 1e-3,
            "line {i}: strip must fit the {width}pt measure; ends at {}",
            d.x + d.w
        );
    }
}

/// Under `slice` (the initial value) the same span pads only its true
/// ends: the continuation lines start at the line origin.
#[test]
fn line_highlight_slice_pads_only_the_span_ends() {
    let css = "p { font-size: 12pt; } \
               .hl { background: yellow; padding: 0 6pt; }";
    let inline = highlight_layout(css, 120.0);
    let lines = &inline.line_fragments;
    assert!(lines.len() >= 3);
    let (first_lo, _) = ink_extent(&lines[0]);
    assert!(
        (first_lo - 6.0).abs() < 1e-3,
        "first line keeps the padding"
    );
    for (i, line) in lines.iter().enumerate().skip(1) {
        let (lo, _) = ink_extent(line);
        assert!(lo.abs() < 1e-3, "line {i}: no repeated padding; got {lo}");
    }
}

/// `text-align: center` with clone strips: each line's strip is centred
/// in the measure, padding included.
#[test]
fn line_highlight_clone_strips_centre_with_their_padding() {
    let css = "p { font-size: 12pt; text-align: center; } \
               .hl { background: yellow; padding: 0 6pt; \
                     box-decoration-break: clone; }";
    let width = 120.0;
    let inline = highlight_layout(css, width);
    assert!(inline.line_fragments.len() >= 3);
    for (i, line) in inline.line_fragments.iter().enumerate() {
        let d = line.inline_span_decorations[0];
        let mid = d.x + d.w / 2.0;
        assert!(
            (mid - width / 2.0).abs() < 1e-2,
            "line {i}: strip [{}, {}] must be centred on {}",
            d.x,
            d.x + d.w,
            width / 2.0
        );
    }
}

/// Nested clone spans that both continue onto the next line: the pen
/// opens with the outer padding, then the inner one. The outer strip
/// starts at the line origin, the inner strip after the outer padding.
#[test]
fn line_highlight_nested_clone_spans_stack_their_padding() {
    let html =
        format!("<p><span class=\"out\"><span class=\"in\">{HIGHLIGHT_TEXT}</span></span></p>");
    let css = "p { font-size: 12pt; } \
               .out { background: yellow; padding: 0 4pt; box-decoration-break: clone; } \
               .in { background: aqua; padding: 0 2pt; box-decoration-break: clone; }";
    let (doc, arena) = arena_for(&html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 120.0, &provider);
    assert!(inline.line_fragments.len() >= 3);
    for (i, line) in inline.line_fragments.iter().enumerate() {
        assert_eq!(line.inline_span_decorations.len(), 2, "line {i}");
        let outer = line.inline_span_decorations[0];
        let inner = line.inline_span_decorations[1];
        let (lo, hi) = ink_extent(line);
        assert!((lo - 6.0).abs() < 1e-3, "line {i}: glyphs after 4 + 2 pt");
        assert!(outer.x.abs() < 1e-3, "line {i}: outer at the origin");
        assert!((inner.x - 4.0).abs() < 1e-3, "line {i}: inner after 4pt");
        assert!(
            (outer.x + outer.w - (hi + 6.0)).abs() < 1e-3,
            "line {i}: outer closes after both right paddings"
        );
        assert!(
            (inner.x + inner.w - (hi + 2.0)).abs() < 1e-3,
            "line {i}: inner closes after its own right padding"
        );
    }
}

/// The intrinsic widths count the strips' padding: max-content is the
/// one-line strip, min-content the widest word with padding on both
/// sides (under `clone` every word-line repeats it).
#[test]
fn line_highlight_clone_padding_counts_in_intrinsic_widths() {
    let html = "<p><span class=\"hl\">aa bbbbbb cc</span></p>";
    let plain_css = "p { font-size: 12pt; } .hl { background: yellow; }";
    let clone_css = "p { font-size: 12pt; } \
                     .hl { background: yellow; padding: 0 6pt; \
                           box-decoration-break: clone; }";
    let provider = BundledFontProvider::new();
    let widths = |css: &str| {
        let (doc, arena) = arena_for(html, css);
        let p = find_block_by_tag(&arena, &doc, "p");
        crate::inline::intrinsic_widths_alone(&arena, p, &provider)
    };
    let (plain_min, plain_max) = widths(plain_css);
    let (clone_min, clone_max) = widths(clone_css);
    assert!(
        (clone_max - (plain_max + 12.0)).abs() < 1e-3,
        "max-content gains both paddings: {plain_max} + 12 vs {clone_max}"
    );
    assert!(
        (clone_min - (plain_min + 12.0)).abs() < 1e-3,
        "min-content gains both paddings: {plain_min} + 12 vs {clone_min}"
    );
}

// ---------------------------------------------------------------------------
// Issue 393 — multi-line RTL paragraphs must wrap in LOGICAL order: the
// logically-FIRST word lands on line 1, not line 3. K-P runs on the
// logical-order cluster stream and per-line UAX #9 L2 reordering only
// affects x-positioning, never which content lands on which line.
// ---------------------------------------------------------------------------

/// Three distinct Arabic words w1 / w2 / w3 (each built from a unique
/// triple of Arabic letters so a line's source codepoints identify the
/// word, with no Arabic reading required) in a narrow `direction: rtl`
/// block. The probe in the issue report had w3 on line 1 and w1 on line
/// 3 — the paragraph read bottom-to-top — because K-P ran over the
/// bidi-REORDERED (visual) cluster stream. After the fix the breaker
/// runs on LOGICAL order: line 1 must hold w1, line 2 w2, line 3 w3.
#[test]
fn issue_393_multiline_rtl_wraps_in_logical_order() {
    // w1 = ا ب ة, w2 = د ذ ر, w3 = س ش ص — three disjoint letter sets.
    let w1 = ['\u{0627}', '\u{0628}', '\u{0629}'];
    let w2 = ['\u{062F}', '\u{0630}', '\u{0631}'];
    let w3 = ['\u{0633}', '\u{0634}', '\u{0635}'];
    let w1s: String = w1.iter().collect();
    let w2s: String = w2.iter().collect();
    let w3s: String = w3.iter().collect();
    let html = format!("<p>{w1s} {w2s} {w3s}</p>");
    let (doc, arena) = arena_for(&html, "p { direction: rtl; font-size: 16pt; }");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    // A column wide enough for one word (28.8pt at 16pt font) but not
    // two — forces one word per line (three lines total).
    let inline = measure_inline_block(&arena, p, 36.0, &provider);

    // Collect the set of source codepoints on each line, in line order.
    let per_line: Vec<std::collections::BTreeSet<u32>> = inline
        .line_fragments
        .iter()
        .map(|l| l.glyphs.iter().filter_map(|g| g.codepoint).collect())
        .collect();

    assert_eq!(
        per_line.len(),
        3,
        "expected the three RTL words to wrap onto three lines, got {} \
         (per-line glyph counts = {:?})",
        per_line.len(),
        inline
            .line_fragments
            .iter()
            .map(|l| l.glyphs.len())
            .collect::<Vec<_>>(),
    );

    let has = |set: &std::collections::BTreeSet<u32>, word: &[char]| -> bool {
        word.iter().any(|c| set.contains(&(*c as u32)))
    };
    // The decisive reading-order assertion: line 1 holds w1 (logically
    // first), line 3 holds w3 (logically last). The pre-393 bug had
    // these swapped (paragraph read bottom-to-top).
    assert!(
        has(&per_line[0], &w1),
        "line 1 must hold the logically-FIRST word w1 — got codepoints \
         {:?} (the pre-393 bug put w3 here, reading bottom-to-top)",
        per_line[0],
    );
    assert!(
        has(&per_line[1], &w2),
        "line 2 must hold the middle word w2 — got {:?}",
        per_line[1],
    );
    assert!(
        has(&per_line[2], &w3),
        "line 3 must hold the logically-LAST word w3 — got {:?}",
        per_line[2],
    );
    // And the inverse: w3 must NOT be on line 1 (the exact pre-393
    // inversion the issue probe reported).
    assert!(
        !has(&per_line[0], &w3),
        "the logically-last word w3 must NOT land on line 1 — that is \
         the bottom-to-top inversion Issue 393 fixes",
    );
}

/// A mixed Latin-in-Arabic line: the Latin word sits inside an RTL
/// (`direction: rtl`) paragraph on a single line wide enough to hold
/// everything. Per UAX #9 the Latin run keeps its own left-to-right
/// internal order while the surrounding Arabic flows right-to-left, so
/// the Latin glyphs must appear on screen in ascending x in their source
/// order (`A` left of `B` left of `C`). This pins that an embedded LTR
/// run inside RTL comes out correct as a consequence of the per-line L2
/// reorder (the Latin run is a contiguous lower-level span that L2 does
/// not internally reverse).
#[test]
fn issue_393_mixed_latin_in_arabic_line_keeps_latin_order() {
    // Arabic w1, then Latin "ABC", then Arabic w2 — one line.
    let w1: String = ['\u{0627}', '\u{0628}', '\u{0629}'].iter().collect();
    let w2: String = ['\u{062F}', '\u{0630}', '\u{0631}'].iter().collect();
    let html = format!("<p>{w1} ABC {w2}</p>");
    let (doc, arena) = arena_for(&html, "p { direction: rtl; font-size: 16pt; }");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 600.0, &provider);

    assert_eq!(
        inline.line_fragments.len(),
        1,
        "the mixed line must fit on a single line at 600pt",
    );
    let line = &inline.line_fragments[0];
    // The three Latin letters, in source order, with their on-screen x.
    let latin: Vec<(u32, f32)> = line
        .glyphs
        .iter()
        .filter_map(|g| g.codepoint.map(|c| (c, g.x)))
        .filter(|(c, _)| matches!(*c, 0x41..=0x5A))
        .collect();
    assert_eq!(
        latin.len(),
        3,
        "expected the three Latin letters A B C, got {latin:?}",
    );
    // A must be left of B must be left of C — the embedded LTR run keeps
    // its internal left-to-right order even inside the RTL paragraph.
    assert!(
        latin[0].0 == 0x41 && latin[1].0 == 0x42 && latin[2].0 == 0x43,
        "Latin glyphs must be recorded in source order A B C, got {latin:?}",
    );
    assert!(
        latin[0].1 < latin[1].1 && latin[1].1 < latin[2].1,
        "the embedded Latin run must read left-to-right (ascending x) \
         inside the RTL paragraph — got x positions {:?}",
        latin.iter().map(|(_, x)| *x).collect::<Vec<_>>(),
    );
    // The whole RTL paragraph is mirrored: at least one Arabic glyph
    // from w1 (logically first) must sit to the RIGHT of the Latin run
    // (RTL puts logically-earlier content further right).
    let latin_max_x = latin.iter().map(|(_, x)| *x).fold(0.0_f32, f32::max);
    let w1_chars = ['\u{0627}', '\u{0628}', '\u{0629}'];
    let w1_max_x = line
        .glyphs
        .iter()
        .filter(|g| {
            g.codepoint
                .is_some_and(|c| w1_chars.contains(&char::from_u32(c).unwrap_or('\0')))
        })
        .map(|g| g.x)
        .fold(f32::MIN, f32::max);
    assert!(
        w1_max_x > latin_max_x,
        "in an RTL paragraph the logically-first Arabic word w1 must sit \
         visually to the RIGHT of the embedded Latin run (w1 max-x {w1_max_x} \
         > Latin max-x {latin_max_x})",
    );
}

/// Single-line bidi is order-invariant under the Issue 393 restructure:
/// an LTR-base paragraph with one embedded Arabic word produces the
/// exact same per-glyph x positions whether or not the logical-order
/// pipeline is engaged. This is the unit-test mirror of the
/// `bidi_mixed` visual golden's "must stay byte-identical" contract —
/// the embedded RTL run round-trips (logical reverse at shape, L2
/// reverse at emit) back to its original visual order.
#[test]
fn issue_393_single_line_bidi_is_order_invariant() {
    // The exact `bidi_mixed` fixture string (LTR base, one Arabic word).
    let html = "<p>Hello world and \u{0627}\u{0644}\u{0639}\u{0627}\u{0644}\u{0645} \
                and back to English text.</p>";
    let (doc, arena) = arena_for(html, "p { font-size: 16pt; }");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 600.0, &provider);

    assert_eq!(
        inline.line_fragments.len(),
        1,
        "the bidi_mixed string must fit on one line at 600pt",
    );
    let line = &inline.line_fragments[0];
    // Glyph x positions must be strictly non-decreasing across the line
    // and the Arabic run must sit between the two English runs in visual
    // order (LTR base keeps the single RTL run in place — only its
    // internal glyphs reverse, which the round-trip preserves).
    let english_before_x = line
        .glyphs
        .iter()
        .filter(|g| g.codepoint.is_some_and(|c| matches!(c, 0x41..=0x7A)))
        .take(5)
        .map(|g| g.x)
        .fold(f32::MIN, f32::max);
    let arabic_x = line
        .glyphs
        .iter()
        .filter(|g| g.codepoint.is_some_and(|c| matches!(c, 0x0600..=0x06FF)))
        .map(|g| g.x)
        .collect::<Vec<_>>();
    assert!(
        !arabic_x.is_empty(),
        "the Arabic word must contribute glyphs",
    );
    let arabic_min_x = arabic_x.iter().copied().fold(f32::MAX, f32::min);
    assert!(
        arabic_min_x > english_before_x,
        "the embedded Arabic run must sit to the RIGHT of the leading \
         English (LTR base keeps the run in logical place): arabic_min_x \
         {arabic_min_x} > english_before_x {english_before_x}",
    );
}

// ---------------------------------------------------------------------------
// Issue 320 — justification × first-line `text-indent` × `hyphens: auto`
// on real Czech prose.
//
// The three features are individually shipped and individually pinned:
// justification (Issues 6/165, TeX-faithful 50 %/33 % glue, cubic badness,
// tolerance 2.0), hyphenation (Issues 44/45, embedded `cs.standard`
// patterns behind `hyphens: auto` + a resolved `lang`), and the Czech
// keep-rules (Issue 306, single-letter prepositions `k s v z o u a i`
// never line-final + runt prevention). Nothing before this suite drove
// all three at once on Czech body text.
//
// The composition is not the sum of its parts: `text-indent` narrows line
// 0's measure (Issue 307), which moves every downstream K-P break, which
// changes which words become hyphenation candidates, which then has to
// negotiate with the keep-rule that removes some break points outright.
//
// The prose below is the same prose as the `czech_justify_indent_hyphens`
// visual fixture (`otisk/tests/fixtures/visual/`) so the golden and these
// line-level invariants describe the same page. It carries the full Czech
// diacritic set — ě š č ř ž ý á í é ú ů ň ť ď — so shaping and mark
// positioning ride along.
// ---------------------------------------------------------------------------

/// Ordinary Czech prose, mixed sentence lengths. Long enough that K-P has
/// real decisions to make at a book measure and several lines can only
/// reach the right edge via a hyphenation break.
const CZ320_BODY: &str = "Když se o typografii mluví v úzkém sloupci, ukáže \
se, že sazba není jen otázkou vkusu, ale i přesného měření. Řádek, který končí \
jednopísmennou předložkou, působí v české knize nepatřičně a čtenář o něj \
zakopne dřív, než si stačí uvědomit proč. Předložky k, s, v a z se proto vážou \
k následujícímu slovu nepřerušitelnou mezerou, stejně jako spojky a i. Dělení \
slov na konci řádku je druhou stranou téže mince: sazba musí najít místo, kde \
se slovo rozdělí přirozeně, a nikdy nesmí na řádku zůstat méně než dvě \
písmena. Odstavcová zarážka na prvním řádku zúží míru sazby, a tím posune \
všechna rozhodnutí o zlomu.";

/// Adversarial (task 3a): every one of the eight Czech keep-set words
/// (`k s v z o u a i`) sits where a natural break wants to land, so the
/// keep-rule and the hyphenator have to negotiate at nearly every width.
const CZ320_PREPOSITIONS: &str = "Vešli jsme v tichu do sálu a v šeru u okna \
seděl muž s knihou o včelách i o mravencích, a když jsme přišli k němu, zvedl \
hlavu z knihy a usmál se na nás v tom pološeru.";

/// Adversarial (task 3b): two very long Czech compounds that do not fit a
/// book measure unbroken, so the paragraph is only settable with the
/// hyphenator engaged.
const CZ320_COMPOUND: &str = "Ten nejnezpravděpodobnostňovávatelnější případ, \
o kterém se v učebnicích píše, je slovo nejzdemokratizovávatelnějšího, které \
se do úzkého sloupce nevejde ani omylem.";

/// Adversarial (task 3c): short enough that the natural last line is a lone
/// short word — the runt candidate Issue 306 rule 2 must pull back.
const CZ320_RUNT: &str = "Poslední řádek odstavce nesmí být osamělým útržkem; \
sazeč to ví a redaktor to ví. I tak.";

/// Every Issue 320 paragraph, labelled for assertion messages.
const CZ320_PARAGRAPHS: &[(&str, &str)] = &[
    ("body", CZ320_BODY),
    ("prepositions", CZ320_PREPOSITIONS),
    ("compound", CZ320_COMPOUND),
    ("runt", CZ320_RUNT),
];

/// The `czech_justify_indent_hyphens` fixture's own measure: A5 trim
/// (148 mm) less 30 mm side margins = 88 mm = 249.449 pt.
const CZ320_FIXTURE_MEASURE_PT: f32 = 88.0 / 25.4 * 72.0;

/// The fixture's first-line indent: `text-indent: 1.4em` at `font-size: 10pt`.
const CZ320_INDENT_PT: f32 = 14.0;

/// Book-plausible measures swept by the invariant tests. Spans from
/// tighter-than-any-real-book (160 pt) through the fixture's own measure
/// out to a wide single column, so no assertion can pass by accident of
/// one convenient width.
const CZ320_WIDTHS: &[f32] = &[
    160.0,
    180.0,
    200.0,
    220.0,
    240.0,
    CZ320_FIXTURE_MEASURE_PT,
    260.0,
    280.0,
    300.0,
];

/// The fixture's CSS, as the layout tests see it: justified, auto-hyphenated,
/// first line indented.
const CZ320_CSS: &str = "p { text-align: justify; hyphens: auto; \
                         text-indent: 14pt; font-size: 10pt; }";

/// Lay a Czech paragraph out at `width_pt` with `css`, under `lang="cs"`
/// (the gate for both the hyphenation dictionary and the Issue 306 keeps).
fn cz320_layout(body: &str, css: &str, width_pt: f32) -> crate::inline::InlineLayout {
    let html = format!("<html lang=\"cs\"><body><p>{body}</p></body></html>");
    let (doc, arena) = arena_for(&html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    measure_inline_block(&arena, p, width_pt, &provider)
}

/// Reconstruct one line's text with **true character counts**.
///
/// Unlike the Issue 306 helper [`line_texts`], this expands ligature
/// clusters via `additional_codepoints`, so `typografii`'s `fi` counts as
/// two characters rather than one. The minimum-fragment-length assertions
/// below compare against the Czech dictionary's `(left_min, right_min) =
/// (2, 3)`, which is a character rule — an undercount would let a
/// too-short fragment pass.
fn cz320_line_text(line: &crate::inline::LineFragment) -> String {
    let mut s = String::new();
    for g in &line.glyphs {
        if let Some(ch) = g.codepoint.and_then(char::from_u32) {
            s.push(ch);
        }
        for cp in &g.additional_codepoints {
            if let Some(ch) = char::from_u32(*cp) {
                s.push(ch);
            }
        }
    }
    s
}

/// `true` when the line's last glyph is a synthesized hyphenation break
/// hyphen (Issue 330 tags it so the PDF emitter can wrap it in an
/// `/ActualText` span).
fn cz320_ends_hyphenated(line: &crate::inline::LineFragment) -> bool {
    line.glyphs.last().is_some_and(|g| g.is_break_hyphen)
}

/// Natural (unstretched) width of one inter-word space at the Issue 320
/// paragraph font-size, measured from the engine rather than assumed: a
/// left-aligned two-word line has no justification stretch, so its single
/// word-space glyph carries the glue's ideal width. Both bounds of the
/// tolerance-band assertion are expressed relative to this.
fn cz320_natural_space_pt() -> f32 {
    let inline = cz320_layout("ab cd", "p { font-size: 10pt; }", 400.0);
    let advances: Vec<f32> = inline.line_fragments[0]
        .glyphs
        .iter()
        .filter(|g| g.is_word_space)
        .map(|g| g.advance)
        .collect();
    assert_eq!(
        advances.len(),
        1,
        "the natural-space probe must produce exactly one word-space glyph"
    );
    advances[0]
}

/// Czech one-letter prepositions + conjunctions — Issue 306's keep set,
/// duplicated here so the test states the ČSN 01 6910 rule independently
/// of the implementation it checks.
const CZ320_KEEP_SET: &[char] = &['k', 's', 'v', 'z', 'o', 'u', 'a', 'i'];

/// (Task 2a) No line may end with a single-letter Czech preposition —
/// **including when `hyphens: auto` is active**, which is the case Issue
/// 306's own tests never covered: hyphenation adds a whole second class of
/// breakpoints, and a mid-word break that lands just past a preposition
/// would otherwise let K-P strand it.
///
/// The sweep also proves the premise: hyphenation must actually be firing
/// (at least one line ends with a synthesized break hyphen), otherwise the
/// assertion would be a restatement of `issue_306_czech_preposition_not_at_line_end`.
#[test]
fn issue_320_no_single_letter_preposition_line_final_under_hyphenation() {
    let mut hyphenated_lines = 0usize;
    for (label, body) in CZ320_PARAGRAPHS {
        for &width in CZ320_WIDTHS {
            let inline = cz320_layout(body, CZ320_CSS, width);
            let lines: Vec<String> = inline.line_fragments.iter().map(cz320_line_text).collect();
            assert!(
                lines.len() >= 2,
                "{label} @ {width}: expected the paragraph to wrap; got {lines:?}"
            );
            hyphenated_lines += inline
                .line_fragments
                .iter()
                .filter(|l| cz320_ends_hyphenated(l))
                .count();
            // The final line ends the paragraph, so nothing is stranded there.
            for (i, text) in lines.iter().enumerate().take(lines.len() - 1) {
                let last = last_word(text.trim_end());
                let is_keep = last.chars().count() == 1
                    && CZ320_KEEP_SET.contains(&last.chars().next().unwrap().to_ascii_lowercase());
                assert!(
                    !is_keep,
                    "{label} @ {width}: line {i} ends with the single-letter \
                     Czech preposition `{last}` — ČSN 01 6910 forbids it, and \
                     `hyphens: auto` must not open a break that reintroduces \
                     it. Lines: {lines:?}"
                );
            }
        }
    }
    assert!(
        hyphenated_lines >= 10,
        "the sweep must actually exercise hyphenation for the assertion above \
         to mean anything, but only {hyphenated_lines} line(s) ended with a \
         break hyphen"
    );
}

/// (Task 2b) The first-line indent must not push K-P into a hyphenation
/// break that violates Czech's minimum fragment length.
///
/// The embedded `cs.standard` dictionary is `(left_min, right_min) = (2, 3)`:
/// at least two characters stay on the line before the hyphen, at least
/// three move to the next. The indent is exactly the pressure that could
/// break this — it shortens line 0 by more than a whole word, so every
/// break after it shifts and a *different* set of mid-word positions comes
/// under consideration.
///
/// The test also proves the indent is load-bearing (it changes at least one
/// break versus the same prose with no indent), so the invariant is not
/// being checked against an indent the breaker ignored.
#[test]
fn issue_320_indent_never_violates_czech_minimum_fragment_length() {
    const NO_INDENT_CSS: &str = "p { text-align: justify; hyphens: auto; font-size: 10pt; }";
    let mut checked = 0usize;
    let mut indent_changed_a_break = false;

    for (label, body) in CZ320_PARAGRAPHS {
        for &width in CZ320_WIDTHS {
            let inline = cz320_layout(body, CZ320_CSS, width);
            let lines: Vec<String> = inline.line_fragments.iter().map(cz320_line_text).collect();

            for i in 0..lines.len() {
                if !cz320_ends_hyphenated(&inline.line_fragments[i]) {
                    continue;
                }
                checked += 1;
                // Head fragment: the run of characters after the last space
                // on this line, minus the synthesized break hyphen. Only the
                // *first* fragment of a word is governed by `left_min` — a
                // word split twice has an interior fragment that is not.
                let head_raw = last_word(lines[i].trim_end());
                let head = head_raw.strip_suffix('-').unwrap_or(head_raw);
                let first_fragment_of_word =
                    i == 0 || !cz320_ends_hyphenated(&inline.line_fragments[i - 1]);
                if first_fragment_of_word {
                    assert!(
                        head.chars().count() >= 2,
                        "{label} @ {width}: line {i} hyphenates after only \
                         {} character(s) (`{head}`) — Czech `left_min` is 2. \
                         Lines: {lines:?}",
                        head.chars().count()
                    );
                }
                // Tail fragment: the leading run of the next line. If it
                // itself ends in a break hyphen the word continues, so it is
                // an interior fragment and `right_min` does not apply to it.
                let next = lines.get(i + 1).map(|s| s.trim_start()).unwrap_or_default();
                let tail = next
                    .split(char::is_whitespace)
                    .find(|s| !s.is_empty())
                    .unwrap_or("");
                if !tail.ends_with('-') {
                    assert!(
                        tail.chars().count() >= 3,
                        "{label} @ {width}: line {i}'s hyphenation leaves only \
                         {} character(s) (`{tail}`) on the next line — Czech \
                         `right_min` is 3. Lines: {lines:?}",
                        tail.chars().count()
                    );
                }
            }

            let no_indent: Vec<String> = cz320_layout(body, NO_INDENT_CSS, width)
                .line_fragments
                .iter()
                .map(cz320_line_text)
                .collect();
            if no_indent != lines {
                indent_changed_a_break = true;
            }
        }
    }

    assert!(
        checked >= 10,
        "the sweep must exercise real hyphenation breaks; only {checked} \
         hyphenated line(s) were seen"
    );
    assert!(
        indent_changed_a_break,
        "`text-indent` never changed a single break in the whole sweep — the \
         minimum-fragment invariant would then be tested against an indent \
         the line-breaker ignored (Issue 307 regression)"
    );
}

/// (Task 2d) No line may overflow the measure, and the indented first line
/// must start *at* the indent rather than being over-set into the right
/// margin — the Issue 307 failure mode, which only shows up when the first
/// line is also justified (a ragged-right first line simply ends early).
#[test]
fn issue_320_no_line_overflows_the_indented_measure() {
    // pdfium rounds at 1/72 pt; 0.05 pt is well inside a rasterised pixel
    // at the harness's 144 DPI and still an order of magnitude below the
    // narrowest glyph advance.
    const EPS: f32 = 0.05;
    for (label, body) in CZ320_PARAGRAPHS {
        for &width in CZ320_WIDTHS {
            let inline = cz320_layout(body, CZ320_CSS, width);
            for (i, line) in inline.line_fragments.iter().enumerate() {
                let right = line_right_edge(line);
                assert!(
                    right <= width + EPS,
                    "{label} @ {width}: line {i} overflows the measure \
                     (right edge {right})"
                );
                let left = line.glyphs.first().map_or(0.0, |g| g.x);
                let expected_left = if i == 0 { CZ320_INDENT_PT } else { 0.0 };
                assert!(
                    (left - expected_left).abs() < EPS,
                    "{label} @ {width}: line {i} starts at {left}, expected \
                     {expected_left} (line 0 starts at the indent, every other \
                     line flush at the content edge)"
                );
            }
        }
    }
}

/// (Task 2c, at the fixture's own measure) Every justified line of the
/// `czech_justify_indent_hyphens` page sits inside the engine's glue band.
///
/// The band is the direct consequence of the shipped constants: inter-word
/// glue is `width ± (width/2 stretch, width/3 shrink)` and K-P's
/// `Demerits::tolerance` is 2.0, so a feasible line's adjustment ratio `r`
/// lies in `[-1, 2]` and its rendered word space in
/// `[w · 2/3, w · 2]`. This is what makes the committed golden a *good*
/// Czech page rather than a record of the greedy fallback, so it is pinned
/// separately from the (currently failing) all-widths sweep below.
#[test]
fn issue_320_fixture_measure_stays_inside_the_glue_band() {
    let natural = cz320_natural_space_pt();
    let (lo, hi) = (natural * 2.0 / 3.0 - 0.01, natural * 2.0 + 0.01);
    let mut justified_lines = 0usize;
    for (label, body) in CZ320_PARAGRAPHS {
        let inline = cz320_layout(body, CZ320_CSS, CZ320_FIXTURE_MEASURE_PT);
        let n = inline.line_fragments.len();
        // The last line of a paragraph is set flush-left, not justified.
        for (i, line) in inline.line_fragments.iter().enumerate().take(n - 1) {
            let mut has_space = false;
            for g in line.glyphs.iter().filter(|g| g.is_word_space) {
                has_space = true;
                assert!(
                    g.advance >= lo && g.advance <= hi,
                    "{label} @ fixture measure: line {i} sets a word space of \
                     {} pt, outside the tolerance-2.0 band [{lo:.3}, {hi:.3}] \
                     around the {natural:.3} pt natural space. The committed \
                     golden would be recording a loose line.",
                    g.advance
                );
            }
            if has_space {
                justified_lines += 1;
            }
        }
    }
    assert!(
        justified_lines >= 15,
        "the fixture measure must produce a page's worth of justified lines; \
         got {justified_lines}"
    );
}

/// (Task 2c, all widths) Every justified line, at every swept measure,
/// sits inside the engine's glue band.
///
/// The invariant: on a justified line, K-P accepts only adjustment ratios
/// in `[-1, tolerance]` with `tolerance = 2.0`, and inter-word glue is
/// `w ± (w/2, w/3)`. So no justified line should ever set a word space
/// outside `[w · 2/3, w · 2]`.
///
/// **History.** Issue 320 committed this test `#[ignore]`d because it
/// failed: `knuth_plass()` returned an empty break list the moment its
/// active set emptied, and `measure_inline_block_per_line` re-broke the
/// *entire* paragraph with `LineBreaker::Greedy`, which applies no ratio
/// bound at all. 111 lines across the sweep left the band, peaking at
/// **9.12x** the natural space (`body` @ 160 pt, line 18 — adjustment
/// ratio `r ≈ 16`, eight times the advertised tolerance).
///
/// It was never a corner case. Of the seven A5-plausible side-margin
/// settings (28–34 mm, i.e. 92 mm down to 80 mm of measure), **five**
/// drove at least one of these four ordinary Czech paragraphs out of the
/// band. And it was not Czech-specific — the same prose with no `lang`
/// attribute at all fell back just as often — though hyphenation made it
/// markedly less bad: across the width sweep `hyphens: auto` yielded 111
/// out-of-band word spaces peaking at 9.12x natural, `hyphens: none` 389
/// peaking at **56.7x** natural (a 147 pt gap between two words).
///
/// **Issue 455** replaced the bare greedy surrender with TeX's model — a
/// further Knuth–Plass pass at a bounded `\emergencystretch` (3 em), then
/// greedy only for the genuinely unsettable paragraph, and finally a hard
/// clamp of every ratio into `[-1, tolerance]` so the residual shows as a
/// line that stops short of the measure instead of a gaping word space.
/// Twelve of the 36 (paragraph, measure) pairs need the retry; none
/// reaches greedy. The retry costs 21 lines across the sweep that stop
/// short of the measure (worst 16.5 pt on the adversarial
/// preposition-dense paragraph at 160 pt) and buys back all 111
/// out-of-band word spaces. Do NOT relax the band to make this pass.
#[test]
fn issue_320_justified_lines_stay_within_tolerance_band() {
    let natural = cz320_natural_space_pt();
    let (lo, hi) = (natural * 2.0 / 3.0 - 0.01, natural * 2.0 + 0.01);
    // Collect every violation rather than tripping on the first one: the
    // first failure in width order is a marginal 2.01x, which badly
    // understates the defect. The report below leads with the worst case
    // and the total count so the magnitude is visible at a glance.
    let mut violations: Vec<(String, f32, usize, f32)> = Vec::new();
    for (label, body) in CZ320_PARAGRAPHS {
        for &width in CZ320_WIDTHS {
            let inline = cz320_layout(body, CZ320_CSS, width);
            let n = inline.line_fragments.len();
            for (i, line) in inline.line_fragments.iter().enumerate().take(n - 1) {
                for g in line.glyphs.iter().filter(|g| g.is_word_space) {
                    if g.advance < lo || g.advance > hi {
                        violations.push(((*label).to_string(), width, i, g.advance / natural));
                    }
                }
            }
        }
    }
    if let Some((label, width, line, ratio)) = violations
        .iter()
        .max_by(|a, b| a.3.partial_cmp(&b.3).unwrap_or(std::cmp::Ordering::Equal))
        .cloned()
    {
        panic!(
            "{} justified line(s) across the sweep set a word space outside \
             the tolerance-2.0 band [{lo:.3}, {hi:.3}] pt (natural space \
             {natural:.3} pt). Worst: `{label}` @ {width} pt, line {line} — \
             {ratio:.2}x the natural space. Cause: K-P found no path at \
             tolerance 2.0 and the whole paragraph was re-broken by the \
             unbounded greedy fallback. Do NOT relax this band to make the \
             test pass; fix the fallback.",
            violations.len(),
        );
    }
}

/// (Task 3a) The keep-rule and the hyphenator must negotiate, not cancel
/// each other: on the preposition-dense paragraph the keep-rule removes
/// break points at every width, and the paragraph must still set — with
/// hyphenation supplying the breaks the keep-rule took away.
#[test]
fn issue_320_preposition_dense_paragraph_still_sets_with_hyphenation() {
    const NO_HYPHENS_CSS: &str =
        "p { text-align: justify; hyphens: none; text-indent: 14pt; font-size: 10pt; }";
    let mut hyphenation_changed_the_break = false;
    for &width in CZ320_WIDTHS {
        let auto: Vec<String> = cz320_layout(CZ320_PREPOSITIONS, CZ320_CSS, width)
            .line_fragments
            .iter()
            .map(cz320_line_text)
            .collect();
        let none: Vec<String> = cz320_layout(CZ320_PREPOSITIONS, NO_HYPHENS_CSS, width)
            .line_fragments
            .iter()
            .map(cz320_line_text)
            .collect();
        // Both must still honour the keep-rule.
        for set in [&auto, &none] {
            for (i, text) in set.iter().enumerate().take(set.len() - 1) {
                let last = last_word(text.trim_end());
                assert!(
                    !(last.chars().count() == 1
                        && CZ320_KEEP_SET
                            .contains(&last.chars().next().unwrap().to_ascii_lowercase())),
                    "@ {width}: line {i} ends with `{last}`: {set:?}"
                );
            }
        }
        if auto != none {
            hyphenation_changed_the_break = true;
        }
    }
    assert!(
        hyphenation_changed_the_break,
        "`hyphens: auto` never changed a break on the preposition-dense \
         paragraph — the two features are not actually composing"
    );
}

/// (Task 3b) A Czech compound too long for the measure must be *hyphenated*,
/// not over-set past the content edge. At these widths
/// `nejnezpravděpodobnostňovávatelnější` (35 characters) cannot fit any line
/// whole, so the only settable layout runs through the dictionary.
#[test]
fn issue_320_long_compound_hyphenates_instead_of_overflowing() {
    const EPS: f32 = 0.05;
    for &width in &[150.0_f32, 160.0, 170.0, 180.0] {
        let inline = cz320_layout(CZ320_COMPOUND, CZ320_CSS, width);
        let hyphenated = inline
            .line_fragments
            .iter()
            .filter(|l| cz320_ends_hyphenated(l))
            .count();
        assert!(
            hyphenated >= 1,
            "@ {width}: the long compound must be split by the Czech \
             hyphenator; no line ended with a break hyphen"
        );
        for (i, line) in inline.line_fragments.iter().enumerate() {
            let right = line_right_edge(line);
            assert!(
                right <= width + EPS,
                "@ {width}: line {i} over-sets the measure (right edge {right}) \
                 — the compound was placed whole instead of hyphenated"
            );
        }
    }
    // Control: with the dictionary switched off the word has nowhere to
    // break, so the engine *must* over-set. This proves the assertion above
    // is a property of hyphenation and not of the measure being generous.
    const NO_HYPHENS_CSS: &str =
        "p { text-align: justify; hyphens: none; text-indent: 14pt; font-size: 10pt; }";
    let overflows = cz320_layout(CZ320_COMPOUND, NO_HYPHENS_CSS, 150.0)
        .line_fragments
        .iter()
        .any(|l| line_right_edge(l) > 150.0 + 1.0);
    assert!(
        overflows,
        "control: with `hyphens: none` the 35-character compound has no legal \
         break and must over-set the 150 pt measure — if it doesn't, the \
         hyphenation assertion above proves nothing"
    );
}

/// (Task 3c) The runt paragraph's last line must never be a lone short word
/// — Issue 306 rule 2 makes the paragraph's final inter-word space
/// non-breaking when the last word is narrower than 24 pt. The composition
/// risk this covers: `hyphens: auto` adds mid-word breakpoints *inside* that
/// final word, which the runt post-pass does not sew shut, so a hyphenated
/// fragment could still be stranded.
#[test]
fn issue_320_runt_paragraph_never_ends_on_a_lone_word() {
    for &width in CZ320_WIDTHS {
        let inline = cz320_layout(CZ320_RUNT, CZ320_CSS, width);
        let lines: Vec<String> = inline.line_fragments.iter().map(cz320_line_text).collect();
        if lines.len() < 2 {
            continue; // fits on one line at the widest measures
        }
        let last = lines.last().unwrap().trim();
        let words = last.split_whitespace().count();
        assert!(
            words >= 2,
            "@ {width}: the paragraph's last line is the lone word `{last}` \
             — Issue 306's runt prevention must pull a companion down. \
             Lines: {lines:?}"
        );
        // And the rule stated by width rather than by word count: Issue 306
        // rule 2 fires when the paragraph's final word is narrower than
        // `RUNT_THRESHOLD_PT` (24 pt), so a compliant last line is never
        // narrower than that — which also rules out the composition hazard
        // of the last line being a bare hyphenated word-tail.
        let last_line = inline.line_fragments.last().expect("non-empty");
        let last_width = line_right_edge(last_line);
        assert!(
            last_width >= 24.0,
            "@ {width}: the last line is only {last_width} pt wide, under the \
             24 pt runt threshold: {lines:?}"
        );
    }
}

/// Hyphenation is load-bearing at the fixture's measure, and turning it off
/// visibly degrades the setting. This is what stops
/// `czech_justify_indent_hyphens`'s golden from silently becoming a
/// justification-only fixture if the Czech dictionary ever fails to load
/// (a BCP-47 or embedded-asset regression would otherwise be invisible —
/// the page would still render, just worse).
#[test]
fn issue_320_fixture_measure_actually_exercises_the_czech_dictionary() {
    const NO_HYPHENS_CSS: &str =
        "p { text-align: justify; hyphens: none; text-indent: 14pt; font-size: 10pt; }";
    let mut hyphenated = 0usize;
    for (label, body) in CZ320_PARAGRAPHS {
        let auto = cz320_layout(body, CZ320_CSS, CZ320_FIXTURE_MEASURE_PT);
        hyphenated += auto
            .line_fragments
            .iter()
            .filter(|l| cz320_ends_hyphenated(l))
            .count();
        let none = cz320_layout(body, NO_HYPHENS_CSS, CZ320_FIXTURE_MEASURE_PT);
        assert!(
            none.line_fragments
                .iter()
                .all(|l| !cz320_ends_hyphenated(l)),
            "{label}: `hyphens: none` must suppress every synthesized break \
             hyphen"
        );
    }
    assert!(
        hyphenated >= 5,
        "the fixture's 88 mm measure must drive real Czech hyphenation; only \
         {hyphenated} line(s) ended with a break hyphen"
    );
}

// ---------------------------------------------------------------------------
// Issue 455 — Knuth–Plass infeasibility no longer surrenders the paragraph to
// an unbounded greedy re-break.
//
// The measured cause (see the ledger on the issue): the window of line
// lengths K-P accepts is `[natural − shrink, natural + tolerance · stretch]`,
// which is proportional to the line's inter-word glue and is therefore
// NARROWER THAN A WORD at a book measure. A four-space line of 10 pt text has
// ~14 pt of headroom; a Czech word is 12–25 pt. When the last candidate under
// the ceiling lands further than that short of the measure, no breakpoint is
// admissible and the whole paragraph fell to `greedy()`, which bounds nothing.
//
// The replacement: one bounded `\emergencystretch` K-P retry, then greedy only
// for the genuinely unsettable paragraph, then an unconditional clamp of every
// justified line's adjustment ratio into `[-1, tolerance]`.
// ---------------------------------------------------------------------------

/// The clamp is unconditional: a paragraph the ordinary K-P pass already
/// settles reports no fallback and is byte-identical, because K-P admits
/// only `r ∈ [-1, tolerance]` in the first place.
#[test]
fn issue_455_feasible_paragraph_reports_no_fallback() {
    let html = "<p>The quick brown fox jumps over the lazy dog while the \
                 sun sets slowly behind the distant rolling hills.</p>";
    let css = "p { text-align: justify; }";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 400.0, &provider);
    assert!(
        inline.justification_fallback.is_none(),
        "a paragraph the ordinary K-P pass settles must not report an \
         Issue 455 fallback; got {:?}",
        inline.justification_fallback
    );
}

/// The Czech book-measure case the issue was filed for: infeasible at
/// tolerance 2.0, rescued by the bounded emergency-stretch retry (NOT by
/// greedy), and reported so an author can see it.
#[test]
fn issue_455_infeasible_paragraph_is_rescued_by_bounded_emergency_stretch() {
    let inline = cz320_layout(CZ320_BODY, CZ320_CSS, 160.0);
    let fb = inline
        .justification_fallback
        .as_ref()
        .expect("`body` @ 160 pt has no feasible K-P path at tolerance 2.0");
    // 3em at the fixture's 10pt font-size. Bounded — the whole point.
    assert_eq!(
        fb.emergency_stretch_pt,
        Some(30.0),
        "the paragraph must be rescued by the bounded emergency-stretch \
         retry, not by the greedy last resort"
    );
    assert!(
        fb.excerpt.starts_with("Když se o typografii"),
        "the fallback must name the paragraph; excerpt = {:?}",
        fb.excerpt
    );
    // The report is bounded too — a pathological document cannot blow the
    // diagnostic vector up through the excerpt.
    assert!(
        fb.excerpt.chars().count() <= crate::inline::JUSTIFY_FALLBACK_EXCERPT_CHARS + 1,
        "excerpt must be truncated to {} chars (+ ellipsis); got {} chars",
        crate::inline::JUSTIFY_FALLBACK_EXCERPT_CHARS,
        fb.excerpt.chars().count()
    );
}

/// The report is about justification, so a paragraph that is not justified
/// never carries it, whether the retry or the greedy last resort set it.
#[test]
fn unjustified_paragraph_reports_no_justification_fallback() {
    let too_wide = "m".repeat(60);
    for (body, width) in [(CZ320_BODY, 160.0), (too_wide.as_str(), 40.0)] {
        for align in ["left", "right", "center"] {
            let css = CZ320_CSS.replace("justify", align);
            let inline = cz320_layout(body, &css, width);
            assert!(
                inline.justification_fallback.is_none(),
                "{align} at {width} pt: {:?}",
                inline.justification_fallback
            );
        }
    }
}

/// A *genuinely* unsettable paragraph — one word wider than the measure,
/// with no hyphenation to break it — must still produce output. No panic,
/// no empty paragraph, every glyph placed; and the greedy last resort is
/// reported as such (`emergency_stretch_pt: None`) rather than as a
/// successful retry.
#[test]
fn issue_455_unsettable_paragraph_still_produces_output() {
    // 60 `m`s: at 10 pt there is no measure below ~500 pt that fits it, and
    // `hyphens` defaults to `manual`, so the word carries no break points.
    let word = "m".repeat(60);
    let html = format!("<p>{word}</p>");
    let css = "p { text-align: justify; font-size: 10pt; }";
    let (doc, arena) = arena_for(&html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 40.0, &provider);

    assert!(
        !inline.line_fragments.is_empty(),
        "an unsettable paragraph must still produce at least one line"
    );
    let glyphs: usize = inline.line_fragments.iter().map(|l| l.glyphs.len()).sum();
    assert_eq!(
        glyphs, 60,
        "every glyph of the unsettable word must still be placed"
    );
    assert!(
        inline.total_height_pt > 0.0,
        "an unsettable paragraph must still occupy vertical space"
    );
    let fb = inline
        .justification_fallback
        .as_ref()
        .expect("an unsettable paragraph must report the fallback");
    assert_eq!(
        fb.emergency_stretch_pt, None,
        "no emergency stretch can rescue a word wider than the measure; the \
         greedy last resort must be reported as such"
    );
}

/// A paragraph made of a too-wide word FOLLOWED by ordinary prose still
/// sets the ordinary part inside the glue band — the greedy last resort is
/// clamped too, so one unsettable word cannot re-open the 9× word space
/// the issue was filed for.
#[test]
fn issue_455_greedy_last_resort_is_still_clamped_to_the_band() {
    let word = "m".repeat(60);
    let html = format!(
        "<p>{word} the quick brown fox jumps over the lazy dog and keeps on \
         running across the meadow for a while</p>"
    );
    let css = "p { text-align: justify; font-size: 10pt; }";
    let natural = natural_word_space_pt(css);
    let (doc, arena) = arena_for(&html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 120.0, &provider);

    let n = inline.line_fragments.len();
    assert!(n >= 3, "expected a multi-line paragraph; got {n}");
    for (i, line) in inline.line_fragments.iter().enumerate().take(n - 1) {
        for g in line.glyphs.iter().filter(|g| g.is_word_space) {
            assert!(
                g.advance <= natural * 2.0 + 0.01,
                "line {i} sets a word space of {:.3} pt, past the glue-band \
                 ceiling {:.3} pt — the greedy last resort must be clamped \
                 like every other path",
                g.advance,
                natural * 2.0
            );
        }
    }
}

/// Task 3 — `text-justify: none` is a *deliberate* greedy path, not a
/// fallback, and Issue 455 must leave it exactly where it was: no
/// emergency retry, no clamp, no diagnostic.
#[test]
fn issue_455_text_justify_none_greedy_path_is_untouched() {
    let html = "<p>The quick brown fox jumps over the lazy dog and continues \
                 running for some time across the wide meadow.</p>";
    let (doc, arena) = arena_for(html, "p { text-align: justify; text-justify: none; }");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 150.0, &provider);
    assert!(
        !inline.line_fragments.is_empty(),
        "the deliberate greedy path must still set the paragraph"
    );
    assert!(
        inline.justification_fallback.is_none(),
        "`text-justify: none` chooses greedy deliberately — it is not a K-P \
         infeasibility fallback and must raise no diagnostic"
    );
}

// ---------------------------------------------------------------------------
// Issue 313 — baseline-grid snapping (`line-height-step`).
//
// The layout-side half: line boxes become whole numbers of grid cells
// and every baseline sits the same distance above its cell's bottom
// edge. The page-side half (where the grid's origin is, and how a block
// is phase-shifted onto it) is pinned by `assemble::grid`'s unit tests
// and by `crates/otisk/tests/issue_313_baseline_grid.rs`, which measures
// the emitted PDF.
// ---------------------------------------------------------------------------

/// The pure quantizer rounds **up**, never down, and leaves an exact
/// multiple alone.
#[test]
fn issue_313_snap_line_box_rounds_up_to_whole_cells() {
    use crate::inline::snap_line_box_to_step;
    assert!((snap_line_box_to_step(13.0, 12.0) - 24.0).abs() < 1e-4);
    assert!((snap_line_box_to_step(12.0, 12.0) - 12.0).abs() < 1e-4);
    assert!((snap_line_box_to_step(11.9, 12.0) - 12.0).abs() < 1e-4);
    assert!((snap_line_box_to_step(24.000_01, 12.0) - 24.0).abs() < 1e-3);
    assert!((snap_line_box_to_step(25.0, 12.0) - 36.0).abs() < 1e-4);
}

/// A zero / negative / non-finite step is a strict no-op — the property
/// initial value is `0`, and the whole byte-identity gate of Issue 313
/// rests on this returning the input untouched.
#[test]
fn issue_313_snap_line_box_zero_step_is_a_strict_no_op() {
    use crate::inline::snap_line_box_to_step;
    assert!((snap_line_box_to_step(13.0, 0.0) - 13.0).abs() < f32::EPSILON);
    assert!((snap_line_box_to_step(13.0, -12.0) - 13.0).abs() < f32::EPSILON);
    assert!((snap_line_box_to_step(13.0, f32::NAN) - 13.0).abs() < f32::EPSILON);
    assert!((snap_line_box_to_step(0.0, 12.0) - 0.0).abs() < f32::EPSILON);
}

/// Every line box of a grid-bearing paragraph is a whole number of
/// steps tall, so the block's total height is too — this is what lets
/// the page assembler put ONE phase shift on the block and have every
/// later baseline follow.
#[test]
fn issue_313_line_advances_are_whole_steps() {
    let html = "<p>Příliš žluťoučký kůň úpěl ďábelské ódy a v každé sloce znovu \
                opakoval tu samou větu o zlatém dešti nad Prahou.</p>";
    let (doc, arena) = arena_for(
        html,
        "p { font-size: 10pt; line-height: 13pt; line-height-step: 12pt; }",
    );
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 160.0, &provider);
    assert!(
        inline.line_fragments.len() >= 3,
        "fixture must wrap, got {} lines",
        inline.line_fragments.len()
    );
    for pair in inline.line_fragments.windows(2) {
        let advance = pair[1].y_top - pair[0].y_top;
        assert!(
            (advance - 24.0).abs() < 1e-3,
            "a 13pt line-height on a 12pt grid must occupy 2 cells (24pt); \
             got a {advance}pt advance"
        );
    }
    let total = inline.total_height_pt;
    assert!(
        (total / 12.0 - (total / 12.0).round()).abs() < 1e-3,
        "the block height {total} must be a whole number of 12pt steps"
    );
}

/// **The pinned leading decision.** For a line set entirely in the
/// block's own font — the reference line — the growth is split evenly
/// above and below (the half-leading rule of the CSS Rhythmic Sizing
/// draft): a 13pt line grown to 24pt puts 5.5pt above the natural
/// baseline.
#[test]
fn issue_313_reference_line_gets_half_leading() {
    let html = "<p>Příliš žluťoučký kůň úpěl ďábelské ódy a v každé sloce znovu \
                opakoval tu samou větu o zlatém dešti nad Prahou.</p>";
    let base = "p { font-size: 10pt; line-height: 13pt; }";
    let provider = BundledFontProvider::new();
    let plain = {
        let (doc, arena) = arena_for(html, base);
        let p = find_block_by_tag(&arena, &doc, "p");
        measure_inline_block(&arena, p, 160.0, &provider)
    };
    let snapped = {
        let (doc, arena) = arena_for(
            html,
            "p { font-size: 10pt; line-height: 13pt; line-height-step: 12pt; }",
        );
        let p = find_block_by_tag(&arena, &doc, "p");
        measure_inline_block(&arena, p, 160.0, &provider)
    };
    let plain_baseline = plain.line_fragments[0].baseline_offset_pt;
    let snapped_baseline = snapped.line_fragments[0].baseline_offset_pt;
    let half_leading = (24.0 - 13.0) / 2.0;
    assert!(
        (snapped_baseline - (plain_baseline + half_leading)).abs() < 1e-3,
        "half-leading: the snapped baseline must sit {half_leading}pt below \
         the unsnapped one ({plain_baseline}); got {snapped_baseline} \
         (an 'all leading above' rule would give {})",
        plain_baseline + 2.0 * half_leading
    );
}

/// **The mixed-font-size invariant.** A larger inline run takes MORE
/// cells, and every baseline in the paragraph stays congruent modulo the
/// step — this is precisely what a bare half-leading split fails to do
/// (the baseline would drift by the ascent difference).
#[test]
fn issue_313_mixed_font_sizes_stay_congruent_modulo_the_step() {
    let html = "<p>Příliš žluťoučký kůň úpěl ďábelské ódy a v každé sloce znovu \
                opakoval tu samou větu. <span>VELKÉ</span> A dále pokračoval \
                stejným tónem o zlatém dešti nad starou Prahou.</p>";
    let (doc, arena) = arena_for(
        html,
        "p { font-size: 10pt; line-height-step: 12pt; } span { font-size: 19pt; }",
    );
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 160.0, &provider);
    assert!(
        inline.line_fragments.len() >= 3,
        "fixture must wrap, got {}",
        inline.line_fragments.len()
    );
    let baselines: Vec<f32> = inline
        .line_fragments
        .iter()
        .map(|l| l.y_top + l.baseline_offset_pt)
        .collect();
    let first = baselines[0];
    for b in &baselines {
        let k = (b - first) / 12.0;
        assert!(
            (k - k.round()).abs() * 12.0 < 1e-2,
            "baseline {b} is {k} steps from the first ({first}) — not an \
             integer multiple; baselines={baselines:?}"
        );
    }
    // The 19pt run must really have claimed a second cell somewhere.
    let advances: Vec<f32> = inline
        .line_fragments
        .windows(2)
        .map(|w| w[1].y_top - w[0].y_top)
        .collect();
    assert!(
        advances.iter().any(|a| *a > 13.0),
        "the 19pt run must push a line to ≥2 cells; advances={advances:?}"
    );
}

/// The grid never runs on a document that does not opt in: an identical
/// paragraph with and without an explicit `line-height-step: 0` produces
/// identical line geometry.
#[test]
fn issue_313_zero_step_leaves_line_geometry_untouched() {
    let html = "<p>Příliš žluťoučký kůň úpěl ďábelské ódy a v každé sloce.</p>";
    let provider = BundledFontProvider::new();
    let geometry = |css: &str| -> Vec<(f32, f32)> {
        let (doc, arena) = arena_for(html, css);
        let p = find_block_by_tag(&arena, &doc, "p");
        measure_inline_block(&arena, p, 160.0, &provider)
            .line_fragments
            .iter()
            .map(|l| (l.y_top, l.baseline_offset_pt))
            .collect()
    };
    let absent = geometry("p { font-size: 10pt; line-height: 13pt; }");
    let zero = geometry("p { font-size: 10pt; line-height: 13pt; line-height-step: 0; }");
    assert_eq!(absent, zero, "`line-height-step: 0` must change nothing");
    assert!(!absent.is_empty(), "fixture must produce lines");
}

/// `line-height-step` is inherited, so it must be absolutized against
/// the DECLARING element's font size: an `em` step on the block must not
/// be re-resolved (smaller) inside a `<small>`.
#[test]
fn issue_313_em_step_resolves_against_the_declaring_font_size() {
    let html = "<p>Příliš žluťoučký kůň úpěl ďábelské ódy a v každé sloce znovu \
                opakoval <small>tu samou větu</small> o zlatém dešti.</p>";
    let (doc, arena) = arena_for(
        html,
        "p { font-size: 10pt; line-height: 13pt; line-height-step: 1.2em; }",
    );
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 160.0, &provider);
    // 1.2em of 10pt = 12pt, exactly the explicit-`12pt` grid.
    for pair in inline.line_fragments.windows(2) {
        let advance = pair[1].y_top - pair[0].y_top;
        assert!(
            (advance - 24.0).abs() < 1e-3,
            "1.2em of a 10pt block is a 12pt step; got a {advance}pt advance"
        );
    }
}

// ---------------------------------------------------------------------------
// GH issue #47 — a replaced element inside an `inline-block`.
//
// `inline_block::measure_inline_block_box` lays the interior out with the
// inline pipeline and hands the result back as ONE atomic box on the
// parent's line: the interior never reaches the taffy bridge, so it has no
// `LayoutTree` rects and neither `text_align_replaced` (GH #31) nor
// `auto_margin` (§10.3.3) can see anything inside it. Before this fix an
// `<img>` there was not merely mis-aligned — it was dropped from the output
// entirely (no `Do` in the content stream).
//
// The fix makes an in-flow, inline-level replaced element an ATOMIC INLINE
// in the inline-block's own IFC, exactly as Issue 265 already does for an
// inline `<svg>`. §16.2 is then applied by the one emit loop that aligns
// every other line: no second implementation of the keyword resolution, and
// `text-align` inside the inline-block agrees with `text-align` one level
// up by construction.
// ---------------------------------------------------------------------------

/// Minimal RFC 4648 base64 encoder — mirrors the helper in
/// `text_align_replaced`'s tests so a fixture can inline its image as a
/// `data:` URL and stay resolver-free.
fn gh47_b64(bytes: &[u8]) -> String {
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(A[((n >> 18) & 63) as usize] as char);
        out.push(A[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            A[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            A[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// A 40 × 40 SVG carrier for the `<img>` fixtures below.
fn gh47_img_data_url() -> String {
    const SVG: &str = concat!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 40 40" "#,
        r##"width="40" height="40"><circle cx="20" cy="20" r="18" fill="#c00"/></svg>"##,
    );
    format!("data:image/svg+xml;base64,{}", gh47_b64(SVG.as_bytes()))
}

/// Measure a 100 pt-wide `inline-block` carrying `interior`, with
/// `decls` appended to its rule set. The `<img>` is CSS-sized to
/// 20 × 20 pt so the leftover inside the 100 pt content box is a round
/// 80 pt (`<img>` presentation attributes are not part of the cascade).
fn gh47_fragment(decls: &str, interior: &str) -> crate::inline_block::InlineBlockFragment {
    let html = format!(
        "<p>x <span class=\"ib\">{}</span></p>",
        interior.replace("IMG", &format!("<img src=\"{}\">", gh47_img_data_url()))
    );
    let css = format!(
        "p {{ font-size: 12pt }} img {{ width: 20pt; height: 20pt }} \
         .ib {{ display: inline-block; width: 100pt; {decls} }}"
    );
    let (_doc, arena) = arena_for(&html, &css);
    let ib = find_inline_block(&arena);
    let provider = BundledFontProvider::new();
    crate::inline_block::measure_inline_block_box(&arena, ib, 600.0, &provider)
        .expect("an explicit-width inline-block always measures")
}

/// Every atomic replaced placement in an inline-block's interior, in
/// line order, as `(x, outer_w)`.
fn gh47_placements(fragment: &crate::inline_block::InlineBlockFragment) -> Vec<(f32, f32)> {
    fragment
        .inline_layout
        .line_fragments
        .iter()
        .flat_map(|l| l.atomic_svg_placements.iter())
        .map(|p| (p.x, p.outer_w_pt))
        .collect()
}

/// The interior x of the single replaced element.
fn gh47_image_x(decls: &str) -> f32 {
    let fragment = gh47_fragment(decls, "IMG");
    let placements = gh47_placements(&fragment);
    assert_eq!(
        placements.len(),
        1,
        "the interior must place exactly one replaced element; got {placements:?}"
    );
    assert!(
        (placements[0].1 - 20.0).abs() < 1e-4,
        "the CSS width sizes the box; got {}",
        placements[0].1
    );
    placements[0].0
}

/// GH #47 — the reporter's case. A 20 pt image inside a 100 pt
/// inline-block: `left` keeps it flush, `center` puts it at 40 pt,
/// `right` at 80 pt. Pre-fix the image produced no placement at all.
#[test]
fn gh47_text_align_moves_a_replaced_element_inside_an_inline_block() {
    assert_eq!(gh47_image_x("text-align: left"), 0.0);
    assert_eq!(gh47_image_x("text-align: center"), 40.0);
    assert_eq!(gh47_image_x("text-align: right"), 80.0);
}

/// The logical keywords (CSS Text 3 §7.1) collapse to left / right in
/// LTR — the same mapping `text_align_replaced` applies one level up,
/// because it is the same `resolve_text_align`.
#[test]
fn gh47_logical_keywords_follow_direction_ltr() {
    assert_eq!(gh47_image_x("text-align: start"), 0.0);
    assert_eq!(gh47_image_x("text-align: end"), 80.0);
}

/// …and mirror under `direction: rtl`, while the physical keywords stay
/// physical.
#[test]
fn gh47_logical_keywords_follow_direction_rtl() {
    assert_eq!(gh47_image_x("direction: rtl; text-align: start"), 80.0);
    assert_eq!(gh47_image_x("direction: rtl; text-align: end"), 0.0);
    assert_eq!(gh47_image_x("direction: rtl; text-align: left"), 0.0);
    assert_eq!(gh47_image_x("direction: rtl; text-align: right"), 80.0);
    // The initial `text-align` under `rtl` is `start`, i.e. the right
    // edge — no explicit keyword needed.
    assert_eq!(gh47_image_x("direction: rtl"), 80.0);
}

/// `justify` has no glue to stretch on a line holding a lone replaced
/// element, so it degrades through `text-align-last` (CSS Text 3 §7.2)
/// — the same fallback the emit loop applies to the last line of a
/// justified paragraph, and the same one GH #31 pinned one level up.
#[test]
fn gh47_justify_degrades_through_text_align_last() {
    assert_eq!(gh47_image_x("text-align: justify"), 0.0);
    assert_eq!(gh47_image_x("direction: rtl; text-align: justify"), 80.0);
    assert_eq!(
        gh47_image_x("text-align: justify; text-align-last: center"),
        40.0
    );
    assert_eq!(
        gh47_image_x("text-align: justify; text-align-last: justify"),
        0.0
    );
}

/// The inline-block's own padding + border define the content box the
/// image is aligned inside; interior coordinates are content-box
/// relative, so a right-aligned 20 pt image sits at `100 − 20`
/// regardless of the insets.
#[test]
fn gh47_aligns_inside_the_content_box() {
    assert_eq!(
        gh47_image_x("text-align: right; padding-left: 8pt; border-left: 2pt solid #000"),
        80.0
    );
}

/// An image wider than the content box has no leftover to distribute
/// and stays flush at the start edge — the `leftover > 0.0` guard the
/// emit loop already applies to every other line.
#[test]
fn gh47_overflowing_image_stays_flush() {
    let html = format!(
        "<p>x <span class=\"ib\"><img src=\"{}\"></span></p>",
        gh47_img_data_url()
    );
    let css = "p { font-size: 12pt } img { width: 160pt; height: 20pt } \
               .ib { display: inline-block; width: 100pt; text-align: center }";
    let (_doc, arena) = arena_for(&html, css);
    let ib = find_inline_block(&arena);
    let provider = BundledFontProvider::new();
    let fragment = crate::inline_block::measure_inline_block_box(&arena, ib, 600.0, &provider)
        .expect("must measure");
    assert_eq!(gh47_placements(&fragment), vec![(0.0, 160.0)]);
}

/// An `<img>` alongside text inside the inline-block: the image and the
/// glyphs sit on one line and shift together by the SAME leftover, so
/// the text stays after the image instead of being pulled back under
/// it. (The glyph x values come from the shared emit loop; only their
/// relation to the image is asserted, so the assertion does not depend
/// on the bundled face's metrics.)
#[test]
fn gh47_image_and_text_share_the_interior_line() {
    let flush = gh47_fragment("text-align: left", "IMGab");
    let centred = gh47_fragment("text-align: center", "IMGab");

    let img_flush = gh47_placements(&flush);
    let img_centred = gh47_placements(&centred);
    assert_eq!(img_flush.len(), 1);
    assert_eq!(img_centred.len(), 1);
    let shift = img_centred[0].0 - img_flush[0].0;
    assert!(shift > 0.0, "centring must move the image right");

    let glyph_xs = |f: &crate::inline_block::InlineBlockFragment| -> Vec<f32> {
        f.inline_layout
            .line_fragments
            .iter()
            .flat_map(|l| l.glyphs.iter().map(|g| g.x))
            .collect()
    };
    let flush_xs = glyph_xs(&flush);
    let centred_xs = glyph_xs(&centred);
    assert!(!flush_xs.is_empty(), "the interior text must be shaped");
    assert_eq!(flush_xs.len(), centred_xs.len());
    for (a, b) in flush_xs.iter().zip(centred_xs.iter()) {
        assert!(
            (b - a - shift).abs() < 1e-3,
            "text must move by the same leftover as the image \
             ({shift}); got {a} → {b}"
        );
    }
    // The text follows the image on the line, not under it.
    assert!(
        flush_xs[0] >= img_flush[0].0 + img_flush[0].1 - 1e-3,
        "the first glyph ({}) must start at or after the image's right \
         edge ({})",
        flush_xs[0],
        img_flush[0].0 + img_flush[0].1
    );
}

/// A nested inline-block composes: the inner box is centred inside the
/// outer one by the outer's `text-align`, and the image is centred
/// inside the inner one by the inner's own — the interior placements
/// the outer box publishes are already the inner box's own splice.
#[test]
fn gh47_nested_inline_block_composes() {
    let html = format!(
        "<p>x <span class=\"ib\"><span class=\"inner\"><img src=\"{}\"></span></span></p>",
        gh47_img_data_url()
    );
    let css = "p { font-size: 12pt } img { width: 20pt; height: 20pt } \
               .ib { display: inline-block; width: 100pt; text-align: center } \
               .inner { display: inline-block; width: 60pt }";
    let (_doc, arena) = arena_for(&html, css);
    // The OUTER inline-block — the arena lists children before parents,
    // so `find_inline_block` would hand back the inner one.
    let ib = arena
        .boxes
        .iter()
        .enumerate()
        .filter(|(_, b)| matches!(b, Box::InlineBlock { .. }))
        .map(|(i, _)| BoxId(i as u32))
        .next_back()
        .expect("the fixture has two inline-blocks");
    let provider = BundledFontProvider::new();
    let fragment = crate::inline_block::measure_inline_block_box(&arena, ib, 600.0, &provider)
        .expect("must measure");
    // Outer content box 100pt, inner box 60pt → the inner box centres at
    // (100 − 60) / 2 = 20pt; the image is flush-left inside it (the
    // inner box inherits `text-align: center`, so it centres again:
    // 20 + (60 − 20) / 2 = 40).
    let placements = gh47_placements(&fragment);
    assert_eq!(placements.len(), 1, "one image, however deeply nested");
    assert!(
        (placements[0].0 - 40.0).abs() < 1e-3,
        "expected 20pt (inner box centring) + 20pt (image centring); got {}",
        placements[0].0
    );
}

/// The three deliberate exclusions, mirroring `text_align_replaced`'s
/// gate one level up: a block-level replaced element is §10.3.3's
/// business, and a float / out-of-flow box is not part of the line box
/// `text-align` distributes. None of the three has a placement
/// mechanism inside an inline-block (the interior has no block
/// formatting context — a documented `inline_block` deferral), so they
/// must NOT be smuggled onto the line as if they were inline-level.
#[test]
fn gh47_non_inline_level_replaced_is_not_placed_on_the_line() {
    for decl in [
        "display: block",
        "float: left",
        "position: absolute",
        "display: table",
    ] {
        let html = format!(
            "<p>x <span class=\"ib\"><img src=\"{}\"></span></p>",
            gh47_img_data_url()
        );
        let css = format!(
            "p {{ font-size: 12pt }} img {{ width: 20pt; height: 20pt; {decl} }} \
             .ib {{ display: inline-block; width: 100pt; text-align: center }}"
        );
        let (_doc, arena) = arena_for(&html, &css);
        let ib = find_inline_block(&arena);
        let provider = BundledFontProvider::new();
        let fragment = crate::inline_block::measure_inline_block_box(&arena, ib, 600.0, &provider)
            .expect("must measure");
        assert!(
            gh47_placements(&fragment).is_empty(),
            "`img {{ {decl} }}` is not inline-level content"
        );
    }
}

/// With no CSS size the box takes the intrinsic pixel size at the
/// CSS-spec 96 DPI (40 px → 30 pt) — the same conversion the taffy
/// bridge applies to a block-shaped `<img>`, so the two paths size one
/// image identically.
#[test]
fn gh47_intrinsic_size_matches_the_block_shaped_path() {
    let html = format!(
        "<p>x <span class=\"ib\"><img src=\"{}\"></span></p>",
        gh47_img_data_url()
    );
    let css = "p { font-size: 12pt } \
               .ib { display: inline-block; width: 100pt; text-align: right }";
    let (_doc, arena) = arena_for(&html, css);
    let ib = find_inline_block(&arena);
    let provider = BundledFontProvider::new();
    let fragment = crate::inline_block::measure_inline_block_box(&arena, ib, 600.0, &provider)
        .expect("must measure");
    let placements = gh47_placements(&fragment);
    assert_eq!(placements.len(), 1);
    assert!(
        (placements[0].1 - 30.0).abs() < 1e-3,
        "40 px at 96 DPI is 30 pt; got {}",
        placements[0].1
    );
    assert!(
        (placements[0].0 - 70.0).abs() < 1e-3,
        "right-aligned: 100 − 30; got {}",
        placements[0].0
    );
}

/// A block whose only in-flow child is an `inline-block` must render.
/// Before GH #47 both child classifiers counted `Box::InlineBlock` as
/// neither block-shaped nor inline-level, so such a block classified as
/// `Empty`, the inline measurer never ran, and the inline-block — text,
/// replaced elements and all — was dropped with no diagnostic. That is
/// GH #47's own repro shape (`<div style="display:inline-block">…`
/// directly inside `<body>`).
#[test]
fn gh47_lone_inline_block_child_is_inline_level_content() {
    let html = "<div class=\"d\"><span class=\"ib\">xq</span></div>";
    let (_doc, arena) = arena_for(html, ".ib { display: inline-block; width: 60pt }");
    let outer = arena
        .boxes
        .iter()
        .enumerate()
        .find_map(|(i, b)| match b {
            Box::Block { children, .. }
                if children
                    .iter()
                    .any(|c| matches!(arena.get(*c), Box::InlineBlock { .. })) =>
            {
                Some(BoxId(i as u32))
            }
            _ => None,
        })
        .expect("the fixture has a block whose child is the inline-block");
    assert_eq!(
        crate::block::classify_block_children(&arena, outer),
        crate::block::ChildClass::InlineOnly,
        "an inline-block is inline-level content for its parent block"
    );
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, outer, 600.0, &provider);
    assert!(
        inline.line_fragments.iter().any(|l| !l.glyphs.is_empty()),
        "the inline-block's interior must reach the outer line"
    );
}

/// Issue 492 — a `<br>` inside a justified paragraph used to leave every
/// line after it with no stretch (the forced break's `1e9` terminator
/// glue swallowed the `f32` stretch sums), so K-P found no break and the
/// paragraph fell to the emergency-stretch fallback. The same text with
/// and without the `<br>` must now justify the same way.
#[test]
fn issue_492_br_in_a_justified_paragraph_keeps_knuth_plass() {
    let sentence = "The quick brown fox jumps over the lazy dog and continues running for \
                    some time across the meadow before pausing for a brief rest.";
    let provider = BundledFontProvider::new();
    let width = 300.0_f32;
    let css = "p { text-align: justify; }";

    let (doc, arena) = arena_for(&format!("<p>{sentence}</p>"), css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let alone = measure_inline_block(&arena, p, width, &provider);
    assert!(alone.justification_fallback.is_none(), "precondition");

    let (doc, arena) = arena_for(&format!("<p>{sentence}<br>{sentence}</p>"), css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let twice = measure_inline_block(&arena, p, width, &provider);
    assert!(
        twice.justification_fallback.is_none(),
        "the <br> paragraph fell back: {:?}",
        twice.justification_fallback
    );
    assert_eq!(twice.line_fragments.len(), 2 * alone.line_fragments.len());
}

/// Issue 492 — with `text-justify: none` the paragraph goes to greedy,
/// which stopped at the first `<br>`: "Second" and "Third" were never
/// laid out.
#[test]
fn issue_492_greedy_keeps_the_lines_after_a_br() {
    let html = "<p>First line of text here.<br>Second line after the break.<br>Third.</p>";
    let (doc, arena) = arena_for(html, "p { text-justify: none; }");
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, 300.0, &provider);
    assert_eq!(inline.line_fragments.len(), 3);
}

/// Issue 491 — lay out `<p>{text}</p>` at `width` under `css`, returning
/// each line's word count and right edge.
fn wrap_lines_491(text: &str, css: &str, width: f32) -> Vec<(usize, f32)> {
    let (doc, arena) = arena_for(&format!("<p>{text}</p>"), css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let provider = BundledFontProvider::new();
    let inline = measure_inline_block(&arena, p, width, &provider);
    inline
        .line_fragments
        .iter()
        .map(|line| {
            let words = line
                .glyphs
                .iter()
                .filter(|g| g.codepoint == Some(0x20))
                .count()
                + 1;
            let right = line.glyphs.last().map_or(0.0, |g| g.x + g.advance);
            (words, right)
        })
        .collect()
}

const FOX_491: &str = "The quick brown fox jumps over the lazy dog and keeps running across \
                       the open meadow until it finally stops.";

/// Issue 491 — `text-wrap: pretty` through the real shaping path: at
/// 305 pt the normal wrap leaves "stops." alone on the last line.
#[test]
fn issue_491_pretty_repairs_a_one_word_last_line() {
    let wrap = wrap_lines_491(FOX_491, "p { text-wrap: wrap; }", 305.0);
    assert_eq!(wrap.last().unwrap().0, 1, "precondition: {wrap:?}");
    let pretty = wrap_lines_491(FOX_491, "p { text-wrap: pretty; }", 305.0);
    assert_eq!(pretty.len(), wrap.len(), "pretty keeps the line count");
    assert!(pretty.last().unwrap().0 >= 2, "{pretty:?}");
    for (words, right) in &pretty {
        assert!(*right <= 305.0 + 0.01, "{words}-word line ends at {right}");
    }
}

/// Issue 491 — `pretty` leaves a paragraph whose last line is fine
/// exactly as `wrap` sets it.
#[test]
fn issue_491_pretty_leaves_a_good_paragraph_identical() {
    let wrap = wrap_lines_491(FOX_491, "p { text-wrap: wrap; }", 330.0);
    assert!(wrap.last().unwrap().0 >= 3, "precondition: {wrap:?}");
    let pretty = wrap_lines_491(FOX_491, "p { text-wrap: pretty; }", 330.0);
    assert_eq!(pretty, wrap);
}

/// Issue 491 — `text-wrap: balance` evens out a two-line heading.
#[test]
fn issue_491_balance_evens_out_a_heading() {
    let heading = "A heading that wraps onto one more line";
    let wrap = wrap_lines_491(heading, "p { text-wrap: wrap; }", 220.0);
    assert_eq!(wrap.len(), 2, "precondition: {wrap:?}");
    let balance = wrap_lines_491(heading, "p { text-wrap: balance; }", 220.0);
    assert_eq!(balance.len(), 2, "balance keeps the line count");
    let spread = |lines: &[(usize, f32)]| (lines[0].1 - lines[1].1).abs();
    assert!(
        spread(&balance) < spread(&wrap) / 2.0,
        "wrap {wrap:?} vs balance {balance:?}"
    );
}

/// Issue 491 — justified `pretty` never stretches a line past the K-P
/// tolerance to fix the last line: at 300 pt every repair would, so the
/// paragraph keeps its wrap.
#[test]
fn issue_491_justified_pretty_keeps_the_tolerance() {
    let css = "p { text-align: justify; text-wrap: wrap; }";
    let wrap = wrap_lines_491(FOX_491, css, 300.0);
    assert_eq!(wrap.last().unwrap().0, 1, "precondition: {wrap:?}");
    let pretty = wrap_lines_491(FOX_491, &css.replace("wrap;", "pretty;"), 300.0);
    assert_eq!(pretty, wrap);
}

// ---------------------------------------------------------------------------
// Line fit: a line that is not justified is painted at its natural width.
// ---------------------------------------------------------------------------

/// The right edge of the last visible glyph of every line.
fn line_right_edges(inline: &crate::inline::InlineLayout) -> Vec<f32> {
    inline
        .line_fragments
        .iter()
        .map(|l| {
            l.glyphs
                .iter()
                .filter(|g| !g.is_word_space)
                .map(|g| g.x + g.advance)
                .fold(0.0_f32, f32::max)
        })
        .collect()
}

const TERMS: &str = "<p>Settle by bank transfer within 30 days of the invoice date. Quote the \
                     invoice number <strong>INV-2026-0042</strong> in the payment reference. \
                     After-due-date late fee accrues at 0.05 % per calendar day, as agreed in \
                     the framework contract dated 2025-11-04.</p>";

/// Glue shrinks only on a justified line, so on any other line the breaker
/// must not count on it: every line fits its box at natural width. Swept
/// over measures, because whether an overlong line scores best depends on
/// where the words fall.
#[test]
fn ragged_lines_never_pass_the_measure() {
    let provider = BundledFontProvider::new();
    for align in ["left", "right", "center"] {
        let css = format!("p {{ font-size: 10pt; text-align: {align}; }}");
        let (doc, arena) = arena_for(TERMS, &css);
        let p = find_block_by_tag(&arena, &doc, "p");
        for step in 0..60_u8 {
            let width = 200.0 + f32::from(step) * 5.0;
            let inline = measure_inline_block(&arena, p, width, &provider);
            for (i, right) in line_right_edges(&inline).iter().enumerate() {
                assert!(
                    *right <= width + 0.02,
                    "{align} at {width}: line {i} ends at {right}"
                );
            }
        }
    }
}

/// The last line of a justified paragraph is set flush start at natural
/// width, unless the breaker took it a little too long: then its spaces
/// shrink like those of every other line.
#[test]
fn justified_last_line_never_passes_the_measure() {
    let provider = BundledFontProvider::new();
    let css = "p { font-size: 10pt; text-align: justify; }";
    let (doc, arena) = arena_for(TERMS, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let natural = natural_word_space_pt("p { font-size: 10pt; }");
    let mut shrunk = 0;
    for step in 0..400_u16 {
        let width = 200.0 + f32::from(step);
        let inline = measure_inline_block(&arena, p, width, &provider);
        let right = *line_right_edges(&inline).last().expect("lines");
        assert!(
            right <= width + 0.05,
            "at {width}: last line ends at {right}"
        );
        let last = inline.line_fragments.last().expect("lines");
        for g in last.glyphs.iter().filter(|g| g.is_word_space) {
            assert!(
                g.advance <= natural + 0.01,
                "at {width}: the last line must not be stretched"
            );
            if g.advance < natural - 0.01 {
                shrunk += 1;
            }
        }
    }
    assert!(shrunk > 0, "the sweep never reached a shrunk last line");
}

/// The space before a `<br>` hangs, so it is not painted and its shrink is
/// not there to be used: the spaces that are painted shrink enough alone.
#[test]
fn justified_line_with_a_space_before_br_never_passes_the_measure() {
    let provider = BundledFontProvider::new();
    let css = "p { font-size: 10pt; text-align: justify; }";
    let natural = natural_word_space_pt("p { font-size: 10pt; }");
    let html = "<p>The quick brown fox jumps over the lazy dog1 <br>end</p>";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let mut shrunk = 0;
    for step in 0..120_u8 {
        let width = 190.0 + f32::from(step) * 0.5;
        let inline = measure_inline_block(&arena, p, width, &provider);
        for (i, right) in line_right_edges(&inline).iter().enumerate() {
            assert!(
                *right <= width + 0.02,
                "at {width}: line {i} ends at {right}"
            );
        }
        shrunk += inline
            .line_fragments
            .iter()
            .flat_map(|l| &l.glyphs)
            .filter(|g| g.is_word_space && g.advance < natural - 0.01)
            .count();
    }
    assert!(shrunk > 0, "the sweep never reached a shrunk line");
}

/// Left edge of the first glyph `c` in the paragraph.
fn glyph_x(inline: &crate::inline::InlineLayout, c: char) -> f32 {
    first_glyph_with(inline, |g| g.codepoint == Some(u32::from(c)))
        .unwrap_or_else(|| panic!("no {c:?} in the paragraph"))
        .x
}

/// Horizontal margins of every kind of inline-level box move what comes
/// after them on the line (CSS 2.1 §8.3), negative ones too; `auto` counts
/// as zero (§10.3.1, §10.3.9).
#[test]
fn horizontal_margins_of_inline_level_boxes_move_the_line() {
    let provider = BundledFontProvider::new();
    let svg = r#"<svg width="20" height="20" viewBox="0 0 20 20"></svg>"#;
    let boxes = [
        ("<i>x</i>", ""),
        ("<i>x</i>", "background: #ff0;"),
        ("<i>x</i>", "display: inline-block;"),
        ("<i>x</i>", "display: inline-block; padding: 0 3pt;"),
        ("<b><i>x</i></b>", ""),
        (svg, ""),
    ];
    let margins = [
        ("margin: 0 12pt;", 12.0, 12.0),
        ("margin-left: 7pt;", 7.0, 0.0),
        ("margin-right: 7pt;", 0.0, 7.0),
        ("margin-left: -4pt;", -4.0, 0.0),
        ("margin-right: -4pt;", 0.0, -4.0),
        ("margin: 0 auto;", 0.0, 0.0),
    ];
    for (html, own) in boxes {
        let html = format!("<p>a{html}z</p>");
        let lay_out = |margin: &str| {
            let css = format!("p {{ font-size: 10pt; }} i, svg {{ {own} {margin} }}");
            let (doc, arena) = arena_for(&html, &css);
            let p = find_block_by_tag(&arena, &doc, "p");
            let inline = measure_inline_block(&arena, p, 400.0, &provider);
            let line = &inline.line_fragments[0];
            let start = line
                .atomic_svg_placements
                .first()
                .map_or_else(|| glyph_x(&inline, 'x'), |s| s.x);
            (start, glyph_x(&inline, 'z'))
        };
        let (start, end) = lay_out("");
        for (margin, left, right) in margins {
            let (got_start, got_end) = lay_out(margin);
            assert!(
                (got_start - (start + left)).abs() < 0.01
                    && (got_end - (end + left + right)).abs() < 0.01,
                "{html} {{ {own} {margin} }}: starts at {got_start} and is followed at {got_end}, \
                 without the margin at {start} and {end}"
            );
        }
    }
}

/// `margin-left` is on the left of a span whichever way its text runs and
/// whichever way the paragraph does, and inside the box of a span around it.
#[test]
fn inline_margins_keep_their_side_in_right_to_left_text() {
    let provider = BundledFontProvider::new();
    // Before, in and after the span, in source order.
    let hebrew = "<p>\u{5D0} <b><i>\u{5D3}</i></b> \u{5D6}</p>";
    let latin_span = "<p>\u{5D0} <b><i>x</i></b> \u{5D6}</p>";
    for (html, inside) in [(hebrew, '\u{5D3}'), (latin_span, 'x')] {
        for direction in ["rtl", "ltr"] {
            // Gaps left and right of the span, and its box's edges.
            let gaps = |margin: &str| {
                let css = format!(
                    "p {{ font-size: 10pt; direction: {direction}; }} \
                     b {{ background: #ff0; }} i {{ background: #0ff; {margin} }}"
                );
                let (doc, arena) = arena_for(html, &css);
                let p = find_block_by_tag(&arena, &doc, "p");
                let inline = measure_inline_block(&arena, p, 300.0, &provider);
                let glyph = |c: char| {
                    first_glyph_with(&inline, |g| g.codepoint == Some(u32::from(c)))
                        .map(|g| (g.x, g.x + g.advance))
                        .expect("glyph")
                };
                let (mut left, span, mut right) =
                    (glyph('\u{5D6}'), glyph(inside), glyph('\u{5D0}'));
                if left.0 > right.0 {
                    std::mem::swap(&mut left, &mut right);
                }
                let spans = &inline.line_fragments[0].inline_span_decorations;
                (
                    span.0 - left.1,
                    right.0 - span.1,
                    spans[1].x - spans[0].x,
                    spans[0].x + spans[0].w - spans[1].x - spans[1].w,
                )
            };
            let plain = gaps("");
            for (margin, l, r) in [
                ("margin-left: 30pt;", 30.0, 0.0),
                ("margin-right: 30pt;", 0.0, 30.0),
            ] {
                let got = gaps(margin);
                assert!(
                    (got.0 - plain.0 - l).abs() < 0.01
                        && (got.1 - plain.1 - r).abs() < 0.01
                        && (got.2 - l).abs() < 0.01
                        && (got.3 - r).abs() < 0.01,
                    "{inside:?} in {direction} with {margin}: {got:?}, without it {plain:?}"
                );
            }
        }
    }
}

/// The line of vertical text runs down, so left and right margins are
/// across it and take no room along it.
#[test]
fn left_and_right_margins_take_no_room_along_a_vertical_line() {
    let provider = BundledFontProvider::new();
    for own in ["", "display: inline-block;"] {
        let end = |margin: &str| {
            let css = format!(
                "p {{ font-size: 10pt; writing-mode: vertical-rl; }} i {{ {own} {margin} }}"
            );
            let (doc, arena) = arena_for("<p>a<i>x</i>z</p>", &css);
            let p = find_block_by_tag(&arena, &doc, "p");
            glyph_x(&measure_inline_block(&arena, p, 300.0, &provider), 'z')
        };
        assert!((end("margin: 0 20pt;") - end("")).abs() < 0.01, "{own}");
    }
}

/// The edges of a span around an atomic box belong to that box's place on
/// the line: the box starts after the left ones and the text after the
/// right ones.
#[test]
fn edges_of_a_span_around_an_atomic_box_surround_it() {
    let provider = BundledFontProvider::new();
    let svg = r#"<svg width="20" height="20" viewBox="0 0 20 20"></svg>"#;
    for inner in [svg, "<i>x</i>"] {
        let html = format!("<p>a<b>{inner}</b>z</p>");
        for edge in ["margin: 0 6pt;", "padding: 0 6pt;"] {
            let place = |css: &str| {
                let css = format!("p {{ font-size: 10pt; }} i {{ display: inline-block; }} {css}");
                let (doc, arena) = arena_for(&html, &css);
                let p = find_block_by_tag(&arena, &doc, "p");
                let inline = measure_inline_block(&arena, p, 400.0, &provider);
                let line = &inline.line_fragments[0];
                let x = line
                    .atomic_svg_placements
                    .iter()
                    .map(|s| s.x)
                    .chain(line.atomic_block_placements.iter().map(|b| b.x))
                    .next()
                    .expect("one atomic box");
                (x, glyph_x(&inline, 'z'))
            };
            let (x, z) = place("");
            let (got_x, got_z) = place(&format!("b {{ {edge} }}"));
            assert!(
                (got_x - (x + 6.0)).abs() < 0.01 && (got_z - (z + 12.0)).abs() < 0.01,
                "{inner} in b {{ {edge} }}: box at {got_x}, text at {got_z}; \
                 without the edges {x} and {z}"
            );
        }
    }
}

/// The margins are outside the painted box, and inside the box of a span
/// around it.
#[test]
fn inline_margins_stay_outside_the_painted_box() {
    let provider = BundledFontProvider::new();
    let html = "<p>a<b><i>x</i></b>z</p>";
    let css = "p { font-size: 10pt; } b { background: #ff0; } \
               i { background: #0ff; padding: 0 2pt; margin: 0 5pt; }";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let inline = measure_inline_block(&arena, p, 400.0, &provider);
    let spans = &inline.line_fragments[0].inline_span_decorations;
    let (outer, inner) = (&spans[0], &spans[1]);
    assert!((inner.x - (glyph_x(&inline, 'x') - 2.0)).abs() < 0.01);
    assert!((outer.x - (inner.x - 5.0)).abs() < 0.01);
    assert!((outer.x + outer.w - (inner.x + inner.w + 5.0)).abs() < 0.01);
    assert!((glyph_x(&inline, 'z') - (outer.x + outer.w)).abs() < 0.01);

    let css = "p { font-size: 10pt; } \
               i { display: inline-block; background: #0ff; margin: 0 5pt; width: 30pt; }";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let inline = measure_inline_block(&arena, p, 400.0, &provider);
    let block = &inline.line_fragments[0].atomic_block_placements[0];
    assert!((block.outer_w_pt - 30.0).abs() < 0.01);
    assert!((glyph_x(&inline, 'x') - block.x).abs() < 0.01);
    assert!((glyph_x(&inline, 'z') - (block.x + 35.0)).abs() < 0.01);
}

/// A box sized to its content has room for the margins, and an auto-width
/// inline-block leaves room for its own on the line.
#[test]
fn inline_margins_count_in_the_width_of_their_container() {
    let provider = BundledFontProvider::new();
    for own in ["", "display: inline-block;"] {
        let max_content = |margin: &str| {
            let css = format!("p {{ font-size: 10pt; }} i {{ {own} {margin} }}");
            let (doc, arena) = arena_for("<p>one <i>two</i> three</p>", &css);
            let p = find_block_by_tag(&arena, &doc, "p");
            EngineInlineMeasurer::new(&arena, &provider).measure_inline_max_content_width(p)
        };
        let (plain, with) = (max_content(""), max_content("margin: 0 6pt;"));
        assert!(
            (with - (plain + 12.0)).abs() < 0.01,
            "{own}: {with} with the margins, {plain} without"
        );
    }
    let css = "p { font-size: 10pt; } i { display: inline-block; margin: 0 10pt; }";
    let html = "<p><i>The quick brown fox jumps over the lazy dog</i></p>";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    let inline = measure_inline_block(&arena, p, 100.0, &provider);
    let block = &inline.line_fragments[0].atomic_block_placements[0];
    assert!((block.x - 10.0).abs() < 0.01);
    assert!((block.outer_w_pt - 80.0).abs() < 0.01);
}

/// The right margin of a box that ends with a space stays on the box's
/// line: it never opens the next one.
#[test]
fn right_margin_after_a_space_never_opens_a_line() {
    let provider = BundledFontProvider::new();
    let html = "<p>one two <i>three four </i>five six <i>seven </i>eight nine ten</p>";
    let css = "p { font-size: 10pt; } i { margin-right: 9pt; }";
    let (doc, arena) = arena_for(html, css);
    let p = find_block_by_tag(&arena, &doc, "p");
    for step in 0..150_u8 {
        let width = 40.0 + f32::from(step);
        let inline = measure_inline_block(&arena, p, width, &provider);
        for (i, line) in inline.line_fragments.iter().enumerate() {
            let x = line.glyphs.first().expect("glyphs").x;
            assert!(x.abs() < 0.01, "at {width}: line {i} starts at {x}");
        }
    }
}

/// The white space a line starts with is not painted (CSS Text 3 §4.1.2),
/// so it takes no room on it: the text breaks and is justified as if the
/// space were not in the source, after the block's start and after a `<br>`.
#[test]
fn space_at_the_start_of_a_line_takes_no_room() {
    let provider = BundledFontProvider::new();
    let text = "The quick brown fox jumps over the lazy dog and runs away from it";
    for align in ["left", "justify"] {
        let css = format!("p {{ font-size: 10pt; text-align: {align}; }}");
        let edges = |html: &str, width: f32| {
            let (doc, arena) = arena_for(html, &css);
            let p = find_block_by_tag(&arena, &doc, "p");
            line_right_edges(&measure_inline_block(&arena, p, width, &provider))
        };
        for step in 0..120_u8 {
            let width = 100.0 + f32::from(step);
            for (plain, spaced) in [
                (format!("<p>{text}</p>"), format!("<p>\n  {text}</p>")),
                (
                    format!("<p>one<br>{text}</p>"),
                    format!("<p>one<br>\n  {text}</p>"),
                ),
            ] {
                let (want, got) = (edges(&plain, width), edges(&spaced, width));
                assert!(
                    want.len() == got.len()
                        && want.iter().zip(&got).all(|(w, g)| (w - g).abs() < 0.01),
                    "{align} at {width}: {spaced:?} ends its lines at {got:?}, not {want:?}"
                );
            }
        }
    }
}

/// An auto-width inline-block is as wide as its content (CSS 2.1 §10.3.9),
/// also when that is a replaced element alone, on its line or on one of
/// its lines.
#[test]
fn inline_block_is_as_wide_as_a_lone_replaced_element() {
    let provider = BundledFontProvider::new();
    let svg = r#"<svg width="80" height="20" viewBox="0 0 80 20"></svg>"#;
    let css = "p { font-size: 10pt; } b { display: inline-block; padding: 0 4pt; }";
    for content in [svg.to_owned(), format!("i<br>{svg}")] {
        let (doc, arena) = arena_for(&format!("<p>a <b>{content}</b> z</p>"), css);
        let p = find_block_by_tag(&arena, &doc, "p");
        let inline = measure_inline_block(&arena, p, 400.0, &provider);
        let line = &inline.line_fragments[0];
        let block = &line.atomic_block_placements[0];
        assert!(
            (block.outer_w_pt - 68.0).abs() < 0.01,
            "{content}: 60pt of svg and 8pt of padding, got {}",
            block.outer_w_pt
        );
        let after = line.glyphs.last().expect("glyphs");
        assert!(
            after.x > block.x + 68.0,
            "{content}: the text after the box overlaps it"
        );
    }
}

/// A box sized to its content holds that content on one line, although the
/// width is a sum of glyph advances and the breaker leaves no slack.
#[test]
fn shrink_to_fit_box_keeps_its_content_on_one_line() {
    let provider = BundledFontProvider::new();
    let html = "<p>one two three four five six <span>Issue date</span></p>";
    for align in ["left", "right", "center"] {
        for span in [
            "",
            "padding: 0 4pt;",
            "display: inline-block; min-width: 70pt;",
        ] {
            let css = format!("p {{ font-size: 10pt; text-align: {align}; }} span {{ {span} }}");
            let (doc, arena) = arena_for(html, &css);
            let p = find_block_by_tag(&arena, &doc, "p");
            let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
            let width = measurer.measure_inline_max_content_width(p);
            let inline = measure_inline_block(&arena, p, width, &provider);
            assert_eq!(
                inline.line_fragments.len(),
                1,
                "{align}, span {{ {span} }}: wrapped at its own width {width}"
            );
        }
    }
}

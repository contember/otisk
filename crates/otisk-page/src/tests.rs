//! Issue 19 acceptance tests.
//!
//! Same pattern as `otisk_layout::inline_tests`: feed an `(html, css)`
//! pair through `parse_html` → `cascade_with_ua` → `compute_tree` →
//! `box_tree::build`, then call [`layout_page`] and inspect the
//! resulting [`Page`].
//!
//! All tests use the bundled font provider so they are deterministic
//! and need no on-disk assets.

use otisk_box_tree::build;
use otisk_dom::parse_html;
use otisk_layout::inline::BundledFontProvider;
use otisk_style::computed::tree::{cascade_with_ua, compute_tree, ComputeOptions};
use otisk_style::css::parse::parse_stylesheet;

use super::assemble::{format_page, layout_document, layout_page};
use super::fragment::Fragment;
use super::geometry::{Margins, PageSize};
use super::warning::PageWarning;

// ---------------------------------------------------------------------------
// Helper: full pipeline from (html, css) to a rendered Page.
// ---------------------------------------------------------------------------

fn render(html: &str, css: &str, margins: Margins) -> super::Page {
    let doc = parse_html(html);
    let author = parse_stylesheet(css);
    let matched = cascade_with_ua(&doc, &author);
    let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
    let arena = build(&doc, &styles);
    let provider = BundledFontProvider::new();
    layout_page(&arena, PageSize::A4, margins, &provider)
}

/// Issue 35 helper: drive the full multi-page page-flow loop and
/// return the resulting [`Document`]. Mirrors [`render`] but exits via
/// [`layout_document`] so tests can probe per-page boundaries.
fn render_document(html: &str, css: &str, margins: Margins, max_pages: u32) -> super::Document {
    let doc = parse_html(html);
    let author = parse_stylesheet(css);
    let matched = cascade_with_ua(&doc, &author);
    let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
    let arena = build(&doc, &styles);
    let provider = BundledFontProvider::new();
    layout_document(&arena, PageSize::A4, margins, &provider, max_pages)
}

fn glyphs(page: &super::Page) -> Vec<&super::fragment::PlacedGlyph> {
    page.fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) => Some(g),
            _ => None,
        })
        .collect()
}

// ---------------------------------------------------------------------------
// 1. Empty body — zero fragments, zero warnings.
// ---------------------------------------------------------------------------

#[test]
fn empty_body_yields_no_fragments() {
    let page = render("<html><body></body></html>", "", Margins::DEFAULT);
    assert_eq!(
        page.fragments.len(),
        0,
        "empty body must emit no fragments, got {}",
        page.fragments.len()
    );
    assert_eq!(
        page.warnings.len(),
        0,
        "empty body must emit no warnings, got {:?}",
        page.warnings
    );
    assert_eq!(page.size, PageSize::A4);
}

// ---------------------------------------------------------------------------
// 2. Hello-world: H1 above P, both produce glyphs.
// ---------------------------------------------------------------------------

#[test]
fn hello_world_emits_glyphs_in_top_down_order() {
    let page = render(
        "<h1>Hello</h1><p>World</p>",
        "h1 { margin: 0; } p { margin: 0; }",
        Margins::DEFAULT,
    );
    let gs = glyphs(&page);
    assert!(
        gs.len() >= 10,
        "expected ≥10 glyphs for 'Hello' + 'World', got {}",
        gs.len()
    );

    // The first glyph belongs to the H1 (top-most in document order);
    // the last belongs to the P. With margin:0 on both blocks the H1
    // sits above the P, so its baseline y is smaller.
    //
    // We assert: the smallest y in the glyph stream (first H1 line) is
    // strictly less than the largest y (last P line). This is robust
    // to whatever the H1 ends up being sized to by the UA stylesheet.
    let min_y = gs.iter().map(|g| g.y).fold(f32::INFINITY, f32::min);
    let max_y = gs.iter().map(|g| g.y).fold(f32::NEG_INFINITY, f32::max);
    assert!(
        max_y > min_y + 1e-3,
        "H1 and P glyphs must occupy distinct y rows: min_y={min_y} max_y={max_y}"
    );

    // The smallest y must sit below the top margin (we used default
    // margins of ~70.866pt) — sanity check that page-relative
    // translation happened.
    assert!(
        min_y >= Margins::DEFAULT.top - 1e-3,
        "first glyph y ({min_y}) sits above the top margin ({})",
        Margins::DEFAULT.top,
    );
}

// ---------------------------------------------------------------------------
// 3. Background-color rect → Fragment::Rect at the right page coords.
// ---------------------------------------------------------------------------

#[test]
fn background_color_emits_rect_at_page_relative_coords() {
    // Phase 1 has no `width: 100pt` shorthand parsing yet via the
    // `background-color` test alone — but the assembler picks up the
    // rect dimensions straight from the layout pass, so we can rely on
    // the block layout's resolved size. Use width/height longhands.
    let css = "div { background-color: rgb(255, 0, 0); width: 100pt; height: 50pt; }";
    let page = render("<div></div>", css, Margins::DEFAULT);

    let rect = page
        .fragments
        .iter()
        .find_map(|f| match f {
            Fragment::Rect(r) => Some(r),
            _ => None,
        })
        .expect("expected a Fragment::Rect for the red div");

    // Issue 97 — `RectFragment.fill` is now typed `Color`. The cascade
    // path widened from sRGB-only `Rgb` to the typed enum; collapse via
    // `to_rgb_fallback` for the byte-triple assertion so the test stays
    // legible while pinning the same invariant.
    assert_eq!(
        rect.fill.as_ref().map(|c| {
            let rgb = c.to_rgb_fallback();
            (rgb.r, rgb.g, rgb.b)
        }),
        Some((255, 0, 0)),
        "rect fill must be the cascaded red, got {:?}",
        rect.fill
    );
    // Page-relative origin = layout origin + (left margin, top margin).
    // The div has no margin/padding so its layout origin is (0, 0)
    // inside the content area.
    assert!(
        (rect.x - Margins::DEFAULT.left).abs() < 1e-2,
        "rect.x ({}) ≠ left margin ({})",
        rect.x,
        Margins::DEFAULT.left,
    );
    assert!(
        (rect.y - Margins::DEFAULT.top).abs() < 1e-2,
        "rect.y ({}) ≠ top margin ({})",
        rect.y,
        Margins::DEFAULT.top,
    );
    // Width / height carried straight through from the layout pass.
    // We're not asserting the exact taffy-resolved width because
    // <div>'s default `width: auto` may flex to the content area; the
    // height is what the author rule pinned.
    assert!(
        (rect.h - 50.0).abs() < 1e-2,
        "rect.h ({}) ≠ 50pt requested by the stylesheet",
        rect.h,
    );
}

// ---------------------------------------------------------------------------
// 4. Border edges — emitted with the per-side width / style.
// ---------------------------------------------------------------------------

#[test]
fn border_edges_carry_through_to_fragment() {
    // Phase 1's `border` shorthand is a no-op in the compute pass (see
    // the comment in style/computed/compute.rs:235). We use the three
    // longhands so the test actually observes a non-zero border.
    let css = "
        div {
            border-width: 2pt;
            border-style: solid;
            border-color: rgb(0, 0, 0);
            width: 100pt;
            height: 50pt;
        }
    ";
    let page = render("<div></div>", css, Margins::DEFAULT);
    let border = page
        .fragments
        .iter()
        .find_map(|f| match f {
            Fragment::Border(b) => Some(b),
            _ => None,
        })
        .expect("expected a Fragment::Border for the bordered div");

    // Per-side widths. Issue 98 — `BorderEdge` is no longer `Copy`
    // (the `color` field is now a typed `Color`); reference-borrow each
    // edge so we can keep iterating with the same shape.
    for (side, edge) in [
        ("top", &border.edges.top),
        ("right", &border.edges.right),
        ("bottom", &border.edges.bottom),
        ("left", &border.edges.left),
    ] {
        assert!(
            (edge.width - 2.0).abs() < 1e-3,
            "{side} edge width {} ≠ 2pt",
            edge.width
        );
        assert!(
            matches!(edge.style, otisk_style::computed::style::BorderStyle::Solid),
            "{side} edge style must be Solid"
        );
        // Issue 98 — `edge.color` widened from `Rgb` to typed `Color`.
        // The cascade still resolves a plain `rgb(0,0,0)` to
        // `Color::Rgb(0,0,0)`, so byte-compare via the `Rgb` collapse.
        let rgb = edge.color.to_rgb_fallback();
        assert_eq!(
            (rgb.r, rgb.g, rgb.b),
            (0, 0, 0),
            "{side} edge color must be black"
        );
    }
}

// ---------------------------------------------------------------------------
// 4a. border-radius — per-corner radii carried through to the fragment.
// ---------------------------------------------------------------------------

/// `border-radius: 8pt` resolves to circular `(rx=ry=8)` on every corner
/// and the [`BorderFragment::radii`] field carries the values. The Phase
/// 2 fragment shape change is the load-bearing assertion — the emitter
/// dispatches on this field.
#[test]
fn border_radius_shorthand_round_trips_to_fragment() {
    let css = "
        div {
            border-width: 2pt;
            border-style: solid;
            border-color: rgb(255, 0, 0);
            border-radius: 8pt;
            width: 100pt;
            height: 50pt;
        }
    ";
    let page = render("<div></div>", css, Margins::DEFAULT);
    let border = page
        .fragments
        .iter()
        .find_map(|f| match f {
            Fragment::Border(b) => Some(b),
            _ => None,
        })
        .expect("expected a Fragment::Border for the rounded div");
    for (name, c) in [
        ("top-left", border.radii.top_left),
        ("top-right", border.radii.top_right),
        ("bottom-right", border.radii.bottom_right),
        ("bottom-left", border.radii.bottom_left),
    ] {
        assert!((c.rx - 8.0).abs() < 1e-3, "{name} rx ({}) ≠ 8pt", c.rx,);
        assert!((c.ry - 8.0).abs() < 1e-3, "{name} ry ({}) ≠ 8pt", c.ry,);
    }
}

/// Issue 394 — `border-radius: 50%` on a 40pt × 40pt bordered box must
/// resolve (against the border box) to a positive `(rx, ry)` on the
/// emitted [`BorderFragment`] so the PDF emitter dispatches the
/// rounded-rect path (`any_rounded()` true) rather than a plain `re`.
/// Pre-Issue-394 the percent collapsed to `0` at compute time and this
/// box painted as a sharp square.
#[test]
fn issue394_border_radius_percent_resolves_to_rounded_fragment() {
    let css = "
        div {
            border-width: 2pt;
            border-style: solid;
            border-color: #000;
            border-radius: 50%;
            width: 40pt;
            height: 40pt;
        }
    ";
    let page = render("<div></div>", css, Margins::DEFAULT);
    let border = page
        .fragments
        .iter()
        .find_map(|f| match f {
            Fragment::Border(b) => Some(b),
            _ => None,
        })
        .expect("expected a Fragment::Border for the 50% rounded div");
    // The border box is 40pt + 2*2pt border = 44pt square; 50% → 22pt on
    // each axis (clamped to half the box = 22pt). The exact value is the
    // emitter's concern; the load-bearing assertion is that the fragment
    // is rounded (dispatches `m`/`c`/`h`/`S`, not `re`) and circular.
    assert!(
        border.radii.any_rounded(),
        "50% must resolve to a rounded fragment, got {:?}",
        border.radii,
    );
    for (name, c) in [
        ("top-left", border.radii.top_left),
        ("top-right", border.radii.top_right),
        ("bottom-right", border.radii.bottom_right),
        ("bottom-left", border.radii.bottom_left),
    ] {
        assert!(c.rx > 0.0, "{name} rx must be positive, got {}", c.rx);
        assert!(c.ry > 0.0, "{name} ry must be positive, got {}", c.ry);
        assert!(
            (c.rx - c.ry).abs() < 1e-3,
            "{name} square box → circular corner (rx {} == ry {})",
            c.rx,
            c.ry,
        );
        // The percent carrier is cleared once resolved.
        assert_eq!(c.rx_pct, None, "{name} rx_pct cleared post-resolution");
        assert_eq!(c.ry_pct, None, "{name} ry_pct cleared post-resolution");
    }
}

/// Per-corner `border-radius: 4pt 8pt 16pt 24pt` places the right
/// radius in each corner. Pins the spec-mandated clockwise-from-top-
/// left ordering (CSS Backgrounds 3 §5.5).
#[test]
fn border_radius_per_corner_values_match_clockwise_order() {
    let css = "
        div {
            border-width: 1pt;
            border-style: solid;
            border-color: #000;
            border-radius: 4pt 8pt 16pt 24pt;
            width: 200pt;
            height: 100pt;
        }
    ";
    let page = render("<div></div>", css, Margins::DEFAULT);
    let border = page
        .fragments
        .iter()
        .find_map(|f| match f {
            Fragment::Border(b) => Some(b),
            _ => None,
        })
        .expect("expected a Fragment::Border for the rounded div");
    assert!((border.radii.top_left.rx - 4.0).abs() < 1e-3);
    assert!((border.radii.top_right.rx - 8.0).abs() < 1e-3);
    assert!((border.radii.bottom_right.rx - 16.0).abs() < 1e-3);
    assert!((border.radii.bottom_left.rx - 24.0).abs() < 1e-3);
}

// ---------------------------------------------------------------------------
// 4b. box-shadow — Issue 41 fragment emission.
// ---------------------------------------------------------------------------

/// A sharp `box-shadow` (`blur_radius == 0`) on a plain box produces a
/// single `Fragment::Shadow` with `blur_radius = 0` and the
/// offset+spread folded into `(x, y, w, h)`. The shadow lands
/// **before** the box's background / border in the fragment vector
/// (painter's algorithm — the shadow paints underneath the element).
#[test]
fn box_shadow_sharp_emits_shadow_fragment_before_box() {
    let css = "
        div {
            box-shadow: 4pt 4pt 0 2pt rgb(204, 0, 0);
            background-color: #fff;
            width: 100pt;
            height: 50pt;
        }
    ";
    let page = render("<div></div>", css, Margins::DEFAULT);
    let shadow_idx = page
        .fragments
        .iter()
        .position(|f| matches!(f, Fragment::Shadow(_)))
        .expect("expected a Fragment::Shadow on a box with box-shadow");
    let bg_idx = page
        .fragments
        .iter()
        .position(|f| matches!(f, Fragment::Rect(_)))
        .expect("expected the background Rect");
    assert!(
        shadow_idx < bg_idx,
        "shadow ({shadow_idx}) must paint before background ({bg_idx})",
    );
    let Fragment::Shadow(shadow) = &page.fragments[shadow_idx] else {
        unreachable!()
    };
    assert_eq!(shadow.blur_radius, 0.0);
    // 2pt spread inflates the shadow by 2pt on every side.
    assert!((shadow.w - 104.0).abs() < 1e-3, "w = {}", shadow.w);
    assert!((shadow.h - 54.0).abs() < 1e-3, "h = {}", shadow.h);
    // Issue 98 — `ShadowFragment.color` widened to typed `Color`. A plain
    // `rgb(...)` declaration still computes to `Color::Rgb`, so collapse
    // for the byte-compare.
    assert_eq!(
        shadow.color.to_rgb_fallback(),
        otisk_style::css::value::Rgb::new(204, 0, 0)
    );
}

/// A blurred `box-shadow` carries the resolved `blur_radius` through to
/// the fragment. Pins the blur > 0 dispatch boundary that the PDF
/// emitter switches on (sharp = filled-rect path, blurred = bitmap +
/// SMask).
#[test]
fn box_shadow_blurred_carries_blur_radius_to_fragment() {
    let css = "
        div {
            box-shadow: 0 4pt 12pt rgba(0, 0, 0, 0.4);
            width: 100pt;
            height: 50pt;
        }
    ";
    let page = render("<div></div>", css, Margins::DEFAULT);
    let shadow = page
        .fragments
        .iter()
        .find_map(|f| match f {
            Fragment::Shadow(s) => Some(s),
            _ => None,
        })
        .expect("expected a Fragment::Shadow for a blurred box-shadow");
    assert!(
        (shadow.blur_radius - 12.0).abs() < 1e-3,
        "blur_radius {} != 12.0",
        shadow.blur_radius,
    );
    // Offset 0 / 4pt, no spread — shadow rect matches the box rect
    // shifted by `offset`.
    assert!((shadow.w - 100.0).abs() < 1e-3, "w = {}", shadow.w);
    assert!((shadow.h - 50.0).abs() < 1e-3, "h = {}", shadow.h);
}

/// A rounded box (`border-radius: 8pt`) casts a rounded shadow — the
/// shadow's `radii` field carries the per-corner curves so the PDF
/// emitter's filled-path emit (sharp) or the rasteriser's seed pass
/// (blurred) traces the matching shape.
#[test]
fn box_shadow_inherits_rounded_corner_radii() {
    let css = "
        div {
            border-radius: 8pt;
            box-shadow: 0 0 0 0 #000;
            width: 60pt;
            height: 30pt;
        }
    ";
    let page = render("<div></div>", css, Margins::DEFAULT);
    let shadow = page
        .fragments
        .iter()
        .find_map(|f| match f {
            Fragment::Shadow(s) => Some(s),
            _ => None,
        })
        .expect("expected Fragment::Shadow");
    assert!(
        shadow.radii.any_rounded(),
        "rounded box should produce a rounded shadow, got radii = {:?}",
        shadow.radii,
    );
    assert!(
        (shadow.radii.top_left.rx - 8.0).abs() < 1e-3,
        "top-left rx = {}",
        shadow.radii.top_left.rx,
    );
}

// ---------------------------------------------------------------------------
// 5. Overflow truncation — 100 paragraphs > one A4 page.
// ---------------------------------------------------------------------------

#[test]
fn overflow_truncates_with_warning() {
    let mut html = String::from("<html><body>");
    for _ in 0..100 {
        html.push_str("<p>X</p>");
    }
    html.push_str("</body></html>");

    let page = render(&html, "p { margin: 0; }", Margins::DEFAULT);
    // We expect *some* glyphs to fit, and the rest to be dropped.
    let total_glyphs = glyphs(&page).len();
    assert!(
        total_glyphs > 0,
        "at least the first few paragraphs must fit on the page; got 0 glyphs"
    );
    assert!(
        total_glyphs < 100,
        "100 paragraphs cannot all fit on one A4 with 25mm margins; got {total_glyphs} glyphs",
    );

    // Exactly one warning, and its count must be > 0.
    assert_eq!(
        page.warnings.len(),
        1,
        "expected exactly one PageWarning, got {:?}",
        page.warnings
    );
    // Issue 350 — `PageWarning` grew a second variant, so the binding
    // is refutable now; assert the variant explicitly.
    let PageWarning::OverflowTruncated(n) = page.warnings[0] else {
        panic!("expected OverflowTruncated; got {:?}", page.warnings[0]);
    };
    assert!(n > 0, "OverflowTruncated count must be > 0, got {n}");
}

// ---------------------------------------------------------------------------
// 6. Custom margins shift fragment coordinates.
// ---------------------------------------------------------------------------

#[test]
fn custom_margins_shift_fragment_origin() {
    let html = "<p>Hello</p>";
    let css = "p { margin: 0; }";
    let page_default = render(html, css, Margins::DEFAULT);
    let page_custom = render(html, css, Margins::uniform(100.0));

    let gd = glyphs(&page_default);
    let gc = glyphs(&page_custom);
    assert_eq!(
        gd.len(),
        gc.len(),
        "same html must produce the same number of glyphs regardless of margins"
    );
    assert!(!gd.is_empty(), "must have at least one glyph");

    // Per-glyph: custom-margin x/y must be shifted by the margin
    // delta. (100 - 70.8661) on x; the same on y.
    let dx = 100.0 - Margins::DEFAULT.left;
    let dy = 100.0 - Margins::DEFAULT.top;
    for (a, b) in gd.iter().zip(gc.iter()) {
        assert!(
            (b.x - (a.x + dx)).abs() < 1e-2,
            "x shift mismatch: default x={} custom x={} expected delta={}",
            a.x,
            b.x,
            dx,
        );
        assert!(
            (b.y - (a.y + dy)).abs() < 1e-2,
            "y shift mismatch: default y={} custom y={} expected delta={}",
            a.y,
            b.y,
            dy,
        );
    }
}

// ---------------------------------------------------------------------------
// 7. Determinism — same input rendered twice is byte-identical via
//    format_page.
// ---------------------------------------------------------------------------

#[test]
fn determinism_format_page_byte_identical() {
    let html = "<h1>Hello</h1><p>World — a slightly longer second paragraph.</p>";
    let css = "h1 { margin: 0; } p { margin: 0; }";
    let p1 = render(html, css, Margins::DEFAULT);
    let p2 = render(html, css, Margins::DEFAULT);

    let s1 = format_page(&p1);
    let s2 = format_page(&p2);
    assert_eq!(
        s1, s2,
        "format_page must be deterministic across runs;\nrun1:\n{s1}\nrun2:\n{s2}",
    );
    assert_eq!(p1.fragments.len(), p2.fragments.len());
}

// ---------------------------------------------------------------------------
// 8. PlacedGlyph invariant: inner glyph.x equals the wrapper's x.
// ---------------------------------------------------------------------------

#[test]
fn placed_glyph_inner_x_matches_wrapper() {
    let page = render("<p>Hi</p>", "p { margin: 0; }", Margins::DEFAULT);
    for g in glyphs(&page) {
        assert!(
            (g.x - g.glyph.x).abs() < 1e-6,
            "PlacedGlyph.x ({}) must equal inner GlyphFragment.x ({})",
            g.x,
            g.glyph.x,
        );
    }
}

// ---------------------------------------------------------------------------
// FU3.2 — inline text inside a padded block must be inset by border-left
// + padding-left. Pre-FU3.2 the assembler computed the line-start as
// `rect.x + margins.left` only (rect.x is the border-box origin in
// taffy's frame), which made glyphs sit flush against the left border
// of the box — overlapping the border stroke on bordered/padded boxes
// (visible in the post-Issue-62 `border_radius`, `border_dashed`, and
// `box_shadow` goldens). The fix in `assemble.rs` adds `padding.left +
// border.left.width` to the line-start. This test pins that contract.
// ---------------------------------------------------------------------------
#[test]
fn inline_text_inside_padded_block_is_inset_by_padding_and_border() {
    let padding_pt: f32 = 10.0;
    let border_pt: f32 = 2.0;
    // `<p>` has UA margin; pin it to 0 so the only horizontal offsets
    // contributing to the glyph X are page margins + padding + border.
    let css = format!(
        "p {{
            margin: 0;
            padding: {padding_pt}pt;
            border-width: {border_pt}pt;
            border-style: solid;
            border-color: #000;
        }}"
    );
    let page = render("<p>T</p>", &css, Margins::DEFAULT);
    let gs = glyphs(&page);
    assert!(
        !gs.is_empty(),
        "expected at least one glyph for 'T', got none"
    );
    let first = gs[0];

    // The `<p>` is the first block in <body>. With margin:0, its
    // border-box top-left sits at the page's content-area origin, which
    // in page-relative coordinates is `(margins.left, margins.top)`.
    // The glyph's pen position should therefore land at
    //   margins.left + border-left + padding-left
    // up to floating-point tolerance.
    let expected_x = Margins::DEFAULT.left + border_pt + padding_pt;
    assert!(
        (first.x - expected_x).abs() < 0.5,
        "first glyph x ({}) ≠ expected ({}) = margins.left ({}) + border ({}) + padding ({})",
        first.x,
        expected_x,
        Margins::DEFAULT.left,
        border_pt,
        padding_pt,
    );

    // Vertical inset: the glyph baseline should sit below the box's
    // padding-top + border-top, plus the ascent of the first line. We
    // can't easily predict the ascent here (it depends on the bundled
    // font's metrics), so we assert a soft lower bound: the baseline
    // y must be strictly greater than the border-box top plus
    // (border-top + padding-top). This catches a "padding-top dropped"
    // regression without coupling to a font-specific ascent value.
    let border_top_y = Margins::DEFAULT.top;
    let min_baseline_y = border_top_y + border_pt + padding_pt;
    assert!(
        first.y > min_baseline_y - 0.5,
        "first glyph y ({}) sits above the content box top ({}) = \
         margins.top ({}) + border ({}) + padding ({})",
        first.y,
        min_baseline_y,
        Margins::DEFAULT.top,
        border_pt,
        padding_pt,
    );
}

// ---------------------------------------------------------------------------
// Issue 35 — multi-page page-flow loop
// ---------------------------------------------------------------------------

/// 100 paragraphs spread across multiple pages instead of being
/// truncated. The Phase 1 single-page contract emitted ≤ ~30 glyphs
/// plus an `OverflowTruncated` warning; the Phase 2 loop emits all the
/// glyphs distributed over enough pages to fit them.
#[test]
fn many_paragraphs_render_across_multiple_pages() {
    let mut html = String::from("<html><body>");
    for _ in 0..100 {
        html.push_str("<p>X</p>");
    }
    html.push_str("</body></html>");

    let doc = render_document(&html, "p { margin: 0; }", Margins::DEFAULT, 100);
    assert!(
        doc.pages.len() >= 2,
        "100 paragraphs must span at least two pages; got {}",
        doc.pages.len()
    );
    // Every page should carry at least one glyph (the loop never emits
    // an empty page when there is more content to place).
    for (idx, page) in doc.pages.iter().enumerate() {
        let glyph_count = page
            .fragments
            .iter()
            .filter(|f| matches!(f, Fragment::Glyph(_)))
            .count();
        assert!(
            glyph_count > 0,
            "page {idx} must carry at least one glyph; got fragments {:?}",
            page.fragments.len(),
        );
    }
    // No truncation diagnostic at the document level when max_pages is
    // generous.
    assert!(
        doc.warnings.is_empty(),
        "no overflow expected with max_pages=100; got {:?}",
        doc.warnings,
    );
}

/// `break-before: page` on a block forces a new page even when there
/// is plenty of room left on the current one. The fixture is two short
/// paragraphs; without the forced break both fit on page 1. With the
/// forced break on the second paragraph, page 2 carries the second
/// paragraph's glyphs.
#[test]
fn break_before_page_forces_new_page() {
    let html = "<html><body><p>first</p><p class='split'>second</p></body></html>";
    let css = "p { margin: 0; } .split { break-before: page; }";
    let doc = render_document(html, css, Margins::DEFAULT, 100);
    assert_eq!(
        doc.pages.len(),
        2,
        "forced break must produce exactly two pages; got {}",
        doc.pages.len()
    );
    let page0_glyphs = doc.pages[0]
        .fragments
        .iter()
        .filter(|f| matches!(f, Fragment::Glyph(_)))
        .count();
    let page1_glyphs = doc.pages[1]
        .fragments
        .iter()
        .filter(|f| matches!(f, Fragment::Glyph(_)))
        .count();
    assert!(page0_glyphs > 0, "page 0 must carry the first paragraph");
    assert!(
        page1_glyphs > 0,
        "page 1 must carry the second paragraph after the forced break",
    );
}

/// `break-after: page` on the first sibling closes the current page,
/// same observable result as `break-before` on the next sibling.
#[test]
fn break_after_page_forces_new_page() {
    let html = "<html><body><p class='split'>first</p><p>second</p></body></html>";
    let css = "p { margin: 0; } .split { break-after: page; }";
    let doc = render_document(html, css, Margins::DEFAULT, 100);
    assert_eq!(
        doc.pages.len(),
        2,
        "break-after must close the page after the first paragraph; got {} pages",
        doc.pages.len()
    );
}

// -------------------------------------------------------------------
// Issue 268 — `page-break-before: always` must be a no-op when the
// cursor is already at the top of a fresh page. The canonical Prince
// / WeasyPrint paged-media idiom (one `<div class="page">` sibling per
// printed page, each carrying `page-break-before: always` AND a height
// that fills the page) used to inflate to 2N-1 pages because the
// previous sibling's bottom already landed on a page boundary and the
// forced break advanced an extra page. The fix gates the break on the
// box's absolute top NOT being a page-boundary multiple.
// -------------------------------------------------------------------

/// Three siblings, each `height: 100%` of the page content area and
/// each carrying `page-break-before: always`. Expected: 3 pages, NOT
/// 5 (engine pre-fix) or 4. The first sibling's break is suppressed
/// (it's already at the top of page 0); the next two siblings' breaks
/// are each redundant because the previous sibling's height matches
/// the content area exactly — the cursor was already advanced to the
/// next page top by natural flow.
#[test]
fn page_break_before_on_fresh_page_top_is_noop() {
    // Margins::DEFAULT.top + .bottom = 2 * 70.86614 ≈ 141.73228pt.
    // A4 height = 841.8898pt → content height ≈ 700.15752pt.
    // Use a height that matches the content area so each sibling
    // naturally lands at the next page top.
    let html = "<html><body>\
        <div class='page'>A</div>\
        <div class='page'>B</div>\
        <div class='page'>C</div>\
        </body></html>";
    let css = ".page { page-break-before: always; height: 700.15752pt; }";
    let doc = render_document(html, css, Margins::DEFAULT, 100);
    assert_eq!(
        doc.pages.len(),
        3,
        "three full-page siblings with `page-break-before: always` \
         must render 3 pages (Issue 268); got {} pages",
        doc.pages.len(),
    );
}

/// Issue 350 — a NON-splittable block (fixed-height div, no splittable
/// inline run) whose bottom lands a hair PAST a page boundary (sub-point
/// rounding noise — accumulated f32 error in a page-filling box) must NOT
/// be treated as straddling and bounced wholesale to the next page. The
/// 0.5pt straddle tolerance on the implicit page-boundary break protects
/// this: a 1e-3pt epsilon was far too tight and tipped such a box to the
/// next page index, emitting a spurious second page. (The companion
/// `issue_350_*_splits_*` test below covers the real root cause — a
/// SPLITTABLE paragraph that fits a page but straddles must SPLIT, not
/// whole-bounce.)
#[test]
fn issue_350_block_filling_page_within_rounding_is_not_bounced() {
    // Margins::DEFAULT → A4 content height ≈ 700.15752pt (see Issue 268).
    // head (100pt) + body (600.20752pt) → body bottom = 700.20752pt, i.e.
    // 0.05pt past the boundary — rounding noise, NOT a real straddle.
    let html = "<html><body>\
        <div class='head'>head</div>\
        <div class='body'>body</div>\
        </body></html>";
    let css = ".head { margin: 0; height: 100pt; } \
               .body { margin: 0; height: 600.20752pt; }";
    let doc = render_document(html, css, Margins::DEFAULT, 100);
    assert_eq!(
        doc.pages.len(),
        1,
        "a block overflowing the page by 0.05pt (rounding noise) must NOT \
         bounce to a second page (Issue 350); got {} pages",
        doc.pages.len(),
    );
}

/// Issue 350 (real root cause) — a SPLITTABLE inline-bearing paragraph
/// taller than the space left on the current page but SHORTER than a
/// whole page must SPLIT at a line boundary (first lines stay on the
/// current page, the tail flows onto the next), NOT be whole-bounced to
/// the next page. The whole-bounce is the bug that left `examples/czech-
/// book` pages 3/32 nearly empty (only the chapter heading + a stranded
/// `::first-letter` drop cap) with the opening paragraph dumped on the
/// next page.
///
/// Fixture: a heading near the top of the page, a tall filler that pushes
/// the following paragraph's start down so only ~200pt of the page
/// remains, then a paragraph of running text that needs ~300pt (taller
/// than the remaining space, shorter than a full ~700pt page). The
/// heading uses 'H', the body uses words made of 'b's — distinct
/// codepoints — so we can tell which page each lands on. With the fix the
/// body appears on BOTH page 0 (≥1 body line shares the page with the
/// heading) and page 1 (the tail); the pre-fix whole-bounce put the body
/// only on page 1.
#[test]
fn issue_350_splittable_paragraph_straddling_boundary_splits_not_bounces() {
    // Margins::DEFAULT A4 content height ≈ 700pt. A 450pt filler + a
    // short heading land the paragraph start at ~470pt, leaving ~230pt
    // (~16 lines) on the page. The paragraph holds ~220 distinct 'b'
    // words at 12pt — ~30 wrapped lines (~430pt tall): taller than the
    // ~230pt remaining but well under a full page — so it MUST split
    // (first ~16 lines here, the tail on page 1) rather than bounce.
    //
    // The "heading" is a plain `<div>` (NOT an `<h2>`) so its UA
    // `break-after: avoid` keep-with-next (Issue 315) doesn't drag it
    // onto the paragraph's continuation page — this test isolates the
    // splittable-paragraph break, not the keep-with-next interaction.
    let mut body = String::new();
    for i in 0..220 {
        // Each word a run of 'b's of varying length, distinct from the
        // heading's 'H'. Vary the length so words wrap to many lines.
        let len = 4 + (i % 5);
        for _ in 0..len {
            body.push('b');
        }
        body.push(' ');
    }
    let html = format!(
        "<html><body>\
            <div class='filler'>x</div>\
            <div class='head'>H</div>\
            <p>{body}</p>\
        </body></html>"
    );
    let css = "* { margin: 0; padding: 0; } \
        .filler { height: 450pt; } \
        .head { font-size: 14pt; } \
        p { font-size: 12pt; }";
    let doc = render_document(&html, css, Margins::DEFAULT, 100);
    assert!(
        doc.pages.len() >= 2,
        "the paragraph must overflow onto a second page; got {} pages",
        doc.pages.len(),
    );
    // Body codepoint = 'b'. Count its glyphs per page.
    let body_glyphs_on = |page: usize| -> usize {
        doc.pages[page]
            .fragments
            .iter()
            .filter(
                |f| matches!(f, Fragment::Glyph(g) if g.glyph.codepoint == Some(u32::from('b'))),
            )
            .count()
    };
    let head_page = page_with_codepoint(&doc, u32::from('H'));
    assert_eq!(head_page, Some(0), "heading must stay on page 0");
    let p0_body = body_glyphs_on(0);
    let p1_body = body_glyphs_on(1);
    assert!(
        p0_body > 0,
        "page 0 must carry ≥1 body line of the splittable paragraph \
         (it must SPLIT, not whole-bounce); got {p0_body} body glyphs on \
         page 0",
    );
    assert!(
        p1_body > 0,
        "page 1 must carry the paragraph's continuation; got {p1_body} \
         body glyphs on page 1",
    );
}

/// A non-empty current page followed by an element with
/// `page-break-before: always` MUST still emit a forced break — the
/// no-op-at-page-top gate only fires when the cursor is exactly on a
/// page boundary, which is not the case when prior content occupies
/// some y on the current page.
#[test]
fn page_break_before_after_partial_content_fires_normally() {
    let html = "<html><body>\
        <p>first</p>\
        <div class='split'>second</div>\
        </body></html>";
    let css = "p { margin: 0; } .split { page-break-before: always; }";
    let doc = render_document(html, css, Margins::DEFAULT, 100);
    assert_eq!(
        doc.pages.len(),
        2,
        "page-break-before: always after partial content must force \
         a new page; got {} pages",
        doc.pages.len(),
    );
}

/// The very first element of the document carrying
/// `page-break-before: always` must NOT emit a blank page-zero. The
/// pre-existing `> 1e-3` guard covered this case; pinning it here
/// guarantees the Issue 268 fix does not regress the first-element
/// behaviour (which is already a "cursor at fresh page top" case).
#[test]
fn page_break_before_initial_top_of_document_is_noop() {
    let html = "<html><body>\
        <div class='split'>first</div>\
        <p>second</p>\
        </body></html>";
    let css = "p { margin: 0; } .split { page-break-before: always; }";
    let doc = render_document(html, css, Margins::DEFAULT, 100);
    assert_eq!(
        doc.pages.len(),
        1,
        "page-break-before: always on the first element must NOT \
         emit a blank page 0; got {} pages",
        doc.pages.len(),
    );
}

/// Symmetric case for the `break-after` gate added alongside the
/// `break-before` fix. A box whose bottom already lands on a page
/// boundary and carries `page-break-after: always` must not emit a
/// trailing empty page.
#[test]
fn page_break_after_at_page_bottom_is_noop() {
    let html = "<html><body>\
        <div class='full'>A</div>\
        <p>second</p>\
        </body></html>";
    // Full-content-height box with break-after; the cursor after the
    // box already sits at the next page top, so the forced break is a
    // no-op. Without the fix, this would emit an empty page between
    // the two siblings.
    let css = "p { margin: 0; } \
               .full { page-break-after: always; height: 700.15752pt; }";
    let doc = render_document(html, css, Margins::DEFAULT, 100);
    assert_eq!(
        doc.pages.len(),
        2,
        "page-break-after on a full-page-height box must not emit an \
         empty trailing page; got {} pages",
        doc.pages.len(),
    );
}

/// `max_pages = 1` reproduces the Phase 1 truncation contract: only
/// one page emerges and the document carries a single
/// `OverflowTruncated` diagnostic.
#[test]
fn max_pages_cap_truncates_and_diagnoses() {
    let mut html = String::from("<html><body>");
    for _ in 0..100 {
        html.push_str("<p>X</p>");
    }
    html.push_str("</body></html>");

    let doc = render_document(&html, "p { margin: 0; }", Margins::DEFAULT, 1);
    assert_eq!(
        doc.pages.len(),
        1,
        "max_pages=1 must produce exactly one page; got {}",
        doc.pages.len()
    );
    assert_eq!(
        doc.warnings.len(),
        1,
        "max_pages=1 with overflow must emit one warning; got {:?}",
        doc.warnings,
    );
    // Issue 350 — `PageWarning` grew a second variant, so the binding
    // is refutable now; assert the variant explicitly.
    let PageWarning::OverflowTruncated(n) = doc.warnings[0] else {
        panic!("expected OverflowTruncated; got {:?}", doc.warnings[0]);
    };
    assert!(n > 0, "truncation count must be > 0; got {n}");
}

/// Line-by-line break: a tall paragraph that overflows the bottom of
/// the page wraps to the next page at line granularity, not at the
/// paragraph boundary. We assert that *some* glyphs land on page 0 and
/// *some* land on page 1 for the same paragraph element. (Phase 2's
/// block-level break only kicks in when the whole block fits on a
/// fresh page; a single paragraph taller than the content area can't
/// satisfy that, so the line-by-line fallback wins.)
#[test]
fn line_by_line_break_splits_a_tall_paragraph() {
    // Build a paragraph guaranteed taller than the A4 content area at
    // the UA-default 12pt font. ~500 unique words at ~12pt produce
    // ~60 K-P lines, well above the ~50-line fit on a default A4
    // content area.
    let mut html = String::from("<html><body><p>");
    for i in 0..500 {
        html.push_str(&format!("Word{i} "));
    }
    html.push_str("</p></body></html>");

    let doc = render_document(&html, "p { margin: 0; }", Margins::DEFAULT, 100);
    assert!(
        doc.pages.len() >= 2,
        "a 500-word paragraph must overflow onto a second page; got {} pages",
        doc.pages.len(),
    );
    let p0 = doc.pages[0]
        .fragments
        .iter()
        .filter(|f| matches!(f, Fragment::Glyph(_)))
        .count();
    let p1 = doc.pages[1]
        .fragments
        .iter()
        .filter(|f| matches!(f, Fragment::Glyph(_)))
        .count();
    assert!(p0 > 0, "page 0 must carry the start of the paragraph");
    assert!(
        p1 > 0,
        "page 1 must carry the continuation (line-by-line break)",
    );
}

// ---------------------------------------------------------------------------
// Issue 315 — keep-with-next ("keep heading with next").
//
// A heading (`h1`–`h6`, UA default `break-after: avoid`, or any block
// with explicit `break-after: avoid` / a follower with `break-before:
// avoid`) must not be the last in-flow box at a page bottom while its
// body starts on the next page. The fixtures fill page 1 with an
// explicit-height filler so the heading lands near the bottom: with the
// keep, the heading is pushed to page 2 so heading + first body line
// travel together.
//
// We identify which page a glyph run lands on by its source codepoint:
// the heading text uses a character ('H') that never appears in the body
// ('b') or filler ('x').
// ---------------------------------------------------------------------------

/// First page index (0-based) that carries a glyph for `codepoint`, or
/// `None` if no page does.
fn page_with_codepoint(doc: &super::Document, codepoint: u32) -> Option<usize> {
    doc.pages.iter().position(|p| {
        p.fragments.iter().any(|f| {
            matches!(
                f,
                Fragment::Glyph(g) if g.glyph.codepoint == Some(codepoint)
            )
        })
    })
}

/// Default-UA `h2`: a heading that would land alone at the bottom of
/// page 1 (its body paragraph overflowing onto page 2) is itself pushed
/// to page 2, so heading + first body line stay together.
#[test]
fn issue_315_ua_heading_keeps_with_following_body() {
    // Filler 680pt tall leaves ~20pt at the page bottom (A4 default
    // content height ≈ 700pt) — enough for the heading box but not the
    // heading PLUS the first body line. Margins zeroed so the geometry
    // is deterministic (the UA heading margins would otherwise vary).
    let html = "<html><body>\
        <div class='filler'>x</div>\
        <h2>H</h2>\
        <p>b</p>\
        </body></html>";
    let css = "* { margin: 0; padding: 0; } \
        .filler { height: 672pt; } \
        h2 { font-size: 14pt; } \
        p { font-size: 12pt; }";
    let doc = render_document(html, css, Margins::DEFAULT, 100);
    let head_page = page_with_codepoint(&doc, u32::from('H'));
    let body_page = page_with_codepoint(&doc, u32::from('b'));
    assert!(head_page.is_some(), "heading must be placed");
    assert!(body_page.is_some(), "body must be placed");
    assert_eq!(
        head_page, body_page,
        "keep-with-next: heading (page {head_page:?}) must travel onto the \
         same page as its body (page {body_page:?})",
    );
    // The keep actually MOVED the heading off page 0 (it would otherwise
    // be stranded there alone).
    assert_eq!(
        head_page,
        Some(1),
        "heading should be bounced onto page 1 (0-based) with its body",
    );
}

/// Explicit `break-after: avoid` on a non-heading block has the same
/// keep-with-next effect as the UA heading default.
#[test]
fn issue_315_explicit_break_after_avoid_keeps_with_next() {
    let html = "<html><body>\
        <div class='filler'>x</div>\
        <div class='keep'>H</div>\
        <p>b</p>\
        </body></html>";
    let css = "* { margin: 0; padding: 0; } \
        .filler { height: 672pt; } \
        .keep { break-after: avoid; font-size: 14pt; } \
        p { font-size: 12pt; }";
    let doc = render_document(html, css, Margins::DEFAULT, 100);
    let head_page = page_with_codepoint(&doc, u32::from('H'));
    let body_page = page_with_codepoint(&doc, u32::from('b'));
    assert_eq!(
        head_page, body_page,
        "explicit break-after: avoid must keep the block with its follower \
         (head {head_page:?}, body {body_page:?})",
    );
    assert_eq!(head_page, Some(1), "block should be bounced to page 1");
}

/// Control: when the heading AND its first body line both already fit on
/// page 1, nothing moves — the heading stays on page 0.
#[test]
fn issue_315_heading_and_body_already_fit_unchanged() {
    // Short filler leaves ample room for both the heading and the body.
    let html = "<html><body>\
        <div class='filler'>x</div>\
        <h2>H</h2>\
        <p>b</p>\
        </body></html>";
    let css = "* { margin: 0; padding: 0; } \
        .filler { height: 100pt; } \
        h2 { font-size: 14pt; } \
        p { font-size: 12pt; }";
    let doc = render_document(html, css, Margins::DEFAULT, 100);
    assert_eq!(doc.pages.len(), 1, "everything fits on a single page");
    let head_page = page_with_codepoint(&doc, u32::from('H'));
    let body_page = page_with_codepoint(&doc, u32::from('b'));
    assert_eq!(head_page, Some(0), "heading stays on page 0");
    assert_eq!(body_page, Some(0), "body stays on page 0");
}

/// Degenerate: a heading TALLER than a whole page can never keep with
/// anything. The keep-with-next bounce must not loop forever — the
/// heading line-splits across pages and pagination terminates.
#[test]
fn issue_315_heading_taller_than_page_does_not_loop() {
    // A heading whose content is guaranteed taller than the A4 content
    // area (~700pt): ~500 words at the h2 size produce far more lines
    // than fit on one page. With keep-with-next active, the bounce must
    // be suppressed (the heading doesn't fit a fresh page) so layout
    // terminates rather than spinning.
    let mut html = String::from("<html><body><h2>");
    for i in 0..500 {
        html.push_str(&format!("Word{i} "));
    }
    html.push_str("</h2><p>b</p></body></html>");
    let css = "* { margin: 0; padding: 0; } h2 { font-size: 14pt; }";
    let doc = render_document(&html, css, Margins::DEFAULT, 100);
    assert!(
        doc.pages.len() >= 2,
        "an over-tall heading must span at least two pages; got {}",
        doc.pages.len(),
    );
    // Pagination terminated (no infinite loop) and the body still placed.
    assert!(
        page_with_codepoint(&doc, u32::from('b')).is_some(),
        "the trailing body paragraph must still be placed",
    );
}

// ---------------------------------------------------------------------------
// Issue 361 — flex wrap-row atomicity (Prince 15 parity).
// ---------------------------------------------------------------------------

/// A4 + `Margins::DEFAULT` content height (see Issue 268's derivation:
/// 841.8898 − 2 × 70.86614).
const ISSUE_361_CONTENT_H: f32 = 700.15752;

/// Collect the page's background rects whose fill matches `rgb`.
fn issue_361_card_rects(
    page: &super::Page,
    rgb: (u8, u8, u8),
) -> Vec<&super::fragment::RectFragment> {
    page.fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Rect(r)
                if r.fill.as_ref().map(|c| {
                    let c = c.to_rgb_fallback();
                    (c.r, c.g, c.b)
                }) == Some(rgb) =>
            {
                Some(r)
            }
            _ => None,
        })
        .collect()
}

/// 3×6 card grid in a `flex-direction: row; flex-wrap: wrap` container
/// taller than one page. Row 6 (cards 40/120/90 pt tall) straddles the
/// page-1 boundary; its SHORT card alone would fit page 1 — pre-361 the
/// generic block machinery left it there and bounced only the two taller
/// siblings, tearing the row. With row atomicity the whole row moves to
/// the page-2 top and no card is sliced by the boundary.
#[test]
fn issue_361_wrap_row_card_grid_does_not_tear_across_pages() {
    // Container at the strip top, 6 rows × (3 cards, heights 40/120/90),
    // band height 120, row gap 10 → bands at 0, 130, 260, 390, 520, 650.
    // Container height 770 > 700.157 (taller than a page → the container
    // itself is NOT whole-bounced; the rows decide). Row 6 (650..770)
    // straddles; its 40pt card ends at 690 — on page 1 pre-fix.
    let mut html = String::from("<html><body><div class='grid'>");
    for _ in 0..6 {
        html.push_str(
            "<div class='card a'></div><div class='card b'></div><div class='card c'></div>",
        );
    }
    html.push_str("</div></body></html>");
    let css = "
        * { margin: 0; padding: 0; }
        .grid { display: flex; flex-direction: row; flex-wrap: wrap; gap: 10pt; }
        .card { width: 140pt; background-color: rgb(0, 0, 255); }
        .a { height: 40pt; }
        .b { height: 120pt; }
        .c { height: 90pt; }
    ";
    let doc = render_document(html.as_str(), css, Margins::DEFAULT, 100);
    assert_eq!(
        doc.pages.len(),
        2,
        "6-row grid with one straddling row must produce exactly 2 pages; got {}",
        doc.pages.len(),
    );

    let m = Margins::DEFAULT;
    let p1 = issue_361_card_rects(&doc.pages[0], (0, 0, 255));
    let p2 = issue_361_card_rects(&doc.pages[1], (0, 0, 255));
    assert_eq!(
        p1.len(),
        15,
        "page 1 must carry rows 1-5 (15 cards); got {}",
        p1.len(),
    );
    assert_eq!(
        p2.len(),
        3,
        "page 2 must carry the whole straddling row 6 (3 cards); got {}",
        p2.len(),
    );
    // No torn card: every card's bottom stays within its page's content
    // area (the straddling row moved WHOLE instead of slicing).
    for (page_idx, rects) in [(0usize, &p1), (1usize, &p2)] {
        for r in rects.iter() {
            assert!(
                r.y + r.h <= m.top + ISSUE_361_CONTENT_H + 0.5,
                "page {page_idx}: card at y={} h={} crosses the content bottom — torn row",
                r.y,
                r.h,
            );
        }
    }
    // Geometry pin for the moved row: flush with the page-2 content top,
    // x at the flex main-axis positions (140pt cards + 10pt gap), heights
    // exactly the authored 40/120/90.
    let mut row6: Vec<(f32, f32, f32)> = p2.iter().map(|r| (r.x, r.y, r.h)).collect();
    row6.sort_by(|a, b| a.0.total_cmp(&b.0));
    let expected_x = [m.left, m.left + 150.0, m.left + 300.0];
    let expected_h = [40.0, 120.0, 90.0];
    for (i, (x, y, h)) in row6.iter().enumerate() {
        // 2e-2 tolerance: the bounce overshoots the page boundary by a
        // sub-typographic 1e-2 pt (Issue 419, PAGE_BOUNDARY_OVERSHOOT).
        assert!(
            (y - m.top).abs() < 2e-2,
            "row-6 card {i} must sit flush with the page-2 content top; y={y} expected {}",
            m.top,
        );
        assert!(
            (x - expected_x[i]).abs() < 1e-2,
            "row-6 card {i} x={x} expected {}",
            expected_x[i],
        );
        assert!(
            (h - expected_h[i]).abs() < 1e-2,
            "row-6 card {i} h={h} expected {}",
            expected_h[i],
        );
    }
    // The short (40pt) card did NOT stay behind on page 1: page 1 carries
    // five 40pt cards (rows 1-5), not six.
    let p1_short = p1.iter().filter(|r| (r.h - 40.0).abs() < 1e-2).count();
    assert_eq!(
        p1_short, 5,
        "page 1 must carry exactly five 40pt cards (rows 1-5) — a sixth means row 6 tore",
    );
}

/// Anti-stall (the Issue 316 rule reused for rows): a wrap row TALLER
/// than one page cannot be kept whole. It is bounced AT MOST once — so
/// the last-resort split starts top-aligned on a fresh page — and then
/// splits at the page boundary. Pagination must terminate.
#[test]
fn issue_361_wrap_row_taller_than_page_splits_as_last_resort() {
    // Spacer 200pt, then a single-line wrap container whose row band is
    // 800pt tall (> 700.157). The row is bounced once (top-aligned at
    // the page-2 top) and the 800pt card then slices at the page-2/3
    // boundary. The 100pt sibling moves with the row (same band).
    let html = "<html><body>\
        <div class='spacer'></div>\
        <div class='grid'>\
        <div class='card tall'></div><div class='card short'></div>\
        </div></body></html>";
    let css = "
        * { margin: 0; padding: 0; }
        .spacer { height: 200pt; }
        .grid { display: flex; flex-direction: row; flex-wrap: wrap; gap: 10pt; }
        .card { width: 200pt; background-color: rgb(0, 128, 0); }
        .tall { height: 800pt; }
        .short { height: 100pt; }
    ";
    let doc = render_document(html, css, Margins::DEFAULT, 100);
    // Terminates (no bounce loop) and spans pages 2-3.
    assert_eq!(
        doc.pages.len(),
        3,
        "spacer page + the once-bounced 800pt row slicing onto page 3; got {} pages",
        doc.pages.len(),
    );
    let m = Margins::DEFAULT;
    let p2 = issue_361_card_rects(&doc.pages[1], (0, 128, 0));
    // Both cards of the row start flush with the page-2 content top —
    // the single anti-stall bounce top-aligned the split.
    assert_eq!(p2.len(), 2, "page 2 must carry both cards of the row");
    for r in &p2 {
        // 2e-2 tolerance: the anti-stall bounce overshoots the page
        // boundary by 1e-2 pt (Issue 419, PAGE_BOUNDARY_OVERSHOOT).
        assert!(
            (r.y - m.top).abs() < 2e-2,
            "row must start flush with the page-2 content top; card y={} expected {}",
            r.y,
            m.top,
        );
    }
    // The tall card's tail continues on page 3 (the last-resort split).
    let p3 = issue_361_card_rects(&doc.pages[2], (0, 128, 0));
    assert!(
        !p3.is_empty(),
        "the 800pt card must slice onto page 3 (last-resort split)",
    );
}

/// Control — `flex-wrap: nowrap` keeps the pre-361 behaviour (the single
/// line's items are columns side-by-side; v1 documents the generic
/// machinery as acceptable for them). Two scenarios:
///   * a nowrap container that FITS a fresh page still whole-bounces via
///     the generic container-level implicit break;
///   * a nowrap container TALLER than a page keeps the per-item generic
///     fragmentation — the short item stays on page 1 even though its
///     tall sibling slices across the boundary (the documented,
///     acceptable column-like tear; row atomicity would have moved it).
#[test]
fn issue_361_nowrap_row_keeps_generic_fragmentation() {
    // Scenario A — fitting nowrap container straddling the boundary.
    let html_a = "<html><body>\
        <div class='spacer'></div>\
        <div class='grid'>\
        <div class='card a'></div><div class='card b'></div><div class='card c'></div>\
        </div></body></html>";
    let css = "
        * { margin: 0; padding: 0; }
        .spacer { height: 560pt; }
        .grid { display: flex; gap: 10pt; }
        .card { width: 140pt; background-color: rgb(255, 0, 0); }
        .a { height: 40pt; }
        .b { height: 150pt; }
        .c { height: 90pt; }
    ";
    let doc = render_document(html_a, css, Margins::DEFAULT, 100);
    assert_eq!(doc.pages.len(), 2, "fitting nowrap container: 2 pages");
    let m = Margins::DEFAULT;
    assert!(
        issue_361_card_rects(&doc.pages[0], (255, 0, 0)).is_empty(),
        "the fitting nowrap container whole-bounces (generic implicit break): page 1 empty",
    );
    let p2 = issue_361_card_rects(&doc.pages[1], (255, 0, 0));
    assert_eq!(p2.len(), 3, "all three cards land on page 2");
    for r in &p2 {
        // 2e-2 tolerance: the implicit-break bounce overshoots the page
        // boundary by 1e-2 pt (Issue 419, PAGE_BOUNDARY_OVERSHOOT).
        assert!(
            (r.y - m.top).abs() < 2e-2,
            "whole-bounced container sits flush with the page-2 content top; got y={}",
            r.y,
        );
    }

    // Scenario B — nowrap container taller than a page: the generic
    // machinery leaves the short item on page 1 (acceptable v1 tear).
    let html_b = "<html><body>\
        <div class='spacer'></div>\
        <div class='grid'>\
        <div class='card tall'></div><div class='card short'></div>\
        </div></body></html>";
    let css_b = "
        * { margin: 0; padding: 0; }
        .spacer { height: 200pt; }
        .grid { display: flex; gap: 10pt; }
        .card { width: 200pt; background-color: rgb(255, 0, 0); }
        .tall { height: 800pt; }
        .short { height: 100pt; }
    ";
    let doc_b = render_document(html_b, css_b, Margins::DEFAULT, 100);
    let p1 = issue_361_card_rects(&doc_b.pages[0], (255, 0, 0));
    assert!(
        p1.iter().any(|r| (r.h - 100.0).abs() < 1e-2),
        "nowrap: the 100pt item stays on page 1 beside its slicing sibling (pre-361 behaviour)",
    );
}

/// Control — column-direction flex (`flex-direction: column`, wrap on or
/// off) stacks items vertically like blocks; the generic per-item
/// machinery is already adequate (documented in the issue). An item that
/// straddles the boundary bounces ALONE; earlier items stay put.
#[test]
fn issue_361_column_direction_flex_keeps_generic_fragmentation() {
    // Spacer 100pt + 5 cards of 160pt stacked in a column container
    // taller than a page (cards at 100/260/420/580/740). Card 4
    // (580..740) straddles → bounces individually to the page-2 top.
    let mut html = String::from("<html><body><div class='spacer'></div><div class='grid'>");
    for _ in 0..5 {
        html.push_str("<div class='card'></div>");
    }
    html.push_str("</div></body></html>");
    let css = "
        * { margin: 0; padding: 0; }
        .spacer { height: 100pt; }
        .grid { display: flex; flex-direction: column; flex-wrap: wrap; }
        .card { width: 200pt; height: 160pt; background-color: rgb(128, 0, 128); }
    ";
    let doc = render_document(html.as_str(), css, Margins::DEFAULT, 100);
    assert_eq!(doc.pages.len(), 2, "column flex spans 2 pages");
    let m = Margins::DEFAULT;
    let p1 = issue_361_card_rects(&doc.pages[0], (128, 0, 128));
    let p2 = issue_361_card_rects(&doc.pages[1], (128, 0, 128));
    assert_eq!(
        p1.len(),
        3,
        "cards 1-3 stay on page 1 (generic per-item fragmentation); got {}",
        p1.len(),
    );
    assert_eq!(
        p2.len(),
        2,
        "cards 4-5 land on page 2 after card 4's individual bounce; got {}",
        p2.len(),
    );
    let min_y2 = p2.iter().map(|r| r.y).fold(f32::INFINITY, f32::min);
    // 2e-2 tolerance: the individual bounce overshoots the page boundary
    // by 1e-2 pt (Issue 419, PAGE_BOUNDARY_OVERSHOOT).
    assert!(
        (min_y2 - m.top).abs() < 2e-2,
        "card 4 sits flush with the page-2 content top; got y={min_y2}",
    );
}

// ---------------------------------------------------------------------------
// Issue 37 — multi-column layout
// ---------------------------------------------------------------------------

/// Helper: count glyphs whose page-x sits to the *left* / *right* of a
/// given x-threshold. Used to assert that a multi-column container has
/// genuinely placed some glyphs in each column.
fn count_glyphs_by_x(page: &super::Page, threshold_x: f32) -> (usize, usize) {
    let mut left = 0usize;
    let mut right = 0usize;
    for f in &page.fragments {
        if let Fragment::Glyph(g) = f {
            if g.x < threshold_x {
                left += 1;
            } else {
                right += 1;
            }
        }
    }
    (left, right)
}

/// 10 lines of text inside `<p style="column-count: 2">` must lay out
/// roughly 5 lines into the left column and 5 into the right. We
/// assert: page-1 carries both columns; the leftmost glyph row count
/// equals the rightmost glyph row count to within one line; the
/// rightmost column's x sits past the container's midpoint.
#[test]
fn column_count_two_splits_paragraph_into_two_columns() {
    // Each `Word_N` runs about ~50 pt at 12 pt; 16 per line ≈ 800 pt
    // single-column width. We deliberately overflow the line to force
    // the K-P breaker to produce ≥ 10 lines.
    let mut text = String::new();
    for i in 0..160 {
        text.push_str(&format!("Word{i:03} "));
    }
    let html = format!("<html><body><p>{text}</p></body></html>");
    let css = "p { column-count: 2; margin: 0; }";
    let doc = render_document(&html, css, Margins::DEFAULT, 100);
    // The paragraph fits inside a single page so we expect exactly one
    // page out of the layout (column overflow doesn't kick in for 10
    // lines × 2 columns = 20 lines).
    assert!(!doc.pages.is_empty(), "multi-column doc must have ≥ 1 page");
    let page0 = &doc.pages[0];
    let total_glyphs = page0
        .fragments
        .iter()
        .filter(|f| matches!(f, Fragment::Glyph(_)))
        .count();
    assert!(
        total_glyphs > 0,
        "multi-column page must carry glyphs; got 0"
    );

    // Container content-width at default A4 = 595.28 - 2 * 70.866 ≈
    // 453.55 pt. The container midpoint is left_margin + width/2.
    let mid_x = Margins::DEFAULT.left + (PageSize::A4.width() - 2.0 * Margins::DEFAULT.left) / 2.0;
    let (left, right) = count_glyphs_by_x(page0, mid_x);
    assert!(
        left > 0,
        "left column must carry glyphs; got left={left} right={right}"
    );
    assert!(
        right > 0,
        "right column must carry glyphs; got left={left} right={right}"
    );

    // Symmetric distribution: the two halves should be within 50% of
    // each other. (Exact 50/50 only holds when every line is the same
    // height — true for our single-paragraph fixture.)
    let total = (left + right) as f32;
    let ratio = (left.max(right) as f32) / total;
    assert!(
        ratio < 0.75,
        "left/right split should be roughly balanced; got left={left} right={right} ratio={ratio:.3}"
    );
}

/// `column-gap: 24px` must put 24 * 0.75 = 18 pt of horizontal space
/// between the rightmost glyph of the left column and the leftmost
/// glyph of the right column. We assert the gap is at least 12 pt —
/// the upper bound is loose because glyph advances and trailing
/// whitespace add their own slack.
#[test]
fn column_gap_24px_adds_visible_inter_column_space() {
    // Same fixture as the split test, but with the explicit
    // 24-px gap that the issue's acceptance test calls out.
    let mut text = String::new();
    for i in 0..200 {
        text.push_str(&format!("W{i:03} "));
    }
    let html = format!("<html><body><p>{text}</p></body></html>");
    let css_no_gap = "p { column-count: 2; column-gap: 0; margin: 0; }";
    let css_with_gap = "p { column-count: 2; column-gap: 24px; margin: 0; }";

    let doc_a = render_document(&html, css_no_gap, Margins::DEFAULT, 100);
    let doc_b = render_document(&html, css_with_gap, Margins::DEFAULT, 100);

    let mid_x = Margins::DEFAULT.left + (PageSize::A4.width() - 2.0 * Margins::DEFAULT.left) / 2.0;
    let leftmost_right_col_a = doc_a.pages[0]
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) if g.x >= mid_x => Some(g.x),
            _ => None,
        })
        .fold(f32::INFINITY, f32::min);
    let leftmost_right_col_b = doc_b.pages[0]
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) if g.x >= mid_x => Some(g.x),
            _ => None,
        })
        .fold(f32::INFINITY, f32::min);

    // With a gap, the right column's leftmost glyph must sit further
    // right than without one. The delta is approximately half the gap
    // (each column shrinks by gap/2 on the inner side; the right
    // column's left edge moves right by gap/2). 24px = 18 pt, so the
    // delta should be ≈ 9 pt. We assert ≥ 5 pt for noise tolerance.
    let delta = leftmost_right_col_b - leftmost_right_col_a;
    assert!(
        delta > 5.0,
        "column-gap: 24px must push the right column right by ≥ 5 pt; got {delta:.3}"
    );
}

/// `break-before: column` on a child block of a multi-column container
/// must force the splitter to advance to the next column even when the
/// current one still has room.
#[test]
fn break_before_column_forces_column_advance() {
    // Two short paragraphs inside a `column-count: 2` container. The
    // second paragraph carries `break-before: column`. Both should be
    // small enough to fit on the same page; without the forced
    // break they would both land in the left column (since each is
    // shorter than half the container's height). With the break, the
    // second lands in the right column.
    let html = "<html><body><div><p class='a'>first</p><p class='b'>second</p></div></body></html>";
    let css = "
        div { column-count: 2; margin: 0; }
        p { margin: 0; }
        .b { break-before: column; }
    ";
    let doc = render_document(html, css, Margins::DEFAULT, 100);
    let page0 = &doc.pages[0];
    let mid_x = Margins::DEFAULT.left + (PageSize::A4.width() - 2.0 * Margins::DEFAULT.left) / 2.0;
    let (left, right) = count_glyphs_by_x(page0, mid_x);
    assert!(
        left > 0 && right > 0,
        "break-before: column must place glyphs in BOTH columns; got left={left} right={right}"
    );
}

/// Column overflow on a single page must cascade to a new page (Issue
/// 35's line-by-line break path). 200 lines × 2 columns will eventually
/// outrun any reasonable column height; the document must therefore
/// span ≥ 2 pages.
#[test]
fn column_overflow_cascades_to_next_page() {
    let mut text = String::new();
    for i in 0..2000 {
        text.push_str(&format!("Word{i:04} "));
    }
    let html = format!("<html><body><p>{text}</p></body></html>");
    let css = "p { column-count: 2; margin: 0; }";
    let doc = render_document(&html, css, Margins::DEFAULT, 100);
    assert!(
        doc.pages.len() >= 2,
        "2000-word multi-column paragraph must overflow onto ≥ 2 pages; got {} pages",
        doc.pages.len(),
    );
    // Every page must carry at least one glyph — the loop never emits
    // an empty page when there's more content to place.
    for (i, p) in doc.pages.iter().enumerate() {
        let glyphs = p
            .fragments
            .iter()
            .filter(|f| matches!(f, Fragment::Glyph(_)))
            .count();
        assert!(
            glyphs > 0,
            "page {i} must carry ≥ 1 glyph after column overflow cascade"
        );
    }
}

// ---------------------------------------------------------------------------
// Issue 356 — keep-with-next at COLUMN breaks.
//
// The Issue 315 keep machinery was page-frame-only: a heading (UA
// `h1`–`h6 { break-after: avoid }`) landing as the LAST line of a
// column stranded there while its body started atop the next column
// (Prince 15.4 parity audit, probe 3f). The column splitter now forces
// a keep-marked line (and its whole keep chain) into the next column,
// mirroring the orphan/widow forced-break machinery.
// ---------------------------------------------------------------------------

/// Page-relative `(x, y)` of every glyph for `codepoint` on `page`.
fn issue_356_glyph_positions(page: &super::Page, codepoint: char) -> Vec<(f32, f32)> {
    page.fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) if g.glyph.codepoint == Some(u32::from(codepoint)) => {
                Some((g.x, g.y))
            }
            _ => None,
        })
        .collect()
}

/// Probe 3f: 5 + 1 + 6 one-line blocks in `columns: 2`. The balanced
/// fill puts six lines per column, stranding the `<h3>` as column 0's
/// last line. With the keep, the heading lands atop column 1 with its
/// body following — no glyph of the heading remains in the left column.
#[test]
fn issue_356_column_heading_keeps_with_body() {
    let mut html = String::from("<html><body><div class='cols'>");
    for _ in 0..5 {
        html.push_str("<p>x</p>");
    }
    html.push_str("<h3>H</h3>");
    for _ in 0..6 {
        html.push_str("<p>b</p>");
    }
    html.push_str("</div></body></html>");
    // Uniform 12-pt type everywhere (incl. the heading) so all twelve
    // lines share one height and the balancer lands on six per column.
    let css = "* { margin: 0; padding: 0; } \
        .cols { column-count: 2; column-gap: 24pt; } \
        p, h3 { font-size: 12pt; font-weight: normal; }";
    let doc = render_document(&html, css, Margins::DEFAULT, 100);
    assert!(!doc.pages.is_empty());
    let page0 = &doc.pages[0];
    let mid_x = Margins::DEFAULT.left + (PageSize::A4.width() - 2.0 * Margins::DEFAULT.left) / 2.0;
    let heading = issue_356_glyph_positions(page0, 'H');
    assert!(!heading.is_empty(), "heading glyph must be placed");
    assert!(
        heading.iter().all(|&(x, _)| x >= mid_x),
        "keep-with-next: the heading must move atop column 1, not strand \
         at column 0's bottom; heading positions: {heading:?}, mid_x={mid_x}"
    );
    // The heading sits at the TOP of column 1: no body glyph in the
    // right column is above it.
    let heading_y = heading
        .iter()
        .map(|&(_, y)| y)
        .fold(f32::INFINITY, f32::min);
    let body_above = issue_356_glyph_positions(page0, 'b')
        .iter()
        .filter(|&&(x, y)| x >= mid_x && y < heading_y - 1e-3)
        .count();
    assert_eq!(
        body_above, 0,
        "the heading must be the topmost content of column 1"
    );
    // Body follows the heading in the same column (≥ 1 'b' in col 1).
    let body_right = issue_356_glyph_positions(page0, 'b')
        .iter()
        .filter(|&&(x, _)| x >= mid_x)
        .count();
    assert!(
        body_right > 0,
        "the body must follow the heading into column 1"
    );
}

/// Chained keeps: `h3` + `h4` + body. Both headings must hop into the
/// next column together (the forced break lands before the CHAIN head,
/// the `h3`).
#[test]
fn issue_356_chained_headings_travel_together() {
    let mut html = String::from("<html><body><div class='cols'>");
    for _ in 0..4 {
        html.push_str("<p>x</p>");
    }
    html.push_str("<h3>H</h3><h4>K</h4>");
    for _ in 0..6 {
        html.push_str("<p>b</p>");
    }
    html.push_str("</div></body></html>");
    let css = "* { margin: 0; padding: 0; } \
        .cols { column-count: 2; column-gap: 24pt; } \
        p, h3, h4 { font-size: 12pt; font-weight: normal; }";
    let doc = render_document(&html, css, Margins::DEFAULT, 100);
    let page0 = &doc.pages[0];
    let mid_x = Margins::DEFAULT.left + (PageSize::A4.width() - 2.0 * Margins::DEFAULT.left) / 2.0;
    let h3 = issue_356_glyph_positions(page0, 'H');
    let h4 = issue_356_glyph_positions(page0, 'K');
    assert!(!h3.is_empty() && !h4.is_empty(), "both headings placed");
    assert!(
        h3.iter().all(|&(x, _)| x >= mid_x),
        "chained keep: the h3 travels into column 1; positions: {h3:?}"
    );
    assert!(
        h4.iter().all(|&(x, _)| x >= mid_x),
        "chained keep: the h4 travels into column 1; positions: {h4:?}"
    );
}

/// Anti-stall: a keep-marked heading TALLER than a column cannot keep
/// with anything — it splits across columns like any over-tall block
/// and layout terminates (the column mirror of
/// `issue_315_heading_taller_than_page_does_not_loop`).
#[test]
fn issue_356_heading_taller_than_column_does_not_loop() {
    let mut html = String::from("<html><body><div class='cols'><h3>");
    for i in 0..300 {
        html.push_str(&format!("Word{i} "));
    }
    html.push_str("</h3><p>b</p></div></body></html>");
    let css = "* { margin: 0; padding: 0; } \
        .cols { column-count: 2; } \
        h3 { font-size: 12pt; }";
    let doc = render_document(&html, css, Margins::DEFAULT, 100);
    assert!(!doc.pages.is_empty(), "layout must terminate");
    // The trailing body paragraph still places — no infinite forcing.
    let placed = doc
        .pages
        .iter()
        .any(|p| !issue_356_glyph_positions(p, 'b').is_empty());
    assert!(placed, "the trailing body paragraph must still be placed");
}

// ---------------------------------------------------------------------------
// Issue 359 — page-spanning multicol container left blank pages before
// its next sibling.
//
// The taffy pass sizes a multi-column container as its UN-balanced
// single-column strip (N× the painted, column-compacted extent); the
// sibling after the container inherited a flow position derived from
// that phantom strip. `apply_balanced_container_heights` now pins the
// container's strip rect to the splitter's balanced height and
// re-stacks the flow below it (the Prince 15 parity audit's probes
// 3c/3cc: pages 5–8 fully blank before the `after` sibling).
// ---------------------------------------------------------------------------

/// Probe 3cc (control, no heading): 240 one-line paragraphs in
/// `columns: 2` span four-ish pages; the `Z`-marked sibling must start
/// on the page the last column line paints on — zero blank pages.
/// Pre-fix: the painted columns ended on page 2 while the marker
/// landed on page 4, leaving page 3 fully blank.
#[test]
fn issue_359_page_spanning_multicol_no_blank_pages() {
    let mut html = String::from("<html><body><div class='cols'>");
    for _ in 0..240 {
        html.push_str("<p>x</p>");
    }
    html.push_str("</div><p>Z</p></body></html>");
    let css = "* { margin: 0; padding: 0; } \
        .cols { column-count: 2; column-gap: 24pt; } \
        p { font-size: 12pt; }";
    let doc = render_document(&html, css, Margins::DEFAULT, 100);
    assert!(doc.pages.len() >= 2, "fixture must span multiple pages");
    // Zero blank pages: every emitted page carries at least one glyph.
    for (i, p) in doc.pages.iter().enumerate() {
        assert!(
            !glyphs(p).is_empty(),
            "page {i} of {} must carry glyphs (blank page after a \
             page-spanning multicol container)",
            doc.pages.len()
        );
    }
    // The sibling starts on the page the last column content paints on.
    let marker_page = doc
        .pages
        .iter()
        .position(|p| !issue_356_glyph_positions(p, 'Z').is_empty())
        .expect("marker paragraph must be placed");
    let last_column_page = doc
        .pages
        .iter()
        .rposition(|p| !issue_356_glyph_positions(p, 'x').is_empty())
        .expect("column content must be placed");
    assert_eq!(
        marker_page, last_column_page,
        "the sibling must start on the page immediately after the last \
         painted column content (same page here — the columns end \
         mid-page); marker_page={marker_page} last_column_page={last_column_page}"
    );
    // And below the last painted column line — no overlap.
    let marker_y = issue_356_glyph_positions(&doc.pages[marker_page], 'Z')[0].1;
    let last_col_y = issue_356_glyph_positions(&doc.pages[last_column_page], 'x')
        .iter()
        .map(|&(_, y)| y)
        .fold(f32::NEG_INFINITY, f32::max);
    assert!(
        marker_y > last_col_y + 1.0,
        "sibling must paint below the last column line; marker_y={marker_y} \
         last_col_y={last_col_y}"
    );
}

/// Probe 3c (heading variant): the keep-with-next hop near the strip
/// boundary forces an overflow batch that holds only a handful of
/// lines. The partial last batch must bill its painted fill — not a
/// full `column_height` — so the sibling still lands right after the
/// last painted line instead of a whole batch-height (pages!) later.
#[test]
fn issue_359_partial_overflow_batch_bills_painted_fill() {
    let mut html = String::from("<html><body><div class='cols'>");
    for i in 0..120 {
        html.push_str(&format!(
            "<p>filler {i} lorem ipsum dolor sit amet consectetur adipiscing elit</p>"
        ));
    }
    html.push_str("<h3>HEADMARK deep in tall multicol</h3>");
    for i in 0..120 {
        html.push_str(&format!(
            "<p>body {i} ut enim ad minim veniam quis nostrud exercitation</p>"
        ));
    }
    html.push_str("</div><p>Z after the container</p></body></html>");
    let css = "body { margin: 0; font-size: 10pt; } \
        .cols { column-count: 2; column-gap: 12pt; }";
    let doc = render_document(&html, css, Margins::DEFAULT, 12);
    assert!(doc.pages.len() >= 2, "fixture must span multiple pages");
    for (i, p) in doc.pages.iter().enumerate() {
        assert!(
            !glyphs(p).is_empty(),
            "page {i} of {} must carry glyphs (blank page from a \
             full-column-height bill on a nearly-empty overflow batch)",
            doc.pages.len()
        );
    }
    let marker_page = doc
        .pages
        .iter()
        .position(|p| !issue_356_glyph_positions(p, 'Z').is_empty())
        .expect("marker paragraph must be placed");
    let last_content_page = doc.pages.len() - 1;
    assert_eq!(
        marker_page, last_content_page,
        "the sibling must close the document right after the painted \
         columns, not a batch-height later"
    );
}

/// One-page control: a short multicol container followed by a sibling.
/// The sibling must sit immediately below the balanced columns (one
/// paragraph-line gap), not below the container's un-balanced
/// single-column strip (which is ~2× taller for `columns: 2`).
#[test]
fn issue_359_sibling_lands_immediately_after_balanced_columns() {
    let mut html = String::from("<html><body><div class='cols'>");
    for _ in 0..8 {
        html.push_str("<p>x</p>");
    }
    html.push_str("</div><p>Z</p></body></html>");
    let css = "* { margin: 0; padding: 0; } \
        .cols { column-count: 2; column-gap: 24pt; } \
        p { font-size: 12pt; }";
    let doc = render_document(&html, css, Margins::DEFAULT, 100);
    assert_eq!(doc.pages.len(), 1, "control fits one page");
    let page0 = &doc.pages[0];
    let col_ys: Vec<f32> = issue_356_glyph_positions(page0, 'x')
        .iter()
        .map(|&(_, y)| y)
        .collect();
    let col_last_y = col_ys.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let col_first_y = col_ys.iter().copied().fold(f32::INFINITY, f32::min);
    // 8 one-line paragraphs balance to 4 lines per column, so the
    // per-line pitch is (last - first) / 3.
    let line_pitch = (col_last_y - col_first_y) / 3.0;
    let marker_y = issue_356_glyph_positions(page0, 'Z')[0].1;
    assert!(
        marker_y > col_last_y + 0.5,
        "sibling paints below the last column line; marker_y={marker_y} \
         col_last_y={col_last_y}"
    );
    assert!(
        marker_y < col_last_y + 2.5 * line_pitch,
        "sibling must hug the balanced columns (≤ ~2 line pitches below \
         the last line), not sit below the un-balanced strip; \
         marker_y={marker_y} col_last_y={col_last_y} pitch={line_pitch}"
    );
}

/// An authored container height wins: the columns overflow the box per
/// CSS Multi-column 1 §7 and the sibling keeps flowing from the
/// authored bottom edge — the balanced-height pin must not fire.
#[test]
fn issue_359_authored_height_container_keeps_authored_flow() {
    let mut html = String::from("<html><body><div class='cols'>");
    for _ in 0..4 {
        html.push_str("<p>x</p>");
    }
    html.push_str("</div><p>Z</p></body></html>");
    let css = "* { margin: 0; padding: 0; } \
        .cols { column-count: 2; column-gap: 24pt; height: 200pt; } \
        p { font-size: 12pt; }";
    let doc = render_document(&html, css, Margins::DEFAULT, 100);
    let page0 = &doc.pages[0];
    let col_first_y = issue_356_glyph_positions(page0, 'x')
        .iter()
        .map(|&(_, y)| y)
        .fold(f32::INFINITY, f32::min);
    let marker_y = issue_356_glyph_positions(page0, 'Z')[0].1;
    assert!(
        marker_y - col_first_y >= 200.0 - 20.0,
        "with an authored height the sibling flows from the authored \
         bottom (~200pt below the container top), not the balanced \
         column extent; marker_y={marker_y} col_first_y={col_first_y}"
    );
}

/// A container whose subtree carries in-flow block content the column
/// model does not re-route (here: a block with an authored height)
/// keeps its taffy strip height — the pin is disqualified so the
/// unmodelled content's space stays reserved.
#[test]
fn issue_359_unmodelled_descendant_disables_compaction() {
    let html = "<html><body><div class='cols'>\
        <p>x</p><p>x</p>\
        <div class='spacer'></div>\
        <p>x</p><p>x</p>\
        </div><p>Z</p></body></html>";
    let css = "* { margin: 0; padding: 0; } \
        .cols { column-count: 2; column-gap: 24pt; } \
        .spacer { height: 100pt; } \
        p { font-size: 12pt; }";
    let doc = render_document(html, css, Margins::DEFAULT, 100);
    let page0 = &doc.pages[0];
    let col_first_y = issue_356_glyph_positions(page0, 'x')
        .iter()
        .map(|&(_, y)| y)
        .fold(f32::INFINITY, f32::min);
    let marker_y = issue_356_glyph_positions(page0, 'Z')[0].1;
    // The taffy strip stacks 4 one-line paragraphs (~56pt) + the 100pt
    // spacer; a balanced pin would compact the sibling to ~2 lines
    // below the container top. The disqualifier must keep the sibling
    // past the spacer's reserved space.
    assert!(
        marker_y - col_first_y >= 100.0,
        "a container with unmodelled block content keeps its taffy strip \
         height; marker_y={marker_y} col_first_y={col_first_y}"
    );
}

/// Determinism — two runs of the same multi-page input produce the
/// same `Vec<Page>` count and the same per-page fragment counts.
#[test]
fn multi_page_layout_is_deterministic() {
    let mut html = String::from("<html><body>");
    for _ in 0..50 {
        html.push_str("<p>determinism check</p>");
    }
    html.push_str("</body></html>");

    let a = render_document(&html, "p { margin: 0; }", Margins::DEFAULT, 100);
    let b = render_document(&html, "p { margin: 0; }", Margins::DEFAULT, 100);
    assert_eq!(
        a.pages.len(),
        b.pages.len(),
        "two runs disagree on page count: {} vs {}",
        a.pages.len(),
        b.pages.len(),
    );
    for (i, (pa, pb)) in a.pages.iter().zip(b.pages.iter()).enumerate() {
        assert_eq!(
            format_page(pa),
            format_page(pb),
            "page {i} format differs between runs",
        );
    }
}

// ---------------------------------------------------------------------------
// Issue 39 — table layout (basic, no spanning).
//
// Each test drives the full pipeline through `layout_page` /
// `layout_document` and inspects fragments / pages for the
// table-specific invariants.
// ---------------------------------------------------------------------------

/// 3×3 table: every cell renders at least one glyph and the glyphs
/// occupy three distinct y-rows (one per table row).
#[test]
fn three_by_three_table_emits_cells_in_a_grid() {
    let html = "<table>\
                  <tr><td>A</td><td>B</td><td>C</td></tr>\
                  <tr><td>D</td><td>E</td><td>F</td></tr>\
                  <tr><td>G</td><td>H</td><td>I</td></tr>\
                </table>";
    let css = "table { border-spacing: 0; }";
    let page = render(html, css, Margins::DEFAULT);
    let gs = glyphs(&page);
    assert!(
        gs.len() >= 9,
        "3×3 table should emit at least 9 glyphs (one per cell), got {}",
        gs.len()
    );
    // Distinct y values — there must be exactly three unique row tops
    // up to a small epsilon.
    let mut ys: Vec<f32> = gs.iter().map(|g| g.y).collect();
    ys.sort_by(|a, b| a.partial_cmp(b).unwrap());
    ys.dedup_by(|a, b| (*a - *b).abs() < 0.5);
    assert_eq!(
        ys.len(),
        3,
        "expected 3 distinct row y-coordinates, got {ys:?}",
    );
    // Distinct x values — at least three columns.
    let mut xs: Vec<f32> = gs.iter().map(|g| g.x).collect();
    xs.sort_by(|a, b| a.partial_cmp(b).unwrap());
    xs.dedup_by(|a, b| (*a - *b).abs() < 0.5);
    assert!(
        xs.len() >= 3,
        "expected ≥ 3 distinct column x-coordinates, got {xs:?}",
    );
}

/// A wide cell in column 1 widens column 1 for every row.
#[test]
fn wide_cell_in_first_column_widens_column_for_all_rows() {
    let html = "<table>\
                  <tr><td>SHORT</td><td>X</td></tr>\
                  <tr><td>A VERY WIDE COLUMN ONE CELL</td><td>X</td></tr>\
                </table>";
    let css = "table { border-spacing: 0; }";
    let page = render(html, css, Margins::DEFAULT);
    let gs = glyphs(&page);
    assert!(!gs.is_empty(), "table must render some glyphs");
    // Find the leftmost x of the second column. Both row's column-2
    // cells contain "X" — there should be exactly one or two glyphs
    // for "X" at the SAME x position across both rows (within
    // epsilon).
    //
    // We pick the maximum x in the glyph stream (rightmost glyph)
    // and assert at least two y-coordinates share it (≈ both X cells).
    let max_x = gs.iter().map(|g| g.x).fold(f32::NEG_INFINITY, f32::max);
    let aligned_ys: Vec<f32> = gs
        .iter()
        .filter(|g| (g.x - max_x).abs() < 1.0)
        .map(|g| g.y)
        .collect();
    let mut uniq = aligned_ys.clone();
    uniq.sort_by(|a, b| a.partial_cmp(b).unwrap());
    uniq.dedup_by(|a, b| (*a - *b).abs() < 0.5);
    assert!(
        uniq.len() >= 2,
        "column-2 cells should align on the same x across both rows; got distinct ys {uniq:?}",
    );
}

/// `border-spacing: 8px` adds a visible horizontal gap between cells.
#[test]
fn border_spacing_adds_inter_cell_gaps() {
    let html = "<table><tr><td>A</td><td>B</td></tr></table>";
    let css_no_space = "table { border-spacing: 0; }";
    let css_with_space = "table { border-spacing: 8pt; }";
    let pa = render(html, css_no_space, Margins::DEFAULT);
    let pb = render(html, css_with_space, Margins::DEFAULT);
    let ga = glyphs(&pa);
    let gb = glyphs(&pb);
    assert!(ga.len() >= 2, "must have at least A and B glyphs");
    assert!(gb.len() >= 2, "must have at least A and B glyphs");
    // The B cell's leftmost x is shifted right by at least 8pt in the
    // spaced layout (border-spacing applies between cells AND at the
    // table edges, so the actual shift is larger).
    let xa_b = ga.iter().map(|g| g.x).fold(f32::NEG_INFINITY, f32::max);
    let xb_b = gb.iter().map(|g| g.x).fold(f32::NEG_INFINITY, f32::max);
    assert!(
        xb_b > xa_b + 7.0,
        "border-spacing should shift the second cell right by ≥ 8pt; got xa={xa_b} xb={xb_b}",
    );
}

/// A table that overflows the page splits at a row boundary — every
/// row's glyphs land entirely on one page (no cell straddles a page
/// break).
#[test]
fn table_splits_at_row_boundary_across_pages() {
    // 120 rows × ~15pt each ≈ 1800pt — more than 2 A4 content
    // strips (700pt each), so this MUST overflow to at least 3
    // pages.
    let mut html = String::from("<html><body><table>");
    for i in 0..120 {
        html.push_str(&format!("<tr><td>row {i}</td></tr>"));
    }
    html.push_str("</table></body></html>");
    let doc = render_document(&html, "table { border-spacing: 0; }", Margins::DEFAULT, 100);
    assert!(
        doc.pages.len() >= 2,
        "120 rows should overflow a single A4 page; got {} pages",
        doc.pages.len(),
    );
    // For every page, group glyphs by y (rounded to 1pt). For each
    // row, all glyphs must share the same y and that y must lie
    // inside the page's content area.
    for (i, page) in doc.pages.iter().enumerate() {
        let gs: Vec<_> = page
            .fragments
            .iter()
            .filter_map(|f| match f {
                Fragment::Glyph(g) => Some(g),
                _ => None,
            })
            .collect();
        if gs.is_empty() {
            continue;
        }
        let max_y = gs.iter().map(|g| g.y).fold(f32::NEG_INFINITY, f32::max);
        let page_bottom = PageSize::A4.height() - Margins::DEFAULT.bottom;
        assert!(
            max_y <= page_bottom + 1.0,
            "page {i}: glyph at y={max_y} exceeds the bottom margin ({page_bottom})",
        );
    }
}

/// `caption-side: top` (the initial value) positions the caption
/// above the row grid.
#[test]
fn caption_renders_above_table_when_caption_side_top() {
    let html = "<table>\
                  <caption>CAP</caption>\
                  <tr><td>cell</td></tr>\
                </table>";
    let css = "table { border-spacing: 0; }";
    let page = render(html, css, Margins::DEFAULT);
    let gs = glyphs(&page);
    assert!(
        gs.len() >= 5,
        "expected at least 5 glyphs (CAP + cell), got {}",
        gs.len()
    );
    // The smallest y is the caption (top); the largest y is the cell
    // content below it.
    let min_y = gs.iter().map(|g| g.y).fold(f32::INFINITY, f32::min);
    let max_y = gs.iter().map(|g| g.y).fold(f32::NEG_INFINITY, f32::max);
    assert!(
        max_y > min_y + 1e-3,
        "caption must sit above the row content; min_y={min_y} max_y={max_y}",
    );
}

/// Issue 340 — `caption-side: bottom` renders the caption BELOW the
/// row grid instead of silently dropping it (pre-340 the layout
/// pre-pass returned `None` for the `Bottom` arm and the caption's
/// content vanished from the PDF). The caption text uses '§'
/// (U+00A7) so its glyphs are trivially identifiable.
#[test]
fn issue_340_caption_renders_below_table_when_caption_side_bottom() {
    let html = "<table>\
                  <caption>\u{a7}\u{a7}\u{a7}</caption>\
                  <tr><td>cell</td></tr>\
                </table>";
    let css = "table { border-spacing: 0; caption-side: bottom; }";
    let page = render(html, css, Margins::DEFAULT);
    let gs = glyphs(&page);
    let caption_ys: Vec<f32> = gs
        .iter()
        .filter(|g| g.glyph.codepoint == Some(0x00a7))
        .map(|g| g.y)
        .collect();
    let cell_ys: Vec<f32> = gs
        .iter()
        .filter(|g| g.glyph.codepoint != Some(0x00a7))
        .map(|g| g.y)
        .collect();
    assert!(
        !caption_ys.is_empty(),
        "Issue 340: the bottom caption's glyphs must be emitted (data loss)",
    );
    assert!(!cell_ys.is_empty(), "the cell glyphs must be emitted");
    let cap_min = caption_ys.iter().copied().fold(f32::INFINITY, f32::min);
    let cell_max = cell_ys.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    assert!(
        cap_min > cell_max + 1e-3,
        "bottom caption must render below the row grid; caption min_y={cap_min} \
         cell max_y={cell_max}",
    );
}

/// Issue 340 — a table that fragments across pages keeps its bottom
/// caption with the FINAL row fragment: the caption lands on the same
/// page as the last row's glyphs and below them — never lost, never
/// stranded on a page without grid content.
#[test]
fn issue_340_fragmented_table_keeps_bottom_caption_with_final_row() {
    // Three ~288pt rows (12pt × line-height 24) overflow the A4
    // content strip (~691pt with default 25mm margins), forcing a
    // row-boundary break; the caption must follow the final row onto
    // the continuation page.
    let html = "<table>\
                  <caption>\u{a7}\u{a7}\u{a7}</caption>\
                  <tr><td>row 1</td></tr>\
                  <tr><td>row 2</td></tr>\
                  <tr><td>row 3</td></tr>\
                </table>";
    let css = "table { border-spacing: 0; caption-side: bottom; }\
               td { padding: 0; border: 0; font-size: 12pt; line-height: 24.0; }";
    let doc = render_document(html, css, Margins::DEFAULT, 5);
    assert!(
        doc.pages.len() >= 2,
        "test setup: the table must fragment across at least two pages, got {}",
        doc.pages.len()
    );
    // Locate the caption glyphs and the last page carrying row glyphs.
    let mut caption_page: Option<usize> = None;
    let mut last_row_page: Option<usize> = None;
    for (i, page) in doc.pages.iter().enumerate() {
        let gs = glyphs(page);
        if gs.iter().any(|g| g.glyph.codepoint == Some(0x00a7)) {
            caption_page = Some(i);
        }
        if gs.iter().any(|g| g.glyph.codepoint != Some(0x00a7)) {
            last_row_page = Some(i);
        }
    }
    let caption_page = caption_page
        .expect("Issue 340: the bottom caption must survive table fragmentation (data loss)");
    let last_row_page = last_row_page.expect("row glyphs must be emitted");
    assert_eq!(
        caption_page, last_row_page,
        "the bottom caption must land on the final row fragment's page",
    );
    // And below the last row's glyphs on that page.
    let gs = glyphs(&doc.pages[caption_page]);
    let cap_min = gs
        .iter()
        .filter(|g| g.glyph.codepoint == Some(0x00a7))
        .map(|g| g.y)
        .fold(f32::INFINITY, f32::min);
    let row_max = gs
        .iter()
        .filter(|g| g.glyph.codepoint != Some(0x00a7))
        .map(|g| g.y)
        .fold(f32::NEG_INFINITY, f32::max);
    assert!(
        cap_min > row_max + 1e-3,
        "bottom caption (min_y={cap_min}) must sit below the final row \
         fragment (max_y={row_max})",
    );
}

/// Table determinism — same input produces byte-equal `format_page`.
#[test]
fn table_layout_is_deterministic() {
    let html = "<table>\
                  <tr><td>one</td><td>two</td></tr>\
                  <tr><td>three</td><td>four</td></tr>\
                </table>";
    let css = "table { border-spacing: 4pt; }";
    let p1 = render(html, css, Margins::DEFAULT);
    let p2 = render(html, css, Margins::DEFAULT);
    assert_eq!(
        format_page(&p1),
        format_page(&p2),
        "byte-equal input must yield byte-equal table page snapshot",
    );
}

// ---------------------------------------------------------------------------
// Issue 60 — table colspan / rowspan + thead repetition across pages.
// ---------------------------------------------------------------------------

/// `<th colspan="2">` produces a header cell whose glyphs span two
/// column widths — assert by inspecting the rendered fragment list.
#[test]
fn colspan_header_spans_two_columns_in_rendered_fragments() {
    let html = "<table>\
                  <tr><th colspan=\"2\">Wide Header</th><th>X</th></tr>\
                  <tr><td>cell1</td><td>cell2</td><td>cell3</td></tr>\
                </table>";
    let css = "table { border-spacing: 0; }";
    let page = render(html, css, Margins::DEFAULT);
    let gs = glyphs(&page);
    assert!(!gs.is_empty(), "table must render some glyphs");
    // The first row's leftmost glyph (the header) must sit at the
    // same x as the body row's first cell — the colspan=2 origin is
    // at column 0. The header's *rightmost* glyph must reach past
    // the first body-cell column's right edge (because it covers
    // columns 0 + 1).
    let min_y = gs.iter().map(|g| g.y).fold(f32::INFINITY, f32::min);
    let header_glyphs: Vec<_> = gs.iter().filter(|g| (g.y - min_y).abs() < 0.5).collect();
    let body_glyphs: Vec<_> = gs.iter().filter(|g| (g.y - min_y).abs() >= 0.5).collect();
    assert!(!header_glyphs.is_empty(), "header glyphs must exist");
    assert!(!body_glyphs.is_empty(), "body glyphs must exist");
    // Body row column boundaries: distinct x's among body glyphs.
    let mut body_xs: Vec<f32> = body_glyphs.iter().map(|g| g.x).collect();
    body_xs.sort_by(|a, b| a.partial_cmp(b).unwrap());
    body_xs.dedup_by(|a, b| (*a - *b).abs() < 0.5);
    assert!(
        body_xs.len() >= 3,
        "body row should have ≥ 3 distinct column starts: {body_xs:?}"
    );
    // Header's rightmost glyph must reach past body column 1's
    // leftmost x (i.e. the header crosses into column 1's space).
    let header_right = header_glyphs
        .iter()
        .map(|g| g.x)
        .fold(f32::NEG_INFINITY, f32::max);
    let col1_left = body_xs[1];
    assert!(
        header_right >= col1_left,
        "colspan=2 header right edge ({header_right}) should reach into column 1 (starts at {col1_left})",
    );
}

/// `<td rowspan="3">` spans three row heights — assert via fragment
/// inspection that the spanning cell's first glyph sits at the first
/// row's y while the bottom of its background rect reaches past the
/// third row's bottom.
#[test]
fn rowspan_three_cell_spans_three_row_heights_in_fragments() {
    let html = "<table>\
                  <tr><td rowspan=\"3\">L</td><td>r1</td></tr>\
                  <tr><td>r2</td></tr>\
                  <tr><td>r3</td></tr>\
                </table>";
    // Add background so the rowspan cell produces a Rect fragment we
    // can inspect (the fragment carries `h`).
    let css = "table { border-spacing: 0; } td { background: red; }";
    let page = render(html, css, Margins::DEFAULT);
    // Collect every rect fragment and find the tallest one — that's
    // the rowspan=3 cell.
    let rects: Vec<_> = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Rect(r) => Some(r),
            _ => None,
        })
        .collect();
    assert!(
        !rects.is_empty(),
        "expected background rects for every <td>"
    );
    let tallest = rects
        .iter()
        .max_by(|a, b| a.h.partial_cmp(&b.h).unwrap())
        .unwrap();
    // The three single-row cells each contribute a rect of height ≈
    // one row. The rowspan=3 cell's rect height must equal the sum
    // of those three plus zero spacing (border-spacing: 0) — well
    // above ~2.5× one of the single-row rects.
    let single_row_h = rects
        .iter()
        .filter(|r| r.h < tallest.h - 0.5)
        .map(|r| r.h)
        .fold(f32::NEG_INFINITY, f32::max);
    assert!(
        tallest.h > 2.5 * single_row_h,
        "rowspan=3 cell rect h={} should be ≥ 2.5× the single-row h={}",
        tallest.h,
        single_row_h,
    );
}

/// A many-row table with a `<thead>` breaks across multiple pages,
/// and the header row's text fragments reappear at the top of every
/// page the table spans.
#[test]
fn thead_repeats_at_top_of_each_page_when_table_spans_multiple_pages() {
    // 80 rows × ~15pt each ≈ 1200pt — more than one A4 content
    // strip (700pt), so this MUST overflow to at least 2 pages.
    let mut html = String::from("<html><body><table>");
    html.push_str("<thead><tr><th>HDR</th></tr></thead><tbody>");
    for i in 0..80 {
        html.push_str(&format!("<tr><td>row {i}</td></tr>"));
    }
    html.push_str("</tbody></table></body></html>");
    let doc = render_document(&html, "table { border-spacing: 0; }", Margins::DEFAULT, 100);
    assert!(
        doc.pages.len() >= 2,
        "80-row table should overflow a single page; got {} pages",
        doc.pages.len(),
    );
    // For every page, scan its glyph fragments and check that an
    // "HDR" header is present near the page top.
    for (page_idx, page) in doc.pages.iter().enumerate() {
        let gs: Vec<_> = page
            .fragments
            .iter()
            .filter_map(|f| match f {
                Fragment::Glyph(g) => Some(g),
                _ => None,
            })
            .collect();
        if gs.is_empty() {
            continue;
        }
        let min_y = gs.iter().map(|g| g.y).fold(f32::INFINITY, f32::min);
        // The top-most glyph row on every page should sit near the
        // top margin (the header strip).
        let top_margin = Margins::DEFAULT.top;
        assert!(
            min_y >= top_margin - 1.0 && min_y <= top_margin + 30.0,
            "page {page_idx}: top-most glyph y={min_y} should sit near the top margin ({top_margin})",
        );
        // Per Issue 60: every page (incl. page 1) must contain the
        // header glyphs. Count glyphs in the top strip ≈ header
        // strip — there should be at least one (the "H" of "HDR").
        let top_strip_glyphs: usize = gs.iter().filter(|g| (g.y - min_y).abs() < 0.5).count();
        assert!(
            top_strip_glyphs >= 1,
            "page {page_idx}: expected at least one glyph in the top strip (the repeated thead row)",
        );
    }
}

/// Verify that on a multi-page thead-bearing table, the FIRST glyph
/// on the second page IS the header text (and not the next body row).
/// This is the load-bearing "header is replayed before the body
/// resumes" invariant.
#[test]
fn thead_replay_precedes_body_on_continuation_pages() {
    // Same shape as the previous test but we additionally check that
    // page 2's earliest glyph sits at the same x-position as page 1's
    // header — i.e. the replayed header lives at the same column
    // origin, not at an arbitrary "next body row" location.
    let mut html = String::from("<html><body><table>");
    html.push_str("<thead><tr><th>HDR</th></tr></thead><tbody>");
    for i in 0..80 {
        html.push_str(&format!("<tr><td>row {i}</td></tr>"));
    }
    html.push_str("</tbody></table></body></html>");
    let doc = render_document(&html, "table { border-spacing: 0; }", Margins::DEFAULT, 100);
    assert!(
        doc.pages.len() >= 2,
        "table should span multiple pages; got {}",
        doc.pages.len(),
    );
    // Find page 0's header x (top-most glyph).
    let page0_glyphs: Vec<_> = doc.pages[0]
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) => Some(g),
            _ => None,
        })
        .collect();
    let page0_min_y = page0_glyphs
        .iter()
        .map(|g| g.y)
        .fold(f32::INFINITY, f32::min);
    let page0_header_left = page0_glyphs
        .iter()
        .filter(|g| (g.y - page0_min_y).abs() < 0.5)
        .map(|g| g.x)
        .fold(f32::INFINITY, f32::min);
    // Page 1's top-strip glyphs should start at the same x.
    let page1_glyphs: Vec<_> = doc.pages[1]
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) => Some(g),
            _ => None,
        })
        .collect();
    let page1_min_y = page1_glyphs
        .iter()
        .map(|g| g.y)
        .fold(f32::INFINITY, f32::min);
    let page1_top_left = page1_glyphs
        .iter()
        .filter(|g| (g.y - page1_min_y).abs() < 0.5)
        .map(|g| g.x)
        .fold(f32::INFINITY, f32::min);
    assert!(
        (page0_header_left - page1_top_left).abs() < 1.0,
        "header replay on page 2 should start at the same x ({page0_header_left}) as the original header, got {page1_top_left}",
    );
}

// ---------------------------------------------------------------------------
// Issue 376 — `break-before` / `break-after` at table-row granularity.
// ---------------------------------------------------------------------------

/// `tr { break-before: page }` on a body row of a SHORT table (one that
/// otherwise fits a single page) forces that row — and everything after
/// it — onto a fresh page. Pinned probe from the audit: pre-376 this was
/// byte-identical to the control (single page).
#[test]
fn issue_376_tr_break_before_page_forces_new_page() {
    let html = "<html><body><table>\
                  <tr><td>alpha</td></tr>\
                  <tr class='brk'><td>bravo</td></tr>\
                  <tr><td>charlie</td></tr>\
                </table></body></html>";
    let css = "table { border-spacing: 0; } tr.brk { break-before: page; }";
    let doc = render_document(html, css, Margins::DEFAULT, 10);
    assert!(
        doc.pages.len() >= 2,
        "tr break-before:page must force a second page; got {} page(s)",
        doc.pages.len(),
    );
    // The control (no break prop) fits one page.
    let ctrl = render_document(html, "table { border-spacing: 0; }", Margins::DEFAULT, 10);
    assert_eq!(
        ctrl.pages.len(),
        1,
        "control short table fits one page; got {}",
        ctrl.pages.len(),
    );
    // Page 1 carries the rows before the break; page 2 carries the
    // forced row (and the row after it).
    assert!(
        !glyphs(&doc.pages[0]).is_empty(),
        "page 1 must carry the first row",
    );
    assert!(
        !glyphs(&doc.pages[1]).is_empty(),
        "page 2 must carry the forced row",
    );
}

/// The repeating `<thead>` header MUST re-emit at the top of a page
/// reached by a FORCED row break, exactly as it does for automatic
/// breaks (Issue 60). A short table with a thead and a body row that
/// declares `break-before: page` spans two pages; both pages carry the
/// header glyphs in the top strip.
#[test]
fn issue_376_thead_repeats_after_forced_break() {
    let html = "<html><body><table>\
                  <thead><tr><th>HDR</th></tr></thead>\
                  <tbody>\
                    <tr><td>alpha</td></tr>\
                    <tr class='brk'><td>bravo</td></tr>\
                  </tbody>\
                </table></body></html>";
    let css = "table { border-spacing: 0; } tr.brk { break-before: page; }";
    let doc = render_document(html, css, Margins::DEFAULT, 10);
    assert!(
        doc.pages.len() >= 2,
        "forced break must produce a second page; got {}",
        doc.pages.len(),
    );
    let top_margin = Margins::DEFAULT.top;
    for (page_idx, page) in doc.pages.iter().take(2).enumerate() {
        let gs = glyphs(page);
        assert!(!gs.is_empty(), "page {page_idx} must have glyphs");
        let min_y = gs.iter().map(|g| g.y).fold(f32::INFINITY, f32::min);
        assert!(
            min_y >= top_margin - 1.0 && min_y <= top_margin + 30.0,
            "page {page_idx}: top-most glyph y={min_y} should sit near the top margin ({top_margin}) — the replayed header strip",
        );
        let top_strip_glyphs = gs.iter().filter(|g| (g.y - min_y).abs() < 0.5).count();
        assert!(
            top_strip_glyphs >= 1,
            "page {page_idx}: expected the repeated thead row in the top strip",
        );
    }
}

/// `break-after: page` on the LAST row must NOT spawn a trailing blank
/// page — a short table whose final row carries `break-after: page`
/// renders on exactly ONE page (byte-identical to the control).
#[test]
fn issue_376_break_after_page_last_row_no_trailing_blank() {
    let html = "<html><body><table>\
                  <tr><td>alpha</td></tr>\
                  <tr class='brk'><td>bravo</td></tr>\
                </table></body></html>";
    let css = "table { border-spacing: 0; } tr.brk { break-after: page; }";
    let doc = render_document(html, css, Margins::DEFAULT, 10);
    let ctrl = render_document(html, "table { border-spacing: 0; }", Margins::DEFAULT, 10);
    assert_eq!(
        doc.pages.len(),
        ctrl.pages.len(),
        "break-after:page on the last row must not add a trailing blank page \
         ({} vs control {})",
        doc.pages.len(),
        ctrl.pages.len(),
    );
}

// ---------------------------------------------------------------------------
// Issue 88 — `<tfoot>` page-bottom repetition.
// ---------------------------------------------------------------------------

/// A 50-row table with both `<thead>` and `<tfoot>` spans multiple
/// pages. On every continuation page (every page except the last) the
/// tfoot's glyphs must appear in the bottom strip; on the final page
/// the tfoot renders inline directly after the last body row, NOT in
/// a reserved bottom strip.
#[test]
fn tfoot_repeats_at_bottom_of_each_continuation_page() {
    let mut html = String::from("<html><body><table>");
    html.push_str("<thead><tr><th>HDR</th></tr></thead>");
    html.push_str("<tfoot><tr><td>FOOT</td></tr></tfoot>");
    html.push_str("<tbody>");
    for i in 0..50 {
        html.push_str(&format!("<tr><td>row {i}</td></tr>"));
    }
    html.push_str("</tbody></table></body></html>");
    let doc = render_document(&html, "table { border-spacing: 0; }", Margins::DEFAULT, 100);
    assert!(
        doc.pages.len() >= 2,
        "50-row thead/tfoot table must span ≥ 2 pages; got {}",
        doc.pages.len(),
    );
    let last_idx = doc.pages.len() - 1;
    let bottom_margin = Margins::DEFAULT.bottom;
    let page_h = PageSize::A4.height();
    let page_bottom = page_h - bottom_margin;
    for (page_idx, page) in doc.pages.iter().enumerate() {
        let gs: Vec<_> = page
            .fragments
            .iter()
            .filter_map(|f| match f {
                Fragment::Glyph(g) => Some(g),
                _ => None,
            })
            .collect();
        if gs.is_empty() {
            continue;
        }
        let max_y = gs.iter().map(|g| g.y).fold(f32::NEG_INFINITY, f32::max);
        if page_idx < last_idx {
            // Continuation page: the tfoot strip is anchored to the
            // page bottom. The bottom-most glyph (top of the F in
            // "FOOT") must sit close to `page_bottom - tfoot_height`.
            assert!(
                max_y >= page_bottom - 60.0 && max_y <= page_bottom,
                "page {page_idx}: tfoot replay should land in the bottom strip (y near {page_bottom}), got max_y={max_y}",
            );
        } else {
            // Final page: tfoot is inline below the last body row.
            // The bottom-most glyph should NOT sit in the page-bottom
            // strip — it sits wherever the body ended, which (because
            // the body shrinks before the final page) is well above
            // the bottom margin.
            assert!(
                max_y < page_bottom - 20.0,
                "final page {page_idx}: tfoot must render inline (not anchored to bottom). max_y={max_y}, page_bottom={page_bottom}",
            );
        }
    }
}

/// `tfoot_height` is reserved on continuation pages but NOT the final
/// page. We assert this via the body rows' post-offset y-positions:
/// the *last* body row on each continuation page ends `tfoot_height`
/// above the page bottom, while on the final page the last body row
/// can sit anywhere up to the page bottom (no reservation).
#[test]
fn tfoot_reservation_only_on_continuation_pages() {
    let mut html = String::from("<html><body><table>");
    html.push_str("<thead><tr><th>HDR</th></tr></thead>");
    html.push_str("<tfoot><tr><td>FOOT</td></tr></tfoot>");
    html.push_str("<tbody>");
    for i in 0..50 {
        html.push_str(&format!("<tr><td>row {i}</td></tr>"));
    }
    html.push_str("</tbody></table></body></html>");
    let doc = render_document(&html, "table { border-spacing: 0; }", Margins::DEFAULT, 100);
    assert!(
        doc.pages.len() >= 2,
        "fixture should span multiple pages; got {}",
        doc.pages.len(),
    );
    // On the first continuation page, the LAST body-row glyph
    // (i.e. the "row N" text closest to the bottom strip but still
    // above it) must sit at least ~10pt above the tfoot strip top.
    // We approximate "tfoot strip top" as the y of the topmost
    // bottom-anchored glyph (the "FOOT" replay).
    let bottom_margin = Margins::DEFAULT.bottom;
    let page_h = PageSize::A4.height();
    let page_bottom = page_h - bottom_margin;
    let page0_glyphs: Vec<_> = doc.pages[0]
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) => Some(g),
            _ => None,
        })
        .collect();
    assert!(!page0_glyphs.is_empty(), "page 0 should have glyphs");
    let max_y_page0 = page0_glyphs
        .iter()
        .map(|g| g.y)
        .fold(f32::NEG_INFINITY, f32::max);
    // The tfoot replay sits in the bottom strip — its top should
    // be reasonably close to the bottom margin (but never below it).
    assert!(
        max_y_page0 <= page_bottom + 0.5,
        "page 0 tfoot replay y ({max_y_page0}) must not paint below the bottom margin ({page_bottom})",
    );
    assert!(
        max_y_page0 > page_bottom - 50.0,
        "page 0 tfoot replay y ({max_y_page0}) must actually sit in the bottom strip (page_bottom={page_bottom})",
    );
}

/// A single-page table with a `<tfoot>` renders the footer inline —
/// no repetition, no bottom-strip anchoring. The tfoot's glyphs sit
/// directly after the last body row.
#[test]
fn tfoot_single_page_table_renders_inline_without_repetition() {
    let html = "<html><body><table>\
                  <thead><tr><th>HDR</th></tr></thead>\
                  <tfoot><tr><td>FOOT</td></tr></tfoot>\
                  <tbody>\
                    <tr><td>r1</td></tr>\
                    <tr><td>r2</td></tr>\
                    <tr><td>r3</td></tr>\
                  </tbody>\
                </table></body></html>";
    let doc = render_document(html, "table { border-spacing: 0; }", Margins::DEFAULT, 100);
    assert_eq!(
        doc.pages.len(),
        1,
        "small thead/tfoot table must fit on a single page; got {}",
        doc.pages.len(),
    );
    // Count "FOOT" appearances by looking for the leading 'F' glyph.
    // The bundled provider gives each glyph a stable codepoint, so we
    // can find the 'F' glyphs and count them.
    let foot_f_count = doc.pages[0]
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) => Some(g),
            _ => None,
        })
        .filter(|g| g.glyph.codepoint == Some('F' as u32))
        .count();
    assert_eq!(
        foot_f_count, 1,
        "single-page tfoot must NOT repeat: expected exactly one 'F' glyph (the FOOT row), got {foot_f_count}",
    );
}

/// On a CONTINUATION page (a page strictly before the final page) of
/// a multi-page thead+tfoot table, the FOOT replay sits at `y ≈
/// page_h − bottom_margin − tfoot_height`, matching the documented
/// "anchored to page bottom" invariant.
#[test]
fn tfoot_replay_anchored_to_page_bottom_strip() {
    // 120 rows force at least 3 pages so page 1 (index 1) is a
    // continuation page, not the final page.
    let mut html = String::from("<html><body><table>");
    html.push_str("<thead><tr><th>HDR</th></tr></thead>");
    html.push_str("<tfoot><tr><td>FOOT</td></tr></tfoot>");
    html.push_str("<tbody>");
    for i in 0..120 {
        html.push_str(&format!("<tr><td>row {i}</td></tr>"));
    }
    html.push_str("</tbody></table></body></html>");
    let doc = render_document(&html, "table { border-spacing: 0; }", Margins::DEFAULT, 100);
    assert!(
        doc.pages.len() >= 3,
        "fixture should span 3+ pages so page 1 is a continuation page; got {}",
        doc.pages.len(),
    );
    // Find the bottom-most glyph row on page 1 (the FOOT replay).
    let page1_glyphs: Vec<_> = doc.pages[1]
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) => Some(g),
            _ => None,
        })
        .collect();
    assert!(!page1_glyphs.is_empty(), "page 1 should have glyphs");
    let max_y = page1_glyphs
        .iter()
        .map(|g| g.y)
        .fold(f32::NEG_INFINITY, f32::max);
    let bottom_strip_glyphs: Vec<_> = page1_glyphs
        .iter()
        .filter(|g| (g.y - max_y).abs() < 0.5)
        .collect();
    // The FOOT row sits in the bottom strip — at least one glyph
    // (the 'F') belongs to it.
    let foot_f_present = bottom_strip_glyphs
        .iter()
        .any(|g| g.glyph.codepoint == Some('F' as u32));
    assert!(
        foot_f_present,
        "page 1's bottom-strip row should contain the 'F' of FOOT",
    );
    // The bottom-most glyph y must be no further than `tfoot_height`
    // (which is roughly one row, < 30pt) above the bottom margin —
    // a tight bound that fails if the replay anchors at the wrong y.
    let bottom_margin = Margins::DEFAULT.bottom;
    let page_h = PageSize::A4.height();
    let page_bottom = page_h - bottom_margin;
    assert!(
        max_y <= page_bottom + 0.5,
        "tfoot replay must not paint below the bottom margin (max_y={max_y}, page_bottom={page_bottom})",
    );
    assert!(
        max_y >= page_bottom - 40.0,
        "tfoot replay should sit in the bottom strip (max_y={max_y}, page_bottom={page_bottom})",
    );
}

/// Spanning cells still respect determinism: two byte-equal renders
/// of a colspan + rowspan table produce byte-equal page snapshots.
#[test]
fn spanning_table_is_deterministic() {
    let html = "<table>\
                  <tr><td colspan=\"2\">H</td><td rowspan=\"2\">R</td></tr>\
                  <tr><td>A</td><td>B</td></tr>\
                </table>";
    let css = "table { border-spacing: 0; }";
    let p1 = render(html, css, Margins::DEFAULT);
    let p2 = render(html, css, Margins::DEFAULT);
    assert_eq!(
        format_page(&p1),
        format_page(&p2),
        "byte-equal input must yield byte-equal spanning-table page",
    );
}

// ---------------------------------------------------------------------------
// Issue 53 — `<a href>` link fragment emission + id-position map.
// ---------------------------------------------------------------------------

/// End-to-end render including the link-target plumbing — drives the
/// box-tree builder, threads its `link_targets` / `element_ids` maps
/// through the page-flow loop, and returns the resulting document.
fn render_doc_with_links(html: &str, css: &str) -> super::Document {
    use crate::assemble::layout_document_with_links;
    use otisk_box_tree::build_with_resolver;
    struct NoResolver;
    impl otisk_asset::AssetResolver for NoResolver {
        fn fetch(&self, _url: &str) -> Result<Vec<u8>, otisk_asset::FetchError> {
            Err(otisk_asset::FetchError::NotPermitted)
        }
    }
    let doc = parse_html(html);
    let author = parse_stylesheet(css);
    let matched = cascade_with_ua(&doc, &author);
    let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
    let result = build_with_resolver(&doc, &styles, &NoResolver);
    let provider = BundledFontProvider::new();
    layout_document_with_links(
        &result.arena,
        PageSize::A4,
        Margins::DEFAULT,
        &provider,
        crate::assemble::DEFAULT_MAX_PAGES,
        &result.link_targets,
        &result.element_ids,
        &result.heading_outline,
        &result.footnotes,
        &result.endnotes,
        &result.floats,
        &author.page_rules,
        author.endnotes_at_rule.as_ref(),
        false,
        false,
        false,
    )
}

/// An external `<a href>` lands one [`Fragment::Link`] on the page
/// whose target is the verbatim external URI.
#[test]
fn issue_53_external_anchor_emits_link_fragment() {
    use crate::fragment::LinkTarget;
    let doc = render_doc_with_links(
        "<p>visit <a href=\"https://example.com/\">Example</a> today</p>",
        "",
    );
    let page = doc.pages.first().expect("at least one page");
    let links: Vec<&crate::fragment::LinkFragment> = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Link(lk) => Some(lk),
            _ => None,
        })
        .collect();
    assert_eq!(links.len(), 1, "expected one link fragment, got {links:?}");
    match &links[0].target {
        LinkTarget::External(uri) => assert_eq!(uri, "https://example.com/"),
        other => panic!("expected External target, got {other:?}"),
    }
    assert!(links[0].w > 0.0, "link rect must have positive width");
    assert!(links[0].h > 0.0, "link rect must have positive height");
}

/// An internal `<a href="#id">` lands one [`Fragment::Link`] whose
/// target is `LinkTarget::Internal(id)`, and the target element's
/// resolved position is recorded in `Document::element_positions`.
#[test]
fn issue_53_internal_anchor_emits_link_fragment_and_id_position() {
    use crate::fragment::LinkTarget;
    let doc = render_doc_with_links(
        "<p>jump <a href=\"#chapter-two\">there</a></p>\
         <h2 id=\"chapter-two\">Chapter Two</h2>",
        "",
    );
    // Internal target captured.
    let link = doc
        .pages
        .iter()
        .flat_map(|p| p.fragments.iter())
        .find_map(|f| match f {
            Fragment::Link(lk) => Some(lk),
            _ => None,
        })
        .expect("expected at least one link fragment");
    match &link.target {
        LinkTarget::Internal(id) => assert_eq!(id, "chapter-two"),
        other => panic!("expected Internal target, got {other:?}"),
    }
    // The target element's resolved page-flow position is recorded.
    let pos = doc
        .element_positions
        .get("chapter-two")
        .expect("`#chapter-two` must be in element_positions");
    assert!(pos.x >= 0.0 && pos.y >= 0.0, "got pos = {pos:?}");
    // Realistic ranges: x is within the page width, y within the
    // page height.
    assert!(pos.x < PageSize::A4.width());
    assert!(pos.y < PageSize::A4.height());
}

/// Documents without any `<a href>` element produce zero
/// [`Fragment::Link`]s — the byte-identical pre-Issue-53 path the
/// WASM-parity baseline keys off.
#[test]
fn issue_53_no_anchor_produces_no_link_fragments() {
    let doc = render_doc_with_links("<p>Plain text without links.</p>", "");
    let total_links: usize = doc
        .pages
        .iter()
        .map(|p| {
            p.fragments
                .iter()
                .filter(|f| matches!(f, Fragment::Link(_)))
                .count()
        })
        .sum();
    assert_eq!(total_links, 0);
    assert!(doc.element_positions.is_empty());
}

/// Two consecutive `<a href>` elements on the same line produce two
/// separate link fragments — one per anchor span.
#[test]
fn issue_53_two_anchors_produce_two_link_fragments() {
    let doc = render_doc_with_links(
        "<p><a href=\"https://a.test/\">A</a> and <a href=\"https://b.test/\">B</a>.</p>",
        "",
    );
    let links: Vec<&crate::fragment::LinkFragment> = doc
        .pages
        .iter()
        .flat_map(|p| p.fragments.iter())
        .filter_map(|f| match f {
            Fragment::Link(lk) => Some(lk),
            _ => None,
        })
        .collect();
    assert_eq!(links.len(), 2, "expected two link fragments, got {links:?}");
    // Each rect must have a distinct x or width — the two anchors
    // don't overlap.
    assert!(links[0].x != links[1].x || links[0].w != links[1].w);
}

/// Determinism: two renders of the same input produce byte-equal
/// `format_page` output for the link fragments too.
#[test]
fn issue_53_link_emission_is_deterministic() {
    let html = "<p>see <a href=\"https://example.com/\">link</a></p>";
    let d1 = render_doc_with_links(html, "");
    let d2 = render_doc_with_links(html, "");
    let p1 = format_page(&d1.pages[0]);
    let p2 = format_page(&d2.pages[0]);
    assert_eq!(p1, p2);
    assert!(p1.contains("Link x="), "format_page must include Link rows");
    assert!(p1.contains("uri=https://example.com/"));
}

// ---------------------------------------------------------------------------
// Issue 54 — outline / bookmark resolution at the page-flow loop level.
// ---------------------------------------------------------------------------

/// Three `<h1>` headings forced onto separate pages via
/// `break-before: page` produce one [`OutlineEntry`] each with the
/// correct resolved `page_idx` (0-based) and a positive
/// `(x, y)`.
#[test]
fn issue_54_outline_resolves_one_entry_per_heading_with_page_indexes() {
    let doc = render_doc_with_links(
        "<h1>One</h1><h1 class=\"brk\">Two</h1><h1 class=\"brk\">Three</h1>",
        ".brk { break-before: page; }",
    );
    assert_eq!(
        doc.outline.len(),
        3,
        "expected 3 outline entries, got {:?}",
        doc.outline,
    );
    assert_eq!(doc.outline[0].title, "One");
    assert_eq!(doc.outline[0].page_idx, 0);
    assert_eq!(doc.outline[1].title, "Two");
    assert_eq!(doc.outline[1].page_idx, 1);
    assert_eq!(doc.outline[2].title, "Three");
    assert_eq!(doc.outline[2].page_idx, 2);
    for e in &doc.outline {
        assert!(e.x > 0.0, "expected positive x, got {}", e.x);
        assert!(e.y > 0.0, "expected positive y, got {}", e.y);
    }
}

/// A heading marked with `class="no-bookmark"` is omitted from the
/// resolved outline list — the opt-out documented on
/// [`HeadingEntry`] propagates all the way through layout.
#[test]
fn issue_54_no_bookmark_heading_does_not_resolve_an_outline_entry() {
    let doc = render_doc_with_links("<h1>Visible</h1><h1 class=\"no-bookmark\">Skipped</h1>", "");
    let titles: Vec<&str> = doc.outline.iter().map(|e| e.title.as_str()).collect();
    assert_eq!(titles, vec!["Visible"], "got {titles:?}");
}

/// A document without any heading element leaves
/// [`Document::outline`] empty — the byte-identical pre-Issue-54
/// path the WASM-parity baseline keys off.
#[test]
fn issue_54_no_heading_yields_empty_document_outline() {
    let doc = render_doc_with_links("<p>plain</p>", "");
    assert!(
        doc.outline.is_empty(),
        "expected empty Document::outline; got {:?}",
        doc.outline,
    );
}

/// Determinism: two renders of the same heading-bearing input
/// produce equal [`Document::outline`] vectors.
#[test]
fn issue_54_outline_is_deterministic_across_renders() {
    let html = "<h1>A</h1><h2>A.1</h2><h2>A.2</h2><h1>B</h1>";
    let d1 = render_doc_with_links(html, "");
    let d2 = render_doc_with_links(html, "");
    assert_eq!(d1.outline, d2.outline);
}

// ---------------------------------------------------------------------------
// Issue 89 — collapsed-edge styling at the page-emit boundary.
//
// Verify the assemble pass dispatches `Solid` collapsed edges through
// `Fragment::Rect` (byte-identical to Issue 61's baseline) and dashed /
// dotted / double through `Fragment::Border` so the PDF emitter applies
// the right dash pattern + line-cap stack. Rounded outer corners on a
// solid wrapper border emit a single `Fragment::Border` with positive
// radii.
// ---------------------------------------------------------------------------

/// Helper: count `Fragment::Border` whose top edge is non-default-zero
/// width and whose `style` matches the predicate.
fn count_border_fragments_with_style(
    page: &super::Page,
    pred: impl Fn(otisk_style::computed::style::BorderStyle) -> bool,
) -> usize {
    page.fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Border(b) => Some(b),
            _ => None,
        })
        .filter(|b| {
            // Inspect each side — collapsed-edge Borders set one side
            // visible and zero out the other three.
            for side in [&b.edges.top, &b.edges.right, &b.edges.bottom, &b.edges.left] {
                if side.width > 0.0 && pred(side.style) {
                    return true;
                }
            }
            false
        })
        .count()
}

#[test]
fn issue_89_collapse_dashed_emits_border_fragments_with_dashed_style() {
    // `border-collapse: collapse` + `border: 2pt dashed black` on every
    // cell → the page-emit pass dispatches the merged edge as
    // `Fragment::Border` with the `Dashed` style preserved on the
    // single visible side. (Solid would dispatch through
    // `Fragment::Rect`, leaving zero `Fragment::Border` from collapsed
    // edges — that's the Issue 61 byte-identical path.)
    let css = "table { border-collapse: collapse; } \
               td { border: 2pt dashed rgb(0,0,0); padding: 4pt; }";
    let page = render(
        "<table><tr><td>A</td><td>B</td></tr><tr><td>C</td><td>D</td></tr></table>",
        css,
        Margins::DEFAULT,
    );
    let n = count_border_fragments_with_style(&page, |s| {
        matches!(s, otisk_style::computed::style::BorderStyle::Dashed)
    });
    assert!(
        n >= 4,
        "expected ≥ 4 dashed collapsed-edge Border fragments, got {n}"
    );
}

#[test]
fn issue_89_collapse_dotted_emits_border_fragments_with_dotted_style() {
    let css = "table { border-collapse: collapse; } \
               td { border: 2pt dotted rgb(0,0,0); padding: 4pt; }";
    let page = render(
        "<table><tr><td>A</td><td>B</td></tr><tr><td>C</td><td>D</td></tr></table>",
        css,
        Margins::DEFAULT,
    );
    let n = count_border_fragments_with_style(&page, |s| {
        matches!(s, otisk_style::computed::style::BorderStyle::Dotted)
    });
    assert!(
        n >= 4,
        "expected ≥ 4 dotted collapsed-edge Border fragments, got {n}"
    );
}

#[test]
fn issue_89_collapse_double_emits_border_fragments_with_double_style() {
    let css = "table { border-collapse: collapse; } \
               td { border: 3pt double rgb(0,0,0); padding: 4pt; }";
    let page = render(
        "<table><tr><td>A</td><td>B</td></tr><tr><td>C</td><td>D</td></tr></table>",
        css,
        Margins::DEFAULT,
    );
    let n = count_border_fragments_with_style(&page, |s| {
        matches!(s, otisk_style::computed::style::BorderStyle::Double)
    });
    assert!(
        n >= 4,
        "expected ≥ 4 double collapsed-edge Border fragments, got {n}"
    );
}

#[test]
fn issue_89_collapse_solid_still_emits_rect_fragments_byte_compatible() {
    // Sanity: solid collapsed edges keep using `Fragment::Rect` so the
    // Issue 61 visual-regression baseline does not move. We assert
    // there is at LEAST one `Fragment::Rect` whose dimensions look
    // like a collapsed-edge strip (one axis ≪ the other), and there
    // are NO dashed/dotted/double Border fragments from the table.
    let css = "table { border-collapse: collapse; } \
               td { border: 1pt solid rgb(80,80,80); padding: 4pt; }";
    let page = render(
        "<table><tr><td>A</td><td>B</td></tr><tr><td>C</td><td>D</td></tr></table>",
        css,
        Margins::DEFAULT,
    );
    let dashed = count_border_fragments_with_style(&page, |s| {
        matches!(
            s,
            otisk_style::computed::style::BorderStyle::Dashed
                | otisk_style::computed::style::BorderStyle::Dotted
                | otisk_style::computed::style::BorderStyle::Double
        )
    });
    assert_eq!(
        dashed, 0,
        "solid collapsed edges must not promote to Fragment::Border"
    );
    // At least one Rect fragment whose dimensions look like a thin
    // strip (collapsed-edge geometry: width or height ≈ 1pt).
    let thin = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Rect(r) => Some(r),
            _ => None,
        })
        .any(|r| (r.w - 1.0).abs() < 0.5 || (r.h - 1.0).abs() < 0.5);
    assert!(
        thin,
        "expected ≥ 1 thin Rect fragment for collapsed solid edge"
    );
}

#[test]
fn issue_89_collapse_with_border_radius_emits_rounded_outer_border() {
    // Wrapper has `border-radius: 8pt` AND `border-collapse: collapse;
    // border: 2pt solid black`. The four outer collapsed-edge slots
    // collapse into a single `Fragment::Border` whose `radii` carry
    // positive values; the per-edge straight strip emission is
    // suppressed on those outer slots.
    let css = "table { border-collapse: collapse; \
                       border: 2pt solid rgb(0,0,0); \
                       border-radius: 8pt; } \
               td { padding: 4pt; }";
    let page = render(
        "<table><tr><td>A</td><td>B</td></tr><tr><td>C</td><td>D</td></tr></table>",
        css,
        Margins::DEFAULT,
    );
    let rounded = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Border(b) => Some(b),
            _ => None,
        })
        .find(|b| b.radii.any_rounded());
    let b = rounded.expect("expected a rounded Border fragment for the collapsed outer rect");
    // All four sides carry the same width/style/colour (uniform outer
    // border per `outer_edges_uniform_solid`).
    assert!(b.edges.top.width > 1.0);
    assert!(matches!(
        b.edges.top.style,
        otisk_style::computed::style::BorderStyle::Solid
    ));
    assert!(b.radii.top_left.rx > 0.0);
    assert!(b.radii.bottom_right.ry > 0.0);
    // Width / height span the table's outer rect — > zero.
    assert!(
        b.w > 10.0,
        "outer rect width must be the table's width, got {}",
        b.w
    );
    assert!(
        b.h > 10.0,
        "outer rect height must be the table's height, got {}",
        b.h
    );
}

// ---------------------------------------------------------------------------
// Issue 135 — endnote follow-ups (DEVIATIONS 109.B / 109.C / 109.D).
// ---------------------------------------------------------------------------

/// Issue 135 (closes 109.B) — opportunistic packing. A short body
/// paragraph followed by a single short `flow-into: endnotes` aside
/// fits below the body's last line on the first body page; the
/// assembler MUST NOT open a second page for the endnotes section.
#[test]
fn issue_135_endnote_opportunistic_packing_fits_on_same_page() {
    let html = r#"<p>Short body line.</p>
                  <aside class="en">Short endnote body.</aside>"#;
    let css = ".en { flow-into: endnotes; } \
               @endnotes { border-top: 0.5pt solid black; padding-top: 4pt; }";
    let doc = render_doc_with_links(html, css);
    assert_eq!(
        doc.pages.len(),
        1,
        "short endnote list must pack onto the body page; got {} pages",
        doc.pages.len(),
    );
    // The page must carry both the body line AND the endnote marker
    // glyph (`1. `) — drive the assertion off the rasterised
    // fragments rather than counts so the test fails loudly on a
    // missing endnote rather than passing on a body-only page.
    let glyphs: Vec<char> = doc.pages[0]
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) => g.glyph.codepoint.and_then(char::from_u32),
            _ => None,
        })
        .collect();
    let text: String = glyphs.iter().collect();
    // Issue 331 — inter-word gaps now carry a synthesized zero-ink
    // space glyph with `codepoint = Some(0x20)`, so the reconstructed
    // text contains real spaces between words.
    assert!(
        text.contains("Short body"),
        "packed page must still carry the body content; got {text:?}",
    );
    assert!(
        text.contains("Short endnote"),
        "packed page must carry the endnote body; got {text:?}",
    );
}

/// Issue 295 — when the endnotes section packs onto the body page, its
/// `@endnotes` border-top rule MUST sit *below* the last body line's box
/// bottom (not strike through it).
///
/// A glyph fragment's `y` is the *line box top* (`LineFragment::y_top`),
/// not its baseline — the PDF emit pass derives the baseline as `y +
/// ascent`. The line box therefore extends a full `line-height` below
/// `g.y`. `page_used_bottom_y` previously added only `0.25 × font_size`
/// to `g.y`, which lands *inside* the line box (line-height ≥ font-size),
/// so the endnotes area top (rule + padding + margin) packed inside the
/// last body line and the border-top struck through it. The fix adds
/// `1.5 × font_size` (clearing line-height up to 1.5), so the rule sits
/// below the whole line box.
#[test]
fn issue_295_packed_endnotes_rule_sits_below_last_body_line() {
    // A single short body paragraph (with a non-trivial line-height)
    // followed by a single short endnote packs onto page 1.
    let html = r#"<p>The entire life of the project.</p>
                  <aside class="en">Short endnote body.</aside>"#;
    let line_height_factor = 1.45_f32;
    let css = ".en { flow-into: endnotes; } \
               p { line-height: 1.45; } \
               @endnotes { border-top: 0.75pt solid black; padding-top: 8pt; margin-top: 12pt; }";
    let doc = render_doc_with_links(html, css);
    assert_eq!(
        doc.pages.len(),
        1,
        "short endnote must pack onto the body page; got {} pages",
        doc.pages.len(),
    );

    // The endnotes border-top rule is a thin `Fragment::Rect` whose
    // height equals the configured border-top width (0.75pt). It is the
    // top-most such rule on the page; everything above it is the body.
    let rule_y = doc.pages[0]
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Rect(r) if (r.h - 0.75).abs() < 0.05 => Some(r.y),
            _ => None,
        })
        .fold(f32::INFINITY, f32::min);
    assert!(
        rule_y.is_finite(),
        "expected an `@endnotes` border-top rule rect on the packed page",
    );

    // The body paragraph's glyphs sit above the rule (the endnotes
    // content sits below it). `g.y` is the line box top; the body line
    // box bottom is `y_top + line_height`. The rule must clear that.
    let body_glyphs: Vec<&crate::fragment::PlacedGlyph> = doc.pages[0]
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) if g.y < rule_y => Some(g),
            _ => None,
        })
        .collect();
    assert!(
        !body_glyphs.is_empty(),
        "expected body glyphs above the endnotes rule on the packed page",
    );
    // The last body line's box top is the max `y_top` among body glyphs
    // (top-origin coords — larger y is lower on the page).
    let last_line_top = body_glyphs
        .iter()
        .map(|g| g.y)
        .fold(f32::NEG_INFINITY, f32::max);
    let last_line_font = body_glyphs
        .iter()
        .filter(|g| (g.y - last_line_top).abs() < 0.5)
        .map(|g| g.glyph.font_size_pt)
        .fold(0.0_f32, f32::max);
    let last_line_box_bottom = last_line_top + last_line_font * line_height_factor;
    // The acceptance criterion: rule top-y must be at/below the last body
    // line's box bottom (no strike-through).
    assert!(
        rule_y >= last_line_box_bottom,
        "endnotes border-top rule (y={rule_y}) must sit below the last \
         body line's box bottom (y={last_line_box_bottom}); \
         line_top={last_line_top}, font={last_line_font}, lh={line_height_factor}",
    );
}

/// Issue 135 (closes 109.B) — opportunistic packing's negative
/// case. A long endnote list whose cumulative body height exceeds
/// the remaining whitespace below the body's last line MUST open a
/// fresh continuation page rather than overflow the body content.
#[test]
fn issue_135_endnote_packing_overflows_to_new_page() {
    // Pad the body with many paragraphs so the trailing whitespace on
    // page 1 is small, then stack ~30 endnote asides — the cumulative
    // body height of the endnotes far exceeds the leftover bottom
    // strip, forcing the assembler to open a fresh continuation page.
    let mut html = String::new();
    for _ in 0..40 {
        html.push_str("<p>Body paragraph filling the page with content.</p>");
    }
    for i in 0..30 {
        html.push_str(&format!(
            "<aside class=\"en\">Endnote body {i} carrying a sentence \
             worth of text to bloat the endnotes section past its \
             leftover page-bottom strip.</aside>"
        ));
    }
    let css = ".en { flow-into: endnotes; }";
    let doc = render_doc_with_links(&html, css);
    assert!(
        doc.pages.len() >= 2,
        "long endnote list must overflow into a continuation page; \
         got {} page(s)",
        doc.pages.len(),
    );
}

/// Issue 135 (closes 109.C) — the synthetic `::endnote-call` glyph
/// reaches the rasterised page as one or more `PlacedGlyph` instances
/// at the body line's y. A multi-endnote document produces a glyph
/// for each call (one per `flow-into: endnotes` source position) —
/// verified by counting how many '1' / '2' decimal glyphs the page
/// carries at the body region (not the endnotes-section marker, which
/// also paints decimal glyphs but at a different y — we
/// disambiguate by the call glyph's reduced font size).
#[test]
fn issue_135_endnote_call_emits_superscript_at_source() {
    let html = r#"<p>Body<aside class="en">First.</aside> then more text<aside class="en">Second.</aside>.</p>"#;
    let css = ".en { flow-into: endnotes; }";
    let doc = render_doc_with_links(html, css);
    // The body's font-size is the UA default (16px ≈ 12pt). The call
    // glyph shrinks to 0.83× of that, so a font_size_pt below the
    // body's font is the call-glyph signature.
    let body_font_pt = 16.0;
    let call_glyphs: Vec<&crate::fragment::PlacedGlyph> = doc
        .pages
        .iter()
        .flat_map(|p| p.fragments.iter())
        .filter_map(|f| match f {
            Fragment::Glyph(g) => Some(g),
            _ => None,
        })
        .filter(|g| g.glyph.font_size_pt < body_font_pt - 0.5)
        .collect();
    assert!(
        call_glyphs.len() >= 2,
        "two `flow-into: endnotes` sources must each emit a call \
         glyph at a reduced font size; got {} reduced-size glyph(s)",
        call_glyphs.len(),
    );
}

/// Issue 135 (closes 109.D) — `@endnotes { range: section }` emits one
/// endnote block per `<section>`. Two sections each carry one
/// endnote → two endnote blocks. The assembler paints a separator
/// rule per block; counting the rule rectangles at the configured
/// border-top width pins the block count.
#[test]
fn issue_135_endnotes_range_section_emits_per_section_blocks() {
    let html = r#"<section><p>A<aside class="en">Note A.</aside>.</p></section>
                  <section><p>B<aside class="en">Note B.</aside>.</p></section>"#;
    let css = ".en { flow-into: endnotes; } \
               @endnotes { border-top: 1pt solid black; range: section; }";
    let doc = render_doc_with_links(html, css);
    // Look for thin black 1pt-high horizontal rectangles spanning the
    // full content width — these are the per-block separator rules.
    let mut rule_count = 0usize;
    for p in &doc.pages {
        for f in &p.fragments {
            if let Fragment::Rect(r) = f {
                // The rule is 1pt thick, full content width, with no
                // spot / overprint, and the configured black fill.
                if (r.h - 1.0).abs() < 0.05 && r.w > 200.0 {
                    rule_count += 1;
                }
            }
        }
    }
    assert!(
        rule_count >= 2,
        "two <section> groups must each paint a separator rule; got \
         {rule_count}",
    );
    // Both endnote bodies must appear in the rasterised output.
    let text: String = doc
        .pages
        .iter()
        .flat_map(|p| p.fragments.iter())
        .filter_map(|f| match f {
            Fragment::Glyph(g) => g.glyph.codepoint.and_then(char::from_u32),
            _ => None,
        })
        .collect();
    // Issue 331 — inter-word gaps now carry a synthesized zero-ink
    // space glyph with `codepoint = Some(0x20)`, so the reconstructed
    // text contains real spaces between words.
    assert!(
        text.contains("Note A") && text.contains("Note B"),
        "both per-section endnotes must reach the page; got {text:?}",
    );
}

// ---------------------------------------------------------------------------
// Issue 229 — `clip-path` page-assembler integration.
// ---------------------------------------------------------------------------

/// A `<div>` declaring `clip-path: polygon(0 0, 100% 0, 50% 100%)`
/// produces a matching `Fragment::ClipBeginPolygon` / `ClipPathEnd`
/// envelope in the page's fragment stream. The three vertices land in
/// absolute page-relative coordinates (translated by the box's top-
/// left).
#[test]
fn issue_229_clip_path_polygon_emits_envelope() {
    let doc = render_doc_with_links(
        "<body><div id=clip>x</div></body>",
        "#clip { width: 100pt; height: 50pt; \
                  clip-path: polygon(0 0, 100% 0, 50% 100%); }",
    );
    let page = doc.pages.first().expect("at least one page");
    let begin_idx = page
        .fragments
        .iter()
        .position(|f| matches!(f, crate::Fragment::ClipBeginPolygon { .. }))
        .expect("ClipBeginPolygon must be emitted for polygon clip");
    let end_idx = page
        .fragments
        .iter()
        .position(|f| matches!(f, crate::Fragment::ClipPathEnd))
        .expect("ClipPathEnd must close the envelope");
    assert!(
        end_idx > begin_idx,
        "ClipPathEnd must follow ClipBeginPolygon"
    );
    let crate::Fragment::ClipBeginPolygon { points, .. } = &page.fragments[begin_idx] else {
        unreachable!()
    };
    assert_eq!(points.len(), 3, "three-vertex triangle");
    // The triangle's second vertex is at the box's right edge — its x
    // must equal the first vertex's x + 100pt (the declared width).
    let dx = points[1].0 - points[0].0;
    assert!(
        (dx - 100.0).abs() < 0.5,
        "vertex 1 must sit 100pt to the right of vertex 0; got dx={dx}",
    );
}

/// `clip-path: inset(10pt 20pt 30pt 40pt)` emits a
/// `Fragment::ClipBeginInset` with the inset-shrunk rect anchored to
/// the box's top-left after the side insets are applied.
#[test]
fn issue_229_clip_path_inset_emits_envelope() {
    let doc = render_doc_with_links(
        "<body><div id=clip>x</div></body>",
        "#clip { width: 100pt; height: 100pt; \
                  clip-path: inset(10pt 20pt 30pt 40pt); }",
    );
    let page = doc.pages.first().expect("at least one page");
    let begin_idx = page
        .fragments
        .iter()
        .position(|f| matches!(f, crate::Fragment::ClipBeginInset { .. }))
        .expect("ClipBeginInset must be emitted for inset clip");
    let crate::Fragment::ClipBeginInset { w, h, .. } = &page.fragments[begin_idx] else {
        unreachable!()
    };
    // Inset shrinks horizontally by left + right = 60pt, vertically by
    // top + bottom = 40pt.
    assert!(
        (*w - 40.0).abs() < 0.5,
        "inset width must be 100 - (20 + 40) = 40pt; got {w}",
    );
    assert!(
        (*h - 60.0).abs() < 0.5,
        "inset height must be 100 - (10 + 30) = 60pt; got {h}",
    );
}

// ---------------------------------------------------------------------------
// Issue 271 — CSS 2.1 §9.9 paint order: positioned siblings paint AFTER
// non-positioned siblings within the same stacking context.
// ---------------------------------------------------------------------------

/// Collect every [`Fragment::Rect`] on the page paired with its index
/// in [`super::Page::fragments`] — used by the Issue 271 paint-order
/// tests to assert relative ordering of background rects.
fn rect_fragments_with_index(page: &super::Page) -> Vec<(usize, &super::fragment::RectFragment)> {
    page.fragments
        .iter()
        .enumerate()
        .filter_map(|(i, f)| match f {
            Fragment::Rect(r) => Some((i, r)),
            _ => None,
        })
        .collect()
}

/// Look up the first rect whose fill colour matches `(r, g, b)` and
/// return its index in the page's fragment list. Panics with a helpful
/// message if no such rect exists.
fn find_rect_index_by_fill(page: &super::Page, r: u8, g: u8, b: u8) -> usize {
    rect_fragments_with_index(page)
        .iter()
        .find_map(|(i, rect)| {
            let c = rect.fill.as_ref()?.to_rgb_fallback();
            if (c.r, c.g, c.b) == (r, g, b) {
                Some(*i)
            } else {
                None
            }
        })
        .unwrap_or_else(|| {
            let dump: Vec<_> = rect_fragments_with_index(page)
                .iter()
                .map(|(i, rect)| {
                    let c = rect
                        .fill
                        .as_ref()
                        .map(|c| c.to_rgb_fallback())
                        .map(|c| (c.r, c.g, c.b));
                    (*i, c)
                })
                .collect();
            panic!("no Fragment::Rect with fill ({r}, {g}, {b}) on page; rects = {dump:?}")
        })
}

/// CSS 2.1 §9.9 "Layered presentation" — step 5 (positioned descendants)
/// paints AFTER step 3 (non-positioned block descendants). DOM order is
/// `.block` (absolute, red) BEFORE `.photo` (static, green); paint order
/// must be reversed so the absolute strip lands ON TOP of the photo.
///
/// This is the catalogue page-4 repro from Issue 271 reduced to its
/// minimum 12-line shape. Pre-fix the engine walked children in pure
/// DOM order and the photo overpainted the strip.
#[test]
fn positioned_sibling_paints_above_in_flow_sibling() {
    let html = "<div class=\"page\">\
        <div class=\"block\"></div>\
        <div class=\"photo\"></div>\
        </div>";
    let css = "
        .page  { position: relative; width: 4in; height: 3in;
                 background: rgb(204, 204, 204); }
        .block { position: absolute; left: 0; top: 0;
                 width: 0.5in; height: 3in;
                 background: rgb(255, 0, 0); }
        .photo { width: 100%; height: 1.5in;
                 background: rgb(0, 170, 0); }
    ";
    let page = render(html, css, Margins::DEFAULT);

    let red_idx = find_rect_index_by_fill(&page, 255, 0, 0);
    let green_idx = find_rect_index_by_fill(&page, 0, 170, 0);

    // The absolute red strip is DOM-ordered BEFORE the in-flow green
    // photo. §9.9 step 5 demands it paint AFTER (= later index in the
    // fragment list, which is the painter's algorithm "on top").
    assert!(
        red_idx > green_idx,
        "positioned (red, idx={red_idx}) must paint AFTER in-flow \
         sibling (green, idx={green_idx}) per CSS 2.1 §9.9"
    );
}

/// Two `position: absolute` siblings overlap. CSS 2.1 §9.9 step 5
/// resolves ties in DOM order — the later-in-DOM positioned element
/// paints on top.
#[test]
fn multiple_positioned_siblings_paint_in_dom_order() {
    let html = "<div class=\"page\">\
        <div class=\"a\"></div>\
        <div class=\"b\"></div>\
        </div>";
    let css = "
        .page { position: relative; width: 4in; height: 3in; }
        .a    { position: absolute; left: 0;     top: 0;
                width: 2in; height: 2in;
                background: rgb(255, 0, 0); }
        .b    { position: absolute; left: 0.5in; top: 0.5in;
                width: 2in; height: 2in;
                background: rgb(0, 0, 255); }
    ";
    let page = render(html, css, Margins::DEFAULT);

    let a_idx = find_rect_index_by_fill(&page, 255, 0, 0);
    let b_idx = find_rect_index_by_fill(&page, 0, 0, 255);

    // Same step-5 bucket, tie broken by DOM order: `.b` (later in DOM)
    // paints on top of `.a`.
    assert!(
        b_idx > a_idx,
        "later-DOM positioned sibling (.b, idx={b_idx}) must paint \
         AFTER earlier-DOM positioned sibling (.a, idx={a_idx}) per \
         CSS 2.1 §9.9 step 5"
    );
}

/// Issue 369, probe 2b — CSS 2.1 §9.9 step 2 (`z-index < 0`) vs step 3
/// (in-flow content): a negative-`z-index` positioned sibling paints
/// BELOW the in-flow non-positioned content of its stacking context, but
/// still ABOVE that context's own background.
///
/// Before Issue 369 the §9.9 partition treated every non-static child as
/// "positioned" and emitted it AFTER the in-flow content (step 5), so a
/// `z-index: -1` absolute paradoxically painted ON TOP of the in-flow
/// photo — the audit's probe 2 regression. With the keyed z-sort in
/// `collect_all_in_doc_order`, negative-z children now emit in step 2 —
/// before the in-flow pass. (The previous pin asserted the wrong
/// `red_idx > green_idx`; it is replaced below.)
#[test]
fn negative_z_index_positioned_sibling_paints_below_in_flow_content() {
    let html = "<div class=\"page\">\
        <div class=\"behind\"></div>\
        <div class=\"photo\"></div>\
        </div>";
    let css = "
        .page   { position: relative; width: 4in; height: 3in;
                  background: rgb(204, 204, 204); }
        .behind { position: absolute; left: 0; top: 0;
                  width: 4in; height: 3in;
                  z-index: -1;
                  background: rgb(255, 0, 0); }
        .photo  { width: 100%; height: 1.5in;
                  background: rgb(0, 170, 0); }
    ";
    let page = render(html, css, Margins::DEFAULT);

    let bg_idx = find_rect_index_by_fill(&page, 204, 204, 204);
    let red_idx = find_rect_index_by_fill(&page, 255, 0, 0);
    let green_idx = find_rect_index_by_fill(&page, 0, 170, 0);

    // §9.9 step 2: the negative-z box paints AFTER the context background
    // (step 1) but BEFORE the in-flow content (step 3).
    assert!(
        bg_idx < red_idx,
        "context background (idx={bg_idx}) must paint before the \
         negative-z box (idx={red_idx}) — §9.9 step 1 before step 2"
    );
    assert!(
        red_idx < green_idx,
        "negative-z positioned sibling (red, idx={red_idx}) must paint \
         BELOW the in-flow content (green, idx={green_idx}) — §9.9 step 2 \
         before step 3"
    );
}

/// Issue 369, probe 2a — a higher `z-index` paints on top of a lower one
/// REGARDLESS of DOM order. `.high` (z:5) appears BEFORE `.low` (z:1) in
/// the DOM; per CSS 2.1 §9.9 step 8 the positive-z bucket sorts ascending,
/// so `.low` paints first and `.high` lands on top despite its earlier DOM
/// position. Before Issue 369 the two painted in DOM order (z ignored).
#[test]
fn issue369_higher_z_index_paints_above_lower_regardless_of_dom_order() {
    let html = "<div class=\"page\">\
        <div class=\"high\"></div>\
        <div class=\"low\"></div>\
        </div>";
    let css = "
        .page { position: relative; width: 4in; height: 3in; }
        .high { position: absolute; left: 0; top: 0;
                width: 2in; height: 2in; z-index: 5;
                background: rgb(255, 0, 0); }
        .low  { position: absolute; left: 0.5in; top: 0.5in;
                width: 2in; height: 2in; z-index: 1;
                background: rgb(0, 0, 255); }
    ";
    let page = render(html, css, Margins::DEFAULT);

    let high_idx = find_rect_index_by_fill(&page, 255, 0, 0);
    let low_idx = find_rect_index_by_fill(&page, 0, 0, 255);

    // z:5 (.high) must paint AFTER z:1 (.low) — later index = on top — even
    // though `.high` is earlier in the DOM.
    assert!(
        high_idx > low_idx,
        "z:5 (.high, idx={high_idx}) must paint above z:1 (.low, \
         idx={low_idx}) regardless of DOM order (§9.9 step 8)"
    );
}

/// Issue 369, stability — two positioned siblings at EQUAL `z-index`
/// resolve their tie in DOM order (CSS 2.1 App E.2 stable order). `.first`
/// and `.second` both have z:3; `.second` is later in the DOM and so must
/// paint on top.
#[test]
fn issue369_equal_z_index_resolves_ties_in_dom_order() {
    let html = "<div class=\"page\">\
        <div class=\"first\"></div>\
        <div class=\"second\"></div>\
        </div>";
    let css = "
        .page   { position: relative; width: 4in; height: 3in; }
        .first  { position: absolute; left: 0; top: 0;
                  width: 2in; height: 2in; z-index: 3;
                  background: rgb(255, 0, 0); }
        .second { position: absolute; left: 0.5in; top: 0.5in;
                  width: 2in; height: 2in; z-index: 3;
                  background: rgb(0, 0, 255); }
    ";
    let page = render(html, css, Margins::DEFAULT);

    let first_idx = find_rect_index_by_fill(&page, 255, 0, 0);
    let second_idx = find_rect_index_by_fill(&page, 0, 0, 255);

    assert!(
        second_idx > first_idx,
        "at equal z (3), the later-DOM sibling (.second, idx={second_idx}) \
         must paint above the earlier (.first, idx={first_idx}) — stable \
         DOM-order tiebreak"
    );
}

/// Issue 369, probe 2c — a positioned table with a LOWER `z-index` than an
/// overlapping positioned overlay paints BELOW the overlay, INCLUDING its
/// cell content. Before Issue 369 the table-cell paint phase appended cell
/// fragments after every doc-order fragment, so the table's cells always
/// won regardless of z; the splice in `layout_document` now moves the cell
/// block to the wrapper's z slot.
#[test]
fn issue369_positioned_table_below_overlay_when_lower_z() {
    // `.cell` carries a distinctive background so we can find the table's
    // cell-paint fragment; `.overlay` is a plain positioned div on top.
    let html = "<div class=\"page\">\
        <table class=\"tbl\"><tr><td class=\"cell\">x</td></tr></table>\
        <div class=\"overlay\"></div>\
        </div>";
    let css = "
        .page    { position: relative; width: 4in; height: 3in; }
        .tbl     { position: absolute; left: 0; top: 0; z-index: 1;
                   border-collapse: collapse; }
        .cell    { width: 2in; height: 2in;
                   background: rgb(0, 170, 0); }
        .overlay { position: absolute; left: 0; top: 0;
                   width: 2in; height: 2in; z-index: 2;
                   background: rgb(0, 0, 255); }
    ";
    let page = render(html, css, Margins::DEFAULT);

    let cell_idx = find_rect_index_by_fill(&page, 0, 170, 0);
    let overlay_idx = find_rect_index_by_fill(&page, 0, 0, 255);

    assert!(
        cell_idx < overlay_idx,
        "table cell (green, idx={cell_idx}, z:1) must paint BELOW the \
         overlay (blue, idx={overlay_idx}, z:2) — the cell-paint phase \
         must respect the wrapper's z layer"
    );
}

/// Issue 369, probe 2e — the inverse of 2c. With the table's `z-index`
/// RAISED above the overlay, the table (cells included) paints ON TOP.
/// Flipping the z values flips what's on top, proving the table
/// participates in the z order as a unit.
#[test]
fn issue369_positioned_table_above_overlay_when_higher_z() {
    let html = "<div class=\"page\">\
        <table class=\"tbl\"><tr><td class=\"cell\">x</td></tr></table>\
        <div class=\"overlay\"></div>\
        </div>";
    let css = "
        .page    { position: relative; width: 4in; height: 3in; }
        .tbl     { position: absolute; left: 0; top: 0; z-index: 2;
                   border-collapse: collapse; }
        .cell    { width: 2in; height: 2in;
                   background: rgb(0, 170, 0); }
        .overlay { position: absolute; left: 0; top: 0;
                   width: 2in; height: 2in; z-index: 1;
                   background: rgb(0, 0, 255); }
    ";
    let page = render(html, css, Margins::DEFAULT);

    let cell_idx = find_rect_index_by_fill(&page, 0, 170, 0);
    let overlay_idx = find_rect_index_by_fill(&page, 0, 0, 255);

    assert!(
        cell_idx > overlay_idx,
        "table cell (green, idx={cell_idx}, z:2) must paint ABOVE the \
         overlay (blue, idx={overlay_idx}, z:1) — flipping z flips the \
         layer"
    );
}

// ---------------------------------------------------------------------------
// Issue 273 — `transform: rotate(N deg)` on `position: absolute` elements.
//
// Before Issue 273 the page assembler emitted a non-identity transform
// envelope for positioned elements too (the dispatch site is the same
// `Box::Block` loop the regular flow uses), but the matrix's rotation
// pivot was computed in engine y-down coordinates while the `cm`
// operator that consumes the matrix lives in PDF y-up — so the
// resolved pivot landed mirrored across the page mid-line. Combined
// with the rotation angle being emitted with the wrong handedness for
// the PDF y-up frame, the catalogue's `position: absolute; transform:
// rotate(-90deg)` side strips paint either nowhere visible (clipped
// off-page) or at a wrong location far from their CSS anchor. The
// fixture below pins the corrected matrix shape and origin so the
// regression can't sneak back in.
//
// CSS:
//   .page  { position: relative; width: 5in; height: 3in; }
//   .label { position: absolute; top: 1in; left: -0.5in;
//            transform: rotate(-90deg); width: 2in; font-size: 18px; }
//
// The label's border-box (taffy resolves `top: 1in` to the OUTER edge
// of the margin box per CSS Positioned Layout 3 §3; with `p`'s default
// UA `margin: 1em` the border box lands further down — but the CSS
// `transform-origin: 50% 50%` resolves against the BORDER box, which
// is what `rect.h` carries here).

/// Issue 273 acceptance test 1 — a `position: absolute` element with
/// `transform: rotate(N deg)` MUST emit a non-identity
/// `Fragment::TransformBegin` envelope in the fragment stream.
/// Before the fix, the envelope was emitted but the matrix's
/// translation columns put the rotation pivot in the wrong y frame —
/// the fragment was there but visually empty / mis-placed. The test
/// pins (a) the envelope exists and (b) the linear part carries the
/// requested rotation (cos / sin coefficients match -90°).
#[test]
fn transform_rotate_on_positioned_element_emits_rotation() {
    let html = "<div class=\"page\"><p class=\"label\">SPINE</p></div>";
    let css = "body { margin: 0; padding: 0; }\n\
               .page  { position: relative; width: 5in; height: 3in; }\n\
               .label { position: absolute; top: 1in; left: -0.5in;\n\
                        transform: rotate(-90deg); font-size: 18px;\n\
                        width: 2in; text-align: center; margin: 0; }";
    let doc = parse_html(html);
    let author = parse_stylesheet(css);
    let matched = cascade_with_ua(&doc, &author);
    let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
    let arena = build(&doc, &styles);
    let provider = BundledFontProvider::new();
    let page = layout_page(
        &arena,
        PageSize::custom(360.0, 216.0),
        Margins::uniform(0.0),
        &provider,
    );

    let matrix = page
        .fragments
        .iter()
        .find_map(|f| match f {
            Fragment::TransformBegin { matrix } => Some(*matrix),
            _ => None,
        })
        .expect(
            "positioned element with transform: rotate(-90deg) must \
                 emit a TransformBegin envelope",
        );

    // For rotate(-90deg) the matrix's linear part in PDF y-up coords
    // is `[cos(+π/2), sin(+π/2), -sin(+π/2), cos(+π/2)]` =
    // `[0, 1, -1, 0]` — the engine negates the CSS angle when
    // emitting because CSS y-down + the `cm` operator's y-up frame
    // invert rotation direction (see `compose_transform_matrix`).
    assert!(
        matrix[0].abs() < 1e-3,
        "matrix[0] = cos(+90°) ≈ 0; got {}",
        matrix[0]
    );
    assert!(
        (matrix[1] - 1.0).abs() < 1e-3,
        "matrix[1] = sin(+90°) ≈ 1; got {}",
        matrix[1]
    );
    assert!(
        (matrix[2] + 1.0).abs() < 1e-3,
        "matrix[2] = -sin(+90°) ≈ -1; got {}",
        matrix[2]
    );
    assert!(
        matrix[3].abs() < 1e-3,
        "matrix[3] = cos(+90°) ≈ 0; got {}",
        matrix[3]
    );

    // Sanity: the glyphs are still in the stream (the wrap envelope
    // doesn't suppress paint).
    assert!(
        page.fragments
            .iter()
            .any(|f| matches!(f, Fragment::Glyph(_))),
        "glyphs must paint inside the transform envelope"
    );
}

/// Issue 273 acceptance test 2 — the rotation pivot encoded in the
/// matrix's translation columns MUST equal the resolved border-box
/// CENTRE of the positioned element. The matrix `[a, b, c, d, e, f]`
/// has a unique fixed point at the rotation pivot; solving the
/// linear system pins the pivot in PDF y-up coordinates and we
/// assert against the box's expected CSS centre on the page.
///
/// This is the test the spec mentions by name in the Acceptance
/// section: `transform_rotate_anchor_matches_positioned_box` —
/// pinning that the rotation origin is the post-positioning box
/// centre, NOT the pre-positioning location.
#[test]
fn transform_rotate_anchor_matches_positioned_box() {
    // Page: 5in x 3in = 360pt x 216pt. Margins zero.
    // .page is `position: relative`, anchored at (0, 0).
    // .label is `position: absolute; top: 1in; left: -0.5in;
    //            width: 2in; font-size: 18px`. The `<p>`'s UA
    //            margin is reset so the border box equals the
    //            margin box.
    let html = "<div class=\"page\"><p class=\"label\">SPINE</p></div>";
    let css = "body { margin: 0; padding: 0; }\n\
               .page  { position: relative; width: 5in; height: 3in; }\n\
               .label { position: absolute; top: 1in; left: -0.5in;\n\
                        transform: rotate(-90deg); font-size: 18px;\n\
                        width: 2in; text-align: center; margin: 0; }";
    let doc = parse_html(html);
    let author = parse_stylesheet(css);
    let matched = cascade_with_ua(&doc, &author);
    let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
    let arena = build(&doc, &styles);
    let provider = BundledFontProvider::new();
    let page_h = 216.0_f32;
    let page = layout_page(
        &arena,
        PageSize::custom(360.0, page_h),
        Margins::uniform(0.0),
        &provider,
    );

    let m = page
        .fragments
        .iter()
        .find_map(|f| match f {
            Fragment::TransformBegin { matrix } => Some(*matrix),
            _ => None,
        })
        .expect("positioned-element rotation must emit a TransformBegin");

    // A 2D affine `[a, b, c, d, e, f]` has the fixed-point system
    //   (1-a)·px - c·py = e
    //   -b·px + (1-d)·py = f
    // For a pure rotation (no scale/translate composed on top) the
    // determinant `(1-a)(1-d) - bc` is non-zero whenever the angle is
    // not a multiple of 2π, so the solve is unique.
    let det = (1.0 - m[0]) * (1.0 - m[3]) - m[1] * m[2];
    assert!(
        det.abs() > 1e-3,
        "rotation matrix must have a unique fixed point"
    );
    let px = ((1.0 - m[3]) * m[4] + m[2] * m[5]) / det;
    let py_pdf = (m[1] * m[4] + (1.0 - m[0]) * m[5]) / det;
    // Convert back to engine y-down on the page so we can compare
    // against the CSS-frame expected box centre.
    let py_engine = page_h - py_pdf;

    // Expected pivot: the BORDER-box centre. CSS Positioned Layout 3
    // §3 places the `top: 1in` offset at the OUTER edge of the
    // margin box; with margin: 0 the margin box coincides with the
    // border box so:
    //   x = left + width/2  = -0.5in + 1in    = 0.5in = 36 pt
    //   y = top  + height/2 = 1in   + height/2
    // The height comes from the inline measurer (one line of
    // "SPINE" at font-size 13.5pt, line-height normal). Allow a
    // generous y tolerance so the test isn't a measurement pin —
    // we care that the pivot is NEAR the 1in mark (top of the box)
    // and NOT the page mid-line (108pt) or off-page.
    assert!(
        (px - 36.0).abs() < 1.0,
        "pivot x must land at 0.5in (= 36pt) = the absolute box's \
         centre column; got {px}"
    );
    assert!(
        (py_engine - 72.0).abs() < 30.0,
        "pivot y must land near top: 1in (= 72pt), i.e. inside the \
         box. A buggy y conversion lands it at `page_h - 72 = 144` \
         (off-box, on the wrong side of the page midline). Got \
         {py_engine}"
    );
}

// ---------------------------------------------------------------------------
// Issue 274 — `background-image: url() repeat-y <length> 0` positions the
// tile at the declared `<length>`, not at the origin.
// ---------------------------------------------------------------------------

/// Pins the [`resolve_background_geometry`] emit path on the Prince
/// paged-media idiom: `background: url(...) repeat-y 6in 0` should
/// anchor the tile's x-origin at the declared length (6in = 432pt), not
/// fall back to `box_x` (the WASM-parity initial-value default of `0%
/// 0%`).
///
/// Covers BOTH axes — the symmetric mirror `0 6in` pins the y-axis
/// length offset path the same way.
///
/// The geometry helper is the bottom of the cascade for
/// background-image position; if this test fails the
/// `.mine/prince-compare/catalogue` page-2 vertical band ships on the
/// wrong side of the page.
#[test]
fn repeat_y_tile_origin_honours_x_offset() {
    use crate::assemble::resolve_background_geometry;
    use otisk_style::computed::style::{
        Background, BackgroundLength, BackgroundPosition, BackgroundRepeat, BackgroundSize,
    };

    // Page-relative box: 8.5in × 11in starting at the page origin
    // (0, 0). `box_x` is the offset the geometry helper threads
    // through, so the returned `tile_x` should be `box_x +
    // declared_length` when the length is non-zero.
    let box_x = 0.0;
    let box_y = 0.0;
    let box_w = 612.0; // 8.5in in points
    let box_h = 792.0; // 11in in points
                       // Intrinsic tile: 50pt × 50pt — small enough that the
                       // `remaining_w` / `remaining_h` slack stays positive and the
                       // percent path would produce a visibly different number from the
                       // length path (regression-protects future code that conflates the
                       // two).
    let intrinsic_w = 50.0;
    let intrinsic_h = 50.0;

    // X-axis case — `repeat-y 6in 0`.
    let bg_x = Background {
        image: Some("stripe.png".to_string()),
        gradient: None,
        size: BackgroundSize::Auto,
        position: BackgroundPosition {
            // 6in = 432pt.
            x: BackgroundLength::Length(432.0),
            y: BackgroundLength::Length(0.0),
        },
        repeat: BackgroundRepeat::RepeatY,
        ..Default::default()
    };
    let (tile_x, tile_y, tile_w, tile_h, _) =
        resolve_background_geometry(box_x, box_y, box_w, box_h, intrinsic_w, intrinsic_h, &bg_x);
    assert!(
        (tile_x - 432.0).abs() < 1e-3,
        "tile_x must honour the declared 6in (= 432pt) offset; got {tile_x}. \
         A regression that drops the length would land it at 0 (box_x) — \
         the .mine/prince-compare/catalogue page-2 vertical band would \
         then ship on the LEFT side of the page instead of the RIGHT."
    );
    assert!(
        tile_y.abs() < 1e-3,
        "tile_y must be 0 (declared 0 on the y-axis); got {tile_y}"
    );
    assert!(
        (tile_w - intrinsic_w).abs() < 1e-3,
        "tile_w must match intrinsic (background-size: auto)"
    );
    assert!(
        (tile_h - intrinsic_h).abs() < 1e-3,
        "tile_h must match intrinsic (background-size: auto)"
    );

    // Y-axis mirror — `repeat-x 0 6in`.
    let bg_y = Background {
        image: Some("stripe.png".to_string()),
        gradient: None,
        size: BackgroundSize::Auto,
        position: BackgroundPosition {
            x: BackgroundLength::Length(0.0),
            y: BackgroundLength::Length(432.0),
        },
        repeat: BackgroundRepeat::RepeatX,
        ..Default::default()
    };
    let (tile_x, tile_y, _, _, _) =
        resolve_background_geometry(box_x, box_y, box_w, box_h, intrinsic_w, intrinsic_h, &bg_y);
    assert!(
        tile_x.abs() < 1e-3,
        "tile_x must be 0 (declared 0 on the x-axis); got {tile_x}"
    );
    assert!(
        (tile_y - 432.0).abs() < 1e-3,
        "tile_y must honour the declared 6in (= 432pt) offset on the \
         symmetric mirror axis; got {tile_y}"
    );

    // Offset stacks on top of a non-zero `box_x` — confirm the helper
    // adds the declared length to the box origin rather than replacing
    // it. (A regression that resolves the offset against `remaining`
    // instead of using it verbatim, or that ignores `box_x`, would
    // miss this.)
    let box_x_shifted = 36.0; // 0.5in left margin
    let (tile_x_shifted, _, _, _, _) = resolve_background_geometry(
        box_x_shifted,
        box_y,
        box_w,
        box_h,
        intrinsic_w,
        intrinsic_h,
        &bg_x,
    );
    assert!(
        (tile_x_shifted - (box_x_shifted + 432.0)).abs() < 1e-3,
        "tile_x must be box_x ({box_x_shifted}) + declared offset (432pt); \
         got {tile_x_shifted}"
    );
}

/// Issue 387 — `background-repeat: repeat no-repeat` must tile X only
/// (the audited bug: it previously silently rendered as full `repeat`).
/// The 2-value form folds to the legacy `RepeatX` carrier, so the
/// geometry helper returns the legacy `BackgroundTile::RepeatX` mode and
/// the existing per-axis emit applies unchanged — byte-identical to an
/// author who wrote `repeat-x`.
#[test]
fn repeat_no_repeat_tiles_x_only() {
    use crate::assemble::resolve_background_geometry;
    use otisk_layout::fragment::BackgroundTile;
    use otisk_style::computed::style::{
        Background, BackgroundLength, BackgroundPosition, BackgroundRepeat, BackgroundSize,
    };

    let bg = Background {
        image: Some("stripe.png".to_string()),
        gradient: None,
        size: BackgroundSize::Auto,
        position: BackgroundPosition {
            x: BackgroundLength::Length(0.0),
            y: BackgroundLength::Length(0.0),
        },
        repeat: BackgroundRepeat::RepeatX,
        ..Default::default()
    };
    let (_, _, _, _, tile) = resolve_background_geometry(0.0, 0.0, 400.0, 300.0, 50.0, 40.0, &bg);
    assert_eq!(
        tile,
        BackgroundTile::RepeatX,
        "`repeat no-repeat` (folded to RepeatX) must tile X only — \
         a regression to `Repeat` is the exact audited bug",
    );
}

/// Issue 387 — `round` rescales the tile so a whole number fits per axis
/// (CSS Backgrounds 3 §3.6). The PDF pattern step equals the rescaled
/// tile extent. Box 400×300, intrinsic 90×90:
///   X: round(400/90) = 4 → tile_w = 100, step_x = 100.
///   Y: round(300/90) = 3 → tile_h = 100, step_y = 100.
#[test]
fn round_rescales_tile_to_whole_count() {
    use crate::assemble::resolve_background_geometry;
    use otisk_layout::fragment::BackgroundTile;
    use otisk_style::computed::style::{
        Background, BackgroundLength, BackgroundPosition, BackgroundRepeat, BackgroundSize,
    };

    let bg = Background {
        image: Some("dot.png".to_string()),
        gradient: None,
        size: BackgroundSize::Auto,
        position: BackgroundPosition {
            x: BackgroundLength::Length(0.0),
            y: BackgroundLength::Length(0.0),
        },
        repeat: BackgroundRepeat::Round,
        ..Default::default()
    };
    let (_, _, tile_w, tile_h, tile) =
        resolve_background_geometry(0.0, 0.0, 400.0, 300.0, 90.0, 90.0, &bg);
    assert!(
        (tile_w - 100.0).abs() < 1e-3,
        "round X tile = 400/4 = 100; got {tile_w}"
    );
    assert!(
        (tile_h - 100.0).abs() < 1e-3,
        "round Y tile = 300/3 = 100; got {tile_h}"
    );
    match tile {
        BackgroundTile::Axes { step_x, step_y } => {
            assert!(
                (step_x - 100.0).abs() < 1e-3,
                "round X step = tile_w; got {step_x}"
            );
            assert!(
                (step_y - 100.0).abs() < 1e-3,
                "round Y step = tile_h; got {step_y}"
            );
        }
        other => panic!("round must emit Axes steps, got {other:?}"),
    }
}

/// Issue 387 — `space` keeps whole tiles and distributes the slack as
/// equal gaps; the pattern step is `tile + gap` (first/last flush). Box
/// 400×300, intrinsic 90×90:
///   X: floor(400/90) = 4 tiles, slack = 400 − 360 = 40, gaps = 3 →
///      gap = 40/3, step_x = 90 + 40/3 ≈ 103.333.
///   Y: floor(300/90) = 3 tiles, slack = 300 − 270 = 30, gaps = 2 →
///      gap = 15, step_y = 90 + 15 = 105. Tile dims stay at intrinsic.
#[test]
fn space_distributes_gaps() {
    use crate::assemble::resolve_background_geometry;
    use otisk_layout::fragment::BackgroundTile;
    use otisk_style::computed::style::{
        Background, BackgroundLength, BackgroundPosition, BackgroundRepeat, BackgroundSize,
    };

    let bg = Background {
        image: Some("dot.png".to_string()),
        gradient: None,
        size: BackgroundSize::Auto,
        position: BackgroundPosition {
            x: BackgroundLength::Length(0.0),
            y: BackgroundLength::Length(0.0),
        },
        repeat: BackgroundRepeat::Space,
        ..Default::default()
    };
    let (tile_x, tile_y, tile_w, tile_h, tile) =
        resolve_background_geometry(0.0, 0.0, 400.0, 300.0, 90.0, 90.0, &bg);
    // First tile flush to the box edge (position ignored when ≥2 tiles).
    assert!(
        tile_x.abs() < 1e-3,
        "first spaced tile flush on X; got {tile_x}"
    );
    assert!(
        tile_y.abs() < 1e-3,
        "first spaced tile flush on Y; got {tile_y}"
    );
    assert!(
        (tile_w - 90.0).abs() < 1e-3,
        "space keeps intrinsic tile width"
    );
    assert!(
        (tile_h - 90.0).abs() < 1e-3,
        "space keeps intrinsic tile height"
    );
    match tile {
        BackgroundTile::Axes { step_x, step_y } => {
            assert!(
                (step_x - (90.0 + 40.0 / 3.0)).abs() < 1e-3,
                "space X step = tile + gap = 90 + 40/3; got {step_x}"
            );
            assert!(
                (step_y - 105.0).abs() < 1e-3,
                "space Y step = tile + gap = 90 + 15 = 105; got {step_y}"
            );
        }
        other => panic!("space must emit Axes steps, got {other:?}"),
    }
}

/// Issue 387 — `space` with only one whole tile per axis degrades to
/// `no-repeat` (no pattern, position honoured).
#[test]
fn space_single_tile_degrades_to_no_repeat() {
    use crate::assemble::resolve_background_geometry;
    use otisk_layout::fragment::BackgroundTile;
    use otisk_style::computed::style::{
        Background, BackgroundLength, BackgroundPosition, BackgroundRepeat, BackgroundSize,
    };

    let bg = Background {
        image: Some("dot.png".to_string()),
        gradient: None,
        size: BackgroundSize::Auto,
        position: BackgroundPosition {
            x: BackgroundLength::Length(0.0),
            y: BackgroundLength::Length(0.0),
        },
        repeat: BackgroundRepeat::Space,
        ..Default::default()
    };
    // Box 120×120, tile 90×90 → floor = 1 tile per axis → degrade.
    let (_, _, _, _, tile) = resolve_background_geometry(0.0, 0.0, 120.0, 120.0, 90.0, 90.0, &bg);
    assert_eq!(
        tile,
        BackgroundTile::NoRepeat,
        "single-tile `space` degrades to no-repeat",
    );
}

/// Issue 387 — the 3/4-value `background-position` edge-offset form
/// (`right 10pt bottom 5pt`) resolves numerically against the per-axis
/// slack. Box 400×300 at origin, tile 50×40:
///   slack_x = 350, right 10pt → tile_x = 350 − 10 = 340.
///   slack_y = 260, bottom 5pt → tile_y = 260 − 5 = 255.
#[test]
fn edge_offset_position_resolves_against_slack() {
    use crate::assemble::resolve_background_geometry;
    use otisk_style::computed::style::{
        Background, BackgroundLength, BackgroundPosition, BackgroundRepeat, BackgroundSize,
    };

    let bg = Background {
        image: Some("dot.png".to_string()),
        gradient: None,
        size: BackgroundSize::Auto,
        position: BackgroundPosition {
            x: BackgroundLength::FarLength(10.0),
            y: BackgroundLength::FarLength(5.0),
        },
        repeat: BackgroundRepeat::NoRepeat,
        ..Default::default()
    };
    let (tile_x, tile_y, _, _, _) =
        resolve_background_geometry(0.0, 0.0, 400.0, 300.0, 50.0, 40.0, &bg);
    assert!(
        (tile_x - 340.0).abs() < 1e-3,
        "right 10pt → slack_x(350) − 10 = 340; got {tile_x}"
    );
    assert!(
        (tile_y - 255.0).abs() < 1e-3,
        "bottom 5pt → slack_y(260) − 5 = 255; got {tile_y}"
    );
}

// -----------------------------------------------------------------------------
// Issue 275 — `rgba()` background-color survives to the PDF content stream
// as a `/ca` + `/CA` ExtGState wrap
// -----------------------------------------------------------------------------

// `rgba_background_emits_constant_alpha` is a page + pdf integration test
// (it runs `pdf::build_content_stream`); it moved to
// `crates/otisk/tests/issue_275_rgba_content_stream.rs`.

/// Issue 275 — `color: rgba(...)` (text fill alpha) and `border-color:
/// rgba(...)` should follow the same emit path as `background-color`.
/// This complements [`rgba_background_emits_constant_alpha`] by pinning
/// that the alpha channel reaches both the glyph-run colour and the
/// border-edge colour, not just the rect-fill colour.
#[test]
fn rgba_color_and_border_color_carry_alpha_to_fragments() {
    // Translucent red text on a translucent blue border.
    let css = "div { \
                  color: rgba(255, 0, 0, 0.25); \
                  border-color: rgba(0, 0, 255, 0.75); \
                  border-width: 2pt; \
                  border-style: solid; \
                  width: 100pt; \
                  height: 50pt; \
              }";
    // `<div>x</div>` so a glyph fragment is emitted with the alpha-
    // bearing colour. The rendered placeholder content is enough; the
    // assertion only checks the carried `Color` value.
    let page = render("<div>x</div>", css, Margins::DEFAULT);

    // (1) The text glyph fragment carries `alpha_u8() == 64`.
    let glyph = page
        .fragments
        .iter()
        .find_map(|f| match f {
            Fragment::Glyph(g) => Some(g),
            _ => None,
        })
        .expect("expected at least one Fragment::Glyph for the rendered <div>x</div>");
    assert_eq!(
        glyph.glyph.color.alpha_u8(),
        64,
        "rgba(255, 0, 0, 0.25) → alpha_u8 = 64 (0.25 * 255 rounded), \
         got {}",
        glyph.glyph.color.alpha_u8()
    );

    // (2) Every border edge carries `alpha_u8() == 191`.
    let border = page
        .fragments
        .iter()
        .find_map(|f| match f {
            Fragment::Border(b) => Some(b),
            _ => None,
        })
        .expect("expected a Fragment::Border for the bordered div");
    for (side, edge) in [
        ("top", &border.edges.top),
        ("right", &border.edges.right),
        ("bottom", &border.edges.bottom),
        ("left", &border.edges.left),
    ] {
        assert_eq!(
            edge.color.alpha_u8(),
            191,
            "{side} border edge: rgba(0, 0, 255, 0.75) → alpha_u8 = 191 \
             (0.75 * 255 rounded), got {}",
            edge.color.alpha_u8()
        );
    }
}

/// Issue 276 — `.mine/prince-compare/catalogue` page 3 (productlist)
/// regression. The Bedroom productlist is a `<table>` wrapped in a
/// `<div class="page" style="overflow: hidden; height: full-page;
/// page-break-before: always">` which itself sits next to a sibling
/// `<div class="page" style="page-break-before: always">` (the
/// backcover). When the engine's row-height computation inflates the
/// per-row outer height past Chrome's value, one or more rows overflow
/// the productlist's clip rect. Pre-Issue-276 the table-emit loop
/// happily painted the overflowing row at coordinates that lived
/// INSIDE the backcover page's flat-strip range — leaking product
/// price + description text into the backcover's left margin.
///
/// CSS Overflow 3 §2.1 mandates clipping content at the
/// `overflow: hidden` boundary; CSS Fragmentation 3 §5.1 + §3.1 jointly
/// require that forced breaks at a sibling boundary "evacuate" any
/// preceding overflow without leaking into the next fragment.
///
/// The fix gates the table-emit cell-walk on the table's nearest
/// `overflow: hidden` ancestor: a cell whose post-break top lands
/// past that ancestor's bottom edge is dropped, NOT moved into a
/// downstream sibling's page.
#[test]
fn table_content_does_not_leak_past_page_break_before_sibling() {
    // Two `<div class="page">` siblings each fixed at the page
    // content height (so each consumes one full page). The first
    // wraps a table whose rows are deliberately tall enough that
    // some don't fit. `overflow: hidden` on `.page` is the load-
    // bearing CSS knob — the same one `.mine/prince-compare/
    // catalogue/extracted.css` declares on its `.page` selector.
    //
    // A2 content height with DEFAULT margins (70.86614 top + bottom)
    // is 841.8898 - 141.73228 ≈ 700.15752pt. Make the first .page
    // exactly one page tall; pack five rows of ~200pt into the table
    // inside so at least one row's natural y exceeds the page's
    // clip extent.
    let html = "<html><body>\
        <div class='page'>\
          <table>\
            <tr><td>row 1</td></tr>\
            <tr><td>row 2</td></tr>\
            <tr><td>row 3</td></tr>\
            <tr><td>row 4</td></tr>\
            <tr><td>row 5</td></tr>\
          </table>\
        </div>\
        <div class='page'>BACKCOVER</div>\
        </body></html>";
    let css = ".page { page-break-before: always; overflow: hidden; \
                       height: 700.15752pt; }\
               table { border-collapse: separate; border-spacing: 0; }\
               td { padding: 0; border: 0; font-size: 12pt; \
                    line-height: 15.0; }";
    let doc = render_document(html, css, Margins::DEFAULT, 100);

    // Two pages — `.page` siblings consume one page each. Page 1 is
    // the productlist; page 2 is the backcover. Without the fix the
    // overflow row's content would leak ONTO page 2 (the backcover),
    // creating extra pages or visible cell content next to the
    // BACKCOVER label.
    assert_eq!(
        doc.pages.len(),
        2,
        "expected exactly 2 pages (1 productlist + 1 backcover); got {}",
        doc.pages.len()
    );

    // Page 2 (the backcover) must contain the BACKCOVER label and
    // ONLY the BACKCOVER label. Any leaked row-N cell content from
    // page 1's table — i.e. any glyph spelling "row" — counts as the
    // regression we're guarding against.
    let backcover_glyphs: Vec<&super::fragment::PlacedGlyph> = doc.pages[1]
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) => Some(g),
            _ => None,
        })
        .collect();
    assert!(
        !backcover_glyphs.is_empty(),
        "backcover page must still emit its own 'BACKCOVER' text",
    );
    // 'r' = U+0072, 'o' = U+006F, 'w' = U+0077 — the three lowercase
    // letters that uniquely identify the "row N" cell label leaking
    // from page 1's table. The backcover label "BACKCOVER" is all
    // upper-case ASCII so it can't collide with these.
    let row_glyph_codepoints: &[u32] = &[0x0072, 0x006F, 0x0077];
    for g in &backcover_glyphs {
        let ch = g.glyph.codepoint;
        if let Some(cp) = ch {
            assert!(
                !row_glyph_codepoints.contains(&cp),
                "backcover page leaked a 'row'-cell glyph (codepoint U+{cp:04X})",
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Issue 303 — floated `::first-letter` drop-cap vertical alignment.
// ---------------------------------------------------------------------------

/// Drive the full pipeline including `::first-letter` pseudo resolution
/// and the float side-channel, returning the laid-out [`Document`]. A
/// floated `::first-letter` (Issue 296) is split into its own
/// `Box::Block` float (recorded with `drop_cap: true`) and routed
/// through `layout_document_with_links` so the page assembler runs the
/// Issue 303 cap-height alignment.
fn render_doc_with_pseudos_and_floats(
    html: &str,
    css: &str,
    provider: &BundledFontProvider,
) -> super::Document {
    use crate::assemble::layout_document_with_links;
    use otisk_box_tree::build_with_resolver_and_pseudos;
    use otisk_style::computed::tree::{cascade_with_ua_pseudos, compute_tree, ComputeOptions};
    struct NoResolver;
    impl otisk_asset::AssetResolver for NoResolver {
        fn fetch(&self, _url: &str) -> Result<Vec<u8>, otisk_asset::FetchError> {
            Err(otisk_asset::FetchError::NotPermitted)
        }
    }
    let doc = parse_html(html);
    let author = parse_stylesheet(css);
    let (matched, pseudo_matched) = cascade_with_ua_pseudos(&doc, &author);
    let (styles, pseudos) = compute_tree(
        &doc,
        &matched,
        &ComputeOptions {
            pseudo_matched: Some(&pseudo_matched),
            ..ComputeOptions::default()
        },
    );
    let result = build_with_resolver_and_pseudos(&doc, &styles, &pseudos, &NoResolver);
    layout_document_with_links(
        &result.arena,
        PageSize::A4,
        Margins::DEFAULT,
        provider,
        crate::assemble::DEFAULT_MAX_PAGES,
        &result.link_targets,
        &result.element_ids,
        &result.heading_outline,
        &result.footnotes,
        &result.endnotes,
        &result.floats,
        &author.page_rules,
        author.endnotes_at_rule.as_ref(),
        false,
        false,
        false,
    )
}

/// Issue 303 — a floated `::first-letter` drop cap aligns its CAP-HEIGHT
/// (top of the uppercase glyph) with the top of the paragraph's first
/// body line, descending across the following lines (the standard
/// drop-cap convention Chrome produces). Before Issue 303 the cap rode
/// the CSS 2.1 §9.5.1 non-float-baseline lift and sat a few points ABOVE
/// the first line.
#[test]
fn issue_303_drop_cap_cap_height_aligns_to_first_line_top() {
    use otisk_layout::inline::FontProvider;
    // 42pt bold drop cap, 12pt body. `line-height: 0.8` on the cap
    // mirrors the `examples/book` chapter-opener rule.
    let css = "p { font-size: 12pt; line-height: 1.4; margin: 0; }\
               p::first-letter { float: left; font-size: 42pt; line-height: 0.8; font-weight: bold; }";
    let html = "<p>Alice was beginning to get very tired of sitting by her sister \
                on the bank, and of having nothing to do: once or twice she had \
                peeped into the book her sister was reading.</p>";
    let provider = BundledFontProvider::new();
    let doc = render_doc_with_pseudos_and_floats(html, css, &provider);
    let page = doc.pages.first().expect("at least one page");
    let gs: Vec<&super::fragment::PlacedGlyph> = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) => Some(g),
            _ => None,
        })
        .collect();
    assert!(!gs.is_empty(), "drop-cap paragraph must emit glyphs");
    // Ink cap-top of a glyph in page-relative engine-y (top-down): the
    // line-top `g.y` plus (ascent − cap_height). Both metrics scale with
    // the glyph's own font size, so the cap (42pt) and body (12pt)
    // glyphs are compared in the same content-strip coordinate space.
    let cap_ink_top = |g: &super::fragment::PlacedGlyph| -> f32 {
        let face = &provider.face(g.glyph.font_handle).face;
        let upem = f32::from(face.units_per_em());
        let size = g.glyph.font_size_pt;
        let ascent = f32::from(face.ascender()) * size / upem;
        let cap_h = face
            .capital_height()
            .map(|c| f32::from(c) * size / upem)
            .unwrap_or(ascent * 0.7);
        g.y + (ascent - cap_h)
    };
    let baseline = |g: &super::fragment::PlacedGlyph| -> f32 {
        let face = &provider.face(g.glyph.font_handle).face;
        let upem = f32::from(face.units_per_em());
        f32::from(face.ascender()) * g.glyph.font_size_pt / upem + g.y
    };

    // The single 42pt cap glyph is the drop cap; everything else is the
    // 12pt body run.
    let cap = gs
        .iter()
        .copied()
        .find(|g| g.glyph.font_size_pt > 30.0)
        .expect("a 42pt drop-cap glyph must be emitted");
    let body: Vec<&super::fragment::PlacedGlyph> = gs
        .iter()
        .copied()
        .filter(|g| g.glyph.font_size_pt < 30.0)
        .collect();
    assert!(!body.is_empty(), "body text must be emitted");

    // First body line = the body glyphs with the smallest line-top `y`.
    let first_line_top = body.iter().map(|g| g.y).fold(f32::INFINITY, f32::min);
    let first_line_glyph = body
        .iter()
        .copied()
        .find(|g| (g.y - first_line_top).abs() < 0.5)
        .expect("a glyph on the first body line");

    let cap_top = cap_ink_top(cap);
    let line_cap_top = cap_ink_top(first_line_glyph);

    // Acceptance: the cap's cap-height top sits at the first line's
    // cap-height top within a small tolerance (Chrome's own rendering
    // lands ~1pt below; our metric-aligned placement lands ~0pt). The
    // pre-Issue-303 placement put the cap ~3pt ABOVE the line.
    assert!(
        (cap_top - line_cap_top).abs() <= 2.0,
        "drop-cap cap-height top ({cap_top}) must align with the first line \
         cap-height top ({line_cap_top}) within 2pt",
    );

    // The cap descends across the following lines: its baseline must sit
    // well BELOW the first body line's baseline (a single-line cap would
    // fail this — the 42pt cap baseline lands roughly two body lines
    // down).
    let cap_baseline = baseline(cap);
    let first_line_baseline = baseline(first_line_glyph);
    assert!(
        cap_baseline > first_line_baseline + 12.0,
        "drop-cap baseline ({cap_baseline}) must descend below the first line \
         baseline ({first_line_baseline}) — the cap spans multiple lines",
    );

    // Distinct body-line tops below the first line must exist (the cap
    // narrows lines 1..N around it), confirming the cap genuinely
    // straddles more than one line.
    let second_line_top = body
        .iter()
        .map(|g| g.y)
        .filter(|y| *y > first_line_top + 1.0)
        .fold(f32::INFINITY, f32::min);
    assert!(
        second_line_top.is_finite() && cap_baseline > second_line_top,
        "cap baseline ({cap_baseline}) must reach at least the second body line \
         (top {second_line_top})",
    );
}

/// Issue 304 — a floated `::first-letter` drop cap's BOTTOM margin
/// extends the exclusion band below the cap box, so the body lines that
/// would otherwise resume full-width just under the cap instead clear it
/// by the requested gap (CSS 2.1 §9.5 — line-box exclusion clears the
/// float's MARGIN box). Before Issue 304 the band stopped at the cap's
/// border box (`painted_top + h`) and the cap's bottom margin was
/// dropped, so the resuming line sat tight against the cap.
///
/// Observable proxy: the count of body lines indented past the cap (their
/// left edge shifted right by the exclusion) is STRICTLY GREATER with a
/// large bottom margin than with none — the extended band narrows at
/// least one additional line.
#[test]
fn issue_304_drop_cap_bottom_margin_extends_exclusion_band() {
    // Same 42pt bold cap over 12pt body as the Issue 303 fixture; the
    // only variable is the cap's `margin-bottom`.
    let css_for = |margin_bottom_pt: f32| {
        format!(
            "p {{ font-size: 12pt; line-height: 1.4; margin: 0; }}\
             p::first-letter {{ float: left; font-size: 42pt; line-height: 0.8; \
             font-weight: bold; margin-bottom: {margin_bottom_pt}pt; }}"
        )
    };
    let html = "<p>Alice was beginning to get very tired of sitting by her sister \
                on the bank, and of having nothing to do: once or twice she had \
                peeped into the book her sister was reading, but it had no pictures \
                or conversations in it, and what is the use of a book, thought Alice, \
                without pictures or conversations?</p>";
    let provider = BundledFontProvider::new();

    // Per-render: gather the distinct body-line tops paired with each
    // line's leftmost glyph x. A line beside the cap is indented (its
    // left edge sits ~one cap-width to the right of the block's content
    // edge); a full-width resuming line starts at the content edge.
    let line_lefts = |margin_bottom_pt: f32| -> Vec<(f32, f32)> {
        let doc = render_doc_with_pseudos_and_floats(html, &css_for(margin_bottom_pt), &provider);
        let page = doc.pages.first().expect("at least one page");
        let body: Vec<&super::fragment::PlacedGlyph> = page
            .fragments
            .iter()
            .filter_map(|f| match f {
                Fragment::Glyph(g) if g.glyph.font_size_pt < 30.0 => Some(g),
                _ => None,
            })
            .collect();
        assert!(!body.is_empty(), "body text must be emitted");
        let mut line_tops: Vec<f32> = Vec::new();
        for g in &body {
            if !line_tops.iter().any(|&y| (y - g.y).abs() < 1.0) {
                line_tops.push(g.y);
            }
        }
        line_tops.sort_by(|a, b| a.partial_cmp(b).unwrap());
        line_tops
            .iter()
            .map(|&top| {
                let left = body
                    .iter()
                    .filter(|g| (g.y - top).abs() < 1.0)
                    .map(|g| g.x)
                    .fold(f32::INFINITY, f32::min);
                (top, left)
            })
            .collect()
    };

    // The block's content-left edge is the smallest line-left observed in
    // the zero-margin render (its tail lines resume full-width there). A
    // line is "indented past the cap" when its left exceeds that edge by
    // well over the 4pt slack (the cap is 42pt wide).
    let zero = line_lefts(0.0);
    let content_left = zero.iter().map(|&(_, l)| l).fold(f32::INFINITY, f32::min);
    let count_indented = |lines: &[(f32, f32)]| -> usize {
        lines
            .iter()
            .filter(|&&(_, l)| l > content_left + 4.0)
            .count()
    };

    let baseline = count_indented(&zero);
    // A 30pt bottom margin (well over a 16.8pt body line-box) must extend
    // the band to narrow at least one further line than the zero-margin
    // band — direct evidence the cap's bottom margin reaches into the
    // exclusion zone.
    let extended_lines = line_lefts(30.0);
    let extended = count_indented(&extended_lines);
    assert!(
        baseline >= 1,
        "the drop cap must narrow at least one body line with no bottom margin \
         (got {baseline})",
    );
    assert!(
        extended > baseline,
        "the cap's bottom margin must extend the exclusion band to narrow MORE \
         body lines (margin-bottom: 0 narrowed {baseline}; margin-bottom: 30pt \
         narrowed {extended})",
    );
}

// ---------------------------------------------------------------------------
// Issue 302 — a floated `<figure>` lays out its ENTIRE in-flow subtree
// (image + figcaption), and the line-box exclusion clears the float's
// MARGIN box so the declared gutter separates wrapped text.
// ---------------------------------------------------------------------------

/// Issue 302 (symptom 1) — a floated figure with a sized "image" block
/// followed by a `<figcaption>` lays out BOTH children: the caption
/// renders below the image, inside the float's column. A float
/// establishes a BFC (CSS 2.1 §9.5/§9.4.1) and must lay out its whole
/// in-flow subtree, so the caption is not dropped and the float's height
/// is the subtree's, not the image's alone.
#[test]
fn issue_302_floated_figure_renders_figcaption_below_image() {
    // A 60pt-wide × 40pt-tall "image" stand-in (a sized block with a
    // background, so it emits a locatable Rect) plus an 8pt figcaption.
    // The caption text uses '§' (U+00A7) so its glyphs are trivially
    // identifiable by codepoint and never collide with the body prose.
    let css = "body { font-size: 12pt; }\
               figure { float: left; width: 60pt; margin: 0; }\
               figure .img { display: block; width: 60pt; height: 40pt; background: #ccc; }\
               figcaption { font-size: 8pt; margin-top: 3pt; }\
               p { font-size: 12pt; margin: 0; }";
    let html =
        "<figure><div class=\"img\"></div><figcaption>\u{a7}\u{a7}\u{a7}</figcaption></figure>\
                <p>Alice was beginning to get very tired of sitting by her sister on the \
                bank, and of having nothing to do: once or twice she had peeped into the \
                book her sister was reading, but it had no pictures or conversations in it.</p>";
    let provider = BundledFontProvider::new();
    let doc = render_doc_with_pseudos_and_floats(html, css, &provider);
    let page = doc.pages.first().expect("at least one page");

    // The image stand-in's painted rect — the only 60×40 grey Rect.
    let img_rect = page
        .fragments
        .iter()
        .find_map(|f| match f {
            Fragment::Rect(r) if (r.w - 60.0).abs() < 1.0 && (r.h - 40.0).abs() < 1.0 => Some(r),
            _ => None,
        })
        .expect("the floated image stand-in must paint a 60x40 rect");
    let img_bottom = img_rect.y + img_rect.h;
    let img_left = img_rect.x;
    let img_right = img_rect.x + img_rect.w;

    // The figcaption glyphs are the 8pt '§' runs.
    let caption_glyphs: Vec<&super::fragment::PlacedGlyph> = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) if g.glyph.codepoint == Some(0x00a7) => Some(g),
            _ => None,
        })
        .collect();
    assert!(
        !caption_glyphs.is_empty(),
        "the floated figure's figcaption must lay out and emit glyphs \
         (a float lays out its entire in-flow subtree, CSS 2.1 §9.5)",
    );

    // Caption sits BELOW the image and within the float's column x-range.
    for g in &caption_glyphs {
        assert!(
            g.y > img_bottom,
            "figcaption glyph (y={}) must render below the image bottom ({img_bottom})",
            g.y,
        );
        assert!(
            g.x >= img_left - 1.0 && g.x <= img_right + 1.0,
            "figcaption glyph (x={}) must sit within the float's column \
             [{img_left}, {img_right}]",
            g.x,
        );
    }
}

/// Issue 302 (symptom 2) — wrapped body lines clear the float's MARGIN
/// box. A `float: left` figure with `margin-right: 9pt` pushes the
/// wrapped text right by the gutter, so the nearest wrapped-line left
/// edge sits at or beyond `image right edge + margin-right`.
#[test]
fn issue_302_wrapped_lines_clear_float_margin_box() {
    let gutter = 9.0_f32;
    let css = format!(
        "body {{ font-size: 12pt; }}\
         figure {{ float: left; width: 60pt; margin: 0; margin-right: {gutter}pt; }}\
         figure .img {{ display: block; width: 60pt; height: 80pt; background: #ccc; }}\
         figcaption {{ font-size: 8pt; }}\
         p {{ font-size: 12pt; margin: 0; }}"
    );
    let html = "<figure><div class=\"img\"></div><figcaption>x</figcaption></figure>\
                <p>Alice was beginning to get very tired of sitting by her sister on the \
                bank, and of having nothing to do: once or twice she had peeped into the \
                book her sister was reading, but it had no pictures or conversations in it, \
                and what is the use of a book, thought Alice, without pictures or \
                conversations?</p>";
    let provider = BundledFontProvider::new();
    let doc = render_doc_with_pseudos_and_floats(html, &css, &provider);
    let page = doc.pages.first().expect("at least one page");

    let img_rect = page
        .fragments
        .iter()
        .find_map(|f| match f {
            Fragment::Rect(r) if (r.w - 60.0).abs() < 1.0 && (r.h - 80.0).abs() < 1.0 => Some(r),
            _ => None,
        })
        .expect("the floated image stand-in must paint a 60x80 rect");
    let img_right = img_rect.x + img_rect.w;
    let img_bottom = img_rect.y + img_rect.h;

    // Body glyphs are the 12pt run; the wrapped lines beside the float
    // are those whose baseline sits within the float's y-band.
    let body_glyphs: Vec<&super::fragment::PlacedGlyph> = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) if g.glyph.font_size_pt > 10.0 => Some(g),
            _ => None,
        })
        .collect();
    assert!(!body_glyphs.is_empty(), "body prose must emit glyphs");

    // Leftmost glyph x among glyphs whose baseline overlaps the float
    // band (i.e. the wrapped lines beside the figure).
    let nearest_left = body_glyphs
        .iter()
        .filter(|g| g.y <= img_bottom)
        .map(|g| g.x)
        .fold(f32::INFINITY, f32::min);
    assert!(
        nearest_left.is_finite(),
        "at least one wrapped line must sit beside the float",
    );
    assert!(
        nearest_left >= img_right + gutter - 0.5,
        "nearest wrapped-line left edge ({nearest_left}) must clear the float's \
         margin box (image right {img_right} + margin-right {gutter})",
    );
}

// ---------------------------------------------------------------------------
// Issue 305 — orphans / widows enforcement at page breaks.
// ---------------------------------------------------------------------------

/// Count the number of distinct text-baseline rows on a page (one per
/// laid-out line). Glyph y-coordinates within a line are identical, so
/// the distinct-y count is the line count.
fn line_rows(page: &super::Page) -> usize {
    let mut ys: Vec<i32> = glyphs(page)
        .iter()
        // round to 0.1pt to fold tiny float noise into one row
        .map(|g| (g.y * 10.0).round() as i32)
        .collect();
    ys.sort_unstable();
    ys.dedup();
    ys.len()
}

/// Build an HTML paragraph of `words` unique words (so the K-P breaker
/// produces many short-ish lines). Each word is distinct to defeat any
/// shaping dedup.
fn long_paragraph(words: usize) -> String {
    let mut s = String::from("<html><body><p>");
    for i in 0..words {
        s.push_str(&format!("Word{i} "));
    }
    s.push_str("</p></body></html>");
    s
}

// A 401-word paragraph at 12pt / line-height 1.2 lays out as 49 lines;
// 48 fill the first A4 content area and the geometry spills a SINGLE line
// (a widow) onto page 2. This is the canonical orphans=2/widows=2
// violation case. (Probed empirically: 398–404 words give 49 lines.)
//
// GH #191: the fixture was 408 words (50 lines) while the page flow let
// a line straddle the page bottom: the 49th line overran the content area
// and stayed on page 1, so 50 lines left one widow. A line box that does
// not fit now moves to the next page, so the page holds 48 lines and the
// one-widow case is 49 lines.
const ISSUE_305_WIDOW_WORDS: usize = 401;

/// Issue 305 — a tall paragraph whose natural page break would leave a
/// single line on the last page (a widow) is adjusted so ≥`widows` (=2,
/// the default) lines carry over. The control (`widows: 1`) confirms the
/// fixture genuinely produces a lone widow without enforcement, so the
/// default-2 assertion is not vacuous.
#[test]
fn issue_305_widows_default_two_keeps_pair_on_next_page() {
    let html = long_paragraph(ISSUE_305_WIDOW_WORDS);
    let doc = render_document(
        &html,
        "p { margin: 0; line-height: 1.2; }",
        Margins::DEFAULT,
        100,
    );
    assert!(
        doc.pages.len() >= 2,
        "paragraph must overflow to a second page; got {} pages",
        doc.pages.len(),
    );
    let last_rows = line_rows(doc.pages.last().unwrap());
    assert!(
        last_rows >= 2,
        "widows=2: the final page must carry at least 2 lines of the \
         split paragraph, got {last_rows}",
    );

    // Control: relaxing to widows:1 strands exactly one line — proving
    // the fixture is a genuine widow case the default-2 path repaired.
    let relaxed = render_document(
        &html,
        "p { margin: 0; line-height: 1.2; widows: 1; orphans: 1; }",
        Margins::DEFAULT,
        100,
    );
    assert_eq!(
        line_rows(relaxed.pages.last().unwrap()),
        1,
        "control: without enforcement (widows:1) this fixture must \
         strand exactly one widow line",
    );
}

/// Issue 305 — `widows: 1` lets a single line sit alone on the final
/// page, and the total line count is preserved across the relaxed and
/// default flows (enforcement only MOVES the break, never adds/drops a
/// line). Pins that enforcement is cascaded-value-driven, not hard-coded.
#[test]
fn issue_305_widows_one_allows_single_trailing_line() {
    let html = long_paragraph(ISSUE_305_WIDOW_WORDS);
    let doc_default = render_document(
        &html,
        "p { margin: 0; line-height: 1.2; }",
        Margins::DEFAULT,
        100,
    );
    let doc_relaxed = render_document(
        &html,
        "p { margin: 0; line-height: 1.2; widows: 1; orphans: 1; }",
        Margins::DEFAULT,
        100,
    );
    let total = |d: &super::Document| -> usize { d.pages.iter().map(line_rows).sum() };
    assert_eq!(
        total(&doc_default),
        total(&doc_relaxed),
        "enforcement must not add or drop lines, only move the break",
    );
    assert_eq!(
        line_rows(doc_relaxed.pages.last().unwrap()),
        1,
        "widows:1 must allow the single trailing line",
    );
}

/// Issue 305 — custom `orphans: 3` / `widows: 3`. The final page must
/// carry at least 3 lines of the split paragraph (the widows clamp pulls
/// the break two lines earlier than the default-2 result).
#[test]
fn issue_305_custom_widows_three_carries_three_lines() {
    let html = long_paragraph(ISSUE_305_WIDOW_WORDS);
    let doc = render_document(
        &html,
        "p { margin: 0; line-height: 1.2; orphans: 3; widows: 3; }",
        Margins::DEFAULT,
        100,
    );
    assert!(
        doc.pages.len() >= 2,
        "paragraph must overflow to a second page; got {} pages",
        doc.pages.len(),
    );
    let last_rows = line_rows(doc.pages.last().unwrap());
    assert!(
        last_rows >= 3,
        "widows=3: the final page must carry at least 3 lines, got {last_rows}",
    );
}

/// Issue 305 — composition with the Issue 292/294 footnote-area
/// reservation + line-split. A footnote-calling paragraph positioned so
/// its lines straddle the reserved band still respects orphans: the
/// split the reservation introduces is constrained so it never strands a
/// single line. We assert the document renders without panicking, that
/// the footnote lands somewhere, and that no page carries exactly one
/// stranded line of the splitting paragraph below a multi-line head.
#[test]
fn issue_305_composes_with_footnote_reservation() {
    // A tall paragraph carrying a footnote call near its end. The
    // footnote reservation shrinks the usable area on the call's page,
    // forcing a line-split; orphans/widows constrain where it lands.
    let mut body = String::from("<html><body><p>");
    for i in 0..560 {
        body.push_str(&format!("Word{i} "));
    }
    body.push_str("tail<span class=\"fn\">A footnote body sentence.</span> end.");
    body.push_str("</p></body></html>");
    let css = "p { margin: 0; line-height: 1.2; } .fn { float: footnote; }";
    let doc = render_document(&body, css, Margins::DEFAULT, 100);
    assert!(
        doc.pages.len() >= 2,
        "footnote fixture must paginate to ≥2 pages; got {}",
        doc.pages.len(),
    );
    // Every page that carries a continuation of the paragraph must have
    // ≥2 rows (default orphans/widows) — i.e. no page is a lone widow
    // line, except a final remainder which the helper tolerates only
    // when it is itself ≥2. We check the last page.
    let last = doc.pages.last().unwrap();
    let last_rows = line_rows(last);
    assert!(
        last_rows >= 2,
        "footnote-split paragraph must not strand a single line on the \
         final page; got {last_rows}",
    );
}

/// `object-fit: contain` does not clip — the image fits inside the box.
/// The destination rect shrinks on the longer axis vs. the default `fill`.
/// (Moved here from engine `pipeline_tests` with `resolve_object_fit`.)
#[test]
fn object_fit_contain_changes_geometry() {
    use crate::assemble::resolve_object_fit;
    use otisk_style::computed::style::{BackgroundLength, BackgroundPosition};
    use otisk_style::css::property::ObjectFitValue;
    // Box 100×20, image intrinsic 4×4 (square). `contain` produces a
    // 20×20 centred rect; `fill` stretches to the full 100×20.
    let pos = BackgroundPosition {
        x: BackgroundLength::Percent(50.0),
        y: BackgroundLength::Percent(50.0),
    };
    let contain = resolve_object_fit(
        0.0,
        0.0,
        100.0,
        20.0,
        4.0,
        4.0,
        ObjectFitValue::Contain,
        pos,
    );
    let fill = resolve_object_fit(0.0, 0.0, 100.0, 20.0, 4.0, 4.0, ObjectFitValue::Fill, pos);
    assert!((contain.dst_w - 20.0).abs() < 1e-3, "contain dst_w = 20");
    assert!((contain.dst_h - 20.0).abs() < 1e-3, "contain dst_h = 20");
    assert!((fill.dst_w - 100.0).abs() < 1e-3, "fill dst_w = 100");
    assert!((fill.dst_h - 20.0).abs() < 1e-3, "fill dst_h = 20");
    // Contain centres horizontally — dx = (100 - 20) / 2 = 40.
    assert!(
        (contain.dst_x - 40.0).abs() < 1e-3,
        "contain dst_x = 40 (centred)"
    );
    assert!(contain.clip.is_none());
    assert!(fill.clip.is_none());
}

/// Issue 387 — `object-position` 3/4-value edge-offset form resolves
/// through the shared `resolve_bg_offset` slack math. Box 100×40, image
/// 20×20 under `object-fit: none` (intrinsic), position
/// `right 10pt bottom 5pt`:
///   slack_x = 100 − 20 = 80, right 10pt → dst_x = 80 − 10 = 70.
///   slack_y =  40 − 20 = 20, bottom 5pt → dst_y = 20 − 5 = 15.
#[test]
fn object_position_edge_offset_resolves_against_slack() {
    use crate::assemble::resolve_object_fit;
    use otisk_style::computed::style::{BackgroundLength, BackgroundPosition};
    use otisk_style::css::property::ObjectFitValue;
    let pos = BackgroundPosition {
        x: BackgroundLength::FarLength(10.0),
        y: BackgroundLength::FarLength(5.0),
    };
    let r = resolve_object_fit(0.0, 0.0, 100.0, 40.0, 20.0, 20.0, ObjectFitValue::None, pos);
    assert!(
        (r.dst_x - 70.0).abs() < 1e-3,
        "right 10pt → slack_x(80) − 10 = 70; got {}",
        r.dst_x
    );
    assert!(
        (r.dst_y - 15.0).abs() < 1e-3,
        "bottom 5pt → slack_y(20) − 5 = 15; got {}",
        r.dst_y
    );
}

/// `object-fit: cover` produces a destination rect larger than the content
/// box on the smaller-aspect axis and installs a clip path.
#[test]
fn object_fit_cover_overshoots_and_clips() {
    use crate::assemble::resolve_object_fit;
    use otisk_style::computed::style::{BackgroundLength, BackgroundPosition};
    use otisk_style::css::property::ObjectFitValue;
    let pos = BackgroundPosition {
        x: BackgroundLength::Percent(50.0),
        y: BackgroundLength::Percent(50.0),
    };
    let r = resolve_object_fit(0.0, 0.0, 100.0, 20.0, 4.0, 4.0, ObjectFitValue::Cover, pos);
    assert!((r.dst_w - 100.0).abs() < 1e-3, "cover dst_w = 100");
    assert!((r.dst_h - 100.0).abs() < 1e-3, "cover dst_h = 100");
    // Vertical centre: dy = (20 - 100) / 2 = -40.
    assert!((r.dst_y + 40.0).abs() < 1e-3, "cover dst_y = -40 (centred)");
    let clip = r.clip.expect("cover must request a clip");
    assert_eq!(clip, (0.0, 0.0, 100.0, 20.0));
}

// ---------------------------------------------------------------------------
// Issue 332 — `box-decoration-break: slice` at fragmentation (probe doc)
// ---------------------------------------------------------------------------

/// Issue 332 acceptance probe: a 1000pt bordered + filled block on A4
/// (content height ≈ 700pt) must slice its decorations at the page
/// boundary — page 1 shows the top border + side rails + background
/// down to the page-content bottom, page 2 shows side rails +
/// background + the bottom border. Pre-332 the full-height background
/// and border painted once on page 1 (running ~300pt past the content
/// area) and page 2 got nothing.
#[test]
fn issue_332_bordered_block_slices_across_page_break() {
    use super::fragment::{BorderFragment, RectFragment};
    use otisk_style::css::value::{Color, Rgb};

    let html = r#"<html><body><div class="probe"><p>x</p></div></body></html>"#;
    let css = "body { margin: 0; } \
               .probe { height: 1000pt; \
                        background-color: rgb(200, 10, 10); \
                        border: 3pt solid rgb(10, 10, 200); \
                        border-radius: 10pt; }";
    let doc = render_document(html, css, Margins::DEFAULT, 10);
    assert!(
        doc.pages.len() >= 2,
        "1000pt block must overflow A4 to a second page; got {} pages",
        doc.pages.len(),
    );

    let probe_fill = Color::Rgb(Rgb {
        r: 200,
        g: 10,
        b: 10,
        a: 255,
    });
    let rects = |page: usize| -> Vec<&RectFragment> {
        doc.pages[page]
            .fragments
            .iter()
            .filter_map(|f| match f {
                Fragment::Rect(r) if r.fill.as_ref() == Some(&probe_fill) => Some(r),
                _ => None,
            })
            .collect()
    };
    let borders = |page: usize| -> Vec<&BorderFragment> {
        doc.pages[page]
            .fragments
            .iter()
            .filter_map(|f| match f {
                Fragment::Border(b) => Some(b),
                _ => None,
            })
            .collect()
    };

    // --- Background: one slice per page, jointly covering 1000pt,
    //     neither slice painting past its page's content bottom.
    let (r0, r1) = (rects(0), rects(1));
    assert_eq!(r0.len(), 1, "page 0 must carry exactly one bg slice");
    assert_eq!(
        r1.len(),
        1,
        "page 1 must carry the continuation bg slice (pre-332 it had none)"
    );
    let (bg0, bg1) = (r0[0], r1[0]);
    let content_bottom = 841.8898 - Margins::DEFAULT.bottom;
    assert!(
        bg0.y + bg0.h <= content_bottom + 1e-2,
        "page-0 bg slice must not paint past the content area: y={} h={} bottom={}",
        bg0.y,
        bg0.h,
        content_bottom,
    );
    // `height: 1000pt` is the content height; the border-box the
    // decorations paint is 1000 + 2 * 3pt border = 1006pt.
    assert!(
        (bg0.h + bg1.h - 1006.0).abs() < 1e-2,
        "slices must jointly cover the border box: {} + {} != 1006",
        bg0.h,
        bg1.h,
    );
    // Corner retention: rounded top corners on page 0, rounded bottom
    // corners on page 1, square at the seam.
    assert!(bg0.radii.top_left.is_rounded() && !bg0.radii.bottom_left.is_rounded());
    assert!(bg1.radii.bottom_right.is_rounded() && !bg1.radii.top_right.is_rounded());

    // --- Border: top edge + rails on page 0 (no bottom), bottom edge
    //     + rails on page 1 (no top).
    let (b0, b1) = (borders(0), borders(1));
    assert_eq!(b0.len(), 1, "page 0 must carry exactly one border slice");
    assert_eq!(
        b1.len(),
        1,
        "page 1 must carry the continuation border slice (pre-332 it had none)"
    );
    let (top, bot) = (b0[0], b1[0]);
    assert!(top.edges.top.is_visible(), "page 0 keeps the top edge");
    assert!(
        top.edges.left.is_visible() && top.edges.right.is_visible(),
        "page 0 keeps the side rails"
    );
    assert!(
        !top.edges.bottom.is_visible(),
        "page 0 must NOT paint a bottom edge at the interior break"
    );
    assert!(
        top.y + top.h <= content_bottom + 1e-2,
        "page-0 border slice must stay inside the content area"
    );
    assert!(
        !bot.edges.top.is_visible(),
        "page 1 suppresses the top edge"
    );
    assert!(
        bot.edges.left.is_visible() && bot.edges.right.is_visible(),
        "page 1 keeps the side rails"
    );
    assert!(
        bot.edges.bottom.is_visible(),
        "page 1 keeps the bottom edge"
    );
    assert!(
        (top.h + bot.h - 1006.0).abs() < 1e-2,
        "border slices must jointly cover the border box: {} + {} != 1006",
        top.h,
        bot.h,
    );
}

/// Issue 332 — `box-decoration-break: clone` control: every fragment
/// paints all four edges and keeps all four rounded corners.
#[test]
fn issue_332_clone_repeats_edges_on_every_fragment() {
    let html = r#"<html><body><div class="probe"><p>x</p></div></body></html>"#;
    let css = "body { margin: 0; } \
               .probe { height: 1000pt; \
                        box-decoration-break: clone; \
                        background-color: rgb(200, 10, 10); \
                        border: 3pt solid rgb(10, 10, 200); \
                        border-radius: 10pt; }";
    let doc = render_document(html, css, Margins::DEFAULT, 10);
    assert!(doc.pages.len() >= 2);
    for (page, p) in doc.pages[..2].iter().enumerate() {
        let border = p
            .fragments
            .iter()
            .find_map(|f| match f {
                Fragment::Border(b) => Some(b),
                _ => None,
            })
            .unwrap_or_else(|| panic!("page {page} must carry a border slice"));
        assert!(
            border.edges.top.is_visible()
                && border.edges.right.is_visible()
                && border.edges.bottom.is_visible()
                && border.edges.left.is_visible(),
            "clone: page {page} must paint all four edges"
        );
        assert!(
            border.radii.top_left.is_rounded() && border.radii.bottom_right.is_rounded(),
            "clone: page {page} must keep all rounded corners"
        );
    }
}

// ---------------------------------------------------------------------------
// Issue 339 — inline-block background / border decoration emit.
//
// The audit probe (`display: inline-block; width: 60pt; padding: 12pt;
// border: 3pt`) must produce ONE `Fragment::Rect` (background) + ONE
// `Fragment::Border` at the placed 90×46.344pt outer rect, pushed
// BEFORE the line's glyphs (painter's algorithm), with the interior
// glyphs starting 15pt inside the rect's left edge. Undecorated
// inline-blocks must emit no decoration fragments at all.
// ---------------------------------------------------------------------------

/// Probe paragraph: explicit-width inline-block with padding, border,
/// and background on a one-line paragraph.
const ISSUE_339_DECORATED: (&str, &str) = (
    "<p>mm <span class=\"ib\">xq</span> tail</p>",
    "p { font-size: 12pt; } \
     .ib { display: inline-block; width: 60pt; padding: 12pt; \
           border: 3pt solid #40c040; background-color: #e0ffe0; }",
);

#[test]
fn issue_339_inline_block_emits_background_rect_and_border() {
    let (html, css) = ISSUE_339_DECORATED;
    let page = render(html, css, Margins::DEFAULT);

    let rects: Vec<(usize, &super::fragment::RectFragment)> = page
        .fragments
        .iter()
        .enumerate()
        .filter_map(|(i, f)| match f {
            Fragment::Rect(r) => Some((i, r)),
            _ => None,
        })
        .collect();
    assert_eq!(
        rects.len(),
        1,
        "exactly one background rect for the decorated inline-block"
    );
    let (rect_idx, rect) = rects[0];
    assert!(
        (rect.w - 90.0).abs() < 1e-3,
        "background rect spans the 90pt border-box; got {}",
        rect.w
    );
    let expected_h = (1069.0 + 293.0) / 1000.0 * 12.0 + 30.0; // 46.344
    assert!(
        (rect.h - expected_h).abs() < 1e-3,
        "background rect height must be the outer height ({expected_h}); got {}",
        rect.h
    );
    match rect.fill.as_ref() {
        Some(otisk_style::css::value::Color::Rgb(rgb)) => {
            assert_eq!((rgb.r, rgb.g, rgb.b), (0xe0, 0xff, 0xe0));
        }
        other => panic!("background fill must be the declared #e0ffe0; got {other:?}"),
    }

    let borders: Vec<(usize, &super::fragment::BorderFragment)> = page
        .fragments
        .iter()
        .enumerate()
        .filter_map(|(i, f)| match f {
            Fragment::Border(b) => Some((i, b)),
            _ => None,
        })
        .collect();
    assert_eq!(
        borders.len(),
        1,
        "exactly one border fragment for the decorated inline-block"
    );
    let (border_idx, border) = borders[0];
    for (side, edge) in [
        ("top", &border.edges.top),
        ("right", &border.edges.right),
        ("bottom", &border.edges.bottom),
        ("left", &border.edges.left),
    ] {
        assert!(edge.is_visible(), "{side} edge must be visible");
        assert!(
            (edge.width - 3.0).abs() < 1e-4,
            "{side} edge must be 3pt; got {}",
            edge.width
        );
    }
    // Border traces the same outer rect as the background.
    assert!(
        (border.x - rect.x).abs() < 1e-4
            && (border.y - rect.y).abs() < 1e-4
            && (border.w - rect.w).abs() < 1e-4
            && (border.h - rect.h).abs() < 1e-4,
        "border must trace the background's outer rect"
    );

    // Painter's algorithm: decoration is pushed before the line's
    // glyphs so the interior text paints on top.
    let first_glyph_idx = page
        .fragments
        .iter()
        .position(|f| matches!(f, Fragment::Glyph(_)))
        .expect("page must carry glyphs");
    assert!(
        rect_idx < first_glyph_idx && border_idx < first_glyph_idx,
        "decoration (rect {rect_idx}, border {border_idx}) must paint \
         under the glyphs (first at {first_glyph_idx})"
    );

    // Interior inset: the first interior glyph ('x') starts
    // border.left + padding.left = 15pt inside the rect's left edge.
    let interior = glyphs(&page)
        .into_iter()
        .find(|g| g.glyph.codepoint == Some(u32::from('x')))
        .expect("interior text must shape");
    assert!(
        (interior.x - (rect.x + 15.0)).abs() < 1e-3,
        "first interior glyph must start 15pt inside the box ({} + 15); got {}",
        rect.x,
        interior.x
    );
}

/// Zero-padding / zero-border / no-background control: the inline-block
/// reserves its bare 60pt advance and the page carries NO decoration
/// fragments (the pre-339 fragment stream).
#[test]
fn issue_339_undecorated_inline_block_emits_no_decoration_fragments() {
    let html = "<p>mm <span class=\"ib\">xq</span> tail</p>";
    let css = "p { font-size: 12pt; } .ib { display: inline-block; width: 60pt; }";
    let page = render(html, css, Margins::DEFAULT);

    let rects = page
        .fragments
        .iter()
        .filter(|f| matches!(f, Fragment::Rect(_)))
        .count();
    let borders = page
        .fragments
        .iter()
        .filter(|f| matches!(f, Fragment::Border(_)))
        .count();
    assert_eq!(
        (rects, borders),
        (0, 0),
        "an undecorated inline-block must add no Rect/Border fragments"
    );
}

/// Issue 391 — a MULTI-WORD `width: auto` (shrink-to-fit) inline-block
/// must STILL paint its decoration. This is the exact shape of the
/// `border_inline_block` / `padding_inline_block` / `margin_inline_block`
/// fixtures: `<span class="chip">bordered inline-block</span>` with a
/// border + padding + background but NO declared `width`. The interior
/// is several words wide, so the box sizes to its multi-word max-content
/// extent (CSS 2.1 §10.3.9), but it remains an atomic inline-level box
/// (CSS 2.1 §9.2.4) and so must emit ONE background `Fragment::Rect` and
/// ONE `Fragment::Border` at its placed outer rect — the assertion that
/// pins the "decoration must not vanish for multi-word auto-width
/// inline-blocks" guarantee. (The three committed goldens had been
/// regenerated in the pre-391 *dissolved* state — plain text, space
/// reserved, no box — and this test is the programmatic guard that the
/// rendered fragment stream is the decorated one.)
#[test]
fn issue_391_multi_word_auto_width_inline_block_paints_decoration() {
    // No `width` → shrink-to-fit; multi-word interior so the box sizes
    // to its max-content (the regime the stale goldens dissolved).
    let html = "<p>Around a <span class=\"chip\">bordered inline-block</span> on the line.</p>";
    let css = "p { font-size: 12pt; } \
               .chip { display: inline-block; border: 2pt solid #406080; \
                       padding: 2pt 6pt; background-color: #f0f4f8; }";
    let page = render(html, css, Margins::DEFAULT);

    // ONE background rect, carrying the declared #f0f4f8 fill.
    let rects: Vec<&super::fragment::RectFragment> = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Rect(r) => Some(r),
            _ => None,
        })
        .collect();
    assert_eq!(
        rects.len(),
        1,
        "a multi-word auto-width inline-block must emit exactly one \
         background Rect (decoration must not dissolve)"
    );
    let rect = rects[0];
    match rect.fill.as_ref() {
        Some(otisk_style::css::value::Color::Rgb(rgb)) => {
            assert_eq!(
                (rgb.r, rgb.g, rgb.b),
                (0xf0, 0xf4, 0xf8),
                "background fill must be the declared #f0f4f8"
            );
        }
        other => panic!("background fill must be the declared #f0f4f8; got {other:?}"),
    }
    // The box is wider than a single word — it sized to the multi-word
    // max-content extent, not a single shrunk cluster.
    assert!(
        rect.w > 40.0,
        "shrink-to-fit box must span the multi-word interior; got w={}",
        rect.w
    );

    // ONE border, tracing the same outer rect, every edge the declared
    // 2pt solid.
    let borders: Vec<&super::fragment::BorderFragment> = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Border(b) => Some(b),
            _ => None,
        })
        .collect();
    assert_eq!(
        borders.len(),
        1,
        "a multi-word auto-width inline-block must emit exactly one Border"
    );
    let border = borders[0];
    for (side, edge) in [
        ("top", &border.edges.top),
        ("right", &border.edges.right),
        ("bottom", &border.edges.bottom),
        ("left", &border.edges.left),
    ] {
        assert!(edge.is_visible(), "{side} edge must be visible");
        assert!(
            (edge.width - 2.0).abs() < 1e-4,
            "{side} edge must be the declared 2pt; got {}",
            edge.width
        );
    }
    assert!(
        (border.x - rect.x).abs() < 1e-4
            && (border.y - rect.y).abs() < 1e-4
            && (border.w - rect.w).abs() < 1e-4
            && (border.h - rect.h).abs() < 1e-4,
        "border must trace the background's outer rect"
    );
}

/// Background-only (no border) and border-only (no background) badges
/// emit exactly the matching decoration fragment — the two emits are
/// gated independently on the box's own style.
#[test]
fn issue_339_decoration_emits_are_independently_gated() {
    let html = "<p>mm <span class=\"ib\">xq</span> tail</p>";
    let bg_only = "p { font-size: 12pt; } \
                   .ib { display: inline-block; width: 60pt; padding: 12pt; \
                         background-color: #e0ffe0; }";
    let page = render(html, bg_only, Margins::DEFAULT);
    let rects = page
        .fragments
        .iter()
        .filter(|f| matches!(f, Fragment::Rect(_)))
        .count();
    let borders = page
        .fragments
        .iter()
        .filter(|f| matches!(f, Fragment::Border(_)))
        .count();
    assert_eq!(
        (rects, borders),
        (1, 0),
        "background-only badge: one Rect, no Border"
    );

    let border_only = "p { font-size: 12pt; } \
                       .ib { display: inline-block; width: 60pt; padding: 12pt; \
                             border: 3pt solid #406080; }";
    let page = render(html, border_only, Margins::DEFAULT);
    let rects = page
        .fragments
        .iter()
        .filter(|f| matches!(f, Fragment::Rect(_)))
        .count();
    let borders = page
        .fragments
        .iter()
        .filter(|f| matches!(f, Fragment::Border(_)))
        .count();
    assert_eq!(
        (rects, borders),
        (0, 1),
        "border-only badge: no Rect, one Border"
    );
}

// ---------------------------------------------------------------------------
// Issue 382 — inline span background / border boxes, painted per line
// fragment (CSS 2.1 §10.6.1). A `<span style="background:…; border:…">`
// emits one `Fragment::Rect` (background) + one `Fragment::Border` per
// line fragment it crosses, pushed BEFORE the line's glyphs (paint order
// background → border → text). `box-decoration-break: slice` keeps the
// left border rail on the first fragment, the right on the last.
// Undecorated spans emit nothing (the WASM-parity contract).
// ---------------------------------------------------------------------------

/// A single-line decorated span emits exactly one background `Fragment::
/// Rect` + one `Fragment::Border` with all four edges visible at the
/// declared width, both pushed before the line's glyphs.
#[test]
fn issue_382_single_line_span_emits_rect_and_four_edge_border() {
    let html = "<p>aa <span class=\"hl\">bbb</span> cc</p>";
    let css = "p { font-size: 12pt; } \
               .hl { background-color: #ffff00; border: 1pt solid #ff0000; }";
    let page = render(html, css, Margins::DEFAULT);

    let rects: Vec<(usize, &super::fragment::RectFragment)> = page
        .fragments
        .iter()
        .enumerate()
        .filter_map(|(i, f)| match f {
            Fragment::Rect(r) => Some((i, r)),
            _ => None,
        })
        .collect();
    assert_eq!(rects.len(), 1, "exactly one background rect for the span");
    let (rect_idx, rect) = rects[0];
    match rect.fill.as_ref() {
        Some(otisk_style::css::value::Color::Rgb(rgb)) => {
            assert_eq!((rgb.r, rgb.g, rgb.b), (0xff, 0xff, 0x00));
        }
        other => panic!("background fill must be the declared #ffff00; got {other:?}"),
    }
    // Height = span content area (ascent + descent) at 12pt, no padding.
    let expected_h = (1069.0 + 293.0) / 1000.0 * 12.0; // 16.344
    assert!(
        (rect.h - expected_h).abs() < 1e-3,
        "background rect height must be the span content area ({expected_h}); got {}",
        rect.h
    );

    let borders: Vec<(usize, &super::fragment::BorderFragment)> = page
        .fragments
        .iter()
        .enumerate()
        .filter_map(|(i, f)| match f {
            Fragment::Border(b) => Some((i, b)),
            _ => None,
        })
        .collect();
    assert_eq!(borders.len(), 1, "exactly one border fragment for the span");
    let (border_idx, border) = borders[0];
    for (side, edge) in [
        ("top", &border.edges.top),
        ("right", &border.edges.right),
        ("bottom", &border.edges.bottom),
        ("left", &border.edges.left),
    ] {
        assert!(
            edge.is_visible(),
            "{side} edge must be visible on a single-line span"
        );
        assert!(
            (edge.width - 1.0).abs() < 1e-4,
            "{side} edge must be the declared 1pt; got {}",
            edge.width
        );
    }
    // The border traces the same rect as the background.
    assert!(
        (border.x - rect.x).abs() < 1e-4
            && (border.y - rect.y).abs() < 1e-4
            && (border.w - rect.w).abs() < 1e-4
            && (border.h - rect.h).abs() < 1e-4,
        "border must trace the background rect"
    );

    // Painter's algorithm: decoration before the glyphs.
    let first_glyph_idx = page
        .fragments
        .iter()
        .position(|f| matches!(f, Fragment::Glyph(_)))
        .expect("page must carry glyphs");
    assert!(
        rect_idx < first_glyph_idx && border_idx < first_glyph_idx,
        "span decoration (rect {rect_idx}, border {border_idx}) must paint \
         under the glyphs (first glyph at {first_glyph_idx})"
    );
}

/// A span that wraps across lines emits one background rect per line and
/// the side border rails only at the ends: the FIRST line's border keeps
/// its left edge (right suppressed), the LAST line's keeps its right edge
/// (left suppressed), interior lines suppress both — `box-decoration-
/// break: slice` (the initial value).
#[test]
fn issue_382_multi_line_span_side_borders_only_at_ends() {
    let html = "<p><span class=\"hl\">alpha beta gamma delta epsilon zeta eta</span></p>";
    let css = "p { font-size: 12pt; width: 120pt; } \
               .hl { background-color: #ffff00; border: 1pt solid #ff0000; }";
    let page = render(html, css, Margins::DEFAULT);

    let rects = page
        .fragments
        .iter()
        .filter(|f| matches!(f, Fragment::Rect(_)))
        .count();
    let borders: Vec<&super::fragment::BorderFragment> = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Border(b) => Some(b),
            _ => None,
        })
        .collect();
    assert!(
        rects >= 2,
        "a wrapped span emits one background rect per line; got {rects}"
    );
    assert_eq!(
        borders.len(),
        rects,
        "one border fragment per line (same count as rects)"
    );
    // Exactly one border keeps a visible LEFT edge, exactly one keeps a
    // visible RIGHT edge (the span's true first / last fragments). Top
    // and bottom rails paint on every fragment.
    let left_visible = borders.iter().filter(|b| b.edges.left.is_visible()).count();
    let right_visible = borders
        .iter()
        .filter(|b| b.edges.right.is_visible())
        .count();
    assert_eq!(left_visible, 1, "left rail paints on exactly one fragment");
    assert_eq!(
        right_visible, 1,
        "right rail paints on exactly one fragment"
    );
    for b in &borders {
        assert!(
            b.edges.top.is_visible() && b.edges.bottom.is_visible(),
            "top + bottom rails paint on every fragment"
        );
    }
}

/// Nested decorated spans: the outer span's decoration is emitted BEFORE
/// the inner span's (document order on the line), so the inner paints
/// over the outer (painter's algorithm). Both backgrounds appear, both
/// before the glyphs.
#[test]
fn issue_382_nested_spans_outer_decoration_emitted_first() {
    let html = "<p>x <span class=\"out\">aa <span class=\"in\">bb</span> cc</span> y</p>";
    let css = "p { font-size: 12pt; } \
               .out { background-color: #ffff00; } \
               .in { background-color: #00ffff; }";
    let page = render(html, css, Margins::DEFAULT);

    let outer_idx = page.fragments.iter().position(|f| {
        matches!(f, Fragment::Rect(r)
            if matches!(r.fill.as_ref(),
                Some(otisk_style::css::value::Color::Rgb(rgb))
                    if (rgb.r, rgb.g, rgb.b) == (0xff, 0xff, 0x00)))
    });
    let inner_idx = page.fragments.iter().position(|f| {
        matches!(f, Fragment::Rect(r)
            if matches!(r.fill.as_ref(),
                Some(otisk_style::css::value::Color::Rgb(rgb))
                    if (rgb.r, rgb.g, rgb.b) == (0x00, 0xff, 0xff)))
    });
    let outer_idx = outer_idx.expect("outer span background rect must be emitted");
    let inner_idx = inner_idx.expect("inner span background rect must be emitted");
    assert!(
        outer_idx < inner_idx,
        "outer span decoration ({outer_idx}) must be emitted before the \
         inner ({inner_idx}) so the inner paints over it"
    );
    let first_glyph_idx = page
        .fragments
        .iter()
        .position(|f| matches!(f, Fragment::Glyph(_)))
        .expect("page must carry glyphs");
    assert!(
        inner_idx < first_glyph_idx,
        "both span backgrounds must paint under the glyphs"
    );
}

/// An undecorated span (colour only, no background / border) adds NO
/// Rect / Border fragments — the fragment stream is identical to a plain
/// paragraph (the WASM-parity contract; no fragment-count regression).
#[test]
fn issue_382_undecorated_span_emits_no_decoration_fragments() {
    let with_span = render(
        "<p>aa <span class=\"plain\">bbb</span> cc</p>",
        "p { font-size: 12pt; } .plain { color: #ff0000; }",
        Margins::DEFAULT,
    );
    let rects = with_span
        .fragments
        .iter()
        .filter(|f| matches!(f, Fragment::Rect(_)))
        .count();
    let borders = with_span
        .fragments
        .iter()
        .filter(|f| matches!(f, Fragment::Border(_)))
        .count();
    assert_eq!(
        (rects, borders),
        (0, 0),
        "an undecorated span must add no Rect/Border fragments"
    );
}

// ---------------------------------------------------------------------------
// Per-line highlight strips: rounded corners per line fragment, and
// `-gs-inline-decoration-layer: block` painting every strip of a block
// under all of its text.
// ---------------------------------------------------------------------------

/// A headline set in one highlighted span that wraps onto several lines.
const STRIP_HTML: &str = "<p><span class=\"hl\">alpha beta gamma delta epsilon zeta eta \
                          theta iota kappa lambda</span></p>";

/// The background rects of `page`, in paint order.
fn background_rects(page: &super::Page) -> Vec<&super::fragment::RectFragment> {
    page.fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Rect(r) => Some(r),
            _ => None,
        })
        .collect()
}

/// `[top_left, top_right, bottom_right, bottom_left]` x-radii.
fn corner_rx(r: &super::fragment::RectFragment) -> [f32; 4] {
    [
        r.radii.top_left.rx,
        r.radii.top_right.rx,
        r.radii.bottom_right.rx,
        r.radii.bottom_left.rx,
    ]
}

/// Under `slice` (the initial value) a wrapped span rounds only its own
/// ends: the left corners on the first line, the right corners on the
/// last, nothing in between.
#[test]
fn line_highlight_slice_rounds_only_the_span_ends() {
    let css = "p { font-size: 12pt; width: 120pt; } \
               .hl { background-color: #ffff00; border-radius: 4pt; }";
    let page = render(STRIP_HTML, css, Margins::DEFAULT);
    let rects = background_rects(&page);
    assert!(rects.len() >= 3, "the span wraps onto 3+ lines");
    assert_eq!(corner_rx(rects[0]), [4.0, 0.0, 0.0, 4.0], "first line");
    for r in &rects[1..rects.len() - 1] {
        assert_eq!(corner_rx(r), [0.0; 4], "interior line");
    }
    assert_eq!(
        corner_rx(rects[rects.len() - 1]),
        [0.0, 4.0, 4.0, 0.0],
        "last line"
    );
}

/// Under `clone` every line's strip is a whole box with four rounded
/// corners.
#[test]
fn line_highlight_clone_rounds_every_line() {
    let css = "p { font-size: 12pt; width: 120pt; } \
               .hl { background-color: #ffff00; border-radius: 4pt; \
                     padding: 2pt 6pt; box-decoration-break: clone; }";
    let page = render(STRIP_HTML, css, Margins::DEFAULT);
    let rects = background_rects(&page);
    assert!(rects.len() >= 3);
    for r in &rects {
        assert_eq!(corner_rx(r), [4.0; 4]);
    }
}

/// A radius larger than the strip is clamped to each strip's own box
/// (`clamp_radii_to_box`), so corners never cross into each other.
#[test]
fn line_highlight_radius_clamps_to_each_strip() {
    let css = "p { font-size: 12pt; width: 120pt; } \
               .hl { background-color: #ffff00; border-radius: 100pt; \
                     box-decoration-break: clone; }";
    let page = render(STRIP_HTML, css, Margins::DEFAULT);
    for r in background_rects(&page) {
        for c in [
            r.radii.top_left,
            r.radii.top_right,
            r.radii.bottom_right,
            r.radii.bottom_left,
        ] {
            assert!(
                c.rx > 0.0 && c.rx <= r.w / 2.0 + 1e-3,
                "rx {} on {}",
                c.rx,
                r.w
            );
            assert!(
                c.ry > 0.0 && c.ry <= r.h / 2.0 + 1e-3,
                "ry {} on {}",
                c.ry,
                r.h
            );
        }
    }
}

/// Index of the first glyph and of the last background rect in paint
/// order.
fn first_glyph_and_last_rect(page: &super::Page) -> (usize, usize) {
    let first_glyph = page
        .fragments
        .iter()
        .position(|f| matches!(f, Fragment::Glyph(_)))
        .expect("page must carry glyphs");
    let last_rect = page
        .fragments
        .iter()
        .rposition(|f| matches!(f, Fragment::Rect(_)))
        .expect("page must carry strips");
    (first_glyph, last_rect)
}

/// The default (`line`, CSS order) paints each line's strip right before
/// that line's text, so the second strip follows the first line's
/// glyphs. `-gs-inline-decoration-layer: block` paints every strip
/// first, and the glyphs keep their order after them.
#[test]
fn line_highlight_block_layer_paints_every_strip_under_the_text() {
    let base = "p { font-size: 12pt; width: 120pt; } \
                .hl { background-color: #ffff00; padding: 6pt 4pt; \
                      box-decoration-break: clone; }";
    let per_line = render(STRIP_HTML, base, Margins::DEFAULT);
    let (first_glyph, last_rect) = first_glyph_and_last_rect(&per_line);
    assert!(
        last_rect > first_glyph,
        "`line` interleaves strips and text"
    );

    let css = format!("{base} p {{ -gs-inline-decoration-layer: block; }}");
    let under = render(STRIP_HTML, &css, Margins::DEFAULT);
    let (first_glyph, last_rect) = first_glyph_and_last_rect(&under);
    assert!(
        last_rect < first_glyph,
        "`block` paints every strip (last at {last_rect}) before the first \
         glyph ({first_glyph})"
    );
    // Same fragments, only reordered: the strips and the glyph sequence
    // are what `line` produced.
    assert_eq!(under.fragments.len(), per_line.fragments.len());
    let glyphs = |p: &super::Page| {
        p.fragments
            .iter()
            .filter_map(|f| match f {
                Fragment::Glyph(g) => Some((g.x, g.y)),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(glyphs(&under), glyphs(&per_line));
    let strips = |p: &super::Page| {
        background_rects(p)
            .iter()
            .map(|r| (r.x, r.y, r.w, r.h))
            .collect::<Vec<_>>()
    };
    assert_eq!(strips(&under), strips(&per_line));
}

/// The same holds for text in a table cell.
#[test]
fn line_highlight_block_layer_in_a_table_cell() {
    let html = format!("<table><tr><td>{STRIP_HTML}</td></tr></table>");
    let css = "td { font-size: 12pt; -gs-inline-decoration-layer: block; } \
               p { width: 120pt; } \
               .hl { background-color: #ffff00; padding: 6pt 4pt; \
                     box-decoration-break: clone; }";
    let page = render(&html, css, Margins::DEFAULT);
    let (first_glyph, last_rect) = first_glyph_and_last_rect(&page);
    let strips = background_rects(&page);
    assert!(
        strips.len() >= 3,
        "{:?}",
        strips
            .iter()
            .map(|r| (r.x, r.y, r.w, r.h))
            .collect::<Vec<_>>()
    );
    assert!(last_rect < first_glyph);
}

// ---------------------------------------------------------------------------
// Issue 343 — intra-stage assembler deadline + footnote-reservation driver.
// ---------------------------------------------------------------------------
//
// `run_reservation_passes` is the extracted Issue 292 fixed-point loop;
// driving it with synthetic `paginate` / `measure` closures pins all
// three terminations (fixed point, 2-cycle resolution, the `!settled`
// over-reserving fallback that was previously only observable through a
// debug `eprintln!`) plus the Issue 343 deadline abort — all without a
// wall clock (the 0-second deadline is expired by construction, the
// huge one can never expire within a test's lifetime).

/// Stable fixed point: pass 1's flow needs exactly what it was
/// paginated against (zero), so the driver settles immediately with
/// **zero** re-pagination calls — pinning that the Issue 343 extraction
/// kept the no-behaviour-change contract for the common stable case.
#[test]
fn issue_343_reservation_fixed_point_settles_without_repagination() {
    use super::assemble::{run_reservation_passes, ReservationOutcome};
    let mut paginate_calls: Vec<Vec<f32>> = Vec::new();
    let (state, outcome) = run_reservation_passes(
        vec![0.0_f32],
        None,
        |r: &[f32]| {
            paginate_calls.push(r.to_vec());
            r.to_vec()
        },
        |_s: &Vec<f32>| Ok(Vec::new()),
    )
    .expect("no deadline => the driver cannot time out");
    assert_eq!(outcome, ReservationOutcome::FixedPoint);
    assert_eq!(state, vec![0.0_f32], "pass-1 state must survive verbatim");
    assert!(
        paginate_calls.is_empty(),
        "a stable fixed point must not re-paginate; got {paginate_calls:?}"
    );
}

/// The classic footnote-near-boundary ping-pong: measuring the flow
/// paginated against A demands B, and the flow paginated against B
/// demands A again. The 2-cycle detector must catch the revisit and
/// resolve deterministically by re-paginating once against the
/// element-wise max of the two cycle endpoints.
#[test]
fn issue_343_reservation_two_cycle_resolves_to_elementwise_max() {
    use super::assemble::{run_reservation_passes, ReservationOutcome};
    const A: f32 = 24.0;
    const B: f32 = 10.0;
    let mut paginate_calls: Vec<Vec<f32>> = Vec::new();
    let (state, outcome) = run_reservation_passes(
        Vec::new(),
        None,
        |r: &[f32]| {
            paginate_calls.push(r.to_vec());
            r.to_vec()
        },
        // Scripted ping-pong: zero-reservation flow needs A; the
        // A-reserved flow needs B; the B-reserved flow needs A again.
        |s: &Vec<f32>| {
            Ok(match s.first() {
                None => vec![A],
                Some(&v) if (v - A).abs() < 0.1 => vec![B],
                Some(_) => vec![A],
            })
        },
    )
    .expect("no deadline => the driver cannot time out");
    assert_eq!(outcome, ReservationOutcome::TwoCycleResolved);
    // paginate(A), paginate(B), then the resolution pass against
    // max(A, B) = A — exactly three re-paginations, in that order.
    assert_eq!(
        paginate_calls,
        vec![vec![A], vec![B], vec![A]],
        "2-cycle resolution must re-paginate against the element-wise max once"
    );
    assert_eq!(state, vec![A], "final flow must be the max-reserved one");
}

/// Drift that never revisits a state (needed grows every pass) must
/// exhaust `MAX_RESERVATION_PASSES` and take the `!settled` fallback:
/// one final re-pagination against the element-wise max of the last
/// `(reserved, needed)` pair, reported as `Unsettled` (pre-343 this
/// path was only observable via a debug `eprintln!`).
#[test]
fn issue_343_reservation_unsettled_falls_back_to_over_reservation() {
    use super::assemble::{run_reservation_passes, ReservationOutcome, MAX_RESERVATION_PASSES};
    let mut measure_calls = 0_usize;
    let mut paginate_calls: Vec<Vec<f32>> = Vec::new();
    let (state, outcome) = run_reservation_passes(
        Vec::new(),
        None,
        |r: &[f32]| {
            paginate_calls.push(r.to_vec());
            r.to_vec()
        },
        // Monotone drift: 10, 20, 30, … — never equal (within the
        // 0.5pt epsilon) to either the current or the previous
        // reservation, so neither detector can fire.
        |_s: &Vec<f32>| {
            measure_calls += 1;
            Ok(vec![10.0 * measure_calls as f32])
        },
    )
    .expect("no deadline => the driver cannot time out");
    assert_eq!(outcome, ReservationOutcome::Unsettled);
    // One measure before the loop + one per pass.
    assert_eq!(measure_calls, MAX_RESERVATION_PASSES + 1);
    // One paginate per pass + the final over-reserving fallback, which
    // must use max(last reserved, last needed) = the last measure.
    assert_eq!(paginate_calls.len(), MAX_RESERVATION_PASSES + 1);
    let expected_fallback = vec![10.0 * (MAX_RESERVATION_PASSES + 1) as f32];
    assert_eq!(
        paginate_calls.last(),
        Some(&expected_fallback),
        "fallback must over-reserve with the element-wise max"
    );
    assert_eq!(state, expected_fallback);
}

/// Issue 343 — an already-expired deadline (0-second budget, expired by
/// construction: whole-seconds comparison `0 >= 0`) aborts the
/// reservation passes deterministically, with no sleeps and no
/// wall-clock-dependent assertion. A `u64::MAX` budget never expires.
#[test]
fn issue_343_expired_deadline_aborts_reservation_passes() {
    use super::assemble::{run_reservation_passes, AssembleDeadline};
    let expired = AssembleDeadline::new(0);
    assert!(
        expired.expired(),
        "a 0-second budget is expired on construction"
    );
    let generous = AssembleDeadline::new(u64::MAX);
    assert!(!generous.expired(), "a u64::MAX budget can never expire");

    let mut paginate_calls = 0_usize;
    let err = run_reservation_passes(
        Vec::new(),
        Some(&expired),
        |r: &[f32]| {
            paginate_calls += 1;
            r.to_vec()
        },
        |_s: &Vec<f32>| Ok(vec![10.0]),
    )
    .expect_err("an expired deadline must abort the reservation loop");
    assert_eq!(err.max_seconds, 0);
    assert_eq!(
        paginate_calls, 0,
        "the pass-head guard must fire before any re-pagination"
    );
    // The pipeline surfaces the timeout through `Display`; pin the
    // canonical `check_time` wording so both guards emit one diagnostic.
    assert_eq!(
        err.to_string(),
        format!(
            "render took {}s, exceeds configured max_render_seconds 0",
            err.elapsed_secs
        )
    );

    // The same loop under the never-expiring deadline behaves exactly
    // like the no-deadline run (pure guard insertion).
    let (_state, outcome) = run_reservation_passes(
        Vec::new(),
        Some(&generous),
        |r: &[f32]| r.to_vec(),
        |s: &Vec<f32>| Ok(if s.is_empty() { vec![10.0] } else { s.clone() }),
    )
    .expect("a generous deadline must not abort");
    assert_eq!(outcome, super::assemble::ReservationOutcome::FixedPoint);
}

/// `reservations_match` / `elementwise_max` treat missing trailing
/// entries as `0.0` and compare within the 0.5pt epsilon — the
/// length-mismatch semantics the 2-cycle detector relies on when a
/// pass adds or removes a page.
#[test]
fn issue_343_reservation_vector_helpers_handle_length_mismatch() {
    use super::assemble::{elementwise_max, reservations_match};
    // Equal within epsilon, including a missing-vs-zero tail.
    assert!(reservations_match(&[10.0, 0.4], &[10.3]));
    // Beyond epsilon — either in a shared slot or in a tail.
    assert!(!reservations_match(&[10.0], &[11.0]));
    assert!(!reservations_match(&[10.0, 2.0], &[10.0]));
    assert!(reservations_match(&[], &[]));
    // Element-wise max pads the shorter vector with zeros.
    assert_eq!(elementwise_max(&[1.0, 5.0], &[3.0]), vec![3.0, 5.0]);
    assert_eq!(elementwise_max(&[], &[2.0]), vec![2.0]);
}

// ---------------------------------------------------------------------------
// Issue 351 — an absolutely positioned element mid-paragraph must not
// split the inline run: "text … more text" renders as ONE line while the
// abs element still resolves its insets against the containing block
// (Prince parity: "incorrect paragraph breaks caused by absolutely
// positioned blocks inside inline content"). Pre-fix the blockified abs
// box terminated the inline run in `box_tree::anon::wrap_inline_runs`,
// producing two anonymous blocks → two IFCs → a visible paragraph break.
// ---------------------------------------------------------------------------

/// Shared assertion: the 12pt body glyphs sit on exactly ONE baseline
/// (one continuous line) and the 30pt abs "X" glyph is positioned at
/// the declared insets — `left: 200pt` from the relatively positioned
/// host at the page content origin, `top: 60pt` pushing it well below
/// the body baseline.
fn issue_351_assert_one_line_with_x_positioned(page: &super::Page) {
    let gs = glyphs(page);
    assert!(!gs.is_empty(), "fixture must emit glyphs");
    let body: Vec<_> = gs
        .iter()
        .copied()
        .filter(|g| g.glyph.font_size_pt < 20.0)
        .collect();
    assert!(!body.is_empty(), "body text must be emitted");
    // ONE continuous line: every body glyph shares the same line-top y.
    let min_y = body.iter().map(|g| g.y).fold(f32::INFINITY, f32::min);
    let max_y = body.iter().map(|g| g.y).fold(f32::NEG_INFINITY, f32::max);
    assert!(
        (max_y - min_y).abs() < 0.5,
        "Issue 351: 'text … more text' must lay out as ONE line — body \
         glyph line-tops span {min_y}..{max_y} (a >0.5pt spread means the \
         abs element split the paragraph)"
    );
    // The abs "X" glyph is still positioned: left:200pt resolves against
    // the position:relative host at x = margin.left + 200.
    let x_glyph = gs
        .iter()
        .copied()
        .find(|g| g.glyph.font_size_pt > 20.0)
        .expect("the 30pt abs 'X' glyph must be emitted");
    let expected_x = Margins::DEFAULT.left + 200.0;
    assert!(
        (x_glyph.x - expected_x).abs() < 2.0,
        "Issue 351: abs X must resolve left:200pt against the host \
         (expected x ≈ {expected_x}, got {})",
        x_glyph.x
    );
    // top:60pt puts the X's line-top well below the single body line.
    assert!(
        x_glyph.y > min_y + 20.0,
        "Issue 351: abs X (top:60pt) must sit below the body line \
         (X y = {}, body line y = {min_y})",
        x_glyph.y
    );
}

/// Variant 1 — abs `<span>` (blockified per Issue 248) mid-`<p>`.
#[test]
fn issue_351_abs_span_mid_paragraph_renders_one_line() {
    let page = render(
        r#"<p>text <span class="abs">X</span> more text</p>"#,
        "p { position: relative; margin: 0; font-size: 12pt; } \
         .abs { position: absolute; left: 200pt; top: 60pt; font-size: 30pt; }",
        Margins::DEFAULT,
    );
    issue_351_assert_one_line_with_x_positioned(&page);
}

/// Variant 2 — abs `<div>` mid-`<div>` (a natural `Box::Block` child;
/// no Issue 248 blockification involved).
#[test]
fn issue_351_abs_div_mid_div_renders_one_line() {
    let page = render(
        r#"<div class="host">text <div class="abs">X</div> more text</div>"#,
        ".host { position: relative; margin: 0; font-size: 12pt; } \
         .abs { position: absolute; left: 200pt; top: 60pt; font-size: 30pt; }",
        Margins::DEFAULT,
    );
    issue_351_assert_one_line_with_x_positioned(&page);
}

/// Variant 3 — abs `<span>` mid-`<div>` (blockified inline inside a
/// block-natural host).
#[test]
fn issue_351_abs_span_mid_div_renders_one_line() {
    let page = render(
        r#"<div class="host">text <span class="abs">X</span> more text</div>"#,
        ".host { position: relative; margin: 0; font-size: 12pt; } \
         .abs { position: absolute; left: 200pt; top: 60pt; font-size: 30pt; }",
        Margins::DEFAULT,
    );
    issue_351_assert_one_line_with_x_positioned(&page);
}

/// `<div>` inside `<p>` — the HTML parser (html5ever, per the HTML
/// spec's in-body insertion mode) auto-closes the `<p>` before the
/// `<div>`, so " more text" lands in a SEPARATE block container in the
/// DOM itself. The two-line rendering here is parser-mandated (Chrome
/// and Prince render it identically) — this variant tests the parser,
/// not the Issue 351 layout fix. We pin the abs X positioning and the
/// parser-driven split so the variant's behaviour is documented.
#[test]
fn issue_351_abs_div_mid_p_parser_foster_close_keeps_x_positioned() {
    let page = render(
        r#"<p>text <div class="abs">X</div> more text</p>"#,
        "p { margin: 0; font-size: 12pt; } body { position: relative; } \
         .abs { position: absolute; left: 200pt; top: 60pt; font-size: 30pt; }",
        Margins::DEFAULT,
    );
    let gs = glyphs(&page);
    // The abs X still resolves its insets.
    let x_glyph = gs
        .iter()
        .copied()
        .find(|g| g.glyph.font_size_pt > 20.0)
        .expect("the 30pt abs 'X' glyph must be emitted");
    assert!(
        x_glyph.x > 150.0,
        "Issue 351: abs X must honour left:200pt even via the parser \
         foster-close path (got x = {})",
        x_glyph.x
    );
    // Parser split: "text" (inside <p>) and "more text" (hoisted to
    // <body> by the parser) sit on TWO lines — DOM structure, not the
    // anon-wrap rule.
    let body: Vec<_> = gs
        .iter()
        .copied()
        .filter(|g| g.glyph.font_size_pt < 20.0)
        .collect();
    let min_y = body.iter().map(|g| g.y).fold(f32::INFINITY, f32::min);
    let max_y = body.iter().map(|g| g.y).fold(f32::NEG_INFINITY, f32::max);
    assert!(
        max_y - min_y > 0.5,
        "div-in-p is auto-closed by the HTML parser; the two text runs \
         live in different DOM blocks and must stay on two lines \
         (Chrome-identical); got a single baseline at y = {min_y}"
    );
}

/// Control — an IN-FLOW block mid-run still splits the paragraph into
/// two lines (CSS 2.1 §9.2.1.1 baseline behaviour is untouched).
#[test]
fn issue_351_in_flow_block_mid_div_still_renders_two_lines() {
    let page = render(
        r#"<div class="host">text <div class="ctrl">X</div> more text</div>"#,
        ".host { margin: 0; font-size: 12pt; } \
         .ctrl { font-size: 30pt; }",
        Margins::DEFAULT,
    );
    let gs = glyphs(&page);
    let body: Vec<_> = gs
        .iter()
        .copied()
        .filter(|g| g.glyph.font_size_pt < 20.0)
        .collect();
    assert!(!body.is_empty(), "body text must be emitted");
    let min_y = body.iter().map(|g| g.y).fold(f32::INFINITY, f32::min);
    let max_y = body.iter().map(|g| g.y).fold(f32::NEG_INFINITY, f32::max);
    assert!(
        max_y - min_y > 0.5,
        "control: an in-flow block between two text runs must still \
         split them onto separate lines (got one baseline at y = {min_y})"
    );
}

// ---------------------------------------------------------------------------
// Issue 352 — abs element inside an inline-block / relatively positioned
// inline is positioned (Prince 15 parity ×2). Pre-fix the inline walker
// treated the blockified abs box as transparent: its content rendered as
// in-flow inline TEXT at the source position — `left`/`top` ignored,
// background dropped — and `position: relative` on an inline was a
// geometric no-op (probes p1 / p2 / p2b in
// `.mine/audit-prince15/src/bin/positioning.rs`).
// ---------------------------------------------------------------------------

/// Find the first `Fragment::Rect` whose RGB fallback matches.
fn issue_352_rect_by_fill(
    page: &super::Page,
    rgb: (u8, u8, u8),
) -> Option<&super::fragment::RectFragment> {
    page.fragments.iter().find_map(|f| match f {
        Fragment::Rect(r) => {
            let fill = r.fill.as_ref()?.to_rgb_fallback();
            if (fill.r, fill.g, fill.b) == rgb {
                Some(r)
            } else {
                None
            }
        }
        _ => None,
    })
}

/// Probe p1 — abs child (`left:5pt; top:5pt`, red bg) inside a
/// `position: relative` inline-block. Pins:
///
///   * the abs box resolves against the inline-block's PADDING box at
///     its placed line position: red background rect at exactly
///     `(ib.x + 5, ib.y + 5)` (no padding/border on the probe IB, so
///     the padding box IS the outer box);
///   * the abs glyph paints at the resolved position, NOT in the line
///     flow (pre-fix it sat inline after "inside" ON the body
///     baseline);
///   * the abs child is OUT of the interior flow: the inline-block's
///     own rect keeps its single-line height (pre-fix the 20pt glyph
///     grew the interior to two lines' worth);
///   * the body text stays one line.
#[test]
fn issue_352_p1_abs_inside_inline_block_is_positioned_at_padding_box() {
    let page = render(
        r#"<p>before <span class="ib">inside<span class="abs">A</span></span> after</p>"#,
        "body { margin: 0; padding: 0; font-size: 10pt; } \
         p { margin: 0; } \
         .ib { display: inline-block; position: relative; width: 100pt; \
               background-color: rgb(220,220,0); } \
         .abs { position: absolute; left: 5pt; top: 5pt; font-size: 20pt; \
                background-color: rgb(255,0,0); }",
        Margins::DEFAULT,
    );
    let ib_rect = issue_352_rect_by_fill(&page, (220, 220, 0))
        .expect("the inline-block must paint its yellow background");
    let abs_rect = issue_352_rect_by_fill(&page, (255, 0, 0))
        .expect("Issue 352: the abs child's red background must be emitted");
    // Red rect at the IB padding-box origin + (5, 5).
    assert!(
        (abs_rect.x - (ib_rect.x + 5.0)).abs() < 0.1
            && (abs_rect.y - (ib_rect.y + 5.0)).abs() < 0.1,
        "Issue 352: abs bg must sit at IB padding-box origin + insets \
         (expected ({}, {}), got ({}, {}))",
        ib_rect.x + 5.0,
        ib_rect.y + 5.0,
        abs_rect.x,
        abs_rect.y
    );
    assert!(
        abs_rect.w > 0.0 && abs_rect.h > 0.0,
        "abs bg rect must have shrink-to-fit extent (got {}×{})",
        abs_rect.w,
        abs_rect.h
    );
    // The IB interior no longer contains the abs glyph: single-line
    // height (one 10pt line ≈ 13.6pt — well under the 20pt the abs
    // glyph would force).
    assert!(
        ib_rect.h < 15.0,
        "Issue 352: the abs child must be OUT of the IB's interior flow \
         (IB rect height {} suggests it still flows inline)",
        ib_rect.h
    );
    // Exactly one 20pt glyph, painted at the abs box's content origin
    // (no padding/border on .abs → the rect origin).
    let gs = glyphs(&page);
    let abs_glyphs: Vec<_> = gs
        .iter()
        .copied()
        .filter(|g| g.glyph.font_size_pt > 15.0)
        .collect();
    assert_eq!(
        abs_glyphs.len(),
        1,
        "exactly one 20pt abs glyph must be emitted"
    );
    let a = abs_glyphs[0];
    assert!(
        (a.x - abs_rect.x).abs() < 0.1 && (a.y - abs_rect.y).abs() < 0.1,
        "Issue 352: abs glyph must paint at the resolved abs position \
         (expected ({}, {}), got ({}, {}))",
        abs_rect.x,
        abs_rect.y,
        a.x,
        a.y
    );
    // Body text stays ONE line.
    let body: Vec<_> = gs
        .iter()
        .copied()
        .filter(|g| g.glyph.font_size_pt < 15.0)
        .collect();
    assert!(!body.is_empty(), "body text must be emitted");
    let min_y = body.iter().map(|g| g.y).fold(f32::INFINITY, f32::min);
    let max_y = body.iter().map(|g| g.y).fold(f32::NEG_INFINITY, f32::max);
    assert!(
        (max_y - min_y).abs() < 0.5,
        "body text must stay one line (line tops span {min_y}..{max_y})"
    );
}

/// Probe p2 — abs child (`left:0; top:20pt`, red bg) inside a
/// `position: relative` plain inline span. The abs box is taken OUT of
/// flow (pre-fix it rendered as inline text after "anchor") and is
/// positioned via the hoist path: today's containing-block
/// approximation is the host block (`<p>`) — the true line-box CB of
/// the relative inline span is the documented Issue 352 follow-up —
/// so the glyph lands at `(p_content_x + 0, p_content_top + 20)`.
#[test]
fn issue_352_p2_abs_inside_relative_inline_is_out_of_flow() {
    let page = render(
        r#"<p>before <span class="rel">anchor<span class="abs">A</span></span> after</p>"#,
        "body { margin: 0; padding: 0; font-size: 10pt; } \
         p { margin: 0; } \
         .rel { position: relative; } \
         .abs { position: absolute; left: 0; top: 20pt; font-size: 20pt; \
                background-color: rgb(255,0,0); }",
        Margins::DEFAULT,
    );
    let gs = glyphs(&page);
    // Body text — ONE line (pre-fix the 20pt abs glyph grew the line
    // and flowed inline between "anchor" and "after").
    let body: Vec<_> = gs
        .iter()
        .copied()
        .filter(|g| g.glyph.font_size_pt < 15.0)
        .collect();
    assert!(!body.is_empty(), "body text must be emitted");
    let body_top = body.iter().map(|g| g.y).fold(f32::INFINITY, f32::min);
    let body_max = body.iter().map(|g| g.y).fold(f32::NEG_INFINITY, f32::max);
    assert!(
        (body_max - body_top).abs() < 0.5,
        "Issue 352: 'before anchor after' must stay one line \
         (line tops span {body_top}..{body_max})"
    );
    // The abs glyph is OUT of flow: positioned at the CB-approximation
    // origin + (0, 20), not on the body baseline.
    let abs_glyphs: Vec<_> = gs
        .iter()
        .copied()
        .filter(|g| g.glyph.font_size_pt > 15.0)
        .collect();
    assert_eq!(
        abs_glyphs.len(),
        1,
        "exactly one 20pt abs glyph must be emitted"
    );
    let a = abs_glyphs[0];
    assert!(
        (a.x - Margins::DEFAULT.left).abs() < 0.5,
        "abs glyph must resolve left:0 against the host block \
         (expected x ≈ {}, got {})",
        Margins::DEFAULT.left,
        a.x
    );
    assert!(
        (a.y - (body_top + 20.0)).abs() < 1.0,
        "abs glyph must resolve top:20pt against the host block \
         (expected y ≈ {}, got {})",
        body_top + 20.0,
        a.y
    );
    // And its red background paints there too.
    let abs_rect = issue_352_rect_by_fill(&page, (255, 0, 0))
        .expect("Issue 352: the abs child's red background must be emitted");
    assert!(
        (abs_rect.x - a.x).abs() < 0.5 && (abs_rect.y - a.y).abs() < 0.5,
        "abs bg rect must coincide with the abs glyph (rect ({}, {}), glyph ({}, {}))",
        abs_rect.x,
        abs_rect.y,
        a.x,
        a.y
    );
}

/// Probe p2b — `position: relative; top: 30pt` on a plain inline span
/// is a pure PAINT shift: the span's glyphs move down 30pt while the
/// line box, the surrounding text, and line breaking stay exactly
/// where the unshifted control puts them (CSS 2.1 §9.4.3).
#[test]
fn issue_352_p2b_relative_inline_top_shifts_paint_only() {
    let html = r#"<p>before <span class="rel">anchor</span> after</p>"#;
    let css_control = "body { margin: 0; padding: 0; font-size: 10pt; } \
                       p { margin: 0; } \
                       .rel { font-size: 20pt; }";
    let css_shifted = "body { margin: 0; padding: 0; font-size: 10pt; } \
                       p { margin: 0; } \
                       .rel { position: relative; top: 30pt; font-size: 20pt; }";
    let control = render(html, css_control, Margins::DEFAULT);
    let shifted = render(html, css_shifted, Margins::DEFAULT);
    let control_g = glyphs(&control);
    let shifted_g = glyphs(&shifted);
    assert_eq!(
        control_g.len(),
        shifted_g.len(),
        "the relative shift must not change the glyph count"
    );
    let mut span_glyphs = 0usize;
    for (c, s) in control_g.iter().zip(shifted_g.iter()) {
        assert!(
            (c.x - s.x).abs() < 1e-4,
            "relative top must not move any glyph horizontally \
             (control x {}, shifted x {})",
            c.x,
            s.x
        );
        if c.glyph.font_size_pt > 15.0 {
            span_glyphs += 1;
            assert!(
                ((s.y - c.y) - 30.0).abs() < 1e-3,
                "Issue 352: span glyph must shift down exactly 30pt \
                 (control y {}, shifted y {})",
                c.y,
                s.y
            );
        } else {
            assert!(
                (s.y - c.y).abs() < 1e-4,
                "body glyph must NOT move (control y {}, shifted y {})",
                c.y,
                s.y
            );
        }
    }
    assert_eq!(span_glyphs, 6, "the 'anchor' run carries six 20pt glyphs");
}

/// Horizontal variant of p2b — `left: 12pt` moves the span's glyphs
/// right 12pt without re-breaking the line or moving the neighbours.
#[test]
fn issue_352_relative_inline_left_shifts_paint_only() {
    let html = r#"<p>before <span class="rel">anchor</span> after</p>"#;
    let css_control = "body { margin: 0; padding: 0; font-size: 10pt; } p { margin: 0; }";
    let css_shifted = "body { margin: 0; padding: 0; font-size: 10pt; } p { margin: 0; } \
                       .rel { position: relative; left: 12pt; }";
    let control = render(html, css_control, Margins::DEFAULT);
    let shifted = render(html, css_shifted, Margins::DEFAULT);
    let control_g = glyphs(&control);
    let shifted_g = glyphs(&shifted);
    assert_eq!(control_g.len(), shifted_g.len());
    // "before " = 7 codepoints (6 glyphs + word space), "anchor" = 6,
    // " after" = 6. Identify the span run by x-delta instead of
    // hard-coding glyph indices: exactly the 'anchor' glyphs move.
    let mut moved = 0usize;
    for (c, s) in control_g.iter().zip(shifted_g.iter()) {
        assert!(
            (s.y - c.y).abs() < 1e-4,
            "left shift must not move glyphs vertically"
        );
        let dx = s.x - c.x;
        if dx.abs() > 1e-4 {
            assert!(
                (dx - 12.0).abs() < 1e-3,
                "a shifted glyph must move exactly 12pt right (got {dx})"
            );
            moved += 1;
        }
    }
    assert_eq!(
        moved, 6,
        "exactly the six 'anchor' glyphs must shift (got {moved})"
    );
}

// ---------------------------------------------------------------------------
// Issue 353 — abs containing block = nearest positioned ancestor (probe p3b)
// ---------------------------------------------------------------------------

/// Audit probe p3b — `.abs { right:0; bottom:0 }` (red bg) inside a
/// STATIC 100×50 `.inner` inside a `position: relative` 200×200
/// `.outer`. Per CSS 2.1 §10.1 the abs box anchors to `.outer`'s
/// bottom-right corner; pre-fix taffy resolved the insets against the
/// direct taffy parent (`.inner`) and the box landed at the inner's
/// bottom-right ((157.87, 93.87) instead of the Chrome-verified
/// (257.87, 243.87) at default 25 mm margins).
#[test]
fn issue_353_p3b_abs_in_static_inner_anchors_to_relative_outer() {
    let page = render(
        r#"<div class="outer"><div class="inner"><div class="abs">A</div></div></div>"#,
        "body { margin: 0; padding: 0; font-size: 10pt; } \
         .outer { position: relative; width: 200pt; height: 200pt; \
                  background-color: rgb(220,220,220); } \
         .inner { width: 100pt; height: 50pt; \
                  background-color: rgb(220,220,0); } \
         .abs { position: absolute; right: 0; bottom: 0; font-size: 20pt; \
                background-color: rgb(255,0,0); }",
        Margins::DEFAULT,
    );
    let abs_rect = issue_352_rect_by_fill(&page, (255, 0, 0))
        .expect("the abs box's red background must be emitted");
    let outer_right = Margins::DEFAULT.left + 200.0;
    let outer_bottom = Margins::DEFAULT.top + 200.0;
    assert!(
        (abs_rect.x + abs_rect.w - outer_right).abs() < 1e-2,
        "Issue 353 p3b: right:0 anchors to .outer's right edge \
         ({outer_right}); got {} + {} = {}",
        abs_rect.x,
        abs_rect.w,
        abs_rect.x + abs_rect.w
    );
    assert!(
        (abs_rect.y + abs_rect.h - outer_bottom).abs() < 1e-2,
        "Issue 353 p3b: bottom:0 anchors to .outer's bottom edge \
         ({outer_bottom}); got {} + {} = {}",
        abs_rect.y,
        abs_rect.h,
        abs_rect.y + abs_rect.h
    );
    // Pin the audit / Chrome cross-check geometry: the red box's
    // top-left at (257.87, 243.87) with the bundled font's 20pt "A".
    assert!(
        (abs_rect.x - 257.87).abs() < 0.5 && (abs_rect.y - 243.87).abs() < 0.5,
        "Issue 353 p3b: expected the red box near (257.87, 243.87); \
         got ({}, {})",
        abs_rect.x,
        abs_rect.y
    );
    // Bug fence: NOT at the static .inner's bottom-right (157.87, 93.87).
    let inner_right = Margins::DEFAULT.left + 100.0;
    let inner_bottom = Margins::DEFAULT.top + 50.0;
    assert!(
        (abs_rect.x + abs_rect.w - inner_right).abs() > 1.0
            && (abs_rect.y + abs_rect.h - inner_bottom).abs() > 1.0,
        "Issue 353 p3b: the abs box must not anchor to the static .inner"
    );
}

/// Issue 353 — interaction fence with the Issue 352 hoist: an abs box
/// inside a `position: relative` INLINE keeps the HOST BLOCK as its CB
/// approximation (the closest stand-in for the span's line-box CB per
/// CSS 2.1 §10.1) even when a farther positioned BLOCK ancestor
/// exists. The re-parenting walk must not move it up to `.outer`.
#[test]
fn issue_353_abs_in_relative_inline_keeps_host_block_anchor() {
    let page = render(
        r#"<div class="outer"><p>before <span class="rel">anchor<span class="abs">A</span></span> after</p></div>"#,
        "body { margin: 0; padding: 0; font-size: 10pt; } \
         .outer { position: relative; padding: 30pt; } \
         p { margin: 0; } \
         .rel { position: relative; } \
         .abs { position: absolute; left: 0; top: 20pt; font-size: 20pt; \
                background-color: rgb(255,0,0); }",
        Margins::DEFAULT,
    );
    let gs = glyphs(&page);
    let body_top = gs
        .iter()
        .filter(|g| g.glyph.font_size_pt < 15.0)
        .map(|g| g.y)
        .fold(f32::INFINITY, f32::min);
    let abs_rect = issue_352_rect_by_fill(&page, (255, 0, 0))
        .expect("the abs box's red background must be emitted");
    // Host block = the <p>, whose content origin sits at the outer's
    // padding box + 30pt on both axes. left:0 → p's left edge, NOT the
    // outer's.
    let p_left = Margins::DEFAULT.left + 30.0;
    assert!(
        (abs_rect.x - p_left).abs() < 0.5,
        "Issue 353: abs hoisted from a relative inline keeps the host \
         block CB (expected x ≈ {p_left}, the <p> content left); got {}",
        abs_rect.x
    );
    assert!(
        (abs_rect.x - Margins::DEFAULT.left).abs() > 1.0,
        "Issue 353: the abs box must NOT re-anchor to the farther \
         positioned .outer"
    );
    assert!(
        (abs_rect.y - (body_top + 20.0)).abs() < 1.0,
        "Issue 353: top:20pt resolves against the host block top \
         (expected y ≈ {}); got {}",
        body_top + 20.0,
        abs_rect.y
    );
}

// ---------------------------------------------------------------------------
// Issue 363 — fixed-height `overflow: hidden` block must not leak its
// hidden content onto phantom pages (Prince 14.1 parity audit).
// ---------------------------------------------------------------------------

/// Reconstruct the page's text by concatenating each glyph's recorded
/// source codepoint in fragment order. Lines emit their glyphs
/// contiguously, so a per-line token without inner spaces (`zq042`)
/// survives the concatenation verbatim.
fn issue_363_page_text(page: &super::Page) -> String {
    page.fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) => g.glyph.codepoint.and_then(char::from_u32),
            _ => None,
        })
        .collect()
}

/// `(fragment_index, x, y, w, h)` of every `ClipBegin` on the page.
fn issue_363_clip_begins(page: &super::Page) -> Vec<(usize, f32, f32, f32, f32)> {
    page.fragments
        .iter()
        .enumerate()
        .filter_map(|(i, f)| match f {
            Fragment::ClipBegin { x, y, w, h } => Some((i, *x, *y, *w, *h)),
            _ => None,
        })
        .collect()
}

fn issue_363_clip_ends(page: &super::Page) -> Vec<usize> {
    page.fragments
        .iter()
        .enumerate()
        .filter_map(|(i, f)| match f {
            Fragment::ClipEnd => Some(i),
            _ => None,
        })
        .collect()
}

/// One word per forced line: `zq000` … `zq{n-1}` joined by `<br>`.
fn issue_363_lines(n: usize) -> String {
    let mut s = String::new();
    for i in 0..n {
        s.push_str(&format!("zq{i:03}<br>"));
    }
    s
}

/// The audit probe, pinned: a 200pt `overflow: hidden` box with
/// ~2300pt of line content must NOT flow its hidden lines through the
/// multi-page strip. Pre-fix this document rendered 5 pages with the
/// hidden lines painting unclipped on the phantom tail; the correct
/// output is 2 pages (200pt box + 600pt spacer push the tail
/// paragraph onto page 2), exactly one `ClipBegin`, and no glyphs
/// from any culled line.
#[test]
fn issue_363_overflow_hidden_fixed_height_culls_phantom_pages() {
    let html = format!(
        "<div class=\"clip\">{}</div><div class=\"spacer\"></div><p>tailmarker</p>",
        issue_363_lines(160)
    );
    let css = "body { margin: 0; } \
               .clip { height: 200pt; overflow: hidden; } \
               .spacer { height: 600pt; } \
               p { margin: 0; }";
    let doc = render_document(&html, css, Margins::DEFAULT, 100);
    assert_eq!(
        doc.pages.len(),
        2,
        "200pt clip box + 600pt spacer + tail = 2 pages; hidden lines \
         must not allocate phantom pages (got {})",
        doc.pages.len()
    );

    // Exactly one ClipBegin in the whole document (the box's envelope
    // on page 1). The phantom pages used to carry unbalanced /
    // missing envelopes.
    let total_clips: usize = doc
        .pages
        .iter()
        .map(|p| issue_363_clip_begins(p).len())
        .sum();
    assert_eq!(
        total_clips, 1,
        "expected exactly 1 ClipBegin, got {total_clips}"
    );
    assert_eq!(issue_363_clip_begins(&doc.pages[0]).len(), 1);

    // Visible lines paint; everything below the 200pt edge is culled.
    // Line pitch is ~14pt, so lines 0..=13 fit and line 20+ is
    // unambiguously below the edge regardless of font metrics.
    let all_text: String = doc.pages.iter().map(issue_363_page_text).collect();
    assert!(all_text.contains("zq000"), "first line must paint");
    assert!(all_text.contains("zq005"), "in-box lines must paint");
    for culled in ["zq020", "zq050", "zq100", "zq159"] {
        assert!(
            !all_text.contains(culled),
            "hidden line {culled} must not paint anywhere; text:\n{all_text}"
        );
    }
    assert!(
        issue_363_page_text(&doc.pages[1]).contains("tailmarker"),
        "the tail paragraph lands on page 2"
    );
}

/// The missing BASIC single-page clip test (Issue 196 shipped without
/// one): a 100pt `overflow: hidden` box with ~30 lines on one page.
/// Pins the envelope rect (border-box at the page margin origin) and
/// that the straddling line is wrapped INSIDE the envelope — its
/// below-edge sliver is trimmed by the `re W n` rect, not painted
/// bare.
#[test]
fn issue_363_basic_single_page_overflow_hidden_clip() {
    let html = format!(
        "<div class=\"clip\">{}</div><p>aftermarker</p>",
        issue_363_lines(30)
    );
    let css = "body { margin: 0; } \
               .clip { height: 100pt; overflow: hidden; } \
               p { margin: 0; }";
    let doc = render_document(&html, css, Margins::DEFAULT, 100);
    assert_eq!(doc.pages.len(), 1, "everything fits on one page");
    let page = &doc.pages[0];

    let begins = issue_363_clip_begins(page);
    assert_eq!(begins.len(), 1, "exactly one ClipBegin; got {begins:?}");
    let (begin_idx, cx, cy, _cw, ch) = begins[0];
    let ends = issue_363_clip_ends(page);
    assert_eq!(ends.len(), 1, "exactly one ClipEnd; got {ends:?}");
    let end_idx = ends[0];

    // Envelope rect = the box's border-box: top-left at the page
    // content origin (body margin 0), 100pt tall.
    assert!(
        (cx - Margins::DEFAULT.left).abs() < 0.1,
        "clip x must sit at the content-left origin; got {cx}"
    );
    assert!(
        (cy - Margins::DEFAULT.top).abs() < 0.1,
        "clip y must sit at the content-top origin; got {cy}"
    );
    assert!(
        (ch - 100.0).abs() < 0.1,
        "clip h must be the fixed height; got {ch}"
    );

    // Every one of the box's glyphs sits between ClipBegin and
    // ClipEnd; the sibling paragraph paints after ClipEnd.
    let box_bottom = Margins::DEFAULT.top + 100.0;
    let mut max_in_envelope_y = f32::NEG_INFINITY;
    for (i, f) in page.fragments.iter().enumerate() {
        if let Fragment::Glyph(g) = f {
            let in_envelope = i > begin_idx && i < end_idx;
            // Box glyphs start above the clip bottom (culled
            // otherwise); the sibling starts at/below it.
            if g.y < box_bottom - 1e-3 {
                assert!(
                    in_envelope,
                    "glyph at y={} (above the clip bottom) must be inside the \
                     envelope [{begin_idx}, {end_idx}]; found at {i}",
                    g.y
                );
                max_in_envelope_y = max_in_envelope_y.max(g.y);
            } else {
                assert!(
                    !in_envelope,
                    "sibling glyph at y={} must paint after ClipEnd; found at {i}",
                    g.y
                );
            }
        }
    }
    // The straddling line exists: the deepest in-envelope line top is
    // within one line pitch of the clip bottom (so the envelope has a
    // real sliver to trim) — lines fully below were culled.
    assert!(
        max_in_envelope_y > box_bottom - 20.0,
        "expected a straddling line near the clip bottom ({box_bottom}); \
         deepest in-envelope glyph y = {max_in_envelope_y}"
    );
    let text = issue_363_page_text(page);
    assert!(text.contains("zq000"));
    assert!(!text.contains("zq015"), "lines below 100pt are culled");
    assert!(text.contains("aftermarker"));
}

/// Belt-and-braces: a 900pt fixed-height clip box LEGITIMATELY spans
/// two pages (content height ~700pt). Page 2 is allocated by the
/// box's own lines AFTER the clip snapshot was taken — pre-fix it
/// received no `ClipBegin` at all (the audit's "phantom pages get no
/// envelope" failure in its single-legit-page form). Now every page
/// the clipped subtree touches carries an envelope, with the rect's
/// page-local y continuing from the previous page (negative on page
/// 2).
#[test]
fn issue_363_page_spanning_clip_box_clips_every_touched_page() {
    let html = format!(
        "<div class=\"clip\">{}</div><p>aftermarker</p>",
        issue_363_lines(140)
    );
    let css = "body { margin: 0; } \
               .clip { height: 900pt; overflow: hidden; } \
               p { margin: 0; }";
    let doc = render_document(&html, css, Margins::DEFAULT, 100);
    assert_eq!(
        doc.pages.len(),
        2,
        "a 900pt box spans exactly 2 pages; content below 900pt is culled \
         (got {})",
        doc.pages.len()
    );
    let content_height = PageSize::A4.height() - Margins::DEFAULT.top - Margins::DEFAULT.bottom;

    // Page 1: ordinary envelope at the box top.
    let b0 = issue_363_clip_begins(&doc.pages[0]);
    assert_eq!(b0.len(), 1, "page 1 carries one ClipBegin; got {b0:?}");
    assert!((b0[0].2 - Margins::DEFAULT.top).abs() < 0.1);
    // GH #191: the box's straddling line moves to page 2 and the lines
    // after it move with it, so the box ends lower by the space the moved
    // line left on page 1 (less than a line), and its clip with it. Lines
    // below its 900pt stay culled and move nothing after it.
    let clip_h = b0[0].4;
    assert!(
        (900.0..900.0 + 16.0).contains(&clip_h),
        "the clip is 900pt plus less than a line; got {clip_h}"
    );

    // Page 2: the late-allocated page gets the belt-and-braces wrap —
    // envelope from fragment 0, rect y continuing from page 1
    // (top_strip 0 − content_height + margin.top, i.e. negative).
    let b1 = issue_363_clip_begins(&doc.pages[1]);
    assert_eq!(b1.len(), 1, "page 2 carries one ClipBegin; got {b1:?}");
    assert_eq!(b1[0].0, 0, "page-2 envelope starts at fragment 0");
    let expected_y = Margins::DEFAULT.top - content_height;
    assert!(
        (b1[0].2 - expected_y).abs() < 0.1,
        "page-2 clip y continues the page-1 rect; expected {expected_y}, got {}",
        b1[0].2
    );
    assert!((b1[0].4 - clip_h).abs() < 0.1);
    let e1 = issue_363_clip_ends(&doc.pages[1]);
    assert_eq!(e1.len(), 1);

    // Lines above the 900pt edge paint (~63 at ~14pt pitch); lines
    // far below are culled regardless of exact metrics.
    let all_text: String = doc.pages.iter().map(issue_363_page_text).collect();
    assert!(
        all_text.contains("zq050"),
        "line 50 (~y 715) is inside the box"
    );
    for culled in ["zq080", "zq100", "zq139"] {
        assert!(
            !all_text.contains(culled),
            "{culled} is below the 900pt edge"
        );
    }
    assert!(all_text.contains("aftermarker"));
}

/// Control: `overflow: hidden` WITHOUT a fixed height. Auto height =
/// content height, nothing lies below the clip edge, so every line
/// paints and the page count matches the same document without
/// `overflow` — byte-for-byte identical glyph streams.
#[test]
fn issue_363_auto_height_overflow_hidden_control_unchanged() {
    let html = format!("<div class=\"clip\">{}</div>", issue_363_lines(160));
    let css_clip = "body { margin: 0; } .clip { overflow: hidden; }";
    let css_plain = "body { margin: 0; }";
    let with_clip = render_document(&html, css_clip, Margins::DEFAULT, 100);
    let plain = render_document(&html, css_plain, Margins::DEFAULT, 100);
    assert_eq!(
        with_clip.pages.len(),
        plain.pages.len(),
        "auto-height overflow:hidden must not change pagination"
    );
    for (i, (a, b)) in with_clip.pages.iter().zip(plain.pages.iter()).enumerate() {
        assert_eq!(
            issue_363_page_text(a),
            issue_363_page_text(b),
            "page {i} glyph text must be unchanged by auto-height overflow:hidden"
        );
        let ga: Vec<_> = glyphs(a).iter().map(|g| (g.x, g.y)).collect();
        let gb: Vec<_> = glyphs(b).iter().map(|g| (g.x, g.y)).collect();
        assert_eq!(ga, gb, "page {i} glyph positions must be unchanged");
    }
    let all_text: String = with_clip.pages.iter().map(issue_363_page_text).collect();
    assert!(
        all_text.contains("zq159"),
        "auto height clips nothing — the last line still paints"
    );
}

/// Nested clips: an inner `overflow: hidden` box inside an outer one.
/// The inner box culls its own content at its 100pt edge; content of
/// the outer box following the inner one culls at the outer 300pt
/// edge; the two envelopes nest properly (outer ClipBegin before
/// inner, outer ClipEnd after inner — the PendingClip stack).
#[test]
fn issue_363_nested_overflow_hidden_clips() {
    let inner_lines = {
        let mut s = String::new();
        for i in 0..60 {
            s.push_str(&format!("aq{i:03}<br>"));
        }
        s
    };
    let outer_lines = {
        let mut s = String::new();
        for i in 0..60 {
            s.push_str(&format!("bq{i:03}<br>"));
        }
        s
    };
    let html = format!(
        "<div class=\"outer\"><div class=\"inner\">{inner_lines}</div>{outer_lines}</div>\
         <p>aftermarker</p>"
    );
    let css = "body { margin: 0; } \
               .outer { height: 300pt; overflow: hidden; } \
               .inner { height: 100pt; overflow: hidden; } \
               p { margin: 0; }";
    let doc = render_document(&html, css, Margins::DEFAULT, 100);
    assert_eq!(doc.pages.len(), 1, "everything culls onto one page");
    let page = &doc.pages[0];

    let begins = issue_363_clip_begins(page);
    let ends = issue_363_clip_ends(page);
    assert_eq!(begins.len(), 2, "outer + inner envelopes; got {begins:?}");
    assert_eq!(ends.len(), 2);
    // Nesting: outer begin < inner begin < inner end < outer end.
    let (outer_b, inner_b) = (begins[0], begins[1]);
    assert!(
        (outer_b.4 - 300.0).abs() < 0.1,
        "first ClipBegin is the outer (h=300)"
    );
    assert!(
        (inner_b.4 - 100.0).abs() < 0.1,
        "second ClipBegin is the inner (h=100)"
    );
    assert!(outer_b.0 < inner_b.0, "outer envelope opens first");
    assert!(
        inner_b.0 < ends[0] && ends[0] < ends[1],
        "inner envelope closes before the outer one (begins {begins:?}, ends {ends:?})"
    );

    let text = issue_363_page_text(page);
    assert!(text.contains("aq000"), "inner box content paints");
    assert!(
        !text.contains("aq010"),
        "inner content below the inner 100pt edge is culled; text:\n{text}"
    );
    assert!(
        text.contains("bq000"),
        "outer content after the inner box paints"
    );
    assert!(
        !text.contains("bq020"),
        "outer content below the outer 300pt edge is culled; text:\n{text}"
    );
    assert!(text.contains("aftermarker"));
}

// -----------------------------------------------------------------------------
// Issue 394 — `clamp_radii_to_box` folds `<percentage>` radii into pt
// against the border-box BEFORE the existing clamp/shrink runs.
// -----------------------------------------------------------------------------

#[test]
fn issue394_clamp_resolves_percent_against_box_ellipse_on_nonsquare() {
    use crate::assemble::clamp_radii_to_box;
    use otisk_style::computed::style::{BorderRadii, CornerRadius};

    // 50% corner on a 100pt × 60pt box → horizontal % resolves against
    // the width (50), vertical % against the height (30): an ellipse.
    let pct = CornerRadius {
        rx: 0.0,
        ry: 0.0,
        rx_pct: Some(50.0),
        ry_pct: Some(50.0),
    };
    let radii = BorderRadii {
        top_left: pct,
        top_right: pct,
        bottom_right: pct,
        bottom_left: pct,
    };
    let out = clamp_radii_to_box(radii, 100.0, 60.0);
    for c in [
        out.top_left,
        out.top_right,
        out.bottom_right,
        out.bottom_left,
    ] {
        assert!(
            (c.rx - 50.0).abs() < 1e-4,
            "rx=50 (50% of 100), got {}",
            c.rx
        );
        assert!(
            (c.ry - 30.0).abs() < 1e-4,
            "ry=30 (50% of 60), got {}",
            c.ry
        );
        // The percent carrier is cleared after resolution — downstream
        // readers see resolved pt only.
        assert_eq!(c.rx_pct, None, "rx_pct cleared after resolution");
        assert_eq!(c.ry_pct, None, "ry_pct cleared after resolution");
    }
}

#[test]
fn issue394_clamp_resolves_percent_circle_on_square_box() {
    use crate::assemble::clamp_radii_to_box;
    use otisk_style::computed::style::{BorderRadii, CornerRadius};

    const MM_TO_PT: f32 = 72.0 / 25.4;
    // visacka's `.hole`: 50% on a 5mm × 5mm square → rx == ry == 2.5mm,
    // i.e. a true circle (was a square pre-Issue-394).
    let side = 5.0 * MM_TO_PT;
    let pct = CornerRadius {
        rx: 0.0,
        ry: 0.0,
        rx_pct: Some(50.0),
        ry_pct: Some(50.0),
    };
    let radii = BorderRadii {
        top_left: pct,
        top_right: pct,
        bottom_right: pct,
        bottom_left: pct,
    };
    let out = clamp_radii_to_box(radii, side, side);
    let expect = 2.5 * MM_TO_PT;
    for c in [
        out.top_left,
        out.top_right,
        out.bottom_right,
        out.bottom_left,
    ] {
        assert!((c.rx - expect).abs() < 1e-4, "rx=2.5mm, got {}", c.rx);
        assert!((c.ry - expect).abs() < 1e-4, "ry=2.5mm, got {}", c.ry);
        assert!((c.rx - c.ry).abs() < 1e-4, "circle: rx == ry");
    }
}

#[test]
fn issue394_clamp_percent_on_zero_box_stays_zero() {
    use crate::assemble::clamp_radii_to_box;
    use otisk_style::computed::style::{BorderRadii, CornerRadius};

    // A percent radius on a degenerate (zero-area) box correctly stays 0
    // — the `w<=0 || h<=0` guard returns default radii before resolution.
    let pct = CornerRadius {
        rx: 0.0,
        ry: 0.0,
        rx_pct: Some(50.0),
        ry_pct: Some(50.0),
    };
    let radii = BorderRadii {
        top_left: pct,
        ..BorderRadii::default()
    };
    let out = clamp_radii_to_box(radii, 0.0, 60.0);
    assert_eq!(out, BorderRadii::default());
    assert!(!out.any_rounded());
}

// ---------------------------------------------------------------------------
// Issue 234 (M2) — mask layer geometry. The mask helpers delegate to the
// `background` ones for every box both families can name, so these tests are
// mostly *agreement* assertions: what fails here is a fork.
// ---------------------------------------------------------------------------

/// A 200 × 100pt border box with a 10pt border and 5pt padding on every
/// side, plus 20pt margins — so `margin-box`, `border-box`, `padding-box`
/// and `content-box` are four visibly different rectangles and a helper
/// that confused two of them cannot pass.
fn issue234_m2_box_style() -> otisk_style::computed::style::ComputedStyle {
    use otisk_style::computed::style::BorderStyle;
    use otisk_style::computed::style::ComputedStyle;
    let mut style = ComputedStyle::default();
    for side in [
        &mut style.border.top,
        &mut style.border.right,
        &mut style.border.bottom,
        &mut style.border.left,
    ] {
        side.width = 10.0;
        side.style = BorderStyle::Solid;
    }
    style
}

/// Issue 234 (M2) — every `<geometry-box>` `mask-origin` can name,
/// resolved against a known box.
///
/// The three boxes `background-origin` also has are asserted to be *the
/// same rectangle the background helper returns*, not merely a plausible
/// one: that is what makes the delegation a fact rather than a comment.
/// `margin-box` is the one rectangle the mask path computes itself.
#[test]
fn issue234_m2_mask_origin_rect_covers_every_geometry_box() {
    use crate::assemble::mask::mask_origin_rect;
    use otisk_style::computed::style::{Edges, MaskBox};

    let style = issue234_m2_box_style();
    let padding = Edges::uniform(5.0);
    let margin = Edges::uniform(20.0);
    let (x, y, w, h) = (100.0_f32, 50.0_f32, 200.0_f32, 100.0_f32);

    // Border box — the `mask-origin` initial value, and the used value of
    // `stroke-box` / `view-box`.
    assert_eq!(
        mask_origin_rect(MaskBox::BorderBox, &style, padding, margin, x, y, w, h),
        (100.0, 50.0, 200.0, 100.0),
    );
    // Padding box — inside the 10pt border.
    assert_eq!(
        mask_origin_rect(MaskBox::PaddingBox, &style, padding, margin, x, y, w, h),
        (110.0, 60.0, 180.0, 80.0),
    );
    // Content box — inside border + padding, and the used value of
    // `fill-box`.
    assert_eq!(
        mask_origin_rect(MaskBox::ContentBox, &style, padding, margin, x, y, w, h),
        (115.0, 65.0, 170.0, 70.0),
    );
    // Margin box — mask-only; `background-origin` cannot name it.
    assert_eq!(
        mask_origin_rect(MaskBox::MarginBox, &style, padding, margin, x, y, w, h),
        (80.0, 30.0, 240.0, 140.0),
    );

    // …and the three shared boxes are byte-for-byte the background
    // helper's own answer.
    for (mask_box, background_box) in [
        (
            MaskBox::BorderBox,
            otisk_style::css::property::BackgroundBoxValue::BorderBox,
        ),
        (
            MaskBox::PaddingBox,
            otisk_style::css::property::BackgroundBoxValue::PaddingBox,
        ),
        (
            MaskBox::ContentBox,
            otisk_style::css::property::BackgroundBoxValue::ContentBox,
        ),
    ] {
        assert_eq!(
            mask_origin_rect(mask_box, &style, padding, margin, x, y, w, h),
            crate::assemble::background_origin_rect(background_box, &style, padding, x, y, w, h),
            "{mask_box:?} must be the very rectangle background-origin computes",
        );
    }
}

/// Issue 234 (M2) — the `mask-clip` half of the same table, plus the one
/// value with no rectangle at all.
///
/// `no-clip` returning `None` is the contract: a caller that treated it
/// as "the border box" would silently clip a mask the author asked not to
/// clip, which is precisely the failure `no-clip` exists to avoid.
#[test]
fn issue234_m2_mask_clip_rect_covers_every_geometry_box_and_no_clip() {
    use crate::assemble::mask::mask_image_clip_rect;
    use otisk_style::computed::style::{Edges, MaskBox, MaskClip};

    let style = issue234_m2_box_style();
    let padding = Edges::uniform(5.0);
    let margin = Edges::uniform(20.0);
    let (x, y, w, h) = (100.0_f32, 50.0_f32, 200.0_f32, 100.0_f32);
    let rect = |clip| mask_image_clip_rect(clip, &style, padding, margin, x, y, w, h);

    assert_eq!(
        rect(MaskClip::Box(MaskBox::BorderBox)),
        Some((100.0, 50.0, 200.0, 100.0)),
    );
    assert_eq!(
        rect(MaskClip::Box(MaskBox::PaddingBox)),
        Some((110.0, 60.0, 180.0, 80.0)),
    );
    assert_eq!(
        rect(MaskClip::Box(MaskBox::ContentBox)),
        Some((115.0, 65.0, 170.0, 70.0)),
    );
    assert_eq!(
        rect(MaskClip::Box(MaskBox::MarginBox)),
        Some((80.0, 30.0, 240.0, 140.0)),
    );
    assert_eq!(
        rect(MaskClip::NoClip),
        None,
        "`no-clip` must yield no clip rectangle, not the border box",
    );

    // The shared boxes agree with `background-image-clip`, same as origin.
    assert_eq!(
        rect(MaskClip::Box(MaskBox::PaddingBox)),
        Some(crate::assemble::background_image_clip_rect(
            otisk_style::css::property::BackgroundClipValue::PaddingBox,
            &style,
            padding,
            x,
            y,
            w,
            h,
        )),
    );
}

/// Issue 234 (M6) — the *concrete* painting area, one row per
/// `mask-clip` value: every box keyword is the §4.7 rectangle verbatim,
/// and `no-clip` is the page.
///
/// This is the function both backends bound the mask with, so what it
/// returns for `no-clip` is what the PDF group's `/BBox`, that group's
/// clip rect and the preview's blit bound all become. The page is the
/// smallest rectangle observably identical to unbounded — and, unlike
/// `None`, it is a rectangle every consumer already knows how to use.
#[test]
fn issue234_m6_mask_painting_area_is_a_rect_for_every_clip_value() {
    use crate::assemble::mask::{mask_image_clip_rect, mask_painting_area};
    use otisk_style::computed::style::{Edges, MaskBox, MaskClip};

    let style = issue234_m2_box_style();
    let padding = Edges::uniform(5.0);
    let margin = Edges::uniform(20.0);
    let (x, y, w, h) = (100.0_f32, 50.0_f32, 200.0_f32, 100.0_f32);
    let (page_w, page_h) = (595.0_f32, 842.0_f32);
    let area = |clip| mask_painting_area(clip, &style, padding, margin, x, y, w, h, page_w, page_h);

    // Every box keyword: the §4.7 rectangle, unchanged.
    for clip in [
        MaskClip::Box(MaskBox::BorderBox),
        MaskClip::Box(MaskBox::PaddingBox),
        MaskClip::Box(MaskBox::ContentBox),
        MaskClip::Box(MaskBox::MarginBox),
    ] {
        assert_eq!(
            Some(area(clip)),
            mask_image_clip_rect(clip, &style, padding, margin, x, y, w, h),
            "{clip:?} must pass the §4.7 rect through untouched",
        );
    }
    // `no-clip`: the page, which is *larger than the border box* on every
    // side — the plan's §1.6 requirement, asserted as an inequality so a
    // future change that quietly narrowed it back to a box would fail
    // here rather than in a golden.
    let (cx, cy, cw, ch) = area(MaskClip::NoClip);
    assert_eq!((cx, cy, cw, ch), (0.0, 0.0, page_w, page_h));
    assert!(
        cx < x && cy < y && cx + cw > x + w && cy + ch > y + h,
        "`no-clip` must bound the mask outside the border box on all four \
         sides; got ({cx}, {cy}, {cw}, {ch}) against ({x}, {y}, {w}, {h})",
    );
}

/// Issue 234 (M6) — `mask-origin` and `mask-clip` are independent.
///
/// The pair is easy to conflate (`background-origin` / `background-clip`
/// default to the same box; `mask-origin` and `mask-clip` do not — §4.6's
/// initial value is `border-box` for both, but authors set them apart
/// constantly). Origin decides *where the tile is laid out*, clip decides
/// *where the result may paint*, and swapping the two boxes must move
/// exactly one of those.
#[test]
fn issue234_m6_mask_origin_and_mask_clip_move_independently() {
    use crate::assemble::mask::{mask_origin_rect, mask_painting_area};
    use otisk_style::computed::style::{Edges, MaskBox, MaskClip};

    let style = issue234_m2_box_style();
    let padding = Edges::uniform(5.0);
    let margin = Edges::uniform(20.0);
    let (x, y, w, h) = (100.0_f32, 50.0_f32, 200.0_f32, 100.0_f32);
    let border = (100.0, 50.0, 200.0, 100.0);
    let content = (115.0, 65.0, 170.0, 70.0);

    let origin = |b| mask_origin_rect(b, &style, padding, margin, x, y, w, h);
    let clip = |c| mask_painting_area(c, &style, padding, margin, x, y, w, h, 595.0, 842.0);

    // origin content-box + clip border-box: the tile moves, the bound
    // does not.
    assert_eq!(origin(MaskBox::ContentBox), content);
    assert_eq!(clip(MaskClip::Box(MaskBox::BorderBox)), border);
    // …and the mirror image: the bound moves, the tile does not.
    assert_eq!(origin(MaskBox::BorderBox), border);
    assert_eq!(clip(MaskClip::Box(MaskBox::ContentBox)), content);
    // `no-clip` changes only the bound — a `margin-box` origin still
    // places the tile at the margin box.
    assert_eq!(
        origin(MaskBox::MarginBox),
        (80.0, 30.0, 240.0, 140.0),
        "`mask-clip: no-clip` must not disturb where `mask-origin` puts the tile",
    );
    assert_eq!(clip(MaskClip::NoClip), (0.0, 0.0, 595.0, 842.0));
}

/// Issue 234 (M2) — the reuse proof at the geometry layer: for identical
/// `size` / `position` / `repeat`, `resolve_mask_geometry` and
/// `resolve_background_geometry` return the identical tuple, because they
/// are the identical function.
///
/// The cases deliberately cover the two axes that used to be special:
/// Issue 387's `round` / `space` tiling (which picks the `Axes` tile mode)
/// and Issue 387's far-edge offsets (which resolve against the per-axis
/// slack, so a fork would land the tile on the wrong side of the box).
#[test]
fn issue234_m2_mask_geometry_agrees_with_background_geometry() {
    use crate::assemble::mask::resolve_mask_geometry;
    use crate::assemble::resolve_background_geometry;
    use otisk_style::computed::style::{
        Background, BackgroundLength, BackgroundPosition, BackgroundRepeat, BackgroundSize,
        MaskLayer,
    };

    let cases = [
        (
            BackgroundSize::Auto,
            BackgroundPosition::default(),
            BackgroundRepeat::Repeat,
        ),
        (
            BackgroundSize::Cover,
            BackgroundPosition {
                x: BackgroundLength::Percent(50.0),
                y: BackgroundLength::Percent(100.0),
            },
            BackgroundRepeat::NoRepeat,
        ),
        (
            BackgroundSize::Contain,
            BackgroundPosition {
                x: BackgroundLength::FarLength(10.0),
                y: BackgroundLength::FarPercent(25.0),
            },
            BackgroundRepeat::Round,
        ),
        (
            BackgroundSize::Lengths {
                width: BackgroundLength::Length(37.0),
                height: BackgroundLength::Auto,
            },
            BackgroundPosition {
                x: BackgroundLength::Length(12.0),
                y: BackgroundLength::Percent(33.0),
            },
            BackgroundRepeat::Space,
        ),
    ];
    for (size, position, repeat) in cases {
        let bg = Background {
            size,
            position,
            repeat,
            ..Default::default()
        };
        let layer = MaskLayer {
            size,
            position,
            repeat,
            ..Default::default()
        };
        let want = resolve_background_geometry(20.0, 30.0, 400.0, 300.0, 90.0, 60.0, &bg);
        let got = resolve_mask_geometry(20.0, 30.0, 400.0, 300.0, 90.0, 60.0, &layer);
        assert_eq!(
            got, want,
            "mask geometry diverged from background geometry for {size:?} / {position:?} / {repeat:?}",
        );
    }
}

/// Issue 234 (M3) — the tile lattice both backends paint from.
///
/// `enumerate_tiles` is the one place `mask-repeat` becomes a list of
/// rectangles: the PDF emitter writes one `cm` / `Do` per entry inside the
/// soft-mask group, and the raster preview blits one scaled coverage plane
/// per entry. A divergence here would show as a mask that tiles in print
/// and not on screen, so the arithmetic is pinned rather than left to the
/// pixel gates.
#[test]
fn issue234_m3_tile_lattice_covers_the_painting_area() {
    use crate::assemble::mask::enumerate_tiles;
    use crate::fragment::BackgroundTile;

    // `no-repeat`: exactly the resolved tile, wherever it sits.
    let one = enumerate_tiles(
        10.0,
        20.0,
        30.0,
        40.0,
        BackgroundTile::NoRepeat,
        0.0,
        0.0,
        100.0,
        100.0,
    );
    assert_eq!(one.len(), 1);
    assert_eq!(
        (one[0].x, one[0].y, one[0].w, one[0].h),
        (10.0, 20.0, 30.0, 40.0)
    );

    // `repeat` walks **backwards** as well as forwards from the resolved
    // origin, so a centred tile still covers the area's near edges. A
    // 20x20 tile at (30, 30) over a 100x100 area tiles at
    // x, y ∈ {-10, 10, 30, 50, 70, 90}.
    let many = enumerate_tiles(
        30.0,
        30.0,
        20.0,
        20.0,
        BackgroundTile::Repeat,
        0.0,
        0.0,
        100.0,
        100.0,
    );
    assert_eq!(many.len(), 36, "6 columns x 6 rows");
    assert_eq!((many[0].x, many[0].y), (-10.0, -10.0));
    assert!(
        many.iter().all(|t| t.w == 20.0 && t.h == 20.0),
        "every cell keeps the resolved tile size",
    );

    // `repeat-x` repeats on one axis only.
    let row = enumerate_tiles(
        0.0,
        0.0,
        25.0,
        25.0,
        BackgroundTile::RepeatX,
        0.0,
        0.0,
        100.0,
        100.0,
    );
    assert_eq!(row.len(), 4);
    assert!(row.iter().all(|t| t.y == 0.0));

    // A `no-repeat` tile placed past the far edge yields **no** tiles —
    // which is a mask that resolves to zero coverage, i.e. the element is
    // hidden. `resolve_soft_mask` deliberately still returns a mask for
    // this case; treating it as "unmasked" would print the artwork the
    // author asked to cut away.
    let outside = enumerate_tiles(
        300.0,
        0.0,
        10.0,
        10.0,
        BackgroundTile::NoRepeat,
        0.0,
        0.0,
        100.0,
        100.0,
    );
    assert!(outside.is_empty());

    // A zero-sized tile cannot spin the lattice: the step degrades to
    // "no repeat" and the cell is skipped.
    let degenerate = enumerate_tiles(
        0.0,
        0.0,
        0.0,
        0.0,
        BackgroundTile::Repeat,
        0.0,
        0.0,
        100.0,
        100.0,
    );
    assert!(degenerate.is_empty());
}

/// Issue 234 (M5) — the coverage-plane density constant, asserted
/// directly.
///
/// The masking plan is explicit that this **cannot** be left to a pixel
/// gate (§A2.2b): at the engine's own `RENDER_DPI` of 144 the difference
/// between a 72 dpi mask plane and a 600 dpi one is lost in half-pixel
/// phase, so a golden regenerated from a too-coarse plane would look
/// green forever. So the dimensions are a unit test.
///
/// 300 dpi and the 4096 px cap are a **pair** (§A2.4): at 300 dpi the cap
/// corresponds to 983 pt / 347 mm, which is what lets a full-bleed A4
/// mask (595 × 842 pt) resolve exactly rather than degrade. Changing one
/// without the other silently changes which elements degrade, so both are
/// pinned here together.
#[test]
fn issue234_m5_mask_plane_density_is_300_dpi_capped_at_4096() {
    use crate::assemble::mask::{mask_plane_px, MASK_PLANE_MAX_DIM};

    // 100 pt x 60 pt at 300 dpi.
    assert_eq!(mask_plane_px(100.0, 60.0), Some((417, 250)));
    // A full-bleed A4 mask fits inside the cap — the case that decides
    // 300 over 600.
    assert_eq!(mask_plane_px(595.0, 842.0), Some((2480, 3509)));
    // Over the cap the plane scales down **uniformly**, so the tile's
    // aspect ratio survives; a per-axis clamp would squash the artwork.
    let (w, h) = mask_plane_px(2000.0, 1000.0).expect("a large tile still resolves");
    assert_eq!(w, MASK_PLANE_MAX_DIM);
    assert!(
        (h as i32 - i32::try_from(MASK_PLANE_MAX_DIM / 2).expect("fits")).abs() <= 1,
        "the 2:1 tile must stay 2:1 over the cap; got {w}x{h}",
    );
    // A degenerate tile has no plane; the caller places no tiles either.
    assert_eq!(mask_plane_px(0.0, 10.0), None);
    assert_eq!(mask_plane_px(f32::NAN, 10.0), None);
}

// ---------------------------------------------------------------------------
// Issue 490 — absolutely positioned artwork belongs to its anchor's page.
// ---------------------------------------------------------------------------

const MM: f32 = 72.0 / 25.4;

/// A 90 × 60 mm page with zero margins, `@page` rules (bleed) honoured.
fn issue_490_doc(html: &str, css: &str) -> super::Document {
    issue_490_doc_with_margins(html, css, Margins::uniform(0.0))
}

fn issue_490_doc_with_margins(html: &str, css: &str, margins: Margins) -> super::Document {
    use crate::assemble::layout_document_with_links;
    use otisk_box_tree::build_with_resolver;
    struct NoResolver;
    impl otisk_asset::AssetResolver for NoResolver {
        fn fetch(&self, _url: &str) -> Result<Vec<u8>, otisk_asset::FetchError> {
            Err(otisk_asset::FetchError::NotPermitted)
        }
    }
    let css = format!("*{{box-sizing:border-box}}body{{margin:0}}{css}");
    let doc = parse_html(html);
    let author = parse_stylesheet(&css);
    let matched = cascade_with_ua(&doc, &author);
    let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
    let result = build_with_resolver(&doc, &styles, &NoResolver);
    let provider = BundledFontProvider::new();
    layout_document_with_links(
        &result.arena,
        PageSize::custom(90.0 * MM, 60.0 * MM),
        margins,
        &provider,
        crate::assemble::DEFAULT_MAX_PAGES,
        &result.link_targets,
        &result.element_ids,
        &result.heading_outline,
        &result.footnotes,
        &result.endnotes,
        &result.floats,
        &author.page_rules,
        author.endnotes_at_rule.as_ref(),
        false,
        false,
        false,
    )
}

/// The background rects on `page` whose width is `w_mm`, as `(y, h)` in mm.
fn issue_490_rects(page: &super::Page, w_mm: f32) -> Vec<(f32, f32)> {
    page.fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Rect(r) if (r.w - w_mm * MM).abs() < 0.05 => Some((r.y / MM, r.h / MM)),
            _ => None,
        })
        .collect()
}

fn issue_490_assert_one(doc: &super::Document, page: usize, w_mm: f32, y_mm: f32, h_mm: f32) {
    for (i, p) in doc.pages.iter().enumerate() {
        let rects = issue_490_rects(p, w_mm);
        if i == page {
            assert_eq!(
                rects.len(),
                1,
                "page {i}: expected exactly one {w_mm}mm rect, got {rects:?}"
            );
            let (y, h) = rects[0];
            assert!(
                (y - y_mm).abs() < 0.05 && (h - h_mm).abs() < 0.05,
                "page {i}: expected the {w_mm}mm rect at y={y_mm}mm h={h_mm}mm, got y={y}mm h={h}mm"
            );
        } else {
            assert!(
                rects.is_empty(),
                "page {i}: the {w_mm}mm rect must not paint here, got {rects:?}"
            );
        }
    }
}

/// An absolute box inside a container that itself spans pages is still
/// out of flow: it is never bounced, so it cannot push the content that
/// follows. Same document with and without the box, same page count and
/// the same position for the following block.
#[test]
fn issue_490_absolute_box_in_a_multi_page_container_does_not_move_later_content() {
    let css = ".tall{position:relative;height:100mm}.badge{position:absolute;left:10mm;top:55mm;width:20mm;height:10mm;background:red}.after{width:40mm;height:10mm;background:blue}";
    let with = issue_490_doc(
        "<div class='tall'><div class='badge'></div></div><div class='after'></div>",
        css,
    );
    let without = issue_490_doc("<div class='tall'></div><div class='after'></div>", css);
    assert_eq!(with.pages.len(), without.pages.len());
    let after = |d: &super::Document| {
        d.pages
            .iter()
            .enumerate()
            .flat_map(|(i, p)| issue_490_rects(p, 40.0).into_iter().map(move |r| (i, r)))
            .collect::<Vec<_>>()
    };
    assert_eq!(after(&with), after(&without));
}

/// A small box in a containing block that spans pages is painted on the
/// page its top edge falls on, even where it would also fit the bottom
/// margin and bleed of the page before. 10 mm margins give a 40 mm
/// content strip; the chapter spans pages, the badge at strip 42 mm is
/// page 2 at 10 + 2 = 12 mm.
#[test]
fn issue_490_badge_in_a_multi_page_chapter_is_not_pulled_into_the_previous_margin() {
    let doc = issue_490_doc_with_margins(
        "<div class='chapter'><div class='badge'></div></div>",
        ".chapter{position:relative;height:70mm}.badge{position:absolute;left:0;top:42mm;width:20mm;height:5mm;background:red}@page{bleed:3mm}",
        Margins::uniform(10.0 * MM),
    );
    assert_eq!(doc.pages.len(), 2);
    issue_490_assert_one(&doc, 1, 20.0, 12.0, 5.0);
}

/// GH #191: a paragraph whose lines the page flow moves down at a page
/// break grows by the same amount, so its painted background and bottom
/// border stay below its last line instead of running through it. The
/// gap from the last baseline to the bottom of the border box is the same
/// as for the paragraph laid out whole on one page.
#[test]
fn gh191_split_paragraph_paints_its_border_below_its_moved_lines() {
    let words: String = (0..160).map(|i| format!("word{i} ")).collect();
    let css = "body { margin: 0 } p { margin: 0; orphans: 1; widows: 1; \
               background-color: rgb(255, 255, 0); border-bottom: 3pt solid rgb(255, 0, 0) }";
    let gap = |spacer: f32| -> (usize, f32) {
        let html = format!("<div style=\"height: {spacer}pt\"></div><p>{words}</p>");
        let doc = render_document(&html, css, Margins::DEFAULT, 10);
        let last = doc.pages.len() - 1;
        let page = &doc.pages[last];
        let baseline = glyphs(page).iter().map(|g| g.y).fold(f32::MIN, f32::max);
        let border_bottom = page
            .fragments
            .iter()
            .filter_map(|f| match f {
                Fragment::Border(b) => Some(b.y + b.h),
                _ => None,
            })
            .fold(f32::MIN, f32::max);
        (last, border_bottom - baseline)
    };
    let (pages, whole) = gap(0.0);
    assert_eq!(pages, 0, "the paragraph fits one page on its own");
    // Spacers that put a page break inside the paragraph at different
    // phases, so a line straddles the break by different amounts.
    for spacer in [600.0, 605.0, 611.0, 617.0] {
        let (last, split) = gap(spacer);
        assert_eq!(last, 1, "spacer {spacer}: the paragraph breaks onto page 2");
        assert!(
            (split - whole).abs() < 0.05,
            "spacer {spacer}: border bottom {split:.3} below the last baseline, \
             {whole:.3} when whole"
        );
    }
}

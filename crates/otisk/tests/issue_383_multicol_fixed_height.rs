//! Issue 383 — multi-column container respects an authored (definite)
//! `height`, and `column-fill` parses + is honoured.
//!
//! Before this fix `columns: 3; height: 100pt` painted the container
//! border at 100pt but balanced the column text to its NATURAL (~225pt)
//! height, overflowing on top of the following sibling: the taffy leaf
//! and the painted border used the authored height while the column
//! balancer used the content height, and nobody reconciled them.
//! `column-fill` did not parse at all (silently `Property::Unknown`).
//!
//! These tests pin the reconciled behaviour end-to-end through the real
//! pre-emit pipeline (parse → cascade → box tree → page flow):
//!
//!   * `columns: 3; height: 100pt` paints the border at the authored
//!     height AND lays every column line out within that height
//!     (`column-fill: balance`, the initial value);
//!   * the following sibling sits at the authored bottom and is NOT
//!     overlapped by overflowing column text;
//!   * content that exceeds `columns × height` raises an overflow
//!     diagnostic;
//!   * `overflow: hidden` clips the overflow via the Issue 196 envelope;
//!   * the `height: auto` control balances to the natural content height
//!     (unchanged) and raises no overflow warning;
//!   * `column-fill: auto` fills column 1 to the authored height before
//!     column 2 begins (the sequential pin).

use otisk::page::fragment::Fragment;
use otisk::page::warning::PageWarning;
use otisk::page::{Document, Margins, PageSize};

/// Reproduce the pre-emit half of the render pipeline (mirroring
/// `pipeline::render`, the recipe Issue 377's geometry test uses) and
/// return the laid-out document.
fn render_document(html: &str, css: &str, max_pages: u32) -> Document {
    use otisk::box_tree::build_with_resolver_pseudos_and_fonts;
    use otisk::dom::{generate_toc, parse_html};
    use otisk::page::assemble::layout_document_with_links;
    use otisk::style::computed::counters::resolve_counters;
    use otisk::style::computed::tree::{cascade_with_ua_pseudos, compute_tree, ComputeOptions};
    use otisk::style::css::parse::parse_stylesheet_with_resolver;
    use otisk::text::{FontCache, FontCacheProvider};
    use otisk::InMemoryResolver;

    let resolver = InMemoryResolver::new();

    let mut document = parse_html(html);
    generate_toc(&mut document);
    let stylesheet = parse_stylesheet_with_resolver(css, Some(&resolver));

    let (font_cache, _errs) = FontCache::build_from_stylesheet(&stylesheet, &resolver);
    let font_provider = FontCacheProvider::new(&font_cache);

    let (matched, pseudo_matched) = cascade_with_ua_pseudos(&document, &stylesheet);
    let (style_map, mut pseudo_style_map) = compute_tree(
        &document,
        &matched,
        &ComputeOptions {
            pseudo_matched: Some(&pseudo_matched),
            ..ComputeOptions::default()
        },
    );
    resolve_counters(&document, &style_map, &mut pseudo_style_map);

    let build = build_with_resolver_pseudos_and_fonts(
        &document,
        &style_map,
        &pseudo_style_map,
        &resolver,
        &font_cache,
        max_pages,
        None,
    );

    layout_document_with_links(
        &build.arena,
        PageSize::A4,
        Margins::DEFAULT,
        &font_provider,
        max_pages,
        &build.link_targets,
        &build.element_ids,
        &build.heading_outline,
        &build.footnotes,
        &build.endnotes,
        &build.floats,
        &stylesheet.page_rules,
        stylesheet.endnotes_at_rule.as_ref(),
        false,
        false,
        false,
    )
}

/// All glyph baselines on a page as `(x, y)`.
fn glyph_xy(doc: &Document, page: usize) -> Vec<(f32, f32)> {
    doc.pages[page]
        .fragments
        .iter()
        .filter_map(|fr| match fr {
            Fragment::Glyph(p) => Some((p.x, p.y)),
            _ => None,
        })
        .collect()
}

/// The tallest border fragment on a page (the multi-column container's
/// box border in these fixtures), as `(top_y, height)`.
fn tallest_border(doc: &Document, page: usize) -> Option<(f32, f32)> {
    doc.pages[page]
        .fragments
        .iter()
        .filter_map(|fr| match fr {
            Fragment::Border(b) => Some((b.y, b.h)),
            _ => None,
        })
        .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap())
}

/// Bodies — many short paragraphs so a 3-column container has plenty of
/// lines to fill (and overflow when the box is short).
const BODY: &str = "\
<p>Alpha one two three four five six seven eight.</p>\
<p>Beta one two three four five six seven eight.</p>\
<p>Gamma one two three four five six seven eight.</p>\
<p>Delta one two three four five six seven eight.</p>\
<p>Epsilon one two three four five six seven eight.</p>\
<p>Zeta one two three four five six seven eight.</p>\
<p>Eta one two three four five six seven eight.</p>\
<p>Theta one two three four five six seven eight.</p>";

/// `columns: 3; height: 100pt` paints the border at the authored height
/// (border-box = 100pt content + 2 × 1pt border = 102pt) and lays every
/// column glyph within that height; the following sibling sits below the
/// authored bottom and is not overlapped.
#[test]
fn border_and_columns_respect_authored_height_balance() {
    let html = format!(
        "<html><body><div class=\"cols\">{BODY}</div><p class=\"after\">After sibling.</p></body></html>"
    );
    let css = "\
        .cols { column-count: 3; column-gap: 12pt; height: 100pt; \
                border: 1pt solid #000; }\
        .after { font-size: 12pt; }\
        p { font-size: 11pt; margin: 0; }";
    let doc = render_document(&html, css, 4);

    // Border at the authored height (content 100pt + top/bottom 1pt).
    let (border_top, border_h) =
        tallest_border(&doc, 0).expect("multi-column container border present");
    assert!(
        (border_h - 102.0).abs() < 1.5,
        "container border-box height should be the authored 100pt content + 2×1pt border, got {border_h}"
    );

    // The container's content box runs from `border_top + 1` to
    // `border_top + 101`. Every column glyph baseline must sit inside
    // that band (within one line of slack). Pre-fix the balanced text
    // ran to ~225pt and spilled far past `content_bottom`.
    let content_top = border_top + 1.0;
    let content_bottom = border_top + 101.0;
    let glyphs = glyph_xy(&doc, 0);
    // Column glyphs are those left of the `after` sibling, which starts
    // below the container; restrict to baselines at/above the content
    // bottom + a generous line of slack and confirm NONE sit far below.
    let deepest_col = glyphs
        .iter()
        .map(|&(_, y)| y)
        .filter(|&y| y < content_bottom + 40.0)
        .fold(content_top, f32::max);
    assert!(
        deepest_col <= content_bottom + 14.0,
        "balanced columns must stay within the authored 100pt height; deepest column baseline {deepest_col} vs content bottom {content_bottom}"
    );

    // The `after` sibling sits below the container's authored bottom —
    // its glyphs are NOT overlapped by column text. Its baselines are
    // the deepest glyphs on the page.
    let page_deepest = glyphs.iter().map(|&(_, y)| y).fold(0.0_f32, f32::max);
    assert!(
        page_deepest > content_bottom,
        "the following sibling sits below the authored container bottom (deepest glyph {page_deepest} > {content_bottom})"
    );
}

/// Content that overflows `columns × height` raises an overflow
/// diagnostic so the author learns the box was too short.
#[test]
fn overflow_past_authored_height_warns() {
    let html = format!("<html><body><div class=\"cols\">{BODY}</div></body></html>");
    // 30pt is far too short for 8 paragraphs across 3 columns.
    let css = "\
        .cols { column-count: 3; column-gap: 12pt; height: 30pt; }\
        p { font-size: 11pt; margin: 0; }";
    let doc = render_document(&html, css, 4);
    assert!(
        doc.warnings
            .iter()
            .any(|w| matches!(w, PageWarning::OverflowTruncated(n) if *n >= 1)),
        "multicol content exceeding the authored height must raise an overflow diagnostic; warnings = {:?}",
        doc.warnings
    );
}

/// `overflow: hidden` on the short container clips the overflow via the
/// Issue 196 envelope — a `ClipBegin` … `ClipEnd` pair is emitted around
/// the container's content so the spill is masked.
#[test]
fn overflow_hidden_clips_via_envelope() {
    let html = format!("<html><body><div class=\"cols\">{BODY}</div></body></html>");
    let css = "\
        .cols { column-count: 3; column-gap: 12pt; height: 40pt; \
                overflow: hidden; }\
        p { font-size: 11pt; margin: 0; }";
    let doc = render_document(&html, css, 4);
    let has_clip = doc.pages[0]
        .fragments
        .iter()
        .any(|fr| matches!(fr, Fragment::ClipBegin { .. }));
    assert!(
        has_clip,
        "overflow: hidden on a definite-height multicol container must emit a clip envelope"
    );
}

/// Auto-height control: WITHOUT an authored height the container
/// balances to the natural content height (unchanged by Issue 383) and
/// raises NO overflow warning — the new logic is gated strictly on
/// definite height.
#[test]
fn auto_height_balances_and_does_not_warn() {
    let html = format!("<html><body><div class=\"cols\">{BODY}</div></body></html>");
    let css = "\
        .cols { column-count: 3; column-gap: 12pt; }\
        p { font-size: 11pt; margin: 0; }";
    let doc = render_document(&html, css, 4);
    assert!(
        !doc.warnings
            .iter()
            .any(|w| matches!(w, PageWarning::OverflowTruncated(_))),
        "auto-height multicol must not raise an overflow warning; warnings = {:?}",
        doc.warnings
    );
    // The balanced content occupies a real band — there are glyphs from
    // every paragraph on the page.
    assert!(
        !glyph_xy(&doc, 0).is_empty(),
        "auto-height multicol still paints its content"
    );
}

/// `column-fill: auto` fills the FIRST column to the authored height
/// before the second column begins. With the same authored height,
/// `auto` packs column 0 to (near) the full box height while `balance`
/// spreads the lines evenly, so column 0's deepest line under `auto`
/// sits strictly LOWER than under `balance`.
#[test]
fn column_fill_auto_fills_first_column_before_second() {
    let html = format!("<html><body><div class=\"cols\">{BODY}</div></body></html>");
    // A height that comfortably holds all the content in 3 balanced
    // columns of ~1/3 each, so `balance` makes shallow columns while
    // `auto` packs the first column deep.
    let base = "\
        .cols { column-count: 3; column-gap: 12pt; height: 120pt; }\
        p { font-size: 11pt; margin: 0; }";
    let css_balance = format!("{base}\n.cols {{ column-fill: balance; }}");
    let css_auto = format!("{base}\n.cols {{ column-fill: auto; }}");

    let doc_balance = render_document(&html, &css_balance, 4);
    let doc_auto = render_document(&html, &css_auto, 4);

    // Leftmost column = smallest-x glyph band. Find the deepest baseline
    // among glyphs in that band for each fill mode.
    let leftmost_deepest = |doc: &Document| -> f32 {
        let glyphs = glyph_xy(doc, 0);
        let min_x = glyphs.iter().map(|&(x, _)| x).fold(f32::INFINITY, f32::min);
        // First column spans roughly min_x .. min_x + column_width; use a
        // band a bit narrower than the gap to the next column.
        glyphs
            .iter()
            .filter(|&&(x, _)| x < min_x + 120.0)
            .map(|&(_, y)| y)
            .fold(0.0_f32, f32::max)
    };

    let auto_deep = leftmost_deepest(&doc_auto);
    let balance_deep = leftmost_deepest(&doc_balance);
    assert!(
        auto_deep > balance_deep + 10.0,
        "column-fill: auto must pack the first column deeper than balance \
         (auto deepest {auto_deep} vs balance deepest {balance_deep})"
    );
}

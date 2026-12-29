//! Issue 418 — `counter(page, <style>)` style threading + multi-digit
//! substitution geometry.
//!
//! Two halves, same feature:
//!
//! 1. **Style threading (closes DEVIATIONS Issue 49.1).** The
//!    `counter(page, lower-roman)` style argument parsed onto
//!    `PageCounterRef.style` was dropped at the ref→glyph hop, so
//!    front-matter roman folios (`i`, `ii`, `iii`) rendered as
//!    `1`, `2`, `3`. The `PageCounterTag` glyph carrier now threads
//!    the declared style end-to-end.
//! 2. **Honest reservation + right anchor (the Issue 344 treatment).**
//!    A substituted value wider than its placeholder ("Page 12 of
//!    120") used to overlap the following text because the
//!    substitution never reflows. Layout now reserves the worst-case
//!    width up front (exact formatted width in margin boxes, the
//!    `max_pages` digit count in body flow) and the substitution
//!    right-anchors into the reservation.
//!
//! These tests pin both halves end-to-end through the real pre-emit
//! pipeline (parse → cascade → box tree → page flow → margin-box emit
//! → page-counter substitution).

use otisk::page::fragment::Fragment;
use otisk::page::{BodyFontDefaults, Document, Margins, PageSize};

/// Reproduce the pre-emit half of the render pipeline (the same recipe
/// `tests/issue_344_target_counter_geometry.rs` uses, plus the Issue 51
/// margin-box emit and the Issue 49/418 page-counter substitution this
/// test pins) and return the laid-out document.
fn render_document(html: &str, css: &str, max_pages: u32) -> Document {
    use otisk::box_tree::build_with_resolver_pseudos_and_fonts;
    use otisk::dom::parse_html;
    use otisk::page::assemble::layout_document_with_links;
    use otisk::style::computed::counters::resolve_counters;
    use otisk::style::computed::tree::{cascade_with_ua_pseudos, compute_tree, ComputeOptions};
    use otisk::style::css::parse::parse_stylesheet_with_resolver;
    use otisk::text::{FontCache, FontCacheProvider};
    use otisk::InMemoryResolver;

    let resolver = InMemoryResolver::new();

    let document = parse_html(html);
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

    let mut doc = layout_document_with_links(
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
    );

    // Issue 51 — margin boxes (the canonical `counter(page)` consumer),
    // then Issue 49/418 — page-counter substitution. Mirrors the
    // pipeline's Step 7b' → 7a ordering.
    let per_page_strings: otisk::style::running::PerPageStrings = Vec::new();
    let running_elements: otisk::style::running::RunningElements =
        std::collections::BTreeMap::new();
    let body_defaults = BodyFontDefaults::default();
    otisk::page::emit_margin_boxes(
        &mut doc,
        &stylesheet.page_rules,
        &body_defaults,
        &per_page_strings,
        &running_elements,
        &build.arena,
        &font_provider,
    );
    otisk::page::substitute_page_counters(&mut doc, &font_provider);
    doc
}

/// HTML with `n` sections forced onto separate pages (the first
/// section flows naturally on page 1; the rest carry
/// `break-before: page`).
fn n_page_html(n: usize) -> String {
    let mut out = String::from("<body>");
    for i in 0..n {
        let class = if i == 0 { "" } else { " class=\"brk\"" };
        out.push_str(&format!("<section{class}><p>Page body {i}</p></section>"));
    }
    out.push_str("</body>");
    out
}

const BREAK_CSS: &str = "section.brk { break-before: page; }\n";

/// `(x, advance, char)` per glyph in the page's bottom margin strip
/// (the `@bottom-*` band), sorted by x.
fn footer_glyphs(doc: &Document, page: usize) -> Vec<(f32, f32, char)> {
    let p = &doc.pages[page];
    let band_top = p.size.height() - p.margins.bottom;
    let mut out: Vec<(f32, f32, char)> = p
        .fragments
        .iter()
        .filter_map(|fr| match fr {
            Fragment::Glyph(g) if g.y > band_top => Some((
                g.x,
                g.glyph.advance,
                g.glyph.codepoint.and_then(char::from_u32)?,
            )),
            _ => None,
        })
        .collect();
    out.sort_by(|a, b| a.0.partial_cmp(&b.0).expect("finite x"));
    out
}

fn footer_text(doc: &Document, page: usize) -> String {
    footer_glyphs(doc, page).iter().map(|g| g.2).collect()
}

/// (a) `@page { @bottom-center { content: counter(page, lower-roman) } }`
/// renders `iv` on page 4 — the roman front-matter folio case from
/// DEVIATIONS Issue 49.1.
#[test]
fn issue_418_lower_roman_folio_renders_iv_on_page_4() {
    let css =
        format!("{BREAK_CSS}@page {{ @bottom-center {{ content: counter(page, lower-roman); }} }}");
    let doc = render_document(&n_page_html(4), &css, 100);
    assert_eq!(doc.pages.len(), 4, "fixture must span 4 pages");
    assert_eq!(
        footer_text(&doc, 3),
        "iv",
        "counter(page, lower-roman) must render the roman folio `iv` on page 4, \
         not the decimal fallback `4`"
    );
    // Front-matter sweep: i, ii, iii on the first three pages.
    assert_eq!(footer_text(&doc, 0), "i");
    assert_eq!(footer_text(&doc, 1), "ii");
    assert_eq!(footer_text(&doc, 2), "iii");
}

/// (b) `upper-roman` and `lower-alpha` variants reach the shared
/// `format_counter` core through the page path.
#[test]
fn issue_418_upper_roman_and_lower_alpha_variants() {
    let css = format!(
        "{BREAK_CSS}@page {{ @bottom-left {{ content: counter(page, upper-roman); }} \
         @bottom-right {{ content: counter(page, lower-alpha); }} }}"
    );
    let doc = render_document(&n_page_html(4), &css, 100);
    assert_eq!(doc.pages.len(), 4);
    // Page 4: upper-roman "IV" (bottom-left) + lower-alpha "d"
    // (bottom-right). The footer collector sorts by x, so the
    // left-slot folio comes first.
    assert_eq!(
        footer_text(&doc, 3),
        "IVd",
        "page 4 must render `IV` (upper-roman, @bottom-left) then `d` \
         (lower-alpha, @bottom-right)"
    );
}

/// (c) A 12-page document with
/// `@bottom-center { content: "Page " counter(page) " of " counter(pages) }`
/// — the multi-digit substitution must not overlap following text:
/// every adjacent glyph pair in the footer satisfies
/// `next.x >= prev.x + prev.advance` (within float tolerance), and the
/// substituted run is right-anchored inside its reservation.
#[test]
fn issue_418_multi_digit_footer_has_no_glyph_overlap() {
    let css = format!(
        "{BREAK_CSS}@page {{ @bottom-center {{ \
         content: \"Page \" counter(page) \" of \" counter(pages); }} }}"
    );
    let doc = render_document(&n_page_html(12), &css, 100);
    assert_eq!(doc.pages.len(), 12, "fixture must span 12 pages");

    // Page 12 footer reads "Page 12 of 12" — the 2-digit page number
    // substituted into the exact 2-digit reservation.
    assert_eq!(
        footer_text(&doc, 11).replace('\u{a0}', " "),
        "Page 12 of 12",
        "page 12 footer must read `Page 12 of 12`"
    );

    // Pin the geometry on every page: x-sorted footer glyphs never
    // overlap (the pre-418 left-anchored substitution made the `1` of
    // `12` collide with the ` of ` that followed it).
    for page in 0..12 {
        let glyphs = footer_glyphs(&doc, page);
        assert!(!glyphs.is_empty(), "page {page} must carry a footer");
        for pair in glyphs.windows(2) {
            let (x0, adv0, c0) = pair[0];
            let (x1, _, c1) = pair[1];
            assert!(
                x1 >= x0 + adv0 - 1e-3,
                "page {page}: glyph `{c1}` at x={x1} overlaps glyph `{c0}` \
                 (x={x0}, advance={adv0}, right edge={})",
                x0 + adv0
            );
        }
    }

    // Right anchor inside the reservation: the margin-box reservation
    // is exact (2 '0' digits for "12"), so the substituted digits are
    // contiguous with the surrounding literals — the gap between
    // "Page " and the `1` of `12` equals the inter-glyph gap of the
    // literal run (no reservation slack leaks into the rendered line).
    let glyphs = footer_glyphs(&doc, 11);
    let digit_one = glyphs
        .iter()
        .position(|g| g.2 == '1')
        .expect("footer must contain the digit 1");
    let before = glyphs[digit_one - 1];
    assert!(
        (glyphs[digit_one].0 - (before.0 + before.1)).abs() < 1e-3,
        "the substituted `1` must start exactly at the preceding glyph's right \
         edge (exact reservation, right anchor): prev right edge {}, got x={}",
        before.0 + before.1,
        glyphs[digit_one].0
    );
}

/// (c') The in-flow (K-P) path: `p::before` page counters on a 12-page
/// document reserve the `max_pages` digit count up front and
/// right-anchor the substitution — no glyph overlap anywhere in the
/// generated run.
#[test]
fn issue_418_in_flow_page_counter_does_not_overlap() {
    let css = format!(
        "{BREAK_CSS}p::before {{ \
         content: \"Page \" counter(page) \" of \" counter(pages) \": \"; }}"
    );
    let doc = render_document(&n_page_html(12), &css, 100);
    assert_eq!(doc.pages.len(), 12, "fixture must span 12 pages");
    for (page, p) in doc.pages[..12].iter().enumerate() {
        // Collect ALL glyphs on the page line-by-line (group by y) and
        // assert x-monotonicity with no overlap inside each line.
        let mut by_line: std::collections::BTreeMap<i64, Vec<(f32, f32, u32)>> =
            std::collections::BTreeMap::new();
        for fr in &p.fragments {
            if let Fragment::Glyph(g) = fr {
                #[allow(clippy::cast_possible_truncation)]
                let key = (g.y * 100.0).round() as i64;
                by_line
                    .entry(key)
                    .or_default()
                    .push((g.x, g.glyph.advance, g.glyph.glyph_id));
            }
        }
        for (line, mut glyphs) in by_line {
            glyphs.sort_by(|a, b| a.0.partial_cmp(&b.0).expect("finite x"));
            for pair in glyphs.windows(2) {
                assert!(
                    pair[1].0 >= pair[0].0 + pair[0].1 - 1e-3,
                    "page {page} line {line}: glyph at x={} overlaps previous \
                     (x={}, advance={})",
                    pair[1].0,
                    pair[0].0,
                    pair[0].1
                );
            }
        }
    }
}

/// (d) Decimal single-digit folios keep their pre-418 geometry: on a
/// document whose page numbers are all one digit, the `@bottom-center`
/// folio is exactly one glyph centred in the page (the reservation is
/// sized from the exact formatted value, so no slack shifts the slot
/// alignment — existing decimal fixtures stay byte-identical).
#[test]
fn issue_418_single_digit_decimal_folio_stays_centred() {
    let css = format!("{BREAK_CSS}@page {{ @bottom-center {{ content: counter(page); }} }}");
    let doc = render_document(&n_page_html(3), &css, 100);
    assert_eq!(doc.pages.len(), 3);
    for page in 0..3 {
        let glyphs = footer_glyphs(&doc, page);
        assert_eq!(
            glyphs.len(),
            1,
            "page {page}: a single-digit decimal folio must stay one glyph"
        );
        let (x, advance, c) = glyphs[0];
        assert_eq!(c, char::from_digit(page as u32 + 1, 10).expect("digit"));
        let page_w = doc.pages[page].size.width();
        let centre = x + advance / 2.0;
        assert!(
            (centre - page_w / 2.0).abs() < advance,
            "page {page}: the folio must stay centred (centre={centre}, \
             page centre={})",
            page_w / 2.0
        );
    }
}

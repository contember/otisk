//! Issue 344 — `target-counter()` folio substitution geometry.
//!
//! The Issue 329 design reserved a single `'0'` placeholder digit and
//! substituted the resolved folio by pen-advance from the placeholder's
//! LEFT edge — a multi-digit folio extended past the TOC's right margin
//! (or into dot leaders) because the line is never re-measured. Issue
//! 344 replaces that with an honest multi-digit reservation (sized from
//! the `max_pages` resource limit) plus a right-anchored substitution.
//!
//! These tests pin the resulting geometry end-to-end through the real
//! pre-emit pipeline (parse → TOC generation → cascade → box tree →
//! page flow → target-counter substitution), with chapters forced onto
//! pages 5 / 42 / 128 so the TOC mixes 1-, 2- and 3-digit folios:
//!
//! * every folio's right edge stays inside the page content box;
//! * the flex TOC folio column is flush right — all three folios share
//!   ONE right edge regardless of digit count (the UA
//!   `.otisk-toc-entry { display:flex; justify-content:space-between }`
//!   cell is measured from the honest placeholder);
//! * no folio glyph overlaps the title glyphs on its own line;
//! * `text-transform` on the entry (Issue 342 flatten-time transform)
//!   does not break the placeholder byte ranges;
//! * a dangling target id surfaces the new `W0023`
//!   `TargetCounterTargetNotFound` warning through `Engine::render`
//!   (EN + CS), instead of a silent `0`.

use otisk::page::fragment::Fragment;
use otisk::page::{Document, Margins, PageSize};
use otisk::{DiagCode, Engine, Severity};

/// Reproduce the pre-emit half of the render pipeline (the same recipe
/// the Issue 299 overlap gate uses, plus the Issue 329 TOC generation
/// and the Issue 344 target-counter substitution this test pins) and
/// return the laid-out document.
///
/// `max_pages` is threaded to BOTH the box-tree build (placeholder
/// digit reservation) and the page-flow loop (page cap) — mirroring
/// `pipeline::render`.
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

    let dangling = otisk::page::substitute_target_counters(&mut doc, &font_provider);
    assert!(
        dangling.is_empty(),
        "geometry fixtures must not produce dangling targets; got {dangling:?}"
    );
    doc
}

/// `(x, right_edge, baseline_y, codepoint)` per glyph on a page.
fn glyphs_on(doc: &Document, page: usize) -> Vec<(f32, f32, f32, char)> {
    doc.pages[page]
        .fragments
        .iter()
        .filter_map(|fr| match fr {
            Fragment::Glyph(p) => {
                let cp = p.glyph.codepoint.and_then(char::from_u32)?;
                Some((p.x, p.x + p.glyph.advance, p.y, cp))
            }
            _ => None,
        })
        .collect()
}

/// Group the page's glyphs into lines by baseline `y` (0.5 pt
/// tolerance), returning per line the digit glyphs and the non-digit
/// (title) glyphs, each as `(x, right_edge, codepoint)` sorted by `x`.
#[allow(clippy::type_complexity)]
fn toc_lines(doc: &Document, page: usize) -> Vec<(Vec<(f32, f32, char)>, Vec<(f32, f32, char)>)> {
    let mut glyphs = glyphs_on(doc, page);
    glyphs.sort_by(|a, b| {
        a.2.partial_cmp(&b.2)
            .unwrap()
            .then(a.0.partial_cmp(&b.0).unwrap())
    });
    let mut lines: Vec<(f32, Vec<(f32, f32, char)>)> = Vec::new();
    for (x, right, y, cp) in glyphs {
        match lines.last_mut() {
            Some((line_y, glyphs)) if (y - *line_y).abs() < 0.5 => glyphs.push((x, right, cp)),
            _ => lines.push((y, vec![(x, right, cp)])),
        }
    }
    lines
        .into_iter()
        .map(|(_, glyphs)| {
            let (digits, rest): (Vec<_>, Vec<_>) = glyphs
                .into_iter()
                .partition(|(_, _, cp)| cp.is_ascii_digit());
            (digits, rest)
        })
        .filter(|(digits, _)| !digits.is_empty())
        .collect()
}

/// Chapters forced onto pages 5, 42 and 128 (the spec's acceptance
/// folios) by `break-before: page` filler divs. Titles are letter-only
/// so every ASCII digit on the TOC page is a substituted folio glyph.
fn acceptance_html() -> String {
    let mut html = String::from("<body>\n  <section otisk-toc-list></section>\n");
    // TOC is page 1. Chapter "Alfa" must land on page 5 → 3 filler
    // pages first (2, 3, 4).
    for _ in 0..3 {
        html.push_str("  <div class=\"filler\">f</div>\n");
    }
    html.push_str("  <h1 otisk-toc>Alfa</h1>\n");
    // "Beta" on page 42 → 36 fillers (pages 6..=41).
    for _ in 0..36 {
        html.push_str("  <div class=\"filler\">f</div>\n");
    }
    html.push_str("  <h1 otisk-toc>Beta</h1>\n");
    // "Gama" on page 128 → 85 fillers (pages 43..=127).
    for _ in 0..85 {
        html.push_str("  <div class=\"filler\">f</div>\n");
    }
    html.push_str("  <h1 otisk-toc>Gama</h1>\n</body>\n");
    html
}

const ACCEPTANCE_CSS: &str = ".filler, h1 { break-before: page; }";

#[test]
fn folio_column_is_flush_right_and_inside_the_content_box() {
    let doc = render_document(&acceptance_html(), ACCEPTANCE_CSS, 150);
    let lines = toc_lines(&doc, 0);
    assert_eq!(
        lines.len(),
        3,
        "TOC page must carry exactly three folio-bearing entry lines"
    );

    // The resolved folios read 5 / 42 / 128 — 1-, 2- and 3-digit.
    let folio_text: Vec<String> = lines
        .iter()
        .map(|(digits, _)| digits.iter().map(|(_, _, cp)| *cp).collect())
        .collect();
    assert_eq!(folio_text, vec!["5", "42", "128"]);

    // 1) Right edge inside the content box (A4 − default 25 mm right
    //    margin), for every digit count.
    let content_right = PageSize::A4.width() - Margins::DEFAULT.right;
    let right_edges: Vec<f32> = lines
        .iter()
        .map(|(digits, _)| digits.iter().map(|(_, r, _)| *r).fold(f32::MIN, f32::max))
        .collect();
    for (edge, folio) in right_edges.iter().zip(&folio_text) {
        assert!(
            *edge <= content_right + 0.05,
            "folio {folio} right edge {edge} must stay inside the content box ({content_right})"
        );
    }

    // 2) Flush-right folio column: 1-, 2- and 3-digit folios share ONE
    //    right edge (the Issue 344 right anchor in the flex cell the UA
    //    TOC measures from the honest placeholder).
    let max_edge = right_edges.iter().copied().fold(f32::MIN, f32::max);
    for (edge, folio) in right_edges.iter().zip(&folio_text) {
        assert!(
            (edge - max_edge).abs() < 0.05,
            "folio {folio} right edge {edge} must align with the column edge {max_edge}"
        );
    }

    // 3) No overlap: every folio's left edge clears its own line's
    //    title glyphs (1→2-digit and 1→3-digit growth stays inside the
    //    reservation instead of spilling over what follows/precedes).
    for (digits, title) in &lines {
        let folio_left = digits.iter().map(|(x, _, _)| *x).fold(f32::MAX, f32::min);
        let title_right = title.iter().map(|(_, r, _)| *r).fold(f32::MIN, f32::max);
        assert!(
            folio_left >= title_right,
            "folio glyphs (left edge {folio_left}) must not overlap the title (right edge {title_right})"
        );
    }
}

/// Issue 342 composition — `text-transform` runs at flatten time with a
/// counter-placeholder offset map; the (now multi-byte) target-counter
/// placeholder must survive the transform and still resolve.
#[test]
fn text_transform_on_the_entry_keeps_folios_resolving() {
    let html = "<body>\n  <section otisk-toc-list></section>\n  <h1 otisk-toc>Alfa</h1>\n</body>";
    let css = "h1 { break-before: page; } .otisk-toc-entry { text-transform: uppercase; }";
    let doc = render_document(html, css, 100);
    let lines = toc_lines(&doc, 0);
    assert_eq!(lines.len(), 1, "one folio-bearing TOC line expected");
    let folio: String = lines[0].0.iter().map(|(_, _, cp)| *cp).collect();
    assert_eq!(
        folio, "2",
        "uppercased entry must still resolve its folio through the placeholder offset map"
    );
}

#[test]
fn dangling_target_emits_w0023_warning() {
    let html = r##"<body><p>See the missing chapter<span class="ref"></span>.</p></body>"##;
    let css = r##".ref::after { content: target-counter(url(#nope), page); }"##;
    let result = Engine::builder()
        .build()
        .expect("engine build")
        .render(html, css)
        .expect("render");

    let warning = result
        .diagnostics
        .iter()
        .find(|d| d.code == DiagCode::TargetCounterTargetNotFound)
        .expect("dangling target-counter must surface W0023 TargetCounterTargetNotFound");
    assert_eq!(warning.severity, Severity::Warning);
    assert!(
        warning.message.contains("nope"),
        "warning must name the dangling id; got {:?}",
        warning.message
    );
    assert_eq!(
        warning.args.get("id").map(String::as_str),
        Some("nope"),
        "structured args must carry the id for re-localisation"
    );
    // The GCPM fallback folio still renders (a literal 0, no stray
    // placeholder digits).
    let text = pdf_extract::extract_text_from_mem(&result.bytes).expect("extract text");
    assert!(
        text.contains('0'),
        "GCPM fallback folio 0 must render; got {text:?}"
    );
}

#[test]
fn dangling_target_warning_localises_to_czech() {
    let html = r##"<body><span class="ref"></span></body>"##;
    let css = r##".ref::after { content: target-counter(url(#chybi), page); }"##;
    let result = Engine::builder()
        .with_locale("cs")
        .build()
        .expect("engine build")
        .render(html, css)
        .expect("render");
    let warning = result
        .diagnostics
        .iter()
        .find(|d| d.code == DiagCode::TargetCounterTargetNotFound)
        .expect("dangling target-counter must surface W0023 under the cs locale too");
    assert!(
        warning.message.contains("nebyl nalezen") && warning.message.contains("chybi"),
        "CS message must read in Czech and echo the id; got {:?}",
        warning.message
    );
}

#[test]
fn resolved_targets_emit_no_warning() {
    let html = "<body>\n  <section otisk-toc-list></section>\n  <h1 otisk-toc>Alfa</h1>\n</body>";
    let css = "h1 { break-before: page; }";
    let result = Engine::builder()
        .build()
        .expect("engine build")
        .render(html, css)
        .expect("render");
    assert!(
        !result
            .diagnostics
            .iter()
            .any(|d| d.code == DiagCode::TargetCounterTargetNotFound),
        "fully-resolved cross-references must not warn; got {:?}",
        result.diagnostics
    );
}

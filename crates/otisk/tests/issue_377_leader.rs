//! Issue 377 — `content: leader('.')` book TOC dot leaders.
//!
//! CSS GCPM 3 §8: a `leader(<string> [, <length>])` is a repeating-
//! pattern filler that expands to consume the available space on the
//! line. The canonical book idiom
//! `content: leader('.') target-counter(attr(href), page)` renders the
//! chapter title flush left, the folio flush right, and a row of
//! vertically-aligned dots between them.
//!
//! These tests pin the resulting geometry end-to-end through the real
//! pre-emit pipeline (parse → TOC generation → cascade → box tree →
//! page flow → target-counter substitution), then over the emitted PDF
//! for the extraction check:
//!
//! * the leader fills to the line edge — the folio lands flush right;
//! * the dots align to ONE x grid across two TOC entries;
//! * the optional min-width second argument is honoured;
//! * a narrow line still keeps the leader at its minimum (no overflow
//!   of the title onto the folio, no folio past the content box);
//! * extraction recovers the dots as their literal `.` characters.

use otisk::page::fragment::Fragment;
use otisk::page::{Document, Margins, PageSize};
use otisk::Engine;

/// Reproduce the pre-emit half of the render pipeline (mirroring
/// `pipeline::render`, the same recipe Issue 344's geometry test uses)
/// and return the laid-out document.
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

    let _ = otisk::page::substitute_target_counters(&mut doc, &font_provider);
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

/// One glyph as `(x, right_edge, codepoint)`.
type GlyphRun = (f32, f32, char);

/// Group page glyphs into lines by baseline `y` (0.5 pt tolerance),
/// each line sorted left→right as `(x, right_edge, codepoint)`.
fn lines_on(doc: &Document, page: usize) -> Vec<Vec<GlyphRun>> {
    let mut glyphs = glyphs_on(doc, page);
    glyphs.sort_by(|a, b| {
        a.2.partial_cmp(&b.2)
            .unwrap()
            .then(a.0.partial_cmp(&b.0).unwrap())
    });
    let mut lines: Vec<(f32, Vec<GlyphRun>)> = Vec::new();
    for (x, right, y, cp) in glyphs {
        match lines.last_mut() {
            Some((line_y, gs)) if (y - *line_y).abs() < 0.5 => gs.push((x, right, cp)),
            _ => lines.push((y, vec![(x, right, cp)])),
        }
    }
    lines.into_iter().map(|(_, gs)| gs).collect()
}

/// One glyph run as `(x, right_edge)` pairs sorted left→right.
type Run = Vec<(f32, f32)>;

/// One leader-bearing TOC line split into its `(dots, folio_digits,
/// title)` runs.
type LeaderLine = (Run, Run, Run);

/// The TOC lines that carry at least one dot-leader glyph.
fn leader_lines(doc: &Document, page: usize) -> Vec<LeaderLine> {
    lines_on(doc, page)
        .into_iter()
        .filter(|line| line.iter().any(|(_, _, cp)| *cp == '.'))
        .map(|line| {
            let mut dots = Vec::new();
            let mut digits = Vec::new();
            let mut title = Vec::new();
            for (x, r, cp) in line {
                if cp == '.' {
                    dots.push((x, r));
                } else if cp.is_ascii_digit() {
                    digits.push((x, r));
                } else {
                    title.push((x, r));
                }
            }
            (dots, digits, title)
        })
        .collect()
}

/// Two chapters on pages 4 and 9 with a `leader('.')` between title and
/// folio (UA flex overridden back to `display: block`).
const TWO_ENTRY_HTML: &str = "<body>\n\
  <section otisk-toc-list></section>\n\
  <div class=\"filler\">f</div>\n\
  <div class=\"filler\">f</div>\n\
  <h1 otisk-toc>Alfa</h1>\n\
  <div class=\"filler\">f</div>\n\
  <div class=\"filler\">f</div>\n\
  <div class=\"filler\">f</div>\n\
  <div class=\"filler\">f</div>\n\
  <h1 otisk-toc>Bekonemonejnedelsi</h1>\n\
</body>\n";

const LEADER_CSS: &str = "\
  .filler, h1 { break-before: page; }\n\
  .otisk-toc-entry { display: block; }\n\
  .otisk-toc-title::after { content: leader('.'); }\n";

#[test]
fn leader_fills_to_line_edge_with_flush_right_folio() {
    let doc = render_document(TWO_ENTRY_HTML, LEADER_CSS, 50);
    let lines = leader_lines(&doc, 0);
    assert_eq!(
        lines.len(),
        2,
        "two leader-bearing TOC entry lines expected"
    );

    let content_right = PageSize::A4.width() - Margins::DEFAULT.right;
    for (dots, digits, title) in &lines {
        assert!(!dots.is_empty(), "each entry must paint dot glyphs");
        assert!(!digits.is_empty(), "each entry must carry a folio");
        // Folio is flush right: its right edge sits at the content edge.
        let folio_right = digits.iter().map(|(_, r)| *r).fold(f32::MIN, f32::max);
        assert!(
            (folio_right - content_right).abs() < 0.6,
            "folio right edge {folio_right} must land flush at the content edge {content_right}"
        );
        // The dots span the gap: leftmost dot starts after the title,
        // the run reaches toward the folio.
        let title_right = title.iter().map(|(_, r)| *r).fold(f32::MIN, f32::max);
        let dot_left = dots.iter().map(|(x, _)| *x).fold(f32::MAX, f32::min);
        let dot_right = dots.iter().map(|(_, r)| *r).fold(f32::MIN, f32::max);
        let folio_left = digits.iter().map(|(x, _)| *x).fold(f32::MAX, f32::min);
        assert!(
            dot_left >= title_right - 0.6,
            "dots must start after the title"
        );
        assert!(
            dot_right <= folio_left + 0.6,
            "dots must not overrun the folio"
        );
        // The leader actually fills meaningful width, not a single dot.
        assert!(
            dot_right - dot_left > 50.0,
            "leader fill width {} too small — the leader is not expanding to the line",
            dot_right - dot_left
        );
    }
}

#[test]
fn dots_align_vertically_across_entries() {
    let doc = render_document(TWO_ENTRY_HTML, LEADER_CSS, 50);
    let lines = leader_lines(&doc, 0);
    assert_eq!(lines.len(), 2);

    // The dot grid is measured from the line's right edge, so the
    // rightmost dot of every entry shares ONE x lattice even though the
    // titles differ in length. Compare the rightmost dot's right edge.
    let right_edges: Vec<f32> = lines
        .iter()
        .map(|(dots, _, _)| dots.iter().map(|(_, r)| *r).fold(f32::MIN, f32::max))
        .collect();
    assert!(
        (right_edges[0] - right_edges[1]).abs() < 0.05,
        "dot columns must align on one x grid; got {right_edges:?}"
    );

    // And the inter-dot spacing matches: the left edges modulo the
    // pattern advance coincide (same lattice). Check the leftmost dots
    // are congruent modulo the per-dot advance.
    let advance = lines[0]
        .0
        .windows(2)
        .map(|w| w[1].0 - w[0].0)
        .next()
        .expect("at least two dots");
    assert!(advance > 0.0, "dot advance must be positive");
    for (dots, _, _) in &lines {
        for w in dots.windows(2) {
            assert!(
                (w[1].0 - w[0].0 - advance).abs() < 0.05,
                "dot spacing must be uniform on the lattice"
            );
        }
    }
}

#[test]
fn min_width_second_arg_is_honored() {
    // A wide min-width on a short title forces a long leader run even
    // though the natural slack would be smaller; the leader reserves at
    // least the declared width.
    let css = "\
      .filler, h1 { break-before: page; }\n\
      .otisk-toc-entry { display: block; }\n\
      .otisk-toc-title::after { content: leader('.', 200pt); }\n";
    let html = "<body>\n\
      <section otisk-toc-list></section>\n\
      <h1 otisk-toc>Hi</h1>\n\
    </body>\n";
    let doc = render_document(html, css, 50);
    let lines = leader_lines(&doc, 0);
    assert_eq!(lines.len(), 1);
    let (dots, _, _) = &lines[0];
    let dot_left = dots.iter().map(|(x, _)| *x).fold(f32::MAX, f32::min);
    let dot_right = dots.iter().map(|(_, r)| *r).fold(f32::MIN, f32::max);
    assert!(
        dot_right - dot_left >= 150.0,
        "min-width 200pt must reserve a long leader run; got fill {}",
        dot_right - dot_left
    );
}

#[test]
fn narrow_line_does_not_overflow_the_content_box() {
    // A very long title on a narrow column leaves little room. The
    // leader falls back to its minimum (one pattern repeat) and the
    // folio must still not spill past the content box right edge.
    let css = "\
      .filler, h1 { break-before: page; }\n\
      .otisk-toc-entry { display: block; width: 140pt; }\n\
      .otisk-toc-title::after { content: leader('.'); }\n";
    let html = "<body>\n\
      <section otisk-toc-list></section>\n\
      <h1 otisk-toc>Nejdelsimoznynazevkapitolyjakyjsemkdyvidel</h1>\n\
    </body>\n";
    let doc = render_document(html, css, 50);
    // Every glyph on the TOC page stays inside the content box.
    let content_right = PageSize::A4.width() - Margins::DEFAULT.right;
    for (_, right, _, _) in glyphs_on(&doc, 0) {
        assert!(
            right <= content_right + 1.0,
            "glyph right edge {right} overflows content box {content_right}"
        );
    }
}

#[test]
fn extraction_recovers_the_dots() {
    let result = Engine::builder()
        .build()
        .expect("engine build")
        .render(TWO_ENTRY_HTML, LEADER_CSS)
        .expect("render");
    let text = pdf_extract::extract_text_from_mem(&result.bytes).expect("extract text");
    assert!(
        text.contains("...."),
        "extracted text must contain a run of leader dots; got {text:?}"
    );
    // The dots are real glyphs between the title and folio — search /
    // copy-paste recovers them, so the folio is reachable after the run.
    assert!(text.contains("Alfa"), "title must extract");
}

//! GH #191: a line that straddles the bottom of a page's content area
//! moves to the next page, and the per-page offset does not accumulate.
//!
//! The page flow used to choose where an inline-bearing block splits by
//! the first line whose *top* lands on the next page. A line that started
//! on the page and ran past its bottom stayed there, the block overshot the
//! content area, and every later block shifted down by the overshoot: on
//! the issue's repro 1.16 pt per page, until by page 12 a baseline sat
//! below the page edge and the PDF cut the glyphs off.
//!
//! The assertions read both the layout report (#174) and the emitted PDF's
//! per-glyph `Tm` baselines, so the fix is held to what is painted.

use otisk::{Engine, LayoutQuery, LayoutReport};

const PROSE: &str = "Lorem ipsum dolor sit amet, consectetur adipiscing elit, sed do \
    eiusmod tempor incididunt ut labore et dolore magna aliqua. Ut enim ad minim veniam, \
    quis nostrud exercitation ullamco laboris nisi ut aliquip ex ea commodo consequat.";

/// The issue's page: 300 × 300 pt, 10 pt margins, so the content area runs
/// from y = 10 to y = 290 on every page.
const PAGE_CSS: &str = "@page { size: 300pt 300pt; margin: 10pt } body { margin: 0 }";
const CONTENT_TOP: f32 = 10.0;
const CONTENT_BOTTOM: f32 = 290.0;
const PAGE_HEIGHT: f32 = 300.0;

fn html(paragraphs: usize) -> String {
    let body: String = (0..paragraphs)
        .map(|i| format!("<p id=\"p{i}\">{PROSE}</p>"))
        .collect();
    format!("<html><body><div id=\"all\">{body}</div></body></html>")
}

fn report(html: &str, css: &str) -> LayoutReport {
    Engine::builder()
        .build()
        .unwrap()
        .layout_report(html, css, &LayoutQuery::ids(["all"]))
        .unwrap()
}

fn pdf(html: &str, css: &str) -> Vec<u8> {
    Engine::builder()
        .build()
        .unwrap()
        .render(html, css)
        .unwrap()
        .bytes
}

/// Every per-glyph baseline in the PDF, per page, in PDF space (y up).
/// The content streams come one per page for a document like these (no
/// images, no form XObjects).
fn pdf_baselines(pdf: &[u8]) -> Vec<Vec<f32>> {
    let mut pages = Vec::new();
    let mut cursor = 0_usize;
    while let Some(rel) = pdf[cursor..].windows(7).position(|w| w == b"stream\n") {
        let at = cursor + rel;
        let dict_start = (0..at)
            .rev()
            .find(|&i| pdf[i..].starts_with(b"<<"))
            .unwrap_or(0);
        let dict = String::from_utf8_lossy(&pdf[dict_start..at]).into_owned();
        let start = at + b"stream\n".len();
        let Some(len) = pdf[start..]
            .windows(b"\nendstream".len())
            .position(|w| w == b"\nendstream")
        else {
            break;
        };
        if dict.contains("/FlateDecode") && !dict.contains("/Image") {
            if let Ok(d) = miniz_oxide::inflate::decompress_to_vec_zlib(&pdf[start..start + len]) {
                let text = String::from_utf8_lossy(&d).into_owned();
                let ys: Vec<f32> = text
                    .lines()
                    .filter_map(|line| {
                        let t: Vec<&str> = line.split_whitespace().collect();
                        (t.len() == 7 && t[6] == "Tm" && t[..4] == ["1", "0", "0", "1"])
                            .then(|| t[5].parse().ok())
                            .flatten()
                    })
                    .collect();
                if !ys.is_empty() {
                    pages.push(ys);
                }
            }
        }
        cursor = start + len + b"\nendstream".len();
    }
    pages
}

/// The issue's repro: 40 paragraphs over a dozen pages. Every line box lies
/// inside the content area, so no line reaches past the page.
#[test]
fn gh191_no_line_runs_past_the_content_area() {
    let html = html(40);
    let r = report(&html, PAGE_CSS);
    assert!(r.pages.len() >= 12, "the repro runs over a dozen pages");
    let all = r.element("all").unwrap();
    for line in &all.lines {
        let bottom = line.rect.y + line.rect.height;
        assert!(
            line.rect.y >= CONTENT_TOP - 0.02 && bottom <= CONTENT_BOTTOM + 0.02,
            "page {}: line {:.3}..{bottom:.3} outside the content area {CONTENT_TOP}..{CONTENT_BOTTOM}",
            line.page,
            line.rect.y
        );
    }
    assert!(!all.clipped, "nothing of the text is cut off");
}

/// No drift: a paragraph that continues from the previous page starts
/// exactly at the content top, and one that begins a page starts no lower
/// than one paragraph margin (12 pt) below it (a top margin that crosses a
/// break is not truncated yet, #198). The bug moved every page 1.16 pt
/// lower than the last, without bound: by page 12, 12.8 pt.
#[test]
fn gh191_each_page_starts_at_the_content_top() {
    let html = html(40);
    let ids: Vec<String> = (0..40).map(|i| format!("p{i}")).collect();
    let r = Engine::builder()
        .build()
        .unwrap()
        .layout_report(
            &html,
            PAGE_CSS,
            &LayoutQuery::ids(ids.iter().map(String::as_str)),
        )
        .unwrap();
    let mut continued = 0;
    for page in 1..r.pages.len() {
        let (id, first) = ids
            .iter()
            .filter_map(|id| {
                let el = r.element(id).unwrap();
                el.lines.iter().find(|l| l.page == page).map(|l| (id, l))
            })
            .min_by(|a, b| a.1.rect.y.total_cmp(&b.1.rect.y))
            .unwrap_or_else(|| panic!("page {page} has a line"));
        let top = first.rect.y;
        let continues = r.element(id).unwrap().lines.iter().any(|l| l.page < page);
        if continues {
            continued += 1;
            assert!(
                (top - CONTENT_TOP).abs() < 0.05,
                "page {page}: {id} continues at {top:.3}"
            );
        } else {
            assert!(
                (CONTENT_TOP - 0.05..=CONTENT_TOP + 12.05).contains(&top),
                "page {page}: {id} begins at {top:.3}"
            );
        }
    }
    // Three paragraphs nearly fill a page, so most pages begin with a
    // paragraph; the check above must still have met a continuation.
    assert!(continued >= 1, "no page continues a paragraph");
}

/// The same held to the PDF: no glyph baseline below the content area, so
/// nothing is painted past the page.
#[test]
fn gh191_no_baseline_below_the_content_area_in_the_pdf() {
    let html = html(40);
    let pages = pdf_baselines(&pdf(&html, PAGE_CSS));
    assert!(pages.len() >= 12);
    for (page, ys) in pages.iter().enumerate() {
        for &y in ys {
            let y_down = PAGE_HEIGHT - y;
            assert!(
                y_down <= CONTENT_BOTTOM + 0.02,
                "page {page}: a baseline at y {y_down:.3}, below the content bottom"
            );
        }
    }
}

/// The report and the PDF still agree, page by page.
#[test]
fn gh191_report_baselines_match_the_pdf() {
    let html = html(40);
    let r = report(&html, PAGE_CSS);
    let all = r.element("all").unwrap();
    let pages = pdf_baselines(&pdf(&html, PAGE_CSS));
    assert_eq!(pages.len(), r.pages.len());
    for (page, ys) in pages.iter().enumerate() {
        let mut from_pdf: Vec<f32> = ys.iter().map(|y| PAGE_HEIGHT - y).collect();
        from_pdf.sort_by(f32::total_cmp);
        from_pdf.dedup_by(|a, b| (*a - *b).abs() < 0.05);
        let from_report: Vec<f32> = all
            .lines
            .iter()
            .filter(|l| l.page == page)
            .map(|l| l.baseline)
            .collect();
        assert_eq!(from_pdf.len(), from_report.len(), "page {page}");
        for (a, b) in from_pdf.iter().zip(&from_report) {
            assert!((a - b).abs() < 0.02, "page {page}: pdf {a} report {b}");
        }
    }
}

/// With `widows: 2` (the default) a straddling fifth line pulls a second
/// line along: the paragraph splits 3 | 2.
#[test]
fn gh191_widows_still_apply() {
    let html = html(16);
    let r = Engine::builder()
        .build()
        .unwrap()
        .layout_report(&html, PAGE_CSS, &LayoutQuery::ids(["p2"]))
        .unwrap();
    let pages: Vec<usize> = r
        .element("p2")
        .unwrap()
        .lines
        .iter()
        .map(|l| l.page)
        .collect();
    assert_eq!(pages, [0, 0, 0, 1, 1]);
}

/// With `orphans: 1; widows: 1` only the straddling line moves: 4 | 1.
#[test]
fn gh191_without_widows_only_the_straddling_line_moves() {
    let html = html(16);
    let css = format!("{PAGE_CSS} p {{ orphans: 1; widows: 1 }}");
    let r = Engine::builder()
        .build()
        .unwrap()
        .layout_report(&html, &css, &LayoutQuery::ids(["p2"]))
        .unwrap();
    let p2 = r.element("p2").unwrap();
    let pages: Vec<usize> = p2.lines.iter().map(|l| l.page).collect();
    assert_eq!(pages, [0, 0, 0, 0, 1]);
    assert!(
        (p2.lines[4].rect.y - CONTENT_TOP).abs() < 0.02,
        "{:?}",
        p2.lines[4]
    );
}

/// A paragraph whose very first line straddles the page bottom moves to
/// the next page whole, even when `orphans: 1` would let a split keep a
/// single line behind (there is no line to keep).
#[test]
fn gh191_a_straddling_first_line_moves_the_whole_block() {
    // The spacer ends at y 276 (10 + 266), so the paragraph's first
    // 16.344 pt line would run to 292.344, past the content bottom at 290.
    let css =
        format!("{PAGE_CSS} #spacer {{ height: 266pt }} p {{ margin: 0; orphans: 1; widows: 1 }}");
    let html =
        format!("<html><body><div id=\"spacer\"></div><p id=\"p\">{PROSE}</p></body></html>");
    let r = Engine::builder()
        .build()
        .unwrap()
        .layout_report(&html, &css, &LayoutQuery::ids(["p"]))
        .unwrap();
    let p = r.element("p").unwrap();
    assert!(p.lines.iter().all(|l| l.page == 1), "{:?}", p.lines);
    assert!(
        (p.lines[0].rect.y - CONTENT_TOP).abs() < 0.02,
        "{:?}",
        p.lines[0]
    );
}

/// Every line box of `id`, as (page, top, bottom), and whether the report
/// says any of its content is cut off.
fn lines_of(html: &str, css: &str, id: &str) -> (Vec<(usize, f32, f32)>, bool) {
    let r = Engine::builder()
        .build()
        .unwrap()
        .layout_report(html, css, &LayoutQuery::ids([id]))
        .unwrap();
    let el = r.element(id).unwrap();
    let lines = el
        .lines
        .iter()
        .map(|l| (l.page, l.rect.y, l.rect.y + l.rect.height))
        .collect();
    (lines, el.clipped)
}

fn assert_inside_content_area(lines: &[(usize, f32, f32)]) {
    for &(page, top, bottom) in lines {
        assert!(
            top >= CONTENT_TOP - 0.02 && bottom <= CONTENT_BOTTOM + 0.02,
            "page {page}: line {top:.3}..{bottom:.3} outside the content area"
        );
    }
}

/// A paragraph that runs over several pages breaks cleanly at every page,
/// not only the first: its later pieces start at the page top, so without
/// a split at each break the last line of every later page would straddle.
#[test]
fn gh191_a_paragraph_over_several_pages_breaks_at_every_page() {
    let long = PROSE.repeat(12);
    let html =
        format!("<html><body><p>{PROSE}</p><p id=\"long\">{long}</p><p>{PROSE}</p></body></html>");
    let (lines, clipped) = lines_of(&html, PAGE_CSS, "long");
    let pages: std::collections::BTreeSet<usize> = lines.iter().map(|l| l.0).collect();
    assert!(
        pages.len() >= 3,
        "the paragraph spans {} pages",
        pages.len()
    );
    assert_inside_content_area(&lines);
    assert!(!clipped);
    // Every piece after the first starts at the content top.
    for &page in pages.iter().skip(1) {
        let top = lines.iter().find(|l| l.0 == page).unwrap().1;
        assert!(
            (top - CONTENT_TOP).abs() < 0.05,
            "page {page}: first line at {top:.3}"
        );
    }
}

/// The line positions count the paragraph's top padding and border: a
/// padded paragraph neither straddles the page bottom nor starts its next
/// piece below the page top.
#[test]
fn gh191_padding_and_border_count() {
    let css =
        format!("{PAGE_CSS} p {{ margin: 0; padding-top: 6pt; border-top: 2pt solid black }}");
    let (lines, clipped) = lines_of(&html(40), &css, "all");
    assert_inside_content_area(&lines);
    assert!(!clipped);

    let css = format!(
        "{PAGE_CSS} #spacer {{ height: 228pt }} \
         p {{ margin: 0; padding-top: 6pt; orphans: 1; widows: 1 }}"
    );
    let html =
        format!("<html><body><div id=\"spacer\"></div><p id=\"p\">{PROSE}</p></body></html>");
    let (lines, _) = lines_of(&html, &css, "p");
    assert_inside_content_area(&lines);
    let tail = lines.iter().find(|l| l.0 == 1).expect("a piece on page 2");
    assert!(
        (tail.1 - CONTENT_TOP).abs() < 0.05,
        "the tail starts at {:.3}",
        tail.1
    );
}

/// A floated paragraph whose line straddles the page bottom moves that
/// line, but the text beside the float stays level with it.
#[test]
fn gh191_a_straddling_float_does_not_push_the_text_beside_it() {
    let css = format!(
        "{PAGE_CSS} #spacer {{ height: 160pt }} p {{ margin: 0 }} \
         #float {{ float: left; width: 120pt }}"
    );
    let html = format!(
        "<html><body><div id=\"spacer\"></div><p id=\"float\">{PROSE}</p>\
         <p id=\"main\">{PROSE} {PROSE}</p></body></html>"
    );
    let (float, _) = lines_of(&html, &css, "float");
    let (main, _) = lines_of(&html, &css, "main");
    assert_inside_content_area(&float);
    assert!(
        float.iter().any(|l| l.0 == 1),
        "the float's tail moved: {float:?}"
    );
    assert!(
        (float[0].1 - main[0].1).abs() < 0.05,
        "float starts at {:.3}, the text beside it at {:.3}",
        float[0].1,
        main[0].1
    );
}

/// A `break-after: avoid` heading is not left alone at the page bottom
/// when the orphans rule moves the paragraph after it to the next page.
/// With a 250 pt spacer `main` stranded the heading even before #191;
/// with 240 pt only after the first version of this fix.
#[test]
fn gh191_a_keep_with_next_heading_follows_its_paragraph() {
    for spacer in [240, 250] {
        let css = format!(
            "{PAGE_CSS} #spacer {{ height: {spacer}pt }} p {{ margin: 0 }} \
             h2 {{ margin: 0; font-size: 12pt; line-height: 16pt; break-after: avoid }}"
        );
        let long = PROSE.repeat(6);
        let html = format!(
            "<html><body><div id=\"spacer\"></div><h2 id=\"h\">Heading</h2>\
             <p id=\"p\">{long}</p></body></html>"
        );
        let (heading, _) = lines_of(&html, &css, "h");
        let (body, _) = lines_of(&html, &css, "p");
        assert_eq!(
            heading[0].0, body[0].0,
            "spacer {spacer}: heading on page {}, its paragraph from page {}",
            heading[0].0, body[0].0
        );
    }
}

fn report_for(html: &str, css: &str, ids: &[&str]) -> LayoutReport {
    Engine::builder()
        .build()
        .unwrap()
        .layout_report(html, css, &LayoutQuery::ids(ids.iter().copied()))
        .unwrap()
}

/// The box around moved lines grows with them: an `overflow: hidden`
/// wrapper keeps every line of the text it holds, and its background
/// reaches the last one.
#[test]
fn gh191_a_wrapper_grows_with_the_moved_lines() {
    let body: String = (0..40)
        .map(|i| format!("<p id=\"p{i}\">{PROSE}</p>"))
        .collect();
    let html = format!(
        "<html><body><div id=\"wrap\" style=\"overflow:hidden;background:#eee\">{body}</div>\
         <p>After.</p></body></html>"
    );
    let r = report_for(&html, PAGE_CSS, &["wrap", "p39"]);
    let wrap = r.element("wrap").unwrap();
    assert!(!wrap.clipped, "the wrapper cuts none of its text");
    assert_eq!(wrap.lines.len(), 200, "40 paragraphs of 5 lines");
    assert_eq!(r.element("p39").unwrap().lines.len(), 5);
    let last = wrap.lines.last().unwrap();
    let frag = wrap.fragments.iter().find(|f| f.page == last.page).unwrap();
    assert!(
        frag.border_box.y + frag.border_box.height >= last.rect.y + last.rect.height - 0.05,
        "the wrapper ends at {:?}, its last line at {:?}",
        frag.border_box,
        last.rect
    );
}

/// The split paragraph's own box grows too, so its bottom border is drawn
/// below its moved last line, not through it.
#[test]
fn gh191_the_split_box_ends_below_its_moved_line() {
    let css = format!(
        "{PAGE_CSS} #spacer {{ height: 210pt }} \
         p {{ margin: 0; orphans: 1; widows: 1; background: #ff0; border-bottom: 3pt solid red }}"
    );
    let html =
        format!("<html><body><div id=\"spacer\"></div><p id=\"p\">{PROSE}</p></body></html>");
    let r = report_for(&html, &css, &["p"]);
    let p = r.element("p").unwrap();
    let last = p.lines.last().unwrap();
    assert_eq!(last.page, 1, "the last line moved: {:?}", p.lines);
    let frag = p.fragments.iter().find(|f| f.page == 1).unwrap();
    let bottom = frag.border_box.y + frag.border_box.height;
    let line_bottom = last.rect.y + last.rect.height;
    assert!(
        (bottom - 3.0 - line_bottom).abs() < 0.05,
        "the border starts at {:.3}, the last line ends at {line_bottom:.3}",
        bottom - 3.0
    );
}

/// `clear: both` clears a float's moved lines.
#[test]
fn gh191_clear_clears_a_split_floats_moved_lines() {
    let css = format!(
        "{PAGE_CSS} #spacer {{ height: 170pt }} p {{ margin: 0 }} \
         #float {{ float: left; width: 120pt }} #cleared {{ clear: both }}"
    );
    let html = format!(
        "<html><body><div id=\"spacer\"></div><p id=\"float\">{PROSE}</p><p>Short.</p>\
         <p id=\"cleared\">Cleared paragraph text here.</p></body></html>"
    );
    let r = report_for(&html, &css, &["float", "cleared"]);
    let float = r.element("float").unwrap();
    let cleared = r.element("cleared").unwrap();
    let last = float.lines.last().unwrap();
    let first = &cleared.lines[0];
    assert!(float.lines.iter().any(|l| l.page == 1), "the float split");
    assert!(
        first.page > last.page || first.rect.y >= last.rect.y + last.rect.height - 0.05,
        "the cleared line {:?} overlaps the float's last line {:?}",
        first,
        last
    );
}

/// On a baseline grid, a tall paragraph that the orphans rule moves whole
/// to the next page lands on that page's grid, and every later piece too.
#[test]
fn gh191_a_moved_paragraph_stays_on_the_baseline_grid() {
    let css = format!(
        "{PAGE_CSS} body {{ line-height-step: 18pt }} p {{ margin: 0; line-height: 15pt }} \
         #spacer {{ height: 260pt }}"
    );
    let long = PROSE.repeat(14);
    let html = format!("<html><body><div id=\"spacer\"></div><p id=\"p\">{long}</p></body></html>");
    let (lines, _) = lines_of(&html, &css, "p");
    assert_inside_content_area(&lines);
    let r = report_for(&html, &css, &["p"]);
    for line in &r.element("p").unwrap().lines {
        let phase = (line.baseline - CONTENT_TOP).rem_euclid(18.0);
        assert!(
            !(0.05..=18.0 - 0.05).contains(&phase),
            "page {}: baseline {:.3} off the 18pt grid",
            line.page,
            line.baseline
        );
    }
}

/// Lines that overflow a fixed-height box move nothing after it when the
/// page flow moves them: the box keeps its height, and what follows it
/// stays put.
#[test]
fn gh191_a_fixed_height_box_keeps_its_height() {
    let css = format!("{PAGE_CSS} p {{ margin: 0 }} #fx {{ height: 40pt; overflow: hidden }}");
    let long = PROSE.repeat(6);
    let html =
        format!("<html><body><div id=\"fx\">{long}</div><p id=\"next\">Next.</p></body></html>");
    let r = report_for(&html, &css, &["fx", "next"]);
    let fx = &r.element("fx").unwrap().fragments[0];
    assert!(
        (fx.border_box.height - 40.0).abs() < 0.05,
        "{:?}",
        fx.border_box
    );
    let next = &r.element("next").unwrap().lines[0];
    assert_eq!(next.page, 0);
    assert!(
        (next.rect.y - (CONTENT_TOP + 40.0)).abs() < 0.05,
        "the next paragraph starts at {:.3}",
        next.rect.y
    );
}

/// A line whose top sits a hair above a page boundary is still on that
/// page for the emit, so it has to move rather than be painted below the
/// content area.
#[test]
fn gh191_a_line_a_hair_above_the_boundary_moves() {
    let css = format!(
        "{PAGE_CSS} #spacer {{ height: 19.9995pt }} p {{ margin: 0; line-height: 20pt; orphans: 1; widows: 1 }}"
    );
    let body: String = (0..12).map(|_| format!("<p>{PROSE}</p>")).collect();
    let html =
        format!("<html><body><div id=\"all\"><div id=\"spacer\"></div>{body}</div></body></html>");
    let (lines, clipped) = lines_of(&html, &css, "all");
    assert_inside_content_area(&lines);
    assert!(!clipped);
}

/// A fixed-height box whose lines fit it grows by the space its moved line
/// left at the page break, so that line does not run into what follows.
#[test]
fn gh191_a_fixed_height_box_that_holds_its_lines_moves_what_follows() {
    let css =
        format!("{PAGE_CSS} p {{ margin: 0 }} #spacer {{ height: 240pt }} #fx {{ height: 82pt }}");
    let html = format!(
        "<html><body><div id=\"spacer\"></div><div id=\"fx\">{PROSE}</div>\
         <p id=\"next\">{PROSE}</p></body></html>"
    );
    let r = report_for(&html, &css, &["fx", "next"]);
    let fx = r.element("fx").unwrap();
    let last = fx.lines.last().unwrap();
    let next = &r.element("next").unwrap().lines[0];
    assert_eq!(last.page, next.page);
    assert!(
        next.rect.y >= last.rect.y + last.rect.height - 0.05,
        "the next paragraph starts at {:.3}, inside the box's last line {:?}",
        next.rect.y,
        last.rect
    );
}

/// The lines beside a float that splits keep the widths they were broken
/// at: none of them is pushed past the right edge and cut off.
#[test]
fn gh191_text_beside_a_split_float_keeps_its_words() {
    for spacer in [140, 150, 170, 200, 220] {
        let css = format!(
            "{PAGE_CSS} p {{ margin: 0 }} #spacer {{ height: {spacer}pt }} \
             #float {{ float: left; width: 120pt }}"
        );
        let html = format!(
            "<html><body><div id=\"spacer\"></div><p id=\"float\">{PROSE}</p>\
             <p id=\"main\">{PROSE} {PROSE}</p></body></html>"
        );
        let r = report_for(&html, &css, &["main"]);
        let main = r.element("main").unwrap();
        assert!(
            !main.clipped,
            "spacer {spacer}: text beside the float is cut off"
        );
        for line in &main.lines {
            assert!(
                line.rect.x + line.rect.width <= 290.0 + 0.05,
                "spacer {spacer}: a line ends at {:.3}, past the content edge",
                line.rect.x + line.rect.width
            );
        }
    }
}

/// Side-by-side flex items flow from the same start: a split in one does
/// not push its neighbour down, and what follows the row comes after its
/// longest item.
#[test]
fn gh191_flex_items_side_by_side_stay_level() {
    let css =
        format!("{PAGE_CSS} p {{ margin: 0 0 6pt }} #row {{ display: flex }} #row p {{ flex: 1 }}");
    let long = PROSE.repeat(6);
    let short = PROSE.repeat(5);
    let html = format!(
        "<html><body><div id=\"row\"><p id=\"a\">{long}</p><p id=\"b\">{short}</p></div>\
         <p id=\"after\">After.</p></body></html>"
    );
    let r = report_for(&html, &css, &["row", "a", "b", "after"]);
    let a = r.element("a").unwrap();
    let b = r.element("b").unwrap();
    assert!(
        (a.lines[0].rect.y - b.lines[0].rect.y).abs() < 0.05,
        "{:?} {:?}",
        a.lines[0],
        b.lines[0]
    );
    // Each column moves its own straddling lines, so per page both start
    // at the top and stay inside the content area.
    for el in [a, b] {
        let lines: Vec<(usize, f32, f32)> = el
            .lines
            .iter()
            .map(|l| (l.page, l.rect.y, l.rect.y + l.rect.height))
            .collect();
        assert_inside_content_area(&lines);
    }
    let a_end = a.lines.last().unwrap();
    let after = &r.element("after").unwrap().lines[0];
    assert!(
        (after.page, after.rect.y) >= (a_end.page, a_end.rect.y + a_end.rect.height - 0.05),
        "after the row at {:?}, the longer item ends at {:?}",
        after,
        a_end
    );
    let row = r.element("row").unwrap();
    let frag = row.fragments.iter().find(|f| f.page == a_end.page).unwrap();
    assert!(
        frag.border_box.y + frag.border_box.height >= a_end.rect.y + a_end.rect.height - 0.05,
        "the row ends at {:?}, its longer item at {:?}",
        frag.border_box,
        a_end.rect
    );
}

/// An absolutely positioned flex row is out of flow: nothing that moves
/// the flow between its containing block and itself (a forced break, line
/// splits) makes it taller.
#[test]
fn gh191_an_absolute_flex_row_does_not_grow() {
    let badge = "<div id=\"badge\" style=\"position:absolute;top:0;right:0;width:80pt;\
                 display:flex;background:#f00\"><span>BADGE</span></div>";
    let paragraphs: String = (0..8).map(|_| format!("<p>{PROSE}</p>")).collect();
    for body in [
        format!("<p>Page one.</p><p style=\"break-before:page\">Page two.</p>{badge}"),
        format!("{paragraphs}{badge}"),
    ] {
        let html =
            format!("<html><body><div style=\"position:relative\">{body}</div></body></html>");
        let r = report_for(&html, PAGE_CSS, &["badge"]);
        let badge = r.element("badge").unwrap();
        let height: f32 = badge.fragments.iter().map(|f| f.border_box.height).sum();
        assert!(
            height < 20.0,
            "the badge is {height:.3}pt tall: {:?}",
            badge.fragments
        );
    }
}

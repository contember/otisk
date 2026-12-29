//! GH #174: the generic layout report.
//!
//! `Engine::layout_report` answers, for caller-named element ids, how the
//! engine set them: boxes per page, lines with baselines, overflow and
//! clipping. The report and the PDF come from the same layout, so the
//! tests that matter most read the **emitted PDF** (per-glyph `Tm`
//! baselines, background `re` rectangles) and hold the report to it.

use otisk::{ElementStatus, Engine, LayoutQuery, LayoutReason, LayoutReport, RenderError};

fn engine() -> Engine {
    Engine::builder()
        .build()
        .expect("default engine builder must succeed")
}

fn report(html: &str, css: &str, ids: &[&str]) -> LayoutReport {
    engine()
        .layout_report(html, css, &LayoutQuery::ids(ids.iter().copied()))
        .unwrap_or_else(|e| panic!("layout report must succeed: {e:?}"))
}

fn pdf(html: &str, css: &str) -> Vec<u8> {
    engine()
        .render(html, css)
        .unwrap_or_else(|e| panic!("render must succeed: {e:?}"))
        .bytes
}

/// The decompressed `/FlateDecode` content streams (images skipped), one
/// per page for a document without form XObjects. Mirrors the helper in
/// `gh45_inline_text_beside_image.rs`.
fn page_streams(pdf: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    let mut cursor = 0_usize;
    while cursor < pdf.len() {
        let Some(rel_stream) = pdf[cursor..].windows(7).position(|w| w == b"stream\n") else {
            break;
        };
        let abs_stream = cursor + rel_stream;
        let dict_start = (0..abs_stream)
            .rev()
            .find(|&i| pdf[i..].starts_with(b"<<"))
            .unwrap_or(0);
        let dict = String::from_utf8_lossy(&pdf[dict_start..abs_stream]).into_owned();
        let payload_start = abs_stream + b"stream\n".len();
        let Some(rel_end) = pdf[payload_start..]
            .windows(b"\nendstream".len())
            .position(|w| w == b"\nendstream")
        else {
            break;
        };
        let payload = &pdf[payload_start..payload_start + rel_end];
        if dict.contains("/FlateDecode") && !dict.contains("/Image") {
            if let Ok(d) = miniz_oxide::inflate::decompress_to_vec_zlib(payload) {
                let text = String::from_utf8_lossy(&d).into_owned();
                // Font programs and other binary streams carry no
                // operators we look for; keep only content streams.
                if text.contains(" Tm") || text.contains(" re") {
                    out.push(text);
                }
            }
        }
        cursor = payload_start + rel_end + b"\nendstream".len();
    }
    out
}

/// Each line's `(x of its first glyph, baseline)` in PDF space (y up),
/// read off the per-glyph `1 0 0 1 tx ty Tm` matrices, top line first.
fn pdf_lines(stream: &str) -> Vec<(f32, f32)> {
    let mut lines: Vec<(f32, f32)> = Vec::new();
    for line in stream.lines() {
        let t: Vec<&str> = line.split_whitespace().collect();
        if t.len() != 7 || t[6] != "Tm" || t[..4] != ["1", "0", "0", "1"] {
            continue;
        }
        let (Ok(x), Ok(y)) = (t[4].parse::<f32>(), t[5].parse::<f32>()) else {
            continue;
        };
        match lines.iter_mut().find(|(_, ly)| (ly - y).abs() < 0.05) {
            Some(l) => l.0 = l.0.min(x),
            None => lines.push((x, y)),
        }
    }
    lines.sort_by(|a, b| b.1.total_cmp(&a.1));
    lines
}

/// Every `x y w h re` rectangle in PDF space.
fn pdf_rects(stream: &str) -> Vec<(f32, f32, f32, f32)> {
    let mut out = Vec::new();
    for line in stream.lines() {
        let t: Vec<&str> = line.split_whitespace().collect();
        if let Some(at) = t.iter().position(|&w| w == "re") {
            if at >= 4 {
                let n: Vec<f32> = t[at - 4..at]
                    .iter()
                    .filter_map(|v| v.parse().ok())
                    .collect();
                if n.len() == 4 {
                    out.push((n[0], n[1], n[2], n[3]));
                }
            }
        }
    }
    out
}

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.02
}

const PROSE: &str = "Lorem ipsum dolor sit amet, consectetur adipiscing elit, sed do \
    eiusmod tempor incididunt ut labore et dolore magna aliqua. Ut enim ad minim veniam, \
    quis nostrud exercitation ullamco laboris nisi ut aliquip ex ea commodo consequat.";

/// The report's lines are the PDF's lines: same pages, same baselines,
/// same start x. The document runs over several pages and its first page
/// has its own margins, so the per-page shift is held to the PDF too.
#[test]
fn gh174_lines_match_the_pdf_across_pages_and_a_first_page_shift() {
    let css = "@page { size: 300pt 200pt; margin: 20pt } \
               @page :first { margin-top: 50pt; margin-left: 40pt } \
               body { margin: 0; font-size: 10pt; line-height: 14pt } p { margin: 0 0 6pt }";
    lines_match_the_pdf(css, 50.0);
}

/// The same with a baseline grid: a first-page shift that is not a whole
/// number of grid steps is rounded to keep the register (Issue 314), and
/// the report follows the rounded shift, as the PDF does.
#[test]
fn gh174_lines_match_the_pdf_under_a_baseline_grid_register_shift() {
    let css = "@page { size: 300pt 200pt; margin: 20pt } \
               @page :first { margin-top: 45pt; margin-left: 40pt } \
               body { margin: 0; font-size: 10pt; line-height: 14pt; line-height-step: 14pt } \
               p { margin: 0 0 14pt }";
    // 25 pt of declared shift is rounded up to two 14 pt steps.
    lines_match_the_pdf(css, 48.0);
}

fn lines_match_the_pdf(css: &str, first_top: f32) {
    let body: String = (0..6).map(|_| format!("<p>{PROSE}</p>")).collect();
    let html = format!("<html><body><div id=\"all\">{body}</div></body></html>");

    let r = report(&html, css, &["all"]);
    let all = r.element("all").expect("requested");
    assert_eq!(all.status, ElementStatus::Complete, "{:?}", all.reasons);
    let streams = page_streams(&pdf(&html, css));
    assert!(streams.len() >= 3, "the fixture must run over pages");
    assert_eq!(streams.len(), r.pages.len());

    for (page, stream) in streams.iter().enumerate() {
        let height = r.pages[page].height;
        let from_pdf: Vec<(f32, f32)> = pdf_lines(stream)
            .into_iter()
            .map(|(x, y)| (x, height - y))
            .collect();
        let from_report: Vec<(f32, f32)> = all
            .lines
            .iter()
            .filter(|l| l.page == page)
            .map(|l| (l.rect.x, l.baseline))
            .collect();
        assert_eq!(
            from_pdf.len(),
            from_report.len(),
            "page {page}: pdf {from_pdf:?} report {from_report:?}"
        );
        for (p, q) in from_pdf.iter().zip(&from_report) {
            assert!(
                near(p.0, q.0) && near(p.1, q.1),
                "page {page}: pdf {p:?} report {q:?}"
            );
        }
    }
    // The box spans every page: one fragment per page, the first starting
    // at the shifted first-page margin.
    assert_eq!(all.fragments.len(), r.pages.len());
    assert!(
        near(all.fragments[0].border_box.y, first_top),
        "{:?}",
        all.fragments[0]
    );
    assert!(near(all.fragments[0].border_box.x, 40.0));
    assert!(near(all.fragments[1].border_box.y, 20.0));
    assert!(near(all.fragments[1].border_box.x, 20.0));
}

/// A box's border box is where the PDF paints its background.
#[test]
fn gh174_border_box_is_the_painted_background() {
    let css = "@page { size: 300pt 300pt; margin: 10pt } body { margin: 0 } \
               #card { margin: 12pt 0 0 15pt; width: 120pt; padding: 5pt 7pt; \
                       border: 2pt solid black; background: rgb(255, 0, 0) }";
    let html = "<html><body><div id=\"card\">Card text</div></body></html>";
    let r = report(html, css, &["card"]);
    let card = r.element("card").unwrap();
    assert_eq!(card.fragments.len(), 1);
    let b = card.fragments[0].border_box;
    assert!(near(b.x, 25.0) && near(b.y, 22.0), "{b:?}");
    assert!(near(b.width, 120.0 + 14.0 + 4.0), "{b:?}");
    let c = card.fragments[0]
        .content_box
        .expect("content box on the page");
    assert!(near(c.x, b.x + 9.0) && near(c.y, b.y + 7.0), "{c:?}");
    assert!(near(c.width, 120.0), "{c:?}");

    let streams = page_streams(&pdf(html, css));
    let painted = pdf_rects(&streams[0]).into_iter().any(|(x, y, w, h)| {
        near(x, b.x) && near(w, b.width) && near(h, b.height) && near(300.0 - y - h, b.y)
    });
    assert!(
        painted,
        "no background at {b:?} in {:?}",
        pdf_rects(&streams[0])
    );
}

/// Overflow is measured, clipping is reported, and the decision stays
/// with the caller.
#[test]
fn gh174_overflow_and_clipping() {
    let css = "@page { size: 300pt 400pt; margin: 10pt } \
               body { margin: 0; font-size: 10pt; line-height: 12pt } p { margin: 0 } \
               .frame { width: 200pt; height: 36pt } #hidden { overflow: hidden }";
    let html = format!(
        "<html><body>\
         <div class=\"frame\" id=\"fits\"><p>Short.</p></div>\
         <div class=\"frame\" id=\"spills\"><p>{PROSE}</p></div>\
         <div class=\"frame\" id=\"hidden\"><p id=\"cut\">{PROSE}</p></div>\
         </body></html>"
    );
    let r = report(&html, css, &["fits", "spills", "hidden", "cut"]);

    let fits = r.element("fits").unwrap();
    assert_eq!(fits.overflow.bottom, 0.0);
    assert_eq!(fits.overflow.right, 0.0);
    assert!(!fits.clipped);
    assert_eq!(fits.lines.len(), 1);

    let spills = r.element("spills").unwrap();
    let n = spills.lines.len();
    assert!(n > 3, "the prose must need more than three lines");
    let expected = n as f32 * 12.0 - 36.0;
    assert!(
        near(spills.overflow.bottom, expected),
        "{:?}",
        spills.overflow
    );
    assert!(!spills.clipped, "overflow: visible paints the overflow");

    // The same prose behind `overflow: hidden`: the overflow is the same,
    // the content is clipped, and lines that start below the clip are not
    // painted, so they are not listed either.
    let hidden = r.element("hidden").unwrap();
    assert!(
        near(hidden.overflow.bottom, expected),
        "{:?}",
        hidden.overflow
    );
    assert!(hidden.clipped);
    assert_eq!(hidden.lines.len(), 3);
    let cut = r.element("cut").unwrap();
    assert_eq!(cut.parent.as_deref(), Some("hidden"));
    assert!(cut.clipped);
    assert_eq!(
        cut.overflow.bottom, 0.0,
        "the paragraph itself fits its box"
    );
}

/// A child's own clip hides its content from its ancestors' overflow: a
/// group around a clipping frame does not overflow.
#[test]
fn gh174_a_clip_inside_the_element_is_not_its_overflow() {
    let css = "body { margin: 0 } p { margin: 0 } \
               #frame { height: 20pt; overflow: hidden }";
    let html = format!(
        "<html><body><div id=\"group\"><div id=\"frame\"><p>{PROSE}</p></div></div></body></html>"
    );
    let r = report(&html, css, &["group", "frame"]);
    let group = r.element("group").unwrap();
    assert_eq!(group.overflow.bottom, 0.0, "{:?}", group.overflow);
    assert!(!group.clipped);
    assert!(r.element("frame").unwrap().clipped);
}

/// Groups, items and a flexible spacer: boxes and the parent tree.
#[test]
fn gh174_groups_items_and_a_spacer() {
    let css = "@page { size: 400pt 200pt; margin: 0 } body { margin: 0 } \
               #row { display: flex; width: 300pt; height: 50pt } \
               .item { width: 60pt } #spacer { flex: 1 }";
    let html = "<html><body><div id=\"row\">\
                <div class=\"item\" id=\"a\">A</div><div id=\"spacer\"></div>\
                <div class=\"item\" id=\"b\"><span>B</span></div></div></body></html>";
    let r = report(html, css, &["row", "a", "spacer", "b"]);
    for id in ["a", "spacer", "b"] {
        assert_eq!(
            r.element(id).unwrap().parent.as_deref(),
            Some("row"),
            "{id}"
        );
    }
    assert_eq!(r.element("row").unwrap().parent, None);
    let spacer = &r.element("spacer").unwrap().fragments[0].border_box;
    assert!(
        near(spacer.x, 60.0) && near(spacer.width, 180.0),
        "{spacer:?}"
    );
    let b = &r.element("b").unwrap().fragments[0].border_box;
    assert!(near(b.x, 240.0), "{b:?}");
}

/// An absolutely positioned box belongs to the page of the box it is laid
/// out against, and the report puts it there.
#[test]
fn gh174_absolute_box_on_a_later_page() {
    let css = "@page { size: 200pt 200pt; margin: 10pt } body { margin: 0 } \
               .page { height: 180pt; position: relative } \
               #badge { position: absolute; top: 20pt; left: 30pt; width: 40pt; height: 10pt; \
                        background: rgb(0, 0, 255) }";
    let html = "<html><body><div class=\"page\">one</div>\
                <div class=\"page\">two<div id=\"badge\"></div></div></body></html>";
    let r = report(html, css, &["badge"]);
    let badge = r.element("badge").unwrap();
    assert_eq!(badge.status, ElementStatus::Complete, "{:?}", badge.reasons);
    assert_eq!(badge.fragments.len(), 1);
    let f = &badge.fragments[0];
    assert_eq!(f.page, 1);
    assert!(
        near(f.border_box.x, 40.0) && near(f.border_box.y, 30.0),
        "{f:?}"
    );
    let streams = page_streams(&pdf(html, css));
    let painted = pdf_rects(&streams[1]).into_iter().any(|(x, y, w, h)| {
        near(x, 40.0) && near(w, 40.0) && near(h, 10.0) && near(200.0 - y - h, 30.0)
    });
    assert!(painted, "{:?}", pdf_rects(&streams[1]));
}

/// In a multi-column container the lines are routed into columns and
/// reported where they are painted; the boxes are not, and the status says
/// so.
#[test]
fn gh174_multicol_lines_are_the_painted_ones() {
    let css = "@page { size: 300pt 300pt; margin: 10pt } body { margin: 0; font-size: 10pt; \
               line-height: 12pt } p { margin: 0 } #cols { column-count: 2; column-gap: 20pt }";
    let html =
        format!("<html><body><div id=\"cols\"><p id=\"p\">{PROSE} {PROSE}</p></div></body></html>");
    let r = report(&html, css, &["cols", "p"]);
    let p = r.element("p").unwrap();
    assert_eq!(p.status, ElementStatus::Partial);
    assert!(
        p.reasons.contains(&LayoutReason::InMulticol),
        "{:?}",
        p.reasons
    );
    assert!(r
        .element("cols")
        .unwrap()
        .reasons
        .contains(&LayoutReason::InMulticol));
    let xs: std::collections::BTreeSet<i32> =
        p.lines.iter().map(|l| l.rect.x.round() as i32).collect();
    assert_eq!(xs.len(), 2, "lines in two columns: {xs:?}");
    // Glyph by glyph: both columns share baselines, so a line is the
    // glyph that starts it.
    let from_pdf: Vec<(f32, f32)> = page_streams(&pdf(&html, css))[0]
        .lines()
        .filter_map(|line| {
            let t: Vec<&str> = line.split_whitespace().collect();
            (t.len() == 7 && t[6] == "Tm" && t[..4] == ["1", "0", "0", "1"])
                .then(|| Some((t[4].parse::<f32>().ok()?, 300.0 - t[5].parse::<f32>().ok()?)))
                .flatten()
        })
        .collect();
    for l in &p.lines {
        assert!(
            from_pdf
                .iter()
                .any(|&(x, y)| near(x, l.rect.x) && near(y, l.baseline)),
            "{l:?} not in {from_pdf:?}"
        );
    }
}

/// Every element gets an explicit status.
#[test]
fn gh174_statuses() {
    let css = "body { margin: 0 } #turned { transform: rotate(10deg) }";
    let html = "<html><body>\
                <p>x <span id=\"span\">inline</span></p>\
                <div style=\"display: none\"><p id=\"inside-none\">x</p></div>\
                <div id=\"none\" style=\"display: none\">x</div>\
                <div id=\"turned\"><p id=\"turned-child\">x</p></div>\
                <table id=\"table\"><tr><td id=\"cell\">x</td></tr></table>\
                </body></html>";
    let r = report(
        html,
        css,
        &[
            "missing",
            "span",
            "none",
            "inside-none",
            "turned",
            "turned-child",
            "table",
            "cell",
        ],
    );
    let status = |id: &str| r.element(id).unwrap().status;
    let reasons = |id: &str| r.element(id).unwrap().reasons.clone();
    assert_eq!(status("missing"), ElementStatus::NotFound);
    assert_eq!(status("none"), ElementStatus::NotRendered);
    assert_eq!(status("inside-none"), ElementStatus::NotRendered);
    assert_eq!(status("span"), ElementStatus::Unsupported);
    assert_eq!(reasons("span"), [LayoutReason::InlineLevel]);
    assert_eq!(status("turned"), ElementStatus::Partial);
    assert_eq!(reasons("turned"), [LayoutReason::Transformed]);
    assert_eq!(reasons("turned-child"), [LayoutReason::Transformed]);
    assert_eq!(status("table"), ElementStatus::Partial);
    assert_eq!(reasons("table"), [LayoutReason::InTable]);
    assert_eq!(status("cell"), ElementStatus::Unsupported);
    assert_eq!(reasons("cell"), [LayoutReason::InTable]);
    // The elements come back in the query's order.
    let order: Vec<&str> = r.elements.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(order[0], "missing");
    assert_eq!(order[7], "cell");
}

/// A query is bounded before anything is rendered.
#[test]
fn gh174_too_many_ids_is_a_resource_limit() {
    let ids: Vec<String> = (0..=LayoutQuery::MAX_IDS)
        .map(|i| format!("e{i}"))
        .collect();
    let err = engine()
        .layout_report("<p>x</p>", "", &LayoutQuery::ids(ids))
        .expect_err("over the limit");
    assert!(
        matches!(err, RenderError::LayoutReportTooLarge(_)),
        "{err:?}"
    );
}

/// The JSON form carries the schema, the engine identity and every field,
/// and is valid JSON for any id.
#[test]
fn gh174_json() {
    let css = "body { margin: 0 }";
    let html = "<html><body><p id=\"a&quot;b\">x</p></body></html>";
    let mut r = report(html, css, &["a\"b", "gone"]);
    r.input_sha256 = Some("ab".repeat(32));
    let v: serde_json::Value = serde_json::from_str(&r.to_json()).expect("valid JSON");
    assert_eq!(v["schema"], "otisk.layout/1");
    assert_eq!(v["engine"]["version"], otisk::ENGINE_VERSION);
    assert_eq!(v["engine"]["build"], otisk::ENGINE_BUILD);
    assert_eq!(v["units"], "pt");
    assert_eq!(v["origin"], "page-top-left");
    assert_eq!(v["inputSha256"], "ab".repeat(32));
    assert!(v["pages"][0]["width"].as_f64().unwrap() > 0.0);
    let e = &v["elements"][0];
    assert_eq!(e["id"], "a\"b");
    assert_eq!(e["status"], "complete");
    assert_eq!(e["parent"], serde_json::Value::Null);
    assert_eq!(e["fragments"][0]["page"], 0);
    assert!(e["fragments"][0]["borderBox"]["width"].is_number());
    assert!(e["fragments"][0]["contentBox"]["height"].is_number());
    assert!(e["lines"][0]["box"]["y"].is_number());
    assert!(e["lines"][0]["baseline"].is_number());
    assert_eq!(e["overflow"]["bottom"], 0);
    assert_eq!(e["clipped"], false);
    assert_eq!(e["truncated"], false);
    assert_eq!(v["elements"][1]["status"], "not-found");
    assert!(v["diagnostics"].is_array());
}

/// Same input, same report: the report is as deterministic as the PDF.
#[test]
fn gh174_deterministic() {
    let html = format!("<html><body><div id=\"x\"><p>{PROSE}</p></div></body></html>");
    let a = report(&html, "", &["x"]).to_json();
    let b = report(&html, "", &["x"]).to_json();
    assert_eq!(a, b);
}

/// An id that repeats resolves to the first element in document order,
/// even when the later one is nested inside it.
#[test]
fn gh174_a_repeated_id_is_the_first_element() {
    let css = "body { margin: 0 } #x { padding: 10pt }";
    let html =
        "<html><body><div id=\"x\"><p id=\"x\" style=\"margin: 0\">inner</p></div></body></html>";
    let r = report(html, css, &["x"]);
    let x = &r.element("x").unwrap().fragments[0];
    let content = x.content_box.unwrap();
    assert!(
        near(content.x - x.border_box.x, 10.0),
        "the outer div: {x:?}"
    );
}

/// A box pulled above the page keeps its true top, and reaching past the
/// page edge counts as clipped.
#[test]
fn gh174_a_box_above_the_page_keeps_its_top() {
    let css = "@page { size: 200pt 200pt; margin: 10pt } body { margin: 0 } \
               #up { margin-top: -30pt; height: 50pt }";
    let html = "<html><body><div id=\"up\">x</div></body></html>";
    let r = report(html, css, &["up"]);
    let up = r.element("up").unwrap();
    let b = up.fragments[0].border_box;
    assert!(near(b.y, -20.0) && near(b.height, 50.0), "{b:?}");
    assert!(up.clipped);
}

/// Named pages with their own size and margins (GH #188): each page
/// reports its own size, and the lines on it are where the PDF puts them.
#[test]
fn gh174_named_pages_report_their_own_geometry() {
    let css = "@page { size: 300pt 300pt; margin: 20pt } \
               @page card { size: 200pt 120pt; margin: 12pt 16pt } \
               body { margin: 0; font-size: 10pt; line-height: 14pt } p { margin: 0 } \
               .card { page: card; height: 90pt }";
    let html = format!(
        "<html><body><div class=\"card\" id=\"card\"><p>{PROSE}</p></div>\
         <div id=\"rest\"><p>{PROSE}</p></div></body></html>"
    );
    let r = report(&html, css, &["card", "rest"]);
    assert_eq!(r.pages.len(), 2);
    assert!(near(r.pages[0].width, 200.0) && near(r.pages[0].height, 120.0));
    assert!(near(r.pages[1].width, 300.0) && near(r.pages[1].height, 300.0));
    let card = r.element("card").unwrap();
    assert_eq!(card.fragments[0].page, 0);
    assert!(near(card.fragments[0].border_box.x, 16.0));
    assert!(near(card.fragments[0].border_box.y, 12.0));
    let rest = r.element("rest").unwrap();
    assert_eq!(rest.fragments[0].page, 1);
    assert!(near(rest.fragments[0].border_box.y, 20.0));

    let streams = page_streams(&pdf(&html, css));
    for (page, id) in [(0, "card"), (1, "rest")] {
        let height = r.pages[page].height;
        let from_pdf: Vec<(f32, f32)> = pdf_lines(&streams[page])
            .into_iter()
            .map(|(x, y)| (x, height - y))
            .collect();
        let lines = &r.element(id).unwrap().lines;
        assert_eq!(from_pdf.len(), lines.len(), "{id}: {from_pdf:?}");
        for (p, l) in from_pdf.iter().zip(lines) {
            assert!(
                near(p.0, l.rect.x) && near(p.1, l.baseline),
                "{id}: pdf {p:?} report {l:?}"
            );
        }
    }
}

/// A box reaching past the page limit is reported on the pages there are,
/// flagged `PAGE_LIMIT`, and costs no slice per page it would have
/// spanned.
#[test]
fn gh174_an_absurd_height_stops_at_the_last_page() {
    let css = "@page { size: 200pt 200pt; margin: 10pt } body { margin: 0 } \
               #tall { height: 1e9pt }";
    let html = "<html><body><div id=\"tall\">x</div></body></html>";
    let started = std::time::Instant::now();
    let r = report(html, css, &["tall"]);
    let tall = r.element("tall").unwrap();
    assert_eq!(tall.fragments.len(), r.pages.len());
    assert_eq!(tall.status, ElementStatus::Partial);
    assert_eq!(tall.reasons, [LayoutReason::PageLimit]);
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
}

/// Review round 1, finding 1: a group around a transformed or vertical
/// descendant is partial, because that descendant's lines and boxes are
/// the unrotated layout ones.
#[test]
fn gh174_a_transformed_descendant_makes_its_group_partial() {
    let css = "body { margin: 0 } #turn { transform: rotate(90deg); width: 100pt } \
               #tall { writing-mode: vertical-rl }";
    let html = "<html><body><div id=\"g\"><div id=\"turn\"><p>text</p></div></div>\
                <div id=\"h\"><div id=\"tall\"><p>text</p></div></div></body></html>";
    let r = report(html, css, &["g", "h"]);
    let g = r.element("g").unwrap();
    assert_eq!(g.status, ElementStatus::Partial);
    assert_eq!(g.reasons, [LayoutReason::Transformed]);
    let h = r.element("h").unwrap();
    assert_eq!(h.status, ElementStatus::Partial);
    assert!(
        h.reasons.contains(&LayoutReason::VerticalWriting),
        "{:?}",
        h.reasons
    );
}

/// Review round 1, finding 2: an image is found by its element, not only
/// through the ids the builder records on boxes.
#[test]
fn gh174_images_are_measured() {
    const TINY_PNG: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0xF8,
        0xCF, 0xC0, 0xF0, 0x1F, 0x00, 0x05, 0x00, 0x01, 0xFF, 0x89, 0x99, 0x3D, 0x1D, 0x00, 0x00,
        0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];
    let mut resolver = otisk::InMemoryResolver::new();
    resolver.add("tiny.png", TINY_PNG.to_vec());
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .unwrap();
    let css = "@page { size: 200pt 200pt; margin: 10pt } body { margin: 0 } p { margin: 0 } \
               #logo { display: block; width: 50pt; height: 20pt; margin-left: 5pt } \
               #icon { width: 8pt; height: 8pt }";
    let html = "<html><body><img id=\"logo\" src=\"tiny.png\">\
                <p>a <img id=\"icon\" src=\"tiny.png\"> b</p></body></html>";
    let r = engine
        .layout_report(html, css, &LayoutQuery::ids(["logo", "icon"]))
        .unwrap();
    let logo = r.element("logo").unwrap();
    assert_eq!(logo.status, ElementStatus::Complete, "{:?}", logo.reasons);
    let b = logo.fragments[0].border_box;
    assert!(
        near(b.x, 15.0) && near(b.width, 50.0) && near(b.height, 20.0),
        "{b:?}"
    );
    // The engine sets an image inside a line on a line of its own (Issue
    // 42.1), as a box, so it is measured like one.
    let icon = r.element("icon").unwrap();
    assert_eq!(icon.status, ElementStatus::Complete, "{:?}", icon.reasons);
    assert!(near(icon.fragments[0].border_box.width, 8.0), "{icon:?}");
}

/// Review round 1, finding 3: elements moved out of the body flow say so.
#[test]
fn gh174_moved_out_of_flow_elements_say_so() {
    let css = "body { margin: 0 } .fn { float: footnote } #run { position: running(head) } \
               @page { @top-center { content: element(head) } }";
    let html = "<html><body><div id=\"run\">Head</div>\
                <p>Text<span class=\"fn\" id=\"note\">A note.</span></p></body></html>";
    let r = report(html, css, &["run", "note"]);
    for id in ["run", "note"] {
        let e = r.element(id).unwrap();
        assert_eq!(e.status, ElementStatus::Unsupported, "{id}");
        assert_eq!(e.reasons, [LayoutReason::MovedOutOfFlow], "{id}");
    }
}

/// Review round 1, finding 4: content past the page edge is clipped, even
/// when the element's own box is inside the page.
#[test]
fn gh174_content_past_the_page_edge_is_clipped() {
    let css = "@page { size: 200pt 200pt; margin: 10pt } body { margin: 0 } p { margin: 0 } \
               #w { width: 100pt }";
    let word = "x".repeat(200);
    let html = format!("<html><body><div id=\"g\"><p id=\"w\">{word}</p></div></body></html>");
    let r = report(&html, css, &["g", "w"]);
    let w = r.element("w").unwrap();
    assert!(w.overflow.right > 90.0, "{:?}", w.overflow);
    assert!(w.clipped);
    assert!(r.element("g").unwrap().clipped);
}

/// Review round 1, finding 5: nested ids repeat lines, and the report is
/// bounded in the lines it lists.
#[test]
fn gh174_the_report_is_bounded_in_lines() {
    // 101 nested ids around 2000 lines list 202 000 lines in all.
    let lines: String = (0..2000).map(|_| "x<br>").collect();
    let ids: Vec<String> = (0..101).map(|i| format!("d{i}")).collect();
    let mut html = format!("<p>{lines}</p>");
    for id in ids.iter().rev() {
        html = format!("<div id=\"{id}\">{html}</div>");
    }
    let html = format!("<html><body>{html}</body></html>");
    let err = engine()
        .layout_report(
            &html,
            "body { margin: 0 } div, p { margin: 0 }",
            &LayoutQuery::ids(ids),
        )
        .expect_err("over the line budget");
    assert!(
        matches!(err, RenderError::LayoutReportTooLarge(_)),
        "{err:?}"
    );
}

/// Review round 1, finding 6: the first element carrying a repeated id wins
/// even when it is not rendered.
#[test]
fn gh174_a_repeated_id_resolves_to_the_first_element_even_if_hidden() {
    let html = "<html><body><div id=\"x\" style=\"display: none\">a</div><div id=\"x\">b</div>\
                </body></html>";
    let r = report(html, "", &["x"]);
    assert_eq!(r.element("x").unwrap().status, ElementStatus::NotRendered);
}

/// Lines on pages past the page limit are dropped from the report and
/// flagged, never indexed.
#[test]
fn gh174_lines_past_the_page_limit() {
    let engine = Engine::builder()
        .with_resource_limits(otisk::ResourceLimits {
            max_pages: 1,
            ..otisk::ResourceLimits::default()
        })
        .build()
        .unwrap();
    let css = "@page { size: 200pt 200pt; margin: 10pt } body { margin: 0 } p { margin: 0 }";
    let body: String = (0..40).map(|_| format!("<p>{PROSE}</p>")).collect();
    let html = format!("<html><body><div id=\"all\">{body}</div></body></html>");
    let r = engine
        .layout_report(&html, css, &LayoutQuery::ids(["all"]))
        .unwrap();
    let all = r.element("all").unwrap();
    assert_eq!(r.pages.len(), 1);
    assert!(
        all.reasons.contains(&LayoutReason::PageLimit),
        "{:?}",
        all.reasons
    );
    assert!(all.lines.iter().all(|l| l.page == 0));
    assert!(all.fragments.iter().all(|f| f.page == 0));
}

/// Review round 2: content an `overflow: hidden` box hides below the last
/// page is not a page-limit cut.
#[test]
fn gh174_hidden_content_below_the_last_page_is_not_a_page_limit() {
    let css = "@page { size: 200pt 300pt; margin: 10pt } body { margin: 0 } p { margin: 0 } \
               #spacer { height: 250pt } #frame { height: 20pt; overflow: hidden }";
    let html = format!(
        "<html><body><div id=\"spacer\"></div>\
         <div id=\"frame\"><p id=\"p\">{PROSE} {PROSE} {PROSE}</p></div></body></html>"
    );
    let r = report(&html, css, &["frame", "p"]);
    assert_eq!(r.pages.len(), 1);
    let p = r.element("p").unwrap();
    assert!(
        !p.reasons.contains(&LayoutReason::PageLimit),
        "{:?}",
        p.reasons
    );
    assert!(p.clipped);
    assert!(r.element("frame").unwrap().clipped);
}

/// Review round 3: a document exactly as long as the page limit, with
/// content a clip hides below its last page, lost nothing at the limit.
#[test]
fn gh174_a_document_at_the_page_limit_is_not_cut() {
    let engine = Engine::builder()
        .with_resource_limits(otisk::ResourceLimits {
            max_pages: 1,
            ..otisk::ResourceLimits::default()
        })
        .build()
        .unwrap();
    let css = "@page { size: 200pt 300pt; margin: 10pt } body { margin: 0 } p { margin: 0 } \
               #spacer { height: 250pt } #frame { height: 20pt; overflow: hidden }";
    let html = format!(
        "<html><body><div id=\"spacer\"></div>\
         <div id=\"frame\"><p id=\"p\">{PROSE} {PROSE} {PROSE}</p></div></body></html>"
    );
    let r = engine
        .layout_report(&html, css, &LayoutQuery::ids(["p"]))
        .unwrap();
    let p = r.element("p").unwrap();
    assert!(
        !p.reasons.contains(&LayoutReason::PageLimit),
        "{:?}",
        p.reasons
    );
    assert!(p.clipped);
}

/// Review round 3: an overflowing multi-column box elsewhere (which also
/// raises `OverflowTruncated`) does not make unrelated content a cut.
#[test]
fn gh174_multicol_overflow_elsewhere_is_not_a_page_limit() {
    let css = "@page { size: 200pt 300pt; margin: 10pt } body { margin: 0 } p { margin: 0 } \
               #cols { column-count: 2; height: 20pt } \
               #spacer { height: 200pt } #frame { height: 20pt; overflow: hidden }";
    let html = format!(
        "<html><body><div id=\"cols\"><p>{PROSE} {PROSE}</p></div><div id=\"spacer\"></div>\
         <div id=\"frame\"><p id=\"p\">{PROSE} {PROSE} {PROSE}</p></div></body></html>"
    );
    let r = report(&html, css, &["p"]);
    let p = r.element("p").unwrap();
    assert!(
        !p.reasons.contains(&LayoutReason::PageLimit),
        "{:?}",
        p.reasons
    );
}

/// Review round 4 (low): an empty box after content that exactly fills the
/// last allowed page is past the limit, not a complete element with no
/// fragments.
#[test]
fn gh174_an_empty_box_past_the_last_allowed_page_is_a_page_limit() {
    let engine = Engine::builder()
        .with_resource_limits(otisk::ResourceLimits {
            max_pages: 1,
            ..otisk::ResourceLimits::default()
        })
        .build()
        .unwrap();
    let css =
        "@page { size: 200pt 200pt; margin: 10pt } body { margin: 0 } #fill { height: 180pt }";
    let html = "<html><body><div id=\"fill\"></div><div id=\"end\"></div></body></html>";
    let r = engine
        .layout_report(html, css, &LayoutQuery::ids(["fill", "end"]))
        .unwrap();
    assert_eq!(r.element("fill").unwrap().status, ElementStatus::Complete);
    let end = r.element("end").unwrap();
    assert!(end.fragments.is_empty(), "{end:?}");
    assert_eq!(end.status, ElementStatus::Partial);
    assert_eq!(end.reasons, [LayoutReason::PageLimit]);
}

/// The schema major is the number in the schema name.
#[test]
fn gh174_schema_major_matches_the_schema() {
    assert_eq!(
        LayoutReport::SCHEMA,
        format!("otisk.layout/{}", LayoutReport::SCHEMA_MAJOR)
    );
}

/// A refused report keeps the diagnostics the layout had raised.
#[test]
fn gh174_a_refused_report_keeps_its_diagnostics() {
    // An unknown property is reported before the line budget refuses.
    let lines: String = (0..2000).map(|_| "x<br>").collect();
    let ids: Vec<String> = (0..101).map(|i| format!("d{i}")).collect();
    let mut html = format!("<p>{lines}</p>");
    for id in ids.iter().rev() {
        html = format!("<div id=\"{id}\">{html}</div>");
    }
    let html = format!("<html><body>{html}</body></html>");
    let failure = engine()
        .layout_report_with_failure_diagnostics(
            &html,
            "body { margin: 0; no-such-property: 1 } div, p { margin: 0 }",
            &LayoutQuery::ids(ids),
        )
        .expect_err("over the line budget");
    assert!(matches!(
        failure.error,
        RenderError::LayoutReportTooLarge(_)
    ));
    assert!(
        failure
            .diagnostics
            .iter()
            .any(|d| d.code == otisk::diag::DiagCode::UnknownProperty),
        "{:?}",
        failure.diagnostics
    );
}

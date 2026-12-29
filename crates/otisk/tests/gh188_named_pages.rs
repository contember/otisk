//! GH #188 — named pages (CSS Paged Media 3 §3.2 `page`, §3.3 `@page
//! <name>`): one document whose pages have their own size, margins,
//! bleed and marks.
//!
//! The consumer is a multi-page template (a business card with a
//! landscape front and a portrait back, a leaflet whose cover differs in
//! size from the inside): every page is a block of its own page size
//! carrying `page: <name>`, and every page must come out at its own
//! size with its content on it.

use otisk::Engine;

const MM: f32 = 72.0 / 25.4;

/// Every `/<key> [a b c d]` box in the PDF, in byte order (pages are
/// written in order). Width and height in points.
fn boxes(pdf: &[u8], key: &str) -> Vec<(f32, f32)> {
    let needle = format!("/{key} [");
    let text = String::from_utf8_lossy(pdf);
    text.match_indices(&needle)
        .map(|(i, _)| {
            let tail = &text[i + needle.len()..];
            let body = &tail[..tail.find(']').expect("box is closed")];
            let n: Vec<f32> = body
                .split_whitespace()
                .map(|v| v.parse().expect("number"))
                .collect();
            (n[2] - n[0], n[3] - n[1])
        })
        .collect()
}

fn close(a: (f32, f32), b: (f32, f32)) -> bool {
    (a.0 - b.0).abs() < 0.05 && (a.1 - b.1).abs() < 0.05
}

const CARD_HTML: &str = r#"<div class="front"><div class="a"></div></div><div class="back"><div class="b"></div></div>"#;
const CARD_CSS: &str = "
    @page front { size: 85mm 55mm; margin: 0 }
    @page back { size: 55mm 85mm; margin: 0 }
    body { margin: 0 }
    .front { page: front; width: 85mm; height: 55mm; position: relative }
    .back { page: back; width: 55mm; height: 85mm; position: relative }
    .a { position: absolute; left: 5mm; top: 5mm; width: 30mm; height: 10mm; background: #1b3a6b }
    .b { position: absolute; left: 5mm; top: 60mm; width: 40mm; height: 10mm; background: #cc0000 }
";

#[test]
fn each_named_page_has_its_own_size() {
    let engine = Engine::builder().build().expect("engine");
    let pdf = engine.render(CARD_HTML, CARD_CSS).expect("render").bytes;
    let trims = boxes(&pdf, "TrimBox");
    assert_eq!(trims.len(), 2, "two pages, got {trims:?}");
    assert!(
        close(trims[0], (85.0 * MM, 55.0 * MM)),
        "front is 85×55 mm, got {:?}",
        trims[0]
    );
    assert!(
        close(trims[1], (55.0 * MM, 85.0 * MM)),
        "back is 55×85 mm, got {:?}",
        trims[1]
    );
    // `Engine::page_count` is part of the raster preview.
    #[cfg(feature = "raster-preview")]
    assert_eq!(engine.page_count(CARD_HTML, CARD_CSS).expect("count"), 2);
}

#[test]
fn a_change_of_page_name_breaks_the_page_without_a_blank_one() {
    let engine = Engine::builder().build().expect("engine");
    // `break-before: page` on top of the name change must not add a page,
    // and neither must pages of the same name in a row.
    let html = r#"<div class="c">1</div><div class="c">2</div><div class="d">3</div>"#;
    let css = "
        @page card { size: 85mm 55mm; margin: 0 }
        @page sheet { size: 210mm 297mm; margin: 0 }
        body { margin: 0 }
        .c { page: card; height: 55mm; break-before: page }
        .d { page: sheet; height: 297mm; break-before: page }
    ";
    let pdf = engine.render(html, css).expect("render").bytes;
    let trims = boxes(&pdf, "TrimBox");
    assert_eq!(trims.len(), 3, "three pages, got {trims:?}");
    assert!(close(trims[0], (85.0 * MM, 55.0 * MM)));
    assert!(close(trims[1], (85.0 * MM, 55.0 * MM)));
    assert!(
        close(trims[2], (210.0 * MM, 297.0 * MM)),
        "the A4 page stays whole, got {:?}",
        trims[2]
    );
}

#[test]
fn unnamed_pages_keep_the_bare_rule_and_named_ones_their_own() {
    let engine = Engine::builder().build().expect("engine");
    let html = r#"<p class="intro">Intro</p><div class="cover">Cover</div><p>Body</p>"#;
    let css = "
        @page { size: A4; margin: 10mm }
        @page cover { size: A5; margin: 0 }
        .cover { page: cover; height: 100mm }
    ";
    let pdf = engine.render(html, css).expect("render").bytes;
    let trims = boxes(&pdf, "TrimBox");
    assert_eq!(trims.len(), 3, "intro, cover, body: got {trims:?}");
    assert!(close(trims[0], (210.0 * MM, 297.0 * MM)));
    assert!(close(trims[1], (148.0 * MM, 210.0 * MM)));
    assert!(close(trims[2], (210.0 * MM, 297.0 * MM)));
}

#[test]
fn bleed_and_marks_follow_the_named_page() {
    let engine = Engine::builder().build().expect("engine");
    let css = format!(
        "{CARD_CSS}
        @page front {{ bleed: 3mm; marks: crop }}
        @page back {{ bleed: 5mm }}"
    );
    let pdf = engine.render(CARD_HTML, &css).expect("render").bytes;
    let bleeds = boxes(&pdf, "BleedBox");
    assert_eq!(bleeds.len(), 2, "both pages bleed, got {bleeds:?}");
    assert!(
        close(bleeds[0], (91.0 * MM, 61.0 * MM)),
        "front bleeds 3 mm, got {:?}",
        bleeds[0]
    );
    assert!(
        close(bleeds[1], (65.0 * MM, 95.0 * MM)),
        "back bleeds 5 mm, got {:?}",
        bleeds[1]
    );
}

#[test]
fn a_document_without_page_names_is_unchanged() {
    // No `page` property and no named rule: byte-identical to rendering
    // without the named-page machinery (the WASM-parity baselines pin the
    // same thing across the fixture corpus).
    let engine = Engine::builder().build().expect("engine");
    let html = "<h1>Title</h1><p>Body</p>";
    let a = engine
        .render(html, "@page { size: A5; margin: 12mm }")
        .expect("render")
        .bytes;
    let b = engine
        .render(
            html,
            "@page { size: A5; margin: 12mm } @page unused { size: A3 }",
        )
        .expect("render")
        .bytes;
    assert_eq!(a, b, "an unused @page <name> rule must not change a byte");
}

#[cfg(feature = "raster-preview")]
#[test]
fn the_preview_raster_reports_each_page_at_its_own_size() {
    let engine = Engine::builder().build().expect("engine");
    for (index, (w_mm, h_mm)) in [(85.0, 55.0), (55.0, 85.0)].into_iter().enumerate() {
        let preview = engine
            .render_page_rgba_bounded_with_failure_diagnostics(
                CARD_HTML,
                CARD_CSS,
                index,
                1.0,
                u64::MAX,
            )
            .expect("raster");
        let (w, h) = (preview.page.width_px as f32, preview.page.height_px as f32);
        assert!(
            (w - w_mm * MM).abs() <= 1.0 && (h - h_mm * MM).abs() <= 1.0,
            "page {index}: {w}×{h}"
        );
    }
}

fn trims_of(html: &str, css: &str) -> (Vec<(f32, f32)>, Vec<otisk::DiagCode>) {
    let engine = Engine::builder().build().expect("engine");
    let result = engine.render(html, css).expect("render");
    (
        boxes(&result.bytes, "TrimBox"),
        result.diagnostics.iter().map(|d| d.code).collect(),
    )
}

#[test]
fn an_auto_wrapper_with_padding_opens_no_page_of_its_own() {
    // The wrapper's start value is its first child's (§3.2), and a break
    // separates siblings only: no blank page before the front.
    let html = r#"<div class="w"><div class="front">F</div><div class="back">B</div></div>"#;
    let css = "@page { margin: 0 } @page front { size: 85mm 55mm; margin: 0 } @page back { size: 85mm 55mm; margin: 0 }
        .w { padding-top: 2mm; border-top: 1px solid black } .front { page: front; height: 40mm } .back { page: back; height: 40mm }";
    let (trims, _) = trims_of(html, css);
    assert_eq!(trims.len(), 2, "front and back only, got {trims:?}");
}

#[test]
fn a_recto_break_wins_over_a_page_name_change() {
    let html = r#"<p>intro page one</p><div class="ch">chapter starts here</div>"#;
    let css = "@page { size: A5; margin: 15mm } @page chapter { size: A5; margin: 25mm } .ch { page: chapter; break-before: recto }";
    let (trims, _) = trims_of(html, css);
    assert_eq!(
        trims.len(),
        3,
        "intro, the inserted blank, the chapter on a recto: got {trims:?}"
    );
}

#[test]
fn an_inserted_blank_takes_the_name_of_the_page_after_it() {
    let html = r#"<div class="front">F</div><div class="back">B</div>"#;
    let css = "@page { margin: 0 } @page card { size: 85mm 55mm; margin: 0 } .front, .back { page: card; height: 55mm } .back { break-before: recto }";
    let (trims, _) = trims_of(html, css);
    assert_eq!(trims.len(), 3);
    for trim in trims {
        assert!(
            close(trim, (85.0 * MM, 55.0 * MM)),
            "every page is a card, got {trim:?}"
        );
    }
}

#[test]
fn a_page_a_named_box_runs_onto_keeps_its_name() {
    let words: String = (0..1500).map(|i| format!("w{i:04} ")).collect();
    let html = format!(r#"<p>intro</p><div class="note"><p>{words}</p></div><p>tail</p>"#);
    let css = "@page { size: A4; margin: 20mm } @page note { size: A4; margin: 20mm; bleed: 3mm } .note { page: note } p { margin: 0; font-size: 12pt }";
    let engine = Engine::builder().build().expect("engine");
    let pdf = engine.render(&html, css).expect("render").bytes;
    // Every page of the note bleeds (named), the intro and the tail do not.
    let pages = boxes(&pdf, "TrimBox").len();
    let bleeds = boxes(&pdf, "BleedBox").len();
    assert!(pages >= 4, "intro, at least two note pages, tail: {pages}");
    assert_eq!(
        bleeds,
        pages - 2,
        "every note page, continuation pages included, is named"
    );
}

#[test]
fn content_past_a_smaller_named_page_is_reported_not_cut_silently() {
    // Text with no set width on a page smaller than the largest named page
    // is laid out at the larger size: W0041 says so.
    let words: String = (0..60).map(|i| format!("w{i:02} ")).collect();
    let html = format!(r#"<div class="front">F</div><div class="back"><p>{words}</p></div>"#);
    let css = "@page front { size: 85mm 55mm; margin: 0 } @page back { size: 55mm 85mm; margin: 0 }
        body { margin: 0 } p { margin: 0 } .front { page: front; height: 55mm } .back { page: back }";
    let (_, codes) = trims_of(&html, css);
    assert!(
        codes.contains(&otisk::DiagCode::NamedPageContentOverflow),
        "got {codes:?}"
    );
    // Content that fits its pages raises nothing.
    let (_, codes) = trims_of(CARD_HTML, CARD_CSS);
    assert!(
        !codes.contains(&otisk::DiagCode::NamedPageContentOverflow),
        "got {codes:?}"
    );
}

#[test]
fn builder_pinned_margins_size_the_strip_too() {
    // The builder's margins win over `@page wide { margin: 0 }`, so the strip
    // is the pinned content box and the text stays inside the page.
    let words: String = (0..400).map(|i| format!("w{i:03} ")).collect();
    let html = format!(r#"<div class="wide"><p>{words}</p></div>"#);
    let css = "@page wide { size: A4; margin: 0 } .wide { page: wide }";
    let engine = Engine::builder()
        .with_margins_mm(25.0)
        .build()
        .expect("engine");
    let result = engine.render(&html, css).expect("render");
    assert!(
        !result
            .diagnostics
            .iter()
            .any(|d| d.code == otisk::DiagCode::NamedPageContentOverflow),
        "pinned margins: nothing overflows"
    );
}

#[test]
fn an_absurdly_tall_named_box_stays_within_the_page_cap() {
    // Naming the pages a box spans must not walk past the page cap.
    let engine = Engine::builder().build().expect("engine");
    let css = "@page tall { size: A5; margin: 0 } .t { page: tall; height: 100000000pt }";
    let started = std::time::Instant::now();
    let _ = engine.render(r#"<p>intro</p><div class="t">x</div>"#, css);
    assert!(
        started.elapsed().as_secs() < 20,
        "took {:?}",
        started.elapsed()
    );
}

#[test]
fn an_empty_block_between_named_pages_does_not_unname_the_next_one() {
    let html = r#"<div class="c">A</div><div></div><div class="c">B</div>"#;
    let css = "@page { margin: 0 } @page card { size: 85mm 55mm; margin: 0 } body { margin: 0 } .c { page: card; height: 55mm }";
    let (trims, _) = trims_of(html, css);
    assert_eq!(trims.len(), 2, "got {trims:?}");
    assert!(
        trims.iter().all(|t| close(*t, (85.0 * MM, 55.0 * MM))),
        "both pages are cards, got {trims:?}"
    );
}

#[test]
fn art_meant_to_be_clipped_and_documents_without_named_rules_raise_no_w0041() {
    // Absolutely positioned art past the trim on a page smaller than the strip.
    let html = r#"<div class="c"><div class="art"></div>Card</div>"#;
    let css = "@page card { size: 85mm 55mm; margin: 0; bleed: 3mm } body { margin: 0 }
        .c { page: card; height: 55mm; position: relative } .art { position: absolute; left: 70mm; top: 40mm; width: 30mm; height: 30mm; background: #c00 }";
    let (_, codes) = trims_of(html, css);
    assert!(
        !codes.contains(&otisk::DiagCode::NamedPageContentOverflow),
        "art past the trim: {codes:?}"
    );
    // `page: foo` without any `@page foo` rule: plain overflow is not a named-page matter.
    let html = r#"<div class="f"><div class="tall">x</div></div>"#;
    let css = "@page { size: A5; bleed: 3mm } .f { page: foo } .tall { height: 200mm }";
    let (_, codes) = trims_of(html, css);
    assert!(
        !codes.contains(&otisk::DiagCode::NamedPageContentOverflow),
        "no named rule: {codes:?}"
    );
}

#[test]
fn a_page_whose_only_block_has_no_height_still_takes_its_name() {
    // The back card's only child is absolutely positioned, so the card itself
    // is zero high: it still names its page.
    let html = r#"<div class="front">F</div><div class="back"><div class="art">B</div></div>"#;
    let css = "@page { margin: 0 } @page front { size: 85mm 55mm; margin: 0 } @page back { size: 55mm 85mm; margin: 0 }
        body { margin: 0 } .front { page: front; height: 55mm } .back { page: back; position: relative }
        .art { position: absolute; left: 5mm; top: 5mm; width: 20mm; height: 10mm }";
    let (trims, _) = trims_of(html, css);
    assert_eq!(trims.len(), 2, "got {trims:?}");
    assert!(
        close(trims[1], (55.0 * MM, 85.0 * MM)),
        "the back keeps its own size, got {:?}",
        trims[1]
    );
}

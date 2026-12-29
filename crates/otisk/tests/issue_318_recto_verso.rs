//! Issue 318 — `break-before: recto | verso` + blank-page insertion.
//!
//! The Czech book-typography roadmap is blunt about why this exists:
//! *"chapters opening on verso is an outright rejection"*. So every
//! assertion here is made against **actual page indices in the emitted
//! PDF**, read out of the `/Pages` `/Kids` array rather than inferred
//! from anything the layout pass says about itself.
//!
//! # The binding direction, and why it gets its own test
//!
//! This engine binds **left-to-right**. Page 1 of an LTR book is the
//! right-hand page, so **recto ⇔ odd folio ⇔ even 0-based page index**,
//! which is exactly the parity `@page :right` already resolves with.
//! Inverting that produces a document that is wrong on *every* chapter
//! opening and looks perfectly fine in a single-page preview — the
//! failure mode a test suite has to be built to catch.
//! [`issue_318_binding_direction_is_left_to_right`] is that test, and it
//! does not merely check "the index is even": it checks the chapter page
//! actually resolved the `@page :right` cascade, by giving `:right` a
//! distinctive left margin and reading the chapter's glyph x out of the
//! content stream.
//!
//! # The one ordering fact this suite pins
//!
//! Blank-page insertion happens **inside the page-flow loop**, i.e.
//! before `at_page::apply_per_page_geometry` runs. It has to: inserting
//! a blank changes the parity of every following page, which changes
//! which of `@page :left` / `:right` matches, which changes the resolved
//! top margin — the very input Issue 314's facing-page register
//! quantises. Any other order would resolve the cascade against
//! pre-blank indices and mis-register the whole remainder of the book.
//! [`issue_318_binding_direction_is_left_to_right`] pins the cascade
//! half and
//! [`issue_318_baseline_register_survives_an_inserted_blank`] pins the
//! Issue 313/314 half.

use otisk::Engine;

// ---------------------------------------------------------------------
// PDF page-tree reader
// ---------------------------------------------------------------------

/// One page of the emitted PDF, as read back out of the file.
#[derive(Debug)]
struct PdfPage {
    /// Every `1 0 0 1 tx ty Tm` operand pair on the page, in stream
    /// order.
    text_matrices: Vec<(f32, f32)>,
    /// Number of `Tj` show-text operators on the page. Zero is the
    /// operational definition of "this page carries no marks a reader
    /// would see as type" — body text, running head and folio alike.
    show_text_ops: usize,
}

impl PdfPage {
    fn is_blank(&self) -> bool {
        self.show_text_ops == 0
    }
    /// Distinct baseline y values, top-down (glyphs on one line share a
    /// `ty` exactly, so a tenth of a point folds a line together without
    /// merging two 12 pt-apart baselines).
    fn baselines(&self) -> Vec<f32> {
        let mut ys: Vec<f32> = self.text_matrices.iter().map(|&(_, y)| y).collect();
        ys.sort_by(|a, b| b.partial_cmp(a).expect("finite baseline"));
        ys.dedup_by(|a, b| (*a - *b).abs() < 0.1);
        ys
    }
    /// The smallest glyph x on the page — the left edge of the content
    /// area, and therefore an observable of the resolved left margin.
    fn min_x(&self) -> f32 {
        self.text_matrices
            .iter()
            .map(|&(x, _)| x)
            .fold(f32::INFINITY, f32::min)
    }
}

/// Split a PDF body into `object number -> object body` (uncompressed
/// cross-reference layout, which is what the engine emits).
fn objects(pdf: &[u8]) -> std::collections::BTreeMap<u32, &[u8]> {
    let mut out = std::collections::BTreeMap::new();
    let mut i = 0usize;
    while let Some(rel) = find(&pdf[i..], b" 0 obj\n") {
        let at = i + rel;
        // Walk back over the object number.
        let mut start = at;
        while start > 0 && pdf[start - 1].is_ascii_digit() {
            start -= 1;
        }
        let num: u32 = std::str::from_utf8(&pdf[start..at])
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let body_start = at + b" 0 obj\n".len();
        let end = find(&pdf[body_start..], b"\nendobj").map_or(pdf.len(), |r| body_start + r);
        out.insert(num, &pdf[body_start..end]);
        i = end.max(at + 1);
    }
    out
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|w| w == needle)
        .filter(|_| !needle.is_empty())
}

/// The inflated content stream of object `num`, or an empty vec when the
/// object carries no stream.
fn stream_data(body: &[u8]) -> Vec<u8> {
    let Some(s) = find(body, b"stream\n") else {
        return Vec::new();
    };
    let start = s + b"stream\n".len();
    let Some(e) = find(&body[start..], b"\nendstream") else {
        return Vec::new();
    };
    miniz_oxide::inflate::decompress_to_vec_zlib(&body[start..start + e])
        .expect("the engine's content streams are zlib streams")
}

/// Read every page of the emitted PDF **in `/Kids` order**, so page
/// indices here are the document's real page indices — blank pages
/// included. This is the whole point: a helper that keyed off "streams
/// that contain text" would silently drop exactly the pages this issue
/// is about.
fn pdf_pages(pdf: &[u8]) -> Vec<PdfPage> {
    let objs = objects(pdf);
    let pages_obj = objs
        .values()
        .find(|b| find(b, b"/Type /Pages").is_some())
        .expect("PDF must carry a /Pages node");
    let kids_start =
        find(pages_obj, b"/Kids [").expect("/Pages must carry /Kids") + b"/Kids [".len();
    let kids_len = find(&pages_obj[kids_start..], b"]").expect("unterminated /Kids");
    let kids_src =
        std::str::from_utf8(&pages_obj[kids_start..kids_start + kids_len]).expect("/Kids is ASCII");
    let kids: Vec<u32> = kids_src
        .split_whitespace()
        .collect::<Vec<_>>()
        .chunks(3)
        .filter_map(|c| c.first().and_then(|n| n.parse().ok()))
        .collect();
    assert!(!kids.is_empty(), "PDF must have at least one page");

    kids.iter()
        .map(|kid| {
            let page = objs.get(kid).expect("dangling /Kids reference");
            let contents = find(page, b"/Contents ")
                .map(|p| p + b"/Contents ".len())
                .and_then(|p| {
                    let s = std::str::from_utf8(&page[p..(p + 12).min(page.len())]).ok()?;
                    s.split_whitespace().next()?.parse::<u32>().ok()
                })
                .expect("every /Page must carry /Contents");
            let data = objs
                .get(&contents)
                .map(|b| stream_data(b))
                .unwrap_or_default();
            parse_content_stream(&data)
        })
        .collect()
}

fn parse_content_stream(data: &[u8]) -> PdfPage {
    let mut text_matrices = Vec::new();
    let mut show_text_ops = 0usize;
    for line in data.split(|b| *b == b'\n') {
        let Ok(s) = std::str::from_utf8(line) else {
            // A `Tj` operand is a PDF string of raw glyph codes and need
            // not be UTF-8; count it and move on.
            if line.ends_with(b" Tj") {
                show_text_ops += 1;
            }
            continue;
        };
        if s.trim_end().ends_with(" Tj") || s.trim_end() == "Tj" {
            show_text_ops += 1;
        }
        let tokens: Vec<&str> = s.split_whitespace().collect();
        if tokens.len() != 7 || tokens[6] != "Tm" {
            continue;
        }
        if tokens[0] != "1" || tokens[1] != "0" || tokens[2] != "0" || tokens[3] != "1" {
            continue;
        }
        if let (Ok(tx), Ok(ty)) = (tokens[4].parse::<f32>(), tokens[5].parse::<f32>()) {
            text_matrices.push((tx, ty));
        }
    }
    PdfPage {
        text_matrices,
        show_text_ops,
    }
}

fn render(html: &str, css: &str) -> Vec<u8> {
    Engine::builder()
        .build()
        .expect("default builder")
        .render(html, css)
        .expect("render must succeed")
        .bytes
}

/// 0-based indices of every blank page in the emitted document.
fn blank_indices(pages: &[PdfPage]) -> Vec<usize> {
    pages
        .iter()
        .enumerate()
        .filter(|(_, p)| p.is_blank())
        .map(|(i, _)| i)
        .collect()
}

/// A small, exactly-representable book page: 200 × 300 pt on a 20 pt
/// margin.
const PAGE_CSS: &str = "@page { size: 200pt 300pt; margin: 20pt; } body { font-size: 10pt; } \
                        h1 { font-size: 14pt; margin: 0; }";

// ---------------------------------------------------------------------
// 1. `recto` — the headline acceptance.
// ---------------------------------------------------------------------

/// **The headline.** A chapter heading carrying `break-before: recto`
/// opens on an **odd folio**, and the engine inserts a blank verso to
/// make that true when the next available page is the wrong side.
///
/// Page 1 (recto) carries the front matter, so the next available page
/// is folio 2 — a verso. The chapter must therefore land on folio 3,
/// with folio 2 emitted blank.
#[test]
fn issue_318_recto_opens_on_an_odd_folio_inserting_a_blank_verso() {
    let pdf = render(
        "<body><p>Front matter on the opening recto.</p>\
         <h1 class=\"r\">Kapitola druhá</h1>\
         <p>Body of the second chapter.</p></body>",
        &format!("{PAGE_CSS} .r {{ break-before: recto; }}"),
    );
    let pages = pdf_pages(&pdf);
    assert_eq!(pages.len(), 3, "front matter + inserted blank + chapter");
    assert_eq!(
        blank_indices(&pages),
        vec![1],
        "folio 2 (the verso) must be the inserted blank"
    );
    // 0-based index 2 == folio 3 == odd == recto.
    assert!(!pages[2].is_blank(), "the chapter page must carry type");
    assert_eq!(
        (2 + 1) % 2,
        1,
        "the chapter's folio must be ODD — that is what recto means here"
    );
}

/// The mirror case: when the next available page is *already* a recto,
/// no blank is inserted. Half of all chapter openings are this one, and
/// an implementation that always advanced two pages would double the
/// length of every book.
#[test]
fn issue_318_recto_inserts_no_blank_when_the_next_page_is_already_recto() {
    let pdf = render(
        "<body><p>Folio one.</p>\
         <p class=\"p\">Folio two.</p>\
         <h1 class=\"r\">Kapitola</h1><p>Body.</p></body>",
        &format!("{PAGE_CSS} .p {{ break-before: page; }} .r {{ break-before: recto; }}"),
    );
    let pages = pdf_pages(&pdf);
    assert_eq!(pages.len(), 3, "no blank should be needed");
    assert_eq!(
        blank_indices(&pages),
        Vec::<usize>::new(),
        "folio 3 was already a recto — inserting a blank would be a bug"
    );
}

// ---------------------------------------------------------------------
// 2. `verso` — the mirror.
// ---------------------------------------------------------------------

/// `break-before: verso` lands on an **even** folio, inserting a blank
/// recto when the next available page is odd.
#[test]
fn issue_318_verso_opens_on_an_even_folio_inserting_a_blank_recto() {
    // Folios 1 and 2 carry content, so the next available page is folio
    // 3 — a recto. The verso break must skip it.
    let pdf = render(
        "<body><p>Folio one.</p>\
         <p class=\"p\">Folio two.</p>\
         <h1 class=\"v\">Spread opener</h1><p>Body.</p></body>",
        &format!("{PAGE_CSS} .p {{ break-before: page; }} .v {{ break-before: verso; }}"),
    );
    let pages = pdf_pages(&pdf);
    assert_eq!(
        pages.len(),
        4,
        "two content pages + blank recto + the verso"
    );
    assert_eq!(
        blank_indices(&pages),
        vec![2],
        "folio 3 is the inserted blank"
    );
    assert!(!pages[3].is_blank());
    assert_eq!((3 + 1) % 2, 0, "the opener's folio must be EVEN");
}

/// …and inserts nothing when the next available page is already a
/// verso.
#[test]
fn issue_318_verso_inserts_no_blank_when_the_next_page_is_already_verso() {
    let pdf = render(
        "<body><p>Folio one.</p><h1 class=\"v\">Spread opener</h1><p>Body.</p></body>",
        &format!("{PAGE_CSS} .v {{ break-before: verso; }}"),
    );
    let pages = pdf_pages(&pdf);
    assert_eq!(pages.len(), 2);
    assert_eq!(blank_indices(&pages), Vec::<usize>::new());
}

/// **The document-start convention, pinned.** `break-before: verso` on
/// the very first box legitimately produces a blank recto folio 1 with
/// the content on folio 2 — a half-title whose reverse is deliberately
/// left empty. The forced-break "ignore a break at the very start of the
/// flow" rule that `break-before: page` obeys is *not* applied to a side
/// break, because for a side break the leading blank is the request.
///
/// `recto` in the same position is a no-op, because folio 1 is already a
/// recto — which is the case where a leading blank really would be a
/// bug.
#[test]
fn issue_318_verso_on_the_first_box_opens_a_blank_recto_but_recto_does_not() {
    let verso = pdf_pages(&render(
        "<body><h1 class=\"v\">Opening on a verso</h1><p>Body.</p></body>",
        &format!("{PAGE_CSS} .v {{ break-before: verso; }}"),
    ));
    assert_eq!(verso.len(), 2, "blank folio 1 + the verso opener");
    assert_eq!(blank_indices(&verso), vec![0]);

    let recto = pdf_pages(&render(
        "<body><h1 class=\"r\">Opening on a recto</h1><p>Body.</p></body>",
        &format!("{PAGE_CSS} .r {{ break-before: recto; }}"),
    ));
    assert_eq!(recto.len(), 1, "folio 1 is already a recto — no blank");
    assert_eq!(blank_indices(&recto), Vec::<usize>::new());
}

// ---------------------------------------------------------------------
// 3. The binding direction.
// ---------------------------------------------------------------------

/// **The binding-direction pin, and the cascade-ordering pin in one.**
///
/// `@page :right` is given a distinctive 60 pt left margin. If recto is
/// the odd folio (this engine's LTR house convention), a
/// `break-before: recto` chapter lands on folio 3, which `:right`
/// matches, and its glyphs start at x = 60. If the convention were
/// inverted the chapter would land on folio 2, `:left` would match, and
/// the glyphs would start at x = 20.
///
/// The same assertion is what pins the **ordering**: the `@page` cascade
/// is resolved against the page index the document ends up with, i.e.
/// *after* the blank was inserted. Insert the blank later and folio 3
/// would have been resolved as though it were folio 2.
#[test]
fn issue_318_binding_direction_is_left_to_right() {
    let css = "@page { size: 200pt 300pt; margin: 20pt; } \
               @page :right { margin-left: 60pt; } \
               @page :left  { margin-left: 20pt; } \
               body { font-size: 10pt; } h1 { font-size: 14pt; margin: 0; } \
               .r { break-before: recto; }";
    let pages = pdf_pages(&render(
        "<body><p>Front matter.</p><h1 class=\"r\">Kapitola</h1><p>Body.</p></body>",
        css,
    ));
    assert_eq!(pages.len(), 3);
    assert_eq!(blank_indices(&pages), vec![1]);
    // Folio 1 is a recto too — the front matter also sits at x = 60.
    assert!(
        (pages[0].min_x() - 60.0).abs() < 0.05,
        "folio 1 is a recto; @page :right should have moved it to x=60, got {}",
        pages[0].min_x()
    );
    assert!(
        (pages[2].min_x() - 60.0).abs() < 0.05,
        "THE BINDING DIRECTION IS INVERTED (or the @page cascade ran before \
         the blank was inserted): the `break-before: recto` chapter landed on \
         a page whose resolved left margin is {} pt, not the 60 pt this \
         stylesheet gives `@page :right`. recto must be the ODD folio.",
        pages[2].min_x()
    );
}

// ---------------------------------------------------------------------
// 4. What the blank carries.
// ---------------------------------------------------------------------

/// **The publisher-visible decision, pinned.** An inserted blank carries
/// *nothing* — no running head, no folio. Every other page of the same
/// document carries both, from the same bare `@page` rule, so this test
/// fails both ways: if the blank sprouts a head, and if the suppression
/// leaks onto real pages.
#[test]
fn issue_318_inserted_blank_suppresses_running_head_and_folio() {
    let css = "@page { size: 200pt 300pt; margin: 20pt; \
               @top-center { content: \"RUNNING HEAD\"; } \
               @bottom-center { content: counter(page); } } \
               body { font-size: 10pt; } h1 { font-size: 14pt; margin: 0; } \
               .r { break-before: recto; }";
    let pdf = render(
        "<body><p>Front matter.</p><h1 class=\"r\">Kapitola</h1><p>Body.</p></body>",
        css,
    );
    let pages = pdf_pages(&pdf);
    assert_eq!(pages.len(), 3);
    assert!(
        pages[1].is_blank(),
        "the inserted blank must carry no marks at all — it has {} show-text ops",
        pages[1].show_text_ops
    );
    for i in [0usize, 2] {
        assert!(
            pages[i].show_text_ops > 0,
            "page {i} must still carry its running head and folio"
        );
    }
    // The suppression is scoped to the blank, not a blanket "drop the
    // running head": exactly the two real pages still carry it.
    let text = pdf_extract::extract_text_from_mem(&pdf).expect("extract text");
    assert_eq!(
        text.matches("RUNNING HEAD").count(),
        2,
        "exactly the two non-blank pages carry the running head; got:\n{text}"
    );
}

// ---------------------------------------------------------------------
// 5. Numbering and `target-counter` across a blank.
// ---------------------------------------------------------------------

/// The inserted blank **counts**. `counter(pages)` includes it, and the
/// folio printed on the chapter recto is 3, not 2 — the blank spent a
/// folio even though it did not print one.
#[test]
fn issue_318_page_numbering_counts_the_inserted_blank() {
    let css = "@page { size: 200pt 300pt; margin: 20pt; \
               @bottom-center { content: counter(page) \" of \" counter(pages); } } \
               body { font-size: 10pt; } h1 { font-size: 14pt; margin: 0; } \
               .r { break-before: recto; }";
    let pdf = render(
        "<body><p>Front matter.</p><h1 class=\"r\">Kapitola</h1><p>Body.</p></body>",
        css,
    );
    assert_eq!(pdf_pages(&pdf).len(), 3);
    let text = pdf_extract::extract_text_from_mem(&pdf).expect("extract text");
    assert!(
        text.contains("1 of 3"),
        "folio 1 must know the document runs to 3 pages; got:\n{text}"
    );
    assert!(
        text.contains("3 of 3"),
        "the chapter recto must print folio 3 — the blank spent folio 2; got:\n{text}"
    );
    assert!(
        !text.contains("2 of 3"),
        "folio 2 is the inserted blank and must not print its own folio; got:\n{text}"
    );
}

/// A `target-counter()` folio reference (Issue 329) resolving **across**
/// an inserted blank still names the right page.
///
/// The auto-TOC sits on folio 1; `break-before: recto` on each chapter
/// puts Alpha on folio 3 (blank folio 2 inserted) and Beta on folio 5
/// (blank folio 4 inserted). Both folios are read back out of the
/// rendered TOC text.
#[test]
fn issue_318_target_counter_folio_resolves_across_an_inserted_blank() {
    let pdf = render(
        "<body>\
           <section otisk-toc-list><h2>Obsah</h2></section>\
           <h1 otisk-toc class=\"r\">Alpha Chapter Heading</h1>\
           <p>Body of the alpha chapter.</p>\
           <h1 otisk-toc class=\"r\">Beta Chapter Heading</h1>\
           <p>Body of the beta chapter.</p>\
         </body>",
        &format!("{PAGE_CSS} .r {{ break-before: recto; }}"),
    );
    let pages = pdf_pages(&pdf);
    assert_eq!(pages.len(), 5, "TOC + blank + Alpha + blank + Beta");
    assert_eq!(blank_indices(&pages), vec![1, 3]);

    let text = pdf_extract::extract_text_from_mem(&pdf).expect("extract text");
    assert!(
        text.contains("Alpha Chapter Heading 3"),
        "Alpha's TOC folio must read 3 (it landed on the recto after the \
         inserted blank); got:\n{text}"
    );
    assert!(
        text.contains("Beta Chapter Heading 5"),
        "Beta's TOC folio must read 5; got:\n{text}"
    );
}

// ---------------------------------------------------------------------
// 6. Composition with the other break machinery.
// ---------------------------------------------------------------------

/// `break-after: recto | verso` is accepted and honoured too: the
/// content *following* the box opens on a page of the requested side.
#[test]
fn issue_318_break_after_recto_puts_the_following_content_on_a_recto() {
    let pdf = render(
        "<body><p class=\"a\">Front matter.</p><p>Following body text.</p></body>",
        &format!("{PAGE_CSS} .a {{ break-after: recto; }}"),
    );
    let pages = pdf_pages(&pdf);
    assert_eq!(
        pages.len(),
        3,
        "front matter, inserted blank verso, follower"
    );
    assert_eq!(blank_indices(&pages), vec![1]);
}

/// **A recto break takes priority over a keep constraint rather than
/// fighting it.** A heading that is both `break-before: recto` and
/// keep-with-next (`break-after: avoid`) opens at the top of the recto
/// and its follower stays with it — the keep bounce must not fire a
/// second time and push the heading a further page on.
#[test]
fn issue_318_recto_break_wins_over_keep_with_next() {
    let pdf = render(
        "<body><p>Front matter.</p>\
         <h1 class=\"r\">Kapitola</h1>\
         <p>The paragraph that must stay with the heading.</p></body>",
        &format!("{PAGE_CSS} .r {{ break-before: recto; break-after: avoid; }}"),
    );
    let pages = pdf_pages(&pdf);
    assert_eq!(
        pages.len(),
        3,
        "the keep must not add a page on top of the recto break"
    );
    assert_eq!(blank_indices(&pages), vec![1]);
    // Heading + following paragraph both on the chapter recto: at least
    // two distinct baselines.
    assert!(
        pages[2].baselines().len() >= 2,
        "heading and its follower must share the chapter recto; the page \
         carries {} baseline(s)",
        pages[2].baselines().len()
    );
}

/// **Outside a paged context the keywords degrade to `page`, not to
/// nothing.**
///
/// A table row fragments against the page content height with no notion
/// of a bound side, so `recto` / `verso` cannot mean "the right-hand
/// page" there. The *forced* half of the keyword still has to survive:
/// the row starts a new fragment exactly as `break-before: page` would.
/// Dropping it silently (the pre-318 behaviour, where both keywords
/// parsed to `page` and this path only matched `page | column`) would
/// leave a row that asked for a fresh page sitting mid-page.
///
/// The `auto` arm is the control: without a forced break the two rows
/// share one page, so a passing `recto` arm cannot be an accident of the
/// fixture's height.
#[test]
fn issue_318_degrades_to_page_where_a_side_has_no_meaning() {
    let html = "<body><table><tbody><tr><td>Row one cell</td></tr>\
                <tr class=\"r\"><td>Row two cell</td></tr></tbody></table></body>";
    let css = |kw: &str| {
        format!(
            "@page {{ size: 200pt 300pt; margin: 20pt; }} body {{ font-size: 10pt; }} \
                 .r {{ break-before: {kw}; }}"
        )
    };
    let n = |kw: &str| pdf_pages(&render(html, &css(kw))).len();
    assert_eq!(n("auto"), 1, "control: no forced break, one page");
    assert_eq!(
        n("page"),
        2,
        "control: `page` forces the row onto a fragment of its own"
    );
    assert_eq!(
        n("recto"),
        2,
        "`recto` must degrade to `page` here, not to `auto`"
    );
    assert_eq!(
        n("verso"),
        2,
        "`verso` must degrade to `page` here, not to `auto`"
    );
}

/// The companion half of the degrade contract: where `break-before:
/// page` is itself inert, `recto` / `verso` are inert *in the same way*
/// — they never become a stronger break than `page` in a context that
/// cannot honour either.
///
/// Inside a multi-column container the page-flow loop deliberately does
/// not run the per-block break machinery at all (Issue 359 — a
/// descendant's taffy rect lives in the un-balanced single-column strip,
/// so its positions are phantom); column-frame fragmentation belongs to
/// the splitter. `page` produces no page there and neither may `recto`.
#[test]
fn issue_318_matches_page_exactly_inside_a_multi_column_container() {
    let html = "<body><div class=\"cols\"><p>Column body text one.</p>\
                <h1 class=\"r\">Kapitola</h1><p>Column body text two.</p></div></body>";
    let css = |kw: &str| {
        format!(
            "@page {{ size: 200pt 300pt; margin: 20pt; }} body {{ font-size: 10pt; }} \
             h1 {{ font-size: 14pt; margin: 0; }} .cols {{ column-count: 2; }} \
             .r {{ break-before: {kw}; }}"
        )
    };
    let n = |kw: &str| pdf_pages(&render(html, &css(kw))).len();
    let baseline = n("page");
    assert_eq!(
        n("recto"),
        baseline,
        "`recto` must track `page` exactly here"
    );
    assert_eq!(
        n("verso"),
        baseline,
        "`verso` must track `page` exactly here"
    );
}

/// Issue 305's orphans/widows clamp composes with a forced side break:
/// the paragraph that follows the chapter opening is not left with a
/// single stranded line, and the recto break itself is unaffected.
#[test]
fn issue_318_orphans_widows_compose_with_a_forced_recto_break() {
    let long = "Příliš žluťoučký kůň úpěl ďábelské ódy a v každé sloce znovu \
                opakoval tu samou větu o zlatém dešti nad Prahou. ";
    let body = format!(
        "<body><p>Front matter.</p><h1 class=\"r\">Kapitola</h1><p>{}</p></body>",
        long.repeat(12)
    );
    let pdf = render(
        &body,
        &format!("{PAGE_CSS} .r {{ break-before: recto; }} p {{ orphans: 3; widows: 3; }}"),
    );
    let pages = pdf_pages(&pdf);
    assert!(pages.len() >= 4);
    assert_eq!(blank_indices(&pages), vec![1], "only folio 2 is blank");
    // The last page must not carry a single widowed line.
    let last = pages.last().expect("non-empty");
    assert!(
        last.baselines().len() >= 3,
        "widows: 3 must survive the forced recto break — the final page \
         carries {} line(s)",
        last.baselines().len()
    );
}

// ---------------------------------------------------------------------
// 7. The Issue 313 / 314 interaction.
// ---------------------------------------------------------------------

/// Facing-page book geometry with a live baseline grid **and** a
/// differing per-page top margin, so Issue 314's register is actually
/// doing work rather than passing a zero delta through.
///
/// 200 × 400 pt on a 20 pt base margin gives a 360 pt content height —
/// exactly 30 × the 12 pt step. `@page :left` sinks the top margin by
/// one whole step (20 → 32 pt), which the register applies verbatim and
/// silently.
const REGISTER_CSS: &str = "@page { size: 200pt 400pt; margin: 20pt; } \
     @page :left  { margin-top: 32pt; margin-left: 40pt; margin-right: 20pt; } \
     @page :right { margin-left: 20pt; margin-right: 40pt; } \
     body { margin: 0; font-size: 10pt; line-height: 12pt; line-height-step: 12pt; } \
     p { margin: 0 0 12pt 0; } h1 { font-size: 10pt; line-height: 12pt; margin: 0 0 12pt 0; } \
     .r { break-before: recto; }";

const REGISTER_STEP_PT: f32 = 12.0;
const REGISTER_PAGE_H_PT: f32 = 400.0;
const REGISTER_BASE_MARGIN_TOP_PT: f32 = 20.0;
/// Where the shared ladder starts, in PDF user space (y grows up).
const REGISTER_LADDER_TOP_PDF_Y: f32 = REGISTER_PAGE_H_PT - REGISTER_BASE_MARGIN_TOP_PT;

/// Issue 314's register predicate: is this baseline an integer number of
/// grid steps below the *base* content-box top of its page?
fn on_ladder(baseline_pdf_y: f32) -> bool {
    let depth = REGISTER_LADDER_TOP_PDF_Y - baseline_pdf_y;
    if depth <= 0.0 {
        return false;
    }
    let k = depth / REGISTER_STEP_PT;
    (k - k.round()).abs() * REGISTER_STEP_PT < 0.05
}

fn assert_all_on_ladder(pages: &[PdfPage], what: &str) {
    for (i, page) in pages.iter().enumerate() {
        if page.is_blank() {
            continue;
        }
        for y in page.baselines() {
            assert!(
                on_ladder(y),
                "{what}: page {i} has a baseline at PDF y={y}, \
                 {}pt below the shared ladder top — not a whole number of \
                 {REGISTER_STEP_PT}pt steps. Inserting a blank page took the \
                 remainder of the book out of register.",
                REGISTER_LADDER_TOP_PDF_Y - y
            );
        }
    }
}

/// **Issue 313 / 314 interaction — the register survives an inserted
/// blank.**
///
/// Inserting a blank page flips the parity of every following page,
/// which flips which of `@page :left` / `:right` matches, which changes
/// the resolved top margin — precisely the input Issue 314's register
/// quantises. So blank-page insertion can silently re-register or
/// de-register the whole remainder of a book.
///
/// It does not, and the reason is an ordering fact: blank insertion
/// happens inside the page-flow loop, *before*
/// `at_page::apply_per_page_geometry`. The cascade therefore resolves
/// against the final page indices, the register quantises the resulting
/// (whole-step) delta, and every baseline on every page — before the
/// blank and after it — stays on the one shared ladder.
///
/// The fixture is built so the test can actually fail: the `:left` top
/// margin differs from the base, so the pages the blank re-parities get
/// a *different* rigid translation than they had before it.
#[test]
fn issue_318_baseline_register_survives_an_inserted_blank() {
    let body = "Příliš žluťoučký kůň úpěl ďábelské ódy a v každé sloce znovu \
                opakoval tu samou větu o zlatém dešti nad Prahou.";
    let prose = |n: usize| -> String {
        (0..n)
            .map(|_| format!("<p>{body}</p>"))
            .collect::<Vec<_>>()
            .join("")
    };
    let html = format!(
        "<body>{}<h1 class=\"r\">Kapitola druhá</h1>{}</body>",
        prose(5),
        prose(10)
    );
    let pdf = render(&html, REGISTER_CSS);
    let pages = pdf_pages(&pdf);

    let blanks = blank_indices(&pages);
    assert_eq!(
        blanks.len(),
        1,
        "the fixture must actually insert exactly one blank for this test \
         to mean anything; got blanks at {blanks:?} across {} pages",
        pages.len()
    );
    let blank = blanks[0];
    assert!(
        blank % 2 == 1,
        "the skipped page must be a verso (odd 0-based index); got {blank}"
    );
    assert!(
        pages.len() > blank + 2,
        "the fixture must run at least two pages PAST the blank so the \
         re-parity is observable; got {} pages with the blank at {blank}",
        pages.len()
    );

    assert_all_on_ladder(&pages, "recto break with a facing-page grid");

    // …and the parity really did flip through the blank. `@page :left`
    // carries a 40 pt inner margin and `:right` a 20 pt one, so the
    // resolved left margin of every page is a direct readout of which
    // rule matched. It must track the **final** page index — the one the
    // blank is part of. This is the ordering assertion: were the cascade
    // resolved before the blank existed, every page after it would carry
    // the wrong rule (and, with the differing `:left` top margin, the
    // wrong vertical translation too).
    for (i, page) in pages.iter().enumerate() {
        if page.is_blank() {
            continue;
        }
        // 0-based even == odd folio == recto == `@page :right`.
        let expected = if i % 2 == 0 { 20.0f32 } else { 40.0f32 };
        assert!(
            (page.min_x() - expected).abs() < 0.05,
            "page {i} resolved a left margin of {} pt, expected {expected} pt \
             — the @page parity cascade did not see the inserted blank",
            page.min_x()
        );
    }
}

/// The same interaction with a **non**-grid-sized per-page top margin,
/// so Issue 314's quantiser is actively correcting rather than passing a
/// whole-step delta through. `@page :left` asks for a 30 pt top margin
/// against a 20 pt base — a 10 pt shift on a 12 pt step. The register
/// sinks it to 12 pt and raises `W0034`; every baseline on every page,
/// on both sides of the inserted blank, still lands on the one ladder.
#[test]
fn issue_318_off_grid_page_margin_still_registers_across_an_inserted_blank() {
    let body = "Příliš žluťoučký kůň úpěl ďábelské ódy a v každé sloce znovu \
                opakoval tu samou větu o zlatém dešti nad Prahou.";
    let prose = |n: usize| -> String {
        (0..n)
            .map(|_| format!("<p>{body}</p>"))
            .collect::<Vec<_>>()
            .join("")
    };
    let html = format!(
        "<body>{}<h1 class=\"r\">Kapitola druhá</h1>{}</body>",
        prose(5),
        prose(10)
    );
    let css = REGISTER_CSS.replace("margin-top: 32pt", "margin-top: 30pt");
    let result = Engine::builder()
        .build()
        .expect("default builder")
        .render(&html, &css)
        .expect("render must succeed");
    let pages = pdf_pages(&result.bytes);
    assert_eq!(blank_indices(&pages).len(), 1, "one blank must be inserted");
    assert_all_on_ladder(&pages, "off-grid :left margin across an inserted blank");
    assert!(
        result
            .diagnostics
            .iter()
            .any(|d| d.code == otisk::DiagCode::BaselineGridPageShift),
        "the off-grid top margin must still announce itself as W0034"
    );
}

/// The control: the *same* document with `break-before: page` instead of
/// `recto` inserts no blank and holds the same ladder. Without this the
/// test above could pass on a build where the register is trivially
/// satisfied for the wrong reason.
#[test]
fn issue_318_register_control_page_break_holds_the_same_ladder() {
    let body = "Příliš žluťoučký kůň úpěl ďábelské ódy a v každé sloce znovu \
                opakoval tu samou větu o zlatém dešti nad Prahou.";
    let prose = |n: usize| -> String {
        (0..n)
            .map(|_| format!("<p>{body}</p>"))
            .collect::<Vec<_>>()
            .join("")
    };
    let html = format!(
        "<body>{}<h1 class=\"r\">Kapitola druhá</h1>{}</body>",
        prose(5),
        prose(10)
    );
    let css = REGISTER_CSS.replace("break-before: recto", "break-before: page");
    let pages = pdf_pages(&render(&html, &css));
    assert_eq!(
        blank_indices(&pages),
        Vec::<usize>::new(),
        "`break-before: page` must not insert anything"
    );
    assert_all_on_ladder(&pages, "page break with a facing-page grid");
}

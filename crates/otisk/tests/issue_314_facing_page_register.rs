//! Issue 314 — facing-page (recto/verso) baseline register.
//!
//! The roadmap names one acceptance for this issue: *hold a spread up
//! to the light and the baselines coincide*. Every test here is that
//! test, measured from the **emitted PDF** — the same `1 0 0 1 tx ty
//! Tm` scan Issue 313 uses, run over the PDF with its content streams
//! inflated.
//!
//! # What "register" means here, precisely
//!
//! Every page's baselines sit at `page_top_edge − (base_margin_top + k
//! · step)` for integer `k ≥ 1` — **one ladder, in page coordinates,
//! shared by every page of the document** and therefore by both pages
//! of every spread. [`on_ladder`] is that predicate and it is what
//! nearly every assertion below reduces to. Two facing pages set solid
//! on the grid then have *identical* baseline lists, which
//! [`assert_pages_coincide`] asserts directly.
//!
//! # The mechanism, in one paragraph
//!
//! Issue 313 anchors each page's grid to that page's own content-box
//! top, and the assembler maps content-strip y onto page y with the
//! **base** top margin on every page — so the pages leave the
//! assembler already in register. The one thing that breaks it is
//! `at_page::apply_per_page_geometry`, which translates a page whose
//! `@page :first` / `:left` / `:right` cascade resolved different
//! margins by `(per.left − base.left, per.top − base.top)`. Issue 314
//! quantises the **vertical** half of that translation onto the grid
//! (rounding up, so content can only sink further below the declared
//! top margin, never climb into it) and leaves the horizontal half
//! alone. Mirrored inner/outer margins therefore cost nothing; a
//! differing top margin snaps and raises `W0034`.
//!
//! # Documented limitation pinned here
//!
//! The register is to the **declared step**. When the leading occupies
//! more than one grid cell (`line-height: 13pt` on a 12 pt step ⇒ a 24
//! pt advance) a page shifted by an odd number of steps still lies on
//! the shared ladder but can occupy the *other* rungs — see
//! `issue_314_register_is_to_the_step_not_to_the_line_advance`. Setting
//! the step to the leading (the configuration a book actually uses, and
//! the one every other test here runs) makes the two identical.

use otisk::Engine;

#[path = "support/pdf_streams.rs"]
mod pdf_streams;

/// A facing-page book geometry sized so every number is exact in f32:
/// a 200 × 400 pt page on a 20 pt base margin gives a 360 pt content
/// height — exactly 30 × the 12 pt step. `:left` / `:right` carry the
/// mirrored inner/outer margins of a real book (a 40 pt gutter side, a
/// 20 pt trim side), which is the case Issue 314 must survive without
/// touching the vertical grid.
const BOOK_CSS: &str = "@page { size: 200pt 400pt; margin: 20pt; } \
                        @page :left { margin-left: 40pt; margin-right: 20pt; } \
                        @page :right { margin-left: 20pt; margin-right: 40pt; } \
                        body { margin: 0; font-size: 10pt; line-height: 12pt; \
                        line-height-step: 12pt; } p { margin: 0 0 12pt 0; }";

/// The step used by every fixture here.
const STEP_PT: f32 = 12.0;
/// Page height in pt (see [`BOOK_CSS`]).
const PAGE_H_PT: f32 = 400.0;
/// The **base** top margin — the anchor of the shared ladder. A page
/// whose own `@page` rule resolves a different top margin still
/// registers against this one.
const BASE_MARGIN_TOP_PT: f32 = 20.0;
/// Where the shared ladder starts, in PDF user space (y grows up).
const LADDER_TOP_PDF_Y: f32 = PAGE_H_PT - BASE_MARGIN_TOP_PT;

/// A body of Czech running text long enough to wrap several times in
/// the 140 pt measure.
const BODY: &str = "Příliš žluťoučký kůň úpěl ďábelské ódy a v každé sloce \
                    znovu opakoval tu samou větu o zlatém dešti nad Prahou.";

/// A 1 × 1 transparent PNG — enough to put a real replaced element in
/// the flow without dragging a fixture file in.
const PIXEL_PNG: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAf\
                         FcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

fn render(html: &str, css: &str) -> Vec<u8> {
    let engine = Engine::builder().build().expect("default builder");
    pdf_streams::inflate_streams(&engine.render(html, css).expect("render must succeed").bytes)
}

/// Every glyph text matrix `1 0 0 1 <tx> <ty> Tm`, grouped per page.
///
/// Each page's content stream is its own PDF object, so splitting on
/// the `endstream` marker keeps pages apart (same technique as the
/// Issue 313 suite).
fn pages_of_glyphs(pdf: &[u8]) -> Vec<Vec<(f32, f32)>> {
    let mut pages: Vec<Vec<(f32, f32)>> = Vec::new();
    let mut current: Vec<(f32, f32)> = Vec::new();
    let mut seen_text = false;
    for line in pdf.split(|b| *b == b'\n') {
        let Ok(s) = std::str::from_utf8(line) else {
            continue;
        };
        if s.trim() == "endstream" {
            if seen_text {
                pages.push(std::mem::take(&mut current));
                seen_text = false;
            }
            continue;
        }
        let tokens: Vec<&str> = s.split_whitespace().collect();
        if tokens.len() != 7 || tokens[6] != "Tm" {
            continue;
        }
        if tokens[0] != "1" || tokens[1] != "0" || tokens[2] != "0" || tokens[3] != "1" {
            continue;
        }
        let (Ok(tx), Ok(ty)) = (tokens[4].parse::<f32>(), tokens[5].parse::<f32>()) else {
            continue;
        };
        current.push((tx, ty));
        seen_text = true;
    }
    if seen_text {
        pages.push(current);
    }
    pages
}

/// The distinct baseline y values of one page, top-down.
///
/// Glyphs on one line share a `ty` exactly, so a tenth-of-a-point
/// tolerance folds a line together without ever merging two 12 pt-apart
/// baselines.
fn baselines(page: &[(f32, f32)]) -> Vec<f32> {
    let mut ys: Vec<f32> = page.iter().map(|&(_, y)| y).collect();
    ys.sort_by(|a, b| b.partial_cmp(a).expect("finite baseline"));
    ys.dedup_by(|a, b| (*a - *b).abs() < 0.1);
    ys
}

/// Baselines per page, in page order.
fn pages_of_baselines(pdf: &[u8]) -> Vec<Vec<f32>> {
    pages_of_glyphs(pdf).iter().map(|p| baselines(p)).collect()
}

/// **The register predicate.** Does `baseline_pdf_y` sit on the shared
/// ladder — an integer number of steps below the *base* content-box top
/// of its page?
fn on_ladder(baseline_pdf_y: f32) -> bool {
    on_ladder_of(baseline_pdf_y, LADDER_TOP_PDF_Y, STEP_PT)
}

/// [`on_ladder`] parameterised for the fixtures that do not use
/// [`BOOK_CSS`]'s geometry.
fn on_ladder_of(baseline_pdf_y: f32, ladder_top_pdf_y: f32, step: f32) -> bool {
    let depth = ladder_top_pdf_y - baseline_pdf_y;
    if depth <= 0.0 {
        return false;
    }
    let k = depth / step;
    (k - k.round()).abs() * step < 0.05
}

/// Assert every baseline of every page lies on the shared ladder.
fn assert_all_on_ladder(pages: &[Vec<f32>], what: &str) {
    assert!(!pages.is_empty(), "{what}: no pages emitted");
    for (i, page) in pages.iter().enumerate() {
        assert!(!page.is_empty(), "{what}: page {i} carries no text");
        for &y in page {
            assert!(
                on_ladder(y),
                "{what}: page {i} has a baseline at PDF y={y}, \
                 {}pt below the shared ladder top — not a whole number \
                 of {STEP_PT}pt steps. That page is out of register with \
                 its facing neighbour.",
                LADDER_TOP_PDF_Y - y
            );
        }
    }
}

/// **The headline assertion.** Two facing pages, held up to the light:
/// their baselines coincide.
///
/// Asserted on the common prefix, so a short final page (or a page that
/// simply carries fewer lines) does not weaken it — every line the two
/// pages share must sit at the *same* PDF y.
fn assert_pages_coincide(a: &[f32], b: &[f32], what: &str) {
    let n = a.len().min(b.len());
    assert!(
        n >= 3,
        "{what}: need at least three shared lines to be a meaningful \
         register test; got {} and {}",
        a.len(),
        b.len()
    );
    for i in 0..n {
        assert!(
            (a[i] - b[i]).abs() < 0.05,
            "{what}: line {i} sits at y={} on one page and y={} on the \
             facing page — a {}pt misregister",
            a[i],
            b[i],
            (a[i] - b[i]).abs()
        );
    }
}

/// `n` paragraphs of [`BODY`].
fn prose(n: usize) -> String {
    (0..n)
        .map(|_| format!("<p>{BODY}</p>"))
        .collect::<Vec<_>>()
        .join("")
}

// ---------------------------------------------------------------------
// 1. The headline acceptance.
// ---------------------------------------------------------------------

/// **Hold the spread up to the light.** A multi-page facing-page
/// document with mirrored inner/outer margins: page *n* and page *n+1*
/// carry baselines at *identical* PDF y values, measured from the
/// emitted file.
#[test]
fn issue_314_facing_pages_baselines_coincide() {
    let pdf = render(&prose(16), BOOK_CSS);
    let pages = pages_of_baselines(&pdf);
    assert!(
        pages.len() >= 3,
        "fixture must run to at least three pages (two spreads), got {}",
        pages.len()
    );
    assert_all_on_ladder(&pages, "facing-page prose");
    for i in 0..pages.len() - 1 {
        assert_pages_coincide(&pages[i], &pages[i + 1], &format!("spread {i}/{}", i + 1));
    }
}

/// The same document on a **real book trim** whose content height is
/// *not* a whole number of steps — 200 × 130 mm with a 20 mm head, so
/// 158 mm ≈ 447.87 pt = 37.32 steps. If the register leaned on the page
/// height being grid-sized it would fall apart here; it does not,
/// because the ladder is anchored per page rather than run continuously
/// down the content strip.
#[test]
fn issue_314_real_book_trim_registers_across_the_spread() {
    let css = "@page { size: 130mm 200mm; margin: 20mm 16mm 22mm 22mm; } \
               @page :left { margin-left: 16mm; margin-right: 22mm; } \
               @page :right { margin-left: 22mm; margin-right: 16mm; } \
               body { margin: 0; font-size: 10pt; line-height: 12pt; \
               line-height-step: 12pt; } p { margin: 0 0 12pt 0; }";
    let long = format!("{BODY} {BODY} {BODY}");
    let html = (0..8)
        .map(|_| format!("<p>{long}</p>"))
        .collect::<Vec<_>>()
        .join("");
    let pdf = render(&html, css);
    let pages = pages_of_baselines(&pdf);
    assert!(pages.len() >= 2, "fixture must span a spread");
    let ladder_top = (200.0 - 20.0) * 72.0 / 25.4;
    for (i, page) in pages.iter().enumerate() {
        for &y in page {
            assert!(
                on_ladder_of(y, ladder_top, STEP_PT),
                "real book trim: page {i} baseline at y={y} is off the \
                 shared ladder ({}pt below the head)",
                ladder_top - y
            );
        }
    }
    assert!(
        (pages[0][0] - pages[1][0]).abs() < 0.05,
        "the first line of the verso and of the recto must sit at the \
         same height: {} vs {}",
        pages[0][0],
        pages[1][0]
    );
}

// ---------------------------------------------------------------------
// 2. Mirrored inner/outer margins — the common book case.
// ---------------------------------------------------------------------

/// Mirrored **horizontal** margins are the whole reason `@page :left` /
/// `:right` exist, and they must cost the vertical grid nothing.
///
/// The test proves the mirror is actually live (the two pages' text
/// starts at different x) *and* that the baselines are untouched — a
/// version of the register that silently dropped the horizontal shift
/// would pass the y half of this test and fail the x half.
#[test]
fn issue_314_mirrored_horizontal_margins_do_not_disturb_the_grid() {
    let pdf = render(&prose(16), BOOK_CSS);
    let glyph_pages = pages_of_glyphs(&pdf);
    assert!(glyph_pages.len() >= 2, "fixture must span a spread");
    let left_edge = |page: &[(f32, f32)]| page.iter().map(|&(x, _)| x).fold(f32::MAX, f32::min);
    // Page 1 (1-based) is a `:right` page — 20 pt left margin; page 2 is
    // a `:left` page — 40 pt. `at_page.rs` resolves that parity; here we
    // only check the two really do differ.
    let recto = left_edge(&glyph_pages[0]);
    let verso = left_edge(&glyph_pages[1]);
    assert!(
        (recto - 20.0).abs() < 0.5 && (verso - 40.0).abs() < 0.5,
        "the mirrored margins must actually apply: recto text starts at \
         x={recto} (want 20), verso at x={verso} (want 40)"
    );
    // …and the vertical grid is completely unaffected by that.
    let pages = pages_of_baselines(&pdf);
    assert_all_on_ladder(&pages, "mirrored margins");
    assert_pages_coincide(&pages[0], &pages[1], "mirrored margins");
}

// ---------------------------------------------------------------------
// 3. A differing TOP margin — snap, and say so.
// ---------------------------------------------------------------------

/// An `@page :first` with a different top margin — the classic
/// half-title / opening page. 61 pt against a 20 pt base is a 41 pt
/// delta: 3.42 steps.
///
/// Pre-314 the page was translated down by exactly 41 pt and its every
/// baseline landed 5 pt off the ladder every other page sits on. Now it
/// sinks to the next whole step (48 pt) and stays in register, and the
/// author is told so.
#[test]
fn issue_314_first_page_with_a_different_top_margin_stays_in_register() {
    let css = format!("{BOOK_CSS} @page :first {{ margin-top: 61pt; }}");
    let pdf = render(&prose(16), &css);
    let pages = pages_of_baselines(&pdf);
    assert!(pages.len() >= 2, "fixture must span a spread");
    assert_all_on_ladder(&pages, ":first with a different top margin");
    // The sink is real — page 1 does start lower than page 2 — and it is
    // a whole number of steps.
    let sink = pages[1][0] - pages[0][0];
    assert!(
        (sink - 4.0 * STEP_PT).abs() < 0.05,
        "the 41pt requested sink must round UP to 4 steps (48pt); got {sink}pt"
    );
    // Rounding UP, never down: the content stays at or below the top
    // margin the author declared (400 − 61 = 339 pt).
    assert!(
        pages[0][0] <= PAGE_H_PT - 61.0,
        "the first baseline (y={}) must not climb above the declared \
         content-box top (y={})",
        pages[0][0],
        PAGE_H_PT - 61.0
    );
}

/// The snap is never silent: `W0034 BaselineGridPageShift` names the
/// page, the shift that was asked for and the one that was applied.
#[test]
fn issue_314_non_grid_top_margin_is_reported_as_w0034() {
    let css = format!("{BOOK_CSS} @page :first {{ margin-top: 61pt; }}");
    let engine = Engine::builder().build().expect("default builder");
    let out = engine
        .render(&prose(16), &css)
        .expect("render must succeed");
    let hits: Vec<_> = out
        .diagnostics
        .iter()
        .filter(|d| format!("{}", d.code) == "W0034")
        .collect();
    assert_eq!(
        hits.len(),
        1,
        "exactly one W0034 must be reported (one per distinct requested \
         shift, not one per page); got {}: {:?}",
        hits.len(),
        out.diagnostics
            .iter()
            .map(|d| format!("{}", d.code))
            .collect::<Vec<_>>()
    );
    let msg = &hits[0].message;
    for needle in ["41.00", "48.00", "12.00"] {
        assert!(
            msg.contains(needle),
            "W0034 must state the declared shift, the applied shift and \
             the step; {needle} missing from {msg:?}"
        );
    }
}

/// **The escape hatch.** Declare the differing top margin as a whole
/// multiple of the step and the quantiser is an identity: the same
/// layout, and no diagnostic at all.
///
/// 68 pt against a 20 pt base is a 48 pt delta — exactly the 4 steps
/// the previous test's 61 pt was rounded up to, so the two documents
/// must place their text identically while only one of them warns.
#[test]
fn issue_314_grid_sized_top_margin_is_applied_verbatim_and_silent() {
    let engine = Engine::builder().build().expect("default builder");
    let snapped = engine
        .render(
            &prose(16),
            &format!("{BOOK_CSS} @page :first {{ margin-top: 61pt; }}"),
        )
        .expect("render must succeed");
    let exact = engine
        .render(
            &prose(16),
            &format!("{BOOK_CSS} @page :first {{ margin-top: 68pt; }}"),
        )
        .expect("render must succeed");
    assert!(
        exact
            .diagnostics
            .iter()
            .all(|d| format!("{}", d.code) != "W0034"),
        "a grid-sized top margin must not warn; got {:?}",
        exact
            .diagnostics
            .iter()
            .map(|d| format!("{}", d.code))
            .collect::<Vec<_>>()
    );
    let a = pages_of_baselines(&pdf_streams::inflate_streams(&snapped.bytes));
    let b = pages_of_baselines(&pdf_streams::inflate_streams(&exact.bytes));
    assert_eq!(a.len(), b.len(), "both documents must paginate the same");
    assert_pages_coincide(&a[0], &b[0], "snapped 61pt vs declared 68pt");
}

/// A mirrored **top** margin on `:left` / `:right` — the pathological
/// version of the common case, where the two halves of every spread ask
/// to start at different heights. The register makes them differ by a
/// whole number of steps instead of an arbitrary 7 pt, so the pages
/// still share one ladder.
#[test]
fn issue_314_differing_top_margin_on_verso_keeps_the_shared_ladder() {
    let css = format!("{BOOK_CSS} @page :left {{ margin-top: 27pt; }}");
    let pdf = render(&prose(16), &css);
    let pages = pages_of_baselines(&pdf);
    assert!(pages.len() >= 3, "fixture must span two spreads");
    assert_all_on_ladder(&pages, "verso with a different top margin");
    // The verso sank by exactly one step, not by the requested 7 pt.
    let sink = pages[0][0] - pages[1][0];
    assert!(
        (sink - STEP_PT).abs() < 0.05,
        "the 7pt requested sink must round UP to one {STEP_PT}pt step; got {sink}pt"
    );
}

// ---------------------------------------------------------------------
// 4. Chapter openers, images and tables.
// ---------------------------------------------------------------------

/// **A chapter opener with a sunk head.** A chapter that starts part-way
/// down a fresh page is the normal book case, and it is the one that
/// proves the origin is genuinely *shared* rather than accidentally
/// aligned: the sink pushes the opening page's text off any phase it
/// might have inherited from its predecessor, so if each page derived
/// its own origin from its own first line the opener would land
/// somewhere else entirely.
#[test]
fn issue_314_chapter_opener_with_a_sunk_head_stays_on_the_shared_ladder() {
    // The sink is `padding-top` on the chapter container, not
    // `margin-top` on the head: CSS Fragmentation 3 §5.1 truncates a
    // margin adjoining a forced break, so a margin-sunk head would
    // simply sit at the page top and prove nothing.
    let css = format!(
        "{BOOK_CSS} .chapter {{ padding-top: 96pt; break-before: page; }} \
         h1 {{ margin: 0 0 24pt 0; font-size: 14pt; line-height: 24pt; }}"
    );
    let mut html = String::new();
    for c in 1..=3 {
        html.push_str(&format!(
            "<div class=\"chapter\"><h1>Kapitola {c}</h1>{}</div>",
            prose(5)
        ));
    }
    let pdf = render(&html, &css);
    let pages = pages_of_baselines(&pdf);
    // Each chapter runs onto a second page, so the openers are pages
    // 0 / 2 / 4 and their continuations 1 / 3 / 5.
    assert_eq!(
        pages.len(),
        6,
        "fixture must be three chapters of two pages each; got {} pages",
        pages.len()
    );
    assert_all_on_ladder(&pages, "chapter opener");
    // Every chapter opener is identical to every other, head included,
    // and so is every continuation page — the sunk head lands on the
    // same rungs whichever side of the spread it falls on.
    assert_pages_coincide(&pages[0], &pages[2], "chapter openers 1/2");
    assert_pages_coincide(&pages[2], &pages[4], "chapter openers 2/3");
    assert_pages_coincide(&pages[1], &pages[3], "chapter continuations 1/2");
    // …and the head really is sunk (96 pt of padding ⇒ its baseline is
    // many rungs below the ladder's first).
    assert!(
        pages[0][0] < LADDER_TOP_PDF_Y - 5.0 * STEP_PT,
        "the head must actually be sunk; first baseline at y={}",
        pages[0][0]
    );
    // The opener's neighbour starts at the ladder's own first rung, so
    // the spread is genuinely "sunk head facing full page".
    assert!(
        (pages[1][0] - (LADDER_TOP_PDF_Y - STEP_PT)).abs() < 0.05,
        "the continuation page must start at the ladder's first rung; \
         got y={}",
        pages[1][0]
    );
}

/// A page carrying an **image**: the replaced element emits no glyphs
/// of its own, is a deliberately off-grid 37 pt tall, and the text that
/// follows it must still re-acquire the ladder so the page registers
/// with its neighbour.
///
/// Note the assertion this test *cannot* make: the image opens a gap on
/// its page, so the two pages' *n*-th lines are not the same line and
/// comparing them index by index is meaningless. The register claim for
/// a page with a figure on it is the ladder claim — every line that
/// exists sits on a rung the facing page also has — plus the first
/// lines of the two pages coinciding.
#[test]
fn issue_314_page_with_an_image_stays_in_register() {
    let css = format!("{BOOK_CSS} img {{ display: block; width: 60pt; height: 37pt; }}");
    let html = format!(
        "{}<img src=\"{PIXEL_PNG}\" alt=\"obrázek\">{}",
        prose(3),
        prose(12)
    );
    let pdf = render(&html, &css);
    let pages = pages_of_baselines(&pdf);
    assert!(pages.len() >= 2, "fixture must span a spread");
    assert_all_on_ladder(&pages, "page with an image");
    assert!(
        (pages[0][0] - pages[1][0]).abs() < 0.05,
        "the first line of the image page and of its facing page must \
         coincide: {} vs {}",
        pages[0][0],
        pages[1][0]
    );
    // The off-grid image really is in the flow on the first page — the
    // gap it opens is bigger than one line advance.
    let biggest_gap = pages[0]
        .windows(2)
        .map(|w| w[0] - w[1])
        .fold(0.0_f32, f32::max);
    assert!(
        biggest_gap > STEP_PT,
        "the fixture must actually place the 37pt image in the first \
         page's flow; largest inter-baseline gap is only {biggest_gap}pt"
    );
}

/// A page carrying a **table**. Issue 313 deliberately does not snap
/// table-internal text (Issue 317 owns that surface), so the two cell
/// rows here sit off the ladder — and that is exactly what must not
/// spread: the body text *after* the table re-acquires the grid, and the
/// page as a whole still registers with its neighbour.
///
/// Table cell text is told apart from body text by its x: `td` carries
/// a 6 pt left padding, body text starts flush at the content edge.
#[test]
fn issue_314_off_grid_table_does_not_break_the_spread() {
    let css = format!(
        "{BOOK_CSS} table {{ border-collapse: collapse; }} \
         td {{ padding: 3pt 3pt 3pt 6pt; }}"
    );
    let html = format!(
        "{}<table><tr><td>Alfa</td><td>Beta</td></tr>\
         <tr><td>Gama</td><td>Delta</td></tr></table>{}",
        prose(3),
        prose(12)
    );
    let pdf = render(&html, &css);
    let glyph_pages = pages_of_glyphs(&pdf);
    assert!(glyph_pages.len() >= 2, "fixture must span a spread");

    let mut saw_table_page = false;
    for (i, page) in glyph_pages.iter().enumerate() {
        let content_left = page.iter().map(|&(x, _)| x).fold(f32::MAX, f32::min);
        let body: Vec<(f32, f32)> = page
            .iter()
            .copied()
            .filter(|&(x, _)| (x - content_left).abs() < 0.5)
            .collect();
        let table_rows: Vec<f32> = baselines(page)
            .into_iter()
            .filter(|y| !on_ladder(*y))
            .collect();
        if !table_rows.is_empty() {
            saw_table_page = true;
            assert_eq!(
                table_rows.len(),
                2,
                "only the table's own two rows may sit off the grid; \
                 page {i} has {} off-grid baselines: {table_rows:?}",
                table_rows.len()
            );
        }
        for &y in &baselines(&body) {
            assert!(
                on_ladder(y),
                "page {i}: body baseline at y={y} is off the shared \
                 ladder — an off-grid table must not desynchronise the \
                 text that follows it"
            );
        }
    }
    assert!(
        saw_table_page,
        "the fixture must actually place the table (whose rows are the \
         off-grid baselines this test is about)"
    );

    // The first line of every page still coincides across the spread.
    let pages = pages_of_baselines(&pdf);
    for i in 0..pages.len() - 1 {
        assert!(
            (pages[i][0] - pages[i + 1][0]).abs() < 0.05,
            "spread {i}/{}: first lines at {} and {} do not coincide",
            i + 1,
            pages[i][0],
            pages[i + 1][0]
        );
    }
}

// ---------------------------------------------------------------------
// 5. The no-op, and the documented limitation.
// ---------------------------------------------------------------------

/// **Without `line-height-step` there is no grid and therefore no
/// register.** The same document minus the step honours the `:first`
/// top margin verbatim — a 41 pt translation, not a 48 pt one — which
/// is the pre-314 behaviour every existing golden and every
/// `wasm_parity` fixture depends on.
#[test]
fn issue_314_without_a_step_the_register_is_inert() {
    let css = "@page { size: 200pt 400pt; margin: 20pt; } \
               @page :first { margin-top: 61pt; } \
               body { margin: 0; font-size: 10pt; line-height: 12pt; } \
               p { margin: 0 0 12pt 0; }";
    let engine = Engine::builder().build().expect("default builder");
    let out = engine.render(&prose(16), css).expect("render must succeed");
    assert!(
        out.diagnostics
            .iter()
            .all(|d| format!("{}", d.code) != "W0034"),
        "a document without a baseline grid must never raise W0034"
    );
    let pages = pages_of_baselines(&pdf_streams::inflate_streams(&out.bytes));
    assert!(pages.len() >= 2, "fixture must span a spread");
    let sink = pages[1][0] - pages[0][0];
    assert!(
        (sink - 41.0).abs() < 0.05,
        "without a grid the declared 41pt margin delta must be applied \
         verbatim (no quantisation); got {sink}pt"
    );
}

/// **The documented limitation.** The register is to the declared
/// *step*, which is all CSS gives the engine to work with. With a 13 pt
/// leading on a 12 pt step every line occupies two cells, so a page
/// sunk by an odd number of steps lands on the shared ladder but on the
/// *other* rungs — the lines interleave rather than coincide.
///
/// Pinned rather than fixed: setting the step to the leading (what a
/// book does, and what every other test here uses) makes the two
/// notions identical, and there is no per-document line advance for the
/// engine to round to.
#[test]
fn issue_314_register_is_to_the_step_not_to_the_line_advance() {
    let css = "@page { size: 200pt 400pt; margin: 20pt; } \
               @page :left { margin-top: 27pt; } \
               body { margin: 0; font-size: 10pt; line-height: 13pt; \
               line-height-step: 12pt; } p { margin: 0 0 12pt 0; }";
    let pdf = render(&prose(16), css);
    let pages = pages_of_baselines(&pdf);
    assert!(pages.len() >= 2, "fixture must span a spread");
    // Still one shared ladder…
    assert_all_on_ladder(&pages, "two-cell leading");
    // …but a 13pt leading advances two cells at a time, and the verso
    // was sunk by one, so the two pages' lines interleave.
    let advance = pages[0][0] - pages[0][1];
    assert!(
        (advance - 2.0 * STEP_PT).abs() < 0.05,
        "the fixture must have a two-cell advance; got {advance}pt"
    );
    assert!(
        (pages[0][0] - pages[1][0] - STEP_PT).abs() < 0.05,
        "the verso must sit exactly one step below the recto: {} vs {}",
        pages[0][0],
        pages[1][0]
    );
}

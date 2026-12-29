//! Issue 313 — `line-height-step` must actually snap line boxes onto a
//! baseline grid.
//!
//! Every assertion here is measured from the **emitted PDF**, not from
//! computed style: the property was fully parsed, computed and inherited
//! before this issue and still moved nothing, so a computed-style test
//! would have passed against the inert implementation.
//!
//! `render` inflates the content streams, so the per-glyph
//! `1 0 0 1 tx ty Tm` operators are plain bytes and a raw line scan
//! recovers each baseline (same technique as the Issue 362 GPOS test and
//! the Issue 330 ActualText test).
//!
//! # The two pinned design decisions
//!
//! * **Leading distribution — half-leading, anchored.** A line box whose
//!   natural block size is not a multiple of the step is grown to the
//!   next multiple; for a line set in the block's own font the extra is
//!   split evenly above and below, so the baseline moves down by exactly
//!   half the growth (the CSS Rhythmic Sizing draft's rule).
//!   `issue_313_half_leading_splits_the_growth_evenly` pins that. Every
//!   other line in the block then puts its baseline at the *same* offset
//!   above its own cell bottom, which is what keeps a mixed-font-size
//!   paragraph on one grid — a bare half-leading split would drift by
//!   the ascent difference.
//!   `issue_313_mixed_font_sizes_stay_on_the_grid` pins that.
//! * **Grid origin — the page's content-box top.** Not the first
//!   baseline: grid lines sit at `content_top + k · step` on *every*
//!   page, so successive pages agree.
//!   `issue_313_grid_origin_is_the_page_content_top_on_every_page` pins
//!   it.

use otisk::Engine;

#[path = "support/pdf_streams.rs"]
mod pdf_streams;

/// Page geometry chosen so every number in these tests is exact in f32:
/// a 200 × 400 pt page with a 20 pt uniform margin gives a 360 pt
/// content height, an exact 30 × the 12 pt step used throughout. The
/// grid therefore lines up across page boundaries too.
const PAGE_CSS: &str = "@page { size: 200pt 400pt; margin: 20pt; }";

/// The baseline-grid step used by every fixture here.
const STEP_PT: f32 = 12.0;

/// Page height in pt (see [`PAGE_CSS`]).
const PAGE_H_PT: f32 = 400.0;

/// Uniform page margin in pt (see [`PAGE_CSS`]).
const MARGIN_PT: f32 = 20.0;

/// The grid origin in PDF user space: the content-box top of a page.
/// PDF y grows upward, so it is `page_height − margin_top`.
const CONTENT_TOP_PDF_Y: f32 = PAGE_H_PT - MARGIN_PT;

fn render(html: &str, css: &str) -> Vec<u8> {
    let engine = Engine::builder().build().expect("default builder");
    pdf_streams::inflate_streams(&engine.render(html, css).expect("render must succeed").bytes)
}

/// Every glyph text matrix `1 0 0 1 <tx> <ty> Tm` in stream order.
///
/// Filters on the translation-only prefix the glyph emitter writes, so
/// binary sections (embedded font programs) cannot produce false
/// positives.
fn glyph_text_matrices(pdf: &[u8]) -> Vec<(f32, f32)> {
    let mut out = Vec::new();
    for line in pdf.split(|b| *b == b'\n') {
        let Ok(s) = std::str::from_utf8(line) else {
            continue;
        };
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
        out.push((tx, ty));
    }
    out
}

/// The distinct baseline y values in the emitted stream, ascending.
///
/// Glyphs on one line share a `ty` exactly (the shared-baseline rule of
/// CSS 2.1 §10.8.1 bakes `max_ascent − own_ascent` into each glyph's
/// vertical offset, so mixed-size runs still land on one `ty`), so a
/// tolerance of a tenth of a point is enough to fold a line together
/// without ever merging two adjacent 12 pt-apart baselines.
fn distinct_baselines(pdf: &[u8]) -> Vec<f32> {
    let mut ys: Vec<f32> = glyph_text_matrices(pdf).iter().map(|&(_, y)| y).collect();
    ys.sort_by(|a, b| a.partial_cmp(b).expect("finite baseline"));
    ys.dedup_by(|a, b| (*a - *b).abs() < 0.1);
    ys
}

/// Distance of a PDF-space baseline **below the content-box top of the
/// page it sits on**, in points.
///
/// The document is single-page in most fixtures; the multi-page fixture
/// slices its own pages before calling this.
fn depth_below_content_top(baseline_pdf_y: f32) -> f32 {
    CONTENT_TOP_PDF_Y - baseline_pdf_y
}

/// Assert every baseline sits an integer number of steps below the grid
/// origin.
fn assert_on_grid(ys: &[f32], step: f32, what: &str) {
    assert!(!ys.is_empty(), "{what}: no baselines emitted at all");
    for &y in ys {
        let depth = depth_below_content_top(y);
        let k = depth / step;
        assert!(
            (k - k.round()).abs() * step < 0.05,
            "{what}: baseline at PDF y={y} sits {depth}pt below the page \
             content top — {k}× the {step}pt step, not an integer multiple"
        );
        assert!(
            depth > 0.0,
            "{what}: baseline at PDF y={y} is above the content-box top"
        );
    }
}

/// A body of Czech running text long enough to wrap several times in a
/// 160 pt measure.
const BODY: &str = "Příliš žluťoučký kůň úpěl ďábelské ódy a v každé sloce \
                    znovu opakoval tu samou větu o zlatém dešti nad Prahou.";

// ---------------------------------------------------------------------
// 1. The core acceptance: baselines on the grid, measured from the PDF.
// ---------------------------------------------------------------------

/// With `line-height-step: 12pt` every baseline of a single-column page
/// sits at `content_top + k · 12pt`.
///
/// Pre-Issue-313 the property was inert, so this document rendered
/// byte-identically to one without it and the baselines sat wherever
/// the 12 pt-font `normal` line-height put them (a non-integer number of
/// steps below the content top).
#[test]
fn issue_313_every_baseline_lands_on_the_grid() {
    let css = format!(
        "{PAGE_CSS} body {{ margin: 0; font-size: 10pt; line-height: 13pt; \
         line-height-step: {STEP_PT}pt; }} p {{ margin: 0; }}"
    );
    let pdf = render(&format!("<p>{BODY}</p>"), &css);
    let ys = distinct_baselines(&pdf);
    assert!(
        ys.len() >= 3,
        "fixture must wrap to at least three lines, got {}",
        ys.len()
    );
    assert_on_grid(&ys, STEP_PT, "single column");
}

/// The rhythm is *exactly* one step per line for a 13 pt line-height
/// quantized onto a 12 pt grid… no: 13 pt rounds UP to 24 pt, two steps.
/// This pins the round-**up** direction (a `floor` would give 12 pt and
/// overlap the text) and the uniform spacing that follows from it.
#[test]
fn issue_313_line_advance_is_an_integer_number_of_steps() {
    let css = format!(
        "{PAGE_CSS} body {{ margin: 0; font-size: 10pt; line-height: 13pt; \
         line-height-step: {STEP_PT}pt; }} p {{ margin: 0; }}"
    );
    let pdf = render(&format!("<p>{BODY}</p>"), &css);
    let ys = distinct_baselines(&pdf);
    for pair in ys.windows(2) {
        let advance = pair[1] - pair[0];
        assert!(
            (advance - 2.0 * STEP_PT).abs() < 0.05,
            "a 13pt line-height on a 12pt grid must round UP to 2 steps \
             (24pt); got a {advance}pt advance"
        );
    }
}

/// Control: the same document with a line-height that already IS a
/// multiple of the step keeps a one-step rhythm — the quantizer must not
/// push an exact multiple a whole step further.
#[test]
fn issue_313_exact_multiple_line_height_is_not_inflated() {
    let css = format!(
        "{PAGE_CSS} body {{ margin: 0; font-size: 10pt; line-height: {STEP_PT}pt; \
         line-height-step: {STEP_PT}pt; }} p {{ margin: 0; }}"
    );
    let pdf = render(&format!("<p>{BODY}</p>"), &css);
    let ys = distinct_baselines(&pdf);
    assert!(ys.len() >= 3, "fixture must wrap, got {} lines", ys.len());
    for pair in ys.windows(2) {
        let advance = pair[1] - pair[0];
        assert!(
            (advance - STEP_PT).abs() < 0.05,
            "an exact-multiple line-height must stay one step; got {advance}pt"
        );
    }
    assert_on_grid(&ys, STEP_PT, "exact-multiple line-height");
}

// ---------------------------------------------------------------------
// 2. Mixed font sizes.
// ---------------------------------------------------------------------

/// A `<small>` (UA `font-size: 0.83em`) and a larger inline span inside
/// the same paragraph: some lines are naturally shorter than the step
/// and some naturally taller, so the quantizer must round each to its
/// own multiple while every baseline still lands on the shared grid.
#[test]
fn issue_313_mixed_font_sizes_stay_on_the_grid() {
    let css = format!(
        "{PAGE_CSS} body {{ margin: 0; font-size: 10pt; \
         line-height-step: {STEP_PT}pt; }} p {{ margin: 0; }} \
         .big {{ font-size: 19pt; }}"
    );
    let html = format!(
        "<p>{BODY} <small>a menší poznámka pod čarou zde</small> \
         <span class=\"big\">VELKÉ PÍSMO</span> {BODY}</p>"
    );
    let pdf = render(&html, &css);
    let ys = distinct_baselines(&pdf);
    assert!(
        ys.len() >= 4,
        "mixed-size fixture must wrap to several lines, got {}",
        ys.len()
    );
    assert_on_grid(&ys, STEP_PT, "mixed font sizes");
    // The tall run must genuinely have forced a taller line box
    // somewhere — otherwise the fixture would not be exercising the
    // per-line (rather than per-paragraph) quantum at all.
    let advances: Vec<f32> = ys.windows(2).map(|w| w[1] - w[0]).collect();
    assert!(
        advances.iter().any(|a| *a > 1.5 * STEP_PT),
        "the 19pt run must push at least one line to ≥2 steps; advances={advances:?}"
    );
}

// ---------------------------------------------------------------------
// 3. Two columns.
// ---------------------------------------------------------------------

/// Two adjacent columns show baselines at identical heights.
///
/// Inside a multi-column container the balanced column height is derived
/// from the line heights, so once every line box is an integer number of
/// steps the column band is too — both columns therefore start their
/// runs at the same offset from the container's content top and the two
/// column's baseline *sets* coincide.
#[test]
fn issue_313_two_columns_share_baselines() {
    let css = format!(
        "{PAGE_CSS} body {{ margin: 0; font-size: 9pt; line-height: 11pt; \
         line-height-step: {STEP_PT}pt; }} \
         .cols {{ column-count: 2; column-gap: 12pt; }} p {{ margin: 0; }}"
    );
    let html = format!("<div class=\"cols\"><p>{BODY} {BODY} {BODY}</p></div>");
    let pdf = render(&html, &css);
    let tms = glyph_text_matrices(&pdf);
    assert!(!tms.is_empty(), "two-column fixture emitted no glyphs");

    // Split on the column gutter: the page content box is 160pt wide,
    // two 74pt columns with a 12pt gap, so column 1 starts at x = 20+86.
    let split_x = MARGIN_PT + 86.0;
    let col_ys = |left: bool| -> Vec<f32> {
        let mut ys: Vec<f32> = tms
            .iter()
            .filter(|&&(x, _)| if left { x < split_x } else { x >= split_x })
            .map(|&(_, y)| y)
            .collect();
        ys.sort_by(|a, b| a.partial_cmp(b).expect("finite"));
        ys.dedup_by(|a, b| (*a - *b).abs() < 0.1);
        ys
    };
    let left = col_ys(true);
    let right = col_ys(false);
    assert!(
        left.len() >= 3 && right.len() >= 3,
        "both columns must carry text: left={} right={}",
        left.len(),
        right.len()
    );
    // Every right-column baseline must coincide with a left-column one.
    for r in &right {
        assert!(
            left.iter().any(|l| (l - r).abs() < 0.05),
            "right-column baseline {r} has no matching left-column baseline; \
             left={left:?} right={right:?}"
        );
    }
    assert_on_grid(&left, STEP_PT, "column 0");
    assert_on_grid(&right, STEP_PT, "column 1");
}

// ---------------------------------------------------------------------
// 4. The grid origin.
// ---------------------------------------------------------------------

/// The grid origin is the **page content-box top**, per page — so page 2
/// re-establishes the same grid instead of inheriting page 1's phase.
///
/// This is the property Issue 314 (facing-page register) builds on: if
/// the origin were the first baseline of the flow, the two pages of a
/// spread would only agree by accident.
#[test]
fn issue_313_grid_origin_is_the_page_content_top_on_every_page() {
    let css = format!(
        "{PAGE_CSS} body {{ margin: 0; font-size: 10pt; line-height: 13pt; \
         line-height-step: {STEP_PT}pt; }} p {{ margin: 0 0 7pt 0; }}"
    );
    // Enough paragraphs to overflow the 360pt content height.
    let html = (0..14)
        .map(|_| format!("<p>{BODY}</p>"))
        .collect::<Vec<_>>()
        .join("");
    let pdf = render(&html, &css);
    let pages = split_pages(&pdf);
    assert!(
        pages.len() >= 2,
        "fixture must run to at least two pages, got {}",
        pages.len()
    );
    for (i, page) in pages.iter().enumerate() {
        let mut ys: Vec<f32> = page.clone();
        ys.sort_by(|a, b| a.partial_cmp(b).expect("finite"));
        ys.dedup_by(|a, b| (*a - *b).abs() < 0.1);
        assert!(!ys.is_empty(), "page {i} carries no text");
        assert_on_grid(&ys, STEP_PT, &format!("page {i}"));
    }
}

/// **The real-book case.** A page whose content height is NOT an exact
/// multiple of the step — 158 mm of a 200 mm Czech novel trim on a 12 pt
/// grid — must still put every page's baselines on that page's own grid.
///
/// This is the regression guard for the implicit page crossing: a
/// paragraph taller than the space left on its page is neither bounced
/// nor split by any pagination pass, its lines just `locate` one by one,
/// and without the re-phase the whole of page *n+1* inherits page *n*'s
/// phase (off by `content_height mod step`). The tidy 360 pt fixtures
/// above cannot catch that, because 360 pt IS 30 steps.
#[test]
fn issue_313_page_height_that_is_not_a_whole_number_of_steps() {
    // 200 mm × 130 mm trim, 20 mm top / 22 mm bottom → 158 mm ≈ 447.87 pt
    // of content height = 37.32 steps.
    let css = "@page { size: 130mm 200mm; margin: 20mm 16mm 22mm 22mm; } \
               body { margin: 0; font-size: 10pt; line-height: 13pt; \
               line-height-step: 12pt; } p { margin: 0; }";
    let body = format!("{BODY} {BODY} {BODY} {BODY} {BODY} {BODY}");
    let html = (0..4)
        .map(|_| format!("<p>{body}</p>"))
        .collect::<Vec<_>>()
        .join("");
    let pdf = render(&html, css);
    let pages = split_pages(&pdf);
    assert!(
        pages.len() >= 3,
        "fixture must span at least three pages, got {}",
        pages.len()
    );
    let content_top = 200.0 * 72.0 / 25.4 - 20.0 * 72.0 / 25.4;
    for (i, page) in pages.iter().enumerate() {
        let mut ys = page.clone();
        ys.sort_by(|a, b| a.partial_cmp(b).expect("finite"));
        ys.dedup_by(|a, b| (*a - *b).abs() < 0.1);
        assert!(!ys.is_empty(), "page {i} carries no text");
        for y in &ys {
            let depth = content_top - y;
            let k = depth / STEP_PT;
            assert!(
                (k - k.round()).abs() * STEP_PT < 0.06,
                "page {i}: baseline at PDF y={y} sits {depth}pt below the page \
                 content top — {k}× the 12pt step. The page content height \
                 (447.87pt) is not a whole number of steps, so a paragraph \
                 spilling onto this page must be re-phased onto ITS grid."
            );
        }
    }
}

/// Baselines grouped per page, in page order.
///
/// Each page's content stream is emitted as its own object, so
/// splitting the raw file on the `/Contents`-stream boundary marker
/// `endstream` and scanning each chunk keeps pages apart. Simpler and
/// robust enough here: pages are separated by the `BT` runs inside
/// distinct `stream` … `endstream` blocks.
fn split_pages(pdf: &[u8]) -> Vec<Vec<f32>> {
    let mut pages: Vec<Vec<f32>> = Vec::new();
    let mut current: Vec<f32> = Vec::new();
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
        if tokens.len() == 7
            && tokens[6] == "Tm"
            && tokens[0] == "1"
            && tokens[1] == "0"
            && tokens[2] == "0"
            && tokens[3] == "1"
        {
            if let Ok(ty) = tokens[5].parse::<f32>() {
                current.push(ty);
                seen_text = true;
            }
        }
    }
    if seen_text {
        pages.push(current);
    }
    pages
}

// ---------------------------------------------------------------------
// 5. Leading distribution.
// ---------------------------------------------------------------------

/// **Half-leading**: the space a line box gains when it is rounded up to
/// the next step is split evenly above and below, so the baseline drops
/// by exactly half the growth relative to an unsnapped line.
///
/// Measured on the FIRST line of a paragraph that starts flush at the
/// page content top: a 10 pt/13 pt line grown to 24 pt gains 11 pt, so
/// its baseline sits 5.5 pt lower inside its line box than the unsnapped
/// one. The phase snap then moves the whole block down to the nearest
/// grid line, which is why this test compares the *within-line* offset:
/// it takes the unsnapped baseline depth, adds the half-leading, and
/// checks the snapped depth is that value rounded up to the grid.
#[test]
fn issue_313_half_leading_splits_the_growth_evenly() {
    let base = format!(
        "{PAGE_CSS} body {{ margin: 0; font-size: 10pt; line-height: 13pt; }} \
         p {{ margin: 0; }}"
    );
    let unsnapped = render(&format!("<p>{BODY}</p>"), &base);
    let snapped = render(
        &format!("<p>{BODY}</p>"),
        &format!("{base} body {{ line-height-step: {STEP_PT}pt; }}"),
    );
    let u = distinct_baselines(&unsnapped);
    let s = distinct_baselines(&snapped);
    let u_depth = depth_below_content_top(u[u.len() - 1]);
    let s_depth = depth_below_content_top(s[s.len() - 1]);

    // The used line box grows 13pt → 24pt; half-leading puts 5.5pt of
    // that above the baseline.
    let half_leading = (2.0 * STEP_PT - 13.0) / 2.0;
    let want = u_depth + half_leading;
    let want_on_grid = (want / STEP_PT).ceil() * STEP_PT;
    assert!(
        (s_depth - want_on_grid).abs() < 0.05,
        "half-leading rule: the unsnapped first baseline sits {u_depth}pt below \
         the content top; +{half_leading}pt of half-leading = {want}pt, which \
         snaps to {want_on_grid}pt. Got {s_depth}pt. (An 'all leading above' \
         rule would give {}pt.)",
        u_depth + 2.0 * half_leading
    );
}

// ---------------------------------------------------------------------
// 6. The no-op gate.
// ---------------------------------------------------------------------

/// `line-height-step: 0` is the initial value and must be a **strict**
/// no-op: the emitted bytes are identical whether the declaration is
/// absent, explicitly `0`, or `0pt`.
///
/// This is the load-bearing invariant of the whole issue — the property
/// was inert before it, so every pre-existing golden and every
/// `wasm_parity` fixture depends on the default changing nothing.
#[test]
fn issue_313_zero_step_is_byte_identical() {
    let html = format!("<p>{BODY}</p><div><img alt=\"\"><table><tr><td>x</td></tr></table></div>");
    let base = format!("{PAGE_CSS} body {{ font-size: 10pt; }}");
    let absent = render(&html, &base);
    let zero = render(&html, &format!("{base} body {{ line-height-step: 0; }}"));
    let zero_pt = render(&html, &format!("{base} body {{ line-height-step: 0pt; }}"));
    assert_eq!(
        absent, zero,
        "`line-height-step: 0` must not move a single byte"
    );
    assert_eq!(
        absent, zero_pt,
        "`line-height-step: 0pt` must not move a single byte"
    );
}

/// A negative step is meaningless and must also be inert rather than
/// producing a division by a negative quantum.
#[test]
fn issue_313_negative_step_is_inert() {
    let html = format!("<p>{BODY}</p>");
    let base = format!("{PAGE_CSS} body {{ font-size: 10pt; }}");
    let absent = render(&html, &base);
    let negative = render(
        &html,
        &format!("{base} body {{ line-height-step: -12pt; }}"),
    );
    assert_eq!(absent, negative, "a negative step must be a no-op");
}

// ---------------------------------------------------------------------
// 7. Non-text boxes (task 3 of the issue).
// ---------------------------------------------------------------------

/// A block whose height is NOT a multiple of the step (here a padded,
/// bordered box) is deliberately left where box layout put it — Issue
/// 317 owns heading/figure snapping. What must hold is that it cannot
/// *desynchronise* the text after it: the phase snap runs per block, so
/// the following paragraph re-acquires the grid.
#[test]
fn issue_313_off_grid_block_does_not_desynchronise_following_text() {
    let css = format!(
        "{PAGE_CSS} body {{ margin: 0; font-size: 10pt; line-height: {STEP_PT}pt; \
         line-height-step: {STEP_PT}pt; }} p {{ margin: 0; }} \
         .rule {{ height: 7.3pt; border-top: 1.7pt solid #000; padding: 2.1pt 0; \
         margin: 3.9pt 0; }}"
    );
    let html = format!("<p>{BODY}</p><div class=\"rule\"></div><p>{BODY}</p>");
    let pdf = render(&html, &css);
    let ys = distinct_baselines(&pdf);
    assert!(
        ys.len() >= 4,
        "fixture must carry text on both sides of the rule, got {}",
        ys.len()
    );
    assert_on_grid(&ys, STEP_PT, "text around an off-grid block");
}

//! CSS Inline 3 §5 `text-box-trim` / `text-box-edge` / `text-box`.
//!
//! Trimming a block's first line to the cap height and its last line to
//! the alphabetic baseline puts the box's top on the top of the capitals
//! and its bottom on the baseline, so a heading can be aligned by its ink
//! instead of by its half-leading. The tests read the layout report, hold
//! the PDF's glyph baselines to it, and (with the raster preview) the
//! painted ink to both.
//!
//! The bundled face is Noto Sans: unitsPerEm 1000, OS/2 `sCapHeight` 714.

use otisk::{Engine, LayoutQuery, LayoutReport};

const CAP: f32 = 0.714;

fn engine() -> Engine {
    Engine::builder().build().expect("engine")
}

fn report(html: &str, css: &str, ids: &[&str]) -> LayoutReport {
    engine()
        .layout_report(html, css, &LayoutQuery::ids(ids.iter().copied()))
        .expect("layout report")
}

/// `(top, height, baselines)` of element `id`, in points, page 0.
fn geometry(html: &str, css: &str, id: &str) -> (f32, f32, Vec<f32>) {
    let r = report(html, css, &[id]);
    let e = r.element(id).expect("requested");
    let b = e.fragments[0].border_box;
    (b.y, b.height, e.lines.iter().map(|l| l.baseline).collect())
}

fn near(a: f32, b: f32, tol: f32) -> bool {
    (a - b).abs() <= tol
}

const PAGE: &str = "@page{size:300pt 400pt;margin:0}body{margin:0}";

fn css(rule: &str) -> String {
    format!(
        "{PAGE}#t{{position:absolute;left:10pt;top:40pt;width:280pt;font-size:50pt;line-height:2;{rule}}}"
    )
}

const ONE_LINE: &str = r#"<div id="t">HHH</div>"#;
const TWO_LINES: &str = r#"<div id="t">HHH<br>HHH</div>"#;

#[test]
fn untrimmed_box_is_the_line_box() {
    let (top, h, base) = geometry(ONE_LINE, &css(""), "t");
    assert!(near(top, 40.0, 0.01) && near(h, 100.0, 0.01), "{top} {h}");
    assert_eq!(base.len(), 1);
}

#[test]
fn trim_both_cap_alphabetic_spans_cap_height_to_baseline() {
    let (top, h, base) = geometry(ONE_LINE, &css("text-box:trim-both cap alphabetic"), "t");
    assert!(
        near(top, 40.0, 0.01),
        "box stays where it was placed: {top}"
    );
    assert!(near(h, 50.0 * CAP, 0.05), "height is the cap height: {h}");
    assert!(
        near(base[0], top + h, 0.05),
        "baseline is the bottom: {base:?}"
    );
}

#[test]
fn longhands_match_the_shorthand() {
    let short = geometry(ONE_LINE, &css("text-box:trim-both cap alphabetic"), "t");
    let long = geometry(
        ONE_LINE,
        &css("text-box-trim:trim-both;text-box-edge:cap alphabetic"),
        "t",
    );
    assert!(near(short.1, long.1, 0.001) && near(short.2[0], long.2[0], 0.001));
}

/// Trimming the start shifts every line up by the same amount and only
/// shortens the box by it; the line pitch is untouched.
#[test]
fn trim_start_moves_all_lines_and_keeps_the_pitch() {
    let (_, h0, b0) = geometry(TWO_LINES, &css(""), "t");
    let (top, h, b) = geometry(
        TWO_LINES,
        &css("text-box-trim:trim-start;text-box-edge:cap"),
        "t",
    );
    assert_eq!(b.len(), 2);
    let over_trim = b0[0] - b[0];
    assert!(
        near(b[0] - top, 50.0 * CAP, 0.05),
        "first baseline at cap height: {b:?}"
    );
    assert!(near(b[1] - b[0], 100.0, 0.01), "pitch kept: {b:?}");
    assert!(
        near(h, h0 - over_trim, 0.01),
        "only the start is trimmed: {h} vs {h0}"
    );
}

/// The end trim with the default `text` edge stops at the descent.
#[test]
fn trim_end_text_keeps_the_descent() {
    let (_, h0, _) = geometry(ONE_LINE, &css(""), "t");
    let (_, h_text, b) = geometry(ONE_LINE, &css("text-box-trim:trim-end"), "t");
    let (top, h_alpha, _) = geometry(
        ONE_LINE,
        &css("text-box-trim:trim-end;text-box-edge:text alphabetic"),
        "t",
    );
    assert!(
        h_text < h0 && h_alpha < h_text,
        "{h0} > {h_text} > {h_alpha}"
    );
    assert!(
        near(b[0], top + h_alpha, 0.05),
        "alphabetic ends on the baseline"
    );
}

/// The PDF sets the glyphs on the baselines the report gives.
#[test]
fn pdf_baselines_follow_the_trim() {
    let style = css("text-box:trim-both cap alphabetic");
    let (_, _, base) = geometry(TWO_LINES, &style, "t");
    let pdf = engine().render(TWO_LINES, &style).expect("pdf").bytes;
    let ys = pdf_glyph_baselines(&pdf);
    // PDF space is y-up on a 400 pt page.
    let mut from_pdf: Vec<f32> = ys.iter().map(|y| 400.0 - y).collect();
    from_pdf.sort_by(f32::total_cmp);
    from_pdf.dedup_by(|a, b| (*a - *b).abs() < 0.05);
    assert_eq!(from_pdf.len(), base.len(), "{from_pdf:?} vs {base:?}");
    for (p, r) in from_pdf.iter().zip(&base) {
        assert!(near(*p, *r, 0.05), "pdf {p} report {r}");
    }
}

/// A block ancestor's trim reaches its first and last formatted lines
/// through block children, and padding in between stops it.
#[test]
fn trim_reaches_nested_first_and_last_lines() {
    let html =
        r#"<div id="t"><p id="a" style="margin:0">HHH</p><p id="b" style="margin:0">HHH</p></div>"#;
    let style = css("text-box:trim-both cap alphabetic");
    let r = report(html, &style, &["t", "a", "b"]);
    let t = r.element("t").unwrap().fragments[0].border_box;
    let a = r.element("a").unwrap();
    let b = r.element("b").unwrap();
    assert!(
        near(a.lines[0].baseline - t.y, 50.0 * CAP, 0.05),
        "first line trimmed"
    );
    assert!(
        near(b.lines[0].baseline, t.y + t.height, 0.05),
        "last line trimmed"
    );

    // The trimming block's own padding is outside its content edge: it
    // does not intervene, the first line is still trimmed.
    let padded = css("text-box:trim-both cap alphabetic;padding-top:1pt");
    let r = report(html, &padded, &["t", "a"]);
    let t = r.element("t").unwrap().fragments[0].border_box;
    let a = r.element("a").unwrap();
    assert!(
        near(a.lines[0].baseline - t.y - 1.0, 50.0 * CAP, 0.05),
        "own padding does not stop the trim"
    );

    // Padding on the child between the trimming block and the line does.
    let html = r#"<div id="t"><p id="a" style="margin:0;padding-top:1pt">HHH</p></div>"#;
    let r = report(html, &style, &["t", "a"]);
    let t = r.element("t").unwrap().fragments[0].border_box;
    let a = r.element("a").unwrap();
    let untrimmed = geometry(r#"<div id="t">HHH</div>"#, &css(""), "t").2[0] - 40.0;
    assert!(
        near(a.lines[0].baseline - t.y - 1.0, untrimmed, 0.05),
        "intervening padding stops the start trim"
    );
}

/// An inline-block is its own formatting context: the container's trim
/// trims the container's line, not the inline-block's lines, so the
/// inline-block keeps its full 100 pt line box (its background paints
/// 100 rows at 1 px per pt). Its own value still trims its own lines.
#[cfg(feature = "raster-preview")]
#[test]
fn trim_does_not_enter_an_inline_block() {
    let blue_rows = |html: &str, rule: &str| {
        let page = engine()
            .render_page_rgba_bounded_with_failure_diagnostics(html, &css(rule), 0, 1.0, u64::MAX)
            .expect("raster")
            .page;
        (0..page.height_px)
            .filter(|&y| {
                let i = ((y * page.width_px + 12) * 4) as usize;
                page.rgba[i] < 60 && page.rgba[i + 1] < 60 && page.rgba[i + 2] > 200
            })
            .count() as f32
    };
    let plain =
        r#"<div id="t"><span style="display:inline-block;background:#00f">HHH</span></div>"#;
    let rows = blue_rows(plain, "text-box:trim-both cap alphabetic");
    assert!(
        near(rows, 100.0, 1.5),
        "inline-block untrimmed: {rows} rows"
    );
    let own = r#"<div id="t"><span style="display:inline-block;background:#00f;text-box:trim-both cap alphabetic">HHH</span></div>"#;
    let rows = blue_rows(own, "");
    assert!(near(rows, 50.0 * CAP, 1.5), "own trim applies: {rows} rows");
}

/// In normal flow the trimmed height is what the next block follows.
#[test]
fn next_block_follows_the_trimmed_height() {
    let html = r#"<div id="t">HHH</div><div id="n">HHH</div>"#;
    let style =
        format!("{PAGE}div{{font-size:50pt;line-height:2}}#t{{text-box:trim-both cap alphabetic}}");
    let r = report(html, &style, &["t", "n"]);
    let t = r.element("t").unwrap().fragments[0].border_box;
    let n = r.element("n").unwrap().fragments[0].border_box;
    assert!(near(t.height, 50.0 * CAP, 0.05), "{t:?}");
    assert!(
        near(n.y, t.y + t.height, 0.01),
        "next block at {} after {t:?}",
        n.y
    );
}

/// `text-box: normal` and `none` turn trimming off again.
#[test]
fn normal_and_none_do_not_trim() {
    for rule in ["text-box:normal", "text-box:none", "text-box-trim:none"] {
        let (_, h, _) = geometry(ONE_LINE, &css(rule), "t");
        assert!(near(h, 100.0, 0.01), "{rule}: {h}");
    }
}

/// The per-glyph `1 0 0 1 tx ty Tm` baselines of every content stream.
fn pdf_glyph_baselines(pdf: &[u8]) -> Vec<f32> {
    let mut out = Vec::new();
    let mut cursor = 0_usize;
    while cursor < pdf.len() {
        let Some(rel) = pdf[cursor..].windows(7).position(|w| w == b"stream\n") else {
            break;
        };
        let start = cursor + rel + 7;
        let Some(len) = pdf[start..].windows(10).position(|w| w == b"\nendstream") else {
            break;
        };
        if let Ok(d) = miniz_oxide::inflate::decompress_to_vec_zlib(&pdf[start..start + len]) {
            for line in String::from_utf8_lossy(&d).lines() {
                let t: Vec<&str> = line.split_whitespace().collect();
                if t.len() == 7 && t[6] == "Tm" && t[..4] == ["1", "0", "0", "1"] {
                    if let Ok(y) = t[5].parse::<f32>() {
                        out.push(y);
                    }
                }
            }
        }
        cursor = start + len + 10;
    }
    out
}

/// The raster preview paints the capitals from the box top to its
/// bottom: same layout, same trim.
#[cfg(feature = "raster-preview")]
#[test]
fn raster_ink_spans_the_trimmed_box() {
    let style = css("text-box:trim-both cap alphabetic;color:#000");
    let (top, h, _) = geometry(ONE_LINE, &style, "t");
    let page = engine()
        .render_page_rgba_bounded_with_failure_diagnostics(ONE_LINE, &style, 0, 1.0, u64::MAX)
        .expect("raster")
        .page;
    let dark = |y: u32| {
        (0..page.width_px).any(|x| {
            let i = ((y * page.width_px + x) * 4) as usize;
            page.rgba[i] < 128
        })
    };
    let rows: Vec<u32> = (0..page.height_px).filter(|&y| dark(y)).collect();
    let (ink_top, ink_bottom) = (rows[0] as f32, (*rows.last().unwrap() + 1) as f32);
    assert!(
        near(ink_top, top, 1.5),
        "ink top {ink_top} vs box top {top}"
    );
    assert!(
        near(ink_bottom, top + h, 1.5),
        "ink bottom {ink_bottom} vs box bottom {}",
        top + h
    );
}

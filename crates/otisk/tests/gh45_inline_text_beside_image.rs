//! GH issue #45 — inline text beside an `<img>` must not be dropped.
//!
//! The report: `<p>text <img src="…"> more</p>` renders the image and
//! **neither text run**. No diagnostic, no broken box — the copy simply
//! is not there.
//!
//! ## Why it happened
//!
//! Two classifiers disagreed about a bare `Box::Image`.
//! `otisk_box_tree::anon::is_block` called it inline, so the §9.2.1.1
//! anonymous-block fixup left the run un-wrapped;
//! `otisk_layout::taffy_bridge::classify_block_children_with_tables`
//! called it block-shaped (the Issue 42.1 deviation — a replaced element
//! is a fixed-size block leaf), so the parent resolved to
//! `ChildClass::Blocks`, whose arm recurses into block-shaped children
//! only. The image got its taffy leaf; neither text segment got a taffy
//! node nor an inline measure.
//!
//! ## The fix, and what these tests pin
//!
//! `anon::wrap_inline_runs` now wraps a bare in-flow replaced leaf in
//! its own anonymous block, so both classifiers read the parent's child
//! list the same way and every inline run gets a real inline formatting
//! context. Per the still-open Issue 42.1 / 42.9 deviation the image
//! keeps its own line (inline-flow integration for replaced elements is
//! a separate, larger piece of work) — so the correct rendering of the
//! reporter's fixture is three stacked lines: `before`, the image,
//! `after`, in document order.
//!
//! Every assertion below is measured from the **emitted PDF**: the
//! per-glyph `Tm` baselines and the `cm` matrix that places the image
//! XObject. Nothing here hashes a page — a regression fails with
//! numbers.

use otisk::{Engine, InMemoryResolver};

/// 1×1 RGBA PNG (8-bit, non-interlaced) — the same minimal payload
/// `gh31_text_align_replaced.rs` and `issue_270_img_in_td.rs` use. CSS
/// sizes the box; all that matters is that it decodes and reaches the
/// page as an image XObject.
const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0xF8, 0xCF, 0xC0, 0xF0,
    0x1F, 0x00, 0x05, 0x00, 0x01, 0xFF, 0x89, 0x99, 0x3D, 0x1D, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45,
    0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
];

/// A tall page with zero margins so every number below is the box's own
/// geometry, and a 20 pt image so the stack is easy to read.
const CSS: &str = "@page { size: 200pt 300pt; margin: 0 } \
                   body { margin: 0 } p { margin: 0 } \
                   img { width: 20pt; height: 20pt }";

fn engine() -> Engine {
    let mut resolver = InMemoryResolver::new();
    resolver.add("tiny.png", TINY_PNG.to_vec());
    Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .expect("default engine builder must succeed")
}

fn render(html: &str, css: &str) -> Vec<u8> {
    engine()
        .render(html, css)
        .unwrap_or_else(|e| panic!("gh45 fixture must render: {e:?}"))
        .bytes
}

/// Decompress the `/FlateDecode` content streams in `pdf` (skipping
/// image XObjects) and return them concatenated. Mirrors the helper in
/// `gh31_text_align_replaced.rs`.
fn inflated_content_streams(pdf: &[u8]) -> String {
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
        let dict_str = String::from_utf8_lossy(&pdf[dict_start..abs_stream]).into_owned();
        let payload_start = abs_stream + b"stream\n".len();
        let Some(rel_end) = pdf[payload_start..]
            .windows(b"\nendstream".len())
            .position(|w| w == b"\nendstream")
        else {
            break;
        };
        let payload = &pdf[payload_start..payload_start + rel_end];
        if dict_str.contains("/FlateDecode") && !dict_str.contains("/Image") {
            if let Ok(d) = miniz_oxide::inflate::decompress_to_vec_zlib(payload) {
                out.extend_from_slice(&d);
                out.push(b'\n');
            }
        }
        cursor = payload_start + rel_end + b"\nendstream".len();
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Every per-glyph text matrix `1 0 0 1 <tx> <ty> Tm` in stream order.
///
/// The glyph emitter writes a translation-only matrix per glyph, so the
/// prefix filter cannot pick up anything else.
fn glyph_matrices(stream: &str) -> Vec<(f32, f32)> {
    let mut out = Vec::new();
    for line in stream.lines() {
        let t: Vec<&str> = line.split_whitespace().collect();
        if t.len() != 7 || t[6] != "Tm" || t[0] != "1" || t[1] != "0" || t[2] != "0" || t[3] != "1"
        {
            continue;
        }
        let (Ok(tx), Ok(ty)) = (t[4].parse::<f32>(), t[5].parse::<f32>()) else {
            continue;
        };
        out.push((tx, ty));
    }
    out
}

/// One rendered text line: its baseline (PDF y, up-positive) and how
/// many glyphs sit on it. Ordered top-of-page first, i.e. descending y —
/// which is document order for a normal block flow.
#[derive(Debug, Clone, Copy, PartialEq)]
struct TextLine {
    baseline_y: f32,
    glyphs: usize,
}

fn text_lines(pdf: &[u8]) -> Vec<TextLine> {
    let mut ys: Vec<f32> = glyph_matrices(&inflated_content_streams(pdf))
        .iter()
        .map(|&(_, y)| y)
        .collect();
    ys.sort_by(|a, b| b.partial_cmp(a).expect("finite baseline"));
    let mut lines: Vec<TextLine> = Vec::new();
    for y in ys {
        match lines.last_mut() {
            // Glyphs on one line share `ty` exactly; a tenth of a point
            // folds a line together without merging two real lines.
            Some(l) if (l.baseline_y - y).abs() < 0.1 => l.glyphs += 1,
            _ => lines.push(TextLine {
                baseline_y: y,
                glyphs: 1,
            }),
        }
    }
    lines
}

/// The placements of every image XObject on the page, in stream order,
/// as `(x, y_bottom, w, h)` read off the `q <a> 0 0 <d> <e> <f> cm
/// /IM<n> Do Q` group the emitter writes per placement.
fn image_placements(pdf: &[u8]) -> Vec<(f32, f32, f32, f32)> {
    let stream = inflated_content_streams(pdf);
    let mut out = Vec::new();
    let mut cursor = 0usize;
    while let Some(rel) = stream[cursor..].find("/IM") {
        let at = cursor + rel;
        let Some(rel_do) = stream[at..].find(" Do") else {
            break;
        };
        // Guard against `/IMx` appearing inside a resource dictionary
        // rather than as an invocation: only a token-adjacent ` Do`
        // counts.
        if stream[at..at + rel_do].contains('\n') {
            cursor = at + 3;
            continue;
        }
        let Some(cm_at) = stream[..at].rfind(" cm") else {
            break;
        };
        let operands: Vec<&str> = stream[..cm_at].split_whitespace().collect();
        let n = operands.len();
        let num = |i: usize| {
            operands[n - i]
                .parse::<f32>()
                .expect("a cm operand is a number")
        };
        // `a b c d e f cm` — a = width, d = height, e = x, f = y.
        out.push((num(2), num(1), num(6), num(3)));
        cursor = at + rel_do;
    }
    out
}

/// The reporter's exact shape. Both text runs must reach the page, in
/// document order, with the image between them.
#[test]
fn gh45_text_before_and_after_an_image_both_render() {
    let pdf = render(r#"<p>before <img src="tiny.png"> after</p>"#, CSS);

    let lines = text_lines(&pdf);
    assert_eq!(
        lines.len(),
        2,
        "both text runs must render — pre-fix the page carried the image \
         and no glyphs at all: {lines:?}"
    );
    // `before` is 6 glyphs, `after` is 5 (the trailing / leading spaces
    // of the run collapse away at the line edges).
    assert_eq!(lines[0].glyphs, 6, "the leading run is `before`: {lines:?}");
    assert_eq!(lines[1].glyphs, 5, "the trailing run is `after`: {lines:?}");

    let images = image_placements(&pdf);
    assert_eq!(images.len(), 1, "exactly one image placement: {images:?}");
    let (_, img_bottom, img_w, img_h) = images[0];
    assert!(
        (img_w - 20.0).abs() < 0.01 && (img_h - 20.0).abs() < 0.01,
        "the image keeps its CSS 20×20pt box: {images:?}"
    );

    // PDF y grows upward, so document order down the page is descending
    // y. The image sits strictly between the two baselines.
    assert!(
        lines[0].baseline_y > img_bottom + img_h,
        "`before` must sit above the image: baseline {} vs image top {}",
        lines[0].baseline_y,
        img_bottom + img_h
    );
    assert!(
        lines[1].baseline_y < img_bottom,
        "`after` must sit below the image: baseline {} vs image bottom {img_bottom}",
        lines[1].baseline_y
    );
}

/// An image that *opens* the run: only the trailing text exists, and it
/// must land below the image.
#[test]
fn gh45_image_at_the_start_of_a_run() {
    let pdf = render(r#"<p><img src="tiny.png"> after</p>"#, CSS);
    let lines = text_lines(&pdf);
    assert_eq!(lines.len(), 1, "the trailing run must render: {lines:?}");
    assert_eq!(lines[0].glyphs, 5, "`after` is 5 glyphs: {lines:?}");
    let (_, img_bottom, _, _) = image_placements(&pdf)[0];
    assert!(
        lines[0].baseline_y < img_bottom,
        "`after` must sit below the leading image: {lines:?}"
    );
}

/// An image that *closes* the run: only the leading text exists, and it
/// must land above the image.
#[test]
fn gh45_image_at_the_end_of_a_run() {
    let pdf = render(r#"<p>before <img src="tiny.png"></p>"#, CSS);
    let lines = text_lines(&pdf);
    assert_eq!(lines.len(), 1, "the leading run must render: {lines:?}");
    assert_eq!(lines[0].glyphs, 6, "`before` is 6 glyphs: {lines:?}");
    let (_, img_bottom, _, img_h) = image_placements(&pdf)[0];
    assert!(
        lines[0].baseline_y > img_bottom + img_h,
        "`before` must sit above the trailing image: {lines:?}"
    );
}

/// Two images in one run: three text segments, three lines of copy, two
/// image placements, all interleaved in document order.
#[test]
fn gh45_two_images_in_one_run() {
    let pdf = render(
        r#"<p>before <img src="tiny.png"> middle <img src="tiny.png"> after</p>"#,
        CSS,
    );
    let lines = text_lines(&pdf);
    assert_eq!(lines.len(), 3, "all three text runs must render: {lines:?}");
    assert_eq!(
        lines.iter().map(|l| l.glyphs).collect::<Vec<_>>(),
        vec![6, 6, 5],
        "`before` / `middle` / `after` top to bottom: {lines:?}"
    );

    let mut images = image_placements(&pdf);
    assert_eq!(images.len(), 2, "two placements: {images:?}");
    images.sort_by(|a, b| b.1.partial_cmp(&a.1).expect("finite y"));
    let (top_img, bottom_img) = (images[0], images[1]);

    assert!(lines[0].baseline_y > top_img.1 + top_img.3, "{lines:?}");
    assert!(
        lines[1].baseline_y < top_img.1 && lines[1].baseline_y > bottom_img.1 + bottom_img.3,
        "`middle` sits between the two images: {lines:?} {images:?}"
    );
    assert!(lines[2].baseline_y < bottom_img.1, "{lines:?}");
}

/// The pre-existing shape that must NOT move: an image alone in its
/// block. The parent is not mixed, so no anonymous wrapper is created
/// and the emitted bytes are unchanged.
#[test]
fn gh45_image_alone_in_a_block_is_unchanged() {
    let alone = render(r#"<div><img src="tiny.png"></div>"#, CSS);
    let images = image_placements(&alone);
    assert_eq!(images.len(), 1, "{images:?}");
    assert!(
        text_lines(&alone).is_empty(),
        "no text in this fixture at all"
    );
    // The image sits flush at the page content origin: a 300pt-tall page
    // with no margins puts its top edge at y = 300 and its bottom at
    // 300 − 20.
    let (x, y, w, h) = images[0];
    assert!(
        (x - 0.0).abs() < 0.01 && (y - 280.0).abs() < 0.01,
        "flush at the content origin: {images:?}"
    );
    assert!((w - 20.0).abs() < 0.01 && (h - 20.0).abs() < 0.01);
}

/// An image mixed with *block* siblings keeps the placement it has
/// always had — this shape already went through the anonymous-block
/// wrapper before the fix (`anon::is_block` classified the image as
/// inline, so it joined the run), and must keep the same geometry.
#[test]
fn gh45_image_between_block_siblings_is_unchanged() {
    let pdf = render(
        r#"<div><p>before</p><img src="tiny.png"><p>after</p></div>"#,
        CSS,
    );
    let lines = text_lines(&pdf);
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[0].glyphs, 6);
    assert_eq!(lines[1].glyphs, 5);
    let (_, img_bottom, _, img_h) = image_placements(&pdf)[0];
    assert!(lines[0].baseline_y > img_bottom + img_h, "{lines:?}");
    assert!(lines[1].baseline_y < img_bottom, "{lines:?}");
}

/// The Issue 134 workaround path — `content: url()` on a pseudo-element
/// — keeps working. `try_pseudo_image_box` wraps its synthetic image in
/// an anonymous block carrying the *pseudo-element's* own style, which
/// this fix does not make redundant: that wrapper also fires when the
/// pseudo image has no inline sibling at all.
#[test]
fn gh45_content_url_pseudo_image_still_renders_with_its_text() {
    let css = format!("{CSS} p::before {{ content: url(\"tiny.png\") }}");
    let pdf = render(r#"<p>after</p>"#, &css);
    let lines = text_lines(&pdf);
    assert_eq!(
        lines.len(),
        1,
        "the host paragraph's copy must survive beside the pseudo image: {lines:?}"
    );
    assert_eq!(lines[0].glyphs, 5, "`after` is 5 glyphs: {lines:?}");
    let images = image_placements(&pdf);
    assert_eq!(images.len(), 1, "the pseudo image is emitted: {images:?}");
    assert!(
        lines[0].baseline_y < images[0].1,
        "the `::before` image stacks above the copy: {lines:?} {images:?}"
    );
}

/// A `display: block` `<svg>` beside inline text is the same defect in a
/// different spelling: the taffy bridge calls a non-`inline` `Box::Svg`
/// block-shaped while the anon pass called it inline. It is covered by
/// the same wrapper.
#[test]
fn gh45_block_svg_beside_inline_text() {
    let css = format!("{CSS} svg {{ display: block; width: 20pt; height: 20pt }}");
    let pdf = render(
        r##"<p>before <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10" fill="#c00"/></svg> after</p>"##,
        &css,
    );
    let lines = text_lines(&pdf);
    assert_eq!(
        lines.len(),
        2,
        "both text runs must render beside a block <svg>: {lines:?}"
    );
    assert_eq!(lines[0].glyphs, 6, "{lines:?}");
    assert_eq!(lines[1].glyphs, 5, "{lines:?}");
    assert!(
        lines[0].baseline_y > lines[1].baseline_y,
        "document order preserved: {lines:?}"
    );
}

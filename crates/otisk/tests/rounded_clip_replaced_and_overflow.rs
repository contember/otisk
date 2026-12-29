//! `border-radius` clips what a box paints inside it.
//!
//! CSS Backgrounds 3 §5.3: a replaced element's content (`<img>`,
//! `<svg>`) is clipped to its content-edge curve, and an `overflow`
//! clip follows the rounded corners too. Before this, both paths
//! painted a plain square: the replaced element emitted no clip at all
//! and `overflow: hidden` emitted the bare rect, so a photo in a
//! `border-radius: 50%` frame came out square in the PDF and the
//! preview alike.
//!
//! Every fixture puts a solid red square into a 60 pt box with
//! `border-radius: 50%` on a white page. A rounded clip leaves the
//! box's corners white and its centre red; the old square paint
//! leaves the corners red.

use otisk::{Engine, InMemoryResolver};

/// A 10×10 solid red SVG. CSS sizes the box; the image only has to
/// cover it.
const RED_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10" fill="#f00"/></svg>"##;

const INLINE_RED_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10" preserveAspectRatio="none"><rect width="10" height="10" fill="#f00"/></svg>"##;

/// Fixtures: `(name, html, extra css)`. The rounded box always sits at
/// (20, 20) and is 60 × 60 pt.
fn fixtures() -> Vec<(&'static str, String, &'static str)> {
    vec![
        (
            "img",
            r#"<img class="r" src="red.svg">"#.to_owned(),
            ".r { display: block; width: 60pt; height: 60pt; border-radius: 50% }",
        ),
        (
            "block svg",
            format!(
                r#"<div class="r">{}</div>"#,
                INLINE_RED_SVG.replace("<svg ", r#"<svg class="s" "#)
            ),
            ".r { width: 60pt; height: 60pt } \
             .s { display: block; width: 60pt; height: 60pt; border-radius: 9999px }",
        ),
        (
            "inline svg",
            format!(
                r#"<div class="r">{}</div>"#,
                INLINE_RED_SVG.replace("<svg ", r#"<svg class="s" "#)
            ),
            ".r { width: 60pt; height: 60pt; line-height: 0 } \
             .s { width: 60pt; height: 60pt; border-radius: 50% }",
        ),
        (
            "overflow hidden",
            r#"<div class="r"><img src="red.svg"></div>"#.to_owned(),
            ".r { width: 60pt; height: 60pt; border-radius: 50%; overflow: hidden } \
             img { display: block; width: 60pt; height: 60pt }",
        ),
        (
            "overflow hidden inline svg",
            format!(r#"<div class="r">{INLINE_RED_SVG}</div>"#),
            ".r { width: 60pt; height: 60pt; border-radius: 50%; overflow: hidden; line-height: 0 } \
             svg { width: 60pt; height: 60pt }",
        ),
        (
            "transformed overflow hidden inline svg",
            format!(r#"<div class="r">{INLINE_RED_SVG}</div>"#),
            ".r { width: 60pt; height: 60pt; border-radius: 50%; overflow: hidden; line-height: 0; transform: translateX(1pt) } \
             svg { width: 60pt; height: 60pt }",
        ),
    ]
}

fn css(extra: &str) -> String {
    format!(
        "@page {{ size: 100pt 100pt; margin: 0 }} \
         body {{ margin: 0; padding: 20pt; background: #fff }} {extra}"
    )
}

fn engine() -> Engine {
    let mut resolver = InMemoryResolver::new();
    resolver.add("red.svg", RED_SVG.as_bytes().to_vec());
    Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .expect("default engine builder must succeed")
}

/// The PDF clips the image to a curved path: a `W n` clip whose path
/// has Bézier `c` segments, opened before the image's `Do`.
#[test]
fn rounded_clip_reaches_the_pdf() {
    let engine = engine();
    for (name, html, extra) in fixtures() {
        let pdf = engine
            .render(&html, &css(extra))
            .unwrap_or_else(|e| panic!("{name}: must render: {e:?}"))
            .bytes;
        let content = inflated_content_streams(&pdf);
        let draw = content
            .find(" Do")
            .unwrap_or_else(|| panic!("{name}: the image must be drawn:\n{content}"));
        let before = &content[..draw];
        let clip = before
            .rfind("\nW\nn\n")
            .unwrap_or_else(|| panic!("{name}: the image must be clipped:\n{before}"));
        let path_start = before[..clip].rfind("\nq\n").unwrap_or(0);
        assert!(
            before[path_start..clip].lines().any(|l| l.ends_with(" c")),
            "{name}: the clip path must be curved, not a rect:\n{}",
            &before[path_start..],
        );
    }
}

/// The preview agrees: corners white, centre red.
#[cfg(feature = "raster-preview")]
#[test]
fn rounded_clip_reaches_the_raster_preview() {
    let engine = engine();
    for (name, html, extra) in fixtures() {
        let page = engine
            .render_page_rgba_bounded_with_failure_diagnostics(&html, &css(extra), 0, 1.0, u64::MAX)
            .map(|preview| preview.page)
            .unwrap_or_else(|e| panic!("{name}: raster must render: {e:?}"));
        let px = |x: u32, y: u32| -> [u8; 4] {
            let i = ((y * page.width_px + x) * 4) as usize;
            page.rgba[i..i + 4].try_into().unwrap()
        };
        let red = |p: [u8; 4]| p[0] > 200 && p[1] < 60 && p[2] < 60;
        let white = |p: [u8; 4]| p[0] > 200 && p[1] > 200 && p[2] > 200;
        // Scale 1.0 is one device pixel per point, so the box spans
        // pixels 20..80 on both axes.
        assert!(
            red(px(50, 50)),
            "{name}: the centre must be painted, got {:?}",
            px(50, 50)
        );
        for (x, y) in [(23, 23), (76, 23), (23, 76), (76, 76)] {
            assert!(
                white(px(x, y)),
                "{name}: corner ({x}, {y}) must be clipped away, got {:?}",
                px(x, y),
            );
        }
    }
}

/// Descendants must not overwrite the curved border. Padding belongs
/// inside the overflow clip, even when the inner corners become square.
#[cfg(feature = "raster-preview")]
#[test]
fn rounded_overflow_preserves_the_border() {
    let engine = engine();
    for display in ["inline", "block"] {
        for radius in ["50%", "10pt"] {
            let html = format!("<div>{INLINE_RED_SVG}</div>");
            let css = format!(
                "@page {{ size: 180pt 180pt; margin: 0 }} \
                 body {{ margin: 0; padding: 20pt; background: #fff }} \
                 div {{ width: 60pt; height: 60pt; border: 20pt solid blue; \
                 border-radius: {radius}; overflow: hidden; line-height: 0 }} \
                 svg {{ display: {display}; width: 100pt; height: 100pt }}"
            );
            let page = engine
                .render_page_rgba_bounded_with_failure_diagnostics(&html, &css, 0, 1.0, u64::MAX)
                .map(|preview| preview.page)
                .unwrap();
            let border_only = engine
                .render_page_rgba_bounded_with_failure_diagnostics(
                    "<div></div>",
                    &css,
                    0,
                    1.0,
                    u64::MAX,
                )
                .map(|preview| preview.page)
                .unwrap();
            let px = |x: u32, y: u32| {
                let i = ((y * page.width_px + x) * 4) as usize;
                &page.rgba[i..i + 4]
            };
            // The oversized child must be clipped at the padding edge.
            assert_eq!(px(110, 70), &[0, 0, 255, 255], "{display}, {radius}");
            if radius == "50%" {
                let i = ((55 * border_only.width_px + 42) * 4) as usize;
                assert_eq!(
                    px(42, 55),
                    &border_only.rgba[i..i + 4],
                    "{display}, {radius}"
                );
            }
            assert_eq!(px(70, 70), &[255, 0, 0, 255], "{display}, {radius}");
        }
    }
}

/// A square box keeps painting without a clip: no `border-radius`, no
/// curved path, byte-identical to before.
#[test]
fn square_replaced_element_emits_no_clip() {
    let engine = engine();
    let pdf = engine
        .render(
            r#"<img src="red.svg">"#,
            &css("img { display: block; width: 60pt; height: 60pt }"),
        )
        .expect("must render")
        .bytes;
    let content = inflated_content_streams(&pdf);
    assert!(
        !content.contains("\nW\n"),
        "a square image must not be clipped:\n{content}"
    );
}

/// Decompress the `/FlateDecode` content streams in `pdf` (skipping
/// image XObjects) and return them concatenated. Mirrors the helper in
/// `gh47_inline_block_replaced_alignment.rs`.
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

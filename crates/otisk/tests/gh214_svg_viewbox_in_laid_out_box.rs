//! SVG 2 §8.2: an `<svg>` element's `viewBox` maps into its viewport,
//! which in HTML is the box layout gives it, also when that box has
//! other proportions than the attributes (a percentage `height` in a
//! definite flex item, CSS `width` / `height` over the attributes). A
//! `preserveAspectRatio="… slice"` crop covers the box and is clipped to
//! it; a `meet` graphic is letterboxed. These tests pin that for the PDF
//! (placement matrix + clip) and the raster preview (pixels), and check
//! the two put the crop in the same place.
#![cfg(feature = "raster-preview")]

use otisk::Engine;

const CSS: &str = "@page{size:1080px 1350px;margin:0}html,body{margin:0;padding:0;background:#fff}";

/// A photo crop in a flex item, the photo replaced by two flat halves
/// of a 150 × 100 user-unit picture: red left of x = 75, blue
/// right of it. `viewBox="45 20 75 60"` crops the middle; the vertical
/// red/blue edge is at viewBox x = 75.
fn fill_svg(svg_attrs: &str) -> String {
    format!(
        r##"<div style="position:absolute;left:60px;top:60px;width:960px;height:1230px">
  <div style="display:flex;flex-direction:column;row-gap:40px;width:100%;height:100%">
    <div style="flex-shrink:0;height:179px;background:#0f0"></div>
    <div style="flex:1 1 0;min-height:400px">
      <svg {svg_attrs} viewBox="45 20 75 60" preserveAspectRatio="xMidYMid slice" overflow="hidden" xmlns="http://www.w3.org/2000/svg">
        <rect x="0" y="0" width="75" height="100" fill="#f00"/>
        <rect x="75" y="0" width="75" height="100" fill="#00f"/>
      </svg>
    </div>
  </div>
</div>"##
    )
}

/// The flex item is 960 × 1011 px at (60, 279). `slice` scales the
/// 75 × 60 viewBox by max(960/75, 1011/60) = 16.85 and centres it, so
/// the edge lands at 60 + 75·16.85 − (45·16.85 + (75·16.85 − 960)/2)
/// = 413.6 px. A plain stretch would put it at 60 + 30/75·960 = 444.
const EXPECTED_EDGE_PX: f32 = 413.625;

fn engine() -> Engine {
    Engine::builder().build().expect("engine")
}

struct Raster {
    w: u32,
    h: u32,
    rgba: Vec<u8>,
}

impl Raster {
    fn px(&self, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * self.w + x) * 4) as usize;
        [
            self.rgba[i],
            self.rgba[i + 1],
            self.rgba[i + 2],
            self.rgba[i + 3],
        ]
    }
    fn is_red(&self, x: u32, y: u32) -> bool {
        let p = self.px(x, y);
        p[0] > 200 && p[1] < 60 && p[2] < 60
    }
    fn is_blue(&self, x: u32, y: u32) -> bool {
        let p = self.px(x, y);
        p[0] < 60 && p[1] < 60 && p[2] > 200
    }
    fn is_white(&self, x: u32, y: u32) -> bool {
        let p = self.px(x, y);
        p[0] > 240 && p[1] > 240 && p[2] > 240
    }
}

/// Raster at one device pixel per CSS px.
fn raster(html: &str) -> Raster {
    let page = engine()
        .render_page_rgba_bounded_with_failure_diagnostics(html, CSS, 0, 4.0 / 3.0, u64::MAX)
        .map(|preview| preview.page)
        .expect("render");
    assert!(page.height_px > 0 && page.width_px > 0);
    Raster {
        w: page.width_px,
        h: page.height_px,
        rgba: page.rgba,
    }
}

/// The first blue column on row `y`, scanning right from `x0`.
fn red_blue_edge(r: &Raster, y: u32, x0: u32) -> u32 {
    (x0..r.w)
        .find(|&x| r.is_blue(x, y))
        .unwrap_or_else(|| panic!("no blue on row {y}"))
}

/// Decompress the `/FlateDecode` non-image streams of `pdf`.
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

/// `(a, e, clipped)` of the placement `cm` before `/IM0 Do`: the drawn
/// width and left edge in points, and whether a `W n` clip precedes it
/// inside the same `q`.
fn pdf_placement(html: &str) -> (f32, f32, bool) {
    let pdf = engine().render(html, CSS).expect("pdf").bytes;
    let stream = inflated_content_streams(&pdf);
    let do_at = stream
        .find("/IM0 Do")
        .unwrap_or_else(|| panic!("no SVG XObject in:\n{stream}"));
    let cm_at = stream[..do_at].rfind(" cm").expect("placement cm");
    let ops: Vec<&str> = stream[..cm_at].split_whitespace().collect();
    let num = |back: usize| ops[ops.len() - back].parse::<f32>().expect("cm operand");
    let q_at = stream[..cm_at].rfind("q\n").unwrap_or(0);
    let clipped = stream[q_at..cm_at].contains(" re\nW\nn\n");
    (num(6), num(2), clipped)
}

#[test]
fn slice_crop_covers_the_flex_item_in_the_raster() {
    for attrs in [
        r#"width="960px" height="100%""#,
        r#"width="100%" height="100%""#,
        r#"style="display:block;width:100%;height:100%""#,
    ] {
        let r = raster(&fill_svg(attrs));
        for y in [300, 800, 1280] {
            let edge = red_blue_edge(&r, y, 60) as f32;
            assert!(
                (edge - EXPECTED_EDGE_PX).abs() <= 1.5,
                "{attrs}: edge on row {y} at {edge}, expected ≈ {EXPECTED_EDGE_PX}"
            );
            // Covered: the crop reaches both box edges …
            assert!(
                r.is_red(61, y),
                "{attrs}: left box edge not covered on row {y}"
            );
            assert!(
                r.is_blue(1018, y),
                "{attrs}: right box edge not covered on row {y}"
            );
            // … and is clipped to the box.
            assert!(r.is_white(57, y), "{attrs}: crop spills left on row {y}");
            assert!(r.is_white(1023, y), "{attrs}: crop spills right on row {y}");
        }
        assert!(r.is_white(500, 1293), "{attrs}: crop spills below the box");
        assert!(r.h >= 1350);
    }
}

#[test]
fn slice_crop_is_placed_and_clipped_the_same_in_the_pdf() {
    for attrs in [
        r#"width="960px" height="100%""#,
        r#"style="display:block;width:100%;height:100%""#,
    ] {
        let html = fill_svg(attrs);
        let (w_pt, x_pt, clipped) = pdf_placement(&html);
        assert!(
            clipped,
            "{attrs}: the slice overshoot must be clipped to the box"
        );
        // The decoded render viewport holds exactly the viewBox (in its
        // CSS proportions), so the edge at viewBox x = 75 is 30/75 = 40 %
        // across the drawn rect.
        let w_px = w_pt * 4.0 / 3.0;
        let x_px = x_pt * 4.0 / 3.0;
        let pdf_edge = x_px + 0.4 * w_px;
        assert!(
            (pdf_edge - EXPECTED_EDGE_PX).abs() < 0.5,
            "{attrs}: PDF edge at {pdf_edge}, expected {EXPECTED_EDGE_PX}"
        );
        // Raster and PDF agree on where the crop falls.
        let raster_edge = red_blue_edge(&raster(&html), 800, 60) as f32;
        assert!(
            (raster_edge - pdf_edge).abs() <= 1.5,
            "{attrs}: raster edge {raster_edge} vs PDF edge {pdf_edge}"
        );
    }
}

/// Explicit pixel sizes equal to the box: the same crop.
#[test]
fn explicit_pixel_size_is_unchanged() {
    let r = raster(&fill_svg(r#"width="960px" height="1011px""#));
    let edge = red_blue_edge(&r, 800, 60) as f32;
    assert!((edge - EXPECTED_EDGE_PX).abs() <= 1.5, "edge at {edge}");
}

/// Three aspects: 2:1 attributes, a square viewBox, a 1:2 CSS box. The
/// `slice` still covers the whole box (usvg's own 2:1 viewport would
/// have kept only the middle half of the viewBox), with the 10-unit green
/// band on top. PDF and raster agree on the band.
#[test]
fn slice_covers_a_box_of_a_third_aspect() {
    let html = r##"<div style="position:absolute;left:0;top:0">
  <svg width="200" height="100" viewBox="0 0 100 100" preserveAspectRatio="xMidYMid slice"
       style="display:block;width:100px;height:200px" xmlns="http://www.w3.org/2000/svg">
    <rect width="100" height="100" fill="#f00"/><rect width="100" height="10" fill="#00f"/>
  </svg>
</div>"##;
    let r = raster(html);
    // Slice scales the viewBox by 2 into 200 × 200 and centres it: box
    // x 0..100 shows viewBox x 25..75, the full height y 0..100.
    for y in [2, 15, 30, 100, 170, 195] {
        let blue = y < 20;
        let ok = if blue {
            r.is_blue(50, y)
        } else {
            r.is_red(50, y)
        };
        assert!(ok, "row {y}: {:?}", r.px(50, y));
    }
    assert!(r.is_white(105, 100), "clipped to the box on the right");
    assert!(r.is_white(50, 205), "clipped to the box at the bottom");
    // PDF: the render viewport is drawn 200 × 200 (150 × 150 pt) from
    // x = -50 px (-37.5 pt) and clipped to the box.
    let (w_pt, x_pt, clipped) = pdf_placement(html);
    assert!(clipped, "slice overshoot clipped");
    assert!(
        (w_pt - 150.0).abs() < 0.05 && (x_pt + 37.5).abs() < 0.05,
        "{w_pt} {x_pt}"
    );
}

/// `meet` letterboxes inside a box of another aspect instead of
/// distorting: a square viewBox in a 120 × 200 box draws a centred
/// 120 × 120 square.
#[test]
fn meet_letterboxes_in_a_taller_box() {
    let html = r##"<div style="position:absolute;left:20px;top:20px;width:120px;height:200px">
  <svg width="100%" height="100%" viewBox="0 0 10 10" xmlns="http://www.w3.org/2000/svg"><rect width="10" height="10" fill="#f00"/></svg>
</div>"##;
    let r = raster(html);
    let (mut y0, mut y1) = (u32::MAX, 0);
    for y in 0..300 {
        if r.is_red(80, y) {
            y0 = y0.min(y);
            y1 = y1.max(y + 1);
        }
    }
    assert!(
        (59..=61).contains(&y0) && (179..=181).contains(&y1),
        "meet square spans rows {y0}..{y1}, expected 60..180"
    );
    assert!(
        r.is_red(21, 120) && r.is_red(138, 120),
        "square spans the width"
    );
}

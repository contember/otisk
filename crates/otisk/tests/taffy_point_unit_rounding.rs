//! Layout must not quantise box geometry to whole points.
//!
//! `taffy::TaffyTree::new()` leaves taffy's `use_rounding` flag on. That
//! flag is a **screen** behaviour: taffy's unit is then a CSS pixel and
//! snapping every box edge to an integer is what makes adjacent boxes
//! tile without a hairline seam on a physical pixel grid. taffy rounds
//! absolute *edges* (`round(x + w) - round(x)`), not sizes, so a box's
//! snapped size depends on its position.
//!
//! This engine's unit is 1 pt = 0.353 mm on paper and its output is a
//! PDF imaging model with no pixel grid at all, so the flag buys nothing
//! and costs a third of a millimetre of quantisation on every box edge.
//! `crates/otisk-layout/src/taffy_bridge.rs::new_point_unit_tree` turns
//! it off for every tree the bridge builds. These two tests pin the two
//! user-visible symptoms that were measured before the fix, so a future
//! `TaffyTree::new()` that skips the constructor is caught here rather
//! than in a print run.
//!
//! ## Symptom 1 — a `border-radius: 50%` circle emitted as an ellipse
//!
//! A 5 mm circle is 14.1732 pt square. With rounding on, one circle
//! emitted `14 × 14 pt` at `left: 5mm` and another `14 × 15 pt` at
//! `left: 50%`: each axis snapped against its own edge fraction, so the
//! two disagreed by a full point — ~7 % distortion, plainly visible in
//! print. The Bézier emitter was never at fault (κ = 0.5523 exactly) —
//! it faithfully drew the ellipse layout handed it, which is why this
//! test asserts the emitted **path**, not pixels.
//!
//! ## Symptom 2 — a spurious blank page
//!
//! A full-bleed 80 mm box on an 80 mm page is 226.7717 pt, which rounded
//! *up* to 227 pt, exceeded the page box, and overflowed into a second
//! page carrying nothing but crop marks. `examples/visacka` (a 100 × 80
//! mm business card) shipped a committed two-page `output.pdf` for
//! exactly this reason while its Chrome reference was one page.

use otisk::Engine;

// ---------------------------------------------------------------------
// PDF helpers
// ---------------------------------------------------------------------

/// Decompress every non-image `/FlateDecode` stream in `pdf` and return
/// them concatenated. Mirrors the helper in `tests/cmyk_border_shadow.rs`
/// — page content streams are always zlib-wrapped, so a byte-grep over
/// the file itself would see nothing.
fn inflated_content_streams(pdf: &[u8]) -> Vec<u8> {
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
            if let Ok(bytes) = miniz_oxide::inflate::decompress_to_vec_zlib(payload) {
                out.extend_from_slice(&bytes);
                out.push(b'\n');
            }
        }
        cursor = payload_start + rel_end + b"\nendstream".len();
    }
    out
}

/// Count `/Type /Page` leaf dictionaries. `/Type /Pages` (the page-tree
/// node) is a prefix of the same needle, so a match followed by `s` is
/// discarded — the same idiom `src/pipeline_tests.rs` uses.
fn page_count(pdf: &[u8]) -> usize {
    let needle = b"/Type /Page";
    pdf.windows(needle.len())
        .enumerate()
        .filter(|(i, w)| *w == needle && pdf.get(i + needle.len()) != Some(&b's'))
        .count()
}

/// The axis-aligned bounding box `(w, h)` of one filled path.
#[derive(Debug, Clone, Copy)]
struct PathBox {
    w: f64,
    h: f64,
}

/// Extract the bounding box of every filled path in the content stream
/// that is drawn with Bézier curves (`c`), i.e. every rounded box.
///
/// Paths are delimited by the `q` / `Q` graphics-state pairs the
/// background painter emits, and the coordinate operands of `m`
/// (2 numbers), `l` (2) and `c` (6) are the path's control points. For a
/// `border-radius: 50%` box the control points' bounding box IS the
/// border box: the corner curves start and end exactly on the edges.
fn curved_path_boxes(content: &[u8]) -> Vec<PathBox> {
    let text = String::from_utf8_lossy(content);
    let mut boxes = Vec::new();
    let mut pending: Vec<(f64, f64)> = Vec::new();
    let mut curved = false;

    for line in text.lines() {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        let Some((op, operands)) = tokens.split_last().map(|(op, rest)| (*op, rest)) else {
            // Blank line — nothing to do.
            continue;
        };
        let arity = match op {
            "m" | "l" => 2_usize,
            "c" => 6,
            "q" => {
                pending.clear();
                curved = false;
                continue;
            }
            "Q" => {
                if curved && !pending.is_empty() {
                    let xs: Vec<f64> = pending.iter().map(|p| p.0).collect();
                    let ys: Vec<f64> = pending.iter().map(|p| p.1).collect();
                    let min = |v: &[f64]| v.iter().copied().fold(f64::INFINITY, f64::min);
                    let max = |v: &[f64]| v.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                    boxes.push(PathBox {
                        w: max(&xs) - min(&xs),
                        h: max(&ys) - min(&ys),
                    });
                }
                pending.clear();
                curved = false;
                continue;
            }
            _ => continue,
        };
        if operands.len() != arity {
            continue;
        }
        let nums: Option<Vec<f64>> = operands.iter().map(|t| t.parse::<f64>().ok()).collect();
        let Some(nums) = nums else { continue };
        if op == "c" {
            curved = true;
        }
        for &[x, y] in nums.as_chunks::<2>().0 {
            pending.push((x, y));
        }
    }
    boxes
}

fn render(html: &str, css: &str) -> Vec<u8> {
    Engine::builder()
        .build()
        .expect("default engine builds")
        .render(html, css)
        .expect("fixture renders")
        .bytes
}

// ---------------------------------------------------------------------
// Symptom 1 — a circle stays a circle wherever it sits on the page
// ---------------------------------------------------------------------

/// 5 mm expressed in PDF points — the diameter every circle below must
/// emit on both axes. `5 × 72 / 25.4 = 14.1732283…`
const FIVE_MM_PT: f64 = 5.0 * 72.0 / 25.4;

/// Tolerance on an emitted coordinate, in points. The emitter writes six
/// decimal places, so `1e-3` pt (≈ 350 nm on paper) is three orders of
/// magnitude tighter than the 1 pt quantisation the bug introduced and
/// still far looser than f32 serialisation noise.
const COORD_EPSILON: f64 = 1e-3;

/// The horizontal offsets under test. They are deliberately chosen so
/// the circle's left edge lands on a variety of fractional positions:
/// an integer number of points (`0`), fractions from mm lengths, two
/// percentages that resolve to different fractions, and an explicit
/// non-integer point value. Under whole-number rounding these produced
/// *different* emitted diameters — 14 pt for some, 15 pt for others —
/// where the true value is 14.173228 pt for all of them.
const OFFSETS: &[&str] = &["0", "5mm", "50%", "33.3333%", "7.37pt", "13.2mm"];

#[test]
fn circle_emits_equal_width_and_height_at_every_position() {
    let rows: String = OFFSETS
        .iter()
        .map(|off| format!(r#"<div class="wrap"><div class="c" style="left:{off}"></div></div>"#))
        .collect();
    let html = format!("<!doctype html><html><body>{rows}</body></html>");
    let css = "@page { size: 200mm 200mm; margin: 0 }
               body { margin: 0 }
               .wrap { position: relative; height: 10mm }
               .c { position: absolute; top: 2mm; width: 5mm; height: 5mm;
                    border-radius: 50%; background: #000 }";

    let pdf = render(&html, css);
    let content = inflated_content_streams(&pdf);
    let boxes = curved_path_boxes(&content);

    assert_eq!(
        boxes.len(),
        OFFSETS.len(),
        "expected one curved path per circle; got {} for {} offsets. \
         Content stream:\n{}",
        boxes.len(),
        OFFSETS.len(),
        String::from_utf8_lossy(&content),
    );

    for (offset, bbox) in OFFSETS.iter().zip(&boxes) {
        // The load-bearing assertion: a circle is round wherever it
        // sits. Whole-number rounding broke exactly this — the snapped
        // width depends on the snapped left edge, the snapped height on
        // the snapped top edge, and at `left: 50%` the two disagreed by
        // a full point (15 × 14).
        assert!(
            (bbox.w - bbox.h).abs() < COORD_EPSILON,
            "circle at left:{offset} emitted {w:.6} × {h:.6} pt — a \
             {d:.6} pt axis mismatch. `border-radius: 50%` on a square \
             box must emit a circle at every position; a non-zero \
             mismatch means box geometry is being quantised (taffy \
             whole-number rounding is back on — see \
             otisk-layout/src/taffy_bridge.rs::new_point_unit_tree).",
            w = bbox.w,
            h = bbox.h,
            d = (bbox.w - bbox.h).abs(),
        );
        // …and it is the right circle: 5 mm exactly, not 14 pt or 15 pt.
        assert!(
            (bbox.w - FIVE_MM_PT).abs() < COORD_EPSILON,
            "circle at left:{offset} emitted diameter {w:.6} pt; \
             `width: 5mm` is {FIVE_MM_PT:.6} pt. A whole-point value \
             here means the sub-point fraction was quantised away.",
            w = bbox.w,
        );
    }

    // Every circle is the same size as every other — stated separately
    // so a uniform-but-wrong corpus can't slip past the per-box checks.
    let first = boxes[0].w;
    for (offset, bbox) in OFFSETS.iter().zip(&boxes) {
        assert!(
            (bbox.w - first).abs() < COORD_EPSILON,
            "circle at left:{offset} is {w:.6} pt wide but the first is \
             {first:.6} pt — emitted size must not depend on position",
            w = bbox.w,
        );
    }
}

// ---------------------------------------------------------------------
// Symptom 2 — an exactly-page-height box does not overflow
// ---------------------------------------------------------------------

/// The reported minimal repro. 80 mm = 226.771654 pt; rounded up to
/// 227 pt it no longer fits the 80 mm page box and spilled a second,
/// content-free page.
///
/// The box carries a `background` deliberately: an *unpainted* empty
/// div produces no fragment, so the overflow page has nothing on it and
/// the assembler drops it — the bug is invisible. Every real document
/// that hit this (`examples/visacka`) had a painted full-bleed box.
#[test]
fn box_exactly_the_page_height_produces_one_page() {
    let html = "<!doctype html><html><body><div class=\"b\"></div></body></html>";
    let css = "@page { size: 100mm 80mm; margin: 0 } body { margin: 0 } \
               .b { height: 80mm; background: #ccc }";
    let pdf = render(html, css);
    assert_eq!(
        page_count(&pdf),
        1,
        "a box exactly as tall as the page content box must not \
         overflow onto a second page. Getting 2 here means the 226.7717 \
         pt height was rounded up to 227 pt (taffy whole-number \
         rounding — see otisk-layout/src/taffy_bridge.rs::\
         new_point_unit_tree)."
    );
}

/// The control either side of the boundary: a hair under the page height
/// is one page (it always was, even with the bug), and a hair over is
/// genuinely two. Without this pair the test above could be satisfied by
/// an engine that simply never paginates.
#[test]
fn page_break_boundary_is_the_exact_page_height() {
    let html = "<!doctype html><html><body><div class=\"b\"></div></body></html>";

    let under = render(
        html,
        "@page { size: 100mm 80mm; margin: 0 } body { margin: 0 } \
         .b { height: 79.9mm; background: #ccc }",
    );
    assert_eq!(page_count(&under), 1, "79.9mm on an 80mm page is one page",);

    let over = render(
        html,
        "@page { size: 100mm 80mm; margin: 0 } body { margin: 0 } \
         .b { height: 80.1mm; background: #ccc }",
    );
    assert_eq!(
        page_count(&over),
        2,
        "80.1mm on an 80mm page genuinely overflows — the one-page \
         result above must come from correct geometry, not from an \
         engine that never breaks",
    );
}

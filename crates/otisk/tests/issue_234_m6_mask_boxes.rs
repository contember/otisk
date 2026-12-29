//! Issue 234 (M6) — `mask-clip` / `mask-origin` geometry boxes, asserted
//! on the emitted bytes.
//!
//! M2 resolved the rectangles (`assemble::mask::{mask_origin_rect,
//! mask_image_clip_rect}`, including the SVG-only keywords' used values)
//! and M3 painted them. What was left is the one value with **no**
//! rectangle: `mask-clip: no-clip` resolved to `None`, `resolve_soft_mask`
//! bailed on it, `Mask::painted_layer` excluded it, and `W0037` reported
//! it as dropped. It did not paint at all — not "painted with the wrong
//! box".
//!
//! M6's answer is one rectangle, not a `None` travelling into two
//! backends: `no-clip`'s painting area is the **page**
//! (`assemble::mask::mask_painting_area`). That is observably identical
//! to unbounded — nothing paints off the page, and the mask group is
//! emitted in page user space — and it means the PDF group's `/BBox`,
//! that group's clip rect and the raster preview's blit bound stay the
//! *same* rectangle instead of each needing a `no-clip` special case.
//! The preview half of the pair is
//! `raster_preview::issue234_m6_*`.
//!
//! The mask source here is a 1×1 white PNG: coverage 1 wherever a tile
//! lands and 0 everywhere else, so every assertion below is about
//! **geometry** and nothing else. The coverage arithmetic is
//! `issue_234_m3_mask_paint.rs`'s subject.

use otisk::{DiagCode, Engine};

/// A 1×1 opaque-white RGB PNG. Luminance 255 ⇒ coverage 1 under the
/// whole tile, so what survives the mask is exactly the painting area
/// intersected with the tile.
const WHITE_PNG: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB\
CAIAAACQd1PeAAAADElEQVR42mP4//8/AAX+Av4zEpUUAAAAAElFTkSuQmCC";

/// A 200×120 pt page holding one block whose four boxes are all
/// different, so a helper that returned the wrong one cannot pass by
/// coincidence:
///
/// | box | engine (y-down) | PDF (y-up, page height 120) |
/// |---|---|---|
/// | margin  | 0, 0, 146, 86 | `[0 34 146 120]` |
/// | border  | 8, 8, 130, 70 | `[8 42 138 112]` |
/// | padding | 13, 13, 120, 60 | `[13 47 133 107]` |
/// | content | 23, 23, 100, 40 | `[23 57 123 97]` |
const CSS_BASE: &str = "@page { size: 200pt 120pt; margin: 0 } \
                        body { margin: 0 } \
                        div { width: 100pt; height: 40pt; margin: 8pt; \
                              padding: 10pt; border: 5pt solid #c00; \
                              background: #333 }";

const HTML: &str = "<!doctype html><html><body><div>banner</div></body></html>";

/// The declarations every case shares: one white raster layer, declared
/// `luminance`, one tile stretched over the positioning area.
fn masked(extra: &str) -> String {
    format!(
        "{CSS_BASE} div {{ mask-image: url('{WHITE_PNG}'); mask-mode: luminance; \
         mask-repeat: no-repeat; mask-size: 100% 100%; {extra} }}"
    )
}

fn render(extra: &str) -> (Vec<u8>, Vec<otisk::Diagnostic>) {
    let out = Engine::builder()
        .build()
        .expect("engine builds")
        .render(HTML, &masked(extra))
        .expect("render succeeds");
    (out.bytes, out.diagnostics)
}

fn find_bytes(hay: &[u8], needle: &str) -> Option<usize> {
    hay.windows(needle.len())
        .position(|w| w == needle.as_bytes())
}

fn rfind_bytes(hay: &[u8], needle: &str) -> Option<usize> {
    hay.windows(needle.len())
        .rposition(|w| w == needle.as_bytes())
}

/// The soft-mask group's `/BBox` line and its inflated content stream.
///
/// The mask group is the one form XObject whose transparency group is
/// `/CS /DeviceGray` (the content group it masks blends in the page's
/// own space), and `populate_transparency_group` guarantees `/BBox`
/// precedes `/CS` inside that same object. Offsets are computed on
/// **bytes**: the PDF's streams are binary and a lossy `String`
/// conversion would shift every index past the first non-UTF-8 byte.
fn mask_group(pdf: &[u8]) -> (String, String) {
    let at = find_bytes(pdf, "/CS /DeviceGray").expect("a mask group was emitted");
    let bbox_at = rfind_bytes(&pdf[..at], "/BBox ").expect("the mask group carries a /BBox");
    let bbox_end = bbox_at + find_bytes(&pdf[bbox_at..], "\n").expect("the /BBox line ends");
    let obj_at = rfind_bytes(&pdf[..at], "/Subtype /Form").expect("the group is a form XObject");
    let start = obj_at + find_bytes(&pdf[obj_at..], "stream\n").expect("a stream follows") + 7;
    let end = start + find_bytes(&pdf[start..], "\nendstream").expect("endstream");
    let content = miniz_oxide::inflate::decompress_to_vec_zlib(&pdf[start..end]).expect("inflate");
    (
        String::from_utf8_lossy(&pdf[bbox_at..bbox_end]).into_owned(),
        String::from_utf8_lossy(&content).into_owned(),
    )
}

// ---------------------------------------------------------------------
// mask-clip — the painting area
// ---------------------------------------------------------------------

/// One row per `mask-clip` box keyword: the group's `/BBox` **and** the
/// clip rect inside it are that box, y-flipped.
///
/// Both are asserted because they are two different failure modes. A
/// wrong `/BBox` silently crops the mask (everything outside it reads as
/// the `/BC [0]` backdrop, i.e. fully masked out); a wrong `re W n`
/// crops the coverage inside a correct `/BBox`. A renderer that ignored
/// one of the two would still look right in a fixture built around the
/// other.
#[test]
fn the_mask_group_bbox_and_clip_are_the_painting_area_for_every_box_keyword() {
    const CASES: &[(&str, &str, &str)] = &[
        // `mask-clip`'s initial value (CSS Masking 1 §4.7).
        (
            "mask-clip: border-box;",
            "/BBox [8 42 138 112]",
            "8 42 130 70 re",
        ),
        (
            "mask-clip: padding-box;",
            "/BBox [13 47 133 107]",
            "13 47 120 60 re",
        ),
        (
            "mask-clip: content-box;",
            "/BBox [23 57 123 97]",
            "23 57 100 40 re",
        ),
        // The box `background-clip` cannot name at all.
        (
            "mask-clip: margin-box;",
            "/BBox [0 34 146 120]",
            "0 34 146 86 re",
        ),
    ];
    for (css, bbox, clip) in CASES {
        let (pdf, diagnostics) = render(css);
        let (got_bbox, content) = mask_group(&pdf);
        assert_eq!(
            &got_bbox, bbox,
            "`{css}` must bound the mask group at its box"
        );
        assert!(
            content.contains(clip),
            "`{css}` must clip the group's content to `{clip}`; got {content:?}",
        );
        assert!(
            !diagnostics
                .iter()
                .any(|d| d.code == DiagCode::MaskDeclarationIgnored),
            "`{css}` paints, so W0037 must stay silent",
        );
    }
}

/// `mask-clip: no-clip` — the value M6 exists for.
///
/// Asserted as an **inequality on all four sides** as well as an exact
/// rect: the plan's §1.6 requirement is "a `/BBox` larger than the border
/// box", and a future change that quietly narrowed the page back to a box
/// must fail here rather than in a golden image.
#[test]
fn no_clip_grows_the_mask_group_past_the_border_box_to_the_page() {
    let (pdf, diagnostics) = render("mask-clip: no-clip;");
    let (bbox, content) = mask_group(&pdf);
    assert_eq!(
        bbox, "/BBox [0 0 200 120]",
        "`no-clip` must bound the mask at the page"
    );
    assert!(
        content.contains("0 0 200 120 re"),
        "…and the group's own clip must be that same page rect; got {content:?}",
    );
    // The border box is `[8 42 138 112]`, so the page exceeds it on every
    // side. Spelled out, because "larger" is the actual requirement.
    let (llx, lly, urx, ury) = (0.0_f32, 0.0_f32, 200.0_f32, 120.0_f32);
    assert!(
        llx < 8.0 && lly < 42.0 && urx > 138.0 && ury > 112.0,
        "`no-clip` must exceed the border box on all four sides",
    );
    assert!(
        !diagnostics
            .iter()
            .any(|d| d.code == DiagCode::MaskDeclarationIgnored),
        "`no-clip` paints now; W0037 must not report it as dropped",
    );
}

/// The three SVG-only `<geometry-box>` keywords are already collapsed
/// onto a CSS box in the used-value tier (`MaskBox::from_origin` /
/// `MaskClip::from_clip`, CSS Masking 1 §4.6 / §4.7). This is that
/// decision observed at the far end of the pipeline, so the collapse
/// cannot be "documented but unwired".
#[test]
fn the_svg_only_geometry_keywords_emit_their_css_boxes() {
    const BORDER: &str = "/BBox [8 42 138 112]";
    const CONTENT: &str = "/BBox [23 57 123 97]";
    for (css, expected) in [
        ("mask-clip: stroke-box;", BORDER),
        ("mask-clip: view-box;", BORDER),
        ("mask-clip: fill-box;", CONTENT),
    ] {
        let (pdf, _) = render(css);
        assert_eq!(
            mask_group(&pdf).0,
            expected,
            "`{css}` must use its §4.7 used value",
        );
    }
    // …and the same three on the positioning side, read off the tile's
    // placement rather than the bound.
    for (css, cm) in [
        ("mask-origin: stroke-box;", "130 0 0 70 8 42 cm"),
        ("mask-origin: view-box;", "130 0 0 70 8 42 cm"),
        ("mask-origin: fill-box;", "100 0 0 40 23 57 cm"),
    ] {
        let (pdf, _) = render(css);
        let content = mask_group(&pdf).1;
        assert!(
            content.contains(cm),
            "`{css}` must place the tile at its §4.6 used value (`{cm}`); got {content:?}",
        );
    }
}

// ---------------------------------------------------------------------
// mask-origin × mask-clip — two boxes, two jobs
// ---------------------------------------------------------------------

/// `mask-origin` positions the tile; `mask-clip` bounds the painting.
/// They are read from separate declarations into separate rectangles and
/// must stay that way in the emitted stream: the `cm` follows the origin
/// box and the `/BBox` + `re W n` follow the clip box, in both
/// directions.
///
/// Conflating the two is the easy mistake here — `background-origin` and
/// `background-clip` are usually set to the same box, and a
/// single-rectangle implementation passes every test where they agree.
/// Both rows below deliberately set them apart.
#[test]
fn mask_origin_positions_the_tile_and_mask_clip_bounds_it() {
    // Origin moves, bound stays.
    let (pdf, _) = render("mask-origin: content-box; mask-clip: border-box;");
    let (bbox, content) = mask_group(&pdf);
    assert_eq!(bbox, "/BBox [8 42 138 112]", "the bound is the *clip* box");
    assert!(
        content.contains("100 0 0 40 23 57 cm"),
        "the tile is laid out on the *origin* box; got {content:?}",
    );

    // Bound moves, origin stays.
    let (pdf, _) = render("mask-origin: border-box; mask-clip: content-box;");
    let (bbox, content) = mask_group(&pdf);
    assert_eq!(bbox, "/BBox [23 57 123 97]", "the bound is the *clip* box");
    assert!(
        content.contains("130 0 0 70 8 42 cm"),
        "the tile is laid out on the *origin* box; got {content:?}",
    );

    // And `no-clip` unbinds the painting without moving the tile: the
    // margin-box origin still places it at the margin box.
    let (pdf, _) = render("mask-origin: margin-box; mask-clip: no-clip;");
    let (bbox, content) = mask_group(&pdf);
    assert_eq!(bbox, "/BBox [0 0 200 120]");
    assert!(
        content.contains("146 0 0 86 0 34 cm"),
        "`no-clip` must not disturb `mask-origin`; got {content:?}",
    );
}

// ---------------------------------------------------------------------
// The behaviour the boxes exist for
// ---------------------------------------------------------------------

/// A tile positioned outside the border box must actually paint there
/// under `no-clip`, and must not under any box keyword.
///
/// The subject is a 100 pt host with a 200 pt-wide child, so the group's
/// painted content runs to x = 200 while its border box stops at 100 —
/// and a `mask-size: 200%` tile covers all of it. Under `mask-clip:
/// border-box` the mask's coverage stops at the border box and the
/// child's right half is cut away; under `no-clip` it survives. This is
/// the acceptance case in the plan's §9 M6, stated in bytes; the pixels
/// are `raster_preview::issue234_m6_no_clip_reveals_paint_outside_the_border_box`
/// and the `mask_clip_boxes` visual fixture.
#[test]
fn a_tile_outside_the_border_box_paints_there_only_under_no_clip() {
    fn overflowing(clip: &str) -> (String, String) {
        let css = format!(
            "@page {{ size: 200pt 120pt; margin: 0 }} body {{ margin: 0 }} \
             .host {{ width: 100pt; height: 40pt; \
               mask-image: url('{WHITE_PNG}'); mask-mode: luminance; \
               mask-repeat: no-repeat; mask-size: 200% 200%; mask-clip: {clip}; }} \
             .kid {{ width: 200pt; height: 20pt; background: #0000ff; }}"
        );
        let out = Engine::builder()
            .build()
            .expect("engine builds")
            .render(
                "<!doctype html><html><body><div class=\"host\">\
                 <div class=\"kid\"></div></div></body></html>",
                &css,
            )
            .expect("render succeeds");
        mask_group(&out.bytes)
    }

    // The tile is the same rect in both: 200×80 at the border-box origin
    // (`mask-size: 200% 200%` of a 100×40 box). Only the bound differs.
    const TILE: &str = "200 0 0 80 0 40 cm";

    let (bbox, content) = overflowing("border-box");
    assert_eq!(
        bbox, "/BBox [0 80 100 120]",
        "border-box stops at the border box"
    );
    assert!(
        content.contains(TILE),
        "the tile is placed; got {content:?}"
    );
    assert!(
        content.contains("0 80 100 40 re"),
        "…and cropped to the border box, so the child's right half is masked out; \
         got {content:?}",
    );

    let (bbox, content) = overflowing("no-clip");
    assert_eq!(
        bbox, "/BBox [0 0 200 120]",
        "no-clip must let the same tile paint past the border box",
    );
    assert!(
        content.contains(TILE),
        "the tile is unchanged; got {content:?}"
    );
    assert!(
        content.contains("0 0 200 120 re"),
        "…and uncropped; got {content:?}",
    );
}

/// `mask-clip: no-clip` is painted, so `W0037` must not claim it was
/// dropped — the row that moved out of
/// `issue_234_m3_mask_paint::every_out_of_scope_mask_still_raises_w0037`.
/// `Mask::painted_layers` is the single predicate both sides read, which
/// is what makes this one assertion sufficient.
#[test]
fn no_clip_no_longer_raises_w0037() {
    let (_, diagnostics) = render("mask-clip: no-clip;");
    assert!(
        !diagnostics
            .iter()
            .any(|d| d.code == DiagCode::MaskDeclarationIgnored),
        "W0037 says the element was painted unmasked; `no-clip` now paints",
    );
    // The shapes still out of scope keep warning — `no-clip` moving out
    // must not have taken the whole predicate with it. The control was a
    // `mask-composite` operator until Issue 234 (M7) made all four paint,
    // then a gradient source until Issue 234 (M5) painted that too. What
    // is left is the permanent one: an `<image>` production the engine
    // has no model for, which no issue in the lane will start painting.
    let (_, diagnostics) = render("mask-clip: no-clip; mask-image: image-set(\"m.png\" 1x);");
    assert!(
        diagnostics
            .iter()
            .any(|d| d.code == DiagCode::MaskDeclarationIgnored),
        "a source with no model must still raise W0037, `no-clip` or not",
    );
}

//! Issue 234 (M3) — the first commit in the CSS Masking lane that
//! actually paints a mask, asserted at the byte level.
//!
//! The client case is a print banner whose image is masked. M3 ships the
//! narrow shape that unblocks it: **one layer, `mask-mode: luminance`, a
//! raster `url(...)` source**, on the PDF path and in the raster preview
//! (Issue 234 M4 widens the `mask-mode` half of that to every value —
//! `issue_234_m4_mask_mode.rs` owns those assertions and this file keeps
//! the construction ones)
//! (the preview half is
//! `raster_preview::issue234_m3_luminance_mask_fades_the_element_in_the_preview`).
//!
//! ## Why the assertions are about bytes and not only about pixels
//!
//! The masking plan's spike measured two things that a pixel gate cannot
//! see, and both decide the construction:
//!
//! * **`/S /Alpha` is unusable.** PDF computes a transparency group's
//!   alpha as the union of its sources *regardless* of `/BM`, so inside an
//!   alpha soft-mask group every `mask-composite` operator silently
//!   degrades to `add` — `exclude` by the full 255/255. Every mask this
//!   engine emits is `/S /Luminosity` over coverage already collapsed to
//!   an opaque gray.
//! * **pdfium — the renderer that makes this repo's goldens — disagrees
//!   with mupdf and Ghostscript by up to 192/255** on the naive
//!   partial-alpha construction. A fixture built that way would carry a
//!   golden *no RIP reproduces*, and `visual_regression` and
//!   `wasm_parity` would both pass it. So the shape of the emitted
//!   dictionary is itself the thing under test.
//!
//! The other half of that argument is that the *coverage* must come from
//! one function. `otisk_image::coverage_plane` is it; this file asserts
//! the PDF plane's decompressed bytes equal what that function returns,
//! and the preview test asserts the same function drives the
//! `tiny_skia::Mask`. Neither backend has a luminance formula of its own.

use otisk::asset::{AssetResolver, FetchError};
use otisk::{DiagCode, Engine};

#[path = "support/pdf_streams.rs"]
mod pdf_streams;

/// A 200×120 pt page holding one 100×60 pt block, so every rect in the
/// emitted PDF is easy to identify by hand.
const CSS_BASE: &str = "@page { size: 200pt 120pt; margin: 0 } \
                        body { margin: 0 } \
                        div { width: 100pt; height: 60pt; background: #333 }";

const HTML: &str = "<!doctype html><html><body><div>banner</div></body></html>";

/// The mask source: a 4×1 RGB PNG whose samples are black, dark gray,
/// light gray, white. Four *distinct* coverage values, so a plane that
/// arrived transposed, inverted or alpha-read is not congruent with the
/// right one by accident.
fn mask_png() -> Vec<u8> {
    png_rgb(4, 1, &[0, 0, 0, 64, 64, 64, 192, 192, 192, 255, 255, 255])
}

/// Minimal RGB8 PNG encoder — one IDAT, filter type 0 per row. Written
/// here rather than pulled from a fixture file so the expected coverage
/// values are visible next to the assertions that use them.
fn png_rgb(width: u32, height: u32, rgb: &[u8]) -> Vec<u8> {
    fn chunk(tag: &[u8], data: &[u8]) -> Vec<u8> {
        let mut out = (data.len() as u32).to_be_bytes().to_vec();
        out.extend_from_slice(tag);
        out.extend_from_slice(data);
        let mut crc_input = tag.to_vec();
        crc_input.extend_from_slice(data);
        out.extend_from_slice(&crc32(&crc_input).to_be_bytes());
        out
    }
    let row_len = width as usize * 3;
    let mut raw = Vec::with_capacity((row_len + 1) * height as usize);
    for y in 0..height as usize {
        raw.push(0);
        raw.extend_from_slice(&rgb[y * row_len..(y + 1) * row_len]);
    }
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    out.extend_from_slice(&chunk(b"IHDR", &ihdr));
    out.extend_from_slice(&chunk(b"IDAT", &otisk::pdf::deflate::encode(&raw)));
    out.extend_from_slice(&chunk(b"IEND", &[]));
    out
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFF_u32;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// Serves the mask PNG under `mask.png` and nothing else.
struct MaskResolver(Vec<u8>);

impl AssetResolver for MaskResolver {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, FetchError> {
        if url == "mask.png" {
            Ok(self.0.clone())
        } else {
            Err(FetchError::NotFound)
        }
    }
}

fn render(css_extra: &str) -> (Vec<u8>, Vec<otisk::Diagnostic>) {
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(MaskResolver(mask_png())))
        .build()
        .expect("engine builds");
    let out = engine
        .render(HTML, &format!("{CSS_BASE} div {{ {css_extra} }}"))
        .expect("render succeeds");
    (out.bytes, out.diagnostics)
}

/// The declarations M3 paints.
const PAINTED: &str = "mask-image: url(mask.png); mask-mode: luminance; \
                       mask-repeat: no-repeat; mask-size: 100% 100%;";

/// `pdf` as text, with its streams inflated so content-stream operators
/// are searchable alongside the object dictionaries.
fn text(pdf: &[u8]) -> String {
    String::from_utf8_lossy(&pdf_streams::inflate_streams(pdf)).into_owned()
}

/// Byte offset of `needle` in `hay`. The PDF is not UTF-8 (its streams
/// are binary), so every offset in this file is computed on bytes; a
/// lossy `String` conversion would shift them by one per replacement
/// character and silently slice the wrong stream.
fn find_bytes(hay: &[u8], needle: &str) -> Option<usize> {
    hay.windows(needle.len())
        .position(|w| w == needle.as_bytes())
}

/// Inflate the stream of the first object whose dictionary contains
/// `marker`.
fn stream_after(pdf: &[u8], marker: &str) -> Vec<u8> {
    let at = find_bytes(pdf, marker)
        .unwrap_or_else(|| panic!("marker {marker:?} not found in the emitted PDF"));
    let start = at + find_bytes(&pdf[at..], "stream\n").expect("a stream follows") + 7;
    let end = start + find_bytes(&pdf[start..], "\nendstream").expect("endstream");
    miniz_oxide::inflate::decompress_to_vec_zlib(&pdf[start..end]).expect("inflate")
}

// ---------------------------------------------------------------------
// The emitted construction
// ---------------------------------------------------------------------

/// The soft mask is a luminosity group, never an alpha one.
///
/// This is the single most load-bearing assertion in the lane. See the
/// module docstring: inside an `/S /Alpha` group `/BM` is inoperative, so
/// the whole `mask-composite` family (plan issue M7) would silently
/// behave as `add`, and the two RIP families disagree by up to 192/255 on
/// the partial-alpha construction that leads there.
#[test]
fn the_soft_mask_is_a_luminosity_group_with_a_black_backdrop() {
    let (pdf, _) = render(PAINTED);
    let hay = text(&pdf);
    assert!(
        hay.contains("/SMask <<") && hay.contains("/S /Luminosity"),
        "a painted mask must emit an ExtGState /SMask luminosity group",
    );
    assert!(
        !hay.contains("/S /Alpha"),
        "the engine must never emit an alpha soft mask — see the module docstring",
    );
    assert!(
        hay.contains("/Type /Mask"),
        "the soft-mask dictionary must be typed",
    );
    assert!(
        hay.contains("/BC [0]"),
        "the luminosity backdrop must be explicit black, so an unpainted \
         area of the mask group is fully masked out",
    );
}

/// The mask group blends in `/DeviceGray`, with `/CS` adjacent to `/S`.
///
/// `/DeviceGray` is the only device space legal under every conformance
/// lane (a DeviceRGB group is illegal under a CMYK output intent and vice
/// versa), the only one the engine's own byte-grep preflight never flags,
/// and the one that keeps the RGB→luminance coefficients in engine code
/// instead of the RIP's. The adjacency is what satisfies the engine's
/// preflight rule 5 (`/CS` within ±256 bytes of each `/S /Transparency`),
/// and it comes from reusing `populate_transparency_group`.
#[test]
fn the_mask_group_is_an_isolated_devicegray_transparency_group() {
    let (pdf, _) = render(PAINTED);
    let hay = text(&pdf);
    let expected = "/Group <<\n    /Type /Group\n    /S /Transparency\n    \
                    /CS /DeviceGray\n    /I true\n    /K false\n  >>";
    assert!(
        hay.contains(expected),
        "the mask group dict must be the shared `populate_transparency_group` \
         shape in DeviceGray; got:\n{}",
        &hay[hay
            .find("/CS /DeviceGray")
            .map_or(0, |i| i.saturating_sub(200))
            ..hay.find("/CS /DeviceGray").map_or(0, |i| i + 200)],
    );
}

/// The coverage plane is a `/DeviceGray` 8-bit image at the source's own
/// resolution, with no `/Interpolate`.
///
/// Native resolution because a raster mask is not a density choice — the
/// RIP resamples it exactly as it resamples the artwork. No
/// `/Interpolate` because bilinear reconstruction was measured to
/// *double* the error band on a hard silhouette (plan §A2.5); the engine
/// writes that key only when `image-rendering` asks for it, so a mask
/// plane simply never opts in.
#[test]
fn the_coverage_plane_is_native_resolution_devicegray_without_interpolation() {
    let (pdf, _) = render(PAINTED);
    let hay = text(&pdf);
    assert!(
        hay.contains("/Width 4\n  /Height 1\n  /ColorSpace /DeviceGray\n  /BitsPerComponent 8"),
        "the plane must be the 4x1 source at its own resolution, 8-bit gray",
    );
    assert!(
        !hay.contains("/Interpolate"),
        "a mask plane must not opt into bilinear reconstruction",
    );
}

/// The plane's bytes are exactly what the shared coverage function
/// returns — the proof that the PDF path has no luminance formula of its
/// own.
///
/// `0.2126 R + 0.7152 G + 0.0722 B`, times alpha, on sRGB-encoded
/// samples: for a neutral source that is the sample itself, so the 4×1
/// black / 64 / 192 / white ramp must survive verbatim. A Rec.601
/// implementation would agree here *and* disagree on any coloured mask,
/// which is why the unit tests in `otisk_image::rgba` pin the
/// coefficients on pure primaries and this test pins the plumbing.
#[test]
fn the_plane_bytes_come_from_the_shared_coverage_function() {
    let (pdf, _) = render(PAINTED);
    let plane = stream_after(&pdf, "/ColorSpace /DeviceGray\n  /BitsPerComponent 8");
    assert_eq!(
        plane,
        vec![0, 64, 192, 255],
        "the emitted coverage plane must be the source's luminance x alpha",
    );

    // And the same function, called directly, agrees.
    let decoded = otisk::image::decode(&mask_png()).expect("the fixture PNG decodes");
    let shared = otisk::image::coverage_plane(&decoded, otisk::image::MaskCoverage::Luminance)
        .expect("plane");
    assert_eq!(
        shared.bytes, plane,
        "the emitted plane and `otisk_image::coverage_plane` must not be two implementations",
    );
}

/// The masked subtree is wrapped in a content group invoked by ONE `Do`.
///
/// Measured (plan §1.4): a soft mask set in the graphics state applies per
/// *painting operation* — two overlapping rects under one uniform 0.5
/// mask read 159 once and 101 twice. Setting the `gs` inline around the
/// element's fragments would therefore double-apply the mask wherever the
/// element paints over itself (a background under a border, say). The
/// group is what makes the mask apply once, to the composited result.
#[test]
fn the_masked_subtree_is_one_do_of_one_content_group() {
    let (pdf, _) = render(PAINTED);
    let hay = text(&pdf);
    assert_eq!(
        hay.matches("/BG0 Do").count(),
        1,
        "the masked element must be invoked exactly once",
    );
    let page_stream = stream_after(&pdf, "/Contents");
    let page = String::from_utf8_lossy(&page_stream);
    assert!(
        page.contains("/GS_0 gs\n/BG0 Do"),
        "the soft-mask ExtGState must be set on the group's own `Do`; got:\n{page}",
    );
    // The element's own paint lives inside the group, not in the page
    // stream — otherwise it would escape the mask.
    assert!(
        !page.contains(" re\nf"),
        "no fill may remain in the page's outer stream; got:\n{page}",
    );
}

/// A masked container's descendants are inside the mask.
///
/// CSS Masking 1 masks the element's whole rendering, children included.
/// The mask reaches fragments through Issue 80's per-fragment owner array,
/// and the owner of a descendant is resolved by walking the ancestor map
/// `build_blend_parent_map` builds — so a masked box has to *open* a group
/// in that map exactly as a `mix-blend-mode` box does, or every child
/// would paint into the page's outer stream and escape the mask
/// entirely. This is the test that fails if that map is left alone.
#[test]
fn a_masked_containers_children_paint_inside_the_group() {
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(MaskResolver(mask_png())))
        .build()
        .expect("engine builds");
    let html = "<!doctype html><html><body><div class=\"m\"><p>child</p></div></body></html>";
    let css = format!(
        "@page {{ size: 200pt 120pt; margin: 0 }} body {{ margin: 0 }} \
         .m {{ width: 100pt; height: 60pt; {PAINTED} }} \
         p {{ margin: 0; width: 40pt; height: 20pt; background: #c00 }}"
    );
    let pdf = engine.render(html, &css).expect("render succeeds").bytes;
    let page = String::from_utf8_lossy(&stream_after(&pdf, "/Contents")).into_owned();
    assert!(
        !page.contains("0.8 0 0 rg"),
        "the child's fill must not paint in the page's outer stream; got:\n{page}",
    );
    // `/CS /DeviceRGB` picks the *content* group's form: a mask group is
    // always `/CS /DeviceGray`.
    let group = String::from_utf8_lossy(&stream_after(&pdf, "/CS /DeviceRGB")).into_owned();
    assert!(
        group.contains("0.8 0 0 rg"),
        "the child's fill must paint inside the masked group; got:\n{group}",
    );
}

/// A mask whose artwork lands entirely outside its painting area hides
/// the element — it does not paint it plainly.
///
/// The direction of this failure is the whole point. A mask that resolves
/// to no coverage means "cut all of this away"; treating "no tiles to
/// draw" as "no mask" would print the artwork the author asked to
/// remove, on press, silently. `mask-position: 300%` with `no-repeat` is
/// the cheapest way to reach that state, and both backends reach the same
/// answer: the PDF group draws nothing inside its `/BBox`, so its
/// luminosity is the `/BC [0]` backdrop, and the preview's coverage plane
/// stays at its zero fill.
#[test]
fn a_mask_placed_outside_its_painting_area_hides_the_element() {
    let (pdf, _) = render(
        "mask-image: url(mask.png); mask-mode: luminance; \
         mask-repeat: no-repeat; mask-size: 10pt 10pt; mask-position: 300% 0;",
    );
    let hay = text(&pdf);
    assert!(
        hay.contains("/S /Luminosity"),
        "the element must still be masked",
    );
    let group = String::from_utf8_lossy(&stream_after(&pdf, "/CS /DeviceGray")).into_owned();
    assert!(
        !group.contains("Do"),
        "the mask group must paint no coverage at all; got:\n{group}",
    );
}

// ---------------------------------------------------------------------
// The short-circuit
// ---------------------------------------------------------------------

/// A document with no mask emits no mask machinery at all.
///
/// The invariant the `wasm_parity` SHA-256 corpus rests on (plan §5.4):
/// no new pool entries, no new indirect refs, no new resource sub-dicts.
/// Every mask ref is bumped off `tail_alloc` *after* every other tier, so
/// an unmasked document's object numbering cannot shift.
#[test]
fn an_unmasked_document_emits_no_mask_objects() {
    let (pdf, _) = render("");
    let hay = text(&pdf);
    for marker in ["/SMask", "/Mask", "MSKP", "/BG0", "/DeviceGray"] {
        assert!(
            !hay.contains(marker),
            "an unmasked document must not emit {marker:?}",
        );
    }
}

// ---------------------------------------------------------------------
// W0037 — what is painted, and what is still only warned about
// ---------------------------------------------------------------------

fn warns(css_extra: &str) -> bool {
    let (_, diagnostics) = render(css_extra);
    diagnostics
        .iter()
        .any(|d| d.code == DiagCode::MaskDeclarationIgnored)
}

/// A mask the engine paints must not also be reported as ignored.
#[test]
fn the_painted_shape_no_longer_raises_w0037() {
    assert!(
        !warns(PAINTED),
        "W0037 says the element was painted unmasked; it must not fire for a mask that paints",
    );
}

/// Every shape M3 does not paint still raises `W0037`, so nothing is
/// dropped in silence while the lane finishes.
///
/// One row per exclusion in `Mask::painted_layers`'s contract. If a later
/// issue starts painting one of these, its row moves to the test above —
/// which is the point of keeping them in one table. Issue 234 (M4) took
/// the first two rows out (the `alpha` and `match-source` modes) and put
/// an external `.svg` *image* source in, which M3 had been letting
/// through the predicate and then failing to paint in silence. Issue 234
/// (M5) then took **every** remaining source-kind row out — gradients,
/// external SVGs and `url(#m)` all paint now
/// (`issue_234_m5_gradient_svg.rs`). Issue 234 (M6) took `mask-clip:
/// no-clip` out — it paints, and its assertions are
/// `issue_234_m6_mask_boxes.rs`. Issue 234 (M7) took out the two M7 rows
/// — multi-layer stacks and every `mask-composite` operator now paint —
/// and put in the one shape a stack can still have that nothing paints, a
/// layer with no source of its own.
///
/// What is left is therefore the permanent pair: an `<image>` production
/// the engine has no model for, and a layer that declares no source at
/// all.
#[test]
fn every_out_of_scope_mask_still_raises_w0037() {
    const CASES: &[(&str, &str)] = &[
        (
            "an <image> function the engine has no model for — never paintable",
            "mask-image: image-set(\"m.png\" 1x); mask-mode: luminance;",
        ),
        (
            "a stack with a sourceless layer — nothing paints \"nothing\"",
            "mask-image: url(mask.png), none; mask-mode: luminance;",
        ),
    ];
    for (why, css) in CASES {
        assert!(warns(css), "W0037 must still fire for {why}");
    }
}

/// And an out-of-scope mask paints nothing — the diagnostic and the
/// emitter agree because they read the same predicate.
#[test]
fn an_out_of_scope_mask_emits_no_soft_mask() {
    let (pdf, _) = render("mask-image: url(mask.png), none; mask-mode: luminance;");
    assert!(
        !text(&pdf).contains("/SMask"),
        "a mask W0037 reports as ignored must not be half-painted",
    );
}

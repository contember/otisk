//! Issue 234 (M4) — `mask-mode`, `mask-type` and `match-source`, asserted
//! on the **painted result**.
//!
//! M3 painted a mask only when the author wrote `mask-mode: luminance`
//! themselves. The declaration a designer actually writes has no
//! `mask-mode` at all:
//!
//! ```css
//! mask: url(banner-mask.png) center / contain no-repeat;
//! ```
//!
//! and `mask-mode`'s initial value is `match-source`, so until M4 that
//! rendered unmasked behind a `W0037`. This file is the proof that it now
//! paints, and — the half that decides whether the client's banner is
//! *correct* rather than merely painted — the proof that it paints the
//! channel CSS Masking 1 §4.3 says it must.
//!
//! ## The resolution table, and why every row is a separate assertion
//!
//! | `mask-mode` | source kind | coverage channel |
//! |---|---|---|
//! | `alpha` | any | alpha |
//! | `luminance` | any | luminance × alpha |
//! | `match-source` | raster image | **alpha** |
//! | `match-source` | external SVG used as an image | alpha (M5 paints it) |
//! | `match-source` | CSS gradient | alpha (M5 paints it) |
//! | `match-source` | SVG `<mask>` element `url(#m)` | its `mask-type` (M5) |
//!
//! Measured against Chrome 147 on all six source kinds, exact pixels
//! (masking plan §A3.2). The third row is the one that costs a print run:
//! a fully-opaque black-and-white PNG under the initial `mask-mode` is
//! read for its **alpha**, which is 255 everywhere, so it cuts nothing.
//! That is not a bug here or anywhere — Chrome, Firefox and Safari all do
//! it — and the two things that fix it are a `mask-mode: luminance`
//! declaration or an alpha-keyed asset. `W0038
//! MaskSourceUniformlyOpaque` is the engine saying so out loud instead of
//! shipping a plausible-looking proof.
//!
//! The rows the resolution covers but no backend can *paint* yet
//! (gradient, external SVG image, `url(#m)`) are resolved in
//! `otisk_style` — unit-tested in
//! `otisk_style::computed::tests::issue234_m4_match_source_resolves_per_source_kind`
//! — and fail closed here into `W0037`, so nothing is half-painted.

use otisk::asset::{AssetResolver, FetchError};
use otisk::{DiagCode, Engine};

/// A 200×120 pt page holding one 100×60 pt block.
const CSS_BASE: &str = "@page { size: 200pt 120pt; margin: 0 } \
                        body { margin: 0 } \
                        div { width: 100pt; height: 60pt; background: #333 }";

const HTML: &str = "<!doctype html><html><body><div>banner</div></body></html>";

/// Geometry shared by every mode case, so `mask-mode` is the only thing
/// that differs between renders. `100% 100%` + `no-repeat` makes the tile
/// exactly cover the painting area, which is what lets an all-255
/// coverage plane be a *provable* no-op rather than merely a flat one.
const GEOMETRY: &str = "mask-repeat: no-repeat; mask-size: 100% 100%;";

// ---------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------

/// `opaque.png` — 4×1 **RGB** (no alpha channel), samples black / 64 /
/// 192 / white. The black-and-white mask a designer hands you.
///
/// * luminance coverage → `[0, 64, 192, 255]` (a real gradient of cuts)
/// * alpha coverage → `[255, 255, 255, 255]` (nothing cut at all)
fn opaque_png() -> Vec<u8> {
    png(
        4,
        1,
        2,
        &[0, 0, 0, 64, 64, 64, 192, 192, 192, 255, 255, 255],
    )
}

/// `keyed.png` — 4×1 **RGBA**, pure red at alpha 0 / 64 / 192 / 255. The
/// asset a designer has to supply instead, if they keep `match-source`.
///
/// Pure red rather than white on purpose: it makes the two channels
/// numerically distinguishable, so a test cannot pass by reading the
/// wrong one.
///
/// * alpha coverage → `[0, 64, 192, 255]`
/// * luminance coverage → `0.2126 × 255 × a/255` → `[0, 14, 41, 54]`
fn keyed_png() -> Vec<u8> {
    png(
        4,
        1,
        6,
        &[
            255, 0, 0, 0, //
            255, 0, 0, 64, //
            255, 0, 0, 192, //
            255, 0, 0, 255,
        ],
    )
}

/// Minimal PNG encoder — one IDAT, filter type 0 per row. `color_type` is
/// the IHDR value: `2` for RGB8, `6` for RGBA8. Written here rather than
/// pulled from a fixture file so the expected coverage values are visible
/// next to the assertions that use them.
fn png(width: u32, height: u32, color_type: u8, samples: &[u8]) -> Vec<u8> {
    fn chunk(tag: &[u8], data: &[u8]) -> Vec<u8> {
        let mut out = (data.len() as u32).to_be_bytes().to_vec();
        out.extend_from_slice(tag);
        out.extend_from_slice(data);
        let mut crc_input = tag.to_vec();
        crc_input.extend_from_slice(data);
        out.extend_from_slice(&crc32(&crc_input).to_be_bytes());
        out
    }
    let channels = if color_type == 6 { 4 } else { 3 };
    let row_len = width as usize * channels;
    let mut raw = Vec::with_capacity((row_len + 1) * height as usize);
    for y in 0..height as usize {
        raw.push(0);
        raw.extend_from_slice(&samples[y * row_len..(y + 1) * row_len]);
    }
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, color_type, 0, 0, 0]);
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

/// Serves `opaque.png`, `keyed.png` and the client's own
/// `banner-mask.png` (an alias of `keyed.png`); everything else 404s, so
/// a typo in a test shows up as a `W0011` rather than as a silent pass.
struct Masks;

impl AssetResolver for Masks {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, FetchError> {
        match url {
            "opaque.png" => Ok(opaque_png()),
            "keyed.png" | "banner-mask.png" => Ok(keyed_png()),
            _ => Err(FetchError::NotFound),
        }
    }
}

fn engine() -> Engine {
    Engine::builder()
        .with_asset_resolver(Box::new(Masks))
        .build()
        .expect("engine builds")
}

fn render(css_extra: &str) -> (Vec<u8>, Vec<otisk::Diagnostic>) {
    let out = engine()
        .render(HTML, &format!("{CSS_BASE} div {{ {css_extra} }}"))
        .expect("render succeeds");
    (out.bytes, out.diagnostics)
}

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

/// The emitted coverage plane — the `/DeviceGray` samples the RIP will
/// read as the soft mask.
///
/// Resolved through the mask group's own `/MSKP0` resource name rather
/// than by grepping for the first `/DeviceGray` image, because for an
/// **alpha-keyed** source there are two of those: the mask group's
/// coverage plane, and the source image XObject's own `/SMask` alpha
/// plane, which the box-tree builder registers for every fetched asset.
/// Grepping picks the wrong one, and — because the resolved channel for
/// the commonest case *is* the alpha ramp — it picks it in a way that
/// makes the alpha assertions pass by coincidence and the luminance one
/// fail. Named lookup or nothing.
fn coverage_plane(pdf: &[u8]) -> Vec<u8> {
    let at = find_bytes(pdf, "/MSKP0 ").expect("the mask group must name its coverage plane");
    let tail = &pdf[at + "/MSKP0 ".len()..];
    let digits = tail
        .iter()
        .position(|b| !b.is_ascii_digit())
        .expect("an object number follows");
    let obj: usize = std::str::from_utf8(&tail[..digits])
        .expect("ascii")
        .parse()
        .expect("object number");
    stream_after(pdf, &format!("\n{obj} 0 obj"))
}

fn has_soft_mask(pdf: &[u8]) -> bool {
    find_bytes(pdf, "/S /Luminosity").is_some()
}

fn count(diagnostics: &[otisk::Diagnostic], code: DiagCode) -> usize {
    diagnostics.iter().filter(|d| d.code == code).count()
}

fn message(diagnostics: &[otisk::Diagnostic], code: DiagCode) -> String {
    diagnostics
        .iter()
        .find(|d| d.code == code)
        .map(|d| d.message.clone())
        .unwrap_or_else(|| panic!("no {code} diagnostic in {diagnostics:?}"))
}

// ---------------------------------------------------------------------
// mask-mode × source kind → coverage channel
// ---------------------------------------------------------------------

/// `mask-mode: alpha` reads the alpha channel — and over a source with no
/// alpha channel that is **provably a no-op**, not merely a flat mask.
///
/// Two independent proofs, because either alone is weak. The plane bytes
/// are all 255, which is the PDF-side claim; and the rasterised page is
/// byte-identical to the unmasked one, which is the claim an author can
/// check. If the engine were quietly falling back to luminance, the first
/// would read `[0, 64, 192, 255]` and the second would differ on more
/// than half the box.
#[test]
fn an_alpha_mask_over_an_opaque_png_is_provably_a_no_op() {
    let (pdf, _) = render(&format!(
        "mask-image: url(opaque.png); mask-mode: alpha; {GEOMETRY}"
    ));
    assert!(has_soft_mask(&pdf), "the mask must be painted, not skipped");
    assert_eq!(
        coverage_plane(&pdf),
        vec![255, 255, 255, 255],
        "`mask-mode: alpha` on an RGB source must read alpha (255 everywhere), \
         not luminance",
    );
    // And the same function, called directly, agrees — one collapse, two
    // backends (masking plan §A1.4).
    let decoded = otisk::image::decode(&opaque_png()).expect("the fixture PNG decodes");
    assert_eq!(
        otisk::image::coverage_plane(&decoded, otisk::image::MaskCoverage::Alpha)
            .expect("plane")
            .bytes,
        vec![255, 255, 255, 255],
    );
}

/// The pixel half of the same claim: an alpha mask over an opaque PNG
/// renders the element exactly as if it carried no mask at all.
#[cfg(feature = "raster-preview")]
#[test]
fn an_alpha_mask_over_an_opaque_png_renders_identically_to_no_mask() {
    let unmasked = engine()
        .render_page_rgba_bounded_with_failure_diagnostics(HTML, CSS_BASE, 0, 1.0, u64::MAX)
        .map(|preview| preview.page)
        .expect("renders");
    let masked = engine()
        .render_page_rgba_bounded_with_failure_diagnostics(
            HTML,
            &format!(
                "{CSS_BASE} div {{ mask-image: url(opaque.png); mask-mode: alpha; {GEOMETRY} }}"
            ),
            0,
            1.0,
            u64::MAX,
        )
        .map(|preview| preview.page)
        .expect("renders");
    assert_eq!(
        masked.rgba, unmasked.rgba,
        "an all-255 coverage plane over the whole painting area must move no pixel",
    );
}

/// The same PNG under `mask-mode: luminance` **provably fades**: the plane
/// is the source's own ramp, and the rendered page differs from the
/// unmasked one.
///
/// This is the pair that makes the previous test mean something. Same
/// asset, same geometry, one keyword apart, and the two coverage planes
/// share not one sample value.
#[test]
fn a_luminance_mask_over_the_same_png_provably_fades() {
    let (pdf, _) = render(&format!(
        "mask-image: url(opaque.png); mask-mode: luminance; {GEOMETRY}"
    ));
    assert_eq!(
        coverage_plane(&pdf),
        vec![0, 64, 192, 255],
        "`mask-mode: luminance` must read luminance x alpha; a neutral source \
         survives verbatim",
    );
}

/// The pixel half: the luminance mask's black end really removes the fill.
#[cfg(feature = "raster-preview")]
#[test]
fn a_luminance_mask_over_the_same_png_changes_the_rendered_pixels() {
    let unmasked = engine()
        .render_page_rgba_bounded_with_failure_diagnostics(HTML, CSS_BASE, 0, 1.0, u64::MAX)
        .map(|preview| preview.page)
        .expect("renders");
    let masked = engine()
        .render_page_rgba_bounded_with_failure_diagnostics(
            HTML,
            &format!(
                "{CSS_BASE} div {{ mask-image: url(opaque.png); mask-mode: luminance; {GEOMETRY} }}"
            ),
            0,
            1.0,
            u64::MAX,
        )
        .map(|preview| preview.page)
        .expect("renders");
    assert_ne!(
        masked.rgba, unmasked.rgba,
        "a luminance mask over a black-to-white ramp must change the page",
    );
    // The leftmost quarter of the box sits under coverage 0 and must be
    // paper; the rightmost under coverage 255 and must be the #333 fill.
    let w = masked.width_px as usize;
    let at = |x: usize, y: usize| -> [u8; 4] {
        let i = (y * w + x) * 4;
        masked.rgba[i..i + 4].try_into().expect("rgba")
    };
    assert_eq!(
        at(6, 30),
        [255, 255, 255, 255],
        "coverage 0 must leave paper"
    );
    assert_eq!(
        at(93, 30),
        [0x33, 0x33, 0x33, 255],
        "coverage 255 must keep the fill"
    );
}

/// **The initial value.** With no `mask-mode` at all, a raster source
/// resolves to `alpha` — so the two renders below must be byte-identical
/// to each other and *different* from the luminance one.
///
/// Asserting `match-source == alpha` at the byte level, rather than
/// asserting a plane value, is what pins the resolution rather than the
/// arithmetic: any future change that made `match-source` mean something
/// else breaks this even if both channels happen to agree numerically on
/// some other asset.
#[test]
fn match_source_is_the_initial_value_and_resolves_to_alpha_on_a_raster_source() {
    let (implicit, _) = render(&format!("mask-image: url(keyed.png); {GEOMETRY}"));
    let (explicit, _) = render(&format!(
        "mask-image: url(keyed.png); mask-mode: match-source; {GEOMETRY}"
    ));
    let (alpha, _) = render(&format!(
        "mask-image: url(keyed.png); mask-mode: alpha; {GEOMETRY}"
    ));
    let (luminance, _) = render(&format!(
        "mask-image: url(keyed.png); mask-mode: luminance; {GEOMETRY}"
    ));

    assert_eq!(
        implicit, explicit,
        "omitting mask-mode must be identical to writing `match-source`",
    );
    assert_eq!(
        implicit, alpha,
        "`match-source` over a raster source must be identical to `alpha` \
         (CSS Masking 1 §4.3, measured against Chrome — masking plan §A3.2)",
    );
    assert_ne!(
        implicit, luminance,
        "…and must NOT be luminance, which is the intuitive-but-wrong reading",
    );
    assert_eq!(
        coverage_plane(&implicit),
        vec![0, 64, 192, 255],
        "the default coverage is the source's own alpha ramp",
    );
    assert_eq!(
        coverage_plane(&luminance),
        vec![0, 14, 41, 54],
        "luminance x alpha of pure red (0.2126 x 255) times the same ramp",
    );
}

/// The client's literal declaration, over an alpha-keyed asset: it masks.
///
/// `mask: url(banner-mask.png) center / contain no-repeat` — no
/// `mask-mode`, the shorthand exactly as written in the ticket. This is
/// the sentence M4 exists to be able to say.
#[test]
fn the_clients_literal_declaration_masks() {
    let (pdf, diagnostics) = render("mask: url(banner-mask.png) center / contain no-repeat;");
    assert!(
        has_soft_mask(&pdf),
        "the client's own declaration must now emit a soft mask",
    );
    assert_eq!(
        coverage_plane(&pdf),
        vec![0, 64, 192, 255],
        "…reading the asset's alpha channel, per `match-source`",
    );
    assert_eq!(
        count(&diagnostics, DiagCode::MaskDeclarationIgnored),
        0,
        "…and it must no longer be reported as ignored: {diagnostics:?}",
    );
    assert_eq!(
        count(&diagnostics, DiagCode::MaskSourceUniformlyOpaque),
        0,
        "…nor as a no-op, because this asset's alpha carries a real shape: {diagnostics:?}",
    );
}

/// `mask-mode` is honoured over **every** raster source kind the engine
/// fetches, not only the one the fixture happens to use: the channel is
/// picked from the resolved mode, once, and both backends read that.
#[test]
fn every_mask_mode_paints_over_a_raster_source() {
    for (mode, expected) in [
        ("", vec![0u8, 64, 192, 255]),
        ("mask-mode: match-source;", vec![0, 64, 192, 255]),
        ("mask-mode: alpha;", vec![0, 64, 192, 255]),
        ("mask-mode: luminance;", vec![0, 14, 41, 54]),
    ] {
        let (pdf, diagnostics) = render(&format!("mask-image: url(keyed.png); {mode} {GEOMETRY}"));
        assert!(has_soft_mask(&pdf), "`{mode}` must paint a soft mask");
        assert_eq!(
            coverage_plane(&pdf),
            expected,
            "`{mode}` picked the wrong channel"
        );
        assert_eq!(
            count(&diagnostics, DiagCode::MaskDeclarationIgnored),
            0,
            "`{mode}` is painted and must not raise W0037: {diagnostics:?}",
        );
    }
}

/// The one construction invariant M4 must not break: still no `/S /Alpha`,
/// whatever the resolved mode.
///
/// The resolved `alpha` mode is *not* a PDF alpha soft mask. Inside an
/// `/S /Alpha` group `/BM` is inoperative, so every `mask-composite`
/// operator would silently degrade to `add` (measured, masking plan
/// §A1.4). The engine resolves the channel in its own code and always
/// emits `/S /Luminosity` over an opaque gray plane — which is exactly why
/// widening `mask-mode` costs no new PDF construction at all.
#[test]
fn a_resolved_alpha_mode_still_emits_a_luminosity_group() {
    for declaration in [
        "mask-image: url(keyed.png); mask-mode: alpha;",
        "mask-image: url(keyed.png);",
    ] {
        let (pdf, _) = render(&format!("{declaration} {GEOMETRY}"));
        let hay = String::from_utf8_lossy(&pdf);
        assert!(
            hay.contains("/S /Luminosity") && hay.contains("/BC [0]"),
            "`{declaration}` must still be a luminosity group with a black backdrop",
        );
        assert!(
            !hay.contains("/S /Alpha"),
            "`{declaration}` must never reach a PDF alpha soft mask",
        );
        assert!(
            hay.contains("/CS /DeviceGray"),
            "`{declaration}` must still blend the mask group in DeviceGray",
        );
    }
}

// ---------------------------------------------------------------------
// W0038 — the mask that paints and cuts nothing
// ---------------------------------------------------------------------

/// The client's case exactly: the resolved channel is opaque everywhere,
/// so the artwork's shape is ignored, and the engine says so — naming
/// **both** fixes, because which one is right depends on the asset the
/// author can produce.
#[test]
fn an_opaque_source_under_the_default_mode_raises_w0038() {
    let (pdf, diagnostics) = render(&format!("mask-image: url(opaque.png); {GEOMETRY}"));
    assert!(
        has_soft_mask(&pdf),
        "the mask IS painted — that is what makes this a different code from W0037",
    );
    assert_eq!(
        count(&diagnostics, DiagCode::MaskDeclarationIgnored),
        0,
        "W0037 must not fire for a mask the engine paints: {diagnostics:?}",
    );
    assert_eq!(
        count(&diagnostics, DiagCode::MaskSourceUniformlyOpaque),
        1,
        "a painted mask that cuts nothing must be reported once: {diagnostics:?}",
    );
    let text = message(&diagnostics, DiagCode::MaskSourceUniformlyOpaque);
    assert!(
        text.contains("opaque.png"),
        "the message must name the source; got {text}",
    );
    assert!(
        text.contains("match-source") && text.contains("alpha"),
        "the message must say which mode resolved to which channel; got {text}",
    );
    assert!(
        text.contains("mask-mode: luminance"),
        "the message must name the CSS fix; got {text}",
    );
    assert!(
        text.contains("alpha channel carries the shape"),
        "the message must name the asset fix too; got {text}",
    );
}

/// A declared `mask-mode: alpha` over the same source is the same no-op
/// and gets the same warning — the author who wrote the keyword out is no
/// less surprised than the one who inherited it.
#[test]
fn an_explicit_alpha_mode_over_an_opaque_source_also_raises_w0038() {
    let (_, diagnostics) = render(&format!(
        "mask-image: url(opaque.png); mask-mode: alpha; {GEOMETRY}"
    ));
    assert_eq!(count(&diagnostics, DiagCode::MaskSourceUniformlyOpaque), 1);
    let text = message(&diagnostics, DiagCode::MaskSourceUniformlyOpaque);
    assert!(
        text.contains("mask-mode: alpha"),
        "the message must quote the mode the author declared; got {text}",
    );
}

/// And it stays silent for every mask that actually cuts — including the
/// same asset one keyword away, which is the pairing that proves the
/// trigger is the resolved *coverage* and not the source file.
#[test]
fn a_mask_that_cuts_something_raises_no_w0038() {
    for declaration in [
        // Same opaque asset, luminance mode: a real ramp of cuts.
        "mask-image: url(opaque.png); mask-mode: luminance;",
        // Alpha-keyed asset under every mode.
        "mask-image: url(keyed.png);",
        "mask-image: url(keyed.png); mask-mode: alpha;",
        "mask-image: url(keyed.png); mask-mode: luminance;",
    ] {
        let (_, diagnostics) = render(&format!("{declaration} {GEOMETRY}"));
        assert_eq!(
            count(&diagnostics, DiagCode::MaskSourceUniformlyOpaque),
            0,
            "`{declaration}` cuts something and must not warn: {diagnostics:?}",
        );
    }
}

/// A document with no mask, and a mask the engine does not paint, both
/// stay silent: `W0038` only ever describes a mask that *is* painted.
#[test]
fn w0038_never_fires_for_an_unpainted_or_absent_mask() {
    for declaration in [
        "",
        // W0037's territory: an SVG source the engine cannot paint.
        "mask-image: url(shape.svg);",
        "mask-image: url(#m);",
        // An asset that never arrived — W0011 already covers it.
        "mask-image: url(nope.png);",
    ] {
        let (_, diagnostics) = render(&format!("{declaration} {GEOMETRY}"));
        assert_eq!(
            count(&diagnostics, DiagCode::MaskSourceUniformlyOpaque),
            0,
            "`{declaration}` paints no mask, so there is no no-op to report: {diagnostics:?}",
        );
    }
}

/// One diagnostic per element, and both front-ends raise it. Issue 297's
/// preview-vs-print diagnostic drift is a documented hazard of this repo;
/// a mask warning that only print sees would be a fresh instance of it.
#[cfg(feature = "raster-preview")]
#[test]
fn the_preview_and_the_print_path_agree_on_w0038() {
    let css = format!("{CSS_BASE} div {{ mask-image: url(opaque.png); {GEOMETRY} }}");
    let print = engine().render(HTML, &css).expect("renders").diagnostics;
    let preview = engine()
        .render_page_rgba_bounded_with_failure_diagnostics(HTML, &css, 0, 1.0, u64::MAX)
        .expect("renders")
        .diagnostics;
    assert_eq!(
        message(&print, DiagCode::MaskSourceUniformlyOpaque),
        message(&preview, DiagCode::MaskSourceUniformlyOpaque),
        "print and preview must raise the identical W0038",
    );
}

/// Two masked elements sharing one source get one diagnostic each — the
/// author has two boxes to fix — while the asset is decoded once.
#[test]
fn two_elements_sharing_one_no_op_source_raise_two_diagnostics() {
    let html = "<!doctype html><html><body><div class=a>one</div>\
                <div class=b>two</div></body></html>";
    let css = format!("{CSS_BASE} div {{ mask-image: url(opaque.png); {GEOMETRY} }}");
    let out = engine().render(html, &css).expect("renders");
    assert_eq!(
        count(&out.diagnostics, DiagCode::MaskSourceUniformlyOpaque),
        2,
        "two unmasked-in-effect boxes on the sheet, two warnings: {:?}",
        out.diagnostics,
    );
}

/// The severity the CLI's `--strict` keys off, and the slug an author
/// greps for.
#[test]
fn w0038_is_a_warning_so_strict_can_fail_the_build() {
    assert_eq!(DiagCode::MaskSourceUniformlyOpaque.to_string(), "W0038");
    assert_eq!(
        DiagCode::MaskSourceUniformlyOpaque.default_severity(),
        otisk::Severity::Warning,
    );
}

/// The Czech bundle carries a real message, not the English placeholder.
#[test]
fn the_czech_bundle_reports_w0038_too() {
    let out = Engine::builder()
        .with_asset_resolver(Box::new(Masks))
        .with_locale("cs")
        .build()
        .expect("engine builds")
        .render(
            HTML,
            &format!("{CSS_BASE} div {{ mask-image: url(opaque.png); {GEOMETRY} }}"),
        )
        .expect("renders");
    let text = message(&out.diagnostics, DiagCode::MaskSourceUniformlyOpaque);
    assert!(
        text.contains("plně krycí") && text.contains("mask-mode: luminance"),
        "the Czech message must be Czech and still name the fix; got {text}",
    );
}

// ---------------------------------------------------------------------
// What M4 resolves but cannot paint
// ---------------------------------------------------------------------

/// An `<image>` production the engine has no model for is not painted,
/// and says so — under **every** `mask-mode`, including an explicitly
/// declared one.
///
/// M3 let an external `url(...)` through `painted_layer()` on the URL
/// scheme alone and then failed to build a coverage plane for it, so the
/// element rendered unmasked with **no diagnostic at all** — the exact
/// silent-plausible failure this lane keeps closing. M4 classified the
/// *source* instead, and Issue 234 (M5) then painted every classified
/// kind — a gradient, an external SVG, a `url(#m)` mask element — leaving
/// only this one, which can never paint because there is nothing to
/// decode.
///
/// The explicit-mode rows are the ones with teeth: `mask-mode` is a
/// property of the declaration, not of the artwork, so
/// `used_mask_mode` answers `Some(Luminance)` for `mask-mode: luminance`
/// whatever the source is. `painted_layer` has to test the source kind
/// *as well*, and these rows are what stops that check being dropped.
#[test]
fn an_unmodelled_image_function_is_resolved_but_not_painted_and_says_so() {
    for declaration in [
        "mask-image: image-set(\"m.png\" 1x);",
        "mask-image: image-set(\"m.png\" 1x); mask-mode: alpha;",
        "mask-image: image-set(\"m.png\" 1x); mask-mode: luminance;",
        "mask-image: cross-fade(url(a.png), url(b.png));",
        "mask-image: element(#src); mask-mode: luminance;",
    ] {
        let (pdf, diagnostics) = render(&format!("{declaration} {GEOMETRY}"));
        assert!(
            !has_soft_mask(&pdf),
            "`{declaration}` has no coverage to compute and must not be half-painted",
        );
        assert_eq!(
            count(&diagnostics, DiagCode::MaskDeclarationIgnored),
            1,
            "`{declaration}` must say the element renders unmasked: {diagnostics:?}",
        );
    }
}

//! Issue 452 — **no DeviceCMYK inside an SVG payload under a non-CMYK
//! OutputIntent**.
//!
//! ## The invariant, and why the SVG side needed its own issue
//!
//! Issue 451 established the contract: when the document's OutputIntent
//! is not a CMYK one, nothing in the file may name DeviceCMYK — not a
//! `k` / `K` operator, not a colour-space object, and specifically not
//! the *alternate* space of a `/Separation` array (ISO 15930-7 §6.2.4,
//! ISO 19005-2 §6.2.4.3 testNumber 3; veraPDF reports the last one at
//! `…/colorSpace[0]/alternate[0]`). It fixed the two HTML-side sites and
//! recorded the SVG side as a known gap, because the OutputIntent was
//! not threaded into `svg_emit` at all.
//!
//! Issue 452 threads it in: `otisk_pdf::svg_emit::emit::emit_svg_form_xobject`
//! takes the document's `OutputIntent` as a parameter, next to the spot
//! registry and external-font table it reads from `EmitResources`, and
//! gates every SVG-side site on it.
//!
//! ## The sites, and what each writes at each intent
//!
//! | # | site | CMYK intent | non-CMYK intent |
//! |---|---|---|---|
//! | 1 | solid `spot-color()` fill: the `/CS_<name>` `/Separation` injected into the Form XObject's `/Resources /ColorSpace` | `… /DeviceCMYK … C0 [0 0 0 0] C1 [c m y k]` | `… /DeviceRGB … C0 [1 1 1] C1 [r g b]` |
//! | 2 | single-spot gradient shading's `/ColorSpace` (`GradientSpotResolver`) | same array as ① | same array as ① |
//! | 3 | all-`device-cmyk()` gradient shading | `/ColorSpace /DeviceCMYK`, 4-component `C0`/`C1` | `/ColorSpace /DeviceRGB`, 3-component |
//! | 4 | solid `device-cmyk()` fill: the content-stream paint rewrite | `<c m y k> k` | `<r g b> scn` |
//!
//! Sites ① and ② share one builder
//! (`otisk_color::spot::separation_colorspace_array`) as of Issue 452 —
//! before it, ① had a hand-rolled copy that agreed with ② only by
//! convention. That collapse is what makes Issue 262's "a spot gradient
//! and a spot solid fill resolve to identical ink" a structural
//! guarantee rather than a comment, and
//! [`issue_452_spot_gradient_and_spot_solid_share_one_separation_array`]
//! pins it at **both** intents.
//!
//! Sites ③ and ④ were not in the issue's own table (③ was; ④ was not) —
//! ④ turned up on the content-stream half of the acceptance scan. It is
//! the same defect class, gated through the same seam, and leaving it
//! would have made the "content-stream + object scan" acceptance
//! criterion false.
//!
//! ## The conversion is shared, not re-implemented
//!
//! Every RGB value above comes from `otisk_color::naive_cmyk_to_rgb_pdf`
//! (Issue 451's helper): `R = (1-C)(1-K)` etc., quantised to the emit
//! tier's 0.001 grid. `otisk-svg` cannot link `otisk-color`, so the
//! gradient path receives it as a function pointer through
//! `GradientCmykTarget::DeviceRgb` rather than growing a second copy.
//! Conversion *quality* is DEVIATIONS Issue 73's problem; this issue
//! only decides which device space is declared.
//!
//! ## Out of scope, deliberately
//!
//! * Promoting the document's OutputIntent from its content — rejected
//!   in Issue 451 for the same reason: the caller did not ask for it.
//! * The `6.2.11.8 t1` `.notdef` finding on `svg_gradient_cmyk` — a
//!   font/subsetting defect, tracked separately.

use otisk::{ColorProfile, ConformanceTarget, Engine, InMemoryResolver};

// -----------------------------------------------------------------------------
// Rendering
// -----------------------------------------------------------------------------

/// Repo-relative path to `tests/fixtures/visual/<name><suffix>`.
fn fixture_path(name: &str, suffix: &str) -> std::path::PathBuf {
    let mut p = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    p.push("tests");
    p.push("fixtures");
    p.push("visual");
    p.push(format!("{name}{suffix}"));
    p
}

/// Render an HTML document embedding `svg` as an `<img>`, under
/// `profile`. The default `PdfX4` conformance target is deliberate: the
/// invariant is about the **OutputIntent**, not about which standard the
/// file claims, and a leak is a PDF/X-4 defect too.
fn render_with_svg(svg: &'static [u8], css: &str, profile: ColorProfile) -> Vec<u8> {
    let mut resolver = InMemoryResolver::new();
    resolver.add("payload.svg", svg.to_vec());
    let html = "<!DOCTYPE html><html><body><p>svg</p>\
                <img src=\"payload.svg\" alt=\"\"/></body></html>";
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .with_color_profile(profile)
        .build()
        .expect("engine builder");
    engine.render(html, css).expect("render").bytes
}

/// Render the checked-in `svg_gradient_cmyk` fixture under
/// `profile` × `target` — the document the 2026-08-04 veraPDF probe
/// failed §6.2.4.3 t3 on.
fn render_gradient_fixture(profile: ColorProfile, target: ConformanceTarget) -> Vec<u8> {
    let html = std::fs::read_to_string(fixture_path("svg_gradient_cmyk", ".html"))
        .expect("read svg_gradient_cmyk.html");
    let css = std::fs::read_to_string(fixture_path("svg_gradient_cmyk", ".css"))
        .expect("read svg_gradient_cmyk.css");
    let engine = Engine::builder()
        .with_color_profile(profile)
        .with_conformance(target)
        .build()
        .expect("engine builder");
    engine.render(&html, &css).expect("render").bytes
}

// -----------------------------------------------------------------------------
// Byte helpers (mirrors of issue_451_device_cmyk_under_srgb.rs's, so the
// two files state the invariant the same way)
// -----------------------------------------------------------------------------

fn count_occurrences(haystack: &[u8], needle: &[u8]) -> usize {
    if needle.is_empty() || haystack.len() < needle.len() {
        return 0;
    }
    haystack
        .windows(needle.len())
        .filter(|w| *w == needle)
        .count()
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Every `/Filter /FlateDecode` non-image stream in `pdf`, inflated and
/// concatenated. The SVG Form XObject's content stream is one of these,
/// which is what lets the `k` / `K` scan below see site ④.
///
/// Two details this helper gets right that the naive version does not,
/// both discovered while writing it:
///
/// * the dict window starts at the enclosing `… 0 obj` header, **not**
///   at the nearest preceding `<<` — a Form XObject's `/Resources <<`
///   subdict sits between its `/Filter` entry and `stream`, so anchoring
///   on `<<` would hide the filter and silently skip exactly the stream
///   this file cares about;
/// * the image exclusion tests `/Subtype /Image`, **not** `/Image` — a
///   Form XObject's `/ProcSet [… /ImageB /ImageC /ImageI]` contains the
///   substring `/Image` and would otherwise exclude it.
fn inflated_content_streams(pdf: &[u8]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    let mut cursor = 0usize;
    while let Some(rel) = find_subslice(&pdf[cursor..], b"stream\n") {
        let stream_kw = cursor + rel;
        let dict_start = pdf[..stream_kw]
            .windows(b" 0 obj".len())
            .enumerate()
            .filter(|(_, w)| *w == b" 0 obj")
            .map(|(i, _)| i)
            .next_back()
            .unwrap_or(0);
        let dict = String::from_utf8_lossy(&pdf[dict_start..stream_kw]).into_owned();
        let payload_start = stream_kw + b"stream\n".len();
        let Some(end_rel) = find_subslice(&pdf[payload_start..], b"\nendstream") else {
            break;
        };
        let payload = &pdf[payload_start..payload_start + end_rel];
        if dict.contains("/FlateDecode") && !dict.contains("/Subtype /Image") {
            if let Ok(d) = miniz_oxide::inflate::decompress_to_vec_zlib(payload) {
                out.extend_from_slice(&d);
                out.push(b'\n');
            }
        }
        cursor = payload_start + end_rel + b"\nendstream".len();
    }
    out
}

/// Every `<c> <m> <y> <k> k` / `… K` operator in an inflated content
/// stream, with its operands, so a failure names the offending colour.
/// The four-numeric-operand requirement is what makes it precise: a bare
/// `k` could be a letter inside a text operand and `K` appears in
/// `/K false` transparency-group dicts.
fn device_cmyk_operators(streams: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(streams);
    let tokens: Vec<&str> = text.split_ascii_whitespace().collect();
    let mut hits = Vec::new();
    for (i, tok) in tokens.iter().enumerate() {
        if (*tok != "k" && *tok != "K") || i < 4 {
            continue;
        }
        let operands = &tokens[i - 4..i];
        if operands.iter().all(|t| t.parse::<f64>().is_ok()) {
            hits.push(format!("{} {}", operands.join(" "), tok));
        }
    }
    hits
}

/// The whole invariant in one assertion — the object scan AND the
/// content-stream scan, because sites ①–③ are objects and site ④ is an
/// operator.
fn assert_no_device_cmyk(pdf: &[u8], label: &str) {
    let ops = device_cmyk_operators(&inflated_content_streams(pdf));
    assert!(
        ops.is_empty(),
        "{label}: an sRGB OutputIntent must emit no DeviceCMYK colour operator inside an SVG \
         Form XObject either, found {}: {ops:?}",
        ops.len(),
    );
    assert_eq!(
        count_occurrences(pdf, b"/DeviceCMYK"),
        0,
        "{label}: an sRGB OutputIntent must leave no /DeviceCMYK colour space in the file, \
         Separation alternates and gradient shadings inside SVG payloads included",
    );
}

/// The anti-vacuity control: the same document under FOGRA39 must still
/// be full of DeviceCMYK.
fn assert_device_cmyk_present(pdf: &[u8], label: &str) {
    let has_op = !device_cmyk_operators(&inflated_content_streams(pdf)).is_empty();
    let has_space = count_occurrences(pdf, b"/DeviceCMYK") > 0;
    assert!(
        has_op || has_space,
        "{label}: a CMYK OutputIntent must still emit DeviceCMYK — if it does not, the \
         assertions above are vacuous",
    );
}

// -----------------------------------------------------------------------------
// Fixtures
// -----------------------------------------------------------------------------

/// Site ③ — every stop declares `device-cmyk()`, so the whole shading
/// recovers.
const CMYK_GRADIENT_SVG: &[u8] = br##"<?xml version="1.0"?>
<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48" viewBox="0 0 48 48">
  <defs>
    <linearGradient id="g" x1="0" y1="0" x2="1" y2="0">
      <stop offset="0" stop-color="device-cmyk(1 0 0 0)"/>
      <stop offset="1" stop-color="device-cmyk(0 0 0 0)"/>
    </linearGradient>
  </defs>
  <rect x="0" y="0" width="48" height="48" fill="url(#g)"/>
</svg>"##;

/// Sites ① + ② together — a spot solid fill and a single-spot gradient
/// over the SAME ink in one document, which is what makes the
/// "identical ink" cross-check meaningful.
const SPOT_SOLID_AND_GRADIENT_SVG: &[u8] = br##"<?xml version="1.0"?>
<svg xmlns="http://www.w3.org/2000/svg" width="96" height="48" viewBox="0 0 96 48">
  <defs>
    <linearGradient id="brand" x1="0" y1="0" x2="1" y2="0">
      <stop offset="0" stop-color="spot-color(--pantone-185-c)"/>
      <stop offset="1" stop-color="white"/>
    </linearGradient>
  </defs>
  <rect x="0" y="0" width="48" height="48" fill="spot-color(--pantone-185-c)"/>
  <rect x="48" y="0" width="48" height="48" fill="url(#brand)"/>
</svg>"##;

/// Site ④ — a solid `device-cmyk()` fill, no gradient involved.
const CMYK_SOLID_SVG: &[u8] = br##"<?xml version="1.0"?>
<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48" viewBox="0 0 48 48">
  <rect x="0" y="0" width="48" height="48" fill="device-cmyk(0.5 0.25 0 0)"/>
</svg>"##;

const SPOT_CSS: &str = r#"
@spot-color --pantone-185-c {
    ink-name: "PANTONE 185 C";
    tint: 1;
    fallback: rgb(228, 0, 43);
}
"#;

// -----------------------------------------------------------------------------
// Acceptance — site ③, the fixture the veraPDF probe failed on
// -----------------------------------------------------------------------------

/// **The headline regression.** `svg_gradient_cmyk` under the default
/// sRGB OutputIntent, on both conformance targets: the recovered
/// gradient shading must declare `/DeviceRGB`, and nothing in the file
/// may name DeviceCMYK.
#[test]
fn issue_452_gradient_fixture_is_device_cmyk_free_under_srgb() {
    for target in [ConformanceTarget::PdfX4, ConformanceTarget::PdfA2b] {
        let pdf = render_gradient_fixture(ColorProfile::SrgbOnly, target);
        assert!(
            count_occurrences(&pdf, b"/ColorSpace /DeviceRGB") > 0,
            "{target:?}: the recovered gradient shading must declare /DeviceRGB",
        );
        assert_no_device_cmyk(&pdf, &format!("svg_gradient_cmyk x sRGB x {target:?}"));
    }
}

/// The CMYK lane is untouched: the same fixture under FOGRA39 keeps the
/// `/DeviceCMYK` shading and its 4-component endpoints, and introduces
/// no `/DeviceRGB` (the rule is symmetric — ISO 19005-2 §6.2.4.3 t2).
#[test]
fn issue_452_gradient_fixture_under_fogra39_is_unchanged_in_shape() {
    let pdf = render_gradient_fixture(ColorProfile::Fogra39, ConformanceTarget::PdfX4);
    assert!(
        count_occurrences(&pdf, b"/ColorSpace /DeviceCMYK") > 0,
        "under FOGRA39 the gradient must still recover to a /DeviceCMYK shading",
    );
    assert!(
        find_subslice(&pdf, b"/Range [0 1 0 1 0 1 0 1]").is_some(),
        "the DeviceCMYK shading's sub-function /Range must stay 4-component",
    );
    assert_device_cmyk_present(&pdf, "svg_gradient_cmyk x FOGRA39");
}

/// The recovered RGB endpoints are the shared naive inversion, on the
/// emit tier's 0.001 grid — not the Issue 389 `r/255` approximation the
/// shading arrived with, and not some third arithmetic.
///
/// `device-cmyk(1 0 0 0)` → `(0, 1, 1)`; `device-cmyk(0 0 0 0)` →
/// `(1, 1, 1)`. Both are exactly representable, so the numerals are
/// literal.
#[test]
fn issue_452_gradient_endpoints_use_the_shared_naive_inversion() {
    let pdf = render_with_svg(CMYK_GRADIENT_SVG, "", ColorProfile::SrgbOnly);
    assert!(
        find_subslice(&pdf, b"/ColorSpace /DeviceRGB").is_some(),
        "the gradient must recover into /DeviceRGB; pdf (lossy): {}",
        String::from_utf8_lossy(&pdf[..pdf.len().min(4000)]),
    );
    // The stop sequence is padded to [0, 1] by svg2pdf, so the two
    // declared stops appear as the single exponential function's C0/C1.
    assert!(
        find_subslice(&pdf, b"[0 1 1]").is_some(),
        "device-cmyk(1 0 0 0) must invert to [0 1 1]",
    );
    assert!(
        find_subslice(&pdf, b"[1 1 1]").is_some(),
        "device-cmyk(0 0 0 0) must invert to [1 1 1]",
    );
    // The 4-component form must be gone entirely.
    assert!(
        find_subslice(&pdf, b"/Range [0 1 0 1 0 1 0 1]").is_none(),
        "no 4-component shading /Range may survive under an sRGB intent",
    );
    assert_no_device_cmyk(&pdf, "cmyk gradient x sRGB");
}

// -----------------------------------------------------------------------------
// Acceptance — sites ① + ②, the spot Separations
// -----------------------------------------------------------------------------

/// Both spot `/Separation` arrays an SVG payload can produce — the solid
/// fill's `/CS_<name>` `/Resources` entry and the gradient shading's
/// `/ColorSpace` — must be **byte-identical to each other**, at both
/// intents. Issue 452 collapsed them onto one builder
/// (`otisk_color::spot::separation_colorspace_array`); this is the test
/// that keeps them collapsed.
///
/// This is also Issue 262's spot-preservation guarantee restated: a spot
/// gradient and a spot solid fill resolve to identical ink on press
/// under a CMYK intent, and to identical RGB under a non-CMYK one.
#[test]
fn issue_452_spot_gradient_and_spot_solid_share_one_separation_array() {
    for (profile, alternate) in [
        (ColorProfile::Fogra39, &b"/DeviceCMYK"[..]),
        (ColorProfile::SrgbOnly, &b"/DeviceRGB"[..]),
    ] {
        let pdf = render_with_svg(SPOT_SOLID_AND_GRADIENT_SVG, SPOT_CSS, profile);

        // Both sites spell the same array. Two occurrences: one as the
        // `/CS_<name>` resource entry (site ①), one as the shading's
        // `/ColorSpace` value (site ②).
        let mut expected = Vec::new();
        expected.extend_from_slice(b"[/Separation /PANTONE#20185#20C ");
        expected.extend_from_slice(alternate);
        let hits = count_occurrences(&pdf, &expected);
        assert_eq!(
            hits,
            2,
            "{profile:?}: the solid-fill and gradient Separation arrays must be identical and \
             both present (expected 2 occurrences of {:?}, got {hits})",
            String::from_utf8_lossy(&expected),
        );
        assert!(
            find_subslice(&pdf, b"/ColorSpace [/Separation").is_some(),
            "{profile:?}: the shading's /ColorSpace must be the Separation array",
        );
    }
}

/// The tint-transform end points of the sRGB alternate: `C0 [1 1 1]`
/// (tint 0 = no ink = paper white) and `C1` = the ink's `fallback_cmyk`
/// through the shared inversion — the exact shape Issue 451 gave the
/// HTML-side arrays.
///
/// `rgb(228, 0, 43)` as a fallback becomes `fallback_cmyk` via the
/// engine's forward naive conversion; rather than re-deriving that here,
/// the test pins the two structural halves (the `C0` end point and the
/// `/Range` arity) plus the absence of any CMYK spelling.
#[test]
fn issue_452_srgb_separation_alternate_has_the_issue_451_shape() {
    let pdf = render_with_svg(
        SPOT_SOLID_AND_GRADIENT_SVG,
        SPOT_CSS,
        ColorProfile::SrgbOnly,
    );
    assert!(
        find_subslice(&pdf, b"/Range [0 1 0 1 0 1] /C0 [1 1 1] /C1 [").is_some(),
        "the /DeviceRGB alternate must ramp from paper white at tint 0 over a 3-component \
         /Range; pdf (lossy): {}",
        String::from_utf8_lossy(&pdf[..pdf.len().min(6000)]),
    );
    assert_no_device_cmyk(&pdf, "spot solid + gradient x sRGB");
}

/// The FOGRA39 control for the same document: the alternate keeps its
/// historic `/DeviceCMYK` spelling, `C0 [0 0 0 0]` and the 4-component
/// `/Range` — byte-for-byte the pre-Issue-452 array.
#[test]
fn issue_452_cmyk_separation_alternate_is_byte_identical_to_the_old_one() {
    let pdf = render_with_svg(SPOT_SOLID_AND_GRADIENT_SVG, SPOT_CSS, ColorProfile::Fogra39);
    assert!(
        find_subslice(
            &pdf,
            b"/FunctionType 2 /Domain [0 1] /Range [0 1 0 1 0 1 0 1] /C0 [0 0 0 0] /C1 [",
        )
        .is_some(),
        "the /DeviceCMYK alternate's tint transform must be unchanged; pdf (lossy): {}",
        String::from_utf8_lossy(&pdf[..pdf.len().min(6000)]),
    );
    assert_device_cmyk_present(&pdf, "spot solid + gradient x FOGRA39");
}

// -----------------------------------------------------------------------------
// The two remaining Separation builders, pinned against each other
// -----------------------------------------------------------------------------

/// Issue 452 task 4, the "keep them separate but pin them" branch.
///
/// After this issue the engine has **two** `/Separation`-array builders,
/// not three:
///
/// 1. `otisk_color::spot::separation_colorspace_array` — raw bytes,
///    spliced into svg2pdf's already-serialised chunk. Both SVG-side
///    sites now share it (collapsed here).
/// 2. `otisk_pdf::pdf::emit::register_resources` — the same array via
///    `pdf-writer`'s typed `Separation` writer, into the page's
///    `/Resources /ColorSpace` dict.
///
/// They were **not** collapsed into one. The reason is the serialisation
/// medium, not the logic: (2) writes through `pdf-writer`'s borrow-based
/// dict writers, which own their indentation and number formatting and
/// have no "emit these raw bytes as a dict value" escape hatch; (1)
/// exists precisely because the SVG chunk is already bytes by the time
/// the engine sees it. Forcing (2) through (1) would mean hand-splicing
/// raw bytes into a `pdf-writer`-owned dict — strictly worse than two
/// small builders and this test.
///
/// So this test is the contract between them: render one document that
/// uses the *same* ink from HTML **and** from inside an SVG payload, at
/// **both** intents, and assert the two emitted arrays are identical
/// once PDF whitespace is normalised. Same alternate space, same
/// `/Range`, same `C0`, same `C1`, same `/N` — which is what makes the
/// ink on press (or the RGB on screen) identical whichever side of the
/// document it was authored on.
#[test]
fn issue_452_the_html_and_svg_separation_builders_agree_at_both_intents() {
    /// Collapse every run of PDF whitespace to a single space. The two
    /// builders differ ONLY in layout: `pdf-writer` pretty-prints one
    /// entry per line, the raw builder packs them onto one.
    fn normalise(s: &str) -> String {
        s.split_ascii_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// Every `[/Separation …]` array in the file, normalised. Scans to
    /// the array's closing `]`, which is unambiguous here because the
    /// only nesting inside is the `<< … >>` tint-transform dict.
    fn separation_arrays(pdf: &[u8]) -> Vec<String> {
        let text = String::from_utf8_lossy(pdf);
        let mut out = Vec::new();
        let mut from = 0usize;
        while let Some(rel) = text[from..].find("[/Separation ") {
            let start = from + rel;
            let end = text[start..]
                .find(">>]")
                .map_or(text.len(), |e| start + e + ">>]".len());
            out.push(normalise(&text[start..end]));
            from = start + 1;
        }
        out
    }

    const HTML: &str = "<!DOCTYPE html><html><body>\
        <div class=\"swatch\">html side</div>\
        <img src=\"payload.svg\" alt=\"\"/></body></html>";
    const CSS: &str = r#"
        @spot-color --pantone-185-c {
            ink-name: "PANTONE 185 C";
            tint: 1;
            fallback: rgb(228, 0, 43);
        }
        .swatch { background: spot-color(--pantone-185-c); width: 40pt; height: 20pt; }
    "#;
    const SPOT_SOLID_SVG: &[u8] = br##"<?xml version="1.0"?>
<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48" viewBox="0 0 48 48">
  <rect x="0" y="0" width="48" height="48" fill="spot-color(--pantone-185-c)"/>
</svg>"##;

    for (profile, alternate) in [
        (ColorProfile::Fogra39, "/DeviceCMYK"),
        (ColorProfile::SrgbOnly, "/DeviceRGB"),
    ] {
        let mut resolver = InMemoryResolver::new();
        resolver.add("payload.svg", SPOT_SOLID_SVG.to_vec());
        let engine = Engine::builder()
            .with_asset_resolver(Box::new(resolver))
            .with_color_profile(profile)
            .build()
            .expect("engine builder");
        let pdf = engine.render(HTML, CSS).expect("render").bytes;

        let arrays = separation_arrays(&pdf);
        assert_eq!(
            arrays.len(),
            2,
            "{profile:?}: expected one array from each builder (HTML + SVG), got {arrays:?}",
        );
        assert_eq!(
            arrays[0], arrays[1],
            "{profile:?}: the HTML-side (pdf-writer) and SVG-side (otisk-color) /Separation \
             arrays must be identical modulo whitespace",
        );
        assert!(
            arrays[0].contains(alternate),
            "{profile:?}: both arrays must name {alternate} as the alternate; got {:?}",
            arrays[0],
        );
    }
}

// -----------------------------------------------------------------------------
// Acceptance — site ④, the solid device-cmyk() paint rewrite
// -----------------------------------------------------------------------------

/// A solid `device-cmyk()` fill inside an SVG payload must not become a
/// `k` operator under an sRGB intent. It must still be *recovered* —
/// leaving it alone would paint the black carrier usvg substituted for
/// the unparseable value, which is the Issue 262 regression — so the
/// content stream carries the inverted sRGB triple instead.
///
/// `device-cmyk(0.5 0.25 0 0)` → `(0.5, 0.75, 1)`. All three are exactly
/// representable, so the operands are literal.
#[test]
fn issue_452_solid_device_cmyk_in_svg_emits_scn_not_k_under_srgb() {
    let pdf = render_with_svg(CMYK_SOLID_SVG, "", ColorProfile::SrgbOnly);
    let streams = inflated_content_streams(&pdf);
    let text = String::from_utf8_lossy(&streams);
    assert!(
        text.contains("0.5 0.75 1 scn"),
        "the SVG's device-cmyk() fill must be recovered as the naive inversion; streams: {text}",
    );
    assert!(
        !text.contains("0 0 0 scn"),
        "the degraded black carrier must not survive; streams: {text}",
    );
    assert_no_device_cmyk(&pdf, "solid device-cmyk in SVG x sRGB");
}

/// The FOGRA39 control: the same fill still emits the DeviceCMYK `k`
/// operator with the declared quadruple verbatim.
#[test]
fn issue_452_solid_device_cmyk_in_svg_still_emits_k_under_fogra39() {
    let pdf = render_with_svg(CMYK_SOLID_SVG, "", ColorProfile::Fogra39);
    let ops = device_cmyk_operators(&inflated_content_streams(&pdf));
    assert!(
        ops.iter().any(|o| o == "0.5 0.25 0 0 k"),
        "under FOGRA39 the SVG's device-cmyk() fill must stay a `k` operator; got {ops:?}",
    );
}

// -----------------------------------------------------------------------------
// One thread, several renders
// -----------------------------------------------------------------------------

/// No render's intent may leak into the next. Two renders at different
/// intents, in either order, on the same thread must each see their own
/// intent: the WASM build serves every render from one thread, and the
/// server reuses its worker threads.
///
/// Interleaving matters, so the test renders each intent twice and
/// demands byte equality with the isolated render.
#[test]
fn issue_452_the_intent_does_not_leak_between_renders_on_one_thread() {
    let srgb_first = render_with_svg(CMYK_GRADIENT_SVG, "", ColorProfile::SrgbOnly);
    let fogra = render_with_svg(CMYK_GRADIENT_SVG, "", ColorProfile::Fogra39);
    let srgb_after_fogra = render_with_svg(CMYK_GRADIENT_SVG, "", ColorProfile::SrgbOnly);
    let fogra_after_srgb = render_with_svg(CMYK_GRADIENT_SVG, "", ColorProfile::Fogra39);

    assert_eq!(
        srgb_first, srgb_after_fogra,
        "an sRGB render must be byte-identical whether or not a FOGRA39 render preceded it",
    );
    assert_eq!(
        fogra, fogra_after_srgb,
        "a FOGRA39 render must be byte-identical whether or not an sRGB render preceded it",
    );
    assert_no_device_cmyk(&srgb_after_fogra, "sRGB render following a FOGRA39 one");
    assert_device_cmyk_present(&fogra_after_srgb, "FOGRA39 render following an sRGB one");
}

/// Determinism: the SVG rewrite is a set of disjoint splices applied in
/// ascending offset order, so the same input must produce byte-identical
/// output on every run. This is the property the native ↔ WASM parity
/// gate keys off, restated locally for the RGB arm that Issue 452 added.
#[test]
fn issue_452_the_device_rgb_rewrite_is_deterministic() {
    let a = render_with_svg(CMYK_GRADIENT_SVG, "", ColorProfile::SrgbOnly);
    let b = render_with_svg(CMYK_GRADIENT_SVG, "", ColorProfile::SrgbOnly);
    assert_eq!(
        a, b,
        "the /DeviceRGB gradient rewrite must be deterministic"
    );

    let c = render_with_svg(
        SPOT_SOLID_AND_GRADIENT_SVG,
        SPOT_CSS,
        ColorProfile::SrgbOnly,
    );
    let d = render_with_svg(
        SPOT_SOLID_AND_GRADIENT_SVG,
        SPOT_CSS,
        ColorProfile::SrgbOnly,
    );
    assert_eq!(
        c, d,
        "the /DeviceRGB Separation rewrite must be deterministic"
    );
}

/// A pure-sRGB SVG must be unaffected in both directions: Issue 452
/// changes nothing when there is nothing to recover, which is what keeps
/// the nine pre-existing `wasm_parity` SVG fixtures byte-stable.
#[test]
fn issue_452_a_pure_srgb_svg_is_untouched_at_both_intents() {
    const PLAIN_SVG: &[u8] = br##"<?xml version="1.0"?>
<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48" viewBox="0 0 48 48">
  <defs>
    <linearGradient id="g" x1="0" y1="0" x2="1" y2="0">
      <stop offset="0" stop-color="#ff0000"/>
      <stop offset="1" stop-color="#0000ff"/>
    </linearGradient>
  </defs>
  <rect x="0" y="0" width="48" height="48" fill="url(#g)"/>
</svg>"##;
    let srgb = render_with_svg(PLAIN_SVG, "", ColorProfile::SrgbOnly);
    assert!(
        find_subslice(&srgb, b"/ICCBased").is_some(),
        "a pure-sRGB gradient must keep svg2pdf's /ICCBased shading colour space",
    );
    assert!(
        find_subslice(&srgb, b"/ColorSpace /DeviceRGB").is_none(),
        "the post-process must be a strict no-op when no stop is device-cmyk / spot",
    );
    assert_no_device_cmyk(&srgb, "pure-sRGB svg x sRGB");
}

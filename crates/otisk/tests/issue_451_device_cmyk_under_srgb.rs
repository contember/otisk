//! Issue 451 — **no DeviceCMYK under a non-CMYK OutputIntent**, on every
//! colour path.
//!
//! ## The invariant
//!
//! When the document's OutputIntent is not a CMYK one, a `k` / `K`
//! operator — or a `/DeviceCMYK` colour space anywhere in the file — is
//! *unbacked*: there is no CMYK destination profile for a RIP to
//! interpret those four inks against. ISO 15930-7:2010 §6.2.4 and ISO
//! 19005-2:2011 §6.2.4.3 testNumber 3 both reject it, and it is a
//! colour-management defect independently of either standard.
//!
//! The contract this test pins is spec option (a) — *honour the
//! OutputIntent*: an authored `device-cmyk(…)` (or `cmyk(…)`, or a spot
//! ink's fallback) converts to sRGB and emits `rg` / `RG` under a
//! non-CMYK intent. That is what the engine's long-standing
//! `device-cmyk(…)`-under-sRGB warning already promises; before Issue 451
//! the *content-stream operators* honoured it but the `/Separation`
//! **alternate** colour spaces did not, which is what veraPDF caught at
//! `…/colorSpace[0]/alternate[0]`.
//!
//! ## Why it is a byte-scan and not just a veraPDF verdict
//!
//! `verapdf_pdfa2b.rs` asserts the A-2b × sRGB verdict end-to-end, but it
//! is feature-gated and skips wherever the binary is absent. This suite
//! runs everywhere and states the invariant directly against the emitted
//! bytes, so a regression is attributable to a colour path rather than to
//! "veraPDF says no".
//!
//! ## Coverage — every colour path in one pass
//!
//! The Issues 120–125 series fixed this same class of miss one path at a
//! time, so the table below is deliberately exhaustive over the engine's
//! colour dispatchers:
//!
//! | path | dispatcher | exercised by |
//! |---|---|---|
//! | text fill | `pdf::content::set_fill_for_intent_color` | `all_paths_css` |
//! | background | same | `all_paths_css` |
//! | border | `pdf::content::set_stroke_for_intent_color` + the Issue 379 mitred fill | `all_paths_css` |
//! | sharp box-shadow | `pdf::content` fill | `all_paths_css` |
//! | blurred box-shadow | `pdf::shadow::resolve_shadow_paint` → image XObject `/ColorSpace` | `all_paths_css` |
//! | margin box | `pdf::content` fill via the page-margin emit | `all_paths_css` |
//! | gradient stops | `pdf::emit::gradient_stop_components` → shading `/ColorSpace` | `all_paths_css` |
//! | page background | `pdf::emit` prepend (Issue 124) | `all_paths_css` |
//! | `color-mix()` | `otisk_color::mix` → the same dispatchers | `color_mix_cmyk` |
//! | spot ink | `/Separation /<ink>` **alternate** in `/Resources /ColorSpace` | `spot_color` |
//! | registration marks | `/Separation /All` **alternate**, indirect object | `brand_brochure` |
//! | transparency group | `pdf::emit` page `/Group /CS` | `brand_brochure` |
//! | overprint | `/ExtGState` — colour-space-free, but rides the fills | `brand_brochure` |
//!
//! ## SVG payloads — closed by Issue 452
//!
//! SVG-embedded CMYK / spot colour (`svg_gradient_cmyk` and friends) was
//! Issue 451's one documented gap: the `otisk-svg` recovery pass
//! re-injected `/DeviceCMYK` into svg2pdf's Form XObject without seeing
//! the document's OutputIntent. **Issue 452 threaded the intent in** (the
//! SVG splice takes `EmitOptions::output_intent` as a parameter), so the
//! invariant this file states now holds
//! for SVG carriers too — asserted by
//! [`issue_452_svg_payloads_are_device_cmyk_free_under_srgb`] below and
//! exhaustively by `issue_452_svg_device_cmyk_under_srgb.rs`.

use otisk::{AssetResolver, ColorProfile, ConformanceTarget, Engine, InMemoryResolver};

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

/// Render an `(html, css)` pair under `profile`. No `with_conformance`
/// call — the invariant is about the **OutputIntent**, not about which
/// standard the file claims, so the default PDF/X-4 identity is the
/// stricter thing to test (a leak here is a PDF/X-4 defect too).
fn render(html: &str, css: &str, profile: ColorProfile) -> Vec<u8> {
    let engine = Engine::builder()
        .with_color_profile(profile)
        .build()
        .expect("engine builder");
    engine.render(html, css).expect("render").bytes
}

/// `brand_brochure` needs its FOGRA39 ICC blob + logo PNG resolved.
fn brand_brochure_resolver() -> Box<dyn AssetResolver> {
    let mut r = InMemoryResolver::new();
    r.add(
        "CoatedFOGRA39.icc",
        otisk::color::IccProfile::fogra39().bytes().to_vec(),
    );
    let png = std::fs::read(
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/visual/assets/logo.png"),
    )
    .expect("read tests/fixtures/visual/assets/logo.png");
    r.add("assets/logo.png", png);
    Box::new(r)
}

/// Render the `brand_brochure` fixture — the widest colour surface the
/// repo has (spot inks, registration marks, overprint, transparency
/// group, an untagged PNG) — under `profile` × `target`.
fn render_brand_brochure(profile: ColorProfile, target: ConformanceTarget) -> Vec<u8> {
    let html = std::fs::read_to_string(fixture_path("brand_brochure", ".html"))
        .expect("read brand_brochure.html");
    let css = std::fs::read_to_string(fixture_path("brand_brochure", ".css"))
        .expect("read brand_brochure.css");
    let engine = Engine::builder()
        .with_asset_resolver(brand_brochure_resolver())
        .with_color_profile(profile)
        .with_conformance(target)
        .build()
        .expect("engine builder");
    engine.render(&html, &css).expect("render").bytes
}

/// One document exercising every non-SVG colour path with an authored
/// `device-cmyk(…)`. `device-cmyk` (rather than `cmyk`) is the strict
/// case: it is the variant that opts *out* of profile management, so it
/// is the one the pre-Issue-451 engine was most tempted to pass through
/// verbatim.
const ALL_PATHS_HTML: &str = "<body>\
<h1>Heading</h1>\
<p class=\"tinted\">Body text on a tinted background.</p>\
<div class=\"bordered\">Bordered box.</div>\
<div class=\"sharp\">Sharp shadow.</div>\
<div class=\"blurred\">Blurred shadow.</div>\
<div class=\"ramp\">Gradient.</div>\
</body>";

const ALL_PATHS_CSS: &str = "\
@page {\
  size: A5;\
  background: device-cmyk(0.02, 0.01, 0.0, 0.0);\
  @top-center { content: counter(page); color: device-cmyk(0.9, 0.1, 0.2, 0.05); }\
}\
body { font-size: 11pt; color: device-cmyk(0.7, 0.0, 0.3, 0.1); }\
h1 { color: device-cmyk(0.0, 0.85, 0.9, 0.0); }\
.tinted { background-color: device-cmyk(0.1, 0.05, 0.0, 0.0); }\
.bordered { border: 2pt solid device-cmyk(0.6, 0.3, 0.2, 0.0); padding: 4pt; }\
.sharp { box-shadow: 2pt 2pt 0 device-cmyk(0.0, 0.0, 0.0, 0.5); margin: 8pt 0; }\
.blurred { box-shadow: 0 4pt 6pt device-cmyk(0.4, 0.2, 0.0, 0.3); margin: 8pt 0; }\
.ramp {\
  height: 40pt;\
  background-image: linear-gradient(90deg, device-cmyk(0.8, 0.2, 0.0, 0.0), \
device-cmyk(0.0, 0.3, 0.9, 0.1));\
}";

// -----------------------------------------------------------------------------
// Byte scanning
// -----------------------------------------------------------------------------

/// Inflate every non-image `/FlateDecode` stream and concatenate the
/// results. Mirrors the helper in `tests/cmyk_border_shadow.rs` etc. —
/// content streams are zlib-wrapped, so a raw byte-grep would miss the
/// operators entirely.
fn extract_inflated_content_streams(pdf: &[u8]) -> Vec<u8> {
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
        let dict_slice = &pdf[dict_start..abs_stream];
        let payload_start = abs_stream + b"stream\n".len();
        let Some(rel_end) = pdf[payload_start..]
            .windows(b"\nendstream".len())
            .position(|w| w == b"\nendstream")
        else {
            break;
        };
        let payload = &pdf[payload_start..payload_start + rel_end];
        let dict_str = String::from_utf8_lossy(dict_slice);
        if dict_str.contains("/FlateDecode") && !dict_str.contains("/Image") {
            if let Ok(decompressed) = miniz_oxide::inflate::decompress_to_vec_zlib(payload) {
                out.extend_from_slice(&decompressed);
                out.push(b'\n');
            }
        }
        cursor = payload_start + rel_end + b"\nendstream".len();
    }
    out
}

/// Every `<c> <m> <y> <k> k` / `… K` colour-setting operator in an
/// inflated content stream, returned with its four operands so a failure
/// message names the offending colour.
///
/// The four-numeric-operand requirement is what makes this precise: a
/// bare `k` token could otherwise be the letter `k` inside a text-showing
/// operand, and `K` appears in `/K false` transparency-group dicts.
fn device_cmyk_operators(streams: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(streams);
    let tokens: Vec<&str> = text.split_ascii_whitespace().collect();
    let mut hits = Vec::new();
    for (i, tok) in tokens.iter().enumerate() {
        if *tok != "k" && *tok != "K" {
            continue;
        }
        if i < 4 {
            continue;
        }
        let operands = &tokens[i - 4..i];
        if operands.iter().all(|t| t.parse::<f64>().is_ok()) {
            hits.push(format!("{} {}", operands.join(" "), tok));
        }
    }
    hits
}

fn count_occurrences(haystack: &[u8], needle: &[u8]) -> usize {
    if needle.is_empty() || haystack.len() < needle.len() {
        return 0;
    }
    haystack
        .windows(needle.len())
        .filter(|w| *w == needle)
        .count()
}

/// The whole invariant in one assertion: under a non-CMYK OutputIntent
/// neither the operators nor any colour-space dictionary may name
/// DeviceCMYK. The `/DeviceCMYK` half is the one Issue 451 fixed — it
/// catches `/Separation` **alternates**, image XObject `/ColorSpace`
/// entries, shading dictionaries and transparency-group `/CS` values in
/// a single grep, because all of them spell the space with that literal.
fn assert_no_device_cmyk(pdf: &[u8], label: &str) {
    let streams = extract_inflated_content_streams(pdf);
    let ops = device_cmyk_operators(&streams);
    assert!(
        ops.is_empty(),
        "{label}: an sRGB OutputIntent must emit no DeviceCMYK colour operator, found {}: {:?}",
        ops.len(),
        ops,
    );
    let spaces = count_occurrences(pdf, b"/DeviceCMYK");
    assert_eq!(
        spaces, 0,
        "{label}: an sRGB OutputIntent must leave no /DeviceCMYK colour space in the file \
         (Separation alternates included — that was the Issue 451 leak)",
    );
}

/// The mirror direction, so the tests above cannot pass by the engine
/// having simply stopped emitting CMYK anywhere.
fn assert_device_cmyk_present(pdf: &[u8], label: &str) {
    let streams = extract_inflated_content_streams(pdf);
    assert!(
        !device_cmyk_operators(&streams).is_empty() || count_occurrences(pdf, b"/DeviceCMYK") > 0,
        "{label}: a CMYK OutputIntent must still emit DeviceCMYK — if it does not, the \
         Issue 451 assertions above are vacuous",
    );
}

// -----------------------------------------------------------------------------
// Acceptance
// -----------------------------------------------------------------------------

/// **The headline regression.** Every non-SVG colour path, authored with
/// `device-cmyk(…)`, rendered under the default sRGB OutputIntent: no
/// `k` / `K` operator, no `/DeviceCMYK` colour space.
#[test]
fn issue_451_all_colour_paths_are_device_cmyk_free_under_srgb() {
    let pdf = render(ALL_PATHS_HTML, ALL_PATHS_CSS, ColorProfile::SrgbOnly);
    assert_no_device_cmyk(&pdf, "all colour paths x sRGB");
}

/// The same document under FOGRA39 must be full of DeviceCMYK — the
/// control that proves the fixture actually exercises the CMYK paths and
/// that the fix did not simply delete them.
#[test]
fn issue_451_the_same_document_under_fogra39_still_emits_cmyk() {
    let pdf = render(ALL_PATHS_HTML, ALL_PATHS_CSS, ColorProfile::Fogra39);
    assert_device_cmyk_present(&pdf, "all colour paths x FOGRA39");
}

/// Spot inks. `spot-color(--pantone-185)` registers a `/Separation`
/// colour space in every page's `/Resources /ColorSpace`; before Issue
/// 451 its **alternate** was unconditionally `/DeviceCMYK`, which is
/// three of the four checks veraPDF failed on the A-2b × sRGB probe.
#[test]
fn issue_451_spot_separation_alternate_follows_the_intent() {
    let html = std::fs::read_to_string(fixture_path("spot_color", ".html")).expect("html");
    let css = std::fs::read_to_string(fixture_path("spot_color", ".css")).expect("css");

    let srgb = render(&html, &css, ColorProfile::SrgbOnly);
    assert!(
        count_occurrences(&srgb, b"/Separation") > 0,
        "the spot_color fixture must still register a /Separation colour space under sRGB",
    );
    assert!(
        count_occurrences(&srgb, b"/DeviceRGB") > 0,
        "under sRGB the Separation alternate must be /DeviceRGB",
    );
    assert_no_device_cmyk(&srgb, "spot_color x sRGB");

    let fogra = render(&html, &css, ColorProfile::Fogra39);
    assert!(
        count_occurrences(&fogra, b"/Separation /PANTONE#20185#20C /DeviceCMYK") > 0,
        "under FOGRA39 the Separation alternate must stay /DeviceCMYK verbatim",
    );
}

/// Issue 452 — the deferral this file used to record, now an assertion.
/// `svg_gradient_cmyk` embeds an inline `<svg>` whose linear gradient
/// declares `device-cmyk()` stops; before 452 the recovery pass rewrote
/// the emitted shading's `/ColorSpace` to `/DeviceCMYK` regardless of the
/// intent, which is the single `6.2.4.3 t3` check veraPDF reported
/// against an A-2b × sRGB render of it.
///
/// The mirror direction is asserted too, so the test cannot pass by the
/// recovery having simply stopped running.
#[test]
fn issue_452_svg_payloads_are_device_cmyk_free_under_srgb() {
    let html = std::fs::read_to_string(fixture_path("svg_gradient_cmyk", ".html")).expect("html");
    let css = std::fs::read_to_string(fixture_path("svg_gradient_cmyk", ".css")).expect("css");

    let srgb = render(&html, &css, ColorProfile::SrgbOnly);
    assert!(
        count_occurrences(&srgb, b"/ColorSpace /DeviceRGB") > 0,
        "the recovered gradient shading must declare /DeviceRGB under an sRGB OutputIntent",
    );
    assert_no_device_cmyk(&srgb, "svg_gradient_cmyk x sRGB");

    let fogra = render(&html, &css, ColorProfile::Fogra39);
    assert!(
        count_occurrences(&fogra, b"/ColorSpace /DeviceCMYK") > 0,
        "under FOGRA39 the same gradient must still recover to a /DeviceCMYK shading — \
         otherwise the assertion above is vacuous",
    );
}

/// `color-mix()` in the `device-cmyk` interpolation space resolves to a
/// `Color::Cmyk { Device }` at cascade time, so it reaches the same
/// dispatchers by a different route.
#[test]
fn issue_451_color_mix_cmyk_is_device_cmyk_free_under_srgb() {
    let html = std::fs::read_to_string(fixture_path("color_mix_cmyk", ".html")).expect("html");
    let css = std::fs::read_to_string(fixture_path("color_mix_cmyk", ".css")).expect("css");
    assert_no_device_cmyk(
        &render(&html, &css, ColorProfile::SrgbOnly),
        "color_mix_cmyk x sRGB",
    );
}

/// `brand_brochure` — the widest surface: spot inks, `marks: crop cross
/// registration` (the indirect `/Separation /All` object), overprint, a
/// page transparency group and an untagged PNG. This is the exact
/// document the 2026-08-04 PDF/A-2b probe failed on, under both
/// conformance targets.
#[test]
fn issue_451_brand_brochure_is_device_cmyk_free_under_srgb() {
    for target in [ConformanceTarget::PdfX4, ConformanceTarget::PdfA2b] {
        let pdf = render_brand_brochure(ColorProfile::SrgbOnly, target);
        assert!(
            count_occurrences(&pdf, b"/Separation /All /DeviceRGB") > 0,
            "{target:?}: the registration-mark Separation must take a /DeviceRGB alternate \
             under an sRGB OutputIntent",
        );
        assert_no_device_cmyk(&pdf, &format!("brand_brochure x sRGB x {target:?}"));
    }
}

/// The fogra39 lane is untouched: `brand_brochure` under FOGRA39 still
/// carries the verbatim CMYK Separation alternates it always did. Issue
/// 451's byte change is scoped strictly to the non-CMYK intent.
#[test]
fn issue_451_brand_brochure_under_fogra39_is_unchanged_in_shape() {
    let pdf = render_brand_brochure(ColorProfile::Fogra39, ConformanceTarget::PdfX4);
    assert!(
        count_occurrences(&pdf, b"/Separation /All /DeviceCMYK") > 0,
        "under FOGRA39 the registration Separation must keep its /DeviceCMYK alternate",
    );
    assert_eq!(
        count_occurrences(&pdf, b"/DeviceRGB"),
        0,
        "a CMYK OutputIntent must not introduce a DeviceRGB colour space either — the rule \
         is symmetric (ISO 19005-2 §6.2.4.3 testNumber 2)",
    );
    assert_device_cmyk_present(&pdf, "brand_brochure x FOGRA39");
}

/// The author-facing half of the contract: fixing what the engine
/// *emits* must not silence the `device-cmyk(…)`-under-sRGB warning. The
/// warning is an `eprintln!` behind a one-shot `AtomicBool`, so it cannot
/// be observed from a second test in the same process — what we pin here
/// is the property the warning describes, namely that the emitted colour
/// really is the naïve `(1-c)·(1-k)` inversion and not something else.
#[test]
fn issue_451_device_cmyk_under_srgb_still_converts_by_naive_inversion() {
    // device-cmyk(0.5, 0.25, 0.0, 0.0) → r=(1-0.5)(1-0)=0.5,
    // g=(1-0.25)(1-0)=0.75, b=(1-0)(1-0)=1. Every operand is exactly
    // representable in `f32`, so the emitted numerals are literal — the
    // content-stream fill path clamps but does not round to the 0.001
    // grid, and a value like 0.4 would print as `0.39999998`.
    let css = "body { color: device-cmyk(0.5, 0.25, 0.0, 0.0); }";
    let pdf = render("<body><p>x</p></body>", css, ColorProfile::SrgbOnly);
    let streams = extract_inflated_content_streams(&pdf);
    let text = String::from_utf8_lossy(&streams);
    assert!(
        text.contains("0.5 0.75 1 rg"),
        "device-cmyk(0.5,0.25,0,0) under sRGB must emit the naive inversion as `0.5 0.75 1 rg`",
    );
}

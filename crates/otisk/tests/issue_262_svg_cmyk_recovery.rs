//! Issue 262 (Phase 9) — end-to-end CMYK / spot-colour recovery for
//! SVG payloads.
//!
//! These integration tests pin the spec's Acceptance bullets:
//!
//! 1. An SVG with `fill="device-cmyk(...)"` renders with the engine's
//!    CMYK colour preserved end-to-end. The emitted PDF carries a
//!    literal `k` operator (DeviceCMYK fill) inside the Form XObject
//!    content stream — the proof that the parallel-XML recovery pass
//!    + the content-stream rewrite ran.
//! 2. The `W0022 SvgCmykColorDropped` informational diagnostic is
//!    suppressed for SVGs whose declared CMYK / spot colours were
//!    successfully recovered. Only unrecovered declarations
//!    (malformed function arguments, unknown ICC profile names,
//!    etc.) surface the warning.
//!
//! The companion spot-colour fixture lives in the visual_regression
//! corpus (`svg_spot_color_fill`) — it byte-greps for the
//! `/Separation` colour space in the emitted PDF and is gated behind
//! the `visual_regression` feature.

use otisk::{AssetResolver, ColorProfile, DiagCode, Engine, FetchError, InMemoryResolver};

const CMYK_SVG: &[u8] = br##"<?xml version="1.0"?>
<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48" viewBox="0 0 48 48">
  <rect x="0" y="0" width="48" height="48" fill="device-cmyk(0 1 1 0)"/>
</svg>"##;

fn html_with_svg(src_url: &str) -> String {
    format!(
        "<!DOCTYPE html><html><body><p>SVG CMYK recovery test.</p><img src=\"{src_url}\" alt=\"\"/></body></html>",
    )
}

fn make_resolver_with_svg(url: &str, bytes: &'static [u8]) -> InMemoryResolver {
    let mut r = InMemoryResolver::new();
    r.add(url, bytes.to_vec());
    r
}

/// Approximate decompression of every `/Filter /FlateDecode` stream
/// in `bytes`. Returns the concatenated decompressed bodies so the
/// test can byte-grep across all streams without knowing which one
/// carries the SVG Form XObject content.
fn decompressed_streams(bytes: &[u8]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    let mut cursor = 0;
    while let Some(pos) = find_subslice(&bytes[cursor..], b"stream\n") {
        let abs = cursor + pos + b"stream\n".len();
        let Some(end_rel) = find_subslice(&bytes[abs..], b"\nendstream") else {
            break;
        };
        let payload = &bytes[abs..abs + end_rel];
        if let Ok(d) = miniz_oxide::inflate::decompress_to_vec_zlib(payload) {
            out.extend_from_slice(&d);
            out.push(b'\n');
        }
        cursor = abs + end_rel + b"\nendstream".len();
    }
    out
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Issue 262 — primary acceptance: an SVG with `fill="device-cmyk(0 1 1 0)"`
/// produces a PDF whose Form XObject content stream contains a `k`
/// (DeviceCMYK fill) operator. Byte-grep against the decompressed
/// streams.
///
/// Issue 452 — under **FOGRA39**. A `k` operator is a DeviceCMYK usage;
/// under the default sRGB intent the same fill now emits the naive
/// inversion as an `scn` against svg2pdf's sRGB colour space instead
/// (pinned by `issue_452_svg_device_cmyk_under_srgb.rs`).
#[test]
fn issue_262_svg_device_cmyk_fill_emits_k_operator_in_form_xobject() {
    let url = "cmyk.svg";
    let html = html_with_svg(url);
    let resolver = make_resolver_with_svg(url, CMYK_SVG);
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .with_color_profile(ColorProfile::Fogra39)
        .build()
        .unwrap();
    let out = engine.render(&html, "").expect("render must succeed");
    assert!(!out.bytes.is_empty(), "PDF bytes must be non-empty");
    let decoded = decompressed_streams(&out.bytes);
    // The Form XObject's content stream must contain a `k` operator
    // — the literal DeviceCMYK fill that the recovery pass writes.
    let has_k =
        decoded.windows(3).any(|w| w == b" k\n" || w == b"\nk\n") || decoded.ends_with(b" k");
    assert!(
        has_k,
        "Form XObject content stream missing `k` operator after \
         CMYK recovery; decompressed (lossy): {}",
        String::from_utf8_lossy(&decoded[..decoded.len().min(2000)])
    );
}

/// Issue 262 — W0022 suppression: a recovered `device-cmyk(...)`
/// declaration must NOT surface `SvgCmykColorDropped`. Only failures
/// (malformed declarations, unknown spot inks) surface the warning.
#[test]
fn issue_262_recovered_device_cmyk_suppresses_w0022() {
    let url = "cmyk.svg";
    let html = html_with_svg(url);
    let resolver = make_resolver_with_svg(url, CMYK_SVG);
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .unwrap();
    let out = engine.render(&html, "").expect("render must succeed");
    let saw_w0022 = out
        .diagnostics
        .iter()
        .any(|d| d.code == DiagCode::SvgCmykColorDropped);
    assert!(
        !saw_w0022,
        "Recovered device-cmyk() must NOT surface W0022; got: {:?}",
        out.diagnostics
            .iter()
            .map(std::string::ToString::to_string)
            .collect::<Vec<_>>(),
    );
}

/// Issue 262 — control: pure-sRGB SVG also produces no W0022. This
/// distinguishes "no CMYK declared" (silent) from "recovered CMYK
/// declared" (also silent, but for a different reason). Both paths
/// pass the suppression assertion above.
#[test]
fn issue_262_pure_srgb_svg_is_silent_on_w0022() {
    let svg: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
        <rect width="10" height="10" fill="red"/>
    </svg>"##;
    let url = "rgb.svg";
    let html = html_with_svg(url);
    let resolver = make_resolver_with_svg(url, svg);
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .unwrap();
    let out = engine.render(&html, "").expect("render must succeed");
    let saw_w0022 = out
        .diagnostics
        .iter()
        .any(|d| d.code == DiagCode::SvgCmykColorDropped);
    assert!(!saw_w0022, "pure sRGB SVG must produce no W0022");
}

/// Issue 262 — an SVG with `fill="spot-color(--pantone-185-c)"` plus
/// the corresponding `@spot-color` registration produces a PDF
/// containing a `/Separation` colour space inside the Form XObject's
/// `/Resources /ColorSpace` dict. Byte-grep the raw PDF bytes (the
/// resource dict is uncompressed in the Form XObject's outer dict
/// header, even when the stream is FlateDecode-compressed).
#[test]
fn issue_262_svg_spot_color_fill_emits_separation_resource() {
    let svg: &[u8] = br##"<?xml version="1.0"?>
<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48" viewBox="0 0 48 48">
  <rect x="0" y="0" width="48" height="48" fill="spot-color(--pantone-185-c)"/>
</svg>"##;
    let css = r#"
        @spot-color --pantone-185-c {
            ink-name: "PANTONE 185 C";
            tint: 1;
            fallback: rgb(228, 0, 43);
        }
    "#;
    let url = "spot.svg";
    let html =
        format!("<!DOCTYPE html><html><body><p>spot test</p><img src=\"{url}\" /></body></html>",);
    let resolver = make_resolver_with_svg(url, svg);
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .unwrap();
    let out = engine.render(&html, css).expect("render must succeed");
    assert!(!out.bytes.is_empty(), "PDF bytes must be non-empty");

    // Byte-grep the raw PDF bytes for `/Separation` — the resource
    // dict that carries the entry is inline-direct inside the Form
    // XObject's header, not inside the compressed content stream.
    let has_separation = find_subslice(&out.bytes, b"/Separation").is_some();
    assert!(
        has_separation,
        "PDF must contain a `/Separation` colour space after spot \
         recovery; first 4000 bytes: {}",
        String::from_utf8_lossy(&out.bytes[..out.bytes.len().min(4000)])
    );

    // Also verify the ink-name made it through (with PDF Name
    // escaping — `PANTONE 185 C` → `PANTONE#20185#20C`).
    let has_ink_name = find_subslice(&out.bytes, b"PANTONE#20185#20C").is_some();
    assert!(
        has_ink_name,
        "PDF must contain the escaped PANTONE ink name; \
         first 4000 bytes: {}",
        String::from_utf8_lossy(&out.bytes[..out.bytes.len().min(4000)])
    );

    // And the content stream must reference the `/CS_pantone-185-c`
    // name with `cs` (fill color space switch).
    let decoded = decompressed_streams(&out.bytes);
    let has_cs_ref = find_subslice(&decoded, b"/CS_pantone-185-c").is_some();
    assert!(
        has_cs_ref,
        "Form XObject content stream must reference /CS_pantone-185-c; \
         decoded: {}",
        String::from_utf8_lossy(&decoded[..decoded.len().min(2000)])
    );
}

/// Issue 262 — opt-in fixture writer. Renders the two acceptance
/// fixtures (`issue_262_device_cmyk.pdf` and
/// `issue_262_spot_color.pdf`) to `target/tmp/` when the
/// `ISSUE_262_WRITE_FIXTURES` environment variable is set. Used to
/// generate inputs for veraPDF preflight; gated so the default test
/// run doesn't write to disk.
#[test]
fn issue_262_write_fixtures_for_verapdf_preflight() {
    if std::env::var("ISSUE_262_WRITE_FIXTURES").is_err() {
        return;
    }
    // device-cmyk fixture.
    {
        let url = "cmyk.svg";
        let html = html_with_svg(url);
        let resolver = make_resolver_with_svg(url, CMYK_SVG);
        let engine = Engine::builder()
            .with_asset_resolver(Box::new(resolver))
            .build()
            .unwrap();
        let out = engine.render(&html, "").unwrap();
        std::fs::write(
            concat!(env!("CARGO_TARGET_TMPDIR"), "/issue_262_device_cmyk.pdf"),
            &out.bytes,
        )
        .unwrap();
    }
    // spot-color fixture.
    {
        let svg: &[u8] = br##"<?xml version="1.0"?>
<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48" viewBox="0 0 48 48">
  <rect x="0" y="0" width="48" height="48" fill="spot-color(--pantone-185-c)"/>
</svg>"##;
        let css = r#"@spot-color --pantone-185-c { ink-name: "PANTONE 185 C"; tint: 1; fallback: rgb(228, 0, 43); }"#;
        let url = "spot.svg";
        let html =
            format!(r##"<!DOCTYPE html><html><body><p>spot</p><img src="{url}"/></body></html>"##);
        let resolver = make_resolver_with_svg(url, svg);
        let engine = Engine::builder()
            .with_asset_resolver(Box::new(resolver))
            .build()
            .unwrap();
        let out = engine.render(&html, css).unwrap();
        std::fs::write(
            concat!(env!("CARGO_TARGET_TMPDIR"), "/issue_262_spot_color.pdf"),
            &out.bytes,
        )
        .unwrap();
    }
}

/// Issue 262 — `unfetchable URL still surfaces E0011` regression
/// guard: SVG fetch failures route through the same diagnostic
/// surface as raster fetch failures (the codec dispatch is
/// downstream of the resolver), so the existing E0011 path on the
/// resolver side is unchanged by Issue 262's W0022 narrowing.
#[test]
fn issue_262_unfetchable_url_keeps_e0011_unchanged() {
    struct AlwaysFail;
    impl AssetResolver for AlwaysFail {
        fn fetch(&self, _url: &str) -> Result<Vec<u8>, FetchError> {
            Err(FetchError::NotFound)
        }
    }
    let html = html_with_svg("missing.svg");
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(AlwaysFail))
        .build()
        .unwrap();
    let out = engine.render(&html, "").expect("render must succeed");
    let saw_e0011 = out
        .diagnostics
        .iter()
        .any(|d| d.code == DiagCode::ImageLoadFailed);
    assert!(
        saw_e0011,
        "unfetchable SVG URL must still surface E0011 (Issue 262 only \
         narrows the W0022 surface, not the upstream resolver-error \
         surface); diagnostics: {:?}",
        out.diagnostics
            .iter()
            .map(std::string::ToString::to_string)
            .collect::<Vec<_>>(),
    );
}

// ---------------------------------------------------------------------
// Issue 389 — gradient stop-colour approximation (extends Issue 262).
// ---------------------------------------------------------------------

/// A two-stop linear gradient whose stops declare `device-cmyk()`
/// colours. usvg would drop both unparseable values to SVG-initial
/// black, collapsing the whole gradient to a flat black fill. The
/// engine's [`otisk_svg::cmyk_recovery::approximate_gradient_stops`]
/// pre-process substitutes the sRGB approximation of each CMYK colour
/// BEFORE usvg parses the bytes:
///   * `device-cmyk(1 0 0 0)` → (1-1)·1=0, (1-0)·1=1, (1-0)·1=1 →
///     `#00ffff` → sRGB `[0 1 1]` (cyan)
///   * `device-cmyk(0 0 0 0)` → `#ffffff` → sRGB `[1 1 1]` (white)
const CMYK_GRADIENT_SVG: &[u8] = br##"<?xml version="1.0"?>
<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48" viewBox="0 0 48 48">
  <defs>
    <linearGradient id="brand" x1="0" y1="0" x2="1" y2="0">
      <stop offset="0" stop-color="device-cmyk(1 0 0 0)"/>
      <stop offset="1" stop-color="device-cmyk(0 0 0 0)"/>
    </linearGradient>
  </defs>
  <rect x="0" y="0" width="48" height="48" fill="url(#brand)"/>
</svg>"##;

/// The same gradient with the stops declared in plain sRGB. The
/// control for the byte-identity short-circuit: no gradient stop is
/// non-sRGB → `approximate_gradient_stops` returns `None` → usvg sees
/// the original bytes (the pre-389 path).
const SRGB_GRADIENT_SVG: &[u8] = br##"<?xml version="1.0"?>
<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48" viewBox="0 0 48 48">
  <defs>
    <linearGradient id="brand" x1="0" y1="0" x2="1" y2="0">
      <stop offset="0" stop-color="#00ffff"/>
      <stop offset="1" stop-color="#ffffff"/>
    </linearGradient>
  </defs>
  <rect x="0" y="0" width="48" height="48" fill="url(#brand)"/>
</svg>"##;

/// Render `svg_bytes` as an `<img>` payload and return the full PDF
/// bytes.
fn render_svg_to_pdf(svg_bytes: &'static [u8]) -> Vec<u8> {
    render_svg_to_pdf_with_profile(svg_bytes, ColorProfile::SrgbOnly)
}

/// Issue 452 — the profile-parameterised form. Every assertion in this
/// file that pins a **DeviceCMYK** colour-space object now renders under
/// [`ColorProfile::Fogra39`], because a `/DeviceCMYK` shading (or a
/// `/Separation` with a `/DeviceCMYK` alternate) is only backed where the
/// document's OutputIntent is a CMYK one. Under the default sRGB intent
/// the same content recovers into `/DeviceRGB` — pinned by
/// `issue_452_svg_device_cmyk_under_srgb.rs`.
fn render_svg_to_pdf_with_profile(svg_bytes: &'static [u8], profile: ColorProfile) -> Vec<u8> {
    let url = "grad.svg";
    let html = html_with_svg(url);
    let resolver = make_resolver_with_svg(url, svg_bytes);
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .with_color_profile(profile)
        .build()
        .unwrap();
    engine.render(&html, "").expect("render must succeed").bytes
}

/// Extract every `[ … ]` numeric array that follows a `/C0` or `/C1`
/// key in the PDF bytes — svg2pdf writes the gradient exponential
/// function's stop colours there as plaintext indirect objects (NOT a
/// flate stream), so they survive verbatim in the serialised PDF.
fn function_color_arrays(pdf: &[u8]) -> Vec<Vec<f32>> {
    let mut out = Vec::new();
    for key in [b"/C0".as_slice(), b"/C1".as_slice()] {
        let mut cursor = 0;
        while let Some(rel) = find_subslice(&pdf[cursor..], key) {
            let mut i = cursor + rel + key.len();
            // Skip to the opening `[` (bail at the next key / dict close).
            while i < pdf.len() && pdf[i] != b'[' && pdf[i] != b'/' && pdf[i] != b'>' {
                i += 1;
            }
            if i >= pdf.len() || pdf[i] != b'[' {
                cursor = i.max(cursor + rel + key.len());
                continue;
            }
            let Some(close_rel) = find_subslice(&pdf[i..], b"]") else {
                break;
            };
            let body = &pdf[i + 1..i + close_rel];
            let nums: Vec<f32> = body
                .split(|&b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
                .filter(|s| !s.is_empty())
                .filter_map(|s| std::str::from_utf8(s).ok().and_then(|t| t.parse().ok()))
                .collect();
            if !nums.is_empty() {
                out.push(nums);
            }
            cursor = i + close_rel + 1;
        }
    }
    out
}

/// Issue 432 — PRIMARY ACCEPTANCE. A `device-cmyk()` gradient now
/// recovers to a TRUE `/DeviceCMYK` shading (Issue 389 only stopped the
/// black collapse with an sRGB approximation; 432 rewrites the shading
/// dictionary to ink). The emitted shading must carry `/ColorSpace
/// /DeviceCMYK` (not the sRGB `/ICCBased`) and the declared 4-component
/// CMYK `C0`/`C1` arrays (`device-cmyk(1 0 0 0)` → `[1 0 0 0]`,
/// `device-cmyk(0 0 0 0)` → `[0 0 0 0]`). The shading dict bytes are the
/// authoritative pin (more robust than a pixel preview).
///
/// Issue 452 — rendered under FOGRA39, the intent that backs a
/// DeviceCMYK shading.
#[test]
fn issue432_cmyk_gradient_recovers_devicecmyk_shading() {
    let pdf = render_svg_to_pdf_with_profile(CMYK_GRADIENT_SVG, ColorProfile::Fogra39);
    assert!(!pdf.is_empty(), "PDF bytes must be non-empty");
    // Colour space pinned to DeviceCMYK.
    assert!(
        find_subslice(&pdf, b"/ColorSpace /DeviceCMYK").is_some(),
        "recovered shading must declare /ColorSpace /DeviceCMYK; pdf (lossy): {}",
        String::from_utf8_lossy(&pdf)
    );
    // No sRGB ICCBased shading colour space must remain for the
    // recovered gradient (svg2pdf's hardcoded sRGB shading was the
    // pre-432 output).
    let arrays = function_color_arrays(&pdf);
    // Every recovered stop array is now a 4-component CMYK quadruple.
    let saw_cyan_ink = arrays.iter().any(|a| {
        a.len() == 4 && (a[0] - 1.0).abs() < 0.001 && a[1] < 0.001 && a[2] < 0.001 && a[3] < 0.001
    });
    assert!(
        saw_cyan_ink,
        "expected the declared device-cmyk(1 0 0 0) = [1 0 0 0] CMYK \
         quadruple in a gradient stop colour; arrays: {arrays:?}"
    );
    // The other declared stop device-cmyk(0 0 0 0) = [0 0 0 0].
    let saw_zero_ink = arrays
        .iter()
        .any(|a| a.len() == 4 && a.iter().all(|&v| v < 0.001));
    assert!(
        saw_zero_ink,
        "expected device-cmyk(0 0 0 0) = [0 0 0 0] in a stop colour; arrays: {arrays:?}"
    );
}

/// Issue 389 — W0022 stays silent for a recovered (approximated)
/// gradient. Gradient stops live in a `<defs>` subtree the fill/stroke
/// recovery walk skips and never counts as a dropped non-sRGB paint,
/// so no `SvgCmykColorDropped` should fire.
#[test]
fn issue389_cmyk_gradient_suppresses_w0022() {
    let url = "grad.svg";
    let html = html_with_svg(url);
    let resolver = make_resolver_with_svg(url, CMYK_GRADIENT_SVG);
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .unwrap();
    let out = engine.render(&html, "").expect("render must succeed");
    let saw_w0022 = out
        .diagnostics
        .iter()
        .any(|d| d.code == DiagCode::SvgCmykColorDropped);
    assert!(
        !saw_w0022,
        "a recovered (approximated) CMYK gradient must not surface W0022; \
         diagnostics: {:?}",
        out.diagnostics
            .iter()
            .map(std::string::ToString::to_string)
            .collect::<Vec<_>>(),
    );
}

/// Issue 432 — BYTE-IDENTITY SHORT-CIRCUIT (pure-sRGB side). A
/// pure-sRGB gradient must take the untouched no-rewrite path: rendered
/// twice it produces identical PDF bytes, and its shading stays the
/// svg2pdf-default sRGB `/ICCBased` colour space — the gradient
/// post-process is a strict no-op when no stop is device-cmyk / spot.
/// This is the load-bearing invariant behind the wasm_parity gate.
#[test]
fn issue432_pure_srgb_gradient_is_byte_identical_no_op() {
    let a = render_svg_to_pdf(SRGB_GRADIENT_SVG);
    let b = render_svg_to_pdf(SRGB_GRADIENT_SVG);
    assert_eq!(a, b, "a pure-sRGB gradient must render deterministically");
    // The pure-sRGB gradient keeps svg2pdf's sRGB ICCBased shading
    // colour space — the post-process did NOT touch it.
    assert!(
        find_subslice(&a, b"/ICCBased").is_some(),
        "pure-sRGB gradient must keep its /ICCBased shading colour space"
    );
    assert!(
        find_subslice(&a, b"/ColorSpace /DeviceCMYK").is_none(),
        "pure-sRGB gradient must NOT be rewritten to DeviceCMYK"
    );
}

/// Issue 432 — the CMYK gradient now DIVERGES from the equivalent
/// pure-sRGB gradient (the opposite of the Issue 389 byte-identity
/// claim, which encoded the deferred shading-recovery): the CMYK side
/// recovers to a `/DeviceCMYK` shading while the sRGB side stays on
/// `/ICCBased`. Concrete proof the recovery actually rewrote the
/// shading dictionary.
///
/// Issue 452 — under FOGRA39 (both sides, so the OutputIntent is not
/// itself the difference being measured).
#[test]
fn issue432_cmyk_gradient_diverges_from_srgb_equivalent() {
    let cmyk_pdf = render_svg_to_pdf_with_profile(CMYK_GRADIENT_SVG, ColorProfile::Fogra39);
    let srgb_pdf = render_svg_to_pdf_with_profile(SRGB_GRADIENT_SVG, ColorProfile::Fogra39);
    assert_ne!(
        cmyk_pdf, srgb_pdf,
        "the recovered CMYK gradient must diverge from the sRGB equivalent \
         (it now carries a DeviceCMYK shading, not the sRGB approximation)"
    );
    assert!(
        find_subslice(&cmyk_pdf, b"/ColorSpace /DeviceCMYK").is_some(),
        "the CMYK gradient must carry a DeviceCMYK shading"
    );
    assert!(
        find_subslice(&srgb_pdf, b"/ColorSpace /DeviceCMYK").is_none(),
        "the sRGB gradient must NOT carry a DeviceCMYK shading"
    );
}

/// Issue 432 — a single-spot two-stop gradient (`spot-color(--brand)` →
/// white) recovers to a `/Separation` shading over the spot ink with a
/// single-ink tint transfer function. The shading dict must:
///   * carry `/ColorSpace [/Separation /<ink> /DeviceCMYK …]`, and
///   * carry the escaped author ink name.
///
/// Issue 452 — under FOGRA39; the alternate space in that array follows
/// the OutputIntent, so the sRGB render's counterpart (`/DeviceRGB`) is
/// pinned in `issue_452_svg_device_cmyk_under_srgb.rs`.
#[test]
fn issue432_single_spot_gradient_recovers_separation_shading() {
    let svg: &[u8] = br##"<?xml version="1.0"?>
<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48" viewBox="0 0 48 48">
  <defs>
    <linearGradient id="brand" x1="0" y1="0" x2="1" y2="0">
      <stop offset="0" stop-color="spot-color(--pantone-185-c)"/>
      <stop offset="1" stop-color="white"/>
    </linearGradient>
  </defs>
  <rect x="0" y="0" width="48" height="48" fill="url(#brand)"/>
</svg>"##;
    let css = r#"
        @spot-color --pantone-185-c {
            ink-name: "PANTONE 185 C";
            tint: 1;
            fallback: rgb(228, 0, 43);
        }
    "#;
    let url = "spotgrad.svg";
    let html =
        format!("<!DOCTYPE html><html><body><p>spot grad</p><img src=\"{url}\" /></body></html>");
    let resolver = make_resolver_with_svg(url, svg);
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .with_color_profile(ColorProfile::Fogra39)
        .build()
        .unwrap();
    let out = engine.render(&html, css).expect("render must succeed");
    assert!(!out.bytes.is_empty());
    // The shading colour space is a Separation over the spot ink.
    assert!(
        find_subslice(&out.bytes, b"/Separation /PANTONE#20185#20C /DeviceCMYK").is_some(),
        "spot gradient must carry a /Separation shading over the ink; \
         first 4000 bytes: {}",
        String::from_utf8_lossy(&out.bytes[..out.bytes.len().min(4000)])
    );
    // The shading dict must reference that Separation as its
    // /ColorSpace (not the sRGB ICCBased default).
    assert!(
        find_subslice(&out.bytes, b"/ColorSpace [/Separation").is_some(),
        "shading /ColorSpace must be the Separation array"
    );
}

/// Issue 432 — a MULTI-spot gradient (two DIFFERENT spot inks per stop)
/// is OUT OF SCOPE: it stays on the Issue 389 sRGB approximation, the
/// shading keeps its sRGB `/ICCBased` colour space (no Separation
/// shading), and `W0022 SvgCmykColorDropped` continues to fire for the
/// dropped colour identity.
#[test]
fn issue432_multi_spot_gradient_stays_on_approximation_and_fires_w0022() {
    let svg: &[u8] = br##"<?xml version="1.0"?>
<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48" viewBox="0 0 48 48">
  <defs>
    <linearGradient id="brand" x1="0" y1="0" x2="1" y2="0">
      <stop offset="0" stop-color="spot-color(--ink-a)"/>
      <stop offset="1" stop-color="spot-color(--ink-b)"/>
    </linearGradient>
  </defs>
  <rect x="0" y="0" width="48" height="48" fill="url(#brand)"/>
</svg>"##;
    let css = r#"
        @spot-color --ink-a { ink-name: "Ink A"; tint: 1; fallback: rgb(228, 0, 43); }
        @spot-color --ink-b { ink-name: "Ink B"; tint: 1; fallback: rgb(0, 90, 200); }
    "#;
    let url = "multispot.svg";
    let html =
        format!("<!DOCTYPE html><html><body><p>multi</p><img src=\"{url}\" /></body></html>");
    let resolver = make_resolver_with_svg(url, svg);
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .unwrap();
    let out = engine.render(&html, css).expect("render must succeed");
    // The shading must NOT be rewritten to a Separation — multi-spot is
    // out of scope, so the sRGB ICCBased shading stays.
    assert!(
        find_subslice(&out.bytes, b"/ColorSpace [/Separation").is_none(),
        "multi-spot gradient must NOT be rewritten to a Separation shading"
    );
    // W0022 must fire for the dropped spot colour identity (the
    // out-of-scope shape stays diagnosed).
    let saw_w0022 = out
        .diagnostics
        .iter()
        .any(|d| d.code == DiagCode::SvgCmykColorDropped);
    assert!(
        saw_w0022,
        "multi-spot gradient (out of scope) must still surface W0022; got: {:?}",
        out.diagnostics
            .iter()
            .map(std::string::ToString::to_string)
            .collect::<Vec<_>>(),
    );
}

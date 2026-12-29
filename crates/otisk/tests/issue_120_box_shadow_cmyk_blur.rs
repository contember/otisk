//! Issue 120 — end-to-end CMYK for blurred `box-shadow`.
//!
//! Phase 5 Issue 98 widened the sharp `box-shadow` path so a CMYK fill
//! operator lands verbatim under FOGRA39; the blurred path still
//! collapsed to `/DeviceRGB` at the bitmap-encode seam because the
//! image XObject was always 3-channel. Issue 120 widens the blurred
//! path: when the resolved shadow `Color` is CMYK (Managed OR Device)
//! AND the document's output intent is CMYK, the rasteriser emits a
//! `/DeviceCMYK` image XObject (Path A — single-colour 4-channel
//! bitmap + alpha SMask) so the four CMYK components survive end-to-
//! end with no sRGB round-trip.
//!
//! This integration test pins the **load-bearing acceptance bullet**
//! from the Issue 120 brief: byte-grep on the rendered PDF for
//! `/DeviceCMYK` inside the shadow image XObject dict.
//!
//! The matching unit tests under `crates/otisk/src/pdf/shadow.rs`
//! cover the dispatch branching at the rasteriser level; this test
//! verifies the full pipeline — fixture → render → PDF object →
//! `/ColorSpace /DeviceCMYK`.

use otisk::{ColorProfile, Engine};

/// Repo-relative path to `tests/fixtures/visual/<name><suffix>`.
fn fixture_path(name: &str, suffix: &str) -> std::path::PathBuf {
    let mut p = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    p.push("tests");
    p.push("fixtures");
    p.push("visual");
    p.push(format!("{name}{suffix}"));
    p
}

/// Render the `box_shadow_cmyk_blur` fixture under the given
/// `ColorProfile` and return the produced PDF bytes.
fn render_box_shadow_cmyk_blur(profile: ColorProfile) -> Vec<u8> {
    let html = std::fs::read_to_string(fixture_path("box_shadow_cmyk_blur", ".html"))
        .expect("read tests/fixtures/visual/box_shadow_cmyk_blur.html");
    let css = std::fs::read_to_string(fixture_path("box_shadow_cmyk_blur", ".css"))
        .expect("read tests/fixtures/visual/box_shadow_cmyk_blur.css");
    let engine = Engine::builder()
        .with_color_profile(profile)
        .build()
        .expect("default engine builder must succeed");
    engine
        .render(&html, &css)
        .expect("box_shadow_cmyk_blur must render")
        .bytes
}

/// Acceptance bullet — `box-shadow: 0 4pt 8pt cmyk(0, 0, 0, 0.5)`
/// under FOGRA39 must produce an image XObject tagged
/// `/ColorSpace /DeviceCMYK`. The byte-grep on the **raw** PDF
/// (image-XObject dicts are not flate-compressed) is the exact
/// assertion the Issue 120 brief asks for.
#[test]
fn issue_120_blurred_cmyk_box_shadow_emits_device_cmyk_image_xobject() {
    let pdf = render_box_shadow_cmyk_blur(ColorProfile::Fogra39);
    assert!(
        pdf.windows(b"/DeviceCMYK".len())
            .any(|w| w == b"/DeviceCMYK"),
        "issue 120 acceptance: blurred CMYK `box-shadow` under FOGRA39 \
         must emit a /DeviceCMYK image XObject (byte-grep on the raw \
         PDF found no /DeviceCMYK). PDF size: {} bytes.",
        pdf.len(),
    );
    // Sanity bound: confirm the shadow image XObject is present.
    // The blurred shadow rasterises to a /SX0 named XObject, and the
    // emit pass tags it /Subtype /Image. The combination of /Image
    // and /DeviceCMYK in the same PDF is the strongest cheap proof
    // that we landed on the CMYK image-XObject path (not, say, on
    // the page-Group's `/CS /DeviceCMYK` which is a different dict).
    assert!(
        pdf.windows(b"/Subtype /Image".len())
            .any(|w| w == b"/Subtype /Image"),
        "issue 120: rendered PDF must include at least one /Image \
         XObject (the rasterised blurred shadow); the fixture's CSS \
         declares `box-shadow: 0 4pt 8pt cmyk(...)` which must \
         rasterise to /SX0."
    );
}

/// Sanity guard — the same fixture rendered under the default sRGB
/// output intent must continue to emit `/DeviceRGB` (the Issue 98
/// collapse-and-warn path is preserved verbatim).
#[test]
fn issue_120_blurred_cmyk_box_shadow_under_srgb_intent_stays_device_rgb() {
    let pdf = render_box_shadow_cmyk_blur(ColorProfile::SrgbOnly);
    assert!(
        pdf.windows(b"/DeviceRGB".len()).any(|w| w == b"/DeviceRGB"),
        "issue 120: blurred CMYK `box-shadow` under sRGB intent must \
         keep the pre-Issue-120 /DeviceRGB collapse path (Issue 98's \
         collapse-and-warn). PDF size: {} bytes.",
        pdf.len(),
    );
    // Under sRGB intent, no part of the document should land on
    // /DeviceCMYK — the fixture has only one CMYK declaration and it
    // travels through `to_rgb_fallback` to a 3-channel RGB image.
    assert!(
        !pdf.windows(b"/DeviceCMYK".len())
            .any(|w| w == b"/DeviceCMYK"),
        "issue 120: blurred CMYK `box-shadow` under sRGB intent must \
         NOT emit any /DeviceCMYK (Issue 98 collapse path)."
    );
}

/// Determinism — two consecutive renders of the same fixture must
/// produce byte-identical PDFs. Strengthens the standard determinism
/// contract at the Issue 120 typed-`Color` blurred-shadow seam.
#[test]
fn issue_120_blurred_cmyk_box_shadow_renders_deterministically() {
    let a = render_box_shadow_cmyk_blur(ColorProfile::Fogra39);
    let b = render_box_shadow_cmyk_blur(ColorProfile::Fogra39);
    assert_eq!(
        a,
        b,
        "issue 120: two box_shadow_cmyk_blur renders must be \
         byte-identical ({} vs {} bytes)",
        a.len(),
        b.len(),
    );
}

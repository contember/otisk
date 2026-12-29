//! Issue 447 — the PDF/A-2b conformance-mode carrier is threaded
//! end-to-end, and the **default `PdfX4` arm emits zero bytes of
//! difference**.
//!
//! Issue 447 introduced `ConformanceTarget { PdfX4, PdfA2b }` and
//! threaded it `EmitOptions` → `RenderOptions` → `EngineBuilder` →
//! `otisk --conformance` → the WASM binding with no consumer. **Issue 448
//! is that consumer**, so the surviving load-bearing acceptance
//! criterion is one-sided: the *default* (and the explicit `PdfX4`)
//! must still produce exactly the bytes the engine produced before the
//! carrier existed, so the whole `wasm_parity` SHA-256 corpus and the
//! `visual_regression` goldens stay pinned. What `PdfA2b` emits instead
//! is pinned by `issue_448_pdfa2b_identity.rs`.
//!
//! The unit-level counterparts live next to the code they pin:
//! `otisk-options` covers the enum + parser, `otisk-pdf`'s
//! `pdf/tests.rs` + `pdf/xmp.rs` cover the emit-level surfaces. This
//! file covers the public `otisk::Engine` surface a downstream embedder
//! actually calls.

use otisk::{ColorProfile, ConformanceTarget, Engine, RenderOptions};

/// A document with enough surface (text, a background, a border, a
/// nested block) that a metadata-level leak anywhere in the emit path
/// would show up as a length or content divergence.
const HTML: &str = "<html><body><h1>Konformita</h1><p>Příliš žluťoučký kůň \
                    úpěl ďábelské ódy.</p><div class=\"box\"><span>x</span></div></body></html>";
const CSS: &str = ".box { background: #eef; border: 1pt solid #334; padding: 4pt; } \
                   h1 { font-size: 18pt; } p { font-size: 11pt; }";

fn render(builder: otisk::EngineBuilder) -> Vec<u8> {
    builder
        .build()
        .expect("engine builds")
        .render(HTML, CSS)
        .expect("render succeeds")
        .bytes
}

/// Zero-dependency byte-substring search over the emitted PDF.
fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && needle.len() <= haystack.len()
        && haystack.windows(needle.len()).any(|w| w == needle)
}

/// The default target is PDF/X-4 on both the options struct and a
/// freshly built engine. Nothing a pre-447 caller does can reach the
/// A-2b arm.
#[test]
fn issue_447_default_conformance_is_pdfx4() {
    assert_eq!(ConformanceTarget::default(), ConformanceTarget::PdfX4);
    assert_eq!(
        RenderOptions::default().conformance,
        ConformanceTarget::PdfX4,
    );
}

/// **The load-bearing assertion.** `EngineBuilder::with_conformance`
/// exists and the explicit `PdfX4` call is indistinguishable from not
/// calling the setter at all — that is what keeps every `wasm_parity`
/// SHA-256 and every `visual_regression` golden pinned now that Issue
/// 448 has made the *other* arm observable.
#[test]
fn issue_447_explicit_pdfx4_is_byte_identical_to_the_default() {
    let baseline = render(Engine::builder());
    assert!(!baseline.is_empty(), "baseline render produced no bytes");

    let explicit_x4 = render(Engine::builder().with_conformance(ConformanceTarget::PdfX4));
    assert_eq!(
        baseline, explicit_x4,
        "an explicit PdfX4 must be byte-identical to the default — a \
         divergence here means every wasm_parity fixture SHA-256 has moved",
    );
}

/// Orthogonality (spec Task 5): `conformance` and `color_profile` are
/// independent axes. A-2b × sRGB and A-2b × FOGRA39 are both valid, and
/// setting the conformance target must not perturb the colour pipeline.
///
/// Post-448 the statement is: for a *fixed* target, changing the profile
/// changes the bytes exactly as it did before the carrier existed; for a
/// fixed profile, changing the target changes only the identification
/// surfaces. Setter order never matters.
#[test]
fn issue_447_conformance_is_orthogonal_to_color_profile() {
    for profile in [
        ColorProfile::SrgbOnly,
        ColorProfile::Fogra39,
        ColorProfile::SwopV2,
    ] {
        let profile_only = render(Engine::builder().with_color_profile(profile));
        for target in [ConformanceTarget::PdfX4, ConformanceTarget::PdfA2b] {
            let both = render(
                Engine::builder()
                    .with_color_profile(profile)
                    .with_conformance(target),
            );
            if target == ConformanceTarget::PdfX4 {
                assert_eq!(
                    profile_only, both,
                    "PdfX4 x {profile:?} must be byte-identical to {profile:?} alone",
                );
            } else {
                // Issue 448 — A-2b differs, but only in the
                // identification surfaces; the colour pipeline the
                // profile drives is untouched.
                assert_ne!(
                    profile_only, both,
                    "PdfA2b x {profile:?} must be observable in the bytes",
                );
                assert!(
                    contains(&both, b"/S /GTS_PDFA1") && contains(&both, b"xmlns:pdfaid"),
                    "PdfA2b x {profile:?} must claim PDF/A-2b",
                );
            }
            // Order of the two setters is irrelevant — they write
            // different fields.
            let swapped = render(
                Engine::builder()
                    .with_conformance(target)
                    .with_color_profile(profile),
            );
            assert_eq!(
                both, swapped,
                "setter order must not matter for independent axes",
            );
        }
    }

    // Sanity: the colour axis is still live under BOTH targets, so the
    // assertions above are not vacuously comparing copies of the same
    // document.
    for target in [ConformanceTarget::PdfX4, ConformanceTarget::PdfA2b] {
        let srgb = render(
            Engine::builder()
                .with_color_profile(ColorProfile::SrgbOnly)
                .with_conformance(target),
        );
        let fogra = render(
            Engine::builder()
                .with_color_profile(ColorProfile::Fogra39)
                .with_conformance(target),
        );
        assert_ne!(
            srgb, fogra,
            "the colour-profile axis must still change the bytes under {target:?}",
        );
    }
}

/// The target survives a round-trip through the public `RenderOptions`
/// value the CLI / server surfaces build up, and the two fields are
/// distinct storage.
#[test]
fn issue_447_render_options_round_trips_the_target() {
    let opts = RenderOptions {
        conformance: ConformanceTarget::PdfA2b,
        color_profile: ColorProfile::Fogra39,
        ..RenderOptions::default()
    };
    assert_eq!(opts.conformance, ConformanceTarget::PdfA2b);
    assert_eq!(opts.color_profile, ColorProfile::Fogra39);
    assert_ne!(opts, RenderOptions::default());
}

/// The vocabulary the `otisk --conformance` flag and the WASM
/// `render_pdf` argument share is reachable from the public `otisk`
/// re-export, so both surfaces provably parse the same strings.
#[test]
fn issue_447_public_parse_lenient_is_reachable_and_shared() {
    assert_eq!(
        ConformanceTarget::parse_lenient("pdfa2b"),
        Some(ConformanceTarget::PdfA2b),
    );
    assert_eq!(
        ConformanceTarget::parse_lenient("PDF-X4"),
        Some(ConformanceTarget::PdfX4),
    );
    assert_eq!(ConformanceTarget::parse_lenient("pdfa1b"), None);
}

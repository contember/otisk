//! Issue 82 — Phase 4 closing deliverable: CMYK end-to-end.
//!
//! SPECIFICATION.md §7 Fáze 4 commits the engine to "render a template
//! with CMYK colours and spot colours into a CMYK PDF". This integration
//! test is that deliverable captured as an automated check: it renders
//! the `brand_brochure` fixture under the FOGRA39 output intent and
//! verifies, by byte inspection of the rendered PDF, that every Phase 4
//! surface lands correctly:
//!
//!   * `/OutputIntent` carries `/S /GTS_PDFX` with
//!     `OutputConditionIdentifier (FOGRA39)` and an indirect
//!     `DestOutputProfile`;
//!   * the FOGRA39 ICC bytes are embedded (`/N 4` on the profile stream);
//!   * a `/Separation` colour space named `CS_pantone-185` is registered
//!     in at least one page's resources;
//!   * at least one transparency group declares `/CS /DeviceCMYK` —
//!     proving the Phase 4 emit pass widened transparency groups to the
//!     page's output colour space;
//!   * a `/DeviceN /All` registration colour space is registered for
//!     the `marks: registration` crop-mark cross;
//!   * the brochure's body text round-trips through `pdf-extract` with
//!     ≥ 90 % word overlap, matching the Issue 65 oracle threshold.
//!
//! Two consecutive renders must also be byte-identical (the engine's
//! standard determinism contract). WASM byte-parity is not checked here:
//! the brochure references external assets (the FOGRA39 ICC profile and
//! an untagged PNG) and the `otisk-wasm` `render_pdf` surface does not
//! yet accept an asset resolver — see Issue 32 follow-up. The wasm-parity
//! test set in `tests/wasm_parity.rs` is documented as the platform
//! contract and continues to gate every fixture that does not require
//! external assets.
//!
//! ## How to run
//!
//! Gated behind `visual_regression` (the same feature that compiles the
//! brochure's pdfium-rasterised golden-image check in
//! `tests/visual_regression.rs`); no extra Cargo feature is introduced
//! to keep the gate surface small.
//!
//! ```text
//! cargo test -p otisk --features visual_regression --locked \
//!     --test cmyk_deliverable -- --nocapture
//! ```
//!
//! ## Test shape
//!
//! Eight `#[test]` functions, one per assertion bucket. They share the
//! brochure render via a `OnceLock<Vec<u8>>` cache so the wall-clock
//! cost is one render, not eight — the engine's ~80 ms render is small
//! enough that the cache is a comfort feature, not a load-bearing
//! optimisation. The per-test split exists so failure reports name the
//! exact surface that regressed (`mix-blend-mode group CS`,
//! `pdf-extract round-trip`, etc.) rather than aggregating into one
//! noisy panic.

#![cfg(feature = "visual_regression")]

use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Instant;

use otisk::{AssetResolver, ColorProfile, Engine, InMemoryResolver};

/// Fixture stem under `tests/fixtures/visual/`.
const FIXTURE: &str = "brand_brochure";

/// Issue 65 — word-overlap oracle threshold. The brochure carries
/// ≥ 50 distinct content words; we assert ≥ 90 % of the source words
/// appear in the extracted text (after lower-casing + ASCII-only token
/// filter). Hyphenation, ligature substitution, and the inevitable
/// drop of CSS pseudo-content (none here) account for the 10 %
/// tolerance.
const WORD_OVERLAP_THRESHOLD: f32 = 0.90;

/// Repo-relative path to `tests/fixtures/visual/<name><suffix>`.
fn fixture_path(name: &str, suffix: &str) -> PathBuf {
    let mut p = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    p.push("tests");
    p.push("fixtures");
    p.push("visual");
    p.push(format!("{name}{suffix}"));
    p
}

/// Build the asset resolver the brochure expects: the bundled FOGRA39
/// ICC profile + the untagged PNG used as the cover photograph.
fn brochure_resolver() -> Box<dyn AssetResolver> {
    let mut r = InMemoryResolver::new();
    r.add(
        "CoatedFOGRA39.icc",
        otisk::color::IccProfile::fogra39().bytes().to_vec(),
    );
    let logo = std::fs::read(fixture_path("", "assets/logo.png"))
        .expect("read tests/fixtures/visual/assets/logo.png");
    r.add("assets/logo.png", logo);
    Box::new(r)
}

/// Render the brochure with the FOGRA39 output intent. Used by both
/// the cache below and the determinism test (which deliberately
/// re-renders to compare two distinct invocations).
fn render_brochure_once() -> (Vec<u8>, std::time::Duration) {
    let html =
        std::fs::read_to_string(fixture_path(FIXTURE, ".html")).expect("read brand_brochure.html");
    let css =
        std::fs::read_to_string(fixture_path(FIXTURE, ".css")).expect("read brand_brochure.css");
    let engine = Engine::builder()
        .with_asset_resolver(brochure_resolver())
        .with_color_profile(ColorProfile::Fogra39)
        .build()
        .expect("default engine builder must succeed");
    let start = Instant::now();
    let bytes = engine
        .render(&html, &css)
        .expect("brand_brochure must render under the FOGRA39 intent")
        .bytes;
    (bytes, start.elapsed())
}

/// Process-wide brochure-PDF cache. Eight tests share one render so
/// the suite's wall-clock cost is the cost of one render plus eight
/// fast byte-inspection passes.
fn brochure_pdf() -> &'static [u8] {
    static CACHE: OnceLock<Vec<u8>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let (bytes, elapsed) = render_brochure_once();
            eprintln!(
                "issue82  brand_brochure rendered: {} bytes in {:?} \
                 (spec §4.1 cap: 5s)",
                bytes.len(),
                elapsed,
            );
            bytes
        })
        .as_slice()
}

/// `true` if `pdf` contains the byte substring `needle`.
fn contains(pdf: &[u8], needle: &[u8]) -> bool {
    pdf.windows(needle.len()).any(|w| w == needle)
}

/// Split `s` into ASCII alphanumeric word tokens, lower-cased. Tokens
/// of length < 2 (single letters from CSS unit suffixes etc.) are
/// dropped — matches the Issue 65 oracle's preprocessing.
fn tokens(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| w.len() >= 2)
        .map(|w| w.to_ascii_lowercase())
        .collect()
}

// -----------------------------------------------------------------------------
// Tests
// -----------------------------------------------------------------------------

#[test]
fn brochure_renders_structurally_valid_pdf() {
    let pdf = brochure_pdf();
    assert!(
        pdf.starts_with(b"%PDF-1.7"),
        "brochure: PDF header missing; got {:?}",
        &pdf[..8.min(pdf.len())],
    );
    assert!(pdf.ends_with(b"%%EOF"), "brochure: %%EOF trailer missing",);
    eprintln!(
        "issue82  [structural] %PDF-1.7 ... %%EOF OK ({} bytes)",
        pdf.len()
    );
}

#[test]
fn brochure_declares_pdfx_output_intent_fogra39() {
    let pdf = brochure_pdf();
    assert!(
        contains(pdf, b"/S /GTS_PDFX"),
        "brochure: /OutputIntent must declare /S /GTS_PDFX (PDF/X-4)",
    );
    assert!(
        contains(pdf, b"/OutputConditionIdentifier (FOGRA39)"),
        "brochure: /OutputConditionIdentifier must be FOGRA39 \
         (selected via with_color_profile(ColorProfile::Fogra39))",
    );
    assert!(
        contains(
            pdf,
            b"/OutputCondition (Coated FOGRA39 (ISO 12647-2:2004 / Amd 1))",
        ),
        "brochure: /OutputCondition must label the FOGRA39 dataset",
    );
    assert!(
        contains(pdf, b"/DestOutputProfile "),
        "brochure: /DestOutputProfile must point at the embedded ICC stream",
    );
    eprintln!("issue82  [OutputIntent] GTS_PDFX + FOGRA39 OK");
}

#[test]
fn brochure_embeds_fogra39_icc_profile() {
    // The embedded ICC profile stream declares /N 4 (CMYK = four
    // components) — proves the FOGRA39 bytes survived the embed +
    // the `/DestOutputProfile` indirection.
    let pdf = brochure_pdf();
    assert!(
        contains(pdf, b"/N 4"),
        "brochure: embedded ICC stream must carry /N 4 (CMYK)",
    );
    eprintln!("issue82  [ICC embed] DestOutputProfile /N 4 OK");
}

#[test]
fn brochure_registers_pantone_185_separation() {
    // /Separation colour space for the Pantone 185 C ink lands in
    // at least one page's /Resources /ColorSpace. Issue 76.
    let pdf = brochure_pdf();
    assert!(
        contains(pdf, b"/CS_pantone-185 "),
        "brochure: /CS_pantone-185 separation entry must be registered \
         on at least one page (Issue 76)",
    );
    assert!(
        contains(pdf, b"/Separation /PANTONE#20185#20C "),
        "brochure: PANTONE 185 C must appear as the /Separation ink name \
         (PDF 1.7 §7.3.5 escaping turns the space into #20)",
    );
    eprintln!("issue82  [spot] /CS_pantone-185 /Separation PANTONE 185 C OK");
}

#[test]
fn brochure_writes_devicecmyk_transparency_group() {
    // mix-blend-mode: multiply lowered into a transparency group
    // form XObject with explicit /CS /DeviceCMYK (Issue 78 widened
    // the group colour space to match the page output intent).
    let pdf = brochure_pdf();
    assert!(
        contains(pdf, b"/S /Transparency"),
        "brochure: transparency group must declare /S /Transparency",
    );
    assert!(
        contains(pdf, b"/CS /DeviceCMYK"),
        "brochure: transparency group must declare /CS /DeviceCMYK under \
         the FOGRA39 intent (Issue 78 widened the group CS to match the \
         page's output colour space)",
    );
    assert!(
        contains(pdf, b"/BM /Multiply"),
        "brochure: ExtGState must carry /BM /Multiply for the mix-blend-mode overlay",
    );
    eprintln!("issue82  [blend] /Group /S /Transparency /CS /DeviceCMYK OK");
}

#[test]
fn brochure_registers_registration_separation_colorspace() {
    // /All_registration Separation colour space for the registration
    // crop-mark cross. Issue 81 + Issue 282.
    //
    // Pre-Issue-282 this was emitted as DeviceN `[/All]`, which PDF
    // 32000-1:2008 §8.6.6.5 forbids (the special colorant name `/All`
    // is reserved for the Separation family, §8.6.6.4). Acrobat 2025
    // rejected every page of the brochure with "Invalid color space"
    // under the old form.
    let pdf = brochure_pdf();
    assert!(
        contains(pdf, b"/All_registration "),
        "brochure: marks: registration must register an /All_registration \
         colour space (Issue 81)",
    );
    assert!(
        contains(pdf, b"/Separation /All /DeviceCMYK"),
        "brochure: /All_registration must be a Separation space with the \
         /All special colorant name and /DeviceCMYK alternate (PDF \
         32000-1:2008 §8.6.6.4); Issue 282 replaced the pre-existing \
         DeviceN form which Acrobat 2025 rejected",
    );
    assert!(
        !contains(pdf, b"/DeviceN [/All]"),
        "brochure: /All_registration must NOT be emitted as DeviceN — \
         PDF 32000-1:2008 §8.6.6.5 forbids `/All` in DeviceN names \
         arrays and Acrobat 2025 rejects the page",
    );
    eprintln!("issue82  [marks] /All_registration /Separation /All OK");
}

#[test]
fn brochure_renders_deterministically() {
    // SPECIFICATION.md §4.4 — same input → byte-identical PDF.
    // The integration-test analog of
    // `pipeline_tests::output_is_deterministic_across_runs`; this
    // assertion guards the property at the public-API boundary.
    let (pdf_a, _) = render_brochure_once();
    let (pdf_b, _) = render_brochure_once();
    assert_eq!(
        pdf_a.len(),
        pdf_b.len(),
        "brochure: two renders disagree on length: {} vs {}",
        pdf_a.len(),
        pdf_b.len(),
    );
    assert!(
        pdf_a == pdf_b,
        "brochure: two renders must produce byte-identical PDFs (determinism)",
    );
    eprintln!(
        "issue82  [determinism] two renders byte-equal ({} bytes) OK",
        pdf_a.len(),
    );
}

#[test]
fn brochure_body_text_round_trips_through_pdf_extract() {
    // Issue 65 — pdf-extract recovers ≥ 90 % of the source word
    // tokens. The brochure's body has ~80 distinct content words;
    // the threshold matches the oracle.
    let pdf = brochure_pdf();
    let extracted =
        pdf_extract::extract_text_from_mem(pdf).expect("pdf-extract must read the brochure PDF");
    let extracted_tokens: std::collections::HashSet<String> =
        tokens(&extracted).into_iter().collect();

    // Source words drawn from the brochure HTML — kept as a fixed
    // wordlist so the threshold check is reproducible regardless of
    // how the fixture's prose evolves. Words appear verbatim in
    // brand_brochure.html (case-insensitive).
    const SOURCE_WORDS: &[&str] = &[
        "annual",
        "report",
        "pantone",
        "sample",
        "multiply",
        "overlay",
        "cover",
        "photograph",
        "untagged",
        "raster",
        "rendered",
        "through",
        "bundled",
        "fallback",
        "editorial",
        "press",
        "side",
        "pipeline",
        "lead",
        "paragraph",
        "tinted",
        "body",
        "colour",
        "panel",
        "below",
        "paints",
        "swatch",
        "maps",
        "directly",
        "four",
        "component",
        "pure",
        "black",
        "overprint",
        "plate",
        "sits",
        "coloured",
        "plates",
        "instead",
        "knocking",
        "them",
        "coated",
        "fogra",
    ];
    let mut matched = 0usize;
    let mut missing: Vec<&str> = Vec::new();
    for w in SOURCE_WORDS {
        if extracted_tokens.contains(*w) {
            matched += 1;
        } else {
            missing.push(w);
        }
    }
    let ratio = matched as f32 / SOURCE_WORDS.len() as f32;
    eprintln!(
        "issue82  [text-oracle] pdf-extract {}/{} = {:.2}% (>= {:.0}%)",
        matched,
        SOURCE_WORDS.len(),
        ratio * 100.0,
        WORD_OVERLAP_THRESHOLD * 100.0,
    );
    assert!(
        ratio >= WORD_OVERLAP_THRESHOLD,
        "brochure: text-extraction ratio {:.2}% below the Issue 65 oracle \
         threshold {:.0}%. Missing tokens: {:?}.\nExtracted text:\n{}",
        ratio * 100.0,
        WORD_OVERLAP_THRESHOLD * 100.0,
        missing,
        extracted,
    );
}

#[test]
fn brochure_render_meets_phase4_performance_target() {
    // Spec §4.1 caps Phase 4 deliverable render at 5 s; observed is
    // ~80 ms on darwin-arm64. The assertion is a 1 s ceiling — a
    // 10× safety margin over the observed value while still well
    // under the spec cap. Catches catastrophic regressions
    // (accidental quadratic in the spot-colour or overprint pass)
    // without flagging routine CI noise.
    let (pdf, elapsed) = render_brochure_once();
    eprintln!(
        "issue82  [perf] brochure render: {:?} ({} bytes)",
        elapsed,
        pdf.len(),
    );
    assert!(
        elapsed < std::time::Duration::from_secs(1),
        "brochure: render time {:?} exceeds the Phase 4 1 s soft ceiling \
         (spec §4.1 hard cap is 5 s). A regression this large usually \
         means a quadratic in the cascade or emit pass.",
        elapsed,
    );
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "brochure: render time {:?} exceeds the spec §4.1 5 s deliverable cap",
        elapsed,
    );
}

//! Issue 106 — Adobe Acrobat Pro Preflight, automated byte-level
//! proxies.
//!
//! The Phase 5 acceptance bullet for Issue 106 asks the `brand_brochure`
//! fixture to pass Acrobat Pro Preflight "Convert to PDF/X-4" with
//! zero errors. CI has no Acrobat Pro licence (DEVIATIONS entry
//! **106.A**); this test file is the spec's documented substitute —
//! a small suite of byte-grep assertions on the four headline
//! surfaces Acrobat's PDF/X-4 profile keys on:
//!
//! 1. `pdfxid:GTS_PDFXVersion` is present and carries the value
//!    `PDF/X-4` (ISO 15930-7:2010 §6.2.4 — the one identifier
//!    PDF/X-4 readers recognise the file by). The spec brief calls
//!    this surface `pdfx:GTS_PDFXVersion`; the engine emits the
//!    correctly-namespaced `pdfxid:` form per Issue 105 — both
//!    forms are accepted by the assertion.
//! 2. `GTS_PDFXConformance` is **absent**. PDF/X-1a:2003 declared a
//!    conformance level alongside the version; ISO 15930-7:2010
//!    dropped the descriptor for PDF/X-4 (one part, one
//!    conformance), and Acrobat's PDF/X-4 profile flags its
//!    presence as a spurious legacy carry-over.
//! 3. `pdfaid:part` is **absent**. The engine does NOT claim PDF/A
//!    conformance (DEVIATIONS 55.4 — veraPDF runs PDF/A-4 as the
//!    closest structural overlap, but the engine itself emits no
//!    PDF/A identification schema). A stray `pdfaid:part` would
//!    trip Acrobat's profile because PDF/A and PDF/X coexistence
//!    requires both schemas to validate against their own rule
//!    sets, which the engine deliberately does not target.
//! 4. The Info dict's `/Trapped` carries a definite value (`/True`
//!    or `/False`), never the PDF/X-4-forbidden `/Unknown` and
//!    never absent. PDF/X-4 §6.2.6 — Acrobat's profile lists
//!    `/Trapped /Unknown` and missing-`/Trapped` as separate error
//!    rows.
//!
//! Render flow templated from `tests/pdfx4_forbidden_annotations.rs`
//! — same `Engine::builder().with_asset_resolver(...).build()`
//! pattern, with the addition of the FOGRA39 output intent + the
//! brochure's two external assets (the bundled FOGRA39 ICC profile
//! and the cover-photo PNG) because `brand_brochure.html` references
//! both.
//!
//! ## Conformance mode (Issue 450 audit)
//!
//! Proxy 3 (`pdfaid:part` absent) is **PDF/X-4-specific**: it is exactly
//! the property an A-2b render must *carry*. `render_brand_brochure`
//! builds with `Engine::builder()` and never calls `with_conformance`,
//! so it always observes the default
//! [`ConformanceTarget::PdfX4`](otisk::ConformanceTarget::PdfX4) — the
//! assertions here are correct for that mode and must not be
//! parameterised over the target. Acrobat's *PDF/A-2b* profile is a
//! different rule set; the automated stand-in for it is not a byte-grep
//! proxy at all but the real thing — veraPDF's native `-f 2b` profile in
//! `verapdf_pdfa2b.rs` — so no A-2b counterpart is added here.
//!
//! Run:
//! ```text
//! cargo test -p otisk --test acrobat_preflight_proxies -- --nocapture
//! ```
//!
//! No Cargo feature gate — these tests run on the default suite so a
//! regression that flipped any of the four headline surfaces is
//! caught on every PR, not just on the `visual_regression` /
//! `verapdf` paths.
//!
//! See `docs/acrobat-preflight-checklist.md` for the manual pass that
//! Phase 6 will execute against the same fixture once a licence is
//! available, and DEVIATIONS entry 106.A for the deferral rationale.

use std::path::PathBuf;

use otisk::{AssetResolver, ColorProfile, Engine, InMemoryResolver};

/// Repo-relative path to `tests/fixtures/visual/<name><suffix>`.
fn fixture_path(name: &str, suffix: &str) -> PathBuf {
    let mut p = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    p.push("tests");
    p.push("fixtures");
    p.push("visual");
    p.push(format!("{name}{suffix}"));
    p
}

/// Build the asset resolver the brochure expects — same shape as
/// `tests/cmyk_deliverable.rs::brochure_resolver` and
/// `tests/support/fixture_assets.rs::brand_brochure`.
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

/// Render `brand_brochure` under the FOGRA39 output intent — the
/// deliverable configuration Acrobat's PDF/X-4 profile would see.
fn render_brand_brochure() -> Vec<u8> {
    let html = std::fs::read_to_string(fixture_path("brand_brochure", ".html"))
        .expect("read brand_brochure.html");
    let css = std::fs::read_to_string(fixture_path("brand_brochure", ".css"))
        .expect("read brand_brochure.css");
    let engine = Engine::builder()
        .with_asset_resolver(brochure_resolver())
        .with_color_profile(ColorProfile::Fogra39)
        .build()
        .expect("default builder must succeed");
    engine
        .render(&html, &css)
        .expect("brand_brochure must render under FOGRA39")
        .bytes
}

/// `true` iff `haystack` contains the byte substring `needle`.
fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && needle.len() <= haystack.len()
        && haystack.windows(needle.len()).any(|w| w == needle)
}

// -----------------------------------------------------------------------------
// Tests
// -----------------------------------------------------------------------------

/// Acrobat PDF/X-4 row "GTS_PDFXVersion missing" — the brochure's
/// XMP packet must carry the PDF/X identifier with the value
/// `PDF/X-4`. The engine emits the ISO-15930-7-correct `pdfxid:`
/// namespace prefix (Issue 105 closed the loop on this); older
/// `pdfx:` callouts in the spec brief are accepted to keep the test
/// honest against either form.
#[test]
fn brochure_xmp_declares_gts_pdfxversion_pdf_x_4() {
    let pdf = render_brand_brochure();
    assert!(
        pdf.starts_with(b"%PDF-1.7"),
        "brochure must start with %PDF-1.7"
    );

    // Element-with-value byte tokens — Issue 105 emits the namespaced
    // `pdfxid:` form (correct per ISO 15930-7:2010 §6.2.4); the older
    // `pdfx:` prefix is accepted for forward-compatibility with any
    // future namespace shuffle that does not change the semantics.
    let token_pdfxid = b"<pdfxid:GTS_PDFXVersion>PDF/X-4</pdfxid:GTS_PDFXVersion>";
    let token_pdfx = b"<pdfx:GTS_PDFXVersion>PDF/X-4</pdfx:GTS_PDFXVersion>";
    assert!(
        contains(&pdf, token_pdfxid) || contains(&pdf, token_pdfx),
        "brochure XMP must declare GTS_PDFXVersion = PDF/X-4 \
         (either pdfxid: or pdfx: namespace); searched for both tokens",
    );

    // Sanity — the bare value `PDF/X-4` appears somewhere in the
    // byte stream too. Catches a regression that mangles the XMP
    // element but leaves the namespace prefixes intact.
    assert!(
        contains(&pdf, b"PDF/X-4"),
        "brochure must contain the literal `PDF/X-4` somewhere in the byte stream",
    );
}

/// Acrobat PDF/X-4 row "GTS_PDFXConformance present on a PDF/X-4
/// file" — Issue 105 closed this loop by removing the descriptor
/// from the XMP packet. PDF/X-1a:2003 declared it; ISO 15930-7:2010
/// dropped it for PDF/X-4 (one part, one conformance). A stray
/// `GTS_PDFXConformance` would trip Acrobat's profile.
#[test]
fn brochure_xmp_does_not_declare_gts_pdfxconformance() {
    let pdf = render_brand_brochure();

    // We grep for the bare Name (no namespace prefix) so neither the
    // legacy `pdfx:` nor the namespaced `pdfxid:` form can slip
    // through. PDF/X-1a-only descriptor — must NOT appear anywhere
    // in the byte stream, XMP element or otherwise.
    assert!(
        !contains(&pdf, b"GTS_PDFXConformance"),
        "brochure must NOT declare PDF/X-1a-only GTS_PDFXConformance \
         (ISO 15930-7:2010 §6.2.4 drops the descriptor for PDF/X-4)",
    );

    // Also pin the namespaced forms explicitly so the rationale is
    // legible in the panic message if this regresses.
    for tok in [
        &b"pdfxid:GTS_PDFXConformance"[..],
        &b"pdfx:GTS_PDFXConformance"[..],
    ] {
        assert!(
            !contains(&pdf, tok),
            "brochure must NOT carry `{}` in its XMP packet",
            String::from_utf8_lossy(tok),
        );
    }
}

/// Acrobat PDF/X-4 row "PDF/A identification schema present without
/// PDF/A conformance" — the engine does not claim PDF/A (DEVIATIONS
/// 55.4 — veraPDF runs PDF/A-4 only as the closest structural
/// overlap, but the engine itself emits no `pdfaid` schema). A stray
/// `pdfaid:part` declaration would trip Acrobat's profile because
/// it would oblige the file to validate against PDF/A's own rule
/// set, which the engine deliberately does not target.
#[test]
fn brochure_xmp_does_not_declare_pdfa_identification() {
    let pdf = render_brand_brochure();

    // The three load-bearing PDF/A identification surfaces — match
    // the set the XMP unit test in `pdf::xmp::tests` already pins
    // (`forbidden_tokens` there).
    for forbidden in [
        &b"pdfaid:part"[..],
        &b"pdfaid:conformance"[..],
        &b"xmlns:pdfaid"[..],
    ] {
        assert!(
            !contains(&pdf, forbidden),
            "brochure must NOT declare `{}` (engine does not claim PDF/A \
             conformance; DEVIATIONS 55.4)",
            String::from_utf8_lossy(forbidden),
        );
    }
}

/// Acrobat PDF/X-4 row "Trapped is /Unknown or missing" — the Info
/// dict's `/Trapped` Name must carry `/True` or `/False`. The engine
/// emits `/Trapped /False` unconditionally (pdf-writer's
/// `TrappingStatus::NotTrapped`) because the engine never
/// trapping-overprints its own output; this test pins that
/// invariant against a future regression that flipped the emit to
/// `/Unknown` or dropped the Name entirely.
#[test]
fn brochure_info_dict_trapped_is_definite() {
    let pdf = render_brand_brochure();

    // The `/Trapped` Name must be present.
    assert!(
        contains(&pdf, b"/Trapped"),
        "brochure Info dict must carry `/Trapped` (PDF/X-4 §6.2.6 \
         — never absent)",
    );

    // The value MUST be `/True` or `/False`; `/Unknown` is forbidden.
    let trapped_true = contains(&pdf, b"/Trapped /True") || contains(&pdf, b"/Trapped/True");
    let trapped_false = contains(&pdf, b"/Trapped /False") || contains(&pdf, b"/Trapped/False");
    assert!(
        trapped_true || trapped_false,
        "brochure `/Trapped` must be `/True` or `/False` (PDF/X-4 \
         §6.2.6 forbids `/Unknown`); neither token found",
    );
    assert!(
        !contains(&pdf, b"/Trapped /Unknown") && !contains(&pdf, b"/Trapped/Unknown"),
        "brochure `/Trapped` must NEVER be `/Unknown` (PDF/X-4 §6.2.6)",
    );

    // The XMP packet's mirror surface `<pdf:Trapped>` must agree
    // with the Info dict. Issue 105's XMP emit writes `False`
    // verbatim; pinning the value here keeps the Info dict and the
    // XMP packet from drifting (Acrobat warns on Info/XMP
    // disagreement separately, and one of them being `Unknown`
    // would still trip the PDF/X-4 row).
    assert!(
        contains(&pdf, b"<pdf:Trapped>False</pdf:Trapped>")
            || contains(&pdf, b"<pdf:Trapped>True</pdf:Trapped>"),
        "brochure XMP `<pdf:Trapped>` must mirror the Info dict \
         with `False` or `True`",
    );
}

/// Cross-cutting determinism guard — the four headline surfaces
/// above are computed deterministically from `EmitOptions`, so two
/// renders must produce the same verdict on each assertion. Pins
/// the Issue 106 proxies into the existing determinism contract
/// (Issue 30 / WASM parity / `pipeline_tests::output_is_deterministic_across_runs`).
#[test]
fn acrobat_proxy_assertions_are_deterministic_across_runs() {
    let a = render_brand_brochure();
    let b = render_brand_brochure();
    assert_eq!(
        a.len(),
        b.len(),
        "two renders disagree on length: {} vs {} — Issue 106 proxies \
         require deterministic emit",
        a.len(),
        b.len(),
    );
    assert!(
        a == b,
        "two renders must produce byte-identical PDFs — Issue 106 \
         proxies are only meaningful over a deterministic emit",
    );
}

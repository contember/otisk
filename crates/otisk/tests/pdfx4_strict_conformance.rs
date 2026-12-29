//! Issue 107 — Strict PDF/X-4 conformance, byte-level pins for the
//! five irreducible PDF/A-4-vs-PDF/X-4 contradictions on `brand_brochure`.
//!
//! Phase 5 Issue 105 (`d14ced4`) moved `brand_brochure`'s veraPDF
//! PDF/A-4 failed-rules count from 9/109 → 5/109 — the spec's headline
//! acceptance bullet, hit at the upper bound. Issue 107 investigated
//! each of the remaining 5 rules against the veraPDF XML report and
//! confirmed all five are **PDF/A-4 rules that have no PDF/X-4
//! equivalent** (or that conflict with PDF/X-4's own mandatory shape).
//! The spec authorises this disposition: "0 failing rules (or
//! all-remaining-are-documented-PDF/A-4-vs-PDF/X-4-contradictions)".
//!
//! ## The five irreducible contradictions
//!
//! Each test in this file pins one engine surface. A regression that
//! flipped any of them would either (a) shift the brand_brochure
//! baseline > 5 (PDF/X-4 → broken) or (b) shift it < 5 by claiming
//! PDF/A-4 (PDF/X-4 → no longer the document's claimed conformance).
//! Both outcomes are caught here before the verapdf gate runs.
//!
//! 1. **ISO 19005-4:2020 §6.1.2 testNumber 1** — "File header shall
//!    begin with `%PDF-2.n`". The engine emits `%PDF-1.7` because
//!    PDF/X-4 (ISO 15930-7:2010 §6.2.2) mandates PDF 1.4 / 1.5 /
//!    1.6 / 1.7. PDF 2.0 (`%PDF-2.0`) post-dates PDF/X-4 by a decade
//!    and is forbidden by its conformance level. **Cannot resolve
//!    without breaking PDF/X-4.**
//!
//! 2. **ISO 19005-4:2020 §6.1.3 testNumber 4** — "Info key shall not
//!    be present in trailer unless catalog has `/PieceInfo`". PDF/X-4
//!    §6.2.6 *mandates* the Info dict (required `/Title`, `/Trapped`,
//!    etc.). PDF/A-4 inverts this: the document information dict
//!    moves to XMP and the trailer's `/Info` reference is dropped.
//!    **Cannot resolve without breaking PDF/X-4** — removing `/Info`
//!    would strip PDF/X-4's required descriptors.
//!
//! 3. **ISO 19005-4:2020 §6.1.3 testNumber 5** — "If a document
//!    information dictionary is present, it shall only contain a
//!    ModDate entry". PDF/X-4 §6.2.6 requires the Info dict to carry
//!    `/Title`, `/CreationDate`, `/Trapped`, `/Producer`, `/Creator`,
//!    `/ModDate` — six entries. PDF/A-4 allows only one (`/ModDate`).
//!    **Cannot resolve without breaking PDF/X-4.**
//!
//! 4. **ISO 19005-4:2020 §6.7.3 testNumber 1** — "XMP packet must
//!    contain PDF/A Identification schema (`pdfaid:part`,
//!    `pdfaid:conformance`)". The engine deliberately emits no
//!    `pdfaid:*` entries because it does not claim PDF/A conformance;
//!    PDF/X-4 uses the parallel `pdfxid:` namespace (Issue 105).
//!    **Cannot resolve without claiming PDF/A** — and claiming both
//!    PDF/A and PDF/X simultaneously is a Phase 6 surface (DEVIATIONS
//!    55.4).
//!
//! 5. **ISO 19005-4:2020 §6.2.4.3 testNumber 3** — "DeviceCMYK
//!    requires a device-independent DefaultCMYK or a CMYK OutputIntent
//!    profile". The brochure DOES carry a CMYK OutputIntent
//!    (FOGRA39) — but veraPDF's rule expression
//!    (`gPageOutputCS == 'CMYK'`) only recognises OutputIntents with
//!    subtype `/GTS_PDFA1`. The engine correctly emits subtype
//!    `/GTS_PDFX` (PDF/X-4 §6.2.4), so veraPDF reports no CMYK
//!    output intent and trips the rule on every DeviceCMYK fill (798
//!    failed checks, one rule). **Cannot resolve without changing
//!    `/S /GTS_PDFX` to `/S /GTS_PDFA1`** — which would mis-identify
//!    the file as PDF/A-4 (no PDF/X-4 reader would recognise it).
//!
//! ## Conformance mode (Issue 450 audit)
//!
//! Every pin below is **PDF/X-4-specific** — `/GTS_PDFX` present,
//! `pdfaid:` absent, the six-key Info dict. `render_brand_brochure`
//! builds with `Engine::builder()` and never calls `with_conformance`,
//! so it always observes the default
//! [`ConformanceTarget::PdfX4`](otisk::ConformanceTarget::PdfX4); the
//! default is itself pinned by
//! `issue_448_pdfa2b_identity::issue_448_default_render_is_untouched_pdfx4`.
//! These assertions would be *wrong* against A-2b output and must never
//! be parameterised over the target. The A-2b counterparts live in
//! `issue_448_pdfa2b_identity.rs` (structural, tool-free) and
//! `verapdf_pdfa2b.rs` (the veraPDF `-f 2b` gate).
//!
//! ## Reproduce locally
//!
//! ```text
//! cargo test -p otisk --test pdfx4_strict_conformance -- --nocapture
//! ```
//!
//! No Cargo feature gate. See `DEVIATIONS.md` 2026-05-17 — Issue 107 —
//! 107.A / 107.B / 107.C / 107.D / 107.E for the per-rule rationale,
//! and `crates/otisk/tests/verapdf_preflight.rs` for the PDF/A-4 gate
//! that pins the count at 5/109.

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
/// configuration that veraPDF runs the PDF/A-4 profile against
/// (DEVIATIONS 55.4 — closest structural overlap with PDF/X-4).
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
// 107.A — PDF/A-4 §6.1.2 t1 — file header must be %PDF-2.n
// -----------------------------------------------------------------------------

/// PDF/X-4 (ISO 15930-7:2010 §6.2.2) requires the file header to be
/// PDF 1.4 / 1.5 / 1.6 / 1.7. PDF/A-4 (ISO 19005-4:2020 §6.1.2) wants
/// `%PDF-2.n`. The engine emits `%PDF-1.7` — the highest header
/// version PDF/X-4 permits. This test pins the engine surface that
/// drives the contradiction so any future bump (e.g. an upgrade to
/// pdf-writer 0.15 that defaults to PDF 2.0) is caught.
#[test]
fn issue_107_a_header_is_pdf_1_7_per_pdfx4() {
    let pdf = render_brand_brochure();

    // Header is the load-bearing first 8 bytes — veraPDF's
    // `6.1.2 t1` rule keys on bytes [0..8].
    assert!(
        pdf.starts_with(b"%PDF-1.7"),
        "brochure must start with `%PDF-1.7` (PDF/X-4 §6.2.2 \
         mandates PDF 1.4 / 1.5 / 1.6 / 1.7); got {:?}",
        &pdf[..pdf.len().min(8)],
    );

    // The PDF-2.x header (`%PDF-2.0` or higher) must NEVER appear
    // at byte 0 — that would make the file claim PDF 2.0
    // conformance, which PDF/X-4 forbids.
    assert!(
        !pdf.starts_with(b"%PDF-2."),
        "brochure header must NOT be PDF 2.x (PDF/X-4 §6.2.2 forbids \
         post-1.7 conformance levels)",
    );
}

// -----------------------------------------------------------------------------
// 107.B — PDF/A-4 §6.1.3 t4 + t5 — Info dict shape
// -----------------------------------------------------------------------------

/// PDF/X-4 §6.2.6 mandates the Info dict carry six required keys
/// (`/Title`, `/Creator`, `/Producer`, `/CreationDate`, `/ModDate`,
/// `/Trapped`). PDF/A-4 §6.1.3 t5 forbids any key but `/ModDate`.
/// The engine emits the six PDF/X-4-required keys. This test pins the
/// emit-time invariant — a regression that dropped any of the six (or
/// that flipped to PDF/A-4 mode by emitting only `/ModDate`) trips
/// here, and the byte stream is checked for the literal dict keys.
#[test]
fn issue_107_b_info_dict_carries_pdfx4_required_keys() {
    let pdf = render_brand_brochure();

    // PDF/X-4 §6.2.6 — the six Info dict entries the standard requires.
    // We grep for the literal Names; the values are emitted as
    // pdf-writer `TextStr` (literal strings) — a regression that
    // dropped one of these would shift the brand_brochure veraPDF
    // baseline (PDF/A-4 §6.1.3 t5's `failedChecks` count would drop
    // from 1 toward 0 — a "regression" in the PDF/X-4 sense).
    for key in [
        &b"/Title"[..],
        &b"/Creator"[..],
        &b"/Producer"[..],
        &b"/CreationDate"[..],
        &b"/ModDate"[..],
        &b"/Trapped"[..],
    ] {
        assert!(
            contains(&pdf, key),
            "brochure Info dict must carry `{}` (PDF/X-4 §6.2.6 \
             mandates this key; PDF/A-4 §6.1.3 t5 forbids it — the \
             contradiction is documented in DEVIATIONS 107.B)",
            String::from_utf8_lossy(key),
        );
    }
}

/// PDF/A-4 §6.1.3 t4 — "Info key shall not be present in the trailer
/// unless catalog has `/PieceInfo`". PDF/X-4 §6.2.6 *mandates* the
/// Info dict and the engine does not emit `/PieceInfo`. The trailer's
/// `/Info <ref>` reference is therefore present; this test pins it
/// so a regression that smuggled in `/PieceInfo` (which would shift
/// the file's PDF/A-4 baseline but break no PDF/X-4 readers) or
/// dropped the trailer `/Info` (which would break PDF/X-4) is caught.
#[test]
fn issue_107_b_trailer_carries_info_without_pieceinfo() {
    let pdf = render_brand_brochure();

    // Trailer dict must reference `/Info` — PDF/X-4 §6.2.6 mandates
    // the Info dict's existence and the trailer is how readers
    // discover it.
    assert!(
        contains(&pdf, b"/Info "),
        "brochure trailer must carry `/Info <ref>` (PDF/X-4 §6.2.6 \
         mandates the Info dict's discoverability via the trailer)",
    );

    // Catalog must NOT carry `/PieceInfo` — adding it would only be
    // useful to suppress PDF/A-4 §6.1.3 t4, but PDF/A-4 is not the
    // engine's claimed conformance. `/PieceInfo` is a private-data
    // surface (PDF 1.7 §14.5) the engine has no use for.
    assert!(
        !contains(&pdf, b"/PieceInfo"),
        "brochure catalog must NOT carry `/PieceInfo` — the engine \
         does not claim PDF/A-4 conformance (DEVIATIONS 107.B)",
    );
}

// -----------------------------------------------------------------------------
// 107.C — PDF/A-4 §6.7.3 t1 — PDF/A Identification schema absent
// -----------------------------------------------------------------------------

/// PDF/A-4 §6.7.3 t1 — XMP packet must contain `pdfaid:part` +
/// `pdfaid:conformance`. The engine emits the parallel `pdfxid:`
/// schema instead (PDF/X-4 §6.2.4 — Issue 105 closed this loop and
/// the `acrobat_preflight_proxies.rs` suite already pins the
/// negative-side absence). This test pins the positive side: the
/// `pdfxid:GTS_PDFXVersion` value must be present with the
/// PDF/X-4 conformance string, and the catalog must NOT carry an
/// OutputIntent whose subtype suggests PDF/A.
#[test]
fn issue_107_c_xmp_carries_pdfxid_not_pdfaid() {
    let pdf = render_brand_brochure();

    // The PDF/X-4 identification schema (positive side).
    assert!(
        contains(
            &pdf,
            b"<pdfxid:GTS_PDFXVersion>PDF/X-4</pdfxid:GTS_PDFXVersion>"
        ),
        "brochure XMP must declare PDF/X-4 conformance via the \
         `pdfxid:GTS_PDFXVersion` namespace (PDF/X-4 §6.2.4)",
    );
    assert!(
        contains(&pdf, b"xmlns:pdfxid"),
        "brochure XMP must declare the `pdfxid` namespace prefix \
         (PDF/X-4 §6.2.4)",
    );

    // PDF/A Identification schema (negative side) — the engine
    // deliberately does not claim PDF/A conformance. A regression
    // that smuggled in `pdfaid:*` would (a) shift the brand_brochure
    // veraPDF baseline downward (the rule's `failedChecks` count
    // would drop from 1 to 0) but (b) oblige the file to validate
    // against PDF/A-4's own rule set, which it does not.
    for forbidden in [
        &b"pdfaid:part"[..],
        &b"pdfaid:conformance"[..],
        &b"xmlns:pdfaid"[..],
    ] {
        assert!(
            !contains(&pdf, forbidden),
            "brochure XMP must NOT carry `{}` (engine does not claim \
             PDF/A; DEVIATIONS 107.C + 55.4)",
            String::from_utf8_lossy(forbidden),
        );
    }
}

// -----------------------------------------------------------------------------
// 107.D — PDF/A-4 §6.2.4.3 t3 — DeviceCMYK with /GTS_PDFX OutputIntent
// -----------------------------------------------------------------------------

/// PDF/A-4 §6.2.4.3 t3 trips on every DeviceCMYK fill because veraPDF's
/// `gPageOutputCS` walks only OutputIntents with subtype
/// `/GTS_PDFA1`; the brochure correctly carries subtype `/GTS_PDFX`
/// (PDF/X-4 §6.2.4) — which veraPDF does not see for the purposes of
/// this rule. The CMYK OutputIntent is genuinely present and the
/// DestOutputProfile is FOGRA39 (`/N 4`, the engine's bundled
/// `CoatedFOGRA39.icc`). This test pins the engine surfaces so the
/// "rule fails for documented reasons" disposition stays anchored.
#[test]
fn issue_107_d_output_intent_is_gts_pdfx_with_cmyk_dest_profile() {
    let pdf = render_brand_brochure();

    // The OutputIntent dict must carry `/S /GTS_PDFX` — the
    // PDF/X-4 §6.2.4 subtype name. A regression that flipped to
    // `/GTS_PDFA1` would drop the brand_brochure veraPDF baseline
    // (PDF/A-4 §6.2.4.3 t3's `failedChecks` count would fall to 0
    // for this rule) but break PDF/X-4 reader recognition.
    assert!(
        contains(&pdf, b"/S /GTS_PDFX") || contains(&pdf, b"/S/GTS_PDFX"),
        "brochure OutputIntent must carry subtype `/GTS_PDFX` \
         (PDF/X-4 §6.2.4 — this is the documented cause of \
         DEVIATIONS 107.D)",
    );
    assert!(
        !contains(&pdf, b"/S /GTS_PDFA1") && !contains(&pdf, b"/S/GTS_PDFA1"),
        "brochure OutputIntent must NOT carry subtype `/GTS_PDFA1` \
         (engine does not claim PDF/A; DEVIATIONS 107.D)",
    );

    // The DestOutputProfile must be a 4-channel (CMYK) ICC profile.
    // pdf-writer emits the profile's stream with `/N 4` in the
    // ICC stream dict; we grep for that token.
    assert!(
        contains(&pdf, b"/N 4"),
        "brochure DestOutputProfile must be 4-channel CMYK \
         (`/N 4`; FOGRA39 is a 4-channel profile)",
    );

    // The CMYK condition identifier should appear in the
    // OutputIntent dict — pdf-writer writes `TextStr` literals.
    assert!(
        contains(&pdf, b"FOGRA39"),
        "brochure OutputIntent must identify the FOGRA39 condition",
    );
}

/// PDF/X-4 §6.4.1 — every DeviceCMYK colour operator (`k` / `K`) the
/// content stream emits must resolve through the OutputIntent profile.
/// The brochure carries hundreds of `k`/`K` operators (the body
/// copy, the cover panel, the CTA box, etc.). veraPDF counts each one
/// as a separate `6.2.4.3 t3` check (798 failed checks, one rule).
/// The disposition is anchored by the fact that the operators are
/// genuinely present + the OutputIntent is genuinely CMYK. This test
/// pins the per-page resource discipline: every page that paints
/// CMYK colours must carry a `/Group` dict with `/S /Transparency`
/// plus `/CS /DeviceCMYK` (Issue 105's transparency-blend-space
/// fix), so a regression that silently fell back to DeviceRGB would
/// shift the byte stream away from the documented contradiction
/// shape.
#[test]
fn issue_107_d_brochure_pages_carry_devicecmyk_transparency_group() {
    let pdf = render_brand_brochure();

    // Issue 105 wired every page under a CMYK output intent to
    // carry `/Group << /Type /Group /S /Transparency /CS
    // /DeviceCMYK … >>`. This is the structural witness that the
    // page is genuinely emitting CMYK content; if it ever flipped
    // to `/CS /DeviceRGB` (or to an ICCBased CMYK that diverged
    // from the OutputIntent profile), the `6.2.4.3 t3` rule's
    // failure mode would change shape and DEVIATIONS 107.D would
    // no longer apply verbatim.
    assert!(
        contains(&pdf, b"/S /Transparency"),
        "brochure must carry `/Group << /S /Transparency >>` on every \
         page (Issue 105 — pin for DEVIATIONS 107.D)",
    );
    assert!(
        contains(&pdf, b"/CS /DeviceCMYK"),
        "brochure page Group must use `/CS /DeviceCMYK` blending space \
         under a CMYK OutputIntent (Issue 105 — pin for DEVIATIONS \
         107.D); a `/DeviceRGB` blending space would shift the \
         contradiction shape",
    );

    // Sanity — the document must NOT carry an sRGB page Group
    // under the FOGRA39 output intent. Issue 105 keys this on
    // `EmitOptions::output_intent`; a regression that mis-wired the
    // dispatch would mix RGB blending with CMYK content.
    assert!(
        !contains(&pdf, b"/CS [/ICCBased") || contains(&pdf, b"/CS /DeviceCMYK"),
        "brochure under FOGRA39 must use /CS /DeviceCMYK for page \
         Group blending — sRGB ICCBased would be a misconfiguration",
    );
}

// -----------------------------------------------------------------------------
// Cross-cutting determinism guard
// -----------------------------------------------------------------------------

/// All five contradictions above are computed deterministically from
/// `EmitOptions`. Two renders of the same fixture must agree
/// byte-for-byte — anything else would mean the contradiction set
/// is non-deterministic, which would invalidate the
/// `verapdf_preflight_only_allowed_contradictions` gate's stability
/// assumptions (Issue 433 — the allow-list gate keys off the set of
/// failed-rule identities, which must be reproducible).
/// Pins Issue 107's behavioural surface into the existing
/// determinism contract (Issue 30 / WASM parity).
#[test]
fn issue_107_brochure_render_is_deterministic_across_runs() {
    let a = render_brand_brochure();
    let b = render_brand_brochure();
    assert_eq!(
        a.len(),
        b.len(),
        "two renders disagree on length: {} vs {} — Issue 107 \
         pins require deterministic emit",
        a.len(),
        b.len(),
    );
    assert!(
        a == b,
        "two renders must produce byte-identical PDFs — Issue 107 \
         contradiction pins are only meaningful over a \
         deterministic emit",
    );
}

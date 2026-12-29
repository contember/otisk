//! Issue 448 — PDF/A-2b **document identity** through the public
//! `otisk::Engine` surface.
//!
//! Issue 447 threaded the inert `ConformanceTarget` carrier; this issue
//! is its first consumer. Under
//! [`ConformanceTarget::PdfA2b`](otisk::ConformanceTarget::PdfA2b) the
//! emitter changes exactly three things, all *identity*:
//!
//! 1. the XMP identification namespace — `pdfxid:` (NPES) → `pdfaid:`
//!    (AIIM);
//! 2. the identification property — `pdfxid:GTS_PDFXVersion = PDF/X-4`
//!    → `pdfaid:part = 2` + `pdfaid:conformance = B` (ISO 19005-2
//!    §6.6.4);
//! 3. `pdf:Trapped` — dropped from the XMP packet (ISO 19005-2
//!    §6.6.2.3.1: veraPDF's PDF/A-2 model does not treat it as a
//!    predefined Adobe-PDF-schema property). The **Info dict**
//!    `/Trapped /False` stays — PDF/A-2's Info↔XMP consistency rule
//!    (§6.6.2.1) does not cover `Trapped`, so PDF/X-4 §6.2.6's Info
//!    requirement and PDF/A-2b's XMP restriction do not collide.
//!
//! …plus the `/OutputIntents` `/S` subtype `/GTS_PDFX` → `/GTS_PDFA1`
//! (ISO 19005-2 §6.2.2 retains the PDF/A-1 subtype value). That last one
//! is what makes veraPDF's PDF/A colour-space walk *see* the embedded
//! `DestOutputProfile` at all — with `/S /GTS_PDFX` it reports every
//! DeviceCMYK fill as "used without an output intent profile".
//!
//! Nothing structural moves: same `%PDF-1.7` header (correct for
//! PDF/A-2), same Info dict, same page tree, same `/ID`.
//!
//! The veraPDF proof of these bytes (`verapdf -f 2b` →
//! `failedRules="0"`) is Issue 450's CI gate; this file is the
//! tool-independent structural pin that runs on every `cargo test`.

use otisk::{ColorProfile, ConformanceTarget, Engine, RenderOptions};

/// A document with enough surface (text, a background, a border, a
/// nested block) that a metadata leak anywhere in the emit path shows up
/// as a content divergence.
const HTML: &str = "<html><body><h1>Konformita</h1><p>Příliš žluťoučký kůň \
                    úpěl ďábelské ódy.</p><div class=\"box\"><span>x</span></div></body></html>";
const CSS: &str = ".box { background: #eef; border: 1pt solid #334; padding: 4pt; } \
                   h1 { font-size: 18pt; } p { font-size: 11pt; }";

fn render(target: ConformanceTarget, profile: ColorProfile) -> Vec<u8> {
    Engine::builder()
        .with_color_profile(profile)
        .with_conformance(target)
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

/// Assert `needle` is present, with a message naming the target.
fn assert_has(pdf: &[u8], needle: &[u8], target: ConformanceTarget) {
    assert!(
        contains(pdf, needle),
        "{target:?} PDF must contain {:?}",
        String::from_utf8_lossy(needle),
    );
}

/// Assert `needle` is absent, with a message naming the target.
fn assert_lacks(pdf: &[u8], needle: &[u8], target: ConformanceTarget) {
    assert!(
        !contains(pdf, needle),
        "{target:?} PDF must NOT contain {:?}",
        String::from_utf8_lossy(needle),
    );
}

/// **The headline acceptance test.** An A-2b render carries the PDF/A
/// identification schema and the `/GTS_PDFA1` output-intent subtype, and
/// carries no residue of the PDF/X-4 claim. Run under every colour
/// profile, since the FOGRA39 lane is the one veraPDF validates clean.
#[test]
fn issue_448_pdfa2b_render_claims_pdfa_and_nothing_else() {
    for profile in [
        ColorProfile::SrgbOnly,
        ColorProfile::Fogra39,
        ColorProfile::SwopV2,
    ] {
        let pdf = render(ConformanceTarget::PdfA2b, profile);
        let t = ConformanceTarget::PdfA2b;

        // (1) + (2) — the AIIM identification schema, with the exact
        // part/conformance pair. The values matter: `part` = 1 or
        // `conformance` = A would validate against the wrong profile.
        assert_has(&pdf, b"xmlns:pdfaid=\"http://www.aiim.org/pdfa/ns/id/\"", t);
        assert_has(&pdf, b"<pdfaid:part>2</pdfaid:part>", t);
        assert_has(&pdf, b"<pdfaid:conformance>B</pdfaid:conformance>", t);

        // (3) — `pdf:Trapped` dropped from the XMP, `/Trapped /False`
        // kept in the Info dict. Both halves, or the test proves nothing.
        assert_lacks(&pdf, b"<pdf:Trapped>", t);
        assert_has(&pdf, b"/Trapped /False", t);
        // The drop is the chosen remedy — not an extension schema.
        assert_lacks(&pdf, b"pdfaExtension", t);

        // (4) — the OutputIntent subtype veraPDF's PDF/A colour walk
        // keys on, with the DestOutputProfile still attached.
        assert_has(&pdf, b"/S /GTS_PDFA1", t);
        assert_has(&pdf, b"/DestOutputProfile", t);

        // No residue of the mutually-exclusive PDF/X-4 claim.
        assert_lacks(&pdf, b"/S /GTS_PDFX", t);
        assert_lacks(&pdf, b"pdfxid", t);
        assert_lacks(&pdf, b"GTS_PDFXVersion", t);
        assert_lacks(&pdf, b"www.npes.org", t);

        // Nothing structural moved: PDF/A-2 is a PDF 1.7 format.
        assert_has(&pdf, b"%PDF-1.7", t);

        eprintln!("ok    A-2b identity holds under {profile:?}");
    }
}

/// The mirror direction: a PDF/X-4 render (the default) must carry the
/// PDF/X-4 claim and **no** `pdfaid:` / `GTS_PDFA1` byte. This is the
/// pin that would catch an accidental global flip of the default.
#[test]
fn issue_448_pdfx4_render_still_claims_pdfx4_and_never_pdfa() {
    for profile in [
        ColorProfile::SrgbOnly,
        ColorProfile::Fogra39,
        ColorProfile::SwopV2,
    ] {
        let pdf = render(ConformanceTarget::PdfX4, profile);
        let t = ConformanceTarget::PdfX4;

        assert_has(&pdf, b"xmlns:pdfxid=\"http://www.npes.org/pdfx/ns/id/\"", t);
        assert_has(
            &pdf,
            b"<pdfxid:GTS_PDFXVersion>PDF/X-4</pdfxid:GTS_PDFXVersion>",
            t,
        );
        assert_has(&pdf, b"<pdf:Trapped>False</pdf:Trapped>", t);
        assert_has(&pdf, b"/Trapped /False", t);
        assert_has(&pdf, b"/S /GTS_PDFX", t);
        assert_has(&pdf, b"%PDF-1.7", t);

        assert_lacks(&pdf, b"pdfaid", t);
        assert_lacks(&pdf, b"GTS_PDFA1", t);
        assert_lacks(&pdf, b"www.aiim.org", t);
    }
}

/// The default `RenderOptions` / `Engine::builder()` path is PDF/X-4 —
/// nothing an existing embedder does can reach the A-2b arm by accident,
/// which is what keeps the `wasm_parity` corpus pinned.
#[test]
fn issue_448_default_render_is_untouched_pdfx4() {
    assert_eq!(
        RenderOptions::default().conformance,
        ConformanceTarget::PdfX4,
    );
    let default_pdf = Engine::builder()
        .build()
        .expect("engine builds")
        .render(HTML, CSS)
        .expect("render succeeds")
        .bytes;
    assert_eq!(
        default_pdf,
        render(ConformanceTarget::PdfX4, ColorProfile::SrgbOnly),
        "the default render must be byte-identical to an explicit PdfX4 x sRGB render",
    );
    assert!(
        contains(&default_pdf, b"pdfxid") && !contains(&default_pdf, b"pdfaid"),
        "the default render must claim PDF/X-4",
    );
}

/// The document-identity UUIDs (`/ID`, `xmpMM:DocumentID`,
/// `xmpMM:InstanceID`) are deliberately NOT keyed on the conformance
/// target — folding it into the FNV-1a derivation would move them for
/// the default PDF/X-4 target too and break the pinned SHA-256 corpus.
/// The two targets are alternative *claims* about the same rendered
/// document.
#[test]
fn issue_448_conformance_does_not_move_the_document_ids() {
    let x4 = render(ConformanceTarget::PdfX4, ColorProfile::Fogra39);
    let a2b = render(ConformanceTarget::PdfA2b, ColorProfile::Fogra39);

    let did_x4 = extract_between(&x4, b"<xmpMM:DocumentID>", b"</xmpMM:DocumentID>");
    let did_a2b = extract_between(&a2b, b"<xmpMM:DocumentID>", b"</xmpMM:DocumentID>");
    assert!(did_x4.is_some(), "PdfX4 render must carry a DocumentID");
    assert_eq!(did_x4, did_a2b, "DocumentID must not depend on the target");

    let iid_x4 = extract_between(&x4, b"<xmpMM:InstanceID>", b"</xmpMM:InstanceID>");
    let iid_a2b = extract_between(&a2b, b"<xmpMM:InstanceID>", b"</xmpMM:InstanceID>");
    assert_eq!(iid_x4, iid_a2b, "InstanceID must not depend on the target");

    let id_x4 = extract_between(&x4, b"/ID [<", b">]");
    let id_a2b = extract_between(&a2b, b"/ID [<", b">]");
    assert!(id_x4.is_some(), "PdfX4 render must carry a file /ID");
    assert_eq!(id_x4, id_a2b, "the file /ID must not depend on the target");
}

/// First occurrence of the bytes between `open` and `close`.
fn extract_between(hay: &[u8], open: &[u8], close: &[u8]) -> Option<Vec<u8>> {
    let start = hay.windows(open.len()).position(|w| w == open)? + open.len();
    let rest = &hay[start..];
    let end = rest.windows(close.len()).position(|w| w == close)?;
    Some(rest[..end].to_vec())
}

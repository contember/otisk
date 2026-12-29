//! Issue 489: the free sRGB document PDF the published `@otisk/preview`
//! bundle carries.
//!
//! The export exists so a browser can make a real PDF (screen, email,
//! archive) without being able to make a print master. Both halves of
//! that are properties of the bytes, so they are checked on the bytes:
//!
//! * the file claims **PDF/A-2b** (`pdfaid:` identification, the
//!   `/GTS_PDFA1` output-intent subtype) and never PDF/X-4;
//! * the file is **sRGB**: no `/DeviceCMYK` colour space anywhere, even
//!   when the stylesheet asks for `device-cmyk(...)` and a spot ink.
//!
//! The content-stream operator half of "no CMYK" (inflating every stream
//! and looking for `k` / `K`) is Issue 451's gate on the engine itself;
//! what this file adds is that the export always selects the intent that
//! gate covers.

#![cfg(all(feature = "bindgen", feature = "document-pdf"))]

use otisk_wasm::{render_document_pdf, OtiskEngine};

const HTML: &str = r#"<html><body>
<h1 class="ink">Výroční zpráva</h1>
<p class="cmyk">Text in a device-cmyk colour.</p>
<div class="box">Boxed.</div>
</body></html>"#;

/// Everything a press file would carry: a device CMYK colour, a spot ink
/// and a CMYK background. Under the document export all of it must come
/// out as RGB.
const CSS: &str = r#"
@spot-color --brand { name: "PANTONE 185 C"; fallback: device-cmyk(0 0.91 0.76 0); }
.ink  { color: color(--brand 1); }
.cmyk { color: device-cmyk(0.1 0.2 0.3 0.4); }
.box  { background-color: device-cmyk(0.5 0 0 0); border: 1pt solid device-cmyk(0 0 0 1); }
"#;

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn assert_srgb_pdfa2b(pdf: &[u8], label: &str) {
    assert!(pdf.starts_with(b"%PDF-"), "{label}: not a PDF");
    assert!(
        contains(pdf, b"pdfaid:part"),
        "{label}: the document export must claim PDF/A (pdfaid:part missing)"
    );
    assert!(
        contains(pdf, b"/GTS_PDFA1"),
        "{label}: the output-intent subtype must be /GTS_PDFA1"
    );
    assert!(
        !contains(pdf, b"GTS_PDFX"),
        "{label}: the document export must never claim PDF/X; a browser-made file that \
         says PDF/X-4 is the print-master look-alike Issue 483 exists to prevent"
    );
    assert!(
        !contains(pdf, b"/DeviceCMYK"),
        "{label}: the document export is sRGB-only; a /DeviceCMYK colour space means a \
         CMYK value reached the file"
    );
}

#[test]
fn issue_489_free_export_is_srgb_pdfa2b() {
    let pdf = render_document_pdf(HTML, CSS, Some(20.0), None)
        .unwrap_or_else(|_| panic!("render_document_pdf failed"));
    assert_srgb_pdfa2b(&pdf, "render_document_pdf");
}

#[test]
fn issue_489_handle_export_is_srgb_pdfa2b() {
    let engine = OtiskEngine::new(Some(20.0));
    let pdf = engine
        .render_document_pdf(HTML, CSS, None)
        .unwrap_or_else(|_| panic!("OtiskEngine#renderDocumentPdf failed"));
    assert_srgb_pdfa2b(&pdf, "OtiskEngine#renderDocumentPdf");
}

/// The handle's registered fonts reach the document export. The embedded
/// face name cannot tell them apart here (the bundled Arabic face is also
/// the fallback for Arabic text), but the subset it embeds differs, so
/// identical bytes mean the registry was dropped on the way in.
#[test]
fn issue_489_handle_export_uses_registered_fonts() {
    let html = "<p class='brand'>مرحبا</p>";
    let css = ".brand { font-family: Brand; }";
    let mut registered = OtiskEngine::new(Some(20.0));
    registered.register_font("Brand", otisk::text::ARABIC_FONT_BYTES.to_vec());
    let with = registered
        .render_document_pdf(html, css, None)
        .unwrap_or_else(|_| panic!("renderDocumentPdf with a registered font failed"));
    let without = OtiskEngine::new(Some(20.0))
        .render_document_pdf(html, css, None)
        .unwrap_or_else(|_| panic!("renderDocumentPdf without fonts failed"));
    assert_srgb_pdfa2b(&with, "renderDocumentPdf with a registered font");
    assert_ne!(
        with, without,
        "a font registered on the handle made no difference to renderDocumentPdf: the \
         export is not passing the handle's font registry to the engine"
    );
}

/// The control: the same document through the engine at FOGRA39 is full
/// of CMYK. Without it, a stylesheet the engine silently ignored would
/// pass the assertions above for the wrong reason.
#[test]
fn issue_489_the_same_document_under_fogra39_does_carry_cmyk() {
    let engine = otisk::Engine::builder()
        .with_margins_mm(20.0)
        .with_color_profile(otisk::ColorProfile::Fogra39)
        .build()
        .expect("engine builds");
    let pdf = engine.render(HTML, CSS).expect("renders").bytes;
    assert!(
        contains(&pdf, b"/DeviceCMYK"),
        "control: the fixture must produce CMYK under a CMYK intent, or the sRGB \
         assertions prove nothing"
    );
}

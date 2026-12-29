//! Issue 348 (Prince 15.2/16 parity audit) — CFF-outline OpenType
//! (`.otf`) fonts must embed as `/FontFile3` + `/CIDFontType0`, not
//! `/FontFile2` + `/CIDFontType2`.
//!
//! Pre-348 every layer accepted CFF correctly — parse (ttf-parser),
//! shaping (rustybuzz), subsetting (`subsetter` 0.2.3 emits an
//! OTTO-magic sfnt with the subset `CFF ` table) — except the final
//! emit, which wrote the TrueType CID variant unconditionally. PDF
//! 32000-1 §9.7.4.2 ties the descendant subtype to the embedded
//! program's outline flavour, so the output was silently spec-invalid:
//! poppler warned "Mismatch between font type and embedded font file"
//! and printer preflights reject the combination.
//!
//! Post-fix the emitter branches on `SubsetResult::is_cff()` (OTTO
//! sfnt magic):
//!
//! * descendant `/Subtype /CIDFontType0`;
//! * FontDescriptor `/FontFile3`, stream `/Subtype /OpenType` (the
//!   full OTTO wrapper — keeps the Issue 58/69 GSUB/GPOS splice);
//! * no `/Length1`, no `/CIDToGIDMap` (Type2-only keys) — CID → glyph
//!   resolution rides the CFF charset, which `subsetter` 0.2.3 always
//!   rewrites to the identity mapping over a CID-keyed
//!   (Adobe-Identity-0) CFF, so Identity-H CID == new GID holds;
//! * Type0 `/BaseFont` gains the `-Identity-H` suffix per §9.7.6.2;
//!   the Issue 347 `TAG+RealPSName` naming applies on both branches.
//!
//! The fixture face is the bundled synthetic `CFF Test` family
//! (`crates/otisk-text/assets/CFFTest-Regular.otf`, built by
//! `crates/otisk/assets/synth/cff_test_font.py` — an original work of
//! the otisk contributors under the repo's own licence, like the
//! MorxTest face).
//!
//! External-tool passes degrade to skip when the binary is missing
//! (mirrors `pdf_spec_rules.rs` / the pdfium round-trip tests):
//! `pdftotext` (extraction + no-mismatch-warning), `pdffonts`
//! (reported font type), `qpdf` (the Issue 283 spec-rules gate run
//! against the freshly rendered CFF PDF).

use std::process::Command;

use otisk::Engine;

#[path = "pdf_spec_rules/mod.rs"]
mod spec_rules;

/// All-lowercase + capitals + period — every codepoint is covered by
/// the bundled CFF Test face (`.notdef`, `space`, `period`, `A`–`Z`,
/// `a`–`z`), so no fallback face is pulled in and the PDF embeds
/// exactly one font program.
const CFF_TEXT: &str = "The quick brown fox jumps over the lazy dog.";

const CSS_CFF_ONLY: &str = r#"
    @page { size: A4; margin: 2cm; }
    body { font-family: "CFF Test"; font-size: 14pt; }
"#;

const HTML_CFF_ONLY: &str = r#"<!DOCTYPE html>
<html><head><title>Issue 348</title></head>
<body>
  <p>The quick brown fox jumps over the lazy dog.</p>
</body></html>
"#;

/// Mixed document — one paragraph on the CFF face, one on the bundled
/// TrueType Noto Sans — so a single PDF carries BOTH descendant
/// flavours and the test can pin that the branch is per-font, not
/// global.
const CSS_MIXED: &str = r#"
    @page { size: A4; margin: 2cm; }
    body { font-size: 14pt; }
    .cff { font-family: "CFF Test"; }
    .ttf { font-family: "Noto Sans"; }
"#;

const HTML_MIXED: &str = r#"<!DOCTYPE html>
<html><head><title>Issue 348 mixed</title></head>
<body>
  <p class="cff">The quick brown fox jumps over the lazy dog.</p>
  <p class="ttf">The quick brown fox jumps over the lazy dog.</p>
</body></html>
"#;

fn render(html: &str, css: &str) -> Vec<u8> {
    let engine = Engine::builder().build().expect("engine builder");
    engine.render(html, css).expect("render must succeed").bytes
}

/// Count occurrences of a substring (indirect-object headers + dict
/// keys survive `pdf.finish()` uncompressed, so byte-grep is the
/// load-bearing signal — same helper as `issue_337` / `issue_347`).
fn count_substr(haystack: &[u8], needle: &[u8]) -> usize {
    if needle.is_empty() || haystack.len() < needle.len() {
        return 0;
    }
    haystack
        .windows(needle.len())
        .filter(|w| *w == needle)
        .count()
}

/// Acceptance #1 — a CFF-only document embeds exactly one font, on the
/// `/FontFile3` + `/CIDFontType0` path, with zero TrueType-variant
/// keys for it (`/FontFile2`, `/CIDFontType2`, `/CIDToGIDMap`,
/// `/Length1` are all absent from the whole PDF).
#[test]
fn issue348_cff_font_emits_fontfile3_cidfonttype0() {
    let pdf = render(HTML_CFF_ONLY, CSS_CFF_ONLY);
    assert_eq!(
        count_substr(&pdf, b"/FontFile3"),
        1,
        "the CFF face must embed through exactly one /FontFile3"
    );
    assert_eq!(
        count_substr(&pdf, b"/FontFile2"),
        0,
        "no TrueType /FontFile2 may appear in a CFF-only document"
    );
    assert_eq!(
        count_substr(&pdf, b"/CIDFontType0"),
        1,
        "the descendant must be /CIDFontType0 (and never /CIDFontType0C \
         — we embed the OTTO wrapper, not bare CFF)"
    );
    assert_eq!(
        count_substr(&pdf, b"/CIDFontType2"),
        0,
        "issue 348: the pre-fix /CIDFontType2 mislabel must be gone"
    );
    assert_eq!(
        count_substr(&pdf, b"/CIDToGIDMap"),
        0,
        "/CIDToGIDMap is a CIDFontType2-only key; the CFF branch maps \
         CID->glyph through the identity CFF charset"
    );
    assert_eq!(
        count_substr(&pdf, b"/Length1"),
        0,
        "/Length1 is a FontFile/FontFile2 key; FontFile3 must not carry it"
    );
    assert_eq!(
        count_substr(&pdf, b"/Subtype/OpenType") + count_substr(&pdf, b"/Subtype /OpenType"),
        1,
        "the FontFile3 stream must declare /Subtype /OpenType (full OTTO wrapper)"
    );
}

/// Acceptance #2 — Issue 347 naming carries over to the CFF branch:
/// the descendant `/BaseFont` + descriptor `/FontName` are
/// `TAG+CFFTest-Regular`, and the Type0 `/BaseFont` appends
/// `-Identity-H` per PDF 32000-1 §9.7.6.2 (CIDFontType0 descendant).
/// `/W` widths, `/ToUnicode`, and `/CIDSet` all apply identically.
#[test]
fn issue348_cff_branch_keeps_naming_widths_tounicode() {
    let pdf = render(HTML_CFF_ONLY, CSS_CFF_ONLY);
    assert_eq!(
        count_substr(&pdf, b"+CFFTest-Regular-Identity-H"),
        1,
        "the Type0 /BaseFont must be TAG+CFFTest-Regular-Identity-H"
    );
    // The Identity-H spelling above also matches the bare prefix, so
    // 3 = Type0 (via prefix) + descendant /BaseFont + /FontName.
    assert_eq!(
        count_substr(&pdf, b"+CFFTest-Regular"),
        3,
        "descendant /BaseFont + descriptor /FontName must carry the bare \
         TAG+CFFTest-Regular (plus the Type0's suffixed spelling)"
    );
    assert_eq!(
        count_substr(&pdf, b"/ToUnicode"),
        1,
        "the CFF branch must keep its /ToUnicode CMap"
    );
    assert_eq!(
        count_substr(&pdf, b"/CIDSet"),
        1,
        "the CFF branch must keep its /CIDSet"
    );
    assert!(
        count_substr(&pdf, b"/W[") + count_substr(&pdf, b"/W [") >= 1,
        "the CFF branch must keep the /W per-CID widths array"
    );
    assert_eq!(
        count_substr(&pdf, b"/Encoding/Identity-H") + count_substr(&pdf, b"/Encoding /Identity-H"),
        1,
        "the Type0 must keep its Identity-H encoding"
    );
}

/// Acceptance #3 — branch independence: a document mixing the CFF face
/// with the bundled TrueType Noto Sans embeds BOTH variants, each on
/// its own correct path. The TrueType half is byte-wise the
/// pre-Issue-348 shape (FontFile2 + CIDFontType2 + CIDToGIDMap +
/// Length1 all present exactly once).
#[test]
fn issue348_mixed_document_keeps_truetype_path_intact() {
    let pdf = render(HTML_MIXED, CSS_MIXED);
    assert_eq!(count_substr(&pdf, b"/FontFile3"), 1, "one CFF program");
    assert_eq!(count_substr(&pdf, b"/FontFile2"), 1, "one TrueType program");
    assert_eq!(count_substr(&pdf, b"/CIDFontType0"), 1);
    assert_eq!(count_substr(&pdf, b"/CIDFontType2"), 1);
    assert_eq!(
        count_substr(&pdf, b"/CIDToGIDMap"),
        1,
        "exactly one /CIDToGIDMap — the TrueType descendant's"
    );
    assert_eq!(
        count_substr(&pdf, b"/Length1"),
        1,
        "exactly one /Length1 — the FontFile2 stream's"
    );
    assert!(
        count_substr(&pdf, b"+NotoSans-Regular") >= 2,
        "the TrueType half keeps its Issue 347 naming"
    );
    assert_eq!(
        count_substr(&pdf, b"+CFFTest-Regular-Identity-H"),
        1,
        "the CFF half keeps the suffixed Type0 naming"
    );
}

/// Render the CFF-only fixture to a temp file and return the path.
/// Shared by the external-tool passes below.
fn render_cff_to_temp(file_stem: &str) -> std::path::PathBuf {
    let pdf = render(HTML_CFF_ONLY, CSS_CFF_ONLY);
    let path = std::env::temp_dir().join(format!("otisk_issue348_{file_stem}.pdf"));
    std::fs::write(&path, &pdf).expect("write temp PDF");
    path
}

/// `true` when `bin` is runnable — the external-tool passes degrade to
/// skip (with a stderr note) when the host lacks the binary, mirroring
/// the qpdf/pdfium gates.
fn tool_available(bin: &str, probe: &str) -> bool {
    Command::new(bin).arg(probe).output().is_ok()
}

/// Acceptance #4 — text extraction works through a real reader:
/// poppler's `pdftotext` recovers the pangram via the ToUnicode CMap,
/// and NEITHER poppler tool prints the pre-fix "Mismatch between font
/// type and embedded font file" warning. Degrades to skip without
/// poppler.
#[test]
fn issue348_pdftotext_extracts_and_no_mismatch_warning() {
    if !tool_available("pdftotext", "-v") {
        eprintln!("  skipping pdftotext pass — poppler not found on PATH");
        return;
    }
    let path = render_cff_to_temp("extract");
    let out = Command::new("pdftotext")
        .arg(&path)
        .arg("-") // stdout
        .output()
        .expect("run pdftotext");
    assert!(
        out.status.success(),
        "pdftotext must succeed; stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains(CFF_TEXT),
        "pdftotext must recover the pangram through ToUnicode; got: {text:?}"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr.contains("Mismatch"),
        "issue 348: poppler's 'Mismatch between font type and embedded \
         font file' warning must be gone; stderr: {stderr}"
    );
}

/// Acceptance #5 — `pdffonts` classifies the embedded program as a CID
/// Type 0 (CFF/OpenType) font, with no mismatch warning on stderr.
/// Degrades to skip without poppler.
#[test]
fn issue348_pdffonts_reports_cid_type0() {
    if !tool_available("pdffonts", "-v") {
        eprintln!("  skipping pdffonts pass — poppler not found on PATH");
        return;
    }
    let path = render_cff_to_temp("fonts");
    let out = Command::new("pdffonts")
        .arg(&path)
        .output()
        .expect("run pdffonts");
    assert!(
        out.status.success(),
        "pdffonts must succeed; stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("CID Type 0"),
        "pdffonts must classify the embedded face as CID Type 0 \
         (CIDFontType0 + FontFile3); got:\n{stdout}"
    );
    assert!(
        !stdout.contains("CID TrueType"),
        "the pre-fix CID TrueType classification must be gone; got:\n{stdout}"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr.contains("Mismatch"),
        "no font-type mismatch warning; stderr: {stderr}"
    );
}

/// Acceptance #6 — the Issue 283 PDF 32000-1 spec-rules gate is clean
/// on the freshly rendered CFF document (same rule set the committed
/// corpus runs through). Degrades to skip without qpdf.
#[test]
fn issue348_spec_rules_clean_on_cff_document() {
    if !tool_available("qpdf", "--version") {
        eprintln!("  skipping spec-rules pass — qpdf not found on PATH");
        return;
    }
    let path = render_cff_to_temp("spec_rules");
    let out = Command::new("qpdf")
        .arg("--json")
        .arg(&path)
        .output()
        .expect("run qpdf --json");
    assert!(
        out.status.success(),
        "qpdf --json must succeed on the CFF document; stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let json: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("qpdf --json output parses");

    use spec_rules::{
        devicen_array_well_formed::DeviceNArrayWellFormed, no_all_in_devicen::NoAllInDeviceN,
        output_intent_required_keys::OutputIntentRequiredKeys, page_boxes_nested::PageBoxesNested,
        separation_array_well_formed::SeparationArrayWellFormed, SpecRule, Violation,
    };
    let rules: Vec<Box<dyn SpecRule>> = vec![
        Box::new(NoAllInDeviceN),
        Box::new(SeparationArrayWellFormed),
        Box::new(DeviceNArrayWellFormed),
        Box::new(OutputIntentRequiredKeys),
        Box::new(PageBoxesNested),
    ];
    let mut violations: Vec<Violation> = Vec::new();
    for rule in &rules {
        violations.extend(rule.check(&path, &json));
    }
    assert!(
        violations.is_empty(),
        "spec-rules gate must be clean on the CFF document:\n  {}",
        violations
            .iter()
            .map(Violation::render)
            .collect::<Vec<_>>()
            .join("\n  ")
    );
}

/// Acceptance #7 — `qpdf --check` structural pass: the unwritten
/// `cid_to_gid` ref (a deliberate free xref entry on the CFF branch)
/// must not trip qpdf's xref/structure validation. Degrades to skip
/// without qpdf.
#[test]
fn issue348_qpdf_check_passes_on_cff_document() {
    if !tool_available("qpdf", "--version") {
        eprintln!("  skipping qpdf --check pass — qpdf not found on PATH");
        return;
    }
    let path = render_cff_to_temp("check");
    let out = Command::new("qpdf")
        .arg("--check")
        .arg(&path)
        .output()
        .expect("run qpdf --check");
    assert!(
        out.status.success(),
        "qpdf --check must pass on the CFF document;\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Acceptance #7b — the Issue 118/119 `/ObjStm` post-process (lopdf
/// round-trip) interacts correctly with the CFF branch's free
/// `cid_to_gid` xref entry: lopdf simply never sees the unwritten id,
/// the rebuilt /Index ranges skip it, and the font objects survive
/// intact. Gated on the `compressed-objstm` feature.
#[cfg(feature = "compressed-objstm")]
#[test]
fn issue348_objstm_rebuild_preserves_cff_font_objects() {
    let engine = Engine::builder()
        .with_compress_objstm(true)
        .build()
        .expect("engine builder with compress_objstm");
    let pdf = engine
        .render(HTML_CFF_ONLY, CSS_CFF_ONLY)
        .expect("render must succeed")
        .bytes;
    // The dict surface is inside ObjStm containers now, so byte-grep
    // is no longer load-bearing — parse with lopdf instead.
    let doc = lopdf::Document::load_mem(&pdf).expect("objstm output must round-trip through lopdf");
    let mut saw_cid_type0 = false;
    let mut saw_font_file3 = false;
    for obj in doc.objects.values() {
        if let Ok(dict) = obj.as_dict() {
            if dict
                .get(b"Subtype")
                .ok()
                .and_then(|s| s.as_name().ok())
                .is_some_and(|n| n == b"CIDFontType0")
            {
                saw_cid_type0 = true;
            }
            if dict.has(b"FontFile3") {
                saw_font_file3 = true;
            }
            assert!(
                dict.get(b"Subtype")
                    .ok()
                    .and_then(|s| s.as_name().ok())
                    .is_none_or(|n| n != b"CIDFontType2"),
                "no CIDFontType2 may survive in the CFF-only objstm output"
            );
        }
    }
    assert!(
        saw_cid_type0,
        "objstm rebuild must preserve the /CIDFontType0 descendant"
    );
    assert!(
        saw_font_file3,
        "objstm rebuild must preserve the /FontFile3 descriptor key"
    );
    // No `qpdf --check` here: the objstm post-process has a
    // PRE-EXISTING (Issue 118/119, independent of the CFF branch)
    // quirk — `write_xref_stream` omits the xref stream's own entry
    // from its /Index, which qpdf flags as a warning ("a common error
    // handled correctly by qpdf and most other applications") on EVERY
    // objstm output, TrueType or CFF. The lopdf round-trip above is
    // the load-bearing assertion for the free `cid_to_gid` entry
    // interaction; the uncompressed-path `qpdf --check` test covers
    // the xref-gap validity.
}

/// Acceptance #8 — the document actually rasterizes through pdfium
/// with visible ink (the synthetic face draws notched bars). Gated on
/// the `visual_regression` feature (which carries the pdfium-render
/// dep); degrades to skip when libpdfium cannot be bound.
#[cfg(feature = "visual_regression")]
mod pdfium_smoke {
    use super::{render, CSS_CFF_ONLY, HTML_CFF_ONLY};
    use pdfium_render::prelude::*;

    #[test]
    fn issue348_cff_document_renders_ink_through_pdfium() {
        let Ok(bindings) =
            Pdfium::bind_to_library(Pdfium::pdfium_platform_library_name_at_path("./"))
                .or_else(|_| Pdfium::bind_to_system_library())
        else {
            eprintln!("  skipping pdfium smoke — libpdfium not found");
            return;
        };
        let pdfium = Pdfium::new(bindings);
        let pdf = render(HTML_CFF_ONLY, CSS_CFF_ONLY);
        let doc = pdfium
            .load_pdf_from_byte_slice(&pdf, None)
            .expect("pdfium must load the CFF document");
        let page = doc.pages().first().expect("one page");
        let bitmap = page
            .render_with_config(&PdfRenderConfig::new().scale_page_by_factor(96.0 / 72.0))
            .expect("pdfium must rasterize the CFF text page");
        let image = bitmap.as_image().expect("pdfium bitmap converts to image");
        let rgba = image.to_rgba8();
        let ink = rgba.pixels().filter(|p| p.0[0] < 200 && p.0[3] > 0).count();
        assert!(
            ink > 100,
            "the rasterized page must contain visible glyph ink \
             (CFF charstrings interpreted); got {ink} dark pixels"
        );
    }
}

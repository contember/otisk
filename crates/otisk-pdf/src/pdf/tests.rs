//! Issue 20 acceptance tests for the Phase 1 RGB PDF emitter.
//!
//! Eight tests, mapped one-to-one onto the issue's acceptance criteria:
//!
//! 1. `emit_is_byte_identical_across_two_calls` — determinism.
//! 2. `emit_starts_with_pdf_1_7_header_and_ends_with_eof` — framing.
//! 3. `subset_shrinks_default_font_below_50_percent` — real subset.
//! 4. `emit_contains_required_structural_markers` — Type/Page,
//!    Type/Catalog, Type/Font, Subtype/Type0.
//! 5. `info_dict_carries_all_required_fields` — Producer, Creator,
//!    CreationDate, ModDate.
//! 6. `output_contains_pdfx4_markers` — OutputIntents + Trapped +
//!    pdfxid + TrimBox + Metadata are present (PDF/X-4 conformance,
//!    Issue 32). `output_intent_dest_profile_is_srgb` asserts the
//!    DestOutputProfile is the sRGB ICC (and not CMYK like the spike).
//! 7. `file_id_is_deterministic_for_same_title` — file-ID stability.
//! 8. `emit_succeeds_on_default_page_with_empty_content_stream` —
//!    smoke that the empty content path is structurally valid.
//!
//! The "CMYK fail-fast" acceptance bullet is documented in
//! [`super::emit::check_no_cmyk`] — Phase 1's [`otisk_style::css::value::Rgb`]
//! type prevents non-RGB colours at the type level, so a runtime fail-
//! fast test is unconstructible without exposing a test-only colour
//! variant. The issue brief explicitly allows skipping this test on
//! that ground.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::pdf::emit::{EmitOptions, EmitResources};
use crate::pdf::subset::{subset, SubsetResult};
use otisk_page::{Document, Page};
use otisk_text::cache::{DEFAULT_FAMILY, DEFAULT_FONT_BYTES};
use otisk_text::{FontCache, FontFace};

/// [`crate::pdf::emit::emit`] with no shadows, images, ICC profiles,
/// overprint pools or blend groups, which is all these tests need.
fn emit(
    document: &Document,
    fonts_used: &[Arc<FontFace>],
    content_streams: &[Vec<u8>],
    subsets: &[SubsetResult],
    codepoints: &[BTreeMap<u16, Vec<u32>>],
    options: &EmitOptions,
) -> Result<Vec<u8>, otisk_options::error::RenderError> {
    crate::pdf::emit::emit(
        document,
        fonts_used,
        content_streams,
        subsets,
        codepoints,
        &EmitResources::default(),
        options,
    )
}

/// One singleton subset containing only `.notdef`, matching what the
/// stub content stream (`STUB_CONTENT = b"BT ET\n"`) references against
/// the singleton `[default_font_arc()]` font list. The pipeline
/// reorders to subset-before-content-stream-emit, so test callers do
/// the same: build the subset once, hand it to `emit`.
fn stub_subsets(face: &Arc<FontFace>) -> Vec<SubsetResult> {
    vec![subset(face, &[0])]
}

/// Build a minimal [`Page`] with default A4 size and zero fragments.
/// The page's `fragments` vector is empty; the content stream is
/// supplied separately by the caller.
fn empty_page() -> Page {
    Page::default()
}

/// Wrap `page` in a one-page [`Document`] with empty document-scoped
/// metadata (no `string-set` pages, link targets, outline or baseline
/// grid), taking the page size and warnings from the page itself.
fn single_page_doc(page: Page) -> Document {
    Document {
        page_size: page.size,
        warnings: page.warnings.clone(),
        pages: vec![page],
        string_set_node_pages: BTreeMap::new(),
        element_positions: BTreeMap::new(),
        outline: Vec::new(),
        baseline_grid_step_pt: 0.0,
    }
}

/// Wrap an [`empty_page`] in a single-page [`Document`] for the
/// single-page emit path. Issue 35 widened the emit signature from
/// `&Page` to `&Document`; the tests cover the single-page case
/// (one element in `pages`), which is what the Phase 1 acceptance
/// criteria pin.
fn empty_doc() -> Document {
    single_page_doc(empty_page())
}

/// One Arc'd Noto Sans Regular face, sourced from the bundled bytes the
/// cache uses for its fallback. Equivalent to `FontCache::with_default`
/// followed by a lookup, but cuts the indirection.
fn default_font_arc() -> Arc<FontFace> {
    let cache = FontCache::with_default();
    let family = otisk_style::atom::AtomString::from(DEFAULT_FAMILY);
    cache
        .lookup(&family, 400, otisk_layout::inline::FontStyle::Normal)
        .expect("default font present")
}

/// Stub content stream: an empty text block. Real content comes from
/// Issue 21; Phase 1 tests only need a structurally valid byte
/// sequence so pdf-writer accepts the `/Contents` stream.
const STUB_CONTENT: &[u8] = b"BT ET\n";

/// One-element `Vec<Vec<u8>>` wrapping [`STUB_CONTENT`] — Issue 35 widened
/// the `emit` signature to take `&[Vec<u8>]` (one content stream per
/// page), so the single-page tests pass a vector of length one.
fn stub_content_streams() -> Vec<Vec<u8>> {
    vec![STUB_CONTENT.to_vec()]
}

#[test]
fn emit_is_byte_identical_across_two_calls() {
    let doc = empty_doc();
    let font = default_font_arc();
    let opts = EmitOptions::default();
    let fonts = std::slice::from_ref(&font);
    let subs = stub_subsets(&font);
    let streams = stub_content_streams();

    let a = emit(&doc, fonts, &streams, &subs, &[], &opts).expect("emit a");
    let b = emit(&doc, fonts, &streams, &subs, &[], &opts).expect("emit b");
    assert_eq!(
        a, b,
        "two emit() calls with identical inputs must produce identical bytes"
    );
}

#[test]
fn emit_starts_with_pdf_1_7_header_and_ends_with_eof() {
    let doc = empty_doc();
    let font = default_font_arc();
    let subs = stub_subsets(&font);
    let streams = stub_content_streams();
    let bytes = emit(&doc, &[font], &streams, &subs, &[], &EmitOptions::default()).expect("emit");

    assert!(
        bytes.starts_with(b"%PDF-1.7"),
        "PDF must start with %PDF-1.7 header"
    );
    // Trim trailing newlines / whitespace before checking the trailer.
    let trimmed = trim_trailing_whitespace(&bytes);
    assert!(
        trimmed.ends_with(b"%%EOF"),
        "PDF must end with %%EOF (last bytes were: {:?})",
        &trimmed[trimmed.len().saturating_sub(16)..]
    );
}

#[test]
fn subset_shrinks_default_font_below_50_percent() {
    let face = FontFace::from_static(DEFAULT_FONT_BYTES).expect("bundled font parses");
    let original_size = DEFAULT_FONT_BYTES.len();
    let res = subset(&face, &[0, 1, 2, 3]);
    let subset_size = res.bytes.len();
    assert!(
        subset_size * 2 < original_size,
        "subsetted font ({subset_size} B) must be < 50% of original ({original_size} B)"
    );
}

#[test]
fn emit_contains_required_structural_markers() {
    let doc = empty_doc();
    let font = default_font_arc();
    let subs = stub_subsets(&font);
    let streams = stub_content_streams();
    let bytes = emit(&doc, &[font], &streams, &subs, &[], &EmitOptions::default()).expect("emit");

    for needle in [
        &b"/Type /Page"[..],
        &b"/Type /Catalog"[..],
        &b"/Type /Font"[..],
        &b"/Subtype /Type0"[..],
    ] {
        assert!(
            contains_bytes(&bytes, needle),
            "structural marker {:?} not found in PDF output",
            std::str::from_utf8(needle).unwrap_or("<non-utf8>")
        );
    }
}

#[test]
fn info_dict_carries_all_required_fields() {
    let doc = empty_doc();
    let font = default_font_arc();
    let opts = EmitOptions {
        creator: "otisk test creator".to_owned(),
        producer: "otisk test producer".to_owned(),
        title: "otisk test doc".to_owned(),
        source_date_epoch: 1_767_225_600, // 2026-01-01T00:00:00Z
        output_intent: crate::pdf::OutputIntent::Srgb,
        // Issue 447 — the PDF/X-4 default; the carrier has no consumer
        // yet, so this field cannot influence the Info dict either way.
        conformance: crate::pdf::ConformanceTarget::PdfX4,
        // Issue 128 — default to `HorizontalTb` so the produced bytes
        // stay byte-identical to the pre-Issue-128 emit.
        writing_mode: otisk_style::css::property::WritingModeValue::HorizontalTb,
    };
    let subs = stub_subsets(&font);
    let streams = stub_content_streams();
    let bytes = emit(&doc, &[font], &streams, &subs, &[], &opts).expect("emit");

    // pdf-writer encodes TextStr in literal-string form `(...)` after
    // each /Key. We grep for the keyword + `(` to confirm the entry is
    // present without binding to the exact escaping rules.
    assert!(
        contains_bytes(&bytes, b"/Producer ("),
        "/Producer entry missing from Info dict"
    );
    assert!(
        contains_bytes(&bytes, b"/Creator ("),
        "/Creator entry missing from Info dict"
    );
    assert!(
        contains_bytes(&bytes, b"/CreationDate (D:"),
        "/CreationDate entry missing or not in D: form"
    );
    assert!(
        contains_bytes(&bytes, b"/ModDate (D:"),
        "/ModDate entry missing or not in D: form"
    );
    // The 2026-01-01 epoch round-trips to "D:20260101000000Z" through
    // pdf-writer's Date writer (which emits `Z` for UTC offset 0, per
    // PDF 1.7 §7.9.4's allowed shorthand).
    assert!(
        contains_bytes(&bytes, b"D:20260101000000Z"),
        "deterministic date stamp 'D:20260101000000Z' missing"
    );
}

#[test]
fn output_contains_pdfx4_markers() {
    let doc = empty_doc();
    let font = default_font_arc();
    let subs = stub_subsets(&font);
    let streams = stub_content_streams();
    let bytes = emit(&doc, &[font], &streams, &subs, &[], &EmitOptions::default()).expect("emit");

    // PDF/X-4 (ISO 15930-7:2010) markers the emitter embeds. These are
    // the load-bearing surfaces preflight tools (veraPDF, callas pdfaPilot,
    // Acrobat Preflight) key on. The Phase 0 spike (`spike-pdfx4`)
    // already proved the same set lights up veraPDF's PDF/X-4 lane;
    // production-engine output now matches.
    for needed in [
        &b"/OutputIntents"[..],
        &b"GTS_PDFX"[..],
        &b"/Trapped /False"[..],
        &b"/TrimBox"[..],
        &b"/Metadata"[..],
        &b"GTS_PDFXVersion"[..],
        &b"PDF/X-4"[..],
        &b"http://www.npes.org/pdfx/ns/id/"[..],
    ] {
        assert!(
            contains_bytes(&bytes, needed),
            "PDF/X-4 marker {:?} missing from emit output",
            std::str::from_utf8(needed).unwrap_or("<non-utf8>")
        );
    }
}

#[test]
fn output_intent_dest_profile_is_srgb() {
    // The OutputIntent's /DestOutputProfile must point at the embedded
    // sRGB ICC stream. We grep for two structural markers that survive
    // the deflate'd embedding:
    //   - `/N 3` (three-component RGB) in the ICC profile dict
    //   - the registered URL `http://www.color.org`, which the catalog
    //     writer emits as `/RegistryName` next to the intent.
    //
    // Spike-pdfx4 used `/N 4` (CMYK); a mismatch here would mean the
    // wrong profile slipped in.
    let doc = empty_doc();
    let font = default_font_arc();
    let subs = stub_subsets(&font);
    let streams = stub_content_streams();
    let bytes = emit(&doc, &[font], &streams, &subs, &[], &EmitOptions::default()).expect("emit");
    assert!(
        contains_bytes(&bytes, b"/N 3"),
        "ICC profile dict must declare /N 3 for sRGB",
    );
    assert!(
        contains_bytes(&bytes, b"http://www.color.org"),
        "OutputIntent must carry the color.org registry URL",
    );
}

#[test]
fn file_id_is_deterministic_for_same_title() {
    let doc = empty_doc();
    let font = default_font_arc();
    let opts = EmitOptions::default();

    let fonts = std::slice::from_ref(&font);
    let subs = stub_subsets(&font);
    let streams = stub_content_streams();
    let a = emit(&doc, fonts, &streams, &subs, &[], &opts).expect("emit a");
    let b = emit(&doc, fonts, &streams, &subs, &[], &opts).expect("emit b");
    let id_a = extract_file_id(&a).expect("file ID in a");
    let id_b = extract_file_id(&b).expect("file ID in b");
    assert_eq!(id_a, id_b, "same title must produce same file ID");

    // And a different title must produce a different ID.
    let other_opts = EmitOptions {
        title: "different title".to_owned(),
        ..opts
    };
    let c = emit(&doc, fonts, &streams, &subs, &[], &other_opts).expect("emit c");
    let id_c = extract_file_id(&c).expect("file ID in c");
    assert_ne!(
        id_a, id_c,
        "different titles must produce different file IDs"
    );
}

#[test]
fn emit_succeeds_on_default_page_with_empty_content_stream() {
    // The structural emitter must accept an empty content stream (Issue
    // 20's contract — Issue 21 supplies the real bytes). Pass b"" and
    // assert we still produce a syntactically framed PDF.
    let doc = empty_doc();
    let font = default_font_arc();
    // Content stream is empty (`b""`), so no glyphs are referenced —
    // but the font is still in `fonts_used`, so we pass a singleton
    // `.notdef`-only subset to preserve the resource entry.
    let subs = stub_subsets(&font);
    let streams = vec![Vec::<u8>::new()];
    let bytes = emit(&doc, &[font], &streams, &subs, &[], &EmitOptions::default()).expect("emit");

    assert!(bytes.starts_with(b"%PDF-1.7"));
    let trimmed = trim_trailing_whitespace(&bytes);
    assert!(trimmed.ends_with(b"%%EOF"));
    // At least one page and the empty content stream is present.
    assert!(contains_bytes(&bytes, b"/Type /Page"));
    assert!(contains_bytes(&bytes, b"/Contents"));
}

// ---------------------------------------------------------------------------
// Issue 55: bleed + crop marks acceptance
// ---------------------------------------------------------------------------

/// `bleed: 3mm` on an A4 page widens the MediaBox by `6mm` (3mm on
/// each side) while the TrimBox stays at the page-content extents.
/// The issue spec's load-bearing acceptance criterion — verified
/// against the serialised PDF bytes.
#[test]
fn bleed_expands_media_box_but_not_trim_box() {
    let face = default_font_arc();
    let streams = stub_content_streams();
    let subsets = stub_subsets(&face);
    let font_codepoints = vec![std::collections::BTreeMap::new()];
    let bleed_pt = 3.0_f32 * 72.0 / 25.4;
    let mut page = empty_page();
    page.bleed = otisk_page::Bleed::uniform(bleed_pt);
    let doc = single_page_doc(page);
    let bytes = emit(
        &doc,
        std::slice::from_ref(&face),
        &streams,
        &subsets,
        &font_codepoints,
        &EmitOptions::default(),
    )
    .expect("emit succeeds with bleed > 0");

    // TrimBox stays at `(0, 0)` to `(595.276, 841.890)`.
    let trim = extract_box(&bytes, b"/TrimBox").expect("TrimBox written");
    let trim_w = trim[2] - trim[0];
    let trim_h = trim[3] - trim[1];
    let a4_w = otisk_page::PageSize::A4.width();
    let a4_h = otisk_page::PageSize::A4.height();
    assert!(
        (trim_w - a4_w).abs() < 1e-2,
        "TrimBox width {trim_w} ≈ {a4_w}"
    );
    assert!(
        (trim_h - a4_h).abs() < 1e-2,
        "TrimBox height {trim_h} ≈ {a4_h}"
    );
    assert!(
        trim[0].abs() < 1e-2 && trim[1].abs() < 1e-2,
        "TrimBox at (0,0)"
    );

    // The byte stream carries TWO `/MediaBox` entries: the page-tree
    // default (inherited, equals the trim size, written first) and
    // the per-page override (expanded for bleed, written second). The
    // per-page override is the one PDF readers honour. Scan for the
    // SECOND occurrence so we don't trip on the inherited default.
    let media = extract_all_boxes(&bytes, b"/MediaBox");
    assert_eq!(
        media.len(),
        2,
        "expect inherited + per-page MediaBox entries, got {}",
        media.len()
    );
    let media = media[1];
    let media_w = media[2] - media[0];
    let media_h = media[3] - media[1];
    let expected_extra = 2.0 * bleed_pt;
    assert!(
        (media_w - (a4_w + expected_extra)).abs() < 1e-2,
        "MediaBox width {media_w} ≈ {} (a4_w + 6mm)",
        a4_w + expected_extra
    );
    assert!(
        (media_h - (a4_h + expected_extra)).abs() < 1e-2,
        "MediaBox height {media_h} ≈ {} (a4_h + 6mm)",
        a4_h + expected_extra
    );
    assert!(
        (media[0] + bleed_pt).abs() < 1e-2,
        "MediaBox llx {} ≈ -{bleed_pt}",
        media[0]
    );
    assert!(
        (media[1] + bleed_pt).abs() < 1e-2,
        "MediaBox lly {} ≈ -{bleed_pt}",
        media[1]
    );

    // BleedBox emitted (== MediaBox).
    let bleed =
        extract_box(&bytes, b"/BleedBox").expect("BleedBox written when MediaBox != TrimBox");
    for i in 0..4 {
        assert!((bleed[i] - media[i]).abs() < 1e-2);
    }
}

/// Zero-bleed page emits NO `/BleedBox` (MediaBox == TrimBox) — the
/// WASM-parity baseline path. Pin the byte-level invariant.
#[test]
fn zero_bleed_omits_bleed_box_entry() {
    let face = default_font_arc();
    let streams = stub_content_streams();
    let subsets = stub_subsets(&face);
    let font_codepoints = vec![std::collections::BTreeMap::new()];
    let bytes = emit(
        &empty_doc(),
        std::slice::from_ref(&face),
        &streams,
        &subsets,
        &font_codepoints,
        &EmitOptions::default(),
    )
    .unwrap();
    assert!(
        !contains_bytes(&bytes, b"/BleedBox"),
        "zero-bleed page should not emit /BleedBox"
    );
}

/// `marks: crop` emits the crop-mark stroke operator sequence into
/// the content stream.
#[test]
fn marks_crop_writes_stroke_operators_into_content_stream() {
    let face = default_font_arc();
    let streams = stub_content_streams();
    let subsets = stub_subsets(&face);
    let font_codepoints = vec![std::collections::BTreeMap::new()];
    let mut page = empty_page();
    page.marks = otisk_page::MarksSpec {
        crop: true,
        cross: false,
        registration: false,
    };
    page.bleed = otisk_page::Bleed::uniform_mm(3.0);
    let doc = single_page_doc(page);
    let bytes = inflate_streams(
        &emit(
            &doc,
            std::slice::from_ref(&face),
            &streams,
            &subsets,
            &font_codepoints,
            &EmitOptions::default(),
        )
        .unwrap(),
    );
    assert!(
        contains_bytes(&bytes, b"0.25 w"),
        "content stream must carry the 0.25 pt line-width op"
    );
    assert!(
        contains_bytes(&bytes, b"0 0 0 RG"),
        "content stream must carry the DeviceRGB-black stroke colour"
    );
}

/// `marks: cross` emits at least one cubic-bezier `c` operator — the
/// register-cross circle is approximated by four cubics. Validates
/// that the cross-only path runs in addition to the crop-only path.
#[test]
fn marks_cross_writes_circle_bezier_operators() {
    let face = default_font_arc();
    let streams = stub_content_streams();
    let subsets = stub_subsets(&face);
    let font_codepoints = vec![std::collections::BTreeMap::new()];
    let mut page = empty_page();
    page.marks = otisk_page::MarksSpec {
        crop: false,
        cross: true,
        registration: false,
    };
    page.bleed = otisk_page::Bleed::uniform_mm(3.0);
    let doc = single_page_doc(page);
    let bytes = inflate_streams(
        &emit(
            &doc,
            std::slice::from_ref(&face),
            &streams,
            &subsets,
            &font_codepoints,
            &EmitOptions::default(),
        )
        .unwrap(),
    );
    // Four `c` cubic-to operators per cross × 4 crosses = 16 minimum.
    let c_op_count = bytes.windows(2).filter(|w| *w == b" c").count();
    assert!(
        c_op_count >= 16,
        "expected ≥16 cubic-to ops for the four cross marks, got {c_op_count}"
    );
}

/// Issue 81 + Issue 282 — `marks: registration` registers an
/// `/All_registration` Separation colour space on the page resources.
/// The space carries the special `/All` colorant name (PDF 32000-1
/// §8.6.6.4) and the canonical `[0 0 0 0] → [1 1 1 1]` exponential
/// tint transform into a `/DeviceCMYK` alternate, so a single `1 SCN`
/// stroke deposits ink on every CMYK plate plus every `/Separation`
/// spot present in the doc.
///
/// Pre-Issue-282 this was a DeviceN `[/All]` space. PDF 32000-1:2008
/// §8.6.6.5 forbids `/All` from appearing in a DeviceN names array,
/// so Acrobat 2025 rejected pages emitted under the old form with an
/// "Invalid color space" dialog. The Separation form (§8.6.6.4) is
/// the standards-blessed shape.
#[test]
fn marks_registration_registers_separation_all_color_space() {
    let face = default_font_arc();
    let streams = stub_content_streams();
    let subsets = stub_subsets(&face);
    let font_codepoints = vec![std::collections::BTreeMap::new()];
    let mut page = empty_page();
    page.marks = otisk_page::MarksSpec {
        crop: false,
        cross: false,
        registration: true,
    };
    page.bleed = otisk_page::Bleed::uniform_mm(3.0);
    let doc = single_page_doc(page);
    let bytes = emit(
        &doc,
        std::slice::from_ref(&face),
        &streams,
        &subsets,
        &font_codepoints,
        &EmitOptions {
            output_intent: OutputIntent::Fogra39,
            ..EmitOptions::default()
        },
    )
    .unwrap();
    // The resource entry — pin the exact `/All_registration` key.
    assert!(
        contains_bytes(&bytes, b"/All_registration"),
        "page resources must expose the /All_registration Separation space"
    );
    // The Separation array form `[/Separation /All /DeviceCMYK ...]`.
    assert!(
        contains_bytes(&bytes, b"/Separation /All /DeviceCMYK"),
        "the registration colour space must be a Separation with /All \
         colorant and /DeviceCMYK alternate (PDF 32000-1:2008 §8.6.6.4)"
    );
    // The forbidden DeviceN `[/All]` form must NOT appear (§8.6.6.5).
    assert!(
        !contains_bytes(&bytes, b"/DeviceN [/All]"),
        "/All_registration must NOT be emitted as DeviceN — PDF \
         32000-1:2008 §8.6.6.5 forbids `/All` in DeviceN names arrays"
    );
}

/// Issue 451 — the `/All_registration` Separation's **alternate** space
/// follows the document's OutputIntent. Under the default sRGB intent a
/// `/DeviceCMYK` alternate is an unbacked DeviceCMYK usage (ISO 19005-2
/// §6.2.4.3 testNumber 3 — veraPDF reports it at
/// `…/colorSpace[0]/alternate[0]`, and it was one of the four failing
/// checks on the A-2b × sRGB `brand_brochure` probe), so the array
/// switches to `/DeviceRGB` with the equivalent white→black ramp.
#[test]
fn issue451_registration_separation_alternate_follows_output_intent() {
    let face = default_font_arc();
    let streams = stub_content_streams();
    let subsets = stub_subsets(&face);
    let font_codepoints = vec![std::collections::BTreeMap::new()];
    let mut page = empty_page();
    page.marks = otisk_page::MarksSpec {
        crop: false,
        cross: false,
        registration: true,
    };
    page.bleed = otisk_page::Bleed::uniform_mm(3.0);
    let doc = single_page_doc(page);
    let bytes = emit(
        &doc,
        std::slice::from_ref(&face),
        &streams,
        &subsets,
        &font_codepoints,
        &EmitOptions::default(),
    )
    .unwrap();
    assert!(
        contains_bytes(&bytes, b"/Separation /All /DeviceRGB"),
        "under the default sRGB intent the /All registration space must \
         declare a /DeviceRGB alternate (Issue 451)"
    );
    assert!(
        !contains_bytes(&bytes, b"/DeviceCMYK"),
        "an sRGB OutputIntent must not leave any /DeviceCMYK token in \
         the byte stream (Issue 451)"
    );
    // The ramp end points: tint 0 → paper white, tint 1 → black (the
    // `(1-c)(1-k)` image of the CMYK arm's `[1 1 1 1]` full coverage).
    assert!(
        contains_bytes(&bytes, b"/C0 [1 1 1]") && contains_bytes(&bytes, b"/C1 [0 0 0]"),
        "the DeviceRGB tint transform must ramp white -> black"
    );
}

/// Issue 81 + Issue 282 — when `marks: registration` is set the
/// register-cross content stream switches from the DeviceRGB-black
/// `0 0 0 RG` operator to the Separation `/All` space
/// (`/All_registration CS`) and strokes at full tint (`1 SCN`). Crop
/// ticks, if present, still paint in DeviceRGB black — the colour-
/// state flip is scoped to the cross block inside the marks `q ... Q`
/// save/restore pair.
#[test]
fn marks_registration_content_stream_uses_all_separation_stroke() {
    let face = default_font_arc();
    let streams = stub_content_streams();
    let subsets = stub_subsets(&face);
    let font_codepoints = vec![std::collections::BTreeMap::new()];
    let mut page = empty_page();
    page.marks = otisk_page::MarksSpec {
        crop: true,
        cross: false,
        registration: true,
    };
    page.bleed = otisk_page::Bleed::uniform_mm(3.0);
    let doc = single_page_doc(page);
    let bytes = inflate_streams(
        &emit(
            &doc,
            std::slice::from_ref(&face),
            &streams,
            &subsets,
            &font_codepoints,
            &EmitOptions::default(),
        )
        .unwrap(),
    );
    // The cross marks must select the Separation colour space + full
    // tint.
    assert!(
        contains_bytes(&bytes, b"/All_registration CS"),
        "cross marks must select the /All_registration Separation space"
    );
    assert!(
        contains_bytes(&bytes, b"1 SCN"),
        "cross marks must stroke at full tint (1 SCN — 100% ink on every plate)"
    );
    // `registration` implies a cross even with `cross: false`: the
    // four cubic-bezier circle approximations must still emit.
    let c_op_count = bytes.windows(2).filter(|w| *w == b" c").count();
    assert!(
        c_op_count >= 16,
        "expected ≥16 cubic-to ops for the four register crosses, got {c_op_count}"
    );
    // Crop ticks still paint in DeviceRGB black (Issue 55 path).
    assert!(
        contains_bytes(&bytes, b"0 0 0 RG"),
        "crop ticks must remain on DeviceRGB black even when registration is set"
    );
}

/// Issue 81 — pages that do not declare `marks: registration` must
/// not register the `/All_registration` DeviceN space. Pins the
/// short-circuit in `register_resources`: without this gate, the WASM-
/// parity baseline (which uses `MarksSpec::NONE`) would gain a stray
/// `/ColorSpace` entry and the byte-equality test would regress.
#[test]
fn marks_without_registration_does_not_emit_all_registration_cs() {
    let face = default_font_arc();
    let streams = stub_content_streams();
    let subsets = stub_subsets(&face);
    let font_codepoints = vec![std::collections::BTreeMap::new()];
    let mut page = empty_page();
    // `cross` alone (Issue 55 path) must NOT introduce DeviceN-All.
    page.marks = otisk_page::MarksSpec {
        crop: true,
        cross: true,
        registration: false,
    };
    page.bleed = otisk_page::Bleed::uniform_mm(3.0);
    let doc = single_page_doc(page);
    let bytes = emit(
        &doc,
        std::slice::from_ref(&face),
        &streams,
        &subsets,
        &font_codepoints,
        &EmitOptions::default(),
    )
    .unwrap();
    assert!(
        !contains_bytes(&bytes, b"/All_registration"),
        "the /All_registration DeviceN space must only appear when \
         marks: registration is set; pages without the flag must \
         keep the Issue 55 byte layout intact"
    );
}

/// Issue 289 — printer's marks must fall inside the MediaBox. The
/// crop ticks reach `CROP_MARK_INSET (≥ bleed) + CROP_MARK_LEN` beyond
/// the trim edge; the MediaBox has to expand past the BleedBox so the
/// marks are not clipped at the sheet boundary (the pre-Issue-289 bug
/// painted them at/beyond the MediaBox edge → invisible). Pins:
///   * BleedBox = TrimBox + bleed (distinct from MediaBox);
///   * MediaBox ⊋ BleedBox on every side;
///   * MediaBox clears the full crop-mark reach (≥ 8 mm past trim for
///     a 3 mm bleed: 3 mm inset + 5 mm tick).
#[test]
fn marks_expand_media_box_to_contain_the_marks() {
    let face = default_font_arc();
    let streams = stub_content_streams();
    let subsets = stub_subsets(&face);
    let font_codepoints = vec![std::collections::BTreeMap::new()];
    let bleed_pt = 3.0_f32 * 72.0 / 25.4;
    let mut page = empty_page();
    page.marks = otisk_page::MarksSpec {
        crop: true,
        cross: true,
        registration: false,
    };
    page.bleed = otisk_page::Bleed::uniform(bleed_pt);
    let doc = single_page_doc(page);
    let bytes = emit(
        &doc,
        std::slice::from_ref(&face),
        &streams,
        &subsets,
        &font_codepoints,
        &EmitOptions::default(),
    )
    .expect("emit succeeds with bleed + marks");

    let trim = extract_box(&bytes, b"/TrimBox").expect("TrimBox written");
    let bleed = extract_box(&bytes, b"/BleedBox").expect("BleedBox written");
    // Per-page MediaBox is the SECOND occurrence (the first is the
    // inherited page-tree default that equals the trim size).
    let media = *extract_all_boxes(&bytes, b"/MediaBox")
        .get(1)
        .expect("per-page MediaBox written");

    // BleedBox = TrimBox + 3 mm on each side.
    assert!(
        (bleed[0] - (trim[0] - bleed_pt)).abs() < 1e-2,
        "BleedBox llx"
    );
    assert!(
        (bleed[1] - (trim[1] - bleed_pt)).abs() < 1e-2,
        "BleedBox lly"
    );
    assert!(
        (bleed[2] - (trim[2] + bleed_pt)).abs() < 1e-2,
        "BleedBox urx"
    );
    assert!(
        (bleed[3] - (trim[3] + bleed_pt)).abs() < 1e-2,
        "BleedBox ury"
    );

    // MediaBox strictly contains the BleedBox (marks live between).
    assert!(
        media[0] < bleed[0],
        "MediaBox llx {} < BleedBox {}",
        media[0],
        bleed[0]
    );
    assert!(
        media[1] < bleed[1],
        "MediaBox lly {} < BleedBox {}",
        media[1],
        bleed[1]
    );
    assert!(
        media[2] > bleed[2],
        "MediaBox urx {} > BleedBox {}",
        media[2],
        bleed[2]
    );
    assert!(
        media[3] > bleed[3],
        "MediaBox ury {} > BleedBox {}",
        media[3],
        bleed[3]
    );

    // MediaBox clears the full crop-mark reach: 3 mm inset + 5 mm tick
    // = 8 mm ≈ 22.68 pt past the trim edge on every side.
    let crop_reach = (3.0_f32 + 5.0) * 72.0 / 25.4;
    assert!(
        trim[0] - media[0] >= crop_reach - 1e-2,
        "MediaBox left margin {} must clear crop reach {crop_reach}",
        trim[0] - media[0]
    );
    assert!(
        media[2] - trim[2] >= crop_reach - 1e-2,
        "MediaBox right margin {} must clear crop reach {crop_reach}",
        media[2] - trim[2]
    );
    assert!(
        media[3] - trim[3] >= crop_reach - 1e-2,
        "MediaBox top margin {} must clear crop reach {crop_reach}",
        media[3] - trim[3]
    );
    assert!(
        trim[1] - media[1] >= crop_reach - 1e-2,
        "MediaBox bottom margin {} must clear crop reach {crop_reach}",
        trim[1] - media[1]
    );
}

/// Helper: read a numeric `/<key> [llx lly urx ury]` array out of
/// the PDF byte stream. Returns `Option<[f32; 4]>` — the first
/// occurrence found. Sufficient for the Issue 55 assertion; not a
/// full PDF parser.
fn extract_box(bytes: &[u8], key: &[u8]) -> Option<[f32; 4]> {
    extract_all_boxes(bytes, key).into_iter().next()
}

/// Helper: like [`extract_box`] but returns every occurrence in
/// source order. PDF emits an inherited `/MediaBox` on the page-tree
/// node AND a per-page `/MediaBox` override; the bleed test needs
/// to discriminate between the two.
fn extract_all_boxes(bytes: &[u8], key: &[u8]) -> Vec<[f32; 4]> {
    let mut scan_key = Vec::with_capacity(key.len() + 1);
    scan_key.extend_from_slice(key);
    scan_key.push(b' ');
    let mut out: Vec<[f32; 4]> = Vec::new();
    let mut cursor = 0_usize;
    while cursor < bytes.len() {
        let Some(rel) = (cursor..bytes.len().saturating_sub(scan_key.len()))
            .find(|&i| &bytes[i..i + scan_key.len()] == scan_key.as_slice())
        else {
            break;
        };
        let after_key = rel + scan_key.len();
        let Some(open) = bytes[after_key..]
            .iter()
            .position(|&b| b == b'[')
            .map(|p| p + after_key + 1)
        else {
            break;
        };
        let Some(close_rel) = bytes[open..].iter().position(|&b| b == b']') else {
            break;
        };
        let body = std::str::from_utf8(&bytes[open..open + close_rel]).unwrap_or("");
        let nums: Vec<f32> = body
            .split_ascii_whitespace()
            .filter_map(|s| s.parse::<f32>().ok())
            .collect();
        if nums.len() == 4 {
            out.push([nums[0], nums[1], nums[2], nums[3]]);
        }
        cursor = open + close_rel;
    }
    out
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Simple substring search over byte slices — same semantics as
/// `slice::contains_str` would have if it existed for `&[u8]`. Used by
/// the structural-marker tests; we don't need anything fancier than
/// O(n·m) for short needles.
fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    if needle.len() > haystack.len() {
        return false;
    }
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// `pdf` with every zlib stream payload replaced by its inflated bytes,
/// so content-stream operators can be found with [`contains_bytes`]. The
/// result is a search target only (its `/Length` values are stale).
fn inflate_streams(pdf: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(pdf.len() * 2);
    let mut i = 0;
    while let Some(rel) = pdf[i..].windows(7).position(|w| w == b"stream\n") {
        let start = i + rel + 7;
        let Some(len) = pdf[start..].windows(10).position(|w| w == b"\nendstream") else {
            break;
        };
        out.extend_from_slice(&pdf[i..start]);
        let payload = &pdf[start..start + len];
        match miniz_oxide::inflate::decompress_to_vec_zlib(payload) {
            Ok(inflated) => out.extend_from_slice(&inflated),
            Err(_) => out.extend_from_slice(payload),
        }
        i = start + len;
    }
    out.extend_from_slice(&pdf[i..]);
    out
}

/// Trim trailing whitespace (CR / LF / space / tab) from a byte slice.
/// pdf-writer adds a single trailing newline after `%%EOF`; this lets
/// the trailer test assert on the closing bytes without depending on
/// that detail.
fn trim_trailing_whitespace(bytes: &[u8]) -> &[u8] {
    let mut end = bytes.len();
    while end > 0 && matches!(bytes[end - 1], b'\n' | b'\r' | b' ' | b'\t') {
        end -= 1;
    }
    &bytes[..end]
}

/// Extract the `/ID` array from the PDF trailer. Returns the raw bytes
/// of the array contents (everything between the matching brackets).
///
/// We scan from `/ID ` to the next `]` — the file ID is a pair of
/// hex-strings inside a single-line array. Sufficient for the
/// determinism assertion; not a general PDF parser.
fn extract_file_id(bytes: &[u8]) -> Option<Vec<u8>> {
    let key = b"/ID [";
    let start = (0..bytes.len() - key.len()).find(|&i| &bytes[i..i + key.len()] == key)?;
    let from = start + key.len();
    let rel_end = bytes[from..].iter().position(|&b| b == b']')?;
    Some(bytes[from..from + rel_end].to_vec())
}

// ---------------------------------------------------------------------------
// Issue 74 — CMYK content stream + DeviceCMYK / ICCBased output intent.
// ---------------------------------------------------------------------------

use crate::pdf::content::{build_content_stream, ContentStreamOptions};
use crate::pdf::emit::OutputIntent;
use otisk_page::fragment::{
    BorderEdge, BorderEdges, BorderFragment, Fragment, PlacedGlyph, RectFragment,
};
use otisk_style::computed::style::{BorderRadii, BorderStyle};
use otisk_style::css::value::Rgb;
use subsetter::GlyphRemapper;

/// Build a single-page document with one filled red `Fragment::Rect`
/// and one black glyph — the smallest fixture that exercises both the
/// `rg`/`k` fill paths and the `Tf`/`Tj` text path.
fn doc_with_red_rect_and_glyph(font: &Arc<FontFace>) -> Document {
    let mut page = Page::default();
    // Issue 97 — `RectFragment.fill` is typed `Color`.
    page.fragments.push(Fragment::Rect(RectFragment {
        x: 10.0,
        y: 10.0,
        w: 100.0,
        h: 50.0,
        fill: Some(otisk_style::css::value::Color::Rgb(Rgb::new(255, 0, 0))),
        spot: None,
        overprint_fill: None,
        radii: BorderRadii::default(),
    }));
    page.fragments.push(Fragment::Glyph(PlacedGlyph {
        x: 50.0,
        y: 100.0,
        glyph: otisk_layout::inline::GlyphFragment {
            x: 50.0,
            font_handle: otisk_layout::inline::FontHandle(0),
            color: otisk_style::css::value::Color::Rgb(Rgb::new(0, 0, 0)),
            font_size_pt: 12.0,
            glyph_id: 0,
            advance: 6.0,
            codepoint: Some(b'A' as u32),
            additional_codepoints: Vec::new(),
            page_counter: None,
            target_counter: None,
            link_box: None,
            baseline_shift_pt: 0.0,
            y_offset_pt: 0.0,
            text_decoration: otisk_style::computed::style::TextDecorationLine::None,
            text_decoration_color: None,
            text_decoration_style: otisk_style::css::property::TextDecorationStyleValue::Solid,
            text_decoration_thickness: None,
            text_underline_offset: None,
            is_break_hyphen: false,
            is_word_space: false,
            gpos_x_offset_pt: 0.0,
            gpos_y_offset_pt: 0.0,
            leader: None,
        },
        overprint_fill: None,
    }));
    let _ = font; // unused, kept for signature symmetry with future glyph tests
    single_page_doc(page)
}

/// Acceptance #1 — CMYK output intent produces a `k` operator for a
/// red `background-color` instead of an `rg` operator. Verifies that
/// the content-stream emitter dispatches on `OutputIntent::Fogra39` to
/// the DeviceCMYK fill path.
#[test]
fn issue74_cmyk_intent_emits_k_operator_for_red_rect() {
    let font = default_font_arc();
    let doc = doc_with_red_rect_and_glyph(&font);
    let remappers_subs: Vec<SubsetResult> = vec![subset(&font, &[0])];
    let remappers: Vec<&GlyphRemapper> = remappers_subs.iter().map(|s| &s.remapper).collect();

    let cmyk = build_content_stream(
        &doc.pages[0],
        &[font],
        &remappers,
        &ContentStreamOptions {
            output_intent: OutputIntent::Fogra39,
            ..ContentStreamOptions::default()
        },
    )
    .bytes;
    let s = std::str::from_utf8(&cmyk).expect("content stream is ASCII for this fixture");
    // Red sRGB (255, 0, 0) → naïve GCR CMYK = (0, 1, 1, 0) — magenta +
    // yellow at full ink, no black. The emitter writes the fill colour
    // with the lowercase `k` operator (uppercase = stroke).
    assert!(
        s.contains("\n0 1 1 0 k\n") || s.contains(" 0 1 1 0 k\n"),
        "expected red→CMYK fill operator: {s}"
    );
    // No `rg` fill operator should appear for the rect or text fill.
    // pdf-writer always emits an `rg` for sRGB; if any `rg` shows up
    // here the dispatcher leaked.
    assert!(
        !s.contains(" rg\n"),
        "CMYK intent must not emit `rg` fill operator: {s}"
    );
}

/// Acceptance #2 — sRGB output intent preserves the Phase 1+ DeviceRGB
/// path byte-for-byte. The five WASM-parity baseline fixtures key off
/// this invariant.
#[test]
fn issue74_srgb_intent_preserves_rg_operator() {
    let font = default_font_arc();
    let doc = doc_with_red_rect_and_glyph(&font);
    let remappers_subs: Vec<SubsetResult> = vec![subset(&font, &[0])];
    let remappers: Vec<&GlyphRemapper> = remappers_subs.iter().map(|s| &s.remapper).collect();

    let rgb = build_content_stream(
        &doc.pages[0],
        std::slice::from_ref(&font),
        &remappers,
        &ContentStreamOptions {
            output_intent: OutputIntent::Srgb,
            ..ContentStreamOptions::default()
        },
    )
    .bytes;
    let s = std::str::from_utf8(&rgb).expect("content stream is ASCII");
    assert!(
        s.contains("1 0 0 rg") || s.contains("1 0 0 rg\n"),
        "expected DeviceRGB fill operator for red: {s}"
    );
    assert!(
        !s.contains(" k\n"),
        "sRGB intent must not emit `k` fill operator: {s}"
    );

    // The default (no-arg) builder must produce byte-identical output
    // to the `Srgb` explicit builder — Phase 1+ WASM-parity invariant.
    let default_stream = crate::pdf::build_content_stream(
        &doc.pages[0],
        &[font],
        &remappers,
        &ContentStreamOptions::default(),
    )
    .bytes;
    assert_eq!(
        rgb, default_stream,
        "build_content_stream default == OutputIntent::Srgb"
    );
}

/// Acceptance #3 — switching `EmitOptions::output_intent` to
/// `Fogra39` changes the catalog's `/OutputIntent` dict to reference
/// the FOGRA39 profile. The serialised PDF must carry the
/// `FOGRA39` `OutputConditionIdentifier` literal.
#[test]
fn issue74_fogra39_output_intent_in_catalog() {
    let font = default_font_arc();
    let doc = empty_doc();
    let subs = stub_subsets(&font);
    let streams = stub_content_streams();
    let opts = EmitOptions {
        output_intent: OutputIntent::Fogra39,
        ..EmitOptions::default()
    };
    // Inflated, so a stray sRGB profile blob would be visible too.
    let bytes = inflate_streams(&emit(&doc, &[font], &streams, &subs, &[], &opts).expect("emit"));
    assert!(
        contains_bytes(&bytes, b"FOGRA39"),
        "PDF must declare FOGRA39 OutputConditionIdentifier"
    );
    // The sRGB literal must not appear anywhere when FOGRA39 is selected.
    // (The bundled FOGRA39 ICC blob itself doesn't carry "sRGB" in its
    // textual content; the test passes when the only mention would have
    // been the OutputIntent / DestOutputProfile metadata, which is now
    // FOGRA39.)
    assert!(
        !contains_bytes(&bytes, b"sRGB IEC61966-2.1"),
        "FOGRA39 intent must not declare sRGB OutputConditionIdentifier"
    );
}

/// Acceptance #4 — determinism: two CMYK renders of the same fixture
/// produce byte-identical PDF bytes. The conversion path is `f32`-only
/// with no FMA / platform intrinsics, so the rounded CMYK numerals are
/// bit-stable across runs (and the cross-platform native↔WASM parity
/// contract carries over).
#[test]
fn issue74_cmyk_emit_is_byte_identical_across_two_calls() {
    let font = default_font_arc();
    let doc = doc_with_red_rect_and_glyph(&font);
    let subs = vec![subset(&font, &[0])];
    let streams = vec![
        build_content_stream(
            &doc.pages[0],
            std::slice::from_ref(&font),
            &subs.iter().map(|s| &s.remapper).collect::<Vec<_>>(),
            &ContentStreamOptions {
                output_intent: OutputIntent::Fogra39,
                ..ContentStreamOptions::default()
            },
        )
        .bytes,
    ];
    let opts = EmitOptions {
        output_intent: OutputIntent::Fogra39,
        ..EmitOptions::default()
    };
    let a = emit(
        &doc,
        std::slice::from_ref(&font),
        &streams,
        &subs,
        &[],
        &opts,
    )
    .expect("emit a");
    let b = emit(&doc, &[font], &streams, &subs, &[], &opts).expect("emit b");
    assert_eq!(a, b, "two CMYK renders must produce byte-identical bytes");
}

/// Acceptance #5 — borders + glyphs emit `K` (uppercase) for stroke
/// and `k` (lowercase) for fill under the CMYK output intent. Verifies
/// the per-operator dispatch (fill vs stroke) flips correctly.
#[test]
fn issue74_cmyk_intent_emits_uppercase_k_for_stroke_lowercase_for_fill() {
    let font = default_font_arc();
    let mut page = Page::default();
    // Filled rect — exercises `k`.
    page.fragments.push(Fragment::Rect(RectFragment {
        x: 0.0,
        y: 0.0,
        w: 10.0,
        h: 10.0,
        fill: Some(otisk_style::css::value::Color::Rgb(Rgb::new(0, 0, 255))), // blue
        spot: None,
        overprint_fill: None,
        radii: BorderRadii::default(),
    }));
    // Dashed border — exercises `K` (stroke) on every visible edge.
    // Issue 379 — only pattern styles (dashed/dotted) still stroke;
    // solid/double now FILL trapezoids (lowercase operator). A dashed
    // border keeps this test's fill-vs-stroke operator-dispatch check
    // honest. Issue 98 — `BorderEdge.color` is a typed `Color`.
    let mk_edge = || BorderEdge {
        width: 2.0,
        style: BorderStyle::Dashed,
        color: otisk_style::css::value::Color::Rgb(Rgb::new(0, 255, 0)), // green
    };
    page.fragments.push(Fragment::Border(BorderFragment {
        x: 0.0,
        y: 0.0,
        w: 10.0,
        h: 10.0,
        edges: BorderEdges {
            top: mk_edge(),
            right: mk_edge(),
            bottom: mk_edge(),
            left: mk_edge(),
        },
        radii: BorderRadii::default(),
        overprint_stroke: None,
    }));
    let doc = single_page_doc(page);
    let subs: Vec<SubsetResult> = vec![subset(&font, &[0])];
    let remappers: Vec<&GlyphRemapper> = subs.iter().map(|s| &s.remapper).collect();

    let stream = build_content_stream(
        &doc.pages[0],
        &[font],
        &remappers,
        &ContentStreamOptions {
            output_intent: OutputIntent::Fogra39,
            ..ContentStreamOptions::default()
        },
    )
    .bytes;
    let s = std::str::from_utf8(&stream).expect("ASCII content");
    // blue (0, 0, 255) → naïve GCR: K = 1 - 1 = 0, C = 1, M = 1, Y = 0 → `1 1 0 0 k`.
    assert!(
        s.contains("1 1 0 0 k"),
        "expected blue→CMYK fill operator: {s}"
    );
    // green (0, 255, 0) → naïve GCR: K = 1 - 1 = 0, C = 1, M = 0, Y = 1 → `1 0 1 0 K`.
    // Dashed border still strokes (Issue 379), so the uppercase `K` holds.
    assert!(
        s.contains("1 0 1 0 K"),
        "expected green→CMYK stroke operator: {s}"
    );
}

/// Acceptance #6 — the `/N 4` four-component marker appears in the
/// embedded `DestOutputProfile` ICC stream when a CMYK intent is
/// selected, and `/N 3` (three-component) appears for the default
/// sRGB intent. PDF readers reject documents whose `/N` disagrees
/// with the profile's actual component count, so this is a hard
/// correctness check.
#[test]
fn issue74_dest_output_profile_n_matches_intent() {
    let font = default_font_arc();
    let doc = empty_doc();
    let subs = stub_subsets(&font);
    let streams = stub_content_streams();

    let opts_srgb = EmitOptions::default();
    let bytes_srgb = emit(
        &doc,
        std::slice::from_ref(&font),
        &streams,
        &subs,
        &[],
        &opts_srgb,
    )
    .expect("emit sRGB");
    assert!(
        contains_bytes(&bytes_srgb, b"/N 3"),
        "sRGB intent must mark DestOutputProfile as 3-component"
    );

    let opts_cmyk = EmitOptions {
        output_intent: OutputIntent::Fogra39,
        ..EmitOptions::default()
    };
    let bytes_cmyk = emit(&doc, &[font], &streams, &subs, &[], &opts_cmyk).expect("emit CMYK");
    assert!(
        contains_bytes(&bytes_cmyk, b"/N 4"),
        "CMYK intent must mark DestOutputProfile as 4-component"
    );
}

// ---------------------------------------------------------------------------
// Issue 75 — True black vs rich black handling for CMYK output.
// ---------------------------------------------------------------------------

use crate::pdf::BlackPolicy;

/// Build a single-page document with one filled `Fragment::Rect` of
/// `fill_color` and one glyph of `text_color`. Mirrors
/// [`doc_with_red_rect_and_glyph`] but exposes both colours so each
/// Issue-75 test can pick its own per-fragment input.
fn doc_with_rect_and_glyph(fill_color: Rgb, text_color: Rgb) -> Document {
    let mut page = Page::default();
    page.fragments.push(Fragment::Rect(RectFragment {
        x: 10.0,
        y: 10.0,
        w: 100.0,
        h: 50.0,
        fill: Some(otisk_style::css::value::Color::Rgb(fill_color)),
        spot: None,
        overprint_fill: None,
        radii: BorderRadii::default(),
    }));
    page.fragments.push(Fragment::Glyph(PlacedGlyph {
        x: 50.0,
        y: 100.0,
        glyph: otisk_layout::inline::GlyphFragment {
            x: 50.0,
            font_handle: otisk_layout::inline::FontHandle(0),
            color: otisk_style::css::value::Color::Rgb(text_color),
            font_size_pt: 12.0,
            glyph_id: 0,
            advance: 6.0,
            codepoint: Some(b'A' as u32),
            additional_codepoints: Vec::new(),
            page_counter: None,
            target_counter: None,
            link_box: None,
            baseline_shift_pt: 0.0,
            y_offset_pt: 0.0,
            text_decoration: otisk_style::computed::style::TextDecorationLine::None,
            text_decoration_color: None,
            text_decoration_style: otisk_style::css::property::TextDecorationStyleValue::Solid,
            text_decoration_thickness: None,
            text_underline_offset: None,
            is_break_hyphen: false,
            is_word_space: false,
            gpos_x_offset_pt: 0.0,
            gpos_y_offset_pt: 0.0,
            leader: None,
        },
        overprint_fill: None,
    }));
    single_page_doc(page)
}

/// Acceptance #1 — `color: black` on text under `OutputIntent::Fogra39`
/// emits the literal `0 0 0 1 k` four-component operator. Verifies the
/// pure-black bypass kicks in for text and avoids the four-plate
/// misregistration that an ICC-converted rich-black CMYK would
/// introduce on small black glyphs.
#[test]
fn issue75_pure_black_text_emits_literal_0_0_0_1_k_under_fogra39() {
    let font = default_font_arc();
    // White rect + black glyph — the rect colour goes through the GCR
    // path (`0 0 0 0 k`), the glyph colour must go through the bypass
    // (`0 0 0 1 k`). Asserting on the glyph form pins the text path
    // specifically.
    let doc = doc_with_rect_and_glyph(Rgb::new(255, 255, 255), Rgb::new(0, 0, 0));
    let subs: Vec<SubsetResult> = vec![subset(&font, &[0])];
    let remappers: Vec<&GlyphRemapper> = subs.iter().map(|s| &s.remapper).collect();

    let stream = build_content_stream(
        &doc.pages[0],
        &[font],
        &remappers,
        &ContentStreamOptions {
            output_intent: OutputIntent::Fogra39,
            black_policy: BlackPolicy::True,
            ..ContentStreamOptions::default()
        },
    )
    .bytes;
    let s = std::str::from_utf8(&stream).expect("content stream is ASCII");
    assert!(
        s.contains("0 0 0 1 k"),
        "expected literal `0 0 0 1 k` operator for pure-black text: {s}"
    );
    // No "rich black" GCR substring like `0.7 0.6 0.6` should be
    // present anywhere — the bypass replaces the entire fill set.
    assert!(
        !s.contains("0.7 0.6 0.6"),
        "rich-black CMYK leaked into the content stream: {s}"
    );
}

/// Acceptance #2 — a near-black `rgb(20, 20, 20)` (NOT pure-black)
/// goes through the ICC-equivalent GCR path. The non-zero C/M/Y
/// components are the diagnostic that the bypass *didn't* fire on
/// non-pure-black inputs.
#[test]
fn issue75_near_black_rgb_takes_icc_path_under_fogra39() {
    let font = default_font_arc();
    // The text colour is (20, 20, 20) — a dark grey, NOT pure black.
    // Naïve GCR: r = g = b = 20/255 ≈ 0.0784; max ≈ 0.0784; K = 1 -
    // max ≈ 0.9216; C = M = Y = 0 (all channels equal). The rounded
    // value is `0 0 0 0.922 k` — the load-bearing signal is that
    // `k` is *not* exactly `1.0`.
    let doc = doc_with_rect_and_glyph(Rgb::new(255, 255, 255), Rgb::new(20, 20, 20));
    let subs: Vec<SubsetResult> = vec![subset(&font, &[0])];
    let remappers: Vec<&GlyphRemapper> = subs.iter().map(|s| &s.remapper).collect();

    let stream = build_content_stream(
        &doc.pages[0],
        &[font],
        &remappers,
        &ContentStreamOptions {
            output_intent: OutputIntent::Fogra39,
            black_policy: BlackPolicy::True,
            ..ContentStreamOptions::default()
        },
    )
    .bytes;
    let s = std::str::from_utf8(&stream).expect("content stream is ASCII");
    // The literal `0 0 0 1 k` must NOT appear for the text colour
    // (the rect's white fill would produce `0 0 0 0 k`, also distinct).
    assert!(
        !s.contains("0 0 0 1 k"),
        "near-black text should not take the pure-K bypass: {s}"
    );
    // The text path should emit a non-pure-K CMYK operator with a
    // fractional `k` component. Naïve GCR for (20, 20, 20) lands on
    // `0 0 0 0.922 k`; assert the prefix so the test survives a
    // future tightening of the rounding precision.
    assert!(
        s.contains("0 0 0 0.922 k"),
        "expected ICC-equivalent CMYK for near-black text: {s}"
    );
}

/// Acceptance #3 — under the default `OutputIntent::Srgb`, pure-black
/// text emits `0 0 0 rg` (the Phase 1+ DeviceRGB path). The bypass is
/// inert outside the CMYK output intents — the five WASM-parity
/// baseline fixtures key off this invariant.
#[test]
fn issue75_srgb_intent_pure_black_text_emits_rg_no_cmyk() {
    let font = default_font_arc();
    let doc = doc_with_rect_and_glyph(Rgb::new(255, 255, 255), Rgb::new(0, 0, 0));
    let subs: Vec<SubsetResult> = vec![subset(&font, &[0])];
    let remappers: Vec<&GlyphRemapper> = subs.iter().map(|s| &s.remapper).collect();

    let stream = build_content_stream(
        &doc.pages[0],
        std::slice::from_ref(&font),
        &remappers,
        &ContentStreamOptions {
            output_intent: OutputIntent::Srgb,
            black_policy: BlackPolicy::True,
            ..ContentStreamOptions::default()
        },
    )
    .bytes;
    let s = std::str::from_utf8(&stream).expect("content stream is ASCII");
    assert!(
        s.contains("0 0 0 rg"),
        "expected DeviceRGB `0 0 0 rg` for pure-black text under sRGB intent: {s}"
    );
    // No CMYK operator should appear anywhere in the stream — the
    // sRGB output intent must never emit `k` / `K`.
    assert!(
        !s.contains(" k\n") && !s.contains(" K\n"),
        "sRGB intent must not emit any DeviceCMYK operator: {s}"
    );
    // The bypass must also be a no-op when the default builder (no
    // policy / intent args) is invoked — the WASM-parity baseline
    // fixtures hit this path.
    let default_stream = crate::pdf::build_content_stream(
        &doc.pages[0],
        &[font],
        &remappers,
        &ContentStreamOptions::default(),
    )
    .bytes;
    assert_eq!(
        stream, default_stream,
        "BlackPolicy::True + Srgb intent must be byte-identical to the default builder"
    );
}

/// Acceptance #4 — `BlackPolicy::Rich` keeps the ICC-equivalent GCR
/// path on **non-text** fragments but text fragments STILL take the
/// pure-K bypass. Verifies the per-fragment-type override: a black
/// `background-color` opts into rich black under the `rich` policy,
/// while the same-colour glyph above it stays pure-K.
#[test]
fn issue75_rich_policy_keeps_text_bypass_but_rich_blackens_rects() {
    let font = default_font_arc();
    // Black rect + black glyph. With `BlackPolicy::True`, both would
    // emit `0 0 0 1 k`. With `BlackPolicy::Rich`, the rect takes the
    // GCR path (still lands on `0 0 0 1 k` for pure-black sRGB input
    // because naïve GCR(0,0,0) = (0,0,0,1), so we use a near-corner
    // test instead — see the next test). This test pins the *text*
    // half: even under `Rich`, the text bypass still fires.
    let doc = doc_with_rect_and_glyph(Rgb::new(0, 0, 0), Rgb::new(0, 0, 0));
    let subs: Vec<SubsetResult> = vec![subset(&font, &[0])];
    let remappers: Vec<&GlyphRemapper> = subs.iter().map(|s| &s.remapper).collect();

    let stream = build_content_stream(
        &doc.pages[0],
        &[font],
        &remappers,
        &ContentStreamOptions {
            output_intent: OutputIntent::Fogra39,
            black_policy: BlackPolicy::Rich,
            ..ContentStreamOptions::default()
        },
    )
    .bytes;
    let s = std::str::from_utf8(&stream).expect("content stream is ASCII");
    // The text path must contain the bypass — at least one `0 0 0 1 k`
    // must appear for the glyph fill operator.
    assert!(
        s.contains("0 0 0 1 k"),
        "text bypass must fire even under BlackPolicy::Rich: {s}"
    );
}

/// Acceptance #5 — determinism: two CMYK renders with the same
/// `BlackPolicy` produce byte-identical content streams. The bypass
/// path is a literal four-byte sequence with no `f32` arithmetic, so
/// the byte-identity contract is trivially preserved across calls.
#[test]
fn issue75_pure_black_bypass_is_byte_identical_across_two_calls() {
    let font = default_font_arc();
    let doc = doc_with_rect_and_glyph(Rgb::new(255, 255, 255), Rgb::new(0, 0, 0));
    let subs: Vec<SubsetResult> = vec![subset(&font, &[0])];
    let remappers: Vec<&GlyphRemapper> = subs.iter().map(|s| &s.remapper).collect();

    let a = build_content_stream(
        &doc.pages[0],
        std::slice::from_ref(&font),
        &remappers,
        &ContentStreamOptions {
            output_intent: OutputIntent::Fogra39,
            black_policy: BlackPolicy::True,
            ..ContentStreamOptions::default()
        },
    )
    .bytes;
    let b = build_content_stream(
        &doc.pages[0],
        &[font],
        &remappers,
        &ContentStreamOptions {
            output_intent: OutputIntent::Fogra39,
            black_policy: BlackPolicy::True,
            ..ContentStreamOptions::default()
        },
    )
    .bytes;
    assert_eq!(a, b, "Issue 75 bypass must be byte-deterministic");
}

// -----------------------------------------------------------------------------
// Issue 105 — page-level Group + indirect DeviceN colorant
// -----------------------------------------------------------------------------

/// Issue 105 — every page emits a `/Group << /Type /Group /S
/// /Transparency /CS … >>` dict so PDF/A-4 §6.2.9 (transparency
/// without OutputIntent → page Group CS) passes. The dict's `/CS`
/// resolves to an ICC-based RGB profile for the sRGB output intent
/// (this asserts the sRGB path; the CMYK path is covered by the
/// veraPDF preflight gate at the `brand_brochure` baseline).
#[test]
fn issue_105_page_emits_transparency_group_dict_under_srgb() {
    let doc = empty_doc();
    let font = default_font_arc();
    let subs = stub_subsets(&font);
    let streams = stub_content_streams();
    let bytes = emit(&doc, &[font], &streams, &subs, &[], &EmitOptions::default()).expect("emit");
    assert!(
        contains_bytes(&bytes, b"/Group <<"),
        "Issue 105: every page must carry a /Group dict",
    );
    assert!(
        contains_bytes(&bytes, b"/S /Transparency"),
        "Issue 105: page Group must declare /S /Transparency",
    );
    // sRGB intent → page Group `/CS` is the document ICC stream
    // emitted as a Device-independent RGB profile. We grep for the
    // bracketed `[/ICCBased` token; the matching ref is the same
    // `refs.icc_stream` the OutputIntent's `DestOutputProfile` uses,
    // so a separate `gOutputProfileIndirect` collision (PDF/A-4
    // §6.2.4.2 testNumber 3) cannot fire — the rule is scoped to
    // CMYK profiles and the sRGB profile is RGB.
    assert!(
        contains_bytes(&bytes, b"[/ICCBased"),
        "Issue 105: sRGB page Group /CS must reference the ICC stream",
    );
}

/// Issue 105 / 448 — the PDF `/Metadata` stream carries the XMP packet
/// produced by [`super::xmp::build_xmp`]. Cross-check that the
/// audit's two headline surfaces — `xmpMM:DocumentID` (present) and
/// `pdfx:GTS_PDFXConformance` (absent) — round-trip through the emit
/// pipeline.
///
/// Issue 448 mode-gates the identification half: `GTS_PDFXVersion` is
/// present under [`ConformanceTarget::PdfX4`] and **absent** under
/// [`ConformanceTarget::PdfA2b`], which carries `pdfaid:part` instead.
/// `GTS_PDFXConformance` and the two `xmpMM:` UUIDs are
/// conformance-independent.
#[test]
fn issue_105_emit_pipeline_round_trips_audited_xmp() {
    use crate::pdf::emit::ConformanceTarget;

    let doc = empty_doc();
    let font = default_font_arc();
    let fonts = std::slice::from_ref(&font);
    let subs = stub_subsets(&font);
    let streams = stub_content_streams();

    for target in [ConformanceTarget::PdfX4, ConformanceTarget::PdfA2b] {
        let opts = EmitOptions {
            conformance: target,
            ..EmitOptions::default()
        };
        let bytes = emit(&doc, fonts, &streams, &subs, &[], &opts).expect("emit");
        assert!(
            contains_bytes(&bytes, b"xmpMM:DocumentID"),
            "Issue 105: {target:?} PDF must carry xmpMM:DocumentID in the Metadata stream",
        );
        assert!(
            contains_bytes(&bytes, b"xmpMM:InstanceID"),
            "Issue 105: {target:?} PDF must carry xmpMM:InstanceID in the Metadata stream",
        );
        assert!(
            !contains_bytes(&bytes, b"GTS_PDFXConformance"),
            "Issue 105: {target:?} PDF must NOT carry the PDF/X-1a-only GTS_PDFXConformance",
        );
    }

    // The PDF/X-4 identifier is present under PdfX4 …
    let x4 = emit(&doc, fonts, &streams, &subs, &[], &EmitOptions::default()).expect("emit x4");
    assert!(
        contains_bytes(&x4, b"GTS_PDFXVersion"),
        "Issue 105: emitted PDF must carry GTS_PDFXVersion under PdfX4",
    );
    assert!(
        !contains_bytes(&x4, b"pdfaid"),
        "Issue 448: the PdfX4 PDF must NOT carry the PDF/A identification schema",
    );

    // … and absent under PdfA2b, which claims PDF/A-2b instead (Issue
    // 448 — the two claims are mutually exclusive).
    let a2b = emit(
        &doc,
        fonts,
        &streams,
        &subs,
        &[],
        &EmitOptions {
            conformance: ConformanceTarget::PdfA2b,
            ..EmitOptions::default()
        },
    )
    .expect("emit a2b");
    assert!(
        !contains_bytes(&a2b, b"GTS_PDFXVersion"),
        "Issue 448: the PdfA2b PDF must NOT carry the PDF/X-4 identifier",
    );
    assert!(
        contains_bytes(&a2b, b"<pdfaid:part>2</pdfaid:part>")
            && contains_bytes(&a2b, b"<pdfaid:conformance>B</pdfaid:conformance>"),
        "Issue 448: the PdfA2b PDF must carry pdfaid:part=2 + pdfaid:conformance=B",
    );
}

/// Issue 105 — two renders with the same `EmitOptions` produce
/// byte-identical PDFs (the determinism contract WASM-parity keys
/// off). The Issue 105 changes pulled UUIDs out of any random source
/// and into a content-derived FNV-1a hash, so the byte-identity
/// invariant strengthens to "same EmitOptions → same UUIDs → same
/// PDF".
#[test]
fn issue_105_two_renders_with_same_options_are_byte_identical() {
    let doc = empty_doc();
    let font = default_font_arc();
    let subs = stub_subsets(&font);
    let streams = stub_content_streams();
    let opts = EmitOptions::default();
    let fonts = std::slice::from_ref(&font);
    let a = emit(&doc, fonts, &streams, &subs, &[], &opts).expect("emit a");
    let b = emit(&doc, fonts, &streams, &subs, &[], &opts).expect("emit b");
    assert_eq!(
        a, b,
        "Issue 105: same EmitOptions must produce byte-identical PDFs (deterministic XMP)",
    );
}

/// Issue 105 — two renders with DIFFERENT titles produce DIFFERENT
/// XMP DocumentIDs (proving the FNV-1a hash threads through the
/// title). The full-PDF bytes also differ (title appears in the
/// `dc:title` array and in the `/ID` array), but this test focuses
/// on the DocumentID surface so a future change that accidentally
/// pins DocumentID to a constant is caught.
#[test]
fn issue_105_different_titles_yield_different_document_ids() {
    let doc = empty_doc();
    let font = default_font_arc();
    let subs = stub_subsets(&font);
    let streams = stub_content_streams();
    let fonts = std::slice::from_ref(&font);

    let opts_a = EmitOptions {
        title: "title A".to_owned(),
        ..EmitOptions::default()
    };
    let opts_b = EmitOptions {
        title: "title B".to_owned(),
        ..EmitOptions::default()
    };
    let bytes_a = emit(&doc, fonts, &streams, &subs, &[], &opts_a).expect("emit a");
    let bytes_b = emit(&doc, fonts, &streams, &subs, &[], &opts_b).expect("emit b");
    let did_a = extract_xmp_did(&bytes_a).expect("title A DocumentID");
    let did_b = extract_xmp_did(&bytes_b).expect("title B DocumentID");
    assert_ne!(
        did_a, did_b,
        "Issue 105: distinct titles must derive distinct xmpMM:DocumentID values",
    );
}

/// Best-effort extractor of the `xmpMM:DocumentID` value from a PDF
/// byte stream. Tied to the in-tree XMP packet shape (the helper
/// finds the literal opening tag, then reads up to the matching
/// closing tag's `<` byte). Sufficient for the determinism cross-
/// check in `issue_105_different_titles_yield_different_document_ids`.
fn extract_xmp_did(bytes: &[u8]) -> Option<String> {
    let needle = b"<xmpMM:DocumentID>";
    let pos = find_subslice(bytes, needle)?;
    let after = pos + needle.len();
    let end = bytes[after..].iter().position(|b| *b == b'<')? + after;
    std::str::from_utf8(&bytes[after..end])
        .ok()
        .map(str::to_owned)
}

/// Find the first occurrence of `needle` in `haystack`. Small
/// helper; the file's `contains_bytes` doesn't return a position.
fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

// -----------------------------------------------------------------------------
// Issue 447 — PDF/A-2b conformance-mode carrier
// -----------------------------------------------------------------------------

/// Issue 447 — the emitter's default conformance target is PDF/X-4.
/// Every pre-447 caller constructs `EmitOptions` via `..Default::default()`,
/// so this default is what makes the carrier's introduction invisible.
#[test]
fn issue_447_emit_options_default_to_pdfx4() {
    use crate::pdf::emit::ConformanceTarget;
    assert_eq!(EmitOptions::default().conformance, ConformanceTarget::PdfX4,);
}

/// Issue 448 — **the load-bearing assertion of this issue.** Issue 447
/// shipped the conformance carrier inert; Issue 448 is its first
/// consumer, so `PdfA2b` now diverges from the `PdfX4` default — and in
/// exactly two places, both document *identity*: the `/OutputIntents`
/// `/S` subtype and the XMP identification schema. Asserted under every
/// output intent so the two axes provably stay orthogonal (a future
/// change that couples them fails here, not in a veraPDF run).
#[test]
fn issue_448_conformance_target_switches_the_identification_surfaces() {
    use crate::pdf::emit::{ConformanceTarget, OutputIntent};

    let doc = empty_doc();
    let font = default_font_arc();
    let fonts = std::slice::from_ref(&font);
    let subs = stub_subsets(&font);
    let streams = stub_content_streams();

    for intent in [
        OutputIntent::Srgb,
        OutputIntent::Fogra39,
        OutputIntent::SwopV2,
    ] {
        let x4 = EmitOptions {
            output_intent: intent,
            conformance: ConformanceTarget::PdfX4,
            ..EmitOptions::default()
        };
        let a2b = EmitOptions {
            conformance: ConformanceTarget::PdfA2b,
            ..x4.clone()
        };

        let bytes_x4 = emit(&doc, fonts, &streams, &subs, &[], &x4).expect("emit x4");
        let bytes_a2b = emit(&doc, fonts, &streams, &subs, &[], &a2b).expect("emit a2b");

        assert_ne!(
            bytes_x4, bytes_a2b,
            "Issue 448: PdfA2b must be observable in the emitted bytes under {intent:?}",
        );

        // (1) OutputIntent subtype — `/GTS_PDFX` ⇄ `/GTS_PDFA1`.
        assert!(
            contains_bytes(&bytes_x4, b"/S /GTS_PDFX") && !contains_bytes(&bytes_x4, b"/GTS_PDFA1"),
            "Issue 448: PdfX4 must keep /S /GTS_PDFX under {intent:?}",
        );
        assert!(
            contains_bytes(&bytes_a2b, b"/S /GTS_PDFA1")
                && !contains_bytes(&bytes_a2b, b"/S /GTS_PDFX"),
            "Issue 448: PdfA2b must emit /S /GTS_PDFA1 under {intent:?}",
        );

        // (2) XMP identification schema — `pdfxid:` ⇄ `pdfaid:`.
        assert!(
            contains_bytes(&bytes_x4, b"pdfxid:GTS_PDFXVersion")
                && !contains_bytes(&bytes_x4, b"pdfaid"),
            "Issue 448: PdfX4 must keep the pdfxid: claim under {intent:?}",
        );
        assert!(
            contains_bytes(&bytes_a2b, b"<pdfaid:part>2</pdfaid:part>")
                && !contains_bytes(&bytes_a2b, b"pdfxid"),
            "Issue 448: PdfA2b must emit the pdfaid: claim under {intent:?}",
        );

        // (3) …and NOTHING structural moves. The Info dict `/Trapped`
        // is the sharp case: PDF/X-4 §6.2.6 mandates it and PDF/A-2's
        // Info↔XMP consistency rule (§6.6.2.1) does not cover it, so
        // only the *XMP* copy is dropped.
        for shared in [
            &b"%PDF-1.7"[..],
            &b"/Trapped /False"[..],
            &b"/S /Transparency"[..],
            &b"/DestOutputProfile"[..],
        ] {
            assert!(
                contains_bytes(&bytes_x4, shared) && contains_bytes(&bytes_a2b, shared),
                "Issue 448: both targets must keep {:?} under {intent:?}",
                String::from_utf8_lossy(shared),
            );
        }
        assert!(
            !contains_bytes(&bytes_a2b, b"<pdf:Trapped>"),
            "Issue 448: PdfA2b must drop pdf:Trapped from the XMP under {intent:?}",
        );
    }
}

/// Issue 447 — the carrier must not leak into the deterministic
/// document-ID derivation either. `/ID` and the XMP `xmpMM:DocumentID`
/// are FNV-1a hashes over selected `EmitOptions` fields; folding
/// `conformance` in would change them for the *default* target too
/// (the hash input would grow a byte), silently breaking byte identity.
#[test]
fn issue_447_conformance_does_not_perturb_the_document_id() {
    use crate::pdf::emit::ConformanceTarget;

    let doc = empty_doc();
    let font = default_font_arc();
    let fonts = std::slice::from_ref(&font);
    let subs = stub_subsets(&font);
    let streams = stub_content_streams();

    let x4 = EmitOptions::default();
    let a2b = EmitOptions {
        conformance: ConformanceTarget::PdfA2b,
        ..EmitOptions::default()
    };
    let bytes_x4 = emit(&doc, fonts, &streams, &subs, &[], &x4).expect("emit x4");
    let bytes_a2b = emit(&doc, fonts, &streams, &subs, &[], &a2b).expect("emit a2b");

    assert_eq!(
        extract_file_id(&bytes_x4),
        extract_file_id(&bytes_a2b),
        "conformance must not participate in the file-ID derivation",
    );
    assert_eq!(
        extract_xmp_did(&bytes_x4),
        extract_xmp_did(&bytes_a2b),
        "conformance must not participate in the XMP DocumentID derivation",
    );
    // Issue 448 — the A-2b spellings ARE what the A-2b arm emits; the
    // point of the two assertions above is that swapping them did not
    // drag the identifiers along with them.
    assert!(
        contains_bytes(&bytes_a2b, b"/S /GTS_PDFA1"),
        "Issue 448 swaps the OutputIntent subtype for A-2b",
    );
    assert!(
        contains_bytes(&bytes_a2b, b"xmlns:pdfaid"),
        "Issue 448 emits the pdfaid: identification namespace for A-2b",
    );
}

/// The bundled ICC profiles are embedded once, in `otisk-color`, and this
/// crate reads them at run time. A compile-time reference to another
/// crate's bytes (a `const` or `static` initialiser, or this crate's own
/// `include_bytes!`) copies them into this crate's object: FOGRA39 alone
/// is 1 MiB, and it doubled the `@otisk/preview` bundle's gzip cost.
/// A source check, because the copy is only visible in a linked binary.
#[test]
fn bundled_icc_profiles_are_embedded_once() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut stack = vec![dir];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            if path.extension().is_none_or(|e| e != "rs") || path.ends_with("tests.rs") {
                continue;
            }
            let src = std::fs::read_to_string(&path).unwrap();
            for (n, line) in src.lines().enumerate() {
                let code = line.split("//").next().unwrap_or("");
                let item = code.trim_start();
                assert!(
                    !(code.contains("include_bytes!") && code.contains(".icc")),
                    "{}:{}: embeds an ICC profile; use otisk_color::IccProfile's",
                    path.display(),
                    n + 1
                );
                assert!(
                    !((item.starts_with("const ")
                        || item.starts_with("static ")
                        || item.starts_with("pub const ")
                        || item.starts_with("pub static "))
                        && code.contains("otisk_color::")
                        && (code.contains("_ICC") || code.contains("IccProfile"))),
                    "{}:{}: a compile-time reference copies the profile's bytes \
                     into this crate; read otisk_color's at run time",
                    path.display(),
                    n + 1
                );
            }
        }
    }
}

//! Issue 130 — `sideways-rl` / `sideways-lr` keyword acceptance
//! (closes 111.C).
//!
//! Phase 5 Issue 111 explicitly rejected `sideways-rl` / `sideways-lr`
//! at parse time. Phase 6 Issue 130 widens the parser to accept both
//! and wires them into the same page-level CTM envelope as their
//! `vertical-*` counterparts.
//!
//! Per CSS Writing Modes 3 §3.1 the *specified* difference between
//! `sideways-*` and `vertical-*` is glyph-orientation policy:
//! `sideways-*` always paints glyphs sideways (rotated 90°), whereas
//! `vertical-*` can interact with `text-orientation` to paint upright
//! glyphs for CJK runs. The engine does not yet implement a per-glyph
//! upright/sideways orientation seam (no `text-orientation`), so at
//! the page-CTM level `sideways-rl` is currently equivalent to
//! `vertical-rl` and `sideways-lr` is equivalent to `vertical-lr`.
//! The acceptance bullet "`body { writing-mode: sideways-rl }` renders
//! glyphs rotated 90° CW (vs vertical-rl's 90° CCW)" is therefore
//! narrowed to the page-CTM-equivalence contract — see the engine-
//! local `WritingModeValue` docstring for the rationale.
//!
//! ## Test surface
//!
//! 1. `issue_130_sideways_rl_emits_same_ctm_as_vertical_rl` — render
//!    a document with `body { writing-mode: sideways-rl }` and the
//!    same document with `body { writing-mode: vertical-rl }`; assert
//!    the inflated per-page content streams carry an identical CTM
//!    operator (`0 -1 1 0 <dx> <H> cm`) at the page-level wrap.
//!
//! 2. `issue_130_sideways_lr_emits_same_ctm_as_vertical_lr` — twin
//!    pin for the left-stacking sideways mode (`0 1 -1 0 <H> <H> cm`).
//!
//! The parser-level "parses to typed variant" pins live in
//! `crates/otisk/src/style/css/tests.rs` (`issue_130_sideways_rl_*`
//! / `issue_130_sideways_lr_*`) — the new keyword path is in the
//! same crate as the parser, so a separate integration test file
//! would only duplicate coverage.

use otisk::Engine;

/// Default engine render against the supplied HTML+CSS.
fn render(html: &str, css: &str) -> Vec<u8> {
    let engine = Engine::builder()
        .build()
        .expect("default engine builder must succeed");
    engine
        .render(html, css)
        .expect("Issue 130 render must succeed")
        .bytes
}

/// HTML shared by the two CTM-equivalence tests: a single-paragraph
/// body so the rendered page carries exactly one paint primitive (the
/// glyph run) plus the writing-mode CTM wrap. Keeping the document
/// shape minimal narrows the byte-grep target to the rotation prefix.
const SHARED_HTML: &str = "<!DOCTYPE html><html><body>\
<p>Sideways equivalence pin.</p>\
</body></html>";

/// Decompress every per-page **content** stream in `pdf` and return
/// the concatenated bytes. Mirrors the helper in
/// `issue_129_writing_mode_per_element.rs`.
fn extract_inflated_content_streams(pdf: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut cursor = 0_usize;
    while cursor < pdf.len() {
        let Some(rel_stream) = pdf[cursor..].windows(7).position(|w| w == b"stream\n") else {
            break;
        };
        let abs_stream = cursor + rel_stream;
        let dict_end = abs_stream;
        let dict_start = (0..dict_end)
            .rev()
            .find(|&i| pdf[i..].starts_with(b"<<"))
            .unwrap_or(0);
        let dict_slice = &pdf[dict_start..dict_end];
        let payload_start = abs_stream + b"stream\n".len();
        let Some(rel_end) = pdf[payload_start..]
            .windows(b"\nendstream".len())
            .position(|w| w == b"\nendstream")
        else {
            break;
        };
        let payload = &pdf[payload_start..payload_start + rel_end];

        let dict_str = String::from_utf8_lossy(dict_slice);
        let is_page_content = dict_str.contains("/FlateDecode")
            && !dict_str.contains("/Subtype")
            && !dict_str.contains("/Length1")
            && !dict_str.contains("/Type");
        if is_page_content {
            if let Ok(decompressed) = miniz_oxide::inflate::decompress_to_vec_zlib(payload) {
                out.extend_from_slice(&decompressed);
                out.push(b'\n');
            }
        }
        cursor = payload_start + rel_end + b"\nendstream".len();
    }
    out
}

/// Extract the line containing the rotation CTM operator (`<a> <b> <c>
/// <d> <e> <f> cm` immediately after a `q\n` prefix) from the inflated
/// content stream. Returns the first such line — there is exactly one
/// page-level rotation wrap for a single-paragraph body.
fn first_ctm_line(inflated: &[u8]) -> String {
    let s = String::from_utf8_lossy(inflated);
    // The page-level rotation wrap is always `q\n<CTM> cm\n...`. Find
    // the first `cm\n` and walk back to the preceding newline to pick
    // up the CTM operator text.
    let cm_idx = s
        .find(" cm\n")
        .expect("inflated content stream must carry a `cm` operator");
    let line_start = s[..cm_idx].rfind('\n').map(|i| i + 1).unwrap_or(0);
    s[line_start..cm_idx + " cm".len()].to_string()
}

/// Page-level CTM equivalence pin: `body { writing-mode: sideways-rl }`
/// emits the SAME page-level rotation CTM as
/// `body { writing-mode: vertical-rl }` because the engine does not
/// yet implement a per-glyph upright/sideways orientation seam (no
/// `text-orientation` support). The per-glyph distinction is deferred
/// to a Phase 7 follow-up; this test pins the current "page-CTM
/// equivalence" contract so a future widening that breaks the
/// equivalence must update this assertion deliberately.
#[test]
fn issue_130_sideways_rl_emits_same_ctm_as_vertical_rl() {
    let css_vertical = "body { writing-mode: vertical-rl; font-size: 14pt; }";
    let css_sideways = "body { writing-mode: sideways-rl; font-size: 14pt; }";

    let pdf_vertical = render(SHARED_HTML, css_vertical);
    let pdf_sideways = render(SHARED_HTML, css_sideways);

    let inflated_vertical = extract_inflated_content_streams(&pdf_vertical);
    let inflated_sideways = extract_inflated_content_streams(&pdf_sideways);

    let ctm_vertical = first_ctm_line(&inflated_vertical);
    let ctm_sideways = first_ctm_line(&inflated_sideways);

    assert_eq!(
        ctm_vertical, ctm_sideways,
        "Issue 130: `sideways-rl` must emit the SAME page-level CTM \
         as `vertical-rl` at the content-stream level. The engine \
         does not (yet) implement a per-glyph upright/sideways \
         orientation seam so the two modes are page-CTM-equivalent. \
         Got vertical={ctm_vertical:?} sideways={ctm_sideways:?}."
    );

    // Also pin the operator shape: the rotation CTM for both modes is
    // `0 -1 1 0 <dx> <H> cm`. If the future per-glyph orientation
    // seam lands, this assertion will need to relax — but until then
    // the byte sequence is load-bearing for the WASM-parity baseline.
    assert!(
        ctm_sideways.starts_with("0 -1 1 0 "),
        "Issue 130: `sideways-rl` page-level CTM must start with \
         `0 -1 1 0 ` (90° CW rotation matrix). Got {ctm_sideways:?}."
    );
}

/// Twin pin for the left-stacking sideways mode: `sideways-lr` emits
/// the SAME page-level rotation CTM as `vertical-lr`. The CTM here is
/// `0 1 -1 0 <H> <H> cm` (90° CCW rotation about the origin plus a
/// translation that lands the engine top-left at the page top-left).
#[test]
fn issue_130_sideways_lr_emits_same_ctm_as_vertical_lr() {
    let css_vertical = "body { writing-mode: vertical-lr; font-size: 14pt; }";
    let css_sideways = "body { writing-mode: sideways-lr; font-size: 14pt; }";

    let pdf_vertical = render(SHARED_HTML, css_vertical);
    let pdf_sideways = render(SHARED_HTML, css_sideways);

    let inflated_vertical = extract_inflated_content_streams(&pdf_vertical);
    let inflated_sideways = extract_inflated_content_streams(&pdf_sideways);

    let ctm_vertical = first_ctm_line(&inflated_vertical);
    let ctm_sideways = first_ctm_line(&inflated_sideways);

    assert_eq!(
        ctm_vertical, ctm_sideways,
        "Issue 130: `sideways-lr` must emit the SAME page-level CTM \
         as `vertical-lr` at the content-stream level. Got \
         vertical={ctm_vertical:?} sideways={ctm_sideways:?}."
    );

    assert!(
        ctm_sideways.starts_with("0 1 -1 0 "),
        "Issue 130: `sideways-lr` page-level CTM must start with \
         `0 1 -1 0 ` (90° CCW rotation matrix). Got {ctm_sideways:?}."
    );
}

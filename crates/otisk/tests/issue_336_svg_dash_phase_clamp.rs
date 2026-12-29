//! Issue 336 (Prince 16 parity audit) — negative SVG
//! `stroke-dashoffset` must NOT emit a negative PDF dash phase.
//!
//! PDF 32000-1 §8.4.3.6 requires the dash phase operand of the `d`
//! operator to be non-negative, and Chrome's PDF viewer rejects
//! negative phases in practice. Negative `stroke-dashoffset` is valid
//! SVG; usvg 0.47 validates the dash *array* (rejects negative
//! entries) but passes the *offset* through unclamped, so the
//! pre-Issue-336 vendored svg2pdf emitted a literal `[10 5] -7 d`.
//!
//! The fix (svg2pdf vendor patch `v0.14.0-vendored.3`,
//! `crates/svg2pdf/src/render/path.rs`) normalizes the phase into the
//! dash period via `rem_euclid` — visually identical (dash patterns
//! are periodic) and guaranteed `0.0 <= phase < sum`.
//!
//! Pins:
//! 1. `stroke-dasharray="10 5" stroke-dashoffset="-7"` →
//!    `[10 5] 8 d` (`rem_euclid(-7, 15) = 8`), and no `d` operator
//!    anywhere in the produced content carries a negative phase.
//! 2. A positive-offset control (`stroke-dashoffset="3"`) stays
//!    byte-unchanged: `[10 5] 3 d`.
//! 3. The clamp survives the full engine pipeline: an
//!    `<img src="*.svg">` render carries the clamped phase inside its
//!    (flate-compressed) Form XObject content stream.

use otisk::{Engine, InMemoryResolver};
use svg2pdf::{usvg, ConversionOptions};

/// SVG exercising the audit repro verbatim: dash period `10 + 5 = 15`,
/// offset `-7` → clamped phase `rem_euclid(-7, 15) = 8`.
const SVG_NEGATIVE_OFFSET: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="40" viewBox="0 0 100 40">
  <line x1="0" y1="20" x2="100" y2="20" stroke="#000000" stroke-width="2"
        stroke-dasharray="10 5" stroke-dashoffset="-7"/>
</svg>"##;

/// Positive-offset control — already in `[0, sum)`, must round-trip
/// unchanged through the clamp (`rem_euclid(3, 15) = 3`).
const SVG_POSITIVE_OFFSET: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="40" viewBox="0 0 100 40">
  <line x1="0" y1="20" x2="100" y2="20" stroke="#000000" stroke-width="2"
        stroke-dasharray="10 5" stroke-dashoffset="3"/>
</svg>"##;

/// Convert an SVG through the vendored `svg2pdf::to_chunk` with
/// `compress: false` so the Form XObject content stream is grep-able
/// as plain bytes.
fn svg_to_uncompressed_chunk_bytes(svg: &str) -> Vec<u8> {
    let options = usvg::Options::default();
    let tree = usvg::Tree::from_str(svg, &options).expect("fixture SVG must parse via usvg");
    let conversion = ConversionOptions {
        compress: false,
        ..ConversionOptions::default()
    };
    let (chunk, _ref) = svg2pdf::to_chunk(&tree, conversion).expect("to_chunk must succeed");
    chunk.as_bytes().to_vec()
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// Scan `bytes` for every dash-pattern operator (`[...] <phase> d`)
/// and return the raw phase tokens. The grammar pdf-writer emits is
/// `[<n> <n> ...] <phase> d`, whitespace-separated, so the token
/// between the closing `]` and the `d` keyword is the phase operand.
fn dash_phase_tokens(bytes: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(bytes);
    let mut phases = Vec::new();
    for (idx, _) in text.match_indices(']') {
        let rest = &text[idx + 1..];
        let mut tokens = rest.split_ascii_whitespace();
        let (Some(first), Some(second)) = (tokens.next(), tokens.next()) else {
            continue;
        };
        if second == "d" {
            phases.push(first.to_string());
        }
    }
    phases
}

/// Issue 336 acceptance #1 — the audit repro (`stroke-dasharray="10 5"
/// stroke-dashoffset="-7"`) emits the clamped `[10 5] 8 d`, not the
/// pre-fix `[10 5] -7 d`.
#[test]
fn issue_336_negative_dashoffset_clamps_via_rem_euclid() {
    let bytes = svg_to_uncompressed_chunk_bytes(SVG_NEGATIVE_OFFSET);
    assert!(
        contains(&bytes, b"[10 5] 8 d"),
        "expected the clamped dash pattern `[10 5] 8 d` (rem_euclid(-7, 15) = 8) in the content stream",
    );
    assert!(
        !contains(&bytes, b"[10 5] -7 d"),
        "the pre-Issue-336 unclamped `[10 5] -7 d` must not appear",
    );
}

/// Issue 336 acceptance #1 (strict form) — no `d` operator anywhere in
/// the produced chunk carries a negative phase operand.
#[test]
fn issue_336_no_negative_phase_on_any_dash_operator() {
    for svg in [SVG_NEGATIVE_OFFSET, SVG_POSITIVE_OFFSET] {
        let bytes = svg_to_uncompressed_chunk_bytes(svg);
        let phases = dash_phase_tokens(&bytes);
        assert!(
            !phases.is_empty(),
            "fixture must produce at least one dash-pattern `d` operator",
        );
        for phase in &phases {
            assert!(
                !phase.starts_with('-'),
                "PDF 32000-1 §8.4.3.6 violation: negative dash phase `{phase} d` in output (all phases: {phases:?})",
            );
        }
    }
}

/// Issue 336 acceptance #1 (control) — a positive in-period offset is
/// untouched by the clamp: `rem_euclid(3, 15) = 3`, byte-identical to
/// the pre-fix emit.
#[test]
fn issue_336_positive_dashoffset_control_unchanged() {
    let bytes = svg_to_uncompressed_chunk_bytes(SVG_POSITIVE_OFFSET);
    assert!(
        contains(&bytes, b"[10 5] 3 d"),
        "expected the positive-offset control `[10 5] 3 d` to round-trip unchanged",
    );
}

/// Issue 336 end-to-end — the clamp survives the full engine pipeline:
/// `<img src="dash.svg">` renders a PDF whose (flate-compressed) Form
/// XObject content stream carries the clamped `[10 5] 8 d`.
#[test]
fn issue_336_engine_render_carries_clamped_phase() {
    let url = "dash.svg";
    let html = format!(
        "<!DOCTYPE html><html><body><img src=\"{url}\" width=\"100\" height=\"40\"/></body></html>",
    );
    let mut resolver = InMemoryResolver::new();
    resolver.add(url, SVG_NEGATIVE_OFFSET.as_bytes().to_vec());
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .expect("engine builder must succeed");
    let out = engine.render(&html, "").expect("render must succeed");
    assert!(!out.bytes.is_empty(), "PDF bytes must be non-empty");

    let inflated = extract_inflated_content_streams(&out.bytes);
    assert!(
        contains(&inflated, b"[10 5] 8 d"),
        "expected the clamped `[10 5] 8 d` inside the engine-emitted Form XObject content stream",
    );
    assert!(
        !contains(&inflated, b"-7 d") && !contains(&out.bytes, b"-7 d"),
        "no `d` operator may carry the unclamped negative phase",
    );
    let phases = dash_phase_tokens(&inflated);
    assert!(
        phases.iter().all(|p| !p.starts_with('-')),
        "negative dash phase leaked into the engine PDF: {phases:?}",
    );
}

/// Decompress the `/FlateDecode` streams inside `pdf` and return one
/// concatenated byte stream. Adapted from the helper in
/// `tests/cmyk_background.rs` — the engine wraps content streams (and
/// svg2pdf's Form XObjects, via `ConversionOptions::compress = true`)
/// in `/Filter /FlateDecode`, so a naive byte-grep on the file misses
/// the dash operators. One adaptation: the dict header is located by
/// walking back to the enclosing `obj` keyword instead of the nearest
/// `<<` — svg2pdf's Form XObject dicts carry a nested `/Resources <<
/// ... >>` dict AFTER `/Filter /FlateDecode`, so the nearest-`<<`
/// heuristic lands inside the nested dict and misses the filter
/// declaration.
fn extract_inflated_content_streams(pdf: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut cursor = 0_usize;
    while cursor < pdf.len() {
        let Some(rel_stream) = pdf[cursor..].windows(7).position(|w| w == b"stream\n") else {
            break;
        };
        let abs_stream = cursor + rel_stream;
        // Walk backwards to the enclosing `obj` keyword so the slice
        // covers the FULL object dict (including any nested dicts).
        let dict_end = abs_stream;
        let dict_start = pdf[..dict_end]
            .windows(3)
            .rposition(|w| w == b"obj")
            .map(|i| i + 3)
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

        // Only decompress streams whose dict declares `/FlateDecode`
        // as their (only) filter. Skip image XObjects (`/Subtype
        // /Image` — NOT a bare `/Image` probe, which would false-match
        // the `/ProcSet [/PDF /Text /ImageC /ImageB]` entry inside
        // svg2pdf's Form XObject `/Resources`).
        let dict_str = String::from_utf8_lossy(dict_slice);
        if dict_str.contains("/FlateDecode") && !dict_str.contains("/Subtype /Image") {
            if let Ok(decompressed) = miniz_oxide::inflate::decompress_to_vec_zlib(payload) {
                out.extend_from_slice(&decompressed);
                out.push(b'\n');
            }
        }
        cursor = payload_start + rel_end + b"\nendstream".len();
    }
    out
}

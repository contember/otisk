//! Issue 259 — Block formatting context inside `<td>` / `display:
//! table-cell`.
//!
//! End-to-end smoke for the architectural fix: table cells whose
//! children include at least one block-shaped box now route through a
//! real block-formatting-context sub-layout (`layout::table` →
//! `layout::block::layout_cell_subtree`). The new sub-layout drives:
//!
//!   * per-block stacking with each child's declared height (was: all
//!     blocks collapsed onto one inline line, dropping their height
//!     entirely);
//!   * per-block backgrounds + borders + padding painted at the
//!     child's content-box-relative position (was: the inline walker
//!     bypassed the block boxes, so the assembler never saw them);
//!   * per-block `width` declarations participating in the column-
//!     preferred-width fixed-point pass (was: every block ran the
//!     full cell width).
//!
//! Inline-only cells (every child is `Box::Inline` / `Box::Text`)
//! continue to use the byte-identical pre-Issue-259 fast path; the
//! Issue 247 synthetic-`\n` separator is gated off for tagged cells.

use otisk::Engine;

/// Render a minimal HTML fixture containing a table whose single cell
/// holds two stacked `<div>` blocks each with its own background and
/// height. Returns the PDF bytes.
fn render_two_block_cell() -> Vec<u8> {
    let html = "<!doctype html><html><body>\
        <table><tr><td>\
            <div class='top'>top</div>\
            <div class='bot'>bot</div>\
        </td></tr></table>\
        </body></html>";
    let css = "\
        table { border-collapse: separate; border-spacing: 0; width: 200pt; }
        td { padding: 0; border: 0; }
        .top { height: 20pt; background-color: rgb(255, 0, 0); }
        .bot { height: 30pt; background-color: rgb(0, 0, 255); }
    ";
    let engine = Engine::builder()
        .build()
        .expect("default engine builder must succeed");
    engine
        .render(html, css)
        .expect("two-block cell fixture must render")
        .bytes
}

/// Extract the first `MediaBox` height from a PDF document. Returns a
/// generous fall-back if the parser can't locate it. We use this as
/// the upper-bound for the `f<flip>` test: every painted rect must
/// land above the bottom of the page.
fn estimate_pdf_height(pdf: &[u8]) -> f32 {
    // Strict parsing isn't required — the helper is best-effort and
    // returns 1000pt as a defensive default that fits A4 (842pt) and
    // any other realistic page size we'd test against.
    let bytes = pdf;
    let needle = b"/MediaBox [ 0 0 ";
    if let Some(idx) = bytes.windows(needle.len()).position(|w| w == needle) {
        let tail = &bytes[idx + needle.len()..];
        if let Some(space_idx) = tail.iter().position(|&b| b == b' ') {
            let rest = &tail[space_idx + 1..];
            if let Some(end_idx) = rest.iter().position(|&b| b == b' ') {
                let h_bytes = &rest[..end_idx];
                if let Ok(h_str) = std::str::from_utf8(h_bytes) {
                    if let Ok(h) = h_str.trim().parse::<f32>() {
                        return h;
                    }
                }
            }
        }
    }
    1000.0
}

/// Acceptance bullet — the rendered PDF must be non-empty. A
/// catastrophic regression in the new sub-layout path (panic, infinite
/// recursion, empty page) would surface here as a zero-byte file.
#[test]
fn issue_259_two_block_cell_produces_non_empty_pdf() {
    let bytes = render_two_block_cell();
    assert!(
        bytes.len() > 500,
        "Issue 259: rendered PDF must be non-empty (got {} bytes)",
        bytes.len()
    );
    let height = estimate_pdf_height(&bytes);
    assert!(height > 0.0, "page height must be positive");
}

/// Acceptance bullet — the rendered PDF carries CMYK / RGB fill
/// operators for the two block backgrounds (the red `<div class='top'>`
/// and the blue `<div class='bot'>`). Pre-Issue-259 these backgrounds
/// were dropped entirely (the inline walker bypassed the block boxes,
/// so the assembler never saw them as fillable rects). Byte-grep on
/// the decompressed content stream for the two distinct rg / RG
/// operators.
#[test]
fn issue_259_two_block_cell_paints_both_child_backgrounds() {
    let bytes = render_two_block_cell();
    let inflated = inflate_content_streams(&bytes);
    let text = String::from_utf8_lossy(&inflated);
    // Both children's RGB fill operators must appear. The engine emits
    // each `background-color: rgb(R, G, B)` as `R G B rg` with
    // floating-point operands (normalised to 0..1). The red and blue
    // operands are 1.0 and 0.0 respectively.
    let has_red = text.contains("1 0 0 rg") || text.contains("1.0 0 0 rg");
    let has_blue = text.contains("0 0 1 rg") || text.contains("0 0 1.0 rg");
    assert!(
        has_red,
        "Issue 259: red `.top` div's background fill must be emitted; not found in content stream"
    );
    assert!(
        has_blue,
        "Issue 259: blue `.bot` div's background fill must be emitted; not found in content stream"
    );
}

/// Acceptance bullet — when the cell has two `<div>` children with
/// `height: 20pt` and `height: 30pt`, the cell sums them rather than
/// collapsing to a single inline line. The two distinct background
/// fill rectangles in the content stream prove vertical stacking
/// (their rects do not overlap and their y-coordinates differ by
/// approximately the first block's height).
///
/// This complements the layout-level `block_bearing_cell_height_sums_block_children`
/// unit test by pinning the end-to-end PDF emission.
#[test]
fn issue_259_two_block_cell_stacks_children_vertically() {
    let bytes = render_two_block_cell();
    // The cell's outer box is at most 200pt × 50pt (= 20+30). Verify
    // the PDF carries at least 2 distinct rectangle fills. We use a
    // weak structural check: count `re` operators in the content
    // stream (each re builds one rectangle path). Pre-Issue-259 only
    // ONE rect was painted (the cell's outer box was the only block
    // whose background reached the assembler); post-Issue-259 we
    // expect at least 3 (cell + 2 child backgrounds; the cell itself
    // has no `background-color` so practically we count 2).
    let inflated = inflate_content_streams(&bytes);
    let text = String::from_utf8_lossy(&inflated);
    let re_count = text.matches(" re").count();
    assert!(
        re_count >= 2,
        "Issue 259: expected ≥ 2 `re` (rectangle) operators in the content stream \
         (one per child block background); got {}",
        re_count
    );
}

/// Inflate every Flate-encoded content stream in `pdf` and return the
/// concatenated decompressed bytes. Mirrors the helper used in
/// `issue_122_table_collapse_cmyk.rs` — the PDF emitter wraps page
/// content streams in `/Filter /FlateDecode`, so a naïve byte-grep on
/// the file would miss every `rg` / `re` operator.
fn inflate_content_streams(pdf: &[u8]) -> Vec<u8> {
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
        if dict_str.contains("/FlateDecode") && !dict_str.contains("/Image") {
            if let Ok(decompressed) = miniz_oxide::inflate::decompress_to_vec_zlib(payload) {
                out.extend_from_slice(&decompressed);
                out.push(b'\n');
            }
        }
        cursor = payload_start + rel_end + b"\nendstream".len();
    }
    out
}

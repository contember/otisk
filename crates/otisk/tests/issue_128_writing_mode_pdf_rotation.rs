//! Issue 128 — `writing-mode` PDF emit rotation (closes 111.A).
//!
//! Phase 5 Issue 111 shipped the `writing-mode` property surface
//! (parse + cascade + computed + inherit) but explicitly deferred the
//! PDF emit-side rotation per DEVIATIONS 111.A. Issue 128 closes that
//! gap for **page-level** rotation: when the document-level cascaded
//! writing-mode is `VerticalRl` or `VerticalLr`, the per-page content
//! stream is wrapped in a `q <CTM> cm ... Q` envelope so the body
//! (backgrounds, borders, margin boxes, footnotes, glyph runs) rotates
//! as one unit.
//!
//! ## Coordinate math (visually-derived for portrait pages)
//!
//! PDF uses a y-up coordinate system anchored at the page's bottom-
//! left (page rect `[0, 0, W, H]`). The CSS Writing Modes 3 §3.1
//! contract for `vertical-rl` is "lines flow top-to-bottom, columns
//! stack right-to-left"; `vertical-lr` is the mirror. The PDF `cm`
//! operator composes `(x, y) → (a·x + c·y + e, b·x + d·y + f)`.
//!
//! Phase 5 Issue 111 deferred the layout-engine side of vertical
//! writing modes: the box tree is still laid out for the unrotated
//! horizontal frame, so Issue 128 has to rotate the **already-laid-
//! out** content to put the first paragraph's first glyph at the
//! visible top-right (resp. top-left) corner.
//!
//! * **`vertical-rl`** — CTM `[0, -1, 1, 0, W - H, H]` → operator
//!   `0 -1 1 0 <W-H> <H> cm` (90° CW + translate by `(W-H, H)`).
//!   Engine top-left `(0, H)` (post-flip PDF coords of the first
//!   paragraph's first glyph) maps to page top-right `(W, H)`.
//! * **`vertical-lr`** — CTM `[0, 1, -1, 0, H, H]` → operator
//!   `0 1 -1 0 <H> <H> cm` (90° CCW + translate by `(H, H)`).
//!   Engine top-left `(0, H)` maps to page top-left `(0, H)`.
//!
//! ## Box invariants (rotation is content-only)
//!
//! The page's `MediaBox` / `TrimBox` / `BleedBox` / `ArtBox` stay in
//! the unrotated engine frame regardless of writing-mode. PDF 1.7
//! §14.11.1's `/Rotate` page-dict entry is **not** added either — that
//! entry is a viewer-orientation hint and combining it with a content-
//! stream rotation produces double-rotated output in some readers.

use otisk::Engine;

/// HTML body shared by every render below. Three short paragraphs let
/// the rotation prefix wrap a non-trivial glyph run (`BT ... ET`) so
/// the `q`/`Q` balance test exercises a realistic operator mix.
const HTML: &str = "<!DOCTYPE html><html><body>\
<p>Vertical writing mode.</p>\
<p>Lines stack right-to-left.</p>\
<p>Each line flows top to bottom.</p>\
</body></html>";

/// Default engine render against the supplied CSS. Mirrors the
/// canonical `Engine::builder()` invocation used by every other
/// `tests/issue_*.rs` integration test.
fn render_with_css(css: &str) -> Vec<u8> {
    let engine = Engine::builder()
        .build()
        .expect("default engine builder must succeed");
    engine
        .render(HTML, css)
        .expect("Issue 128 render must succeed")
        .bytes
}

/// Decompress every per-page **content** stream in `pdf` and return
/// the concatenated bytes. The PDF emitter wraps page content streams
/// in `/Filter /FlateDecode`, so a naïve byte-grep on the raw file
/// would miss the rotation prefix bytes.
///
/// Filter: a stream is treated as a page content stream iff its dict
/// is `<< /Length N /Filter /FlateDecode >>` (no `/Subtype`, no
/// `/Length1`, no `/Type`). Embedded fonts, CMaps, ICC profiles, and
/// image XObjects all carry one or more of those marker entries; the
/// page content stream is the only stream whose dict carries strictly
/// `/Length` + `/Filter` + nothing else. The Issue 128 acceptance
/// tests need to look only at the **page** content stream — counting
/// `q` / `Q` bytes across the embedded TrueType program (which is
/// also `/FlateDecode` and inlines random binary that happens to
/// include both byte values) produces a wild imbalance and falsely
/// trips the operator-balance assert.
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
        // Page content streams: `<< /Length N /Filter /FlateDecode >>`
        // — no `/Subtype`, no `/Length1` (font), no `/Type` (image /
        // form XObject / ICC). Any of those markers means the stream
        // is a font / image / CMap / metadata payload, not page
        // content.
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

/// Default Engine builder page size is A4 portrait: 595.2756 × 841.8898
/// pt (the [`otisk::page::PageSize::A4`] dimensions). The emit pass
/// formats both width and height via `format!("{:.6}", …)`, so the
/// rotation CTM operands round to six fractional digits.
///
/// We compute the expected strings dynamically from the engine's own
/// `PageSize::A4` so a future spec-pinned tweak to the A4 constants
/// (PDF point ≠ exact 1/72 inch) doesn't silently desync this test
/// from the emit-side `format!`. The `{:.6}` formatter is the canonical
/// one used by [`append_printer_marks`] and [`prepend_page_background`]
/// so the rotation prefix aligns with the rest of the emit pass.
fn a4_page_w_pt() -> f32 {
    otisk::page::PageSize::A4.width()
}
fn a4_page_h_pt() -> f32 {
    otisk::page::PageSize::A4.height()
}

/// Build the expected `vertical-rl` rotation prefix substring as it
/// appears in the inflated content stream:
/// `q\n0 -1 1 0 <W-H:.6> <H:.6> cm\n` — the leading `q` opens the
/// rotation scope, the `cm` operator installs the CTM (90° CW +
/// translate by `(W-H, H)`), and the matching `Q` closes the scope
/// at the very end of the stream.
fn expected_vertical_rl_prefix() -> String {
    let w = a4_page_w_pt();
    let h = a4_page_h_pt();
    let dx = w - h;
    format!("q\n0 -1 1 0 {dx:.6} {h:.6} cm\n")
}

/// Build the expected `vertical-lr` rotation prefix substring.
/// `q\n0 1 -1 0 <H:.6> <H:.6> cm\n` (90° CCW + translate by `(H, H)`).
fn expected_vertical_lr_prefix() -> String {
    let h = a4_page_h_pt();
    format!("q\n0 1 -1 0 {h:.6} {h:.6} cm\n")
}

// -----------------------------------------------------------------------------
// Acceptance tests
// -----------------------------------------------------------------------------

/// Acceptance bullet — `body { writing-mode: vertical-rl }` renders a
/// PDF whose per-page content stream carries the
/// `0 -1 1 0 <W-H> <H> cm` rotation prefix (90° CW about the
/// bottom-left + translate by `(W-H, H)`). The translation puts the
/// engine top-left (post y-flip PDF coords `(0, H)` — i.e. the first
/// paragraph's first glyph) at the visible page top-right `(W, H)`,
/// so the first column reads top-to-bottom and successive columns
/// flow right-to-left.
#[test]
fn issue_128_vertical_rl_emits_rotation_prefix() {
    let css = "body { writing-mode: vertical-rl; }";
    let pdf = render_with_css(css);
    let inflated = extract_inflated_content_streams(&pdf);
    let needle = expected_vertical_rl_prefix();
    let inflated_str = String::from_utf8_lossy(&inflated);
    assert!(
        inflated_str.contains(&needle),
        "Issue 128 acceptance: `body {{ writing-mode: vertical-rl }}` must \
         emit the rotation prefix {needle:?} in the per-page content \
         stream (CW rotation + translate by (W-H, H)). Inflated content \
         stream prefix was: {:?}",
        inflated_str.chars().take(200).collect::<String>(),
    );
}

/// Acceptance bullet (mirror) — `body { writing-mode: vertical-lr }`
/// renders a PDF whose per-page content stream carries the
/// `0 1 -1 0 <H> <H> cm` rotation prefix (90° CCW about the bottom-
/// left + translate by `(H, H)`). The translation puts the engine
/// top-left (post y-flip PDF coords `(0, H)`) at the visible page
/// top-left `(0, H)`, so the first column reads top-to-bottom and
/// successive columns flow left-to-right.
#[test]
fn issue_128_vertical_lr_emits_rotation_prefix() {
    let css = "body { writing-mode: vertical-lr; }";
    let pdf = render_with_css(css);
    let inflated = extract_inflated_content_streams(&pdf);
    let needle = expected_vertical_lr_prefix();
    let inflated_str = String::from_utf8_lossy(&inflated);
    assert!(
        inflated_str.contains(&needle),
        "Issue 128 acceptance: `body {{ writing-mode: vertical-lr }}` must \
         emit the rotation prefix {needle:?} in the per-page content \
         stream (CCW rotation + translate by (H, H)). Inflated content \
         stream prefix was: {:?}",
        inflated_str.chars().take(200).collect::<String>(),
    );
}

/// Regression guard — a document that does NOT declare a vertical
/// writing-mode must emit NO rotation prefix. The pre-Issue-128 byte
/// sequence is preserved verbatim for every horizontal-tb document
/// (every WASM-parity fixture except `writing_mode_vertical_rl` hits
/// this branch).
#[test]
fn issue_128_horizontal_tb_unchanged() {
    // Bare-`writing-mode: horizontal-tb` is equivalent to omitting
    // the declaration entirely; we render both and assert neither
    // carries either rotation CTM.
    let pdf_explicit = render_with_css("body { writing-mode: horizontal-tb; }");
    let pdf_default = render_with_css("");

    for (label, pdf) in [
        ("explicit horizontal-tb", &pdf_explicit),
        ("no declaration", &pdf_default),
    ] {
        let inflated = extract_inflated_content_streams(pdf);
        let inflated_str = String::from_utf8_lossy(&inflated);
        // Neither rotation CTM should appear anywhere — neither the
        // CCW (vertical-rl) form `0 1 -1 0 ` nor the CW
        // (vertical-lr) form `0 -1 1 0 0 ` (the trailing space pins
        // the operator boundary so a stray `-1 0 0` from an unrelated
        // path doesn't false-positive).
        assert!(
            !inflated_str.contains("0 1 -1 0 "),
            "Issue 128 regression guard ({label}): horizontal-tb output \
             MUST NOT carry the vertical-rl rotation CTM `0 1 -1 0 ...`. \
             Found in inflated content stream — the pre-Issue-128 byte \
             sequence has drifted."
        );
        assert!(
            !inflated_str.contains("0 -1 1 0 0 "),
            "Issue 128 regression guard ({label}): horizontal-tb output \
             MUST NOT carry the vertical-lr rotation CTM `0 -1 1 0 0 ...`. \
             Found in inflated content stream — the pre-Issue-128 byte \
             sequence has drifted."
        );
    }
}

/// Operator-stack balance — the rotation prefix injects exactly one
/// `q` at the very start and one `Q` at the very end of the per-page
/// content stream. The page's existing body fragments may themselves
/// open / close any number of nested `q`/`Q` scopes (printer marks,
/// page background, blend groups, …) but the **net** count must
/// balance, i.e. `q` count == `Q` count after the rotation wrap.
///
/// We compare against the same CSS rendered with `horizontal-tb` and
/// assert that the vertical-rl render carries **exactly one more** `q`
/// (the rotation-prefix `q\n`) and **exactly one more** `Q` (the
/// matching `Q\n` suffix). This sidesteps the false-positive risk of
/// counting raw `q` / `Q` byte occurrences (the `pdf_writer::Content`
/// serializer mixes single-space and newline separators between
/// operators, and a token-split over whitespace can mis-bin operators
/// emitted as `q\n` vs `q ` or split runs spanning hex strings).
fn count_byte_op(haystack: &[u8], op: u8) -> usize {
    // Count occurrences of `op` that appear as a stand-alone PDF token:
    // preceded by start-of-stream or whitespace AND followed by
    // whitespace or end-of-stream. This is the same boundary rule the
    // PDF spec uses for operator tokens (PDF 1.7 §7.2.2).
    let is_ws = |b: u8| matches!(b, b' ' | b'\n' | b'\r' | b'\t');
    let mut n = 0_usize;
    for (i, &b) in haystack.iter().enumerate() {
        if b != op {
            continue;
        }
        let prev_ws = i == 0 || is_ws(haystack[i - 1]);
        let next_ws = i + 1 == haystack.len() || is_ws(haystack[i + 1]);
        if prev_ws && next_ws {
            n += 1;
        }
    }
    n
}

#[test]
fn issue_128_vertical_rl_content_stream_is_balanced() {
    let css_body = "p { padding: 12pt; }";
    let css_rl = format!("body {{ writing-mode: vertical-rl; }} {css_body}");
    let pdf_rl = render_with_css(&css_rl);
    let pdf_tb = render_with_css(css_body);

    let inflated_rl = extract_inflated_content_streams(&pdf_rl);
    let inflated_tb = extract_inflated_content_streams(&pdf_tb);

    let q_rl = count_byte_op(&inflated_rl, b'q');
    let big_q_rl = count_byte_op(&inflated_rl, b'Q');
    let q_tb = count_byte_op(&inflated_tb, b'q');
    let big_q_tb = count_byte_op(&inflated_tb, b'Q');

    // Net balance — every render's `q` count must equal its `Q` count
    // (no operator stack imbalance anywhere).
    assert_eq!(
        q_rl, big_q_rl,
        "Issue 128: vertical-rl content stream `q` / `Q` operator counts \
         must balance. Got q={q_rl}, Q={big_q_rl}. A mismatch means the \
         rotation wrap left the graphics-state stack imbalanced."
    );
    assert_eq!(
        q_tb, big_q_tb,
        "Issue 128 regression guard: horizontal-tb content stream `q` / \
         `Q` operator counts must balance. Got q={q_tb}, Q={big_q_tb}."
    );

    // Delta — the rotation wrap MUST contribute exactly one `q` and
    // one `Q`. Any other delta means the wrap is mis-emitting or the
    // build_content_stream path inadvertently lost balance.
    assert_eq!(
        q_rl,
        q_tb + 1,
        "Issue 128: vertical-rl must add exactly ONE `q` operator (the \
         rotation prefix `q\\n0 -1 1 0 <W-H> <H> cm\\n`) on top of the \
         horizontal-tb baseline. Got q_rl={q_rl}, q_tb={q_tb} (delta = \
         {})",
        q_rl as isize - q_tb as isize,
    );
    assert_eq!(
        big_q_rl,
        big_q_tb + 1,
        "Issue 128: vertical-rl must add exactly ONE `Q` operator (the \
         closing `Q\\n` of the rotation wrap) on top of the \
         horizontal-tb baseline. Got Q_rl={big_q_rl}, Q_tb={big_q_tb} \
         (delta = {})",
        big_q_rl as isize - big_q_tb as isize,
    );
}

/// Box-invariant guard — `MediaBox` / `TrimBox` / `BleedBox` / `ArtBox`
/// dimensions stay in the unrotated frame for `vertical-rl`. The
/// rotation is content-only; rotating the boxes would break the PDF/X-4
/// box hierarchy (`MediaBox ⊇ BleedBox ⊇ TrimBox ⊇ ArtBox`) and would
/// also force readers to swap width/height when sizing print plates.
///
/// We assert two things:
/// 1. The MediaBox bytes match the A4 portrait dimensions verbatim
///    (no width/height swap from the rotation pass).
/// 2. No `/Rotate` page-dict entry exists. PDF 1.7 §14.11.1's
///    `/Rotate` is a viewer-orientation hint; combining it with a
///    content-stream rotation produces double-rotated output in some
///    readers, so the Issue 128 emit pass deliberately omits it.
#[test]
fn issue_128_vertical_rl_media_box_unchanged() {
    let css = "body { writing-mode: vertical-rl; }";
    let pdf = render_with_css(css);
    let pdf_str = String::from_utf8_lossy(&pdf);

    // The page dict's `/MediaBox` is written via pdf-writer's
    // serializer at the canonical six-fractional-digit formatting.
    // A4 portrait is `595.2756 595.275574` after the {:.6} round-
    // trip... actually pdf-writer uses ryu, so the float repr is
    // "595.2756" (trailing zeros stripped). We assert on the
    // engine-side `PageSize::A4` floats so the test stays in sync
    // with whatever pdf-writer's ryu emits.
    //
    // Critically — the literal `841.8898` (portrait HEIGHT) appears
    // in the MediaBox slot for the HEIGHT, not the WIDTH. A buggy
    // rotation pass that swapped width/height in the box-dict would
    // emit `841.8898 595.2756 ...` and trip this assert.
    let w = a4_page_w_pt();
    let h = a4_page_h_pt();
    // pdf-writer uses ryu (trailing zeros stripped); the typical
    // shapes for our A4 floats are "595.2756" and "841.8898" but
    // could format with more digits depending on float precision.
    // The robust check: find the literal `/MediaBox [0 0 <w> <h>]`
    // substring with width before height.
    let mb_marker = "/MediaBox [0 0 ";
    let media_box_idx = pdf_str
        .find(mb_marker)
        .expect("MediaBox dict entry must exist");
    let media_box_tail = &pdf_str[media_box_idx + mb_marker.len()..];
    let close_bracket = media_box_tail
        .find(']')
        .expect("MediaBox array must close with `]`");
    let dims_str = &media_box_tail[..close_bracket];
    // Parse the four numbers and assert (a) llx == 0, lly == 0,
    // (b) urx ≈ w (within 0.01 pt), (c) ury ≈ h. f32-equality through
    // ryu round-trip is reliable to within 1 ULP, but we use an
    // explicit tolerance so the test stays robust against pdf-writer
    // version drift.
    let dims: Vec<f32> = dims_str
        .split_ascii_whitespace()
        .filter_map(|s| s.parse::<f32>().ok())
        .collect();
    // `mb_marker` already consumed the leading `0 0 ` (the box origin),
    // so the captured tail is just `<urx> <ury>` — two entries, not
    // four. urx must match the page width (A4 portrait), ury must
    // match the page height.
    assert_eq!(
        dims.len(),
        2,
        "MediaBox urx/ury slice must carry 2 numeric entries, got {dims:?} from {dims_str:?}"
    );
    assert!(
        (dims[0] - w).abs() < 0.01,
        "Issue 128: vertical-rl MediaBox width (urx) must remain {w} (A4 \
         portrait, unrotated frame); got {} — the rotation pass must NOT \
         swap width/height in the box dict.",
        dims[0],
    );
    assert!(
        (dims[1] - h).abs() < 0.01,
        "Issue 128: vertical-rl MediaBox height (ury) must remain {h} (A4 \
         portrait, unrotated frame); got {}.",
        dims[1],
    );

    // No `/Rotate` page-dict entry — see test docstring.
    assert!(
        !pdf_str.contains("/Rotate "),
        "Issue 128: vertical-rl PDF must NOT carry a `/Rotate` page-dict \
         entry. PDF 1.7 §14.11.1 `/Rotate` is a viewer-orientation hint; \
         combining it with a content-stream rotation produces double- \
         rotated output in some readers."
    );
}

/// Determinism — two consecutive renders of a `vertical-rl` document
/// produce byte-identical PDFs. The rotation prefix uses `{:.6}` float
/// formatting (deterministic — `format!` is bit-stable across runs) and
/// is appended via a `Vec<u8>` extend, so the produced bytes must be
/// reproducible. Pins the Issue 128 thread against any future f32-
/// sensitive code that might creep into the page-width/height lookup or
/// the wrap helper.
#[test]
fn issue_128_vertical_rl_renders_deterministically() {
    let css = "body { writing-mode: vertical-rl; } p { padding: 12pt; }";
    let a = render_with_css(css);
    let b = render_with_css(css);
    assert_eq!(
        a,
        b,
        "Issue 128: two `writing-mode: vertical-rl` renders must produce \
         byte-identical PDFs ({} vs {} bytes); the rotation prefix must \
         be deterministic.",
        a.len(),
        b.len(),
    );
}

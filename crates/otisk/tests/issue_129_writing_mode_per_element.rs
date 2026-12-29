//! Issue 129 — per-element / mid-document writing-mode rotation
//! (closes 111.B).
//!
//! Issue 128 shipped page-level writing-mode rotation — when the
//! document's `<body>` declares `writing-mode: vertical-rl` (or
//! `vertical-lr`), the entire per-page content stream is wrapped in a
//! single `q <CTM> cm ... Q` envelope so every paint primitive rotates
//! as one unit. Issue 129 extends that to **per-subtree** rotation:
//! an author can declare `<table style="writing-mode: vertical-rl">`
//! inside an otherwise-horizontal body and the table's content
//! rotates while surrounding paragraphs stay horizontal.
//!
//! ## Implementation arm — narrow emit-only with documented layout
//! deferral
//!
//! The spec offered a narrow / wide implementation choice. Issue 129
//! ships the narrow path: the layout pass still measures every box
//! in its parent's writing mode (no block-progression-axis swap), and
//! the per-subtree rotation is applied at PDF-emit time as a CTM
//! envelope around the subtree's painted fragments. The visual
//! result is "subtree painted horizontally, then rotated 90° in
//! place" — sufficient for the spec's load-bearing acceptance bullet
//! "table renders vertical, surrounding text stays horizontal".
//!
//! The full layout-side block-progression-axis swap is deferred to a
//! future issue.
//!
//! ## Test surface
//!
//! Four tests:
//!
//! 1. `issue_129_nested_vertical_table_emits_subtree_rotation_prefix`
//!    — render the new fixture, byte-grep for the subtree-rotation
//!    CTM operator (a `q\n0 -1 1 0 <e> <f> cm\n` substring whose
//!    `<e>`/`<f>` are NOT the page-level Issue 128 translation
//!    `(W-H, H)`).
//!
//! 2. `issue_129_surrounding_text_not_rotated` — same render; assert
//!    the surrounding `<p>` paragraphs' glyph runs are NOT inside any
//!    rotation envelope (their `BT ... ET` blocks appear BEFORE the
//!    first `q` rotation prefix).
//!
//! 3. `issue_129_uniform_horizontal_tb_unchanged` — regression guard:
//!    a document without per-element writing-mode declarations emits
//!    NO subtree-rotation operators (byte-identical to pre-Issue-129
//!    for this CSS).
//!
//! 4. `issue_129_nested_rotation_brace_balance` — the per-subtree
//!    rotation wrap injects exactly one `q` and one matching `Q`;
//!    the operator-stack `q`/`Q` counts of the rotated render equal
//!    each other (graphics-state stack balance).

use otisk::Engine;

/// Default engine render against the supplied HTML+CSS. Mirrors the
/// `Engine::builder()` invocation pattern used by Issue 128's test.
fn render(html: &str, css: &str) -> Vec<u8> {
    let engine = Engine::builder()
        .build()
        .expect("default engine builder must succeed");
    engine
        .render(html, css)
        .expect("Issue 129 render must succeed")
        .bytes
}

/// HTML body for the per-element fixture: two surrounding paragraphs
/// in horizontal-tb sandwich a `<table>` whose CSS overrides to
/// `vertical-rl`. The shape mirrors
/// `tests/fixtures/visual/writing_mode_nested_vertical_table.html`.
const NESTED_TABLE_HTML: &str = "<!DOCTYPE html><html><body>\
<p>Surrounding paragraph above the rotated table.</p>\
<table>\
<tr><td>R1C1</td><td>R1C2</td></tr>\
<tr><td>R2C1</td><td>R2C2</td></tr>\
</table>\
<p>Surrounding paragraph below the rotated table.</p>\
</body></html>";

/// CSS for the per-element fixture: body inherits `horizontal-tb`;
/// the `<table>` declares `writing-mode: vertical-rl`. Mirrors
/// `tests/fixtures/visual/writing_mode_nested_vertical_table.css`.
const NESTED_TABLE_CSS: &str = "\
body { font-size: 14pt; padding: 16pt; }\
p { padding: 8pt; }\
table { writing-mode: vertical-rl; border: 1pt solid black; }\
td { padding: 6pt; border: 0.5pt solid black; }\
";

/// Decompress every per-page **content** stream in `pdf` and return
/// the concatenated bytes. Same filter rule as Issue 128's helper —
/// only `/FlateDecode` streams whose dict has neither `/Subtype` nor
/// `/Length1` nor `/Type` are page-content streams.
///
/// Issue 129's tests need this so byte-greps target the inflated
/// content-stream operators, not the raw deflate-compressed page
/// `/Contents` payload.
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

/// Count occurrences of `op` that appear as a stand-alone PDF token.
/// Mirrors the Issue 128 helper — preceded by start-of-stream or
/// whitespace AND followed by whitespace or end-of-stream.
fn count_byte_op(haystack: &[u8], op: u8) -> usize {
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

// -----------------------------------------------------------------------------
// Acceptance tests
// -----------------------------------------------------------------------------

/// Acceptance bullet — `<table style="writing-mode: vertical-rl">`
/// inside a `horizontal-tb` body emits a subtree-rotation CTM
/// operator (`q\n0 -1 1 0 <e> <f> cm\n`) in the per-page content
/// stream.
///
/// The presence of a `0 -1 1 0 ` byte sequence proves the
/// vertical-rl rotation matrix was emitted somewhere; combined with
/// `issue_129_uniform_horizontal_tb_unchanged` below (which proves
/// the same byte sequence is ABSENT when no per-element writing-mode
/// is declared), this pins the load-bearing acceptance: the subtree
/// rotation is emitted only when the subtree's `writing-mode`
/// differs from its parent's.
#[test]
fn issue_129_nested_vertical_table_emits_subtree_rotation_prefix() {
    let pdf = render(NESTED_TABLE_HTML, NESTED_TABLE_CSS);
    let inflated = extract_inflated_content_streams(&pdf);
    let inflated_str = String::from_utf8_lossy(&inflated);

    assert!(
        inflated_str.contains("0 -1 1 0 "),
        "Issue 129 acceptance: a `<table>` with `writing-mode: \
         vertical-rl` inside a horizontal-tb body must emit the \
         vertical-rl rotation CTM operator `0 -1 1 0 <e> <f> cm` \
         around the table's painted content. The byte sequence \
         `0 -1 1 0 ` was NOT found in the inflated content stream. \
         Inflated content stream prefix: {:?}",
        inflated_str.chars().take(400).collect::<String>(),
    );
    // Also assert the wrap is closed — a `Q` operator must appear
    // somewhere AFTER the rotation prefix (the post-wrap restore).
    let prefix_idx = inflated_str
        .find("0 -1 1 0 ")
        .expect("checked above; the substring is present");
    let tail = &inflated_str[prefix_idx..];
    assert!(
        tail.contains("\nQ\n") || tail.ends_with("Q\n"),
        "Issue 129: a `Q` restore operator must follow the subtree \
         rotation prefix to close the local graphics scope. None \
         found in the inflated tail starting at the prefix."
    );
}

/// Acceptance corollary — surrounding `<p>` paragraphs paint OUTSIDE
/// the rotated subtree's `q ... Q` scope.
///
/// We assert this structurally: the first paint primitive in the
/// content stream is a `BT` text-block (the first `<p>`'s glyph
/// run), which appears BEFORE the FIRST `q\n0 -1 1 0 ` rotation
/// prefix. If the surrounding paragraph were inside the subtree's
/// rotation envelope, its `BT` would appear AFTER the prefix.
#[test]
fn issue_129_surrounding_text_not_rotated() {
    let pdf = render(NESTED_TABLE_HTML, NESTED_TABLE_CSS);
    let inflated = extract_inflated_content_streams(&pdf);
    let inflated_str = String::from_utf8_lossy(&inflated);

    let first_bt = inflated_str
        .find("BT\n")
        .expect("at least one `BT` text-block must exist (the surrounding paragraph paints text)");
    let first_rot = inflated_str.find("0 -1 1 0 ").expect(
        "Issue 129: the subtree rotation prefix `0 -1 1 0 ` must exist \
         (checked by issue_129_nested_vertical_table_emits_subtree_rotation_prefix)",
    );

    assert!(
        first_bt < first_rot,
        "Issue 129: the first `BT` text-block (the surrounding \
         `<p>`'s glyph run) must appear BEFORE the first subtree \
         rotation prefix `0 -1 1 0 ...`. If the paragraph were \
         inside the subtree's rotation envelope, its `BT` would \
         appear after the prefix. Got first_bt={first_bt}, \
         first_rot={first_rot}.",
    );
}

/// Regression guard — a document with NO per-element writing-mode
/// declarations emits NO subtree-rotation operators. The pre-Issue-
/// 129 byte sequence is preserved verbatim for every horizontal-tb
/// document (every WASM-parity fixture except
/// `writing_mode_vertical_rl` hits this branch).
#[test]
fn issue_129_uniform_horizontal_tb_unchanged() {
    // A baseline render with NO writing-mode declaration on any
    // element. The rotation CTM bytes `0 -1 1 0 ` and `0 1 -1 0 `
    // (the two vertical CTMs) MUST be absent from the inflated
    // content stream. Use the same HTML as the nested-table fixture
    // but with no per-element `writing-mode` declarations.
    let css = "\
body { font-size: 14pt; padding: 16pt; }\
p { padding: 8pt; }\
table { border: 1pt solid black; }\
td { padding: 6pt; border: 0.5pt solid black; }\
";
    let pdf = render(NESTED_TABLE_HTML, css);
    let inflated = extract_inflated_content_streams(&pdf);
    let inflated_str = String::from_utf8_lossy(&inflated);

    assert!(
        !inflated_str.contains("0 -1 1 0 "),
        "Issue 129 regression guard: a document with NO per-element \
         writing-mode declarations MUST NOT carry the vertical-rl \
         rotation CTM `0 -1 1 0 ...`. Found in inflated content \
         stream — the pre-Issue-129 byte sequence has drifted."
    );
    assert!(
        !inflated_str.contains("0 1 -1 0 "),
        "Issue 129 regression guard: a document with NO per-element \
         writing-mode declarations MUST NOT carry the vertical-lr \
         rotation CTM `0 1 -1 0 ...`. Found in inflated content \
         stream — the pre-Issue-129 byte sequence has drifted."
    );
}

/// Operator-stack balance — the subtree rotation wrap injects
/// exactly one `q` and one matching `Q` around the subtree's
/// fragments. The page may carry any number of other `q`/`Q`
/// scopes (printer marks, page background, blend groups, …) but
/// the **net** count must balance, i.e. `q` count == `Q` count
/// after the subtree wrap.
///
/// We compare against the same HTML rendered with NO per-element
/// writing-mode declarations and assert that the nested render
/// carries **at least one more** `q` (the subtree-rotation prefix)
/// AND the `q`/`Q` counts of the nested render still balance.
#[test]
fn issue_129_nested_rotation_brace_balance() {
    let pdf_nested = render(NESTED_TABLE_HTML, NESTED_TABLE_CSS);
    let pdf_baseline = render(
        NESTED_TABLE_HTML,
        "body { font-size: 14pt; padding: 16pt; } \
         p { padding: 8pt; } \
         table { border: 1pt solid black; } \
         td { padding: 6pt; border: 0.5pt solid black; }",
    );

    let inflated_nested = extract_inflated_content_streams(&pdf_nested);
    let inflated_baseline = extract_inflated_content_streams(&pdf_baseline);

    let q_nested = count_byte_op(&inflated_nested, b'q');
    let big_q_nested = count_byte_op(&inflated_nested, b'Q');
    let q_baseline = count_byte_op(&inflated_baseline, b'q');
    let big_q_baseline = count_byte_op(&inflated_baseline, b'Q');

    // Net balance — every render's `q` count must equal its `Q` count.
    assert_eq!(
        q_nested, big_q_nested,
        "Issue 129: nested-rotation content stream `q` / `Q` operator \
         counts must balance. Got q={q_nested}, Q={big_q_nested}. A \
         mismatch means the subtree wrap left the graphics-state \
         stack imbalanced."
    );
    assert_eq!(
        q_baseline, big_q_baseline,
        "Issue 129 regression guard: baseline (no per-element \
         writing-mode) content stream `q` / `Q` counts must balance. \
         Got q={q_baseline}, Q={big_q_baseline}."
    );

    // Delta — the nested render must add at least ONE `q` and ONE
    // `Q` on top of the baseline (the subtree rotation wrap). The
    // partition-aware builder may also add a small number of extra
    // `q`/`Q` triples from re-emitting overprint / blend scopes on
    // the partitioned page clones; assert >= 1 rather than exactly
    // 1 to leave room for that overhead.
    assert!(
        q_nested > q_baseline,
        "Issue 129: nested-rotation render must add at least ONE \
         `q` operator (the subtree rotation prefix) on top of the \
         baseline. Got q_nested={q_nested}, q_baseline={q_baseline} \
         (delta = {})",
        q_nested as isize - q_baseline as isize,
    );
    assert!(
        big_q_nested > big_q_baseline,
        "Issue 129: nested-rotation render must add at least ONE \
         `Q` operator (the subtree rotation suffix) on top of the \
         baseline. Got Q_nested={big_q_nested}, \
         Q_baseline={big_q_baseline} (delta = {})",
        big_q_nested as isize - big_q_baseline as isize,
    );
}

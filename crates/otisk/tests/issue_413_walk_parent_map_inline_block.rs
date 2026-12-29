//! Issue 413 — `walk_parent_map` omits `Box::InlineBlock`:
//! writing-mode subtree bbox/dedup misses inline-block descendants.
//!
//! The child→parent map built by `pipeline::walk_parent_map` drives
//! two consumers of the Issue 129 per-element writing-mode rotation
//! pass:
//!
//! * the **shallowest-ancestor-wins candidate filter** — a
//!   writing-mode candidate whose ancestor chain contains another
//!   candidate is dropped so nested declarations don't double-rotate;
//! * the **descendant-bbox union** — every laid-out descendant of a
//!   subtree root is unioned into the root's bbox so the rotation
//!   envelope covers all painted fragments.
//!
//! Before the fix the walker's match listed only four child-bearing
//! variants (`Block | Inline | Flex | Table`); `Box::InlineBlock`
//! fell to `_ => Vec::new()` and the walker treated it as a leaf.
//! Descendants of ANY inline-block were therefore absent from the
//! map: ancestry through an inline-block was invisible to the
//! candidate filter (double rotation) and inline-block descendants
//! never joined the bbox union.
//!
//! ## What is (and isn't) observable end-to-end today
//!
//! The pre-fix bug is **latent** in the emitted PDF bytes: the
//! one-shot block layout (`layout_with_table_sizes` → taffy bridge)
//! treats inline-blocks as atomic inline content and produces NO
//! `layout_tree.boxes` rect for anything inside an inline-block's
//! formatting context. A candidate that survives the broken filter
//! is therefore dropped one step later at the bbox lookup
//! (`layout_tree.boxes.get(&bid)` → `None` → `continue`), masking
//! the double rotation. The load-bearing pre-fix-failing pins are
//! the `walk_parent_map` unit tests in `src/pipeline_tests.rs`
//! (`issue_413_parent_map_*`); the tests below pin the END-TO-END
//! contract so that when inline-block interiors gain one-shot layout
//! rects (future layout work), the masked double rotation cannot
//! silently surface.
//!
//! ## Test surface
//!
//! 1. `issue_413_nested_vertical_through_inline_block_single_rotation`
//!    — a `vertical-rl` div containing an inline-block containing
//!    another `vertical-rl` div emits exactly ONE rotation envelope
//!    (post-fix the inner candidate is filtered via ancestry through
//!    the inline-block; this pin holds even once the bbox-lookup
//!    masking goes away).
//! 2. `issue_413_vertical_rl_inside_inline_block_renders_gracefully`
//!    — a `vertical-rl` element nested inside an inline-block in a
//!    horizontal body renders successfully with a balanced `q`/`Q`
//!    stack. Documented limitation: no rotation envelope is emitted
//!    because the subtree root has no one-shot layout rect (see
//!    above) — the test pins the graceful skip.
//! 3. `issue_413_sibling_writing_modes_unaffected_by_inline_block` —
//!    flat regression pin: the existing direct-nesting behaviour
//!    (vertical table inside a horizontal body, no inline-block on
//!    the path) is unchanged — exactly one rotation envelope.

use otisk::Engine;

/// Default engine render against the supplied HTML+CSS. Mirrors the
/// Issue 129 test helper.
fn render(html: &str, css: &str) -> Vec<u8> {
    let engine = Engine::builder()
        .build()
        .expect("default engine builder must succeed");
    engine
        .render(html, css)
        .expect("Issue 413 render must succeed")
        .bytes
}

/// Decompress every per-page **content** stream in `pdf` and return
/// the concatenated bytes. Same filter rule as Issue 128/129's
/// helpers — only `/FlateDecode` streams whose dict has neither
/// `/Subtype` nor `/Length1` nor `/Type` are page-content streams.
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

/// Count non-overlapping occurrences of `needle` in `haystack`.
fn count_occurrences(haystack: &str, needle: &str) -> usize {
    haystack.matches(needle).count()
}

/// Count occurrences of `op` that appear as a stand-alone PDF token.
/// Mirrors the Issue 128/129 helper.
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

/// The double-rotation pin. An outer `vertical-rl` div contains an
/// inline-block which in turn contains another `vertical-rl` div.
/// Both divs differ from the document's `horizontal-tb` mode, so
/// both are writing-mode candidates; the shallowest-ancestor-wins
/// filter must drop the inner one because its ancestor chain — which
/// passes THROUGH the inline-block — contains the outer candidate.
///
/// Before the Issue 413 fix the parent map stopped at the
/// inline-block: the inner div had no recorded ancestry and survived
/// the filter. Today the double rotation is MASKED one step later
/// (the inner div has no one-shot layout rect, so its envelope is
/// skipped at the bbox lookup) — this pin guards the contract so the
/// double rotation cannot surface once inline-block interiors gain
/// layout rects. Exactly one `0 -1 1 0 ` CTM must be present.
#[test]
fn issue_413_nested_vertical_through_inline_block_single_rotation() {
    let html = "<!DOCTYPE html><html><body>\
<p>Horizontal intro paragraph.</p>\
<div class=\"outer\">\
Outer vertical text \
<span class=\"ib\">\
<div class=\"inner\">Inner vertical text</div>\
</span>\
 outer tail.\
</div>\
<p>Horizontal closing paragraph.</p>\
</body></html>";
    let css = "\
body { font-size: 12pt; padding: 16pt; }\
.outer { writing-mode: vertical-rl; }\
.ib { display: inline-block; width: 120pt; }\
.inner { writing-mode: vertical-rl; }\
";
    let pdf = render(html, css);
    let inflated = extract_inflated_content_streams(&pdf);
    let inflated_str = String::from_utf8_lossy(&inflated);

    let rotations = count_occurrences(&inflated_str, "0 -1 1 0 ");
    assert_eq!(
        rotations, 1,
        "Issue 413: a vertical-rl candidate nested inside an \
         inline-block UNDER another vertical-rl candidate must be \
         filtered by the shallowest-ancestor-wins rule (ancestry is \
         visible THROUGH the inline-block), leaving exactly ONE \
         vertical-rl rotation CTM `0 -1 1 0 ...`. Got {rotations} — \
         2 means the inner candidate double-rotated."
    );
    // The single envelope must be closed and the q/Q stack balanced.
    let q = count_byte_op(&inflated, b'q');
    let big_q = count_byte_op(&inflated, b'Q');
    assert_eq!(
        q, big_q,
        "Issue 413: content-stream q/Q operator counts must balance; \
         got q={q}, Q={big_q}"
    );
}

/// A `writing-mode: vertical-rl` element nested INSIDE an
/// inline-block (horizontal body) — pins the **documented
/// limitation**: the candidate's box lives in the inline-block's own
/// formatting context, which the one-shot block layout does not
/// enter, so `layout_tree.boxes` has no rect for it and the rotation
/// envelope is skipped gracefully (no envelope, no unbalanced
/// graphics stack, render succeeds). When a future layout issue
/// teaches the one-shot pass to descend into inline-block interiors,
/// this assertion flips to `rotations == 1` — the Issue 413 parent
/// map is already correct for that day (see the unit pins in
/// `src/pipeline_tests.rs`).
#[test]
fn issue_413_vertical_rl_inside_inline_block_renders_gracefully() {
    let html = "<!DOCTYPE html><html><body>\
<p>Paragraph before the inline-block.</p>\
<div>\
<span class=\"ib\">\
<div class=\"v\">Vertical text inside an inline-block atom</div>\
</span>\
</div>\
<p>Paragraph after the inline-block.</p>\
</body></html>";
    let css = "\
body { font-size: 12pt; padding: 16pt; }\
.ib { display: inline-block; width: 140pt; }\
.v { writing-mode: vertical-rl; }\
";
    let pdf = render(html, css);
    let inflated = extract_inflated_content_streams(&pdf);
    let inflated_str = String::from_utf8_lossy(&inflated);

    let rotations = count_occurrences(&inflated_str, "0 -1 1 0 ");
    assert_eq!(
        rotations, 0,
        "Issue 413 documented limitation: a vertical-rl element inside \
         an inline-block has NO one-shot layout rect (the taffy bridge \
         does not enter inline-block formatting contexts), so the \
         subtree rotation is skipped — no `0 -1 1 0 ` CTM expected. \
         Got {rotations}. If this starts emitting an envelope, the \
         one-shot layout learned to descend into inline-blocks: flip \
         this pin to `rotations == 1` and verify the bbox."
    );
    // The graceful skip must not destabilise the graphics stack, and
    // the inline-block's text must still paint (a `BT` block exists).
    let q = count_byte_op(&inflated, b'q');
    let big_q = count_byte_op(&inflated, b'Q');
    assert_eq!(
        q, big_q,
        "Issue 413: content-stream q/Q operator counts must balance; \
         got q={q}, Q={big_q}"
    );
    assert!(
        inflated_str.contains("BT\n"),
        "Issue 413: the fixture's text must still paint at least one \
         BT text block"
    );
}

/// Flat regression pin — the pre-existing direct-nesting path
/// (Issue 129's vertical table inside a horizontal body, no
/// inline-block anywhere on the ancestor path) is unchanged by the
/// Issue 413 fix: exactly one rotation envelope, balanced stack.
/// The four previously-matched variants (`Block`, `Inline`, `Flex`,
/// `Table`) all sit on this fixture's box paths.
#[test]
fn issue_413_sibling_writing_modes_unaffected_by_inline_block() {
    let html = "<!DOCTYPE html><html><body>\
<p>Surrounding paragraph above the rotated table.</p>\
<table>\
<tr><td>R1C1</td><td>R1C2</td></tr>\
<tr><td>R2C1</td><td>R2C2</td></tr>\
</table>\
<p>Surrounding paragraph below the rotated table.</p>\
</body></html>";
    let css = "\
body { font-size: 14pt; padding: 16pt; }\
p { padding: 8pt; }\
table { writing-mode: vertical-rl; border: 1pt solid black; }\
td { padding: 6pt; border: 0.5pt solid black; }\
";
    let pdf = render(html, css);
    let inflated = extract_inflated_content_streams(&pdf);
    let inflated_str = String::from_utf8_lossy(&inflated);

    let rotations = count_occurrences(&inflated_str, "0 -1 1 0 ");
    assert_eq!(
        rotations, 1,
        "Issue 413 regression pin: the direct-nesting vertical table \
         fixture must still emit exactly ONE rotation envelope; got \
         {rotations}."
    );
    let q = count_byte_op(&inflated, b'q');
    let big_q = count_byte_op(&inflated, b'Q');
    assert_eq!(
        q, big_q,
        "Issue 413 regression pin: q/Q operator counts must balance; \
         got q={q}, Q={big_q}"
    );
}

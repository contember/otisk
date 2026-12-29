//! Page counting for the `OTISK_MAX_PAGES` ceiling.
//!
//! Lifted out of `limits.rs` when Issue 487 removed per-tenant metering. The
//! ceiling itself stays: it bounds what **one document** can do to the process,
//! which is engine self-protection rather than a budget anyone is billed for,
//! and it is the only reason this scan ever existed.

// ---------------------------------------------------------------------------
// PDF page counting (the `max_pages` ceiling)
// ---------------------------------------------------------------------------

/// Page count of a PDF this server produced, read off the page tree's
/// `/Type /Pages … /Count N`.
///
/// Only ever applied to **our own** emitter's output, which writes plain,
/// uncompressed object dictionaries (no cross-reference or object streams), so
/// the node is always literally present in the bytes. That is why a 30-line scan
/// is preferred to pulling a PDF parser into the server's runtime dependency
/// graph for one integer.
///
/// Returns `None` when no page tree can be found, and the caller then **does not
/// enforce** the ceiling: it must never turn an unreadable-but-successful render
/// into a refusal. The engine-side `max_pages` limit (set to
/// `ceiling + 1` in [`prepare_render`](crate::routes::render::prepare_render))
/// still bounds the work in that case.
#[must_use]
pub fn pdf_page_count(bytes: &[u8]) -> Option<u32> {
    const TYPE: &[u8] = b"/Type";
    const PAGES: &[u8] = b"/Pages";
    const COUNT: &[u8] = b"/Count";
    let mut best: Option<u32> = None;
    let mut i = 0usize;
    while let Some(rel) = find(&bytes[i..], TYPE) {
        let after_type = i + rel + TYPE.len();
        i = after_type;
        let j = skip_ws(bytes, after_type);
        if !bytes[j..].starts_with(PAGES) {
            continue;
        }
        // A `/Pages` node. Its `/Count` is inside the same dictionary — but so
        // is `/Kids`, which holds one indirect reference per page (~9 bytes
        // each) and is emitted BEFORE `/Count`. The dictionary therefore grows
        // with the document, and the fixed 512-byte window this used to scan
        // stopped reaching `/Count` at roughly 60 pages: `pdf_page_count`
        // returned `None` and the caller — by design — treats that as "cannot
        // check" and lets the render through. The page ceiling was thus
        // silently inert for exactly the long documents it exists to catch
        // (Issue 462; measured: a 70-page ceiling passed a 71-page render).
        //
        // Scan to the dictionary's own closing `>>` instead, so the bound
        // tracks the content rather than a guess, and keep a hard cap so a
        // truncated or malformed file still cannot walk the whole buffer.
        let end = dict_end(bytes, j, MAX_PAGES_DICT_SCAN);
        if let Some(c) = find(&bytes[j..end], COUNT) {
            // An unparseable `/Count` skips this node rather than abandoning
            // the whole scan — a `?` here would throw away a good count already
            // found and silently disable the ceiling.
            if let Some(n) = parse_uint(bytes, skip_ws(bytes, j + c + COUNT.len())) {
                best = Some(best.map_or(n, |b: u32| b.max(n)));
            }
        }
    }
    best
}

/// Hard cap on how far [`dict_end`] will scan for a `/Pages` dictionary's
/// closing `>>`. 1 MiB is ~100 000 `/Kids` references — far past any document
/// the engine's own `max_pages` will admit — while still bounding the work a
/// malformed (unterminated) dictionary can cause.
const MAX_PAGES_DICT_SCAN: usize = 1024 * 1024;

/// Index of the `>>` closing the dictionary whose interior starts at `from`,
/// or the cap/end of input if it is not found within `cap` bytes.
///
/// `from` points *inside* an already-open dictionary, so depth starts at zero
/// and the first unmatched `>>` is ours; nested `<<` … `>>` (a `/Resources`
/// sub-dictionary, say) are stepped over rather than mistaken for the end.
fn dict_end(bytes: &[u8], from: usize, cap: usize) -> usize {
    let hard = from.saturating_add(cap).min(bytes.len());
    let mut depth = 0usize;
    let mut i = from;
    while i + 1 < hard {
        match &bytes[i..i + 2] {
            b"<<" => {
                depth += 1;
                i += 2;
            }
            b">>" => {
                if depth == 0 {
                    return i;
                }
                depth -= 1;
                i += 2;
            }
            _ => i += 1,
        }
    }
    hard
}

/// First index of `needle` in `hay`.
fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Index of the first non-PDF-whitespace byte at or after `from`.
fn skip_ws(bytes: &[u8], from: usize) -> usize {
    let mut i = from;
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n' | b'\x0c' | b'\0') {
        i += 1;
    }
    i
}

/// Parse the decimal integer starting at `from`.
fn parse_uint(bytes: &[u8], from: usize) -> Option<u32> {
    let mut i = from;
    let mut n: u32 = 0;
    let mut any = false;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        n = n.checked_mul(10)?.checked_add(u32::from(bytes[i] - b'0'))?;
        any = true;
        i += 1;
    }
    any.then_some(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_count_reads_the_page_tree() {
        let pdf = b"%PDF-1.6\n2 0 obj\n<<\n  /Type /Pages\n  /Kids [3 0 R 5 0 R]\n  \
                    /Count 2\n  /MediaBox [0 0 595 841]\n>>\nendobj\n3 0 obj\n<<\n  \
                    /Type /Page\n  /Parent 2 0 R\n>>\nendobj\n";
        assert_eq!(pdf_page_count(pdf), Some(2));
    }

    #[test]
    fn page_count_is_none_when_there_is_no_page_tree() {
        // A quota must never turn an unreadable-but-successful render into a
        // refusal, so "I could not tell" is `None` and the caller skips the
        // check rather than guessing.
        assert_eq!(pdf_page_count(b"not a pdf at all"), None);
        assert_eq!(
            pdf_page_count(b"/Type /Page\n"),
            None,
            "a leaf is not a tree"
        );
        assert_eq!(pdf_page_count(b"/Type /Pages\n"), None, "no /Count");
    }

    #[test]
    fn page_count_takes_the_largest_pages_node() {
        // A nested page tree has several /Pages nodes; the root carries the
        // total, and the root's count is the largest.
        let pdf = b"/Type /Pages /Kids [1 0 R] /Count 3 ... /Type /Pages /Kids [] /Count 7 ...";
        assert_eq!(pdf_page_count(pdf), Some(7));
    }

    /// Build a `/Pages` root the way the emitter does: `/Kids` (one reference
    /// per page) BEFORE `/Count`, so the dictionary — and the distance to
    /// `/Count` — grows with the page count.
    fn pages_root(n: u32) -> Vec<u8> {
        let kids: String = (0..n).map(|i| format!("{} 0 R ", i * 2 + 3)).collect();
        format!(
            "%PDF-1.7\n2 0 obj\n<<\n  /Type /Pages\n  /Kids [{}]\n  /Count {n}\n  \
             /MediaBox [0 0 595 841]\n>>\nendobj\n",
            kids.trim_end()
        )
        .into_bytes()
    }

    #[test]
    fn page_count_survives_a_kids_array_longer_than_the_old_512_byte_window() {
        // REGRESSION (Issue 462). `/Count` used to be searched for in a fixed
        // 512-byte window from `/Type /Pages`. `/Kids` holds ~9 bytes per page
        // and is emitted first, so past ~60 pages `/Count` fell outside the
        // window, this returned `None`, and the caller — correctly treating
        // `None` as "cannot check" — let the render through. The page ceiling
        // was therefore inert for exactly the long documents it guards against.
        //
        // 61 is just past where the old window failed; the rest are the sizes a
        // book-length job actually reaches.
        for n in [61u32, 101, 300, 1000] {
            let pdf = pages_root(n);
            assert!(
                pdf.len() > 512,
                "the {n}-page fixture must exceed the old window to be a regression test"
            );
            assert_eq!(
                pdf_page_count(&pdf),
                Some(n),
                "a {n}-page tree must report {n} pages, not None"
            );
        }
    }

    #[test]
    fn page_count_steps_over_a_nested_dictionary_before_count() {
        // `dict_end` tracks `<<`/`>>` depth rather than stopping at the first
        // `>>`, so an inherited `/Resources` sub-dictionary sitting before
        // `/Count` does not truncate the search and lose the count.
        let pdf = b"/Type /Pages\n  /Kids [3 0 R]\n  /Resources << /Font << /F1 9 0 R >> >>\n  \
                    /Count 4\n>>\n";
        assert_eq!(pdf_page_count(pdf), Some(4));
    }

    #[test]
    fn page_count_is_none_for_an_unterminated_dictionary() {
        // A malformed document must not make the scan walk the whole buffer
        // looking for a `>>` that never comes — and with no `/Count` present it
        // still answers "cannot check" rather than inventing a number.
        let mut pdf = b"/Type /Pages\n  /Kids [".to_vec();
        pdf.extend(std::iter::repeat_n(b'x', 4096));
        assert_eq!(pdf_page_count(&pdf), None);
    }
}

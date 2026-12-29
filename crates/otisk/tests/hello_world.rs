//! Issue 24 — Phase 1 deliverable, end-to-end through the public API.
//!
//! SPECIFICATION.md §7 Fáze 1: "render `<h1>Hello</h1><p>World</p>` na
//! A4 stránku jako PDF s vlastním fontem". This integration test is
//! that deliverable, automated. It distinguishes itself from
//! `crates/otisk/src/pipeline_tests.rs` (Issue 22's in-crate smoke
//! suite) along three axes:
//!
//! 1. It lives in the `tests/` directory, so cargo compiles it as a
//!    **separate integration binary** that links against `engine` only
//!    through its public API — no `pub(crate)` access. If a refactor
//!    silently makes `Engine::render` impossible to call without
//!    crate-private state, this test breaks first.
//! 2. The HTML and CSS are real files in `tests/fixtures/`, not inline
//!    string literals. The same two files could be opened in a browser
//!    or fed to `otisk render` by hand — the test reproduces what a
//!    designer would type at the shell.
//! 3. The assertions are written for **stability over time**, not for
//!    coverage. This is the test that proves Phase 1 ships its
//!    deliverable, so it intentionally avoids overspecifying byte
//!    offsets, glyph IDs, or anything else that would flip on every
//!    subsetter / pdf-writer version bump.
//!
//! ## Text extraction via `pdf-extract`
//!
//! Issue 31 plumbed real codepoints through the ToUnicode CMap, so
//! `pdf-extract::extract_text_from_mem(&bytes)` against the deliverable
//! now recovers `"Hello\n\nWorld"` (modulo whitespace). We use that
//! crate as a dev-dep to round-trip the rendered PDF and confirm the
//! text is recoverable — both because that's the canonical
//! interoperability check (anything keying off ToUnicode behaves the
//! same way) and because it would have caught the GID-remap regression
//! of 2026-05-13 from a different angle than the byte-level check
//! below.
//!
//! The byte-level glyph-code checks stay in `renders_emit_post_subset_gids`
//! as a structural belt-and-braces.
//!
//! ## Pdfium golden-image snapshot (skipped)
//!
//! The Issue 24 brief mentions an optional `pdfium-render` rasterized
//! snapshot. Skipped here — Issue 25 owns the visual-regression infra
//! and will introduce it once for the whole corpus, not per-test.

use std::path::{Path, PathBuf};

#[path = "support/pdf_streams.rs"]
mod pdf_streams;

use otisk::Engine;

/// First 8 bytes of every PDF 1.7 the engine emits.
const PDF_HEADER: &[u8] = b"%PDF-1.7";
/// Last 5 bytes of every PDF the engine emits. `pdf_writer` does not
/// append a trailing newline after `%%EOF`, so the marker is exactly
/// the literal five characters.
const PDF_EOF: &[u8] = b"%%EOF";

/// Byte-size budget for the Phase 1 deliverable. The lower bound rules
/// out an "empty page with one embedded font and no glyph runs"
/// regression. The upper bound rules out embedding whole faces instead
/// of subsets: the deliverable embeds a Regular and a Bold subset of
/// Noto Sans, each with its GSUB/GPOS/GDEF tables, about 20 KB in all,
/// while the two full faces compress to about 330 KB and 205 KB. 100 KB
/// leaves room for the subsets to grow and still catches that.
const SIZE_BUDGET: std::ops::Range<usize> = 5_000..100_000;

/// Path to a fixture file under `tests/fixtures/`.
fn fixture(name: &str) -> PathBuf {
    let mut p = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    p.push("tests");
    p.push("fixtures");
    p.push(name);
    p
}

/// Build a default engine and render the deliverable fixtures. Panics
/// on I/O or render failure — the tests below expect a green path.
fn render_deliverable() -> Vec<u8> {
    let html = read(&fixture("hello.html"));
    let css = read(&fixture("hello.css"));
    let engine = Engine::builder().build().expect("default builder");
    let result = engine
        .render(&html, &css)
        .expect("Phase 1 deliverable must render successfully");
    result.bytes
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("failed to read fixture {}: {e}", path.display()))
}

/// Decode every two-byte glyph operand from `( ... ) Tj` showings in
/// `pdf`, which must have its streams inflated (see
/// `support/pdf_streams.rs`).
///
/// `pdf-writer` writes glyph IDs as a 2-byte literal string with
/// `\nnn` (octal) escapes for any byte not safely representable as a
/// printable PDF literal character. For the Phase 1 deliverable, the
/// high byte is always 0 (subset has ≤ 256 glyphs) and the low byte
/// is the subset GID, which lands as either `\nnn` (control byte) or a
/// raw printable ASCII byte.
///
/// The scanner skips any string operand that isn't exactly two decoded
/// bytes — text-positioning operators don't share this shape, so the
/// noise is naturally filtered.
fn decode_tj_gids(pdf: &[u8]) -> Vec<u16> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < pdf.len() {
        if pdf[i] != b'(' {
            i += 1;
            continue;
        }
        // Try to decode one PDF literal string starting at `(`.
        let mut j = i + 1;
        let mut decoded = Vec::with_capacity(2);
        let mut closed = false;
        while j < pdf.len() {
            match pdf[j] {
                b')' => {
                    closed = true;
                    j += 1;
                    break;
                }
                b'\\' if j + 1 < pdf.len() => {
                    // Octal escape: 1-3 digits in [0..=7].
                    let rest = &pdf[j + 1..];
                    if rest.iter().take(3).all(|b| (b'0'..=b'7').contains(b))
                        && rest.first().is_some_and(|b| (b'0'..=b'7').contains(b))
                    {
                        let n = rest
                            .iter()
                            .take(3)
                            .take_while(|b| (b'0'..=b'7').contains(b))
                            .count();
                        let mut v: u32 = 0;
                        for &b in rest.iter().take(n) {
                            v = v * 8 + u32::from(b - b'0');
                        }
                        decoded.push(v as u8);
                        j += 1 + n;
                    } else {
                        decoded.push(rest[0]);
                        j += 2;
                    }
                }
                b => {
                    decoded.push(b);
                    j += 1;
                }
            }
        }
        if closed && decoded.len() == 2 {
            // Only count this as a glyph showing if it's followed by
            // the ` Tj` operator — filters out incidental two-byte
            // literals (e.g. random bytes inside deflated FontFile2
            // streams that happen to start with `(`).
            if pdf[j..].starts_with(b" Tj") {
                out.push(u16::from(decoded[0]) << 8 | u16::from(decoded[1]));
            }
        }
        i = j;
    }
    out
}

fn distinct_glyph_codes(pdf: &[u8]) -> usize {
    decode_tj_gids_by_font(pdf)
        .into_iter()
        .collect::<std::collections::BTreeSet<_>>()
        .len()
}

/// Like [`decode_tj_gids`], but pairs each decoded glyph code with the
/// content stream's currently-selected font resource name (the most
/// recent `/Fnn ... Tf` selection). Distinct `(font, gid)` pairs are
/// the right unit for "how many distinct glyphs did the pipeline emit"
/// once a deliverable embeds more than one face: each subset renumbers
/// its glyphs from a low base, so the Bold "Hello" subset and the
/// Regular "World" subset share raw GID values and would collide if
/// counted font-blind (commit `c32975f` bundled the Bold face, which is
/// why the `<h1>` now resolves to a second subset).
fn decode_tj_gids_by_font(pdf: &[u8]) -> Vec<(Vec<u8>, u16)> {
    let mut out = Vec::new();
    let mut current_font: Vec<u8> = Vec::new();
    // The most recently seen `/name` token — committed as the active
    // font when the following ` Tf` operator appears.
    let mut pending_name: Vec<u8> = Vec::new();
    let mut i = 0;
    while i < pdf.len() {
        match pdf[i] {
            // Font resource name: `/F0`, `/F12`, etc. Capture the token
            // so a subsequent ` Tf` can commit it as the active font.
            b'/' => {
                let mut j = i + 1;
                while j < pdf.len()
                    && !pdf[j].is_ascii_whitespace()
                    && !matches!(pdf[j], b'/' | b'(' | b'[' | b'<')
                {
                    j += 1;
                }
                pending_name = pdf[i..j].to_vec();
                i = j;
            }
            // ` Tf` operator commits the pending name as the active font.
            b'T' if pdf[i..].starts_with(b"Tf") && !pending_name.is_empty() => {
                current_font = pending_name.clone();
                i += 2;
            }
            // `(XX) Tj` glyph showing — reuse the same two-byte literal
            // decode as `decode_tj_gids`, but tag with the active font.
            b'(' => {
                if let Some((gid, next)) = decode_two_byte_tj(pdf, i) {
                    out.push((current_font.clone(), gid));
                    i = next;
                } else {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    out
}

/// Decode a single `(XX) Tj` two-byte glyph showing starting at the
/// `(` byte at `start`. Returns `(gid, index_past_the_literal)` when the
/// literal is exactly two decoded bytes AND immediately followed by
/// ` Tj`; `None` otherwise. Shared by [`decode_tj_gids`] and
/// [`decode_tj_gids_by_font`] so the octal-escape handling stays in one
/// place.
fn decode_two_byte_tj(pdf: &[u8], start: usize) -> Option<(u16, usize)> {
    let mut j = start + 1;
    let mut decoded = Vec::with_capacity(2);
    let mut closed = false;
    while j < pdf.len() {
        match pdf[j] {
            b')' => {
                closed = true;
                j += 1;
                break;
            }
            b'\\' if j + 1 < pdf.len() => {
                let rest = &pdf[j + 1..];
                if rest.first().is_some_and(|b| (b'0'..=b'7').contains(b)) {
                    let n = rest
                        .iter()
                        .take(3)
                        .take_while(|b| (b'0'..=b'7').contains(b))
                        .count();
                    let mut v: u32 = 0;
                    for &b in rest.iter().take(n) {
                        v = v * 8 + u32::from(b - b'0');
                    }
                    decoded.push(v as u8);
                    j += 1 + n;
                } else {
                    decoded.push(rest[0]);
                    j += 2;
                }
            }
            b => {
                decoded.push(b);
                j += 1;
            }
        }
    }
    if closed && decoded.len() == 2 && pdf[j..].starts_with(b" Tj") {
        Some((u16::from(decoded[0]) << 8 | u16::from(decoded[1]), j))
    } else {
        None
    }
}

/// Number of `BT` (Begin Text) operator occurrences in the PDF. The
/// Phase 1 deliverable has two text objects (one per block — `h1` and
/// `p`); future emitter changes may merge runs differently, so the test
/// asserts `>= 1` rather than `== 2`.
fn count_bt_operators(pdf: &[u8]) -> usize {
    pdf.windows(2).filter(|w| *w == b"BT").count()
}

/// Maximum decoded glyph ID in the PDF's `Tj` showings. `None` when no
/// glyph operator is found.
///
/// Used by `renders_emit_post_subset_gids` to catch the regression where
/// the content stream emits **pre-subset** GIDs (which can be anywhere in
/// the original font's GID range, e.g. 72 for 'H') while the embedded
/// font only carries the **post-subset** GIDs (0..N for some small N).
/// Pre-fix output: max GID was 82 for the deliverable. Post-fix:
/// max GID is well under 32 for any realistic single-line input.
fn max_glyph_id(pdf: &[u8]) -> Option<u16> {
    decode_tj_gids(pdf).into_iter().max()
}

#[test]
fn renders_hello_world_phase1_deliverable() {
    let bytes = pdf_streams::inflate_streams(&render_deliverable());

    assert!(!bytes.is_empty(), "deliverable PDF must not be empty");
    assert!(
        bytes.starts_with(PDF_HEADER),
        "deliverable PDF must start with the 1.7 header; got {:?}",
        &bytes[..PDF_HEADER.len().min(bytes.len())],
    );
    assert!(
        bytes.ends_with(PDF_EOF),
        "deliverable PDF must end with %%EOF; tail = {:?}",
        &bytes[bytes.len().saturating_sub(8)..],
    );

    // At least one `BT ... ET` block — proves the inline pipeline
    // produced glyph runs and the emitter wrote them into the content
    // stream.
    assert!(
        count_bt_operators(&bytes) >= 1,
        "deliverable PDF must contain at least one BT (Begin Text) operator",
    );

    // The embedded face's BaseFont entry — Issue 347 names subsets
    // `TAG+RealPSName` (PDF 1.7 §9.6.4), so the bundled default face
    // surfaces as `XXXXXX+NotoSans-Regular`.
    assert!(
        bytes
            .windows(b"+NotoSans-Regular".len())
            .any(|w| w == b"+NotoSans-Regular"),
        "deliverable PDF must embed at least one subsetted font under \
         its real PostScript name",
    );
}

#[test]
fn renders_hello_world_text_extractable() {
    // Structural assertions on the raw content stream — proves the
    // cascade/shaping/emit pipeline carried text through.
    let bytes = pdf_streams::inflate_streams(&render_deliverable());
    let distinct = distinct_glyph_codes(&bytes);
    assert!(
        distinct >= 6,
        "deliverable PDF must encode at least 6 distinct glyphs for \
         the 7 unique characters in 'Hello' + 'World'; found {distinct}",
    );

    // The CSS cascade should also surface in the content stream. The
    // h1's `color: #cc0000` divides to `0.8 0 0` in PDF unit-RGB
    // space; that triple, followed by the `rg` non-stroking operator,
    // is the smoking gun for "stylesheet reached the emitter".
    assert!(
        bytes
            .windows(b"0.8 0 0 rg".len())
            .any(|w| w == b"0.8 0 0 rg"),
        "deliverable PDF must contain the h1's `#cc0000` colour as `0.8 0 0 rg`",
    );

    // Both font sizes (24pt for h1, 12pt for p) should appear as `Tf`
    // font selectors. Since the Bold face was bundled (commit
    // `c32975f`), the `<h1>` resolves to the Bold subset and the `<p>`
    // to the Regular subset — so the two selectors reference DIFFERENT
    // font resources. We don't pin the resource numbers (`/F0`, `/F1`)
    // because subset ordering is an emit-time detail; instead we assert
    // each size appears with *some* `/Fnn` resource and that the two
    // resources differ (the bold/regular split is the load-bearing
    // behaviour).
    let tf_selectors = font_size_selectors(&bytes);
    let h1_font = tf_selectors
        .iter()
        .find(|(_, size)| *size == 24)
        .map(|(font, _)| font.clone());
    let p_font = tf_selectors
        .iter()
        .find(|(_, size)| *size == 12)
        .map(|(font, _)| font.clone());
    assert!(
        h1_font.is_some(),
        "deliverable PDF must select a 24pt face for the h1; got {tf_selectors:?}",
    );
    assert!(
        p_font.is_some(),
        "deliverable PDF must select a 12pt face for the p; got {tf_selectors:?}",
    );
    assert_ne!(
        h1_font, p_font,
        "the bold h1 and the regular p must reference different font \
         resources now that the Bold face is bundled (commit c32975f); \
         got {tf_selectors:?}",
    );
}

/// All `/Fnn <size> Tf` font selectors in the content stream, as
/// `(resource_name, size)` pairs. The deliverable's content stream is
/// uncompressed (Issue 24), so a raw byte scan finds them.
fn font_size_selectors(pdf: &[u8]) -> Vec<(Vec<u8>, u32)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 2 < pdf.len() {
        if pdf[i] == b'/' && pdf[i + 1] == b'F' && pdf[i + 2].is_ascii_digit() {
            // Resource name `/Fnn`.
            let name_start = i;
            let mut j = i + 2;
            while j < pdf.len() && pdf[j].is_ascii_digit() {
                j += 1;
            }
            let name = pdf[name_start..j].to_vec();
            // ` <size> Tf` — one space, integer size, space, `Tf`.
            if pdf.get(j) == Some(&b' ') {
                let size_start = j + 1;
                let mut k = size_start;
                while k < pdf.len() && pdf[k].is_ascii_digit() {
                    k += 1;
                }
                if k > size_start && pdf[k..].starts_with(b" Tf") {
                    if let Ok(size) = std::str::from_utf8(&pdf[size_start..k])
                        .unwrap_or("")
                        .parse::<u32>()
                    {
                        out.push((name, size));
                    }
                    i = k + 3;
                    continue;
                }
            }
            i = j;
        } else {
            i += 1;
        }
    }
    out
}

#[test]
fn renders_hello_world_text_round_trips_through_pdf_extract() {
    // Round-trip via `pdf-extract`: anything keying off the ToUnicode
    // CMap (pdftotext, search indexers, accessibility tools) goes
    // through the same path. Before Issue 31 the cmap was filled with
    // U+FFFD placeholders and this assertion would have returned empty
    // / whitespace text — see the module-level docstring.
    let bytes = render_deliverable();
    let text = pdf_extract::extract_text_from_mem(&bytes)
        .expect("pdf-extract must read a structurally valid deliverable PDF");
    let normalised: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    assert_eq!(
        normalised, "HelloWorld",
        "deliverable PDF must round-trip the deliverable's text through \
         `pdf-extract` — see `pdf::emit::build_to_unicode_cmap`. Got: {text:?}",
    );
}

#[test]
fn renders_emit_post_subset_gids() {
    // Regression: the content stream must emit GIDs that exist in the
    // embedded subset font. The subsetter compacts the retained glyphs
    // to a dense range starting at 0 (`.notdef`); for `"Hello" + "World"`
    // that's at most ~8 distinct GIDs, so every byte we emit should be
    // well under 32. An earlier version of the emitter wrote *pre-subset*
    // GIDs (e.g. 72 for `'H'`, 79 for `'O'`) into the content stream
    // while the embedded font only had GIDs 0..7 — every glyph in every
    // PDF reader rendered as `.notdef` (a tofu box) instead of a letter,
    // and no in-crate test noticed. The bug was found by visually opening
    // a rendered PDF; this assertion is the byte-level guard against it
    // sneaking back.
    let bytes = pdf_streams::inflate_streams(&render_deliverable());
    let max = max_glyph_id(&bytes).expect("PDF must contain at least one glyph showing");
    assert!(
        max < 32,
        "emitted GID {max} is larger than the deliverable's subset \
         size — content stream is probably referencing pre-subset GIDs \
         again. See `pdf::content::build_content_stream` and the \
         remappers it threads through the emitter.",
    );
}

#[test]
fn renders_deterministically() {
    // SPECIFICATION.md §4.4: same input → byte-identical PDF, every
    // time. This is the integration-test analog of the in-crate
    // determinism test (`pipeline_tests::output_is_deterministic_across_runs`);
    // it guards the same property at the public-API boundary.
    let a = render_deliverable();
    let b = render_deliverable();
    assert_eq!(
        a.len(),
        b.len(),
        "two renders disagree on length: {} vs {}",
        a.len(),
        b.len(),
    );
    assert!(
        a == b,
        "two renders of the same fixture must produce byte-identical PDFs",
    );
}

#[test]
fn phase1_deliverable_byte_size_within_budget() {
    // Insurance against future regressions on either side: a sudden
    // halving (likely a content-stream-empty bug — the page would
    // render blank) and the previously-fixed full-font embed (~580 KB
    // for a tiny input — the Issue 22 follow-up commit 420b254 plumbed
    // the used-glyph set through the subsetter to fix it). The current
    // observed size for the deliverable fixtures is ~20 KB.
    let bytes = render_deliverable();
    let len = bytes.len();
    assert!(
        SIZE_BUDGET.contains(&len),
        "deliverable PDF size {len} bytes is outside the budget range {:?}; \
         see hello_world.rs for the rationale",
        SIZE_BUDGET,
    );
}

/// Issue 58 — extract the FontFile2 stream from the rendered PDF and
/// confirm GSUB + GPOS + GDEF tables survived the subset post-pass.
/// This is the spec's "Acceptance for preserving" criterion at the
/// public-API boundary (not the lib level): the actually-emitted PDF
/// bytes carry the layout tables, not just the in-memory
/// [`crate::pdf::subset::SubsetResult`].
#[test]
fn issue_58_rendered_pdf_font_file2_preserves_layout_tables() {
    let bytes = render_deliverable();

    // 1. Find the FontFile2 stream object. The emitter writes the
    //    FontFile2 with `/Length1 <orig_len>` and `/Filter /FlateDecode`
    //    — search for that pair and grab the enclosed stream payload.
    let font_payload =
        extract_font_file_2_stream(&bytes).expect("deliverable must contain a FontFile2 stream");

    // 2. Inflate the zlib stream into raw TTF bytes.
    let ttf = miniz_oxide::inflate::decompress_to_vec_zlib(&font_payload)
        .expect("FontFile2 payload is a zlib stream");

    // 3. ttf-parser must accept the recovered bytes AND report the
    //    layout tables as present.
    let face = ttf_parser::Face::parse(&ttf, 0)
        .expect("recovered FontFile2 bytes must parse as a TrueType face");
    let tables = face.tables();
    assert!(
        tables.gsub.is_some(),
        "GSUB must survive subsetting into the rendered PDF",
    );
    assert!(
        tables.gpos.is_some(),
        "GPOS must survive subsetting into the rendered PDF",
    );
    assert!(
        tables.gdef.is_some(),
        "GDEF must survive subsetting into the rendered PDF",
    );
}

/// Every stream is compressed, not only wrapped in zlib framing: each
/// FlateDecode payload of 1 KiB or more (the font programs, the ICC
/// profile) takes fewer bytes in the file than it inflates to. A zlib
/// stream of stored blocks is always a few bytes longer than its content.
#[test]
fn flate_streams_are_compressed() {
    let pdf = render_deliverable();
    let large: Vec<_> = pdf_streams::zlib_streams(&pdf)
        .into_iter()
        .filter(|(_, inflated)| inflated.len() >= 1024)
        .collect();
    assert!(
        large.len() >= 3,
        "the deliverable carries two font programs and an ICC profile; found {} large streams",
        large.len(),
    );
    for (payload, inflated) in large {
        assert!(
            payload.len() < inflated.len(),
            "a {}-byte stream is stored in {} bytes: it is not compressed",
            inflated.len(),
            payload.len(),
        );
    }
}

/// Scan `pdf` for the first `/Length1` marker — the canonical
/// identifier the emitter writes onto a FontFile2 stream object — then
/// walk back to the enclosing `stream\n` ... `\nendstream` pair and
/// return the raw zlib payload between them.
fn extract_font_file_2_stream(pdf: &[u8]) -> Option<Vec<u8>> {
    // Find `/Length1` (any whitespace after it).
    let marker = b"/Length1";
    let mut search_from = 0;
    while let Some(pos) = pdf[search_from..]
        .windows(marker.len())
        .position(|w| w == marker)
    {
        let abs = search_from + pos;
        // From `/Length1` move forward to the next `stream\n`.
        let after = &pdf[abs..];
        if let Some(s_rel) = after.windows(7).position(|w| w == b"stream\n") {
            let payload_start = abs + s_rel + 7;
            if let Some(e_rel) = pdf[payload_start..]
                .windows(10)
                .position(|w| w == b"\nendstream")
            {
                let payload_end = payload_start + e_rel;
                return Some(pdf[payload_start..payload_end].to_vec());
            }
        }
        search_from = abs + marker.len();
    }
    None
}

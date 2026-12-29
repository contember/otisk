//! GH #29 — font *container* sniffing, and WOFF1 → sfnt reconstruction.
//!
//! Every font the engine can actually use is an **sfnt**: a table
//! directory followed by tables, tagged `0x00010000` (TrueType), `true`
//! (legacy Apple TrueType), `OTTO` (CFF outlines) or `ttcf` (a
//! collection of the above). `ttf_parser` — and therefore the shaper,
//! the subsetter and the raster backend — reads sfnt and nothing else.
//!
//! Web projects rarely have one. What a font service delivers, and what
//! `@font-face` wants, is WOFF or WOFF2: sfnt inside a compressing
//! container. Handing those bytes to
//! `EngineBuilder::with_font` / `OtiskEngine.registerFont` used to store
//! them unparsed, and the failure only showed up as the *bundled* face
//! in the output — a render that is quietly in the wrong typeface, past
//! the proof and onto the press.
//!
//! This module is the fix's foundation. It answers two questions:
//!
//! 1. **What is this?** [`sniff`] reads the 4-byte container tag. It
//!    costs nothing and it is what lets every other layer say
//!    *this is a WOFF2 and its container is malformed* rather than
//!    *malformed font*.
//! 2. **Can it become sfnt?** [`to_sfnt`] passes an sfnt through
//!    untouched (byte-identical — the pre-GH-29 path for every font the
//!    engine already accepted), reconstructs an sfnt from a WOFF1, and
//!    — since GH #62 — reconstructs one from a WOFF2 too.
//!
//! ## Why WOFF1 is decompressed here, and where WOFF2 lives
//!
//! WOFF1 (W3C WOFF 1.0) is a thin wrapper: a 44-byte header, a table
//! directory, and each table stored either verbatim or as its own zlib
//! stream. Reconstructing the sfnt is a directory rewrite plus
//! per-table inflate — the ~150 lines below — and the inflate comes
//! from `miniz_oxide`, which the engine **already** links for PNG
//! decode (`otisk-image`) and PDF stream rewriting (`otisk-pdf`).
//! Measured on the `@otisk/preview` bundle
//! (`wasm32-unknown-unknown`, release, `gzip -9`): **+8.0 KB
//! gzipped** for the whole feature — code size only, no new
//! dependency.
//!
//! WOFF2 (W3C WOFF 2.0) is a different proposition and does not fit
//! here. Its payload is **brotli**-compressed and its `glyf` table is
//! *transformed*, not merely compressed: point coordinates are
//! triplet-encoded across seven parallel streams, `loca` is not carried
//! at all, bounding boxes are dropped wherever they are recomputable,
//! and `hmtx` may have its side bearings elided. That is a font-format
//! decoder rather than a container unwrapper, and it lives in
//! [`crate::woff2`] — see [`crate::woff2::decode_woff2`].
//!
//! v2.2.0 refused it outright (GH #29). The reason was never size: it
//! was that an outline-reconstruction bug is a subtly wrong letterform
//! on a printed page, past the proof, with nothing in the pipeline
//! flagging it. GH #62 reopened the decision by building the gates that
//! close that gap first — reconstruction equality against `fontTools`
//! down to every glyph record, PDF byte-identity against the same face
//! as a `.ttf`, and native↔WASM determinism — and only then the
//! decoder.
//!
//! Measured cost of that decision on the published bundle
//! (`--no-default-features --features raster-preview`, `gzip -9`,
//! 2026-09-10): **+94.1 KB gzipped**, 3.48 MB → 3.57 MB, 71 % of
//! `SPECIFICATION.md` §4.2's 5 MB target — brotli plus the
//! reconstruction, against the +79 KB GH #29 measured for the brotli
//! decoder alone. See `crates/otisk-wasm/README.md` § Size budget.
//!
//! ## Where WOFF2 arrives
//!
//! [`to_sfnt`] hands a `wOF2` file to [`crate::woff2::decode_woff2`],
//! and [`crate::FontFace::validate`] — the checked doors' gate, which
//! answers the same question without building a face — does the same.
//! Those two functions are the whole surface: every way bytes enter the
//! engine goes through one of them, so `with_font`, `try_with_font`,
//! `registerFont`, `tryRegisterFont`, `with_font_dir` (whose extension
//! list gained `.woff2`) and an `@font-face` `src: url(*.woff2)` all
//! read a WOFF2 by the same code path a `.woff` takes.
//!
/// The container a font byte-string is wrapped in, from its first four
/// bytes.
///
/// Sniffing is deliberately separate from parsing: it is the difference
/// between "this font is broken" and "this is a WOFF2 whose brotli
/// stream is truncated", and only the second is something a caller can
/// act on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FontContainer {
    /// A bare sfnt — `0x00010000` (TrueType outlines), `true` (legacy
    /// Apple TrueType) or `OTTO` (CFF outlines). Usable as-is.
    Sfnt,
    /// A TrueType / OpenType Collection (`ttcf`). Usable as-is; face
    /// selection is [`crate::FontFace::parse_indexed`]'s job.
    Collection,
    /// WOFF 1.0 (`wOFF`). Reconstructed to an sfnt by [`to_sfnt`].
    Woff,
    /// WOFF 2.0 (`wOF2`). Reconstructed to an sfnt by [`to_sfnt`],
    /// which delegates to [`crate::woff2::decode_woff2`] — brotli
    /// decompression plus the `glyf` / `loca` / `hmtx` transforms
    /// (GH #62).
    Woff2,
    /// Not a font container this engine recognises. Includes the empty
    /// and truncated cases.
    Unknown,
}

impl FontContainer {
    /// The name to put in a diagnostic or an error message.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sfnt => "sfnt",
            Self::Collection => "sfnt collection (ttcf)",
            Self::Woff => "WOFF",
            Self::Woff2 => "WOFF2",
            Self::Unknown => "unrecognised",
        }
    }
}

/// Read the 4-byte container tag of `bytes`.
///
/// Never fails and never allocates: fewer than four bytes, or four
/// bytes matching nothing, is [`FontContainer::Unknown`].
#[must_use]
pub fn sniff(bytes: &[u8]) -> FontContainer {
    let Some(tag) = bytes.get(..4) else {
        return FontContainer::Unknown;
    };
    match tag {
        // `0x00010000` TrueType, `true` legacy Apple, `OTTO` CFF.
        [0x00, 0x01, 0x00, 0x00] | b"true" | b"OTTO" => FontContainer::Sfnt,
        b"ttcf" => FontContainer::Collection,
        b"wOFF" => FontContainer::Woff,
        b"wOF2" => FontContainer::Woff2,
        _ => FontContainer::Unknown,
    }
}

/// Why a font byte-string could not be turned into an sfnt.
///
/// Deliberately narrow: it says *which container* was refused, so the
/// caller's message can name it. A malformed **sfnt** is not this
/// error — those bytes reach `ttf_parser` unchanged and it reports
/// them.
///
/// # Adding a variant to this enum is a breaking change
///
/// It is **not** `#[non_exhaustive]`, and it is reachable from
/// `otisk::text::woff::WoffError`, so a new variant breaks every
/// downstream exhaustive `match` (`docs/versioning.md` §2's fifth
/// trigger), which puts it in a major. Marking it `#[non_exhaustive]`
/// is the fix and costs a major of its own (the attribute breaks the
/// same matches once, permanently). Until one is available, a new
/// failure mode goes in an existing variant's payload, the way
/// [`Self::MalformedWoff`] covers both containers.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WoffError {
    /// The bytes carry a WOFF signature (`wOFF` or `wOF2`) but the
    /// container itself is malformed, and the payload is the whole
    /// sentence saying which container and what failed:
    ///
    /// ```text
    /// malformed WOFF container: a table's data range lies outside the file
    /// malformed WOFF2 container: file is shorter than the 48-byte WOFF2 header
    /// ```
    ///
    /// **One variant for both containers, deliberately.** "Malformed
    /// WOFF1" and "malformed WOFF2" both mean *this file is not a font
    /// I can use*, no caller recovers differently from them, and the
    /// payload names the container for a human. A separate variant
    /// would be a breaking change for nothing (see [`WoffError`]'s own
    /// note), so do not split it.
    #[error("{0}")]
    MalformedWoff(String),

    /// **Deprecated and never constructed.** It used to mean *this
    /// engine does not decompress WOFF2*; the engine now reconstructs
    /// WOFF2 itself ([`crate::woff2::decode_woff2`]), so nothing
    /// produces this variant and a `match` arm on it never runs. A
    /// WOFF2 the engine *cannot* read is [`WoffError::MalformedWoff`],
    /// whose message names WOFF2.
    ///
    /// It stays because it is public API (`otisk` re-exports this
    /// crate as `otisk::text`, `docs/versioning.md` §1.1). Removing it
    /// is a major-release change (§6).
    #[deprecated(
        since = "2.3.0",
        note = "the engine reads WOFF2 since GH #62, so nothing constructs this variant any \
                more and a match arm on it is dead code — delete the arm. A WOFF2 that will \
                not reconstruct is `WoffError::MalformedWoff`, whose message names WOFF2"
    )]
    #[error(
        "WOFF2 fonts are not supported (obsolete: this engine has decompressed WOFF2 since \
         GH #62, and this variant is never constructed)"
    )]
    Woff2,
}

/// WOFF 1.0 header size, and the size of one table-directory entry.
const WOFF_HEADER_LEN: usize = 44;
const WOFF_DIR_ENTRY_LEN: usize = 20;

/// Normalise `bytes` to an sfnt the rest of the engine can read.
///
/// * sfnt / `ttcf`: returned **unchanged**, by value, with no copy and
///   no reallocation. This is the path every font the engine already
///   accepted takes, so no existing render moves a byte.
/// * `wOFF`: reconstructed into an sfnt (see [`decode_woff`]).
/// * `wOF2`: reconstructed into an sfnt (see
///   [`crate::woff2::decode_woff2`]).
/// * anything else: returned unchanged, so `ttf_parser` produces the
///   parse error it always did. Sniffing is not a whitelist: a font
///   format `ttf_parser` grows support for must not be gated behind
///   this function's `match`.
///
/// # Errors
///
/// [`WoffError::MalformedWoff`] for a `wOFF` whose container cannot be
/// walked or a `wOF2` whose container cannot be reconstructed — the
/// message names which of the two it was. A container that *is*
/// readable but wraps a broken font is not this error: those bytes
/// reach `ttf_parser` and it reports them.
pub fn to_sfnt(bytes: Vec<u8>) -> Result<Vec<u8>, WoffError> {
    match sniff(&bytes) {
        FontContainer::Woff => decode_woff(&bytes),
        FontContainer::Woff2 => crate::woff2::decode_woff2(&bytes),
        // Sfnt, Collection and Unknown alike pass straight through.
        _ => Ok(bytes),
    }
}

/// Read a big-endian `u32` at `offset`, or `None` past the end.
fn be_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// Read a big-endian `u16` at `offset`, or `None` past the end.
fn be_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice = bytes.get(offset..offset.checked_add(2)?)?;
    Some(u16::from_be_bytes([slice[0], slice[1]]))
}

/// One WOFF table-directory entry, as read off the wire.
struct WoffTable {
    tag: u32,
    offset: usize,
    comp_length: usize,
    orig_length: usize,
    orig_checksum: u32,
}

/// Reconstruct the sfnt inside a WOFF 1.0 file.
///
/// The layout is fixed by the W3C WOFF 1.0 recommendation §3–4:
///
/// ```text
///   header      44 bytes: signature, flavor, length, numTables, …
///   directory   numTables × 20 bytes:
///                 tag, offset, compLength, origLength, origChecksum
///   table data  each table at its `offset`, `compLength` bytes long,
///               zlib-compressed when compLength < origLength and
///               stored verbatim when they are equal
/// ```
///
/// The output is the canonical sfnt for those tables: a 12-byte header
/// carrying the WOFF's `flavor` as the sfnt version, a directory sorted
/// by tag (which the WOFF directory already is, per §4.2 — we sort
/// anyway rather than trust an input file), and the table data laid out
/// in directory order on 4-byte boundaries with zero padding, exactly
/// as the recommendation's own reconstruction algorithm specifies.
///
/// `origChecksum` is copied through rather than recomputed: it is the
/// checksum of the *original* table, and reproducing it is the point.
/// It is not verified — a wrong checksum in a font that otherwise
/// parses is not a reason to refuse to draw the page, and `ttf_parser`
/// does not check it either.
///
/// # Errors
///
/// [`WoffError::MalformedWoff`] when the header or directory is
/// truncated, a table's data range lies outside the file, a compressed
/// table does not inflate, or an inflated table's length disagrees with
/// its declared `origLength`.
pub fn decode_woff(bytes: &[u8]) -> Result<Vec<u8>, WoffError> {
    // The variant carries the whole sentence (see `WoffError`), so the
    // container name is added here rather than by the `#[error]`
    // template — that is what lets one variant serve `wOFF` and `wOF2`
    // without either message losing which one it is talking about.
    let bad = |msg: &str| WoffError::MalformedWoff(format!("malformed WOFF container: {msg}"));

    if bytes.len() < WOFF_HEADER_LEN {
        return Err(bad("file is shorter than the 44-byte WOFF header"));
    }
    let flavor = be_u32(bytes, 4).ok_or_else(|| bad("truncated header (flavor)"))?;
    let num_tables = be_u16(bytes, 12).ok_or_else(|| bad("truncated header (numTables)"))?;
    if num_tables == 0 {
        return Err(bad("numTables is 0 — the container holds no font"));
    }
    let num_tables = usize::from(num_tables);

    // Directory: `numTables` fixed-size entries straight after the
    // header. Reject a count the file cannot possibly hold *before*
    // indexing, so a hostile `numTables` cannot drive a huge allocation.
    let dir_len = num_tables
        .checked_mul(WOFF_DIR_ENTRY_LEN)
        .ok_or_else(|| bad("numTables overflows the directory size"))?;
    if WOFF_HEADER_LEN.saturating_add(dir_len) > bytes.len() {
        return Err(bad("table directory extends past the end of the file"));
    }

    let mut tables = Vec::with_capacity(num_tables);
    for i in 0..num_tables {
        let base = WOFF_HEADER_LEN + i * WOFF_DIR_ENTRY_LEN;
        // Every read is inside the range checked above.
        let entry = |off: usize| be_u32(bytes, base + off).ok_or_else(|| bad("truncated entry"));
        let tag = entry(0)?;
        let offset = entry(4)? as usize;
        let comp_length = entry(8)? as usize;
        let orig_length = entry(12)? as usize;
        let orig_checksum = entry(16)?;
        if comp_length > orig_length {
            return Err(bad("a table's compLength exceeds its origLength"));
        }
        if bytes
            .get(offset..offset.saturating_add(comp_length))
            .is_none()
        {
            return Err(bad("a table's data range lies outside the file"));
        }
        tables.push(WoffTable {
            tag,
            offset,
            comp_length,
            orig_length,
            orig_checksum,
        });
    }
    // §4.2 requires ascending tag order in the directory; sorting makes
    // the reconstruction canonical regardless of what the encoder did.
    tables.sort_by_key(|t| t.tag);
    // The *physical* order of the table data blocks is a separate
    // question, and the WOFF preserves it in the `offset` fields: §4.2
    // fixes the directory's order but explicitly leaves the data blocks
    // in whatever order the encoder chose, which for every real encoder
    // is the source font's own. Laying the reconstructed tables out in
    // increasing-`offset` order therefore reproduces the *original*
    // file byte-for-byte for a well-behaved WOFF, rather than a
    // differently-shuffled font with the same contents.
    //
    // That is worth more than tidiness. `otisk-pdf`'s subset tag
    // (Issue 347) is an FNV-1a digest over the whole face byte-string,
    // so a reshuffled font is a *different* face as far as the emitted
    // PDF is concerned — same glyphs, same metrics, different six-letter
    // tag and different bytes. Preserving the layout keeps
    // `with_font(family, woff)` byte-identical to `with_font(family,
    // ttf)` for the same face, which is exactly the equivalence GH #29
    // is asking for.
    let mut emission: Vec<usize> = (0..num_tables).collect();
    emission.sort_by_key(|&i| tables[i].offset);

    // sfnt header (12 bytes) + directory (16 bytes per table), then the
    // table data 4-byte aligned. `searchRange` / `entrySelector` /
    // `rangeShift` are the binary-search hints of the OpenType spec's
    // table directory; readers ignore them but they belong in a
    // well-formed file.
    let dir_start = 12usize
        .checked_add(
            num_tables
                .checked_mul(16)
                .ok_or_else(|| bad("too many tables"))?,
        )
        .ok_or_else(|| bad("too many tables"))?;
    let entry_selector = usize::BITS - 1 - num_tables.leading_zeros();
    let search_range = (1usize << entry_selector) * 16;
    let range_shift = num_tables * 16 - search_range;

    let mut out = Vec::new();
    out.extend_from_slice(&flavor.to_be_bytes());
    out.extend_from_slice(&(num_tables as u16).to_be_bytes());
    out.extend_from_slice(&(search_range as u16).to_be_bytes());
    out.extend_from_slice(&(entry_selector as u16).to_be_bytes());
    out.extend_from_slice(&(range_shift as u16).to_be_bytes());

    // Two passes: the directory needs each table's final offset, and
    // the offsets need the padded lengths, so decompress first and lay
    // the entries out against the decompressed sizes.
    let mut payloads: Vec<Vec<u8>> = Vec::with_capacity(num_tables);
    for table in &tables {
        // Bounds-checked in the directory loop above.
        let raw = bytes
            .get(table.offset..table.offset + table.comp_length)
            .ok_or_else(|| bad("a table's data range lies outside the file"))?;
        let data = if table.comp_length == table.orig_length {
            // §4.1: equal lengths mean the table is stored verbatim.
            raw.to_vec()
        } else {
            miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(raw, table.orig_length)
                .map_err(|e| {
                    WoffError::MalformedWoff(format!(
                        "malformed WOFF container: a table's zlib stream did not inflate: {e:?}"
                    ))
                })?
        };
        if data.len() != table.orig_length {
            return Err(bad(
                "an inflated table's length disagrees with its origLength",
            ));
        }
        payloads.push(data);
    }

    // Walk the emission order to assign each table its sfnt offset;
    // tables start on 4-byte boundaries and the padding belongs to the
    // preceding table's slot, not to the table itself.
    let mut sfnt_offsets = vec![0usize; num_tables];
    let mut offset = dir_start;
    for &i in &emission {
        sfnt_offsets[i] = offset;
        offset = offset
            .checked_add(payloads[i].len().next_multiple_of(4))
            .ok_or_else(|| bad("reconstructed font exceeds the addressable size"))?;
    }

    // Directory: tag order, per §4.2 and the OpenType spec.
    for (i, table) in tables.iter().enumerate() {
        out.extend_from_slice(&table.tag.to_be_bytes());
        out.extend_from_slice(&table.orig_checksum.to_be_bytes());
        out.extend_from_slice(&(sfnt_offsets[i] as u32).to_be_bytes());
        out.extend_from_slice(&(table.orig_length as u32).to_be_bytes());
    }
    debug_assert_eq!(out.len(), dir_start, "sfnt directory size must be exact");

    // Data: the encoder's physical order.
    for &i in &emission {
        out.extend_from_slice(&payloads[i]);
        // Zero padding to the next 4-byte boundary. The WOFF
        // recommendation requires it be zero, and it is what the
        // original file's checksums were computed over.
        out.resize(out.len().next_multiple_of(4), 0);
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Does this refusal name WOFF2?
    ///
    /// One `WoffError::MalformedWoff` serves both WOFF containers — the
    /// enum is exhaustive-matchable, so a second variant would be a
    /// breaking change — and the message is where the distinction
    /// lives. Asserting on it is exactly as strong as the
    /// `matches!(err, MalformedWoff2(_))` this replaced: a WOFF2
    /// refusal that forgot to say WOFF2 still fails the test.
    fn is_woff2_refusal(err: &WoffError) -> bool {
        matches!(err, WoffError::MalformedWoff(m) if m.starts_with("malformed WOFF2 container:"))
    }

    #[test]
    fn sniffs_every_container_tag() {
        assert_eq!(sniff(&[0x00, 0x01, 0x00, 0x00]), FontContainer::Sfnt);
        assert_eq!(sniff(b"true"), FontContainer::Sfnt);
        assert_eq!(sniff(b"OTTO"), FontContainer::Sfnt);
        assert_eq!(sniff(b"ttcf"), FontContainer::Collection);
        assert_eq!(sniff(b"wOFF"), FontContainer::Woff);
        assert_eq!(sniff(b"wOF2"), FontContainer::Woff2);
        assert_eq!(sniff(b"PK\x03\x04"), FontContainer::Unknown);
        // Short and empty inputs must answer, not panic.
        assert_eq!(sniff(b"wOF"), FontContainer::Unknown);
        assert_eq!(sniff(b""), FontContainer::Unknown);
    }

    /// The `WoffError::Woff2` compat variant is still on the surface,
    /// and nothing produces it.
    ///
    /// It is `#[deprecated]`, never constructed and documented as such
    /// — but it was reachable at v2.2.0 as
    /// `otisk::text::woff::WoffError::Woff2`, so deleting it is a
    /// `docs/versioning.md` §2 removal and belongs to a major. This
    /// test is the reason the variant looks like dead weight and is
    /// not: it pins both halves, that the name still resolves and that
    /// neither `to_sfnt` arm reaches for it.
    #[test]
    #[expect(
        deprecated,
        reason = "naming the deprecated variant is the point of this test"
    )]
    fn the_woff2_compat_variant_exists_and_is_never_produced() {
        let ttf = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/assets/NotoSansHebrew-Regular.ttf"
        ))
        .expect("read test face");
        let woff2 = crate::test_woff2::encode_woff2(
            &ttf,
            crate::test_woff2::Woff2Options::fully_transformed(),
        );
        // A WOFF2 the engine reads: `Ok`, not a refusal (GH #62).
        assert!(to_sfnt(woff2).is_ok(), "a good WOFF2 must reconstruct");
        // A WOFF2 it cannot read: the *malformed* error, which is a
        // different claim from "not supported" — and which still says
        // WOFF2, though it shares a variant with the WOFF1 refusal.
        let err = to_sfnt(b"wOF2 and then nothing usable".to_vec())
            .expect_err("a broken WOFF2 must be refused");
        assert!(is_woff2_refusal(&err), "got {err:?}");
        // Still a name a v2.2.0 caller can write, and still Display.
        assert!(WoffError::Woff2.to_string().contains("WOFF2"));
    }

    #[test]
    fn sfnt_passes_through_byte_identical() {
        let ttf = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/assets/NotoSansHebrew-Regular.ttf"
        ))
        .expect("read test face");
        assert_eq!(to_sfnt(ttf.clone()).expect("sfnt passes through"), ttf);
    }

    /// GH #62 — a WOFF2 of a real face reconstructs through `to_sfnt`,
    /// the same door a WOFF1 comes through, and comes back out as the
    /// original file byte for byte.
    ///
    /// The byte-identity half is what makes the container invisible
    /// downstream: `otisk-pdf`'s subset tag is an FNV-1a digest over
    /// the whole face byte-string, so a face that reconstructed to
    /// merely-equivalent bytes would be a *different font* in the
    /// artifact.
    #[test]
    fn woff2_round_trips_a_real_face_through_to_sfnt() {
        let ttf = crate::cache::HEBREW_FONT_BYTES.to_vec();
        for (label, options) in [
            ("null transform", crate::test_woff2::Woff2Options::null()),
            (
                "glyf transform",
                crate::test_woff2::Woff2Options::transformed(),
            ),
            (
                "glyf + hmtx transform",
                crate::test_woff2::Woff2Options::fully_transformed(),
            ),
        ] {
            let woff2 = crate::test_woff2::encode_woff2(&ttf, options);
            assert_eq!(sniff(&woff2), FontContainer::Woff2);
            let sfnt = to_sfnt(woff2).unwrap_or_else(|e| panic!("{label}: {e}"));
            assert_eq!(sniff(&sfnt), FontContainer::Sfnt);
            assert_eq!(
                sfnt, ttf,
                "{label}: the reconstructed sfnt must be the original file, byte for byte",
            );
        }
    }

    /// Supporting WOFF2 must not become accepting anything that wears
    /// its signature. A `wOF2` header over a payload no decoder can
    /// read is a *named container* failure, not a font parse error and
    /// not a success.
    #[test]
    fn malformed_woff2_containers_are_rejected() {
        let ttf = crate::cache::HEBREW_FONT_BYTES.to_vec();
        let good = crate::test_woff2::encode_woff2(&ttf, crate::test_woff2::Woff2Options::null());
        for (label, bytes) in [
            ("signature only", b"wOF2\x00\x01\x00\x00".to_vec()),
            (
                "zero-filled header",
                crate::test_woff::malformed_woff2_bytes(&ttf),
            ),
            ("truncated table stream", good[..good.len() / 2].to_vec()),
        ] {
            let err = to_sfnt(bytes).expect_err(label);
            assert!(
                is_woff2_refusal(&err),
                "{label} must be a malformed-WOFF2 error; got {err:?}"
            );
        }
    }

    /// A `wOFF` signature over bytes that are not a WOFF must not
    /// panic, allocate wildly, or be mistaken for a working font.
    #[test]
    fn malformed_woff_containers_are_rejected() {
        for (label, bytes) in [
            ("truncated header", b"wOFF\x00\x01\x00\x00".to_vec()),
            ("zero tables", {
                let mut v = vec![0u8; WOFF_HEADER_LEN];
                v[..4].copy_from_slice(b"wOFF");
                v
            }),
            ("directory past EOF", {
                let mut v = vec![0u8; WOFF_HEADER_LEN];
                v[..4].copy_from_slice(b"wOFF");
                // numTables = 0xffff, with no directory behind it.
                v[12] = 0xff;
                v[13] = 0xff;
                v
            }),
        ] {
            let err = to_sfnt(bytes).expect_err(label);
            // The variant is shared with the WOFF2 refusals, so the
            // assertion has to be the message: a WOFF1 failure that
            // reported itself as WOFF2 (or as nothing in particular)
            // would pass a bare `matches!` and is exactly the confusion
            // this test exists to catch.
            assert!(
                matches!(&err, WoffError::MalformedWoff(m)
                    if m.starts_with("malformed WOFF container:")),
                "{label} must be a malformed-WOFF error naming WOFF; got {err:?}"
            );
        }
    }

    /// The reconstruction is the point: a WOFF1 wrapping a real face
    /// must come back out as a font `ttf_parser` reads, with the same
    /// glyph count, units-per-em and metrics as the sfnt that went in.
    ///
    /// The bundled Hebrew face is used rather than the default Latin
    /// one so a failure that silently substituted the fallback would be
    /// visible in the glyph count.
    #[test]
    fn woff1_round_trips_a_real_face() {
        let ttf = crate::cache::HEBREW_FONT_BYTES.to_vec();
        let woff = crate::test_woff::encode_woff(&ttf);
        assert_eq!(sniff(&woff), FontContainer::Woff);
        assert!(
            woff.len() < ttf.len(),
            "a WOFF of a real face must be smaller than the sfnt \
             (otherwise the test never exercises the inflate arm): \
             {} vs {}",
            woff.len(),
            ttf.len()
        );

        let sfnt = to_sfnt(woff).expect("WOFF1 must reconstruct");
        assert_eq!(sniff(&sfnt), FontContainer::Sfnt);
        // The reconstruction is *lossless*, not merely equivalent: a
        // WOFF whose encoder kept the source font's physical table
        // order (which every real one does, and which `test_woff`
        // reproduces) comes back byte-for-byte. That is what keeps a
        // `.woff` registration and a `.ttf` registration of the same
        // face producing the same PDF — `otisk-pdf`'s subset tag is an
        // FNV-1a digest over the whole face byte-string, so a
        // reshuffled font is a different face downstream.
        assert_eq!(
            sfnt, ttf,
            "the reconstructed sfnt must be the original file, byte for byte",
        );

        let from_woff = ttf_parser::Face::parse(&sfnt, 0).expect("reconstructed sfnt must parse");
        let original = ttf_parser::Face::parse(&ttf, 0).expect("source sfnt must parse");
        assert_eq!(from_woff.number_of_glyphs(), original.number_of_glyphs());
        assert_eq!(from_woff.units_per_em(), original.units_per_em());
        assert_eq!(from_woff.ascender(), original.ascender());
        assert_eq!(from_woff.descender(), original.descender());
        // Every table of the original must survive with byte-identical
        // contents — this is what makes the reconstruction usable by
        // the subsetter, not merely by the metrics reader.
        let raw_orig = original.raw_face();
        let raw_woff = from_woff.raw_face();
        assert_eq!(raw_orig.table_records.len(), raw_woff.table_records.len());
        for record in raw_orig.table_records {
            let tag = record.tag;
            assert_eq!(
                raw_woff.table(tag),
                raw_orig.table(tag),
                "table {tag} must survive the WOFF round-trip byte-identically",
            );
        }
    }

    /// `FontFace::parse` is the single door every font comes through,
    /// so WOFF support has to be visible there — not only in `to_sfnt`.
    ///
    /// This is the claim that lights up every registration door at
    /// once: `with_font` / `registerFont` reach the face through
    /// `FontCache::register` → `FontFace::parse`, `with_font_dir`
    /// calls `FontFace::parse` directly, and the `@font-face` loader
    /// calls `FontFace::parse_indexed`, which `parse` is a thin wrapper
    /// over.
    #[test]
    fn font_face_parses_both_woff_containers_and_still_refuses_broken_ones() {
        let ttf = crate::cache::HEBREW_FONT_BYTES.to_vec();
        let original = crate::FontFace::parse(ttf.clone()).expect("source face");
        for (label, bytes) in [
            ("woff1", crate::test_woff::encode_woff(&ttf)),
            (
                "woff2",
                crate::test_woff2::encode_woff2(
                    &ttf,
                    crate::test_woff2::Woff2Options::fully_transformed(),
                ),
            ),
        ] {
            let face = crate::FontFace::parse(bytes)
                .unwrap_or_else(|e| panic!("{label}: FontFace must accept it: {e}"));
            assert_eq!(
                face.face.number_of_glyphs(),
                original.face.number_of_glyphs(),
                "{label}: the face that came out must be the one that went in",
            );
            assert_eq!(
                *face.bytes, ttf,
                "{label}: the bytes the face hands downstream must be the original sfnt",
            );
        }

        let err = crate::FontFace::parse(crate::test_woff::malformed_woff2_bytes(&ttf))
            .err()
            .expect("FontFace must refuse a broken WOFF2");
        assert!(
            matches!(&err, crate::FontError::Container(e) if is_woff2_refusal(e)),
            "a broken WOFF2 must be a named container error, not a parse error; got {err:?}",
        );
    }

    /// `FontFace::validate` must agree with `FontFace::parse` on every
    /// container — a registration call that says yes where the render
    /// says no is the bug this whole change is about, inverted.
    #[test]
    fn validate_agrees_with_parse() {
        let ttf = crate::cache::HEBREW_FONT_BYTES.to_vec();
        for (label, bytes) in [
            ("sfnt", ttf.clone()),
            ("woff1", crate::test_woff::encode_woff(&ttf)),
            (
                "woff2",
                crate::test_woff2::encode_woff2(
                    &ttf,
                    crate::test_woff2::Woff2Options::fully_transformed(),
                ),
            ),
            (
                "broken woff2",
                crate::test_woff::malformed_woff2_bytes(&ttf),
            ),
            ("garbage", b"not a font at all, not even close".to_vec()),
            ("empty", Vec::new()),
        ] {
            let validated = crate::FontFace::validate(&bytes, 0).is_ok();
            let parsed = crate::FontFace::parse(bytes).is_ok();
            assert_eq!(
                validated, parsed,
                "{label}: validate() and parse() must reach the same verdict",
            );
        }
    }
}

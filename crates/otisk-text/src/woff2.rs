//! GH #62 — WOFF 2.0 → sfnt reconstruction.
//!
//! [`crate::woff`] handles the *container* question and reconstructs a
//! WOFF 1.0, which is a thin per-table zlib wrapper. WOFF2 is a
//! different proposition and this module is the whole of it:
//!
//! 1. the table directory is a **varint** encoding over a fixed
//!    63-entry known-tag index rather than an array of fixed records;
//! 2. every table lives in one **brotli** stream, concatenated without
//!    padding, so nothing can be read until the whole stream is out;
//! 3. `glyf` / `loca` are **transformed**, not merely compressed: point
//!    coordinates are re-encoded across seven parallel streams, glyph
//!    bounding boxes are dropped wherever they are recomputable, and
//!    `loca` is not carried at all — it is rebuilt from the lengths the
//!    reconstruction produces;
//! 4. `hmtx` is **optionally** transformed, with the leading side
//!    bearings elided and re-derived from those bounding boxes.
//!
//! ## What is reproduced exactly, and what cannot be
//!
//! The output is a canonical sfnt: the 12-byte header carrying the
//! WOFF2's `flavor`, a directory sorted by tag, and the table data laid
//! out **in table-directory order** on 4-byte boundaries. That last
//! part is a limitation of the *container*, not of this decoder, and it
//! is worth stating plainly because GH #29 got the stronger guarantee
//! for WOFF1:
//!
//! * A WOFF 1.0 directory entry carries the table's `offset` in the
//!   WOFF file, so the encoder's — and therefore the source font's —
//!   *physical* table order survives, and [`crate::woff::decode_woff`]
//!   reproduces the original file byte for byte.
//! * A WOFF 2.0 directory entry carries **no offset**. The tables sit
//!   end to end in the brotli stream in directory order, so the only
//!   layout a decoder can produce is the directory's own. Where the
//!   encoder wrote the directory in the source font's physical order,
//!   the reconstruction is the original file again; where the encoder
//!   normalised the directory to tag order — which `fontTools`' WOFF2
//!   writer does — the original layout is *gone at encode time* and no
//!   decoder can recover it.
//!
//! Two more places where the container, not this code, sets the ceiling:
//!
//! * **Per-table checksums are not stored.** WOFF2's directory has
//!   `origLength` and nothing else, so every `checkSum` in the emitted
//!   directory is *computed* over the reconstructed table. For a
//!   well-formed source font that reproduces the original value.
//! * **`head.checkSumAdjustment` is recomputed** by
//!   [`recompute_checksum_adjustment`], per the OpenType algorithm,
//!   rather than passed through. The stored value describes the file
//!   the *encoder* saw; keeping it would leave a wrong number in an
//!   otherwise valid font. Recomputing it reproduces the original value
//!   whenever the rest of the reconstruction is byte-identical, and
//!   produces a correct one when it is not. This is the single place
//!   where this decoder's bytes deliberately differ from `fontTools`'
//!   WOFF2 reader, which passes the stored value through unchanged.
//!
//! ## Simple-glyph re-encoding
//!
//! The `glyf` transform stores point *deltas*, not the TrueType flag /
//! coordinate byte-stream, so the reconstruction has to re-encode them.
//! There is no single "the" encoding: the repeat-flag run length and
//! the short/long coordinate choice are the encoder's, and a font whose
//! `glyf` was written with a non-minimal encoding cannot come back out
//! of a WOFF2 with those bytes. This module uses the greedy
//! shortest-per-point packing (`compile_deltas_greedy`), which is what
//! `fontTools`' `compileDeltasGreedy` — the encoder every Noto face in
//! `assets/` was built with — emits, so the reconstruction is
//! byte-identical for those faces and semantically identical for any
//! other.
//!
//! **Composite glyphs are copied through verbatim.** The transform
//! stores composite component records in their original TrueType form
//! in the composite stream, so there is nothing to re-encode: the
//! component flags, glyph indices, arguments and F2Dot14 transforms
//! move across as bytes and cannot be perturbed by a round-trip through
//! a decoded representation.
//!
//! ## Scope
//!
//! This module is the decoder core. Every door reaches it through
//! [`crate::woff::to_sfnt`] (the render path) or
//! [`crate::FontFace::validate`] (the checked registration doors), so
//! `with_font`, `try_with_font`, `registerFont`, `tryRegisterFont`,
//! `with_font_dir` and an `@font-face` `src: url(*.woff2)` all arrive
//! here — see [`crate::woff`]'s module docs.

use std::borrow::Cow;

use crate::woff::WoffError;

/// WOFF2 file header, W3C WOFF 2.0 §4.1.
const WOFF2_HEADER_LEN: usize = 48;
/// Transformed-`glyf` header, §5.1: two `UInt16`s, `numGlyphs`,
/// `indexFormat`, then the seven sub-stream sizes.
const GLYF_TRANSFORM_HEADER_LEN: usize = 2 + 2 + 2 + 2 + 7 * 4;
/// The inter-glyph paddings a `glyf` table is laid out at, smallest
/// first: none at all, the two bytes a short `loca` forces, and the
/// four `fontTools`' writer uses. The reconstruction tries each in turn
/// against the declared `origLength`, and the widest of them bounds
/// what that length is allowed to say.
const PADDINGS: [usize; 3] = [1, 2, 4];
/// The largest of [`PADDINGS`].
const MAX_GLYPH_PADDING: usize = PADDINGS[PADDINGS.len() - 1];
/// One past `head.checkSumAdjustment`, which is the `u32` at offset 8.
/// A `head` shorter than this cannot hold the field the reconstruction
/// has to write, and writing it anyway lands in the next table.
const HEAD_CHECKSUM_ADJUSTMENT_END: usize = 12;
/// Ceiling on **both** the decompressed table stream and the sfnt the
/// reconstruction lays down from it.
///
/// A WOFF2 directory is 895 bytes able to promise an arbitrary number
/// of decompressed bytes, so this ceiling is the only thing between a
/// sub-kilobyte asset and an allocator: it is checked against the
/// running sums *before* brotli is asked for a single byte, and a
/// server's per-asset budget cannot substitute for it because the
/// asset is the small half of the trade.
///
/// **Why 256 MiB.** The number has to admit the largest face anyone
/// will actually hand the engine. The largest on a stock macOS 26
/// install is `/System/Library/Fonts/Apple Color Emoji.ttc` at
/// 192 123 488 bytes (183.2 MiB) — a `ttcf` carrying `sbix` bitmap
/// strikes, and WOFF2 wraps collections, so it is reachable through
/// `registerFont` and `with_font_dir`; the runners-up are
/// `Songti.ttc` (63.8 MiB) and `STHeiti Light.ttc` (53.2 MiB). 256 MiB
/// clears the largest of those by 40 % and is the smallest
/// power-of-two that does. The largest face this repo ships is
/// `assets/font.ttf` at 556 KiB, three orders of magnitude below.
///
/// Capping the two sums separately matters because they are not the
/// same number: `stream_length` bounds the brotli sink, `orig_length`
/// bounds the sfnt, and a transformed `glyf` inflates from the first
/// into the second. Bounding both holds peak RSS to roughly twice this
/// figure — see the `Cow` in `decode_woff2`, which stops the
/// untransformed tables from being copied out of the stream at all.
const MAX_DECOMPRESSED: usize = 256 * 1024 * 1024;

/// `flags & 0x3f` indexes this table; `0x3f` itself means a 4-byte tag
/// follows the flags byte. W3C WOFF 2.0 §5, "Known Table Tags".
const KNOWN_TAGS: [&[u8; 4]; 63] = [
    b"cmap", b"head", b"hhea", b"hmtx", b"maxp", b"name", b"OS/2", b"post", b"cvt ", b"fpgm",
    b"glyf", b"loca", b"prep", b"CFF ", b"VORG", b"EBDT", b"EBLC", b"gasp", b"hdmx", b"kern",
    b"LTSH", b"PCLT", b"VDMX", b"vhea", b"vmtx", b"BASE", b"GDEF", b"GPOS", b"GSUB", b"EBSC",
    b"JSTF", b"MATH", b"CBDT", b"CBLC", b"COLR", b"CPAL", b"SVG ", b"sbix", b"acnt", b"avar",
    b"bdat", b"bloc", b"bsln", b"cvar", b"fdsc", b"feat", b"fmtx", b"fvar", b"gvar", b"hsty",
    b"just", b"lcar", b"mort", b"morx", b"opbd", b"prop", b"trak", b"Zapf", b"Silf", b"Glat",
    b"Gloc", b"Feat", b"Sill",
];

const TAG_GLYF: u32 = u32::from_be_bytes(*b"glyf");
const TAG_LOCA: u32 = u32::from_be_bytes(*b"loca");
const TAG_HMTX: u32 = u32::from_be_bytes(*b"hmtx");
const TAG_HHEA: u32 = u32::from_be_bytes(*b"hhea");
const TAG_HEAD: u32 = u32::from_be_bytes(*b"head");
const TAG_MAXP: u32 = u32::from_be_bytes(*b"maxp");

// TrueType simple-glyph flag bits (OpenType `glyf`).
const FLAG_ON_CURVE: u8 = 0x01;
const FLAG_X_SHORT: u8 = 0x02;
const FLAG_Y_SHORT: u8 = 0x04;
const FLAG_REPEAT: u8 = 0x08;
const FLAG_X_SAME: u8 = 0x10;
const FLAG_Y_SAME: u8 = 0x20;
const FLAG_OVERLAP_SIMPLE: u8 = 0x40;

// Composite-glyph component flags.
const ARG_1_AND_2_ARE_WORDS: u16 = 0x0001;
const WE_HAVE_A_SCALE: u16 = 0x0008;
const MORE_COMPONENTS: u16 = 0x0020;
const WE_HAVE_AN_X_AND_Y_SCALE: u16 = 0x0040;
const WE_HAVE_A_TWO_BY_TWO: u16 = 0x0080;
const WE_HAVE_INSTRUCTIONS: u16 = 0x0100;

/// Every refusal in this module, tagged with the container it came
/// from.
///
/// One variant serves both WOFF containers — `WoffError` is not
/// `#[non_exhaustive]`, so a second one would break every downstream
/// exhaustive `match` — which is why the "malformed WOFF2 container"
/// half of the sentence is built here rather than by the variant's
/// `#[error]` template. The rendered message is byte-for-byte what the
/// short-lived `MalformedWoff2` variant produced.
fn bad(msg: impl Into<String>) -> WoffError {
    WoffError::MalformedWoff(format!("malformed WOFF2 container: {}", msg.into()))
}

/// A cursor over a byte slice whose every read is bounds-checked and
/// reports *which* field ran off the end.
struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    const fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn take(&mut self, n: usize, what: &str) -> Result<&'a [u8], WoffError> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| bad(format!("{what}: length overflows the address space")))?;
        let slice = self
            .data
            .get(self.pos..end)
            .ok_or_else(|| bad(format!("{what}: reads past the end of the data")))?;
        self.pos = end;
        Ok(slice)
    }

    fn u8(&mut self, what: &str) -> Result<u8, WoffError> {
        Ok(self.take(1, what)?[0])
    }

    fn u16(&mut self, what: &str) -> Result<u16, WoffError> {
        let b = self.take(2, what)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    fn i16(&mut self, what: &str) -> Result<i16, WoffError> {
        Ok(self.u16(what)? as i16)
    }

    fn u32(&mut self, what: &str) -> Result<u32, WoffError> {
        let b = self.take(4, what)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    /// `UIntBase128`, §4.2: up to five 7-bit groups, most significant
    /// first, continuation in the top bit. The spec forbids a leading
    /// zero group and an encoding wider than 32 bits, and both
    /// restrictions matter — without them the same number has many
    /// encodings and a directory can be padded to hide data.
    fn base128(&mut self, what: &str) -> Result<u32, WoffError> {
        let mut accum: u32 = 0;
        for i in 0..5 {
            let byte = self.u8(what)?;
            if i == 0 && byte == 0x80 {
                return Err(bad(format!("{what}: UIntBase128 has a leading zero group")));
            }
            if accum & 0xfe00_0000 != 0 {
                return Err(bad(format!("{what}: UIntBase128 overflows 32 bits")));
            }
            accum = (accum << 7) | u32::from(byte & 0x7f);
            if byte & 0x80 == 0 {
                return Ok(accum);
            }
        }
        Err(bad(format!(
            "{what}: UIntBase128 is longer than five bytes"
        )))
    }

    /// `255UInt16`, §4.3. Three escape codes over a one-byte base.
    fn u255(&mut self, what: &str) -> Result<u16, WoffError> {
        const WORD_CODE: u8 = 253;
        const ONE_MORE_BYTE_CODE2: u8 = 254;
        const ONE_MORE_BYTE_CODE1: u8 = 255;
        const LOWEST_U_CODE: u16 = 253;
        let code = self.u8(what)?;
        match code {
            WORD_CODE => self.u16(what),
            ONE_MORE_BYTE_CODE1 => Ok(u16::from(self.u8(what)?) + LOWEST_U_CODE),
            ONE_MORE_BYTE_CODE2 => Ok(u16::from(self.u8(what)?) + LOWEST_U_CODE * 2),
            _ => Ok(u16::from(code)),
        }
    }
}

/// One WOFF2 table-directory entry, §4.2.
struct Entry {
    tag: u32,
    /// Bits 6-7 of the flags byte.
    transform_version: u8,
    orig_length: usize,
    /// The table's length **in the decompressed stream** — the
    /// transformed length when transformed, `origLength` otherwise.
    stream_length: usize,
    transformed: bool,
    /// Where this table's bytes start in the decompressed stream.
    stream_offset: usize,
}

/// `true` when the entry's transform version means "this table is not
/// the original bytes".
///
/// The rule is inverted for `glyf` / `loca` and it is the single
/// easiest thing to get wrong in the whole format: for those two,
/// version **0** is the transform of §5.1 and version **3** is the null
/// transform; for every other table version 0 is the null transform and
/// anything else is a transform (only `hmtx` version 1 is defined).
const fn is_transformed(tag: u32, transform_version: u8) -> bool {
    if tag == TAG_GLYF || tag == TAG_LOCA {
        transform_version != 3
    } else {
        transform_version != 0
    }
}

/// Reconstruct the sfnt inside a WOFF 2.0 file.
///
/// Returns a bare sfnt for a single-face WOFF2 and a `ttcf` collection
/// for one whose `flavor` is `ttcf`; either is something
/// `ttf_parser` reads directly.
///
/// # Errors
///
/// [`WoffError::MalformedWoff`] for every malformed input, with a
/// message that opens `malformed WOFF2 container:` and names the field
/// that failed: a truncated header or
/// directory, a table whose declared length runs past the decompressed
/// stream, a brotli stream that does not decompress to the length the
/// directory implies, a transformed `glyf` whose sub-streams do not add
/// up, a composite glyph without the bounding box the format requires
/// it to carry, or an `hmtx` transform with both side-bearing arrays
/// elided. It never panics and never allocates on a length it has not
/// first checked against the data it holds.
pub fn decode_woff2(bytes: &[u8]) -> Result<Vec<u8>, WoffError> {
    let mut r = Reader::new(bytes);
    let signature = r.u32("header signature")?;
    if signature != u32::from_be_bytes(*b"wOF2") {
        return Err(bad("not a WOFF2 file (bad signature)"));
    }
    if bytes.len() < WOFF2_HEADER_LEN {
        return Err(bad("file is shorter than the 48-byte WOFF2 header"));
    }
    let flavor = r.u32("header flavor")?;
    let length = r.u32("header length")? as usize;
    let num_tables = r.u16("header numTables")?;
    let _reserved = r.u16("header reserved")?;
    let _total_sfnt_size = r.u32("header totalSfntSize")?;
    let total_compressed_size = r.u32("header totalCompressedSize")? as usize;
    // majorVersion, minorVersion, metaOffset, metaLength, metaOrigLength,
    // privOffset, privLength. The metadata and private blocks are not
    // part of the font and are deliberately dropped: they are XML and
    // vendor bytes hanging off the container, and the sfnt has nowhere
    // to put them.
    let _ = r.take(24, "header version / metadata / private block fields")?;
    debug_assert_eq!(r.pos, WOFF2_HEADER_LEN);
    if length != bytes.len() {
        return Err(bad(
            "the header's `length` disagrees with the actual file size",
        ));
    }
    if num_tables == 0 {
        return Err(bad("numTables is 0 — the container holds no font"));
    }
    let num_tables = usize::from(num_tables);

    // --- table directory -------------------------------------------------
    let is_collection = flavor == u32::from_be_bytes(*b"ttcf");
    let mut entries: Vec<Entry> = Vec::with_capacity(num_tables);
    let mut stream_offset: usize = 0;
    // The reconstructed sfnt's size, which is the sum of the *original*
    // lengths — a different number from the stream's, because a
    // transformed table's stream bytes are the compact form.
    let mut total_orig: usize = 0;
    for i in 0..num_tables {
        let what = format!("table directory entry {i}");
        let flags = r.u8(&what)?;
        let index = flags & 0x3f;
        let tag = if index == 0x3f {
            r.u32(&what)?
        } else {
            u32::from_be_bytes(*KNOWN_TAGS[index as usize])
        };
        let transform_version = flags >> 6;
        let orig_length = r.base128(&what)? as usize;
        let transformed = is_transformed(tag, transform_version);
        let stream_length = if transformed {
            // §5.1 defines exactly one `loca` transform, version 0;
            // version 3 is the null transform and 1 and 2 are
            // undefined. Treating an undefined version as "transformed"
            // meant rebuilding `loca` from `glyf` and handing back a
            // font for a container whose meaning the spec does not
            // give — silently, because a rebuilt `loca` is a plausible
            // one. The `glyf` entry is already refused on the same
            // rule; this makes the pair consistent.
            if tag == TAG_LOCA && transform_version != 0 {
                return Err(bad(format!(
                    "`loca` transform version {transform_version} is undefined — only \
                     version 0 (the transform) and version 3 (the null transform) exist"
                )));
            }
            let n = r.base128(&what)? as usize;
            if tag == TAG_LOCA && n != 0 {
                return Err(bad(
                    "a transformed `loca` must declare a transformLength of 0 — it is \
                     rebuilt from `glyf`, not carried",
                ));
            }
            n
        } else {
            orig_length
        };
        // An sfnt table directory is a map: two entries under one tag
        // is not a font, and re-emitting both produces a directory no
        // reader agrees on — `ttf_parser` takes the first, `fontTools`
        // the last. Every lookup in this module is `position()`, i.e.
        // the first, so a duplicate would also mean the table that gets
        // *reconstructed* and the table that gets *emitted* need not be
        // the same one.
        //
        // A `ttcf` is the exception, and not a loophole: its directory
        // is a shared *pool*, and two faces each carrying their own
        // `GDEF` or `cmap` is what a collection is for. The rule still
        // holds per face, and is enforced there — see
        // `read_collection_directory`.
        if !is_collection && entries.iter().any(|e| e.tag == tag) {
            return Err(bad(format!(
                "the table directory carries `{}` twice",
                tag_name(tag)
            )));
        }
        entries.push(Entry {
            tag,
            transform_version,
            orig_length,
            stream_length,
            transformed,
            stream_offset,
        });
        stream_offset = stream_offset
            .checked_add(stream_length)
            .ok_or_else(|| bad("the table lengths overflow the address space"))?;
        total_orig = total_orig
            .checked_add(orig_length)
            .ok_or_else(|| bad("the table lengths overflow the address space"))?;
        if stream_offset > MAX_DECOMPRESSED || total_orig > MAX_DECOMPRESSED {
            return Err(bad(format!(
                "the table directory declares more data than any real font holds \
                 ({stream_offset} compressed-stream bytes and {total_orig} reconstructed \
                 bytes so far, against a {MAX_DECOMPRESSED}-byte ceiling)"
            )));
        }
    }
    let total_uncompressed = stream_offset;

    // --- collection directory (`ttcf` only), §4.5 ------------------------
    let collection = if is_collection {
        Some(read_collection_directory(
            &mut r,
            &entries.iter().map(|e| e.tag).collect::<Vec<_>>(),
        )?)
    } else {
        None
    };

    // --- brotli ----------------------------------------------------------
    let compressed = r.take(total_compressed_size, "compressed font data")?;
    let stream = brotli_decompress(compressed, total_uncompressed)?;

    // --- per-table raw bytes --------------------------------------------
    let raw: Vec<&[u8]> = entries
        .iter()
        .map(|e| {
            let end = e
                .stream_offset
                .checked_add(e.stream_length)
                .ok_or_else(|| bad("a table's data range overflows the address space"))?;
            stream
                .get(e.stream_offset..end)
                .ok_or_else(|| bad("a table's data range lies outside the decompressed stream"))
        })
        .collect::<Result<_, _>>()?;

    // --- reconstruct the transformed tables ------------------------------
    // Borrowed, not copied. Only the three tables a transform rebuilds
    // — and `head`, whose two mutated fields are four bytes each — ever
    // become owned; everything else stays a slice into `stream`. The
    // copy this replaces was a second full-size allocation live at the
    // same time as the stream and as `build_sfnt`'s output, and it is
    // what took a 895-byte container to 1.44 GB of RSS.
    let mut tables: Vec<Cow<'_, [u8]>> = raw.iter().map(|s| Cow::Borrowed(*s)).collect();
    let find = |tag: u32| entries.iter().position(|e| e.tag == tag);

    // `glyf` first: `loca` is a by-product of it, and `hmtx` needs the
    // bounding boxes it produces.
    let mut x_mins: Option<Vec<i16>> = None;
    if let Some(gi) = find(TAG_GLYF) {
        if entries[gi].transformed {
            if entries[gi].transform_version != 0 {
                return Err(bad(
                    "the only defined `glyf` transform is version 0 (version 3 is the null \
                     transform)",
                ));
            }
            let li = find(TAG_LOCA).ok_or_else(|| {
                bad("a transformed `glyf` requires a `loca` entry to rebuild into")
            })?;
            // The transform header's `numGlyphs` and `maxp`'s are two
            // statements of the same number, and the format never says
            // they must agree — so a container can rebuild `loca` to
            // one length while every consumer sizes its glyph arrays
            // from the other. The mismatch is silent and the resulting
            // font reads.
            if let Some(mi) = find(TAG_MAXP) {
                let declared = Reader::new(tables[mi].get(4..).unwrap_or(&[]))
                    .u16("maxp numGlyphs")
                    .ok();
                let header = Reader::new(raw[gi].get(4..).unwrap_or(&[]))
                    .u16("transformed glyf numGlyphs")
                    .ok();
                if let (Some(declared), Some(header)) = (declared, header) {
                    if declared != header {
                        return Err(bad(format!(
                            "`maxp` declares {declared} glyphs but the transformed `glyf` \
                             header declares {header}"
                        )));
                    }
                }
            }
            let g = reconstruct_glyf(raw[gi], entries[gi].orig_length, entries[li].orig_length)?;
            // §5.1: the `loca` format the reconstruction implies is the
            // transformed `glyf` header's `indexFormat`, and `head` has
            // to agree with it or the font does not read.
            if let Some(hi) = find(TAG_HEAD) {
                patch_index_to_loc_format(tables[hi].to_mut(), g.index_format)?;
            }
            tables[li] = Cow::Owned(g.loca);
            tables[gi] = Cow::Owned(g.glyf);
            x_mins = Some(g.x_mins);
        }
    }

    if let Some(hi) = find(TAG_HMTX) {
        if entries[hi].transformed {
            if entries[hi].transform_version != 1 {
                return Err(bad(
                    "the only defined `hmtx` transform is version 1 (version 0 is the null \
                     transform)",
                ));
            }
            let hhea = find(TAG_HHEA)
                .ok_or_else(|| bad("a transformed `hmtx` needs `hhea` for numberOfHMetrics"))?;
            let number_of_h_metrics = usize::from(
                Reader::new(tables[hhea].get(34..).unwrap_or(&[])).u16("hhea numberOfHMetrics")?,
            );
            // When `glyf` came through untransformed the bounding boxes
            // were never dropped, so read them back off the table.
            let x_mins = match &x_mins {
                Some(v) => v.clone(),
                None => {
                    let gi = find(TAG_GLYF).ok_or_else(|| {
                        bad("a transformed `hmtx` needs `glyf` for the glyph bounding boxes")
                    })?;
                    let li = find(TAG_LOCA)
                        .ok_or_else(|| bad("an untransformed `glyf` needs `loca` to be walked"))?;
                    let index_format =
                        index_to_loc_format(find(TAG_HEAD).map(|i| tables[i].as_ref()))?;
                    x_mins_from_glyf(&tables[gi], &tables[li], index_format)?
                }
            };
            tables[hi] = Cow::Owned(reconstruct_hmtx(raw[hi], number_of_h_metrics, &x_mins)?);
        }
    }

    // Every reconstructed table must be exactly the length the
    // container said the original was. This is the cheapest and
    // sharpest check in the module: a transform decoded even slightly
    // wrong lands here rather than in a printed letterform.
    for (e, data) in entries.iter().zip(&tables) {
        // `glyf` is the one exemption, and it is a property of the
        // format rather than a hole in the check: the transform does
        // not record how the source font padded between glyphs, so a
        // reconstruction that differs from `origLength` by less than
        // one padding unit is a correct font with a different — and
        // unrecoverable — spacing. `lay_out_glyphs` has already tried
        // to hit the declared length exactly.
        if e.tag == TAG_GLYF && e.transformed {
            continue;
        }
        if data.len() != e.orig_length {
            return Err(bad(format!(
                "reconstructed table `{}` is {} bytes, but the directory declares {}",
                tag_name(e.tag),
                data.len(),
                e.orig_length,
            )));
        }
    }

    // `head.checkSumAdjustment` is the one field this decoder writes
    // rather than copies, and it lives at bytes 8..12. A `head` shorter
    // than that is refused here rather than written past: the write is
    // bounded inside `recompute_checksum_adjustment` too, but a font
    // whose `head` cannot hold the field is not a font, and silently
    // emitting one whose checksum identity does not hold would be worse
    // than refusing it. (OpenType fixes `head` at 54 bytes; only the
    // part this module touches is enforced.)
    if let Some(hi) = find(TAG_HEAD) {
        if tables[hi].len() < HEAD_CHECKSUM_ADJUSTMENT_END {
            return Err(bad(format!(
                "`head` is {} bytes — too short to hold checkSumAdjustment, which every \
                 sfnt carries at offset 8",
                tables[hi].len(),
            )));
        }
    }

    let tags: Vec<u32> = entries.iter().map(|e| e.tag).collect();
    match collection {
        None => Ok(build_sfnt(flavor, &tags, &mut tables)),
        Some(fonts) => build_collection(&fonts, &tags, &tables),
    }
}

/// A `ttcf` WOFF2's collection directory: for each face, its sfnt
/// version and the table-directory indices it is built from.
struct CollectionFont {
    flavor: u32,
    indices: Vec<usize>,
}

fn read_collection_directory(
    r: &mut Reader<'_>,
    tags: &[u32],
) -> Result<Vec<CollectionFont>, WoffError> {
    let num_tables = tags.len();
    let _version = r.u32("collection header version")?;
    let num_fonts = usize::from(r.u255("collection numFonts")?);
    if num_fonts == 0 {
        return Err(bad("a `ttcf` WOFF2 declares no fonts"));
    }
    let mut fonts = Vec::with_capacity(num_fonts);
    for f in 0..num_fonts {
        let what = format!("collection font {f}");
        let n = usize::from(r.u255(&what)?);
        if n == 0 || n > num_tables {
            return Err(bad(format!(
                "{what}: numTables is {n}, outside 1..={num_tables}"
            )));
        }
        let flavor = r.u32(&what)?;
        let mut indices = Vec::with_capacity(n);
        for _ in 0..n {
            let idx = usize::from(r.u255(&what)?);
            if idx >= num_tables {
                return Err(bad(format!(
                    "{what}: table index {idx} is outside the {num_tables}-entry directory"
                )));
            }
            // The pool may hold a tag twice — that is what a shared
            // collection directory is for — but one *face* may not
            // reference it twice, for the same reason a single-face
            // container may not carry it twice.
            if indices.iter().any(|&i| tags[i] == tags[idx]) {
                return Err(bad(format!(
                    "{what}: the face references `{}` twice",
                    tag_name(tags[idx])
                )));
            }
            indices.push(idx);
        }
        fonts.push(CollectionFont { flavor, indices });
    }
    Ok(fonts)
}

/// Decompress `compressed` into exactly `expected` bytes.
///
/// The cap is the point: WOFF2's directory tells us precisely how long
/// the stream must be, so a brotli stream that wants to produce more is
/// refused at the byte that exceeds it rather than after it has been
/// allowed to allocate.
fn brotli_decompress(compressed: &[u8], expected: usize) -> Result<Vec<u8>, WoffError> {
    struct Capped {
        out: Vec<u8>,
        cap: usize,
    }
    impl std::io::Write for Capped {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if self.out.len() + buf.len() > self.cap {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "brotli stream decompresses to more than the table directory declares",
                ));
            }
            self.out.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let mut sink = Capped {
        out: Vec::new(),
        cap: expected,
    };
    brotli_decompressor::BrotliDecompress(&mut std::io::Cursor::new(compressed), &mut sink)
        .map_err(|e| bad(format!("the brotli table stream did not decompress: {e}")))?;
    if sink.out.len() != expected {
        return Err(bad(format!(
            "the brotli table stream decompressed to {} bytes, but the table directory \
             declares {expected}",
            sink.out.len(),
        )));
    }
    Ok(sink.out)
}

/// Render a table tag for an error message, falling back to hex for a
/// tag that is not printable ASCII.
fn tag_name(tag: u32) -> String {
    let b = tag.to_be_bytes();
    if b.iter().all(|c| (0x20..0x7f).contains(c)) {
        String::from_utf8_lossy(&b).into_owned()
    } else {
        format!("{tag:#010x}")
    }
}

/// `head.indexToLocFormat`, at offset 50 of the `head` table.
fn index_to_loc_format(head: Option<&[u8]>) -> Result<u16, WoffError> {
    let head = head.ok_or_else(|| bad("the font has no `head` table"))?;
    let raw = Reader::new(head.get(50..).unwrap_or(&[])).u16("head indexToLocFormat")?;
    if raw > 1 {
        return Err(bad(
            "head.indexToLocFormat is neither 0 (short) nor 1 (long)",
        ));
    }
    Ok(raw)
}

/// Make `head.indexToLocFormat` agree with the `loca` the `glyf`
/// transform just implied.
///
/// The two are always equal in a font that reads; a container in which
/// they differ has already lost, so the reconstruction takes the
/// transform's word — it is the one the rebuilt `loca` was written to.
fn patch_index_to_loc_format(head: &mut [u8], index_format: u16) -> Result<(), WoffError> {
    let slot = head
        .get_mut(50..52)
        .ok_or_else(|| bad("`head` is too short to hold indexToLocFormat"))?;
    slot.copy_from_slice(&index_format.to_be_bytes());
    Ok(())
}

/// The `glyf` transform's output: the two tables it rebuilds, the
/// per-glyph `xMin` an `hmtx` transform needs, and the `loca` format
/// the reconstruction was written to.
struct GlyfRebuild {
    glyf: Vec<u8>,
    loca: Vec<u8>,
    x_mins: Vec<i16>,
    index_format: u16,
}

/// Reconstruct `glyf` and `loca` from the transformed `glyf` table,
/// W3C WOFF 2.0 §5.1.
///
/// The transform splits a `glyf` table across seven streams that are
/// read *in parallel*, one glyph at a time, and the order the streams
/// are advanced in is part of the format: for a simple glyph the point
/// counts come from `nPoints`, the per-point flags from `flags`, the
/// triplet-encoded deltas and then the instruction *length* from
/// `glyph`, and the instruction bytes from `instruction`. Reading them
/// in any other order desynchronises every glyph after the first.
fn reconstruct_glyf(
    data: &[u8],
    glyf_orig_len: usize,
    loca_orig_len: usize,
) -> Result<GlyfRebuild, WoffError> {
    let mut h = Reader::new(data);
    let _reserved = h.u16("transformed glyf: reserved")?;
    let option_flags = h.u16("transformed glyf: optionFlags")?;
    let num_glyphs = usize::from(h.u16("transformed glyf: numGlyphs")?);
    let index_format = h.u16("transformed glyf: indexFormat")?;
    if index_format > 1 {
        return Err(bad(
            "transformed glyf: indexFormat is neither 0 (short loca) nor 1 (long loca)",
        ));
    }
    let mut sizes = [0usize; 7];
    for (i, slot) in sizes.iter_mut().enumerate() {
        *slot = h.u32(&format!("transformed glyf: sub-stream {i} size"))? as usize;
    }
    debug_assert_eq!(h.pos, GLYF_TRANSFORM_HEADER_LEN);

    // `loca` is not carried, so its declared original length is the
    // only statement of how many entries the font expects — and it has
    // to agree with `numGlyphs` before a single glyph is decoded.
    let loca_entry = if index_format == 0 { 2 } else { 4 };
    let expected_loca = num_glyphs
        .checked_add(1)
        .and_then(|n| n.checked_mul(loca_entry))
        .ok_or_else(|| bad("transformed glyf: numGlyphs overflows the loca size"))?;
    if expected_loca != loca_orig_len {
        return Err(bad(format!(
            "transformed glyf: {num_glyphs} glyphs at indexFormat {index_format} implies a \
             {expected_loca}-byte `loca`, but the directory declares {loca_orig_len}"
        )));
    }

    let mut streams: Vec<&[u8]> = Vec::with_capacity(7);
    for (i, &size) in sizes.iter().enumerate() {
        streams.push(h.take(size, &format!("transformed glyf: sub-stream {i}"))?);
    }
    let overlap_bitmap = if option_flags & 0x0001 != 0 {
        h.take(
            num_glyphs.div_ceil(8),
            "transformed glyf: overlapSimpleBitmap",
        )?
    } else {
        &[]
    };
    if h.remaining() != 0 {
        return Err(bad(format!(
            "transformed glyf: {} bytes left over after the sub-streams",
            h.remaining()
        )));
    }

    let [n_contour, n_points, flag_bytes, glyph_bytes, composite_bytes, bbox_bytes, instr_bytes] =
        <[&[u8]; 7]>::try_from(streams.as_slice()).expect("seven sub-streams");

    // The bounding-box bitmap sits at the front of the bbox stream: one
    // bit per glyph, most significant first, rounded up to a whole
    // number of 32-bit words.
    let bbox_bitmap_len = num_glyphs.div_ceil(32) * 4;
    let bbox_bitmap = bbox_bytes
        .get(..bbox_bitmap_len)
        .ok_or_else(|| bad("transformed glyf: the bbox stream is shorter than its bitmap"))?;
    let mut bbox = Reader::new(&bbox_bytes[bbox_bitmap_len..]);
    if n_contour.len() != num_glyphs * 2 {
        return Err(bad(format!(
            "transformed glyf: the nContour stream holds {} bytes for {num_glyphs} glyphs",
            n_contour.len()
        )));
    }

    let mut n_contour = Reader::new(n_contour);
    let mut n_points = Reader::new(n_points);
    let mut flags_in = Reader::new(flag_bytes);
    let mut glyph_in = Reader::new(glyph_bytes);
    let mut composite_in = Reader::new(composite_bytes);
    let mut instr_in = Reader::new(instr_bytes);

    let bit_set = |bitmap: &[u8], i: usize| -> bool {
        bitmap
            .get(i >> 3)
            .is_some_and(|b| b & (0x80 >> (i & 7)) != 0)
    };

    let mut glyph_data: Vec<Vec<u8>> = Vec::with_capacity(num_glyphs);
    let mut x_mins: Vec<i16> = Vec::with_capacity(num_glyphs);

    for gid in 0..num_glyphs {
        let n = n_contour.i16("nContour stream")?;
        // An empty glyph is *entirely* empty: zero bytes in `glyf`, and
        // §5.1 requires its bounding-box bit to be clear. Refusing it
        // here rather than leaving it to the "bytes left unread" check
        // at the end matters because that check only catches it when
        // the stream happens not to balance — a container that sets the
        // bit *and* pads the bbox stream by eight bytes would have
        // slipped through, with a bbox silently consumed by the wrong
        // glyph.
        if n == 0 {
            if bit_set(bbox_bitmap, gid) {
                return Err(bad(format!(
                    "glyph {gid} is empty but its bounding-box bit is set — an empty glyph \
                     has no bounding box to carry"
                )));
            }
            glyph_data.push(Vec::new());
            x_mins.push(0);
            continue;
        }
        let have_bbox = bit_set(bbox_bitmap, gid);
        let mut out: Vec<u8> = Vec::new();
        out.extend_from_slice(&n.to_be_bytes());

        if n < 0 {
            // --- composite ------------------------------------------
            if !have_bbox {
                return Err(bad(format!(
                    "glyph {gid} is composite but carries no bounding box — the format \
                     requires one, because it cannot be recomputed without resolving the \
                     components"
                )));
            }
            let (record, have_instructions) = read_composite_record(&mut composite_in, gid)?;
            let bounds = read_bbox(&mut bbox)?;
            out.extend_from_slice(&bounds_bytes(bounds));
            out.extend_from_slice(record);
            if have_instructions {
                let len = usize::from(glyph_in.u255("composite instructionLength")?);
                let code = instr_in.take(len, "instruction stream")?;
                out.extend_from_slice(&(len as u16).to_be_bytes());
                out.extend_from_slice(code);
            }
            x_mins.push(bounds[0]);
        } else {
            // --- simple ---------------------------------------------
            let n_contours = n as usize;
            let mut end_pts: Vec<u16> = Vec::with_capacity(n_contours);
            let mut end_point: i32 = -1;
            for _ in 0..n_contours {
                let pts = i32::from(n_points.u255("nPoints stream")?);
                end_point += pts;
                if end_point > i32::from(u16::MAX) {
                    return Err(bad(format!("glyph {gid} declares more than 65535 points")));
                }
                end_pts.push(end_point as u16);
            }
            let point_count = usize::try_from(end_point + 1).unwrap_or(0);
            let points = decode_triplets(&mut flags_in, &mut glyph_in, point_count, gid)?;
            let instr_len = usize::from(glyph_in.u255("simple instructionLength")?);
            let code = instr_in.take(instr_len, "instruction stream")?;

            let bounds = if have_bbox {
                read_bbox(&mut bbox)?
            } else {
                calc_bounds(&points, gid)?
            };
            out.extend_from_slice(&bounds_bytes(bounds));
            for e in &end_pts {
                out.extend_from_slice(&e.to_be_bytes());
            }
            out.extend_from_slice(&(instr_len as u16).to_be_bytes());
            out.extend_from_slice(code);
            let overlap = bit_set(overlap_bitmap, gid);
            compile_deltas_greedy(&points, overlap, &mut out, gid)?;
            x_mins.push(bounds[0]);
        }
        glyph_data.push(out);
    }

    // Every stream must be exhausted. A decoder that stops one glyph
    // early still produces a font that draws — just not this one.
    for (name, r) in [
        ("nContour", &n_contour),
        ("nPoints", &n_points),
        ("flag", &flags_in),
        ("glyph", &glyph_in),
        ("composite", &composite_in),
        ("instruction", &instr_in),
    ] {
        if r.remaining() != 0 {
            return Err(bad(format!(
                "transformed glyf: {} bytes left unread in the {name} stream",
                r.remaining()
            )));
        }
    }
    if bbox.remaining() != 0 {
        return Err(bad(format!(
            "transformed glyf: {} bytes left unread in the bbox stream",
            bbox.remaining()
        )));
    }

    let (glyf, offsets) = lay_out_glyphs(&glyph_data, index_format, glyf_orig_len)?;
    let mut loca = Vec::with_capacity(loca_orig_len);
    for &off in &offsets {
        if index_format == 0 {
            loca.extend_from_slice(&((off / 2) as u16).to_be_bytes());
        } else {
            loca.extend_from_slice(&(off as u32).to_be_bytes());
        }
    }
    Ok(GlyfRebuild {
        glyf,
        loca,
        x_mins,
        index_format,
    })
}

/// Concatenate the reconstructed glyphs and produce the `loca` offsets.
///
/// The transform records the glyphs and nothing about how the source
/// font spaced them. That spacing is not free — a short `loca` stores
/// offsets halved, so every glyph must begin on an even byte — but
/// within the legal choices it is unrecoverable in principle, and any
/// of them is a correct font.
///
/// The container does, however, state the answer's *total*: the
/// directory's `origLength` for `glyf` is the original table's exact
/// size. So the layout is chosen by fitting that total. Each candidate
/// pads every glyph to `p` bytes and leaves the final glyph's slack to
/// absorb the remainder, which is exactly how a real font is laid out:
/// `loca[numGlyphs]` is the table's length, and the last glyph is the
/// one whose padding the table's end is free to cut short. A candidate
/// is accepted when its total is at most `origLength` and short of it
/// by less than `p` — i.e. when only the last glyph's padding is in
/// question.
///
/// When nothing fits *exactly* the smallest legal padding is used and
/// the reconstruction is simply not byte-identical to the source font.
/// That is a fidelity outcome, not an error: the glyphs, the outlines
/// and the metrics are unchanged, and refusing the font over its
/// padding would turn a cosmetic difference into a failed render.
///
/// A declared length outside the window the glyphs themselves allow —
/// shorter than they are with no padding at all, or longer than they
/// are with every one padded to [`MAX_GLYPH_PADDING`] — is a different
/// thing and *is* refused. See the comment at the check.
fn lay_out_glyphs(
    glyph_data: &[Vec<u8>],
    index_format: u16,
    glyf_orig_len: usize,
) -> Result<(Vec<u8>, Vec<usize>), WoffError> {
    // Offsets with every glyph but the last padded to `pad`; the last
    // glyph's slot is its own length, to be stretched by the caller.
    let layout = |pad: usize| -> Option<(Vec<usize>, usize)> {
        let mut offsets = Vec::with_capacity(glyph_data.len() + 1);
        let mut cur = 0usize;
        let last = glyph_data.len().saturating_sub(1);
        for (i, g) in glyph_data.iter().enumerate() {
            offsets.push(cur);
            let slot = if pad > 1 && i != last {
                g.len().next_multiple_of(pad)
            } else {
                g.len()
            };
            cur = cur.checked_add(slot)?;
        }
        offsets.push(cur);
        // The sentinel is deliberately not checked: it is the table's
        // end, and the caller is free to move it to whatever the
        // container declares (or to round it up), so only the glyph
        // *starts* constrain the choice of padding.
        if index_format == 0
            && offsets[..offsets.len() - 1]
                .iter()
                .any(|o| !o.is_multiple_of(2))
        {
            return None;
        }
        Some((offsets, cur))
    };

    let fits =
        |total: usize, pad: usize| total <= glyf_orig_len && glyf_orig_len - total < pad.max(1);
    let short_loca_ok =
        |total: usize| index_format != 0 || (total <= 0x1_fffe && total.is_multiple_of(2));

    let candidates: Vec<(usize, Vec<usize>, usize)> = PADDINGS
        .into_iter()
        .filter_map(|pad| layout(pad).map(|(offsets, total)| (pad, offsets, total)))
        .collect();

    // --- the check `origLength` was exempt from ---------------------------
    //
    // Every other table is refused when its reconstruction is not
    // exactly the length the directory declares — the module calls that
    // "the cheapest and sharpest check" it has, and `glyf`, the table
    // with by far the most complex transform, had none of it. A
    // container could declare `origLength = 0` or `0xFFFFFFF0` and this
    // decoder would shrug and lay the glyphs out anyway.
    //
    // The exemption exists because the transform does not record the
    // inter-glyph padding, so the declared length is not *derivable*.
    // It is still bounded: the glyphs themselves fix a minimum (no
    // padding at all) and a maximum (every glyph padded to
    // `MAX_GLYPH_PADDING`, plus the slack the table's end is free to
    // absorb), and a declared length outside that window cannot be the
    // length of any `glyf` holding these glyphs.
    //
    // The lower half of the window matters twice over. It is also what
    // stops a transformed `glyf` being a decompression bomb of its own:
    // the sub-streams expand by up to ~2.5x into glyph records, and
    // without `produced <= declared` a container could declare a tiny
    // `origLength` — so passing the directory's ceiling — and still
    // reconstruct hundreds of megabytes.
    let (Some(min_total), Some(max_total)) = (
        candidates.iter().map(|c| c.2).min(),
        candidates.iter().map(|c| c.2).max(),
    ) else {
        return Err(bad(
            "the reconstructed glyphs do not fit a short `loca` at any padding — the \
             container's indexFormat and its glyph data disagree",
        ));
    };
    let max_declared = max_total.saturating_add(MAX_GLYPH_PADDING - 1);
    if glyf_orig_len < min_total || glyf_orig_len > max_declared {
        return Err(bad(format!(
            "the directory declares a {glyf_orig_len}-byte `glyf`, but these glyphs lay out \
             to between {min_total} and {max_declared} bytes at every padding a `glyf` uses"
        )));
    }

    let mut chosen: Option<Vec<usize>> = None;
    let mut fallback: Option<Vec<usize>> = None;
    for (pad, mut offsets, total) in candidates {
        if fallback.is_none() {
            let mut f = offsets.clone();
            // A short `loca` cannot address an odd end, so round the
            // table's own length up rather than the glyphs'. Rounding
            // is checked for the same reason every other length in this
            // module is: `total` is derived from the container, and on
            // wasm32 `next_multiple_of` panics rather than saturating.
            let end = if index_format == 0 {
                let Some(end) = total.checked_next_multiple_of(2) else {
                    continue;
                };
                end
            } else {
                total
            };
            if short_loca_ok(end) {
                *f.last_mut().expect("at least the sentinel") = end;
                fallback = Some(f);
            }
        }
        if fits(total, pad) && short_loca_ok(glyf_orig_len) {
            // Stretch the final slot to the length the container
            // declares — the only place the slack can legally live.
            *offsets.last_mut().expect("at least the sentinel") = glyf_orig_len;
            chosen = Some(offsets);
            break;
        }
    }
    let offsets = chosen.or(fallback).ok_or_else(|| {
        bad(
            "the reconstructed glyphs do not fit a short `loca` at any padding — the \
             container's indexFormat and its glyph data disagree",
        )
    })?;

    // Each glyph's slot runs from its own offset to the next one's, so
    // the padding belongs to the slot rather than to the glyph.
    let total = *offsets.last().expect("at least the sentinel");
    let mut glyf = Vec::with_capacity(total);
    for (i, g) in glyph_data.iter().enumerate() {
        debug_assert_eq!(glyf.len(), offsets[i]);
        glyf.extend_from_slice(g);
        glyf.resize(offsets[i + 1], 0);
    }
    // A font in which every glyph is empty still needs a `glyf` table
    // that readers accept; the single zero byte is what `fontTools`
    // (and OTS, which motivated it) expect.
    if glyf.is_empty() && glyf_orig_len == 1 {
        glyf.push(0);
    }
    Ok((glyf, offsets))
}

/// Walk one composite glyph's component records and return them
/// **verbatim**, plus whether the last component asked for
/// instructions.
///
/// Copying rather than decoding is deliberate: the records are already
/// in their final `glyf` form, and re-encoding them would mean choosing
/// again between the byte and word argument forms and round-tripping
/// every F2Dot14 transform. Neither choice can improve on the bytes
/// that are already there, and both can change them.
fn read_composite_record<'a>(
    r: &mut Reader<'a>,
    gid: usize,
) -> Result<(&'a [u8], bool), WoffError> {
    let start = r.pos;
    let mut have_instructions = false;
    loop {
        let flags = r.u16("composite component flags")?;
        let _glyph_index = r.u16("composite component glyphIndex")?;
        let arg_len = if flags & ARG_1_AND_2_ARE_WORDS != 0 {
            4
        } else {
            2
        };
        r.take(arg_len, "composite component arguments")?;
        let transform_len = if flags & WE_HAVE_A_SCALE != 0 {
            2
        } else if flags & WE_HAVE_AN_X_AND_Y_SCALE != 0 {
            4
        } else if flags & WE_HAVE_A_TWO_BY_TWO != 0 {
            8
        } else {
            0
        };
        r.take(transform_len, "composite component transform")?;
        have_instructions |= flags & WE_HAVE_INSTRUCTIONS != 0;
        if flags & MORE_COMPONENTS == 0 {
            break;
        }
        if r.pos - start > 0x10000 {
            return Err(bad(format!(
                "composite glyph {gid} has a component list longer than any `glyf` table \
                 can hold — the MORE_COMPONENTS chain does not terminate"
            )));
        }
    }
    Ok((&r.data[start..r.pos], have_instructions))
}

/// One point of a reconstructed simple glyph.
struct Point {
    x: i32,
    y: i32,
    on_curve: bool,
}

/// Decode `count` triplet-encoded points, §5.2.
///
/// The flag byte's top bit is the off-curve marker and its low seven
/// bits select one of five delta encodings, each with its own width and
/// its own sign bits. The tables below are the spec's, transcribed —
/// there is no derivation to shorten them into.
fn decode_triplets(
    flags: &mut Reader<'_>,
    glyph: &mut Reader<'_>,
    count: usize,
    gid: usize,
) -> Result<Vec<Point>, WoffError> {
    let with_sign = |flag: u8, base: i32| if flag & 1 != 0 { base } else { -base };
    let mut points = Vec::with_capacity(count.min(glyph.remaining() + 1));
    let (mut x, mut y) = (0i32, 0i32);
    for i in 0..count {
        let raw = flags.u8("flag stream")?;
        let on_curve = raw >> 7 == 0;
        let flag = raw & 0x7f;
        let (dx, dy) = if flag < 10 {
            let b0 = i32::from(glyph.u8("glyph stream (1-byte triplet)")?);
            (0, with_sign(flag, ((i32::from(flag) & 14) << 7) + b0))
        } else if flag < 20 {
            let b0 = i32::from(glyph.u8("glyph stream (1-byte triplet)")?);
            (
                with_sign(flag, (((i32::from(flag) - 10) & 14) << 7) + b0),
                0,
            )
        } else if flag < 84 {
            let b0 = i32::from(flag) - 20;
            let b1 = i32::from(glyph.u8("glyph stream (1-byte triplet)")?);
            (
                with_sign(flag, 1 + (b0 & 0x30) + (b1 >> 4)),
                with_sign(flag >> 1, 1 + ((b0 & 0x0c) << 2) + (b1 & 0x0f)),
            )
        } else if flag < 120 {
            let b0 = i32::from(flag) - 84;
            let t = glyph.take(2, "glyph stream (2-byte triplet)")?;
            (
                with_sign(flag, 1 + ((b0 / 12) << 8) + i32::from(t[0])),
                with_sign(flag >> 1, 1 + (((b0 % 12) >> 2) << 8) + i32::from(t[1])),
            )
        } else if flag < 124 {
            let t = glyph.take(3, "glyph stream (3-byte triplet)")?;
            (
                with_sign(flag, (i32::from(t[0]) << 4) + (i32::from(t[1]) >> 4)),
                with_sign(flag >> 1, ((i32::from(t[1]) & 0x0f) << 8) + i32::from(t[2])),
            )
        } else {
            let t = glyph.take(4, "glyph stream (4-byte triplet)")?;
            (
                with_sign(flag, (i32::from(t[0]) << 8) + i32::from(t[1])),
                with_sign(flag >> 1, (i32::from(t[2]) << 8) + i32::from(t[3])),
            )
        };
        x += dx;
        y += dy;
        if !(-0x8000..0x8000).contains(&x) || !(-0x8000..0x8000).contains(&y) {
            return Err(bad(format!(
                "glyph {gid}, point {i}: the accumulated coordinate ({x}, {y}) does not fit \
                 the 16-bit `glyf` coordinate space"
            )));
        }
        points.push(Point { x, y, on_curve });
    }
    Ok(points)
}

/// Re-encode a simple glyph's points as the TrueType flag / x / y
/// byte-streams, choosing the shortest representation one point at a
/// time and folding runs of equal flags into `REPEAT`.
///
/// This is `fontTools`' `compileDeltasGreedy`, transcribed. Matching it
/// is what makes the reconstruction byte-identical for a face built
/// with `fontTools` — which is every Noto face this repo carries, and
/// most of what a design team will hand over.
fn compile_deltas_greedy(
    points: &[Point],
    overlap_simple: bool,
    out: &mut Vec<u8>,
    gid: usize,
) -> Result<(), WoffError> {
    let mut compressed_flags: Vec<u8> = Vec::with_capacity(points.len());
    let mut xs: Vec<u8> = Vec::new();
    let mut ys: Vec<u8> = Vec::new();
    let mut last_flag: Option<u8> = None;
    let mut repeat: u16 = 0;
    let (mut px, mut py) = (0i32, 0i32);

    for (i, p) in points.iter().enumerate() {
        let dx = p.x - px;
        let dy = p.y - py;
        px = p.x;
        py = p.y;
        let mut flag = u8::from(p.on_curve) * FLAG_ON_CURVE;
        // Apple's rasteriser reads OVERLAP_SIMPLE off the first point's
        // flags, and that is where WOFF2's per-glyph bitmap puts it back.
        if i == 0 && overlap_simple {
            flag |= FLAG_OVERLAP_SIMPLE;
        }
        for (d, bucket, short_bit, same_bit) in [
            (dx, &mut xs, FLAG_X_SHORT, FLAG_X_SAME),
            (dy, &mut ys, FLAG_Y_SHORT, FLAG_Y_SAME),
        ] {
            if d == 0 {
                flag |= same_bit;
            } else if (-255..=255).contains(&d) {
                flag |= short_bit;
                if d > 0 {
                    flag |= same_bit;
                    bucket.push(d as u8);
                } else {
                    bucket.push((-d) as u8);
                }
            } else {
                let v = i16::try_from(d).map_err(|_| {
                    bad(format!(
                        "glyph {gid}, point {i}: the delta {d} does not fit a 16-bit \
                         `glyf` coordinate"
                    ))
                })?;
                bucket.extend_from_slice(&v.to_be_bytes());
            }
        }
        if last_flag == Some(flag) && repeat != 255 {
            repeat += 1;
            if repeat == 1 {
                compressed_flags.push(flag);
            } else {
                let n = compressed_flags.len();
                compressed_flags[n - 2] = flag | FLAG_REPEAT;
                compressed_flags[n - 1] = repeat as u8;
            }
        } else {
            repeat = 0;
            compressed_flags.push(flag);
        }
        last_flag = Some(flag);
    }
    out.extend_from_slice(&compressed_flags);
    out.extend_from_slice(&xs);
    out.extend_from_slice(&ys);
    Ok(())
}

fn read_bbox(r: &mut Reader<'_>) -> Result<[i16; 4], WoffError> {
    Ok([
        r.i16("bbox stream xMin")?,
        r.i16("bbox stream yMin")?,
        r.i16("bbox stream xMax")?,
        r.i16("bbox stream yMax")?,
    ])
}

fn bounds_bytes(b: [i16; 4]) -> [u8; 8] {
    let mut out = [0u8; 8];
    for (i, v) in b.iter().enumerate() {
        out[i * 2..i * 2 + 2].copy_from_slice(&v.to_be_bytes());
    }
    out
}

/// Recompute a simple glyph's bounding box from its points — the case
/// the transform drops the stored box for, precisely because it is
/// recoverable.
fn calc_bounds(points: &[Point], gid: usize) -> Result<[i16; 4], WoffError> {
    if points.is_empty() {
        return Ok([0, 0, 0, 0]);
    }
    let (mut x0, mut y0, mut x1, mut y1) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
    for p in points {
        x0 = x0.min(p.x);
        y0 = y0.min(p.y);
        x1 = x1.max(p.x);
        y1 = y1.max(p.y);
    }
    let fit = |v: i32| {
        i16::try_from(v).map_err(|_| {
            bad(format!(
                "glyph {gid}: the recomputed bounding box value {v} does not fit an i16"
            ))
        })
    };
    Ok([fit(x0)?, fit(y0)?, fit(x1)?, fit(y1)?])
}

/// Rebuild `hmtx` from the transformed table, §5.3.
///
/// The transform's whole trick is that a glyph's left side bearing is
/// usually exactly its `xMin`, so it need not be stored twice. Bit 0
/// clear means the proportional glyphs' `lsb[]` array *is* present, bit
/// 1 clear means the monospaced tail's `leftSideBearing[]` array is;
/// both clear is the untransformed table and therefore not a legal
/// transform at all.
fn reconstruct_hmtx(
    data: &[u8],
    number_of_h_metrics: usize,
    x_mins: &[i16],
) -> Result<Vec<u8>, WoffError> {
    let mut r = Reader::new(data);
    let flags = r.u8("transformed hmtx flags")?;
    if flags & 0b1111_1100 != 0 {
        return Err(bad(
            "transformed hmtx: bits 2-7 of the flags byte are reserved",
        ));
    }
    let has_lsb_array = flags & 1 == 0;
    let has_left_side_bearing_array = flags & 2 == 0;
    if has_lsb_array && has_left_side_bearing_array {
        return Err(bad(
            "transformed hmtx: at least one of bits 0 and 1 must be set — with both arrays \
             present there is nothing the transform elided",
        ));
    }
    let num_glyphs = x_mins.len();
    let n = number_of_h_metrics.min(num_glyphs);
    if n == 0 {
        return Err(bad("transformed hmtx: numberOfHMetrics is 0"));
    }
    let mut advances = Vec::with_capacity(n);
    for _ in 0..n {
        advances.push(r.u16("transformed hmtx advanceWidth")?);
    }
    let mut lsb = Vec::with_capacity(n);
    if has_lsb_array {
        for _ in 0..n {
            lsb.push(r.i16("transformed hmtx lsb")?);
        }
    } else {
        lsb.extend_from_slice(&x_mins[..n]);
    }
    let tail = num_glyphs - n;
    let mut side_bearings = Vec::with_capacity(tail);
    if has_left_side_bearing_array {
        for _ in 0..tail {
            side_bearings.push(r.i16("transformed hmtx leftSideBearing")?);
        }
    } else {
        side_bearings.extend_from_slice(&x_mins[n..]);
    }
    if r.remaining() != 0 {
        return Err(bad(format!(
            "transformed hmtx: {} bytes left over",
            r.remaining()
        )));
    }

    let mut out = Vec::with_capacity(n * 4 + tail * 2);
    for i in 0..n {
        out.extend_from_slice(&advances[i].to_be_bytes());
        out.extend_from_slice(&lsb[i].to_be_bytes());
    }
    for v in &side_bearings {
        out.extend_from_slice(&v.to_be_bytes());
    }
    Ok(out)
}

/// Read every glyph's `xMin` straight off an **untransformed** `glyf`.
///
/// A WOFF2 may carry `glyf` under the null transform and still
/// transform `hmtx`, in which case the side bearings still have to come
/// from the bounding boxes — they are just already in the table.
fn x_mins_from_glyf(glyf: &[u8], loca: &[u8], index_format: u16) -> Result<Vec<i16>, WoffError> {
    let entry = if index_format == 0 { 2 } else { 4 };
    if loca.len() < entry || !loca.len().is_multiple_of(entry) {
        return Err(bad("`loca` length is not a whole number of offsets"));
    }
    let count = loca.len() / entry - 1;
    let offset_at = |i: usize| -> usize {
        let at = i * entry;
        if index_format == 0 {
            usize::from(u16::from_be_bytes([loca[at], loca[at + 1]])) * 2
        } else {
            u32::from_be_bytes([loca[at], loca[at + 1], loca[at + 2], loca[at + 3]]) as usize
        }
    };
    let mut x_mins = Vec::with_capacity(count);
    for i in 0..count {
        let (start, end) = (offset_at(i), offset_at(i + 1));
        if end <= start {
            x_mins.push(0);
            continue;
        }
        x_mins.push(glyph_x_min(glyf, start, i)?);
    }
    Ok(x_mins)
}

/// The `xMin` of the glyph record at `start` — bytes 2..4 of its
/// header — or an error when those four bytes are not inside `glyf`.
///
/// `start` is an attacker-supplied `u32` straight out of `loca`, so the
/// range's end is computed with [`usize::checked_add`] rather than
/// `start + 4`. On a 64-bit host `start + 4` cannot overflow a `u32`
/// offset and the difference is invisible; on **wasm32** `usize` is 32
/// bits, `start >= 0xFFFF_FFFC` overflows, and with `overflow-checks`
/// on — `wasm-pack build --dev`, and any profile that has not turned
/// them off — that is a trap, not the refusal this function's
/// caller promises. `.mine/loca_ovf2.woff2` is 117 bytes and reaches
/// it; a 4 000-mutant sweep seeded with it produced 104 traps, every
/// one from this line.
fn glyph_x_min(glyf: &[u8], start: usize, gid: usize) -> Result<i16, WoffError> {
    let end = start.checked_add(4).ok_or_else(|| {
        bad(format!(
            "glyph {gid}'s `loca` offset overflows the address space"
        ))
    })?;
    let head = glyf
        .get(start..end)
        .ok_or_else(|| bad(format!("glyph {gid}'s `loca` range lies outside `glyf`")))?;
    Ok(i16::from_be_bytes([head[2], head[3]]))
}

/// The OpenType table checksum: the sum of the table's bytes read as
/// big-endian `u32`s, zero-padded to a whole number of words.
fn table_checksum(data: &[u8]) -> u32 {
    let mut sum: u32 = 0;
    let (words, rest) = data.as_chunks::<4>();
    for c in words {
        sum = sum.wrapping_add(u32::from_be_bytes(*c));
    }
    if !rest.is_empty() {
        let mut word = [0u8; 4];
        word[..rest.len()].copy_from_slice(rest);
        sum = sum.wrapping_add(u32::from_be_bytes(word));
    }
    sum
}

/// Write `head.checkSumAdjustment` so the whole file sums to
/// `0xB1B0AFBA`, per the OpenType `head` specification.
///
/// WOFF2 carries no checksums at all, so this is not "keeping" a value
/// — it is the only way the reconstructed font gets a correct one. The
/// field must read zero while the file checksum is taken, which is why
/// the caller zeroes it before the table data is laid down.
///
/// The write is bounded by `head_len`, not by the file. Bounding it by
/// the file is not a bound at all: a container declaring a four-byte
/// `head` put those four bytes at `head_offset + 8`, which is inside
/// whatever table came next — and the directory's stored `checkSum`
/// for *that* table was computed before the write, so the font stayed
/// readable while silently disagreeing with its own directory. A
/// decoder that can hand back a different font than it was given is
/// the one failure this module's framing says must not happen.
fn recompute_checksum_adjustment(file: &mut [u8], head_offset: usize, head_len: usize) {
    if head_len < HEAD_CHECKSUM_ADJUSTMENT_END {
        return;
    }
    let sum = table_checksum(file);
    let adjustment = 0xB1B0_AFBAu32.wrapping_sub(sum);
    let Some(end) = head_offset.checked_add(HEAD_CHECKSUM_ADJUSTMENT_END) else {
        return;
    };
    if let Some(slot) = file.get_mut(head_offset + 8..end) {
        slot.copy_from_slice(&adjustment.to_be_bytes());
    }
}

/// `searchRange` / `entrySelector` / `rangeShift`, the binary-search
/// hints every sfnt table directory carries.
///
/// **On the `u16` truncation, deliberately left alone.** For
/// `numTables >= 4096`, `searchRange` is `2^12 * 16 = 65536` and does
/// not fit the `uint16` the OpenType specification gives it; the cast
/// wraps to 0. That is not this function being sloppy — the *format's*
/// field overflows, there is no defined value to write, and every sfnt
/// writer in existence truncates. The fields are advisory hints for a
/// binary search over the directory, and no reader this engine feeds
/// (`ttf_parser`) consults them; the real directory length is
/// `numTables`. Refusing such a font instead would invent a restriction
/// the format does not have, over a case no real font is within three
/// orders of magnitude of — the largest face this repo ships has 17
/// tables and the largest on a stock macOS install has 24.
fn search_params(num_tables: usize) -> (u16, u16, u16) {
    let entry_selector = usize::BITS - 1 - num_tables.leading_zeros();
    let search_range = (1usize << entry_selector) * 16;
    let range_shift = num_tables * 16 - search_range;
    (
        search_range as u16,
        entry_selector as u16,
        range_shift as u16,
    )
}

/// Lay the reconstructed tables down as a single-face sfnt.
///
/// The directory is sorted by tag, as the OpenType specification
/// requires; the *data* keeps the WOFF2 table directory's order, which
/// is the only physical layout the container encodes.
///
/// The running `cursor` is the one length in this module that is not
/// checked, and it is worth saying why rather than leaving it looking
/// like an oversight: by the time this is called every table's length
/// has been proved equal to its declared `origLength` (or, for `glyf`,
/// bounded by [`lay_out_glyphs`]' layout range), and the sum of those
/// was capped at [`MAX_DECOMPRESSED`] while the directory was read. The
/// padding adds at most three bytes per table over at most 65 535
/// tables. The total therefore cannot leave a 32-bit `usize`.
fn build_sfnt(flavor: u32, tags: &[u32], tables: &mut [Cow<'_, [u8]>]) -> Vec<u8> {
    let n = tags.len();
    let head = tags.iter().position(|&t| t == TAG_HEAD);
    if let Some(i) = head {
        if tables[i].len() >= HEAD_CHECKSUM_ADJUSTMENT_END {
            tables[i].to_mut()[8..HEAD_CHECKSUM_ADJUSTMENT_END].fill(0);
        }
    }

    let dir_start = 12 + n * 16;
    let mut offsets = vec![0usize; n];
    let mut cursor = dir_start;
    for (i, t) in tables.iter().enumerate() {
        offsets[i] = cursor;
        cursor += t.len().next_multiple_of(4);
    }

    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by_key(|&i| tags[i]);
    let (search_range, entry_selector, range_shift) = search_params(n);

    let mut out = Vec::with_capacity(cursor);
    out.extend_from_slice(&flavor.to_be_bytes());
    out.extend_from_slice(&(n as u16).to_be_bytes());
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_selector.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());
    for &i in &order {
        out.extend_from_slice(&tags[i].to_be_bytes());
        out.extend_from_slice(&table_checksum(&tables[i]).to_be_bytes());
        out.extend_from_slice(&(offsets[i] as u32).to_be_bytes());
        out.extend_from_slice(&(tables[i].len() as u32).to_be_bytes());
    }
    debug_assert_eq!(out.len(), dir_start);
    for t in tables.iter() {
        out.extend_from_slice(t);
        out.resize(out.len().next_multiple_of(4), 0);
    }
    if let Some(i) = head {
        recompute_checksum_adjustment(&mut out, offsets[i], tables[i].len());
    }
    out
}

/// Lay the reconstructed tables down as a `ttcf` collection.
///
/// Faces share table data — that is what a collection is for, and the
/// WOFF2 collection directory says exactly which entries each face
/// uses. `head.checkSumAdjustment` is left as the container stored it
/// here rather than recomputed: a collection has one file and several
/// `head` tables, and the OpenType algorithm has no defined answer for
/// that.
fn build_collection(
    fonts: &[CollectionFont],
    tags: &[u32],
    tables: &[Cow<'_, [u8]>],
) -> Result<Vec<u8>, WoffError> {
    let header_len = 12 + fonts.len() * 4;
    let mut dir_offsets = Vec::with_capacity(fonts.len());
    let mut cursor = header_len;
    for f in fonts {
        dir_offsets.push(cursor);
        cursor = cursor
            .checked_add(12 + f.indices.len() * 16)
            .ok_or_else(|| bad("the collection's directories overflow the addressable size"))?;
    }
    let mut table_offsets = vec![0usize; tables.len()];
    for (i, t) in tables.iter().enumerate() {
        table_offsets[i] = cursor;
        cursor = cursor
            .checked_add(t.len().next_multiple_of(4))
            .ok_or_else(|| bad("the collection's tables overflow the addressable size"))?;
    }

    let mut out = Vec::with_capacity(cursor);
    out.extend_from_slice(b"ttcf");
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    out.extend_from_slice(&(fonts.len() as u32).to_be_bytes());
    for &o in &dir_offsets {
        out.extend_from_slice(&(o as u32).to_be_bytes());
    }
    for f in fonts {
        let mut order = f.indices.clone();
        order.sort_by_key(|&i| tags[i]);
        let (search_range, entry_selector, range_shift) = search_params(order.len());
        out.extend_from_slice(&f.flavor.to_be_bytes());
        out.extend_from_slice(&(order.len() as u16).to_be_bytes());
        out.extend_from_slice(&search_range.to_be_bytes());
        out.extend_from_slice(&entry_selector.to_be_bytes());
        out.extend_from_slice(&range_shift.to_be_bytes());
        for &i in &order {
            out.extend_from_slice(&tags[i].to_be_bytes());
            out.extend_from_slice(&table_checksum(&tables[i]).to_be_bytes());
            out.extend_from_slice(&(table_offsets[i] as u32).to_be_bytes());
            out.extend_from_slice(&(tables[i].len() as u32).to_be_bytes());
        }
    }
    for t in tables {
        out.extend_from_slice(t);
        out.resize(out.len().next_multiple_of(4), 0);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_woff2::{encode_woff2, Woff2Options};

    fn face() -> Vec<u8> {
        crate::cache::HEBREW_FONT_BYTES.to_vec()
    }

    fn container() -> Vec<u8> {
        encode_woff2(&face(), Woff2Options::fully_transformed())
    }

    /// One hand-written table-directory entry: `(tag, transformVersion,
    /// origLength, transformLength)`. `transform_length` is `None` for
    /// an untransformed table, where the directory carries only one
    /// length.
    struct DirEntry(&'static [u8; 4], u8, u32, Option<u32>);

    /// Assemble a WOFF2 around a directory and a stream written by
    /// hand.
    ///
    /// `encode_woff2` deliberately cannot produce a *lying* container —
    /// it derives every length from a real face — so the hostile cases
    /// need a builder that will write whatever it is told to. Nothing
    /// binary is committed: the bytes are still a pure function of the
    /// arguments in the test that calls this.
    fn hostile_container(flavor: u32, dir: &[DirEntry], stream: &[u8]) -> Vec<u8> {
        fn base128(out: &mut Vec<u8>, value: u32) {
            let mut size = 1;
            while size < 5 && value >= 1 << (7 * size) {
                size += 1;
            }
            for i in (0..size).rev() {
                let mut byte = ((value >> (7 * i)) & 0x7f) as u8;
                if i > 0 {
                    byte |= 0x80;
                }
                out.push(byte);
            }
        }
        let mut directory = Vec::new();
        for DirEntry(tag, version, orig, transform_length) in dir {
            let index = KNOWN_TAGS
                .iter()
                .position(|t| t == tag)
                .expect("a known tag") as u8;
            directory.push(index | (version << 6));
            base128(&mut directory, *orig);
            if let Some(n) = transform_length {
                base128(&mut directory, *n);
            }
        }
        let compressed = crate::test_woff2::brotli_stored_for_test(stream);
        let total = 48 + directory.len() + compressed.len();
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(b"wOF2");
        out.extend_from_slice(&flavor.to_be_bytes());
        out.extend_from_slice(&(total as u32).to_be_bytes());
        out.extend_from_slice(&(dir.len() as u16).to_be_bytes());
        out.extend_from_slice(&0u16.to_be_bytes()); // reserved
        out.extend_from_slice(&0u32.to_be_bytes()); // totalSfntSize (advisory)
        out.extend_from_slice(&(compressed.len() as u32).to_be_bytes());
        out.extend_from_slice(&1u16.to_be_bytes()); // majorVersion
        out.extend_from_slice(&0u16.to_be_bytes()); // minorVersion
        for _ in 0..5 {
            out.extend_from_slice(&0u32.to_be_bytes()); // meta / private
        }
        debug_assert_eq!(out.len(), 48);
        out.extend_from_slice(&directory);
        out.extend_from_slice(&compressed);
        out
    }

    /// Does this refusal name WOFF2?
    ///
    /// The container is asserted through the message rather than a
    /// variant: one `WoffError::MalformedWoff` serves both WOFF
    /// containers (the enum is exhaustive-matchable, so a second
    /// variant is a breaking change), and the message is where the
    /// distinction lives. This keeps the assertion exactly as strong as
    /// the variant match it replaced — a refusal that forgot to say
    /// WOFF2 still fails here.
    fn is_woff2_refusal(err: &WoffError) -> bool {
        matches!(err, WoffError::MalformedWoff(m) if m.starts_with("malformed WOFF2 container:"))
    }

    fn refusal(bytes: &[u8], label: &str) -> String {
        match decode_woff2(bytes) {
            Ok(v) => panic!("{label} must be refused; it decoded to {} bytes", v.len()),
            Err(e) if is_woff2_refusal(&e) => e.to_string(),
            Err(e) => panic!("{label}: expected a malformed-WOFF2 error, got {e:?}"),
        }
    }

    /// A WOFF2 directory is a few hundred bytes able to promise any
    /// number of decompressed ones, so the ceiling has to be enforced
    /// against the *declared* lengths, before a byte of brotli is
    /// asked for. `.mine/bomb.woff2` — 895 bytes declaring a 512 MiB
    /// `cmap` — peaked at 1.44 GB of RSS against this decoder before
    /// the ceiling came down to 256 MiB and the redundant `raw ->
    /// tables` copy went away.
    ///
    /// Both halves matter and are pinned separately: `stream_length`
    /// bounds the brotli sink, and `origLength` — which for a
    /// transformed table is a *different and larger* number the old
    /// check never looked at — bounds the sfnt that comes out.
    #[test]
    fn a_directory_declaring_more_than_the_ceiling_is_refused_before_brotli_runs() {
        // The largest face on a stock macOS install is 183.2 MiB, so
        // the ceiling has to clear that and nothing like 512 MiB.
        assert!(
            (192_123_488..=256 * 1024 * 1024).contains(&MAX_DECOMPRESSED),
            "the ceiling must admit the largest real face (183.2 MiB) without leaving \
             room for a bomb; it is {MAX_DECOMPRESSED}",
        );

        // An *untransformed* table over the ceiling. The stream here is
        // empty: reaching the brotli decompressor at all would produce
        // a length-mismatch message instead, which is the pre-fix
        // behaviour this pins against.
        let over = (MAX_DECOMPRESSED + 1) as u32;
        let untransformed =
            hostile_container(0x0001_0000, &[DirEntry(b"cmap", 0, over, None)], &[]);
        let msg = refusal(&untransformed, "an untransformed table over the ceiling");
        assert!(
            msg.contains(&MAX_DECOMPRESSED.to_string()),
            "the refusal must name the ceiling it enforced, not the stream it never read: {msg}",
        );

        // A *transformed* table whose stream bytes are tiny and whose
        // `origLength` is enormous. Before this fix the directory cap
        // only ever saw `transformLength`, so the entry sailed through
        // it: the ceiling was measured against 5 bytes.
        let transformed = hostile_container(
            0x0001_0000,
            &[DirEntry(b"hmtx", 1, 0xFFFF_FFF0, Some(5))],
            &[0, 0, 0, 0, 0],
        );
        let msg = refusal(
            &transformed,
            "a transformed table declaring a 4 GiB original",
        );
        assert!(
            msg.contains(&MAX_DECOMPRESSED.to_string()),
            "a transformed table's `origLength` must be measured against the ceiling too, \
             and the refusal must say so: {msg}",
        );

        // …and the ceiling is a *sum*, not a per-table limit: a
        // directory of individually-innocent entries must not add up
        // past it either.
        let each = (MAX_DECOMPRESSED / 3 + 1) as u32;
        let split = hostile_container(
            0x0001_0000,
            &[
                DirEntry(b"cmap", 0, each, None),
                DirEntry(b"name", 0, each, None),
                DirEntry(b"post", 0, each, None),
            ],
            &[],
        );
        let msg = refusal(&split, "three tables summing past the ceiling");
        assert!(
            msg.contains(&MAX_DECOMPRESSED.to_string()),
            "the ceiling must be enforced against the running sum: {msg}",
        );
    }

    /// A transformed `glyf` payload for a font of `num_glyphs` empty
    /// glyphs, with each glyph's bounding-box bit set to `bbox_bits`.
    ///
    /// Hand-written because no encoder produces it: an empty glyph has
    /// no bounding box, so nothing legitimate ever sets the bit.
    fn all_empty_glyf(num_glyphs: u16, bbox_bits: bool) -> Vec<u8> {
        let n = usize::from(num_glyphs);
        let n_contour = vec![0u8; n * 2];
        let mut bbox = vec![0u8; n.div_ceil(32) * 4];
        if bbox_bits {
            for gid in 0..n {
                bbox[gid >> 3] |= 0x80 >> (gid & 7);
            }
        }
        let streams = [
            n_contour,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            bbox,
            Vec::new(),
        ];
        let mut out = Vec::new();
        out.extend_from_slice(&0u16.to_be_bytes()); // reserved
        out.extend_from_slice(&0u16.to_be_bytes()); // optionFlags
        out.extend_from_slice(&num_glyphs.to_be_bytes());
        out.extend_from_slice(&0u16.to_be_bytes()); // indexFormat: short
        for st in &streams {
            out.extend_from_slice(&(st.len() as u32).to_be_bytes());
        }
        for st in &streams {
            out.extend_from_slice(st);
        }
        out
    }

    /// A copy of `font` whose `maxp.numGlyphs` says `n`.
    fn with_maxp_num_glyphs(font: &[u8], n: u16) -> Vec<u8> {
        let mut out = font.to_vec();
        let num_tables = usize::from(u16::from_be_bytes([out[4], out[5]]));
        for i in 0..num_tables {
            let rec = 12 + i * 16;
            if &out[rec..rec + 4] == b"maxp" {
                let off =
                    u32::from_be_bytes(out[rec + 8..rec + 12].try_into().expect("offset")) as usize;
                out[off + 4..off + 6].copy_from_slice(&n.to_be_bytes());
                return out;
            }
        }
        panic!("the face has no `maxp`");
    }

    /// The laxnesses a reference decoder refuses and this one waved
    /// through. None is a memory-safety problem; each is a container
    /// whose meaning the format does not define being turned into a
    /// font anyway, silently — which is the failure this module is
    /// framed against.
    #[test]
    fn the_undefined_corners_of_the_format_are_refused_rather_than_guessed_at() {
        // 1. `loca` transform versions 1 and 2 are undefined: version 0
        //    is the transform and version 3 the null transform. `glyf`
        //    was already refused on this rule and `loca` was not, so an
        //    undefined version meant rebuilding `loca` from `glyf` and
        //    handing back a plausible-looking font for a container with
        //    no defined meaning.
        let payload = all_empty_glyf(4, false);
        let with_loca_version = |version: u8| {
            hostile_container(
                0x0001_0000,
                &[
                    DirEntry(b"glyf", 0, 1, Some(payload.len() as u32)),
                    DirEntry(b"loca", version, 10, Some(0)),
                ],
                &payload,
            )
        };
        // The control: version 0 is the transform, and this container
        // decodes — so the refusals below are about the version and not
        // about the container being malformed some other way.
        decode_woff2(&with_loca_version(0)).expect("`loca` transform version 0 is the transform");
        for version in [1u8, 2] {
            let msg = refusal(
                &with_loca_version(version),
                &format!("`loca` transform version {version}"),
            );
            assert!(
                msg.contains("undefined"),
                "the refusal must name the undefined version: {msg}",
            );
        }

        // 2. Two entries under one tag is not a table directory. Which
        //    one wins is reader-dependent — `ttf_parser` takes the
        //    first, `fontTools` the last — so a duplicate is a font
        //    that reads differently depending on who reads it.
        let msg = refusal(
            &hostile_container(
                0x0001_0000,
                &[
                    DirEntry(b"head", 0, 12, None),
                    DirEntry(b"name", 0, 4, None),
                    DirEntry(b"name", 0, 4, None),
                ],
                &[0u8; 20],
            ),
            "a duplicated `name` entry",
        );
        assert!(
            msg.contains("twice"),
            "the refusal must say the tag appears twice: {msg}",
        );
        // A `ttcf`'s directory is the exception and stays open: it is a
        // shared *pool*, and two faces each carrying their own `GDEF`
        // is what a collection is for.
        // `gh62_a_woff2_collection_reconstructs_every_face` builds one
        // whose pool holds every tag twice and must keep decoding.

        // 3. `maxp.numGlyphs` and the transformed `glyf` header's
        //    `numGlyphs` are two statements of one number and the
        //    format never says they must agree. When they do not, the
        //    rebuilt `loca` is sized from one and every consumer's
        //    glyph arrays from the other.
        let honest = face();
        for lie in [3u16, 150, 152, 0xffff] {
            let msg = refusal(
                &encode_woff2(
                    &with_maxp_num_glyphs(&honest, lie),
                    Woff2Options::transformed(),
                ),
                &format!("a `maxp` declaring {lie} glyphs"),
            );
            assert!(
                msg.contains("glyphs"),
                "the refusal must name the two glyph counts: {msg}",
            );
        }

        // 4. An empty glyph has no bounding box, so §5.1 requires its
        //    bit to be clear. Leaving that to the "bytes left unread"
        //    check at the end only catches it when the streams happen
        //    not to balance — a container that set the bit *and* padded
        //    the bbox stream would have slipped through with a box
        //    silently consumed by the wrong glyph.
        let empty_font = |bbox_bits: bool| {
            let payload = all_empty_glyf(4, bbox_bits);
            hostile_container(
                0x0001_0000,
                &[
                    DirEntry(b"glyf", 0, 1, Some(payload.len() as u32)),
                    DirEntry(b"loca", 0, 10, Some(0)),
                ],
                &payload,
            )
        };
        // The control first: with the bits clear this is a legal, if
        // empty, font, so the refusal below is about the bits.
        decode_woff2(&empty_font(false)).expect("a font of empty glyphs is legal");
        let msg = refusal(&empty_font(true), "an empty glyph claiming a bounding box");
        assert!(
            msg.contains("empty"),
            "the refusal must name the empty glyph: {msg}",
        );
    }

    /// Rewrite one table's `origLength` in a real container's
    /// directory, leaving the brotli payload alone.
    ///
    /// `encode_woff2` cannot produce this: it derives every length from
    /// a real face, which is what makes it useful everywhere else and
    /// useless here. Rewriting the directory of a container it *did*
    /// produce gives a font that is honest in every respect but the one
    /// under test.
    fn with_orig_length(container: &[u8], want: &[u8; 4], new_len: u32) -> Vec<u8> {
        fn read_base128(bytes: &[u8], at: &mut usize) -> u32 {
            let mut accum = 0u32;
            loop {
                let byte = bytes[*at];
                *at += 1;
                accum = (accum << 7) | u32::from(byte & 0x7f);
                if byte & 0x80 == 0 {
                    return accum;
                }
            }
        }
        fn write_base128(out: &mut Vec<u8>, value: u32) {
            let mut size = 1;
            while size < 5 && value >= 1 << (7 * size) {
                size += 1;
            }
            for i in (0..size).rev() {
                let mut byte = ((value >> (7 * i)) & 0x7f) as u8;
                if i > 0 {
                    byte |= 0x80;
                }
                out.push(byte);
            }
        }

        let num_tables = usize::from(u16::from_be_bytes([container[12], container[13]]));
        let mut at = WOFF2_HEADER_LEN;
        let mut directory = Vec::new();
        for _ in 0..num_tables {
            let flags = container[at];
            at += 1;
            directory.push(flags);
            let index = flags & 0x3f;
            let tag = if index == 0x3f {
                let t = u32::from_be_bytes(container[at..at + 4].try_into().expect("tag"));
                directory.extend_from_slice(&container[at..at + 4]);
                at += 4;
                t
            } else {
                u32::from_be_bytes(*KNOWN_TAGS[index as usize])
            };
            let orig = read_base128(container, &mut at);
            let hit = tag == u32::from_be_bytes(*want);
            write_base128(&mut directory, if hit { new_len } else { orig });
            if is_transformed(tag, flags >> 6) {
                let transform_length = read_base128(container, &mut at);
                write_base128(&mut directory, transform_length);
            }
        }
        let mut out = container[..WOFF2_HEADER_LEN].to_vec();
        out.extend_from_slice(&directory);
        out.extend_from_slice(&container[at..]);
        let total = out.len() as u32;
        out[8..12].copy_from_slice(&total.to_be_bytes());
        out
    }

    /// A transformed `glyf` was the one table whose declared
    /// `origLength` was never checked against what came out of the
    /// reconstruction — so `origLength = 0` and `origLength =
    /// 0xFFFFFFF0` both decoded happily.
    ///
    /// The exemption is real (the transform does not record the
    /// inter-glyph padding, so the length is not derivable), but it is
    /// not unbounded: the glyphs fix a minimum at no padding and a
    /// maximum at four-byte padding, and a declared length outside that
    /// window is not the length of any `glyf` holding these glyphs.
    #[test]
    fn a_transformed_glyfs_declared_length_is_bounded_by_the_glyphs_it_holds() {
        let woff2 = encode_woff2(&face(), Woff2Options::transformed());
        let truth = {
            let sfnt = decode_woff2(&woff2).expect("the honest container decodes");
            let n = usize::from(u16::from_be_bytes([sfnt[4], sfnt[5]]));
            (0..n)
                .map(|i| 12 + i * 16)
                .find(|&rec| sfnt[rec..rec + 4] == *b"glyf")
                .map(|rec| u32::from_be_bytes(sfnt[rec + 12..rec + 16].try_into().expect("length")))
                .expect("the face has a `glyf`")
        };

        // The control: rewriting the directory without changing the
        // value must leave the font byte-identical, or the rest of this
        // test is measuring the rewriter.
        assert_eq!(
            decode_woff2(&with_orig_length(&woff2, b"glyf", truth)).expect("decodes"),
            decode_woff2(&woff2).expect("decodes"),
            "rewriting `origLength` to what it already was must change nothing",
        );

        for (label, declared) in [
            ("zero", 0u32),
            ("one", 1),
            ("half the truth", truth / 2),
            ("twice the truth", truth * 2),
            ("a megabyte", 1024 * 1024),
        ] {
            let msg = refusal(
                &with_orig_length(&woff2, b"glyf", declared),
                &format!("a transformed `glyf` declaring {label}"),
            );
            assert!(
                msg.contains("lay out"),
                "the refusal must say the declared length is outside the layout window: {msg}",
            );
        }
        // `0xFFFFFFF0` is refused too, but by the directory's ceiling
        // before the glyphs are ever decoded — the two checks stack, and
        // this is the one that costs nothing.
        let msg = refusal(
            &with_orig_length(&woff2, b"glyf", 0xFFFF_FFF0),
            "a transformed `glyf` declaring 0xFFFFFFF0",
        );
        assert!(
            msg.contains(&MAX_DECOMPRESSED.to_string()),
            "a 4 GiB `origLength` must not survive the directory: {msg}",
        );

        // The window is an interval, so its edges can be found by
        // bisection — and finding them is what proves the check is a
        // *bound* rather than a handful of rejected constants.
        let accepts = |n: u32| decode_woff2(&with_orig_length(&woff2, b"glyf", n)).is_ok();
        let bisect = |mut no: u32, mut yes: u32| {
            while no.abs_diff(yes) > 1 {
                let mid = no / 2 + yes / 2 + (no % 2 + yes % 2) / 2;
                if accepts(mid) {
                    yes = mid;
                } else {
                    no = mid;
                }
            }
            yes
        };
        let lowest = bisect(0, truth);
        let highest = bisect(truth * 2, truth);
        assert!(
            lowest > 0 && highest >= truth && lowest <= truth,
            "the accepted window [{lowest}, {highest}] must be bounded on both sides and \
             contain the truthful {truth}",
        );
        assert!(
            highest - lowest < truth / 4,
            "the accepted window [{lowest}, {highest}] is {} bytes wide for a {truth}-byte \
             `glyf` — that is not a bound, it is a shrug",
            highest - lowest,
        );
        // The glyphs pad to four bytes in this face, so the truthful
        // length sits at the top of the window; the width below it is
        // the padding the transform did not record.
        assert!(
            highest - truth < MAX_GLYPH_PADDING as u32,
            "nothing above the widest padding may be accepted: window ends at {highest}, \
             truth is {truth}",
        );
    }

    /// Every table's stored `checkSum` in the emitted directory must
    /// describe the bytes that table actually holds.
    ///
    /// This is the invariant a short `head` broke: the directory is
    /// written first, and `recompute_checksum_adjustment` then wrote
    /// four bytes at `head_offset + 8` bounded only by the file — so
    /// with a four-byte `head` those bytes landed in the *next* table,
    /// whose `checkSum` had already been computed and stored. The font
    /// still parsed. It was simply a different font from the one the
    /// container carried, with a directory that no longer described it,
    /// which is the one outcome this module says must not happen.
    fn assert_directory_checksums_describe_the_tables(sfnt: &[u8], label: &str) {
        let n = usize::from(u16::from_be_bytes([sfnt[4], sfnt[5]]));
        for i in 0..n {
            let rec = 12 + i * 16;
            let tag = u32::from_be_bytes(sfnt[rec..rec + 4].try_into().expect("tag"));
            let stored = u32::from_be_bytes(sfnt[rec + 4..rec + 8].try_into().expect("checkSum"));
            let off =
                u32::from_be_bytes(sfnt[rec + 8..rec + 12].try_into().expect("offset")) as usize;
            let len =
                u32::from_be_bytes(sfnt[rec + 12..rec + 16].try_into().expect("length")) as usize;
            let mut data = sfnt[off..off + len].to_vec();
            // `head`'s own checksum is taken with checkSumAdjustment
            // zeroed, per the OpenType specification.
            if tag == TAG_HEAD && data.len() >= HEAD_CHECKSUM_ADJUSTMENT_END {
                data[8..HEAD_CHECKSUM_ADJUSTMENT_END].fill(0);
            }
            assert_eq!(
                table_checksum(&data),
                stored,
                "{label}: the directory's checkSum for `{}` does not describe its bytes",
                tag_name(tag),
            );
        }
    }

    /// A `head` too short to hold `checkSumAdjustment` must be refused,
    /// not written past.
    ///
    /// `.mine/shorthead.woff2` is this shape — a four-byte `head`
    /// followed by a sixteen-byte `name` — and against the pre-fix
    /// decoder it produced a 64-byte font in which four bytes of `name`
    /// had been overwritten with the checksum adjustment and `name`'s
    /// stored `checkSum` no longer matched. It decoded; it was just not
    /// the font it claimed to be.
    #[test]
    fn a_head_too_short_for_the_checksum_field_is_refused_not_written_past() {
        let mut stream = Vec::new();
        stream.extend_from_slice(&[0xAA; 4]); // head
        stream.extend_from_slice(&[0x5A; 16]); // name
        let bytes = hostile_container(
            0x0001_0000,
            &[
                DirEntry(b"head", 0, 4, None),
                DirEntry(b"name", 0, 16, None),
            ],
            &stream,
        );
        let msg = refusal(&bytes, "a four-byte `head`");
        assert!(
            msg.contains("checkSumAdjustment"),
            "the refusal must name the field that does not fit: {msg}",
        );

        // Twelve bytes is the shortest `head` the write fits inside, so
        // it must be accepted — and the write must stay inside it.
        let mut stream = Vec::new();
        stream.extend_from_slice(&[0xAA; 12]); // head
        stream.extend_from_slice(&[0x5A; 16]); // name
        let bytes = hostile_container(
            0x0001_0000,
            &[
                DirEntry(b"head", 0, 12, None),
                DirEntry(b"name", 0, 16, None),
            ],
            &stream,
        );
        let sfnt = decode_woff2(&bytes).expect("a twelve-byte `head` is long enough");
        let name_at = sfnt
            .windows(16)
            .position(|w| w == [0x5Au8; 16])
            .expect("`name` must survive verbatim");
        assert!(name_at > 0, "`name` must not have been overwritten");
        assert_directory_checksums_describe_the_tables(&sfnt, "a twelve-byte `head`");
    }

    /// The same invariant over a real face, in every transform variant
    /// — the checksums the decoder writes have to describe the tables
    /// it wrote, always, not just when nothing overflowed.
    #[test]
    fn the_emitted_directory_checksums_describe_the_reconstructed_tables() {
        for (label, options) in [
            ("null", Woff2Options::null()),
            ("glyf", Woff2Options::transformed()),
            ("glyf+hmtx", Woff2Options::fully_transformed()),
        ] {
            let sfnt = decode_woff2(&encode_woff2(&face(), options)).expect("decode");
            assert_directory_checksums_describe_the_tables(&sfnt, label);
        }
    }

    /// A `loca` offset is an attacker-supplied `u32`, and the four
    /// bytes of glyph header it points at are addressed as
    /// `start..start + 4`.
    ///
    /// On a 64-bit host that sum cannot overflow, which is exactly why
    /// this test calls the helper directly rather than going through a
    /// container: on **wasm32** `usize` is 32 bits and `start >=
    /// 0xFFFF_FFFC` overflows, and with `overflow-checks` on that is a
    /// `RuntimeError: unreachable` — not the refusal that
    /// `decode_woff2`'s doc block promises for every malformed input.
    /// `cargo test` runs with overflow checks on, so the pre-fix
    /// `start + 4` panics here on every host.
    #[test]
    fn a_loca_offset_at_the_top_of_the_address_space_is_an_error_not_an_overflow() {
        for start in [usize::MAX, usize::MAX - 1, usize::MAX - 3] {
            let err = glyph_x_min(&[0u8; 32], start, 7)
                .err()
                .unwrap_or_else(|| panic!("a `loca` offset of {start} must be refused"));
            assert!(
                is_woff2_refusal(&err),
                "expected a malformed-WOFF2 error, got {err:?}",
            );
        }
        // …and the honest case still reads the right two bytes.
        let glyf = [0x00, 0x01, 0x12, 0x34, 0xff, 0xff];
        assert_eq!(glyph_x_min(&glyf, 0, 0).expect("in range"), 0x1234);
        assert!(glyph_x_min(&glyf, 3, 0).is_err(), "3..7 is past the end");
    }

    /// The same hazard from the outside: a container whose `hmtx` is
    /// transformed and whose `glyf` is not sends every `loca` offset
    /// through `glyph_x_min`. This is `.mine/loca_ovf2.woff2`'s shape,
    /// rebuilt from arguments rather than committed as a binary.
    #[test]
    fn an_untransformed_glyf_with_a_top_of_range_loca_is_refused() {
        let mut stream = Vec::new();
        let mut head = vec![0u8; 54];
        head[50..52].copy_from_slice(&1u16.to_be_bytes()); // long `loca`
        stream.extend_from_slice(&head);
        let mut hhea = vec![0u8; 36];
        hhea[34..36].copy_from_slice(&1u16.to_be_bytes()); // numberOfHMetrics
        stream.extend_from_slice(&hhea);
        stream.extend_from_slice(&[0u8; 32]); // maxp
        stream.extend_from_slice(&[0u8; 16]); // glyf
        for off in [0xFFFF_FFFCu32, 0xFFFF_FFFF, 0xFFFF_FFFF] {
            stream.extend_from_slice(&off.to_be_bytes()); // loca
        }
        // transformed `hmtx`: flags bit 0 set (the `lsb[]` array is the
        // elided one, so the side bearings come from those `loca`
        // offsets), one advance, one tail side bearing.
        stream.extend_from_slice(&[0b01, 0x02, 0x00, 0x00, 0x00]);

        let bytes = hostile_container(
            0x0001_0000,
            &[
                DirEntry(b"head", 0, 54, None),
                DirEntry(b"hhea", 0, 36, None),
                DirEntry(b"maxp", 0, 32, None),
                DirEntry(b"glyf", 3, 16, None),
                DirEntry(b"loca", 3, 12, None),
                DirEntry(b"hmtx", 1, 6, Some(5)),
            ],
            &stream,
        );
        let msg = refusal(&bytes, "a `loca` offset at the top of the u32 range");
        assert!(
            msg.contains("`loca`"),
            "the refusal must name the `loca` range that failed: {msg}",
        );
    }

    #[test]
    fn a_woff2_sniffs_as_one_and_reconstructs_the_face() {
        let ttf = face();
        let woff2 = container();
        assert_eq!(crate::sniff(&woff2), crate::FontContainer::Woff2);
        assert_eq!(decode_woff2(&woff2).expect("reconstructs"), ttf);
    }

    /// `to_sfnt` is the seam every registration door goes through, so
    /// the container has to be invisible there: the bytes that come out
    /// of it for a WOFF2 are the same bytes it returns for the sfnt
    /// itself.
    #[test]
    fn to_sfnt_routes_woff2_at_the_decoder() {
        let ttf = face();
        assert_eq!(
            crate::to_sfnt(container()).expect("to_sfnt must reconstruct a WOFF2"),
            crate::to_sfnt(ttf.clone()).expect("an sfnt passes through"),
        );
        assert_eq!(crate::to_sfnt(container()).expect("reconstructs"), ttf);
    }

    /// Malformed input is an error, never a panic. This is an
    /// untrusted-input path: the bytes come from `@font-face`, from a
    /// caller's font directory, or from a JS `registerFont` call.
    #[test]
    fn malformed_containers_are_errors_not_panics() {
        let good = container();
        let cases: Vec<(&str, Vec<u8>)> = vec![
            ("empty", Vec::new()),
            ("signature only", b"wOF2".to_vec()),
            ("truncated header", good[..40].to_vec()),
            ("wrong signature", {
                let mut v = good.clone();
                v[3] = b'1';
                v
            }),
            ("lying length", {
                let mut v = good.clone();
                v[8..12].copy_from_slice(&0xdead_beefu32.to_be_bytes());
                v
            }),
            ("zero tables", {
                let mut v = good.clone();
                v[12..14].copy_from_slice(&0u16.to_be_bytes());
                v
            }),
            ("absurd numTables", {
                let mut v = good.clone();
                v[12..14].copy_from_slice(&0xffffu16.to_be_bytes());
                v
            }),
            ("absurd totalCompressedSize", {
                let mut v = good.clone();
                v[20..24].copy_from_slice(&0xffff_ffffu32.to_be_bytes());
                v
            }),
            ("truncated brotli stream", {
                let mut v = good.clone();
                v.truncate(v.len() - 64);
                let n = v.len() as u32;
                v[8..12].copy_from_slice(&n.to_be_bytes());
                v
            }),
            ("brotli stream replaced by zeroes", {
                let mut v = good.clone();
                let n = v.len();
                v[n - 200..].fill(0);
                v
            }),
        ];
        for (label, bytes) in cases {
            let err = decode_woff2(&bytes)
                .err()
                .unwrap_or_else(|| panic!("{label} must be refused"));
            assert!(
                is_woff2_refusal(&err),
                "{label}: expected a malformed-WOFF2 error, got {err:?}",
            );
        }
    }

    /// Truncating a real container anywhere must produce an error, not
    /// a panic and not a hang. Every offset in the format is derived
    /// from a length that a truncation invalidates, so this walks the
    /// whole bounds-checking surface in one loop.
    #[test]
    fn every_truncation_of_a_real_container_is_refused_without_panicking() {
        let good = container();
        let mut refused = 0usize;
        for cut in (0..good.len()).step_by(97) {
            let mut bytes = good[..cut].to_vec();
            // Keep `length` honest so the truncation is tested rather
            // than the length check.
            if bytes.len() >= 12 {
                let n = bytes.len() as u32;
                bytes[8..12].copy_from_slice(&n.to_be_bytes());
            }
            assert!(
                decode_woff2(&bytes).is_err(),
                "a container truncated to {cut} bytes must not decode",
            );
            refused += 1;
        }
        assert!(refused > 50, "the truncation sweep barely ran ({refused})");
    }

    /// Single-byte corruption anywhere in the header, the directory or
    /// the transformed streams must be an error or a different font —
    /// never a panic.
    #[test]
    fn corrupting_any_byte_never_panics() {
        let good = container();
        for at in (0..good.len()).step_by(53) {
            for xor in [0x01u8, 0x80, 0xff] {
                let mut bytes = good.clone();
                bytes[at] ^= xor;
                // Whatever comes back, it must not be a panic.
                let _ = decode_woff2(&bytes);
            }
        }
    }

    /// A composite glyph whose `MORE_COMPONENTS` chain never ends must
    /// be refused rather than walked forever.
    #[test]
    fn a_non_terminating_composite_chain_is_refused() {
        // A component record with MORE_COMPONENTS set, repeated: the
        // reader must stop at the stream's end, not spin.
        let mut stream = Vec::new();
        for _ in 0..64 {
            stream.extend_from_slice(&(MORE_COMPONENTS).to_be_bytes()); // flags
            stream.extend_from_slice(&1u16.to_be_bytes()); // glyphIndex
            stream.extend_from_slice(&0u16.to_be_bytes()); // byte args
        }
        let mut r = Reader::new(&stream);
        assert!(
            read_composite_record(&mut r, 0).is_err(),
            "an unterminated component chain must be an error",
        );
    }

    #[test]
    fn varint_readers_reject_the_encodings_the_spec_forbids() {
        // UIntBase128 with a leading zero group.
        assert!(Reader::new(&[0x80, 0x01]).base128("t").is_err());
        // ... and one wider than 32 bits. `0x8f …` is exactly
        // `u32::MAX` and must be *accepted*; one bit more must not be.
        assert_eq!(
            Reader::new(&[0x8f, 0xff, 0xff, 0xff, 0x7f])
                .base128("t")
                .expect("u32::MAX is representable"),
            u32::MAX
        );
        assert!(Reader::new(&[0x9f, 0xff, 0xff, 0xff, 0x7f])
            .base128("t")
            .is_err());
        // ... and one longer than five bytes.
        assert!(Reader::new(&[0x81; 6]).base128("t").is_err());
        assert_eq!(Reader::new(&[0x00]).base128("t").expect("zero"), 0);
        assert_eq!(
            Reader::new(&[0x8f, 0x7f]).base128("t").expect("two groups"),
            0x7ff
        );

        // 255UInt16's three escapes.
        assert_eq!(Reader::new(&[0]).u255("t").expect("small"), 0);
        assert_eq!(Reader::new(&[252]).u255("t").expect("small"), 252);
        assert_eq!(Reader::new(&[255, 0]).u255("t").expect("code1"), 253);
        assert_eq!(Reader::new(&[254, 0]).u255("t").expect("code2"), 506);
        assert_eq!(
            Reader::new(&[253, 0x12, 0x34]).u255("t").expect("word"),
            0x1234
        );
        assert!(Reader::new(&[253, 0x12]).u255("t").is_err());
    }

    /// The transform-version rule is inverted for `glyf` / `loca`, and
    /// getting it backwards silently produces a font of noise.
    #[test]
    fn the_transform_version_rule_is_inverted_for_glyf_and_loca() {
        assert!(is_transformed(TAG_GLYF, 0));
        assert!(!is_transformed(TAG_GLYF, 3));
        assert!(is_transformed(TAG_LOCA, 0));
        assert!(!is_transformed(TAG_LOCA, 3));
        assert!(!is_transformed(TAG_HMTX, 0));
        assert!(is_transformed(TAG_HMTX, 1));
        assert!(!is_transformed(u32::from_be_bytes(*b"cmap"), 0));
    }

    /// The known-tag table is positional: one wrong entry silently
    /// renames a table, and a renamed `glyf` is a font with no
    /// outlines. Spot-check the boundaries and the `0x3f` escape.
    #[test]
    fn the_known_tag_table_is_the_spec_order() {
        assert_eq!(KNOWN_TAGS.len(), 63);
        assert_eq!(KNOWN_TAGS[0], b"cmap");
        assert_eq!(KNOWN_TAGS[10], b"glyf");
        assert_eq!(KNOWN_TAGS[11], b"loca");
        assert_eq!(KNOWN_TAGS[13], b"CFF ");
        assert_eq!(KNOWN_TAGS[62], b"Sill");
    }

    /// A `CFF`/OTTO face has no `glyf` at all: the transform must not
    /// apply and the table must come through as stored bytes.
    #[test]
    fn a_cff_face_has_no_glyf_transform_to_apply() {
        let otf = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/assets/CFFTest-Regular.otf"
        ))
        .expect("read the CFF face");
        let rebuilt =
            decode_woff2(&encode_woff2(&otf, Woff2Options::fully_transformed())).expect("decode");
        assert_eq!(rebuilt, otf);
    }

    /// The stored-block brotli writer in `test_woff2` has to produce a
    /// stream the real decompressor accepts, at every size that changes
    /// the meta-block header's shape.
    #[test]
    fn the_test_encoders_brotli_stream_is_well_formed() {
        for len in [0usize, 1, 2, 255, 256, 4095, 0x1_0000, 0x1_0001] {
            let data: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            let stream = crate::test_woff2::brotli_stored_for_test(&data);
            let out = brotli_decompress(&stream, len).unwrap_or_else(|e| {
                panic!("a {len}-byte stored brotli stream must decompress: {e}")
            });
            assert_eq!(out, data, "{len} bytes must survive the stored stream");
        }
    }
}

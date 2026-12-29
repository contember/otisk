//! GH #62 — deterministic in-test builder for a WOFF 2.0 container.
//!
//! **Provenance.** No binary `.woff2` fixture is committed. Containers
//! are synthesised at test time from the crate's own bundled faces, the
//! same way [`crate::test_woff`] does for WOFF 1.0 and
//! [`crate::test_ttc`] does for `ttcf`, so the bytes are a pure
//! function of a font the repo already carries and licenses.
//!
//! **Why an encoder and not a committed fixture, or `fontTools`.**
//! The reference gate (`tests/gh62_woff2_reference.rs`) drives
//! `fontTools` and is the authority on whether the reconstruction is
//! *correct*. It cannot be the only gate, for two reasons:
//!
//! * `fontTools` is not part of a Rust toolchain, so that gate skips on
//!   a machine without it and the decoder would otherwise be untested
//!   there.
//! * `fontTools`' WOFF2 **writer** normalises the font before it
//!   compresses. It changes three things: it re-sorts the table
//!   directory into tag order, it pads every glyph to four bytes, and
//!   it sets `head.flags` bit 11 ("font data is 'lossless'"), which a
//!   source face generally has clear — measured on
//!   `NotoSansHebrew-Regular.ttf`, `flags` goes from `0b111` to
//!   `0b1000_0000_0111`. All three are legal, and the first two destroy
//!   the original file's layout at *encode* time while the third
//!   changes a table's contents — so no decoder, theirs included, can
//!   reconstruct the original bytes from one of their containers. Proving that a WOFF2 of a face and the face
//!   itself produce the same PDF needs a container that preserves what
//!   the format allows a container to preserve, and this is it:
//!   the table directory keeps the source font's **physical order**,
//!   and `origLength` is the source table's own length.
//!
//! **Compression.** The brotli stream is written as *stored* blocks
//! (RFC 7932 §9.2 uncompressed meta-blocks) rather than compressed
//! ones. A test does not need the compression, and writing a stored
//! stream keeps a brotli *encoder* out of the dependency graph
//! entirely. The output is a well-formed brotli stream that any
//! decompressor accepts, which is the property under test.
//!
//! Not public API — test support only, mirroring `test_woff`.

/// Which transforms the synthesised container applies.
///
/// A real WOFF2 in the wild is `glyf`/`loca` transformed and usually
/// `hmtx`-transformed too; the null transform is what an encoder falls
/// back to, and a decoder that only ever sees one of the two is half
/// tested.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Woff2Options {
    /// Apply the §5.1 `glyf` transform. When `false`, `glyf` and `loca`
    /// go in under transform version 3 — the null transform.
    pub transform_glyf: bool,
    /// Apply the §5.3 `hmtx` transform where the face allows it (the
    /// side bearings must equal the glyphs' `xMin`, or there is nothing
    /// to elide and the encoder must fall back).
    pub transform_hmtx: bool,
}

impl Woff2Options {
    /// Everything stored as-is: the null transform on every table.
    #[must_use]
    pub const fn null() -> Self {
        Self {
            transform_glyf: false,
            transform_hmtx: false,
        }
    }

    /// The `glyf` transform, `hmtx` left alone.
    #[must_use]
    pub const fn transformed() -> Self {
        Self {
            transform_glyf: true,
            transform_hmtx: false,
        }
    }

    /// Both transforms — what a font service actually ships.
    #[must_use]
    pub const fn fully_transformed() -> Self {
        Self {
            transform_glyf: true,
            transform_hmtx: true,
        }
    }
}

const TAG_GLYF: u32 = u32::from_be_bytes(*b"glyf");
const TAG_LOCA: u32 = u32::from_be_bytes(*b"loca");
const TAG_HMTX: u32 = u32::from_be_bytes(*b"hmtx");
const TAG_HHEA: u32 = u32::from_be_bytes(*b"hhea");
const TAG_HEAD: u32 = u32::from_be_bytes(*b"head");

const KNOWN_TAGS: [&[u8; 4]; 63] = [
    b"cmap", b"head", b"hhea", b"hmtx", b"maxp", b"name", b"OS/2", b"post", b"cvt ", b"fpgm",
    b"glyf", b"loca", b"prep", b"CFF ", b"VORG", b"EBDT", b"EBLC", b"gasp", b"hdmx", b"kern",
    b"LTSH", b"PCLT", b"VDMX", b"vhea", b"vmtx", b"BASE", b"GDEF", b"GPOS", b"GSUB", b"EBSC",
    b"JSTF", b"MATH", b"CBDT", b"CBLC", b"COLR", b"CPAL", b"SVG ", b"sbix", b"acnt", b"avar",
    b"bdat", b"bloc", b"bsln", b"cvar", b"fdsc", b"feat", b"fmtx", b"fvar", b"gvar", b"hsty",
    b"just", b"lcar", b"mort", b"morx", b"opbd", b"prop", b"trak", b"Zapf", b"Silf", b"Glat",
    b"Gloc", b"Feat", b"Sill",
];

/// Build a WOFF 2.0 container around the sfnt font program `font`.
///
/// # Panics
///
/// On a malformed input font: this is test support, and every caller
/// feeds it one of the crate's own bundled faces.
#[must_use]
pub fn encode_woff2(font: &[u8], options: Woff2Options) -> Vec<u8> {
    assert!(font.len() >= 12, "sfnt shorter than its header");
    if &font[0..4] == b"ttcf" {
        // A collection's tables are shared between faces, so the
        // transforms would have to be resolved per face against that
        // face's own `head` and `loca`. The collection *directory* is
        // the path under test here, so every table goes in under the
        // null transform and the transform paths are covered by the
        // single-face containers.
        return encode_collection(font);
    }
    let flavor = u32::from_be_bytes(font[0..4].try_into().expect("flavor"));
    let num_tables = usize::from(u16::from_be_bytes([font[4], font[5]]));
    assert!(num_tables > 0, "sfnt declares no tables");

    // (tag, source offset, table bytes). The *physical* order is what
    // the WOFF2 directory will be written in, because the directory
    // order is the only layout a WOFF2 encodes and preserving the
    // source's is what lets the decoder hand back the original file.
    let mut tables: Vec<(u32, usize, &[u8])> = Vec::with_capacity(num_tables);
    for i in 0..num_tables {
        let rec = 12 + i * 16;
        let tag = u32::from_be_bytes(font[rec..rec + 4].try_into().expect("tag"));
        let off = u32::from_be_bytes(font[rec + 8..rec + 12].try_into().expect("offset")) as usize;
        let len = u32::from_be_bytes(font[rec + 12..rec + 16].try_into().expect("length")) as usize;
        tables.push((tag, off, &font[off..off + len]));
    }
    tables.sort_by_key(|t| t.1);

    let table = |tag: u32| tables.iter().find(|t| t.0 == tag).map(|t| t.2);
    let index_format = table(TAG_HEAD)
        .map(|h| u16::from_be_bytes([h[50], h[51]]))
        .unwrap_or(0);

    // --- the transformed payloads ---------------------------------------
    let glyf_transform = if options.transform_glyf {
        match (table(TAG_GLYF), table(TAG_LOCA)) {
            (Some(g), Some(l)) => Some(transform_glyf(g, l, index_format)),
            _ => None,
        }
    } else {
        None
    };
    let hmtx_transform = if options.transform_hmtx {
        match (
            table(TAG_HMTX),
            table(TAG_HHEA),
            table(TAG_GLYF),
            table(TAG_LOCA),
        ) {
            (Some(h), Some(hh), Some(g), Some(l)) => {
                let n = usize::from(u16::from_be_bytes([hh[34], hh[35]]));
                transform_hmtx(h, n, &x_mins(g, l, index_format))
            }
            _ => None,
        }
    } else {
        None
    };

    // --- directory + stream ---------------------------------------------
    let mut directory: Vec<u8> = Vec::new();
    let mut stream: Vec<u8> = Vec::new();
    for &(tag, _, data) in &tables {
        let (version, payload): (u8, Option<&[u8]>) = match tag {
            TAG_GLYF if glyf_transform.is_some() => {
                (0, Some(glyf_transform.as_ref().expect("glyf transform")))
            }
            TAG_LOCA if glyf_transform.is_some() => (0, Some(&[])),
            TAG_GLYF | TAG_LOCA => (3, None),
            TAG_HMTX if hmtx_transform.is_some() => {
                (1, Some(hmtx_transform.as_ref().expect("hmtx transform")))
            }
            _ => (0, None),
        };
        let index = KNOWN_TAGS
            .iter()
            .position(|&t| u32::from_be_bytes(*t) == tag)
            .unwrap_or(0x3f) as u8;
        directory.push(index | (version << 6));
        if index == 0x3f {
            directory.extend_from_slice(&tag.to_be_bytes());
        }
        push_base128(&mut directory, data.len() as u32);
        match payload {
            Some(p) => {
                push_base128(&mut directory, p.len() as u32);
                stream.extend_from_slice(p);
            }
            None => stream.extend_from_slice(data),
        }
    }

    let compressed = brotli_stored(&stream);
    let total_sfnt: usize = 12
        + num_tables * 16
        + tables
            .iter()
            .map(|(_, _, d)| d.len().next_multiple_of(4))
            .sum::<usize>();
    let total_len = 48 + directory.len() + compressed.len();

    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(b"wOF2");
    out.extend_from_slice(&flavor.to_be_bytes());
    out.extend_from_slice(&(total_len as u32).to_be_bytes());
    out.extend_from_slice(&(num_tables as u16).to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes()); // reserved
    out.extend_from_slice(&(total_sfnt as u32).to_be_bytes());
    out.extend_from_slice(&(compressed.len() as u32).to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes()); // majorVersion
    out.extend_from_slice(&0u16.to_be_bytes()); // minorVersion
    out.extend_from_slice(&0u32.to_be_bytes()); // metaOffset
    out.extend_from_slice(&0u32.to_be_bytes()); // metaLength
    out.extend_from_slice(&0u32.to_be_bytes()); // metaOrigLength
    out.extend_from_slice(&0u32.to_be_bytes()); // privOffset
    out.extend_from_slice(&0u32.to_be_bytes()); // privLength
    debug_assert_eq!(out.len(), 48);
    out.extend_from_slice(&directory);
    out.extend_from_slice(&compressed);
    debug_assert_eq!(out.len(), total_len);
    out
}

/// `UIntBase128`: 7 bits per byte, most significant group first,
/// continuation in the top bit, no leading zero group.
fn push_base128(out: &mut Vec<u8>, value: u32) {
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

/// `255UInt16`, §4.3.
fn push_255u16(out: &mut Vec<u8>, value: u16) {
    const WORD_CODE: u8 = 253;
    const ONE_MORE_BYTE_CODE2: u8 = 254;
    const ONE_MORE_BYTE_CODE1: u8 = 255;
    const LOWEST_U_CODE: u16 = 253;
    if value < LOWEST_U_CODE {
        out.push(value as u8);
    } else if value < LOWEST_U_CODE + 256 {
        out.push(ONE_MORE_BYTE_CODE1);
        out.push((value - LOWEST_U_CODE) as u8);
    } else if value < LOWEST_U_CODE * 2 + 256 {
        out.push(ONE_MORE_BYTE_CODE2);
        out.push((value - LOWEST_U_CODE * 2) as u8);
    } else {
        out.push(WORD_CODE);
        out.extend_from_slice(&value.to_be_bytes());
    }
}

/// The stored-block brotli writer, exposed so `woff2`'s own tests can
/// check it against the real decompressor at every size that changes
/// the meta-block header's shape.
#[must_use]
pub fn brotli_stored_for_test(data: &[u8]) -> Vec<u8> {
    brotli_stored(data)
}

/// Wrap `data` in a brotli stream of *stored* (uncompressed)
/// meta-blocks, RFC 7932 §9.
///
/// Bits go out least-significant-first, as brotli requires. The stream
/// is: a one-bit window header (`0` meaning WBITS = 16), then one
/// uncompressed meta-block per 16 MB of input, then an empty final
/// meta-block.
fn brotli_stored(data: &[u8]) -> Vec<u8> {
    struct Bits {
        out: Vec<u8>,
        bit: u32,
    }
    impl Bits {
        fn push(&mut self, value: u32, count: u32) {
            for i in 0..count {
                if self.bit == 0 {
                    self.out.push(0);
                }
                if (value >> i) & 1 != 0 {
                    let last = self.out.len() - 1;
                    self.out[last] |= 1 << self.bit;
                }
                self.bit = (self.bit + 1) % 8;
            }
        }
        fn align(&mut self) {
            if self.bit != 0 {
                self.bit = 0;
            }
        }
    }

    let mut w = Bits {
        out: Vec::with_capacity(data.len() + 64),
        bit: 0,
    };
    w.push(0, 1); // WBITS = 16
    for chunk in data.chunks(1 << 24) {
        let mlen = chunk.len() as u32;
        // Nibble count for MLEN-1: the format forbids a leading zero
        // nibble in the 5- and 6-nibble forms, so pick the smallest
        // form the value fits.
        let (nibbles_code, bits) = if mlen - 1 < 0x1_0000 {
            (0u32, 16u32)
        } else if mlen - 1 < 0x10_0000 {
            (1, 20)
        } else {
            (2, 24)
        };
        w.push(0, 1); // ISLAST = 0
        w.push(nibbles_code, 2); // MNIBBLES
        w.push(mlen - 1, bits); // MLEN - 1
        w.push(1, 1); // ISUNCOMPRESSED
        w.align();
        w.out.extend_from_slice(chunk);
    }
    w.push(1, 1); // ISLAST = 1
    w.push(1, 1); // ISLASTEMPTY = 1
    w.align();
    w.out
}

/// Every glyph's `xMin`, read off an sfnt `glyf` / `loca` pair.
fn x_mins(glyf: &[u8], loca: &[u8], index_format: u16) -> Vec<i16> {
    let entry = if index_format == 0 { 2 } else { 4 };
    let count = loca.len() / entry - 1;
    (0..count)
        .map(|i| {
            let at = |k: usize| -> usize {
                let o = k * entry;
                if index_format == 0 {
                    usize::from(u16::from_be_bytes([loca[o], loca[o + 1]])) * 2
                } else {
                    u32::from_be_bytes([loca[o], loca[o + 1], loca[o + 2], loca[o + 3]]) as usize
                }
            };
            let (s, e) = (at(i), at(i + 1));
            if e <= s {
                0
            } else {
                i16::from_be_bytes([glyf[s + 2], glyf[s + 3]])
            }
        })
        .collect()
}

/// Apply the §5.3 `hmtx` transform, or return `None` when the face
/// cannot express it — which is a real encoder's behaviour, not a
/// shortcut: with both side-bearing arrays needed there is nothing
/// elided and the spec has no encoding for it.
fn transform_hmtx(hmtx: &[u8], number_of_h_metrics: usize, x_mins: &[i16]) -> Option<Vec<u8>> {
    let num_glyphs = x_mins.len();
    let n = number_of_h_metrics.min(num_glyphs);
    if n == 0 || hmtx.len() < n * 4 + (num_glyphs - n) * 2 {
        return None;
    }
    let advance = |i: usize| u16::from_be_bytes([hmtx[i * 4], hmtx[i * 4 + 1]]);
    let lsb = |i: usize| i16::from_be_bytes([hmtx[i * 4 + 2], hmtx[i * 4 + 3]]);
    let tail = |i: usize| {
        let o = n * 4 + (i - n) * 2;
        i16::from_be_bytes([hmtx[o], hmtx[o + 1]])
    };

    let has_lsb_array = (0..n).any(|i| lsb(i) != x_mins[i]);
    let has_left_side_bearing_array = (n..num_glyphs).any(|i| tail(i) != x_mins[i]);
    if has_lsb_array && has_left_side_bearing_array {
        return None;
    }
    let mut out = vec![u8::from(!has_lsb_array) | (u8::from(!has_left_side_bearing_array) << 1)];
    for i in 0..n {
        out.extend_from_slice(&advance(i).to_be_bytes());
    }
    if has_lsb_array {
        for i in 0..n {
            out.extend_from_slice(&lsb(i).to_be_bytes());
        }
    }
    if has_left_side_bearing_array {
        for i in n..num_glyphs {
            out.extend_from_slice(&tail(i).to_be_bytes());
        }
    }
    Some(out)
}

/// Apply the §5.1 `glyf` transform: split the table into the seven
/// parallel sub-streams, dropping every bounding box that can be
/// recomputed from the points.
#[allow(clippy::too_many_lines)]
fn transform_glyf(glyf: &[u8], loca: &[u8], index_format: u16) -> Vec<u8> {
    let entry = if index_format == 0 { 2 } else { 4 };
    let num_glyphs = loca.len() / entry - 1;
    let at = |k: usize| -> usize {
        let o = k * entry;
        if index_format == 0 {
            usize::from(u16::from_be_bytes([loca[o], loca[o + 1]])) * 2
        } else {
            u32::from_be_bytes([loca[o], loca[o + 1], loca[o + 2], loca[o + 3]]) as usize
        }
    };

    let mut n_contour = Vec::new();
    let mut n_points = Vec::new();
    let mut flag_stream = Vec::new();
    let mut glyph_stream = Vec::new();
    let mut composite_stream = Vec::new();
    let mut bbox_stream = Vec::new();
    let mut instruction_stream = Vec::new();
    let mut bbox_bitmap = vec![0u8; num_glyphs.div_ceil(32) * 4];
    let mut overlap_bitmap = vec![0u8; num_glyphs.div_ceil(8)];
    let mut any_overlap = false;

    for gid in 0..num_glyphs {
        let (start, end) = (at(gid), at(gid + 1));
        if end <= start {
            n_contour.extend_from_slice(&0i16.to_be_bytes());
            continue;
        }
        let g = &glyf[start..end];
        let n = i16::from_be_bytes([g[0], g[1]]);
        n_contour.extend_from_slice(&n.to_be_bytes());
        let stored_bbox = [
            i16::from_be_bytes([g[2], g[3]]),
            i16::from_be_bytes([g[4], g[5]]),
            i16::from_be_bytes([g[6], g[7]]),
            i16::from_be_bytes([g[8], g[9]]),
        ];
        let set_bbox_bit = |bitmap: &mut [u8]| bitmap[gid >> 3] |= 0x80 >> (gid & 7);

        if n < 0 {
            // Composite: the component records travel verbatim, and the
            // bounding box is mandatory because it cannot be recomputed
            // without resolving the components.
            let mut p = 10;
            let mut have_instructions = false;
            loop {
                let flags = u16::from_be_bytes([g[p], g[p + 1]]);
                p += 4;
                p += if flags & 0x0001 != 0 { 4 } else { 2 };
                p += if flags & 0x0008 != 0 {
                    2
                } else if flags & 0x0040 != 0 {
                    4
                } else if flags & 0x0080 != 0 {
                    8
                } else {
                    0
                };
                have_instructions |= flags & 0x0100 != 0;
                if flags & 0x0020 == 0 {
                    break;
                }
            }
            composite_stream.extend_from_slice(&g[10..p]);
            if have_instructions {
                let len = u16::from_be_bytes([g[p], g[p + 1]]);
                push_255u16(&mut glyph_stream, len);
                instruction_stream.extend_from_slice(&g[p + 2..p + 2 + usize::from(len)]);
            }
            set_bbox_bit(&mut bbox_bitmap);
            for v in stored_bbox {
                bbox_stream.extend_from_slice(&v.to_be_bytes());
            }
            continue;
        }

        // Simple glyph.
        let n_contours = n as usize;
        let mut p = 10;
        let mut end_pts = Vec::with_capacity(n_contours);
        for _ in 0..n_contours {
            end_pts.push(u16::from_be_bytes([g[p], g[p + 1]]));
            p += 2;
        }
        let point_count = usize::from(*end_pts.last().expect("a contour")) + 1;
        let instr_len = usize::from(u16::from_be_bytes([g[p], g[p + 1]]));
        p += 2;
        let instructions = &g[p..p + instr_len];
        p += instr_len;

        // Flags, with the REPEAT runs expanded.
        let mut flags = Vec::with_capacity(point_count);
        while flags.len() < point_count {
            let f = g[p];
            p += 1;
            flags.push(f);
            if f & 0x08 != 0 {
                let repeat = g[p];
                p += 1;
                for _ in 0..repeat {
                    flags.push(f);
                }
            }
        }
        flags.truncate(point_count);
        // Coordinates, which in `glyf` are already deltas.
        let read_axis = |short: u8, same: u8, p: &mut usize| -> Vec<i32> {
            flags
                .iter()
                .map(|f| {
                    if f & short != 0 {
                        let v = i32::from(g[*p]);
                        *p += 1;
                        if f & same != 0 {
                            v
                        } else {
                            -v
                        }
                    } else if f & same != 0 {
                        0
                    } else {
                        let v = i32::from(i16::from_be_bytes([g[*p], g[*p + 1]]));
                        *p += 2;
                        v
                    }
                })
                .collect()
        };
        let dxs = read_axis(0x02, 0x10, &mut p);
        let dys = read_axis(0x04, 0x20, &mut p);

        let mut last = -1i32;
        for e in &end_pts {
            push_255u16(&mut n_points, (i32::from(*e) - last) as u16);
            last = i32::from(*e);
        }
        encode_triplets(&flags, &dxs, &dys, &mut flag_stream, &mut glyph_stream);
        push_255u16(&mut glyph_stream, instr_len as u16);
        instruction_stream.extend_from_slice(instructions);

        if flags.first().is_some_and(|f| f & 0x40 != 0) {
            overlap_bitmap[gid >> 3] |= 0x80 >> (gid & 7);
            any_overlap = true;
        }

        // Drop the bounding box only when it is exactly what a decoder
        // would recompute — anything else and the glyph comes back with
        // a different box.
        let (mut x, mut y) = (0i32, 0i32);
        let (mut x0, mut y0, mut x1, mut y1) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
        for i in 0..point_count {
            x += dxs[i];
            y += dys[i];
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x);
            y1 = y1.max(y);
        }
        let computed = if point_count == 0 {
            [0, 0, 0, 0]
        } else {
            [x0 as i16, y0 as i16, x1 as i16, y1 as i16]
        };
        if computed != stored_bbox {
            set_bbox_bit(&mut bbox_bitmap);
            for v in stored_bbox {
                bbox_stream.extend_from_slice(&v.to_be_bytes());
            }
        }
    }

    let bbox = {
        let mut v = bbox_bitmap;
        v.extend_from_slice(&bbox_stream);
        v
    };
    let streams = [
        n_contour,
        n_points,
        flag_stream,
        glyph_stream,
        composite_stream,
        bbox,
        instruction_stream,
    ];
    let mut out = Vec::new();
    out.extend_from_slice(&0u16.to_be_bytes()); // reserved
    out.extend_from_slice(&u16::from(any_overlap).to_be_bytes()); // optionFlags
    out.extend_from_slice(&(num_glyphs as u16).to_be_bytes());
    out.extend_from_slice(&index_format.to_be_bytes());
    for s in &streams {
        out.extend_from_slice(&(s.len() as u32).to_be_bytes());
    }
    for s in &streams {
        out.extend_from_slice(s);
    }
    if any_overlap {
        out.extend_from_slice(&overlap_bitmap);
    }
    out
}

/// The §5.2 triplet encoding: one flag byte plus one to four data bytes
/// per point, picking the narrowest form the delta fits.
fn encode_triplets(
    flags: &[u8],
    dxs: &[i32],
    dys: &[i32],
    flag_out: &mut Vec<u8>,
    data_out: &mut Vec<u8>,
) {
    for i in 0..flags.len() {
        let (x, y) = (dxs[i], dys[i]);
        let (abs_x, abs_y) = (x.unsigned_abs(), y.unsigned_abs());
        let on_curve_bit = if flags[i] & 0x01 != 0 { 0u8 } else { 128 };
        let x_sign = u8::from(x >= 0);
        let y_sign = u8::from(y >= 0);
        let sign_bits = x_sign + 2 * y_sign;
        if x == 0 && abs_y < 1280 {
            flag_out.push(on_curve_bit + (((abs_y & 0xf00) >> 7) as u8) + y_sign);
            data_out.push((abs_y & 0xff) as u8);
        } else if y == 0 && abs_x < 1280 {
            flag_out.push(on_curve_bit + 10 + (((abs_x & 0xf00) >> 7) as u8) + x_sign);
            data_out.push((abs_x & 0xff) as u8);
        } else if abs_x < 65 && abs_y < 65 {
            flag_out.push(
                on_curve_bit
                    + 20
                    + (((abs_x - 1) & 0x30) as u8)
                    + ((((abs_y - 1) & 0x30) >> 2) as u8)
                    + sign_bits,
            );
            data_out.push(((((abs_x - 1) & 0xf) << 4) | ((abs_y - 1) & 0xf)) as u8);
        } else if abs_x < 769 && abs_y < 769 {
            flag_out.push(
                on_curve_bit
                    + 84
                    + 12 * (((abs_x - 1) & 0x300) >> 8) as u8
                    + ((((abs_y - 1) & 0x300) >> 6) as u8)
                    + sign_bits,
            );
            data_out.push(((abs_x - 1) & 0xff) as u8);
            data_out.push(((abs_y - 1) & 0xff) as u8);
        } else if abs_x < 4096 && abs_y < 4096 {
            flag_out.push(on_curve_bit + 120 + sign_bits);
            data_out.push((abs_x >> 4) as u8);
            data_out.push((((abs_x & 0xf) << 4) | (abs_y >> 8)) as u8);
            data_out.push((abs_y & 0xff) as u8);
        } else {
            flag_out.push(on_curve_bit + 124 + sign_bits);
            data_out.push((abs_x >> 8) as u8);
            data_out.push((abs_x & 0xff) as u8);
            data_out.push((abs_y >> 8) as u8);
            data_out.push((abs_y & 0xff) as u8);
        }
    }
}

/// Build a `ttcf` WOFF 2.0 container: one shared table directory plus
/// the §4.5 collection directory naming, per face, the entries it is
/// assembled from.
fn encode_collection(font: &[u8]) -> Vec<u8> {
    let num_fonts = u32::from_be_bytes(font[8..12].try_into().expect("numFonts")) as usize;
    assert!(num_fonts > 0, "ttcf declares no fonts");
    let font_offsets: Vec<usize> = (0..num_fonts)
        .map(|i| {
            let o = 12 + i * 4;
            u32::from_be_bytes(font[o..o + 4].try_into().expect("font offset")) as usize
        })
        .collect();

    // The shared table pool, keyed on where the bytes live: two faces
    // that reference the same offset reference the same table, which is
    // the whole point of a collection.
    let mut pool: Vec<(u32, usize, &[u8])> = Vec::new();
    let mut faces: Vec<(u32, Vec<usize>)> = Vec::with_capacity(num_fonts);
    for &base in &font_offsets {
        let flavor = u32::from_be_bytes(font[base..base + 4].try_into().expect("flavor"));
        let n = usize::from(u16::from_be_bytes([font[base + 4], font[base + 5]]));
        let mut indices = Vec::with_capacity(n);
        for i in 0..n {
            let rec = base + 12 + i * 16;
            let tag = u32::from_be_bytes(font[rec..rec + 4].try_into().expect("tag"));
            let off =
                u32::from_be_bytes(font[rec + 8..rec + 12].try_into().expect("offset")) as usize;
            let len =
                u32::from_be_bytes(font[rec + 12..rec + 16].try_into().expect("length")) as usize;
            let at = pool.iter().position(|e| e.1 == off).unwrap_or_else(|| {
                pool.push((tag, off, &font[off..off + len]));
                pool.len() - 1
            });
            indices.push(at);
        }
        faces.push((flavor, indices));
    }
    // Physical order, as for a single face.
    let mut order: Vec<usize> = (0..pool.len()).collect();
    order.sort_by_key(|&i| pool[i].1);
    let position: Vec<usize> = {
        let mut p = vec![0usize; pool.len()];
        for (slot, &i) in order.iter().enumerate() {
            p[i] = slot;
        }
        p
    };

    let mut directory: Vec<u8> = Vec::new();
    let mut stream: Vec<u8> = Vec::new();
    for &i in &order {
        let (tag, _, data) = pool[i];
        let version: u8 = if tag == TAG_GLYF || tag == TAG_LOCA {
            3
        } else {
            0
        };
        let index = KNOWN_TAGS
            .iter()
            .position(|&t| u32::from_be_bytes(*t) == tag)
            .unwrap_or(0x3f) as u8;
        directory.push(index | (version << 6));
        if index == 0x3f {
            directory.extend_from_slice(&tag.to_be_bytes());
        }
        push_base128(&mut directory, data.len() as u32);
        stream.extend_from_slice(data);
    }

    let mut collection: Vec<u8> = Vec::new();
    collection.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    push_255u16(&mut collection, num_fonts as u16);
    for (flavor, indices) in &faces {
        push_255u16(&mut collection, indices.len() as u16);
        collection.extend_from_slice(&flavor.to_be_bytes());
        for &i in indices {
            push_255u16(&mut collection, position[i] as u16);
        }
    }

    let compressed = brotli_stored(&stream);
    let total_len = 48 + directory.len() + collection.len() + compressed.len();
    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(b"wOF2");
    out.extend_from_slice(b"ttcf");
    out.extend_from_slice(&(total_len as u32).to_be_bytes());
    out.extend_from_slice(&(pool.len() as u16).to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&(font.len() as u32).to_be_bytes());
    out.extend_from_slice(&(compressed.len() as u32).to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    for _ in 0..5 {
        out.extend_from_slice(&0u32.to_be_bytes());
    }
    debug_assert_eq!(out.len(), 48);
    out.extend_from_slice(&directory);
    out.extend_from_slice(&collection);
    out.extend_from_slice(&compressed);
    out
}

// ---------------------------------------------------------------------
// GH #62 — fixtures for the reconstruction branches the shipped corpus
// never reaches.
// ---------------------------------------------------------------------
//
// Three of this decoder's branches are dead against every face in
// `assets/`, measured: no simple glyph in the corpus stores a bounding
// box the transform cannot recompute (0 of 4 657), none sets
// `OVERLAP_SIMPLE` (0 of 4 657), and every composite component uses one
// of two flag shapes, leaving `ARG_1_AND_2_ARE_WORDS`, point-matching
// arguments, all three transform forms and `WE_HAVE_INSTRUCTIONS`
// unexercised — including the one branch with a genuine cross-stream
// ordering hazard, where a composite's instruction *length* comes from
// the glyph stream and its bytes from the instruction stream.
//
// A decoder that ignored the bounding-box bit entirely, or dropped
// `OVERLAP_SIMPLE`, would pass every test in this repo. The fixtures
// below close that, and nothing binary is committed to do it: the
// simple-glyph records are lifted verbatim out of a bundled face — so
// they are real, greedy-packed `glyf` data rather than something written
// to match the decoder — and everything around them is synthesised.

/// Split an sfnt's `glyf` into one record per glyph, using its `loca`.
///
/// # Panics
///
/// Test support: panics on a font without `glyf` / `loca` / `head`.
#[must_use]
pub fn glyph_records(font: &[u8]) -> Vec<Vec<u8>> {
    let num_tables = usize::from(u16::from_be_bytes([font[4], font[5]]));
    let table = |want: &[u8; 4]| -> &[u8] {
        for i in 0..num_tables {
            let rec = 12 + i * 16;
            if &font[rec..rec + 4] == want {
                let off = u32::from_be_bytes(font[rec + 8..rec + 12].try_into().expect("offset"))
                    as usize;
                let len = u32::from_be_bytes(font[rec + 12..rec + 16].try_into().expect("length"))
                    as usize;
                return &font[off..off + len];
            }
        }
        panic!("the face has no `{}` table", String::from_utf8_lossy(want));
    };
    let head = table(b"head");
    let index_format = u16::from_be_bytes([head[50], head[51]]);
    let glyf = table(b"glyf");
    let loca = table(b"loca");
    let entry = if index_format == 0 { 2 } else { 4 };
    let at = |k: usize| -> usize {
        let o = k * entry;
        if index_format == 0 {
            usize::from(u16::from_be_bytes([loca[o], loca[o + 1]])) * 2
        } else {
            u32::from_be_bytes(loca[o..o + 4].try_into().expect("offset")) as usize
        }
    };
    (0..loca.len() / entry - 1)
        .map(|i| {
            let (s, e) = (at(i), at(i + 1));
            if e <= s {
                Vec::new()
            } else {
                glyf[s..e].to_vec()
            }
        })
        .collect()
}

/// Give a simple glyph record a stored bounding box that a decoder
/// **cannot** recompute from its points, so the WOFF2 encoder has to
/// carry it and the decoder has to read it back.
///
/// Returns `false` — leaving the record untouched — for anything that
/// is not a simple glyph with points.
pub fn store_an_unrecomputable_bbox(record: &mut [u8]) -> bool {
    if record.len() < 10 || i16::from_be_bytes([record[0], record[1]]) <= 0 {
        return false;
    }
    // Widened on every side: still a legal box (it contains the
    // outline), and provably not the one `calc_bounds` produces.
    for (slot, delta) in [(2usize, -37i16), (4, -11), (6, 53), (8, 7)] {
        let v = i16::from_be_bytes([record[slot], record[slot + 1]]).saturating_add(delta);
        record[slot..slot + 2].copy_from_slice(&v.to_be_bytes());
    }
    true
}

/// Set `OVERLAP_SIMPLE` on a simple glyph's first point.
///
/// Returns `false` when the glyph's first flag byte carries `REPEAT`:
/// the flag would then apply to the whole run, which is not what the
/// bit means and not something a greedy re-encoding can reproduce.
/// Every other simple glyph is a candidate.
///
/// # Panics
///
/// Test support: panics on a record that stops mid-header.
#[must_use]
pub fn set_overlap_simple(record: &mut [u8]) -> bool {
    let contours = i16::from_be_bytes([record[0], record[1]]);
    if record.len() < 10 || contours <= 0 {
        return false;
    }
    let n_contours = contours as usize;
    let mut p = 10 + n_contours * 2;
    if record.len() < p + 2 {
        return false;
    }
    let instructions = usize::from(u16::from_be_bytes([record[p], record[p + 1]]));
    p += 2 + instructions;
    let Some(first) = record.get_mut(p) else {
        return false;
    };
    if *first & 0x08 != 0 {
        return false;
    }
    *first |= 0x40;
    true
}

/// One composite component record, assembled from the pieces the
/// format allows so a test can ask for a shape by name.
#[derive(Debug, Clone, Copy)]
pub struct Component {
    /// Flag bits *other* than the length-determining ones, which are
    /// derived from the fields below.
    pub extra_flags: u16,
    pub glyph_index: u16,
    /// `Some((x, y))` for offset arguments, `None` for point matching.
    pub offset: Option<(i32, i32)>,
    /// Point-matching arguments, used when `offset` is `None`.
    pub match_points: (u16, u16),
    /// `[]`, `[scale]`, `[x, y]` or `[a, b, c, d]` — F2Dot14, as
    /// stored.
    pub transform: &'static [i16],
}

impl Component {
    /// A component placed by offset, with no transform.
    #[must_use]
    pub const fn at(glyph_index: u16, x: i32, y: i32) -> Self {
        Self {
            extra_flags: 0x0002, // ARGS_ARE_XY_VALUES
            glyph_index,
            offset: Some((x, y)),
            match_points: (0, 0),
            transform: &[],
        }
    }

    /// A component anchored by matching one of its points to one of the
    /// composite's — the argument form `ARGS_ARE_XY_VALUES` turns off,
    /// and the one the corpus never uses.
    #[must_use]
    pub const fn matching(glyph_index: u16, first: u16, second: u16) -> Self {
        Self {
            extra_flags: 0,
            glyph_index,
            offset: None,
            match_points: (first, second),
            transform: &[],
        }
    }

    #[must_use]
    pub const fn with_transform(mut self, transform: &'static [i16]) -> Self {
        self.transform = transform;
        self
    }

    #[must_use]
    pub const fn with_extra_flags(mut self, flags: u16) -> Self {
        self.extra_flags |= flags;
        self
    }

    fn write(self, out: &mut Vec<u8>, more: bool, instructions: bool) {
        let mut flags = self.extra_flags;
        let words = match self.offset {
            Some((x, y)) => !(-128..128).contains(&x) || !(-128..128).contains(&y),
            None => self.match_points.0 > 0xff || self.match_points.1 > 0xff,
        };
        if words {
            flags |= 0x0001; // ARG_1_AND_2_ARE_WORDS
        }
        flags |= match self.transform.len() {
            1 => 0x0008, // WE_HAVE_A_SCALE
            2 => 0x0040, // WE_HAVE_AN_X_AND_Y_SCALE
            4 => 0x0080, // WE_HAVE_A_TWO_BY_TWO
            _ => 0,
        };
        if more {
            flags |= 0x0020; // MORE_COMPONENTS
        }
        if instructions {
            flags |= 0x0100; // WE_HAVE_INSTRUCTIONS
        }
        out.extend_from_slice(&flags.to_be_bytes());
        out.extend_from_slice(&self.glyph_index.to_be_bytes());
        match self.offset {
            Some((x, y)) if words => {
                out.extend_from_slice(&(x as i16).to_be_bytes());
                out.extend_from_slice(&(y as i16).to_be_bytes());
            }
            Some((x, y)) => {
                out.push(x as i8 as u8);
                out.push(y as i8 as u8);
            }
            None if words => {
                out.extend_from_slice(&self.match_points.0.to_be_bytes());
                out.extend_from_slice(&self.match_points.1.to_be_bytes());
            }
            None => {
                out.push(self.match_points.0 as u8);
                out.push(self.match_points.1 as u8);
            }
        }
        for v in self.transform {
            out.extend_from_slice(&v.to_be_bytes());
        }
    }
}

/// Assemble a composite glyph record.
///
/// The stored bounding box is mandatory for a composite — it cannot be
/// recomputed without resolving the components — so it is a parameter
/// rather than a guess.
///
/// # Panics
///
/// Test support: panics on an empty component list, which is not a
/// glyph.
#[must_use]
pub fn composite_glyph(bbox: [i16; 4], components: &[Component], instructions: &[u8]) -> Vec<u8> {
    assert!(!components.is_empty(), "a composite needs a component");
    let mut out = Vec::new();
    out.extend_from_slice(&(-1i16).to_be_bytes());
    for v in bbox {
        out.extend_from_slice(&v.to_be_bytes());
    }
    let last = components.len() - 1;
    for (i, c) in components.iter().enumerate() {
        c.write(&mut out, i != last, i == last && !instructions.is_empty());
    }
    if !instructions.is_empty() {
        out.extend_from_slice(&(instructions.len() as u16).to_be_bytes());
        out.extend_from_slice(instructions);
    }
    out
}

/// Build a minimal but canonical sfnt around `records`.
///
/// Six tables — `glyf`, `head`, `hhea`, `hmtx`, `loca`, `maxp` — laid
/// out exactly the way [`crate::woff2::decode_woff2`] lays a
/// reconstruction out, so a face built here round-trips through a
/// container byte for byte and any drift shows up as a failing
/// assertion rather than a quiet re-baseline.
///
/// The side bearings are chosen so the §5.3 `hmtx` transform is
/// expressible in its `0b01` form — the leading `lsb[]` array elided
/// because it equals each glyph's `xMin`, the monospaced tail's array
/// carried because it does not — which is the combination the shipped
/// corpus does not produce either.
///
/// # Panics
///
/// Test support: panics on an empty or over-long glyph list.
#[must_use]
pub fn synthetic_face(records: &[Vec<u8>], number_of_h_metrics: u16) -> Vec<u8> {
    let num_glyphs = records.len();
    assert!(
        (1..=0xffff).contains(&num_glyphs),
        "a face needs 1..=65535 glyphs"
    );
    let n = usize::from(number_of_h_metrics).clamp(1, num_glyphs);

    let mut glyf = Vec::new();
    let mut offsets = Vec::with_capacity(num_glyphs + 1);
    for r in records {
        offsets.push(glyf.len());
        glyf.extend_from_slice(r);
        let end = glyf.len().next_multiple_of(4);
        glyf.resize(end, 0);
    }
    offsets.push(glyf.len());
    let mut loca = Vec::with_capacity((num_glyphs + 1) * 4);
    for o in &offsets {
        loca.extend_from_slice(&(*o as u32).to_be_bytes());
    }

    let x_min = |r: &Vec<u8>| -> i16 {
        if r.len() >= 4 {
            i16::from_be_bytes([r[2], r[3]])
        } else {
            0
        }
    };
    // The advances are deliberately all different. `fontTools`' `hmtx`
    // compiler trims trailing *identical* advances into the monospaced
    // tail, so a face whose advances are uniform comes back out of its
    // reader with `numberOfHMetrics = 1` — which looks exactly like a
    // reconstruction disagreement and is really the reference
    // normalising. Varying them keeps the comparison about the
    // transform.
    let advance = |i: usize| 600u16 + (i as u16) * 7;
    let mut hmtx = Vec::with_capacity(n * 4 + (num_glyphs - n) * 2);
    for (i, r) in records[..n].iter().enumerate() {
        hmtx.extend_from_slice(&advance(i).to_be_bytes());
        hmtx.extend_from_slice(&x_min(r).to_be_bytes());
    }
    for r in &records[n..] {
        // Deliberately *not* the glyph's `xMin`, so the transform has
        // to carry this array rather than elide it.
        hmtx.extend_from_slice(&x_min(r).wrapping_add(3).to_be_bytes());
    }

    let mut head = vec![0u8; 54];
    head[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes()); // version
    head[12..16].copy_from_slice(&0x5F0F_3CF5u32.to_be_bytes()); // magicNumber
    head[18..20].copy_from_slice(&1000u16.to_be_bytes()); // unitsPerEm
    head[36..38].copy_from_slice(&(-500i16).to_be_bytes()); // xMin
    head[38..40].copy_from_slice(&(-500i16).to_be_bytes()); // yMin
    head[40..42].copy_from_slice(&1500i16.to_be_bytes()); // xMax
    head[42..44].copy_from_slice(&1500i16.to_be_bytes()); // yMax
    head[46..48].copy_from_slice(&8u16.to_be_bytes()); // lowestRecPPEM
    head[50..52].copy_from_slice(&1u16.to_be_bytes()); // indexToLocFormat: long

    let mut hhea = vec![0u8; 36];
    hhea[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    hhea[4..6].copy_from_slice(&800i16.to_be_bytes()); // ascender
    hhea[6..8].copy_from_slice(&(-200i16).to_be_bytes()); // descender
    hhea[10..12].copy_from_slice(&advance(n - 1).to_be_bytes()); // advanceWidthMax
    hhea[34..36].copy_from_slice(&(n as u16).to_be_bytes()); // numberOfHMetrics

    let mut maxp = vec![0u8; 32];
    maxp[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    maxp[4..6].copy_from_slice(&(num_glyphs as u16).to_be_bytes());
    maxp[6..8].copy_from_slice(&0xffffu16.to_be_bytes()); // maxPoints
    maxp[8..10].copy_from_slice(&0xffffu16.to_be_bytes()); // maxContours
    maxp[10..12].copy_from_slice(&0xffffu16.to_be_bytes()); // maxCompositePoints
    maxp[12..14].copy_from_slice(&0xffffu16.to_be_bytes()); // maxCompositeContours
    maxp[26..28].copy_from_slice(&4u16.to_be_bytes()); // maxComponentElements
    maxp[28..30].copy_from_slice(&3u16.to_be_bytes()); // maxComponentDepth

    lay_out_sfnt(&[
        (*b"glyf", glyf),
        (*b"head", head),
        (*b"hhea", hhea),
        (*b"hmtx", hmtx),
        (*b"loca", loca),
        (*b"maxp", maxp),
    ])
}

/// Lay tables down as an sfnt whose directory is in tag order, whose
/// data is in that same order on 4-byte boundaries, and whose
/// checksums — `head.checkSumAdjustment` included — are correct.
///
/// `tables` must already be sorted by tag.
fn lay_out_sfnt(tables: &[([u8; 4], Vec<u8>)]) -> Vec<u8> {
    let n = tables.len();
    let mut data: Vec<Vec<u8>> = tables.iter().map(|(_, d)| d.clone()).collect();
    let head_at = tables.iter().position(|(t, _)| t == b"head");
    if let Some(i) = head_at {
        data[i][8..12].fill(0);
    }

    let dir_start = 12 + n * 16;
    let mut offsets = Vec::with_capacity(n);
    let mut cursor = dir_start;
    for d in &data {
        offsets.push(cursor);
        cursor += d.len().next_multiple_of(4);
    }

    let entry_selector = usize::BITS - 1 - n.leading_zeros();
    let search_range = (1usize << entry_selector) * 16;
    let range_shift = n * 16 - search_range;

    let mut out = Vec::with_capacity(cursor);
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    out.extend_from_slice(&(n as u16).to_be_bytes());
    out.extend_from_slice(&(search_range as u16).to_be_bytes());
    out.extend_from_slice(&(entry_selector as u16).to_be_bytes());
    out.extend_from_slice(&(range_shift as u16).to_be_bytes());
    for (i, (tag, _)) in tables.iter().enumerate() {
        out.extend_from_slice(tag);
        out.extend_from_slice(&checksum(&data[i]).to_be_bytes());
        out.extend_from_slice(&(offsets[i] as u32).to_be_bytes());
        out.extend_from_slice(&(data[i].len() as u32).to_be_bytes());
    }
    for d in &data {
        out.extend_from_slice(d);
        let end = out.len().next_multiple_of(4);
        out.resize(end, 0);
    }
    if let Some(i) = head_at {
        let adjustment = 0xB1B0_AFBAu32.wrapping_sub(checksum(&out));
        out[offsets[i] + 8..offsets[i] + 12].copy_from_slice(&adjustment.to_be_bytes());
    }
    out
}

/// The OpenType table checksum.
fn checksum(data: &[u8]) -> u32 {
    let mut sum: u32 = 0;
    for c in data.chunks(4) {
        let mut w = [0u8; 4];
        w[..c.len()].copy_from_slice(c);
        sum = sum.wrapping_add(u32::from_be_bytes(w));
    }
    sum
}

/// The face [`coverage_face`] builds, and what it is carrying.
pub struct CoverageFace {
    /// The sfnt itself.
    pub sfnt: Vec<u8>,
    /// Simple glyphs storing a bounding box the transform cannot
    /// recompute.
    pub stored_bboxes: usize,
    /// Simple glyphs whose first point sets `OVERLAP_SIMPLE`.
    pub overlaps: usize,
}

/// A face built to reach the reconstruction branches the shipped corpus
/// never does.
///
/// Measured over every face in `assets/` — 4 657 simple glyphs and
/// 4 207 composites — three branches are dead, and each was verified
/// dead by mutating it and watching the whole pre-existing suite stay
/// green:
///
/// * **The simple-glyph bounding-box bit.** 0 of 4 657 simple glyphs
///   store a box the transform cannot recompute, so
///   `if have_bbox { read_bbox } else { calc_bounds }` only ever took
///   the second arm. A decoder that ignored the bit entirely passed
///   every test in this repo.
/// * **`OVERLAP_SIMPLE`.** 0 of 4 657 glyphs set it, so the whole
///   `overlapSimpleBitmap` path was unreached. The flag changes how a
///   self-intersecting outline rasterises, so a regression here is a
///   visible print defect rather than a crash.
/// * **The `hmtx` transform's `leftSideBearing[]` array.** The corpus
///   expresses flag combinations `0b11` (six faces) and `0b10` (the
///   variable font) and never `0b01`, so the branch that *reads* the
///   monospaced tail's side bearings off the stream — rather than
///   deriving them from the bounding boxes — never ran.
///
/// **What the corpus does already cover**, contrary to the review that
/// prompted this: composite component shapes. The assets use component
/// flags `0x6 0x7 0xf 0x26 0x27 0x2f 0x46 0x47 0x67 0x87 0xa7 0x106
/// 0x107 0x206 0x207 0x226 0x227 0x306 0x307` and a
/// `maxComponentDepth` of 8, which is `ARG_1_AND_2_ARE_WORDS`,
/// `WE_HAVE_A_SCALE`, `WE_HAVE_AN_X_AND_Y_SCALE`,
/// `WE_HAVE_A_TWO_BY_TWO`, `WE_HAVE_INSTRUCTIONS`, `MORE_COMPONENTS`
/// and deep nesting, all live — mutating any of them fails the existing
/// gates. The one shape absent is a component whose
/// `ARGS_ARE_XY_VALUES` is *clear*, i.e. point matching; it is included
/// below, along with the rest of the shapes, so the record walk is
/// pinned in one place rather than depending on which faces the corpus
/// happens to carry.
///
/// The simple glyphs are lifted verbatim from a bundled face, so they
/// are real greedy-packed `glyf` data rather than something written to
/// match this decoder; everything around them is synthesised, and no
/// binary fixture is committed.
///
/// # Panics
///
/// Test support: panics when `source` is not an sfnt with enough simple
/// glyphs to build from. Callers feed it a bundled face.
#[must_use]
pub fn coverage_face(source: &[u8]) -> CoverageFace {
    let all = glyph_records(source);

    // Simple glyphs with points, in source order — the raw material.
    let simple: Vec<Vec<u8>> = all
        .iter()
        .filter(|r| r.len() >= 10 && i16::from_be_bytes([r[0], r[1]]) > 0)
        .cloned()
        .collect();
    assert!(
        simple.len() >= 24,
        "the source face must supply enough simple glyphs; got {}",
        simple.len(),
    );

    let mut records: Vec<Vec<u8>> = Vec::new();
    // gid 0 — an untouched glyph, so the face has an ordinary one.
    records.push(simple[0].clone());
    // gid 1 — empty, which the transform skips entirely.
    records.push(Vec::new());

    // Simple glyphs carrying a bounding box the decoder cannot
    // recompute: the `read_bbox` arm.
    let mut bboxes = 0usize;
    for r in simple.iter().skip(1).take(8) {
        let mut record = r.clone();
        if store_an_unrecomputable_bbox(&mut record) {
            bboxes += 1;
        }
        records.push(record);
    }
    assert!(
        bboxes >= 6,
        "only {bboxes} glyphs got a stored bounding box"
    );

    // Simple glyphs with `OVERLAP_SIMPLE` on their first point.
    let mut overlaps = 0usize;
    for r in simple.iter().skip(9) {
        if overlaps >= 4 {
            break;
        }
        let mut record = r.clone();
        if set_overlap_simple(&mut record) {
            overlaps += 1;
            records.push(record);
        }
    }
    assert!(
        overlaps >= 4,
        "only {overlaps} glyphs could carry OVERLAP_SIMPLE",
    );

    // …and one glyph carrying both at once.
    let mut both = simple[3].clone();
    assert!(store_an_unrecomputable_bbox(&mut both));
    if set_overlap_simple(&mut both) {
        records.push(both);
    }

    // Composites. Every component shape the format has, the shapes the
    // corpus does not use first.
    let base = 0u16; // an untouched simple glyph
    let bbox = [-40i16, -20, 900, 800];
    let first_composite = records.len();

    // byte offsets, no transform — the shape the corpus does have
    records.push(composite_glyph(bbox, &[Component::at(base, 10, -20)], &[]));
    // ARG_1_AND_2_ARE_WORDS
    records.push(composite_glyph(
        bbox,
        &[Component::at(base, 400, -400)],
        &[],
    ));
    // point-matching arguments, byte form
    records.push(composite_glyph(
        bbox,
        &[Component::at(base, 0, 0), Component::matching(base, 3, 1)],
        &[],
    ));
    // point-matching arguments, word form
    records.push(composite_glyph(
        bbox,
        &[Component::at(base, 0, 0), Component::matching(base, 300, 1)],
        &[],
    ));
    // WE_HAVE_A_SCALE (F2Dot14 0.5)
    records.push(composite_glyph(
        bbox,
        &[Component::at(base, 5, 5).with_transform(&[0x2000])],
        &[],
    ));
    // WE_HAVE_AN_X_AND_Y_SCALE
    records.push(composite_glyph(
        bbox,
        &[Component::at(base, 5, 5).with_transform(&[0x2000, 0x1000])],
        &[],
    ));
    // WE_HAVE_A_TWO_BY_TWO
    records.push(composite_glyph(
        bbox,
        &[Component::at(base, 5, 5).with_transform(&[0x2000, 0x1000, -0x1000, 0x2000])],
        &[],
    ));
    // WE_HAVE_INSTRUCTIONS: the length comes off the *glyph* stream and
    // the bytes off the *instruction* stream, which is the one place
    // the transform crosses streams inside a single glyph.
    records.push(composite_glyph(
        bbox,
        &[Component::at(base, 7, 8)],
        &[0x00, 0x01, 0x02, 0xB0, 0x10],
    ));
    // several components, a transform in the middle, and instructions
    records.push(composite_glyph(
        bbox,
        &[
            Component::at(base, 1, 2),
            Component::at(base, 300, 0).with_transform(&[0x4000, 0x0666, 0x0666, 0x4000]),
            Component::matching(base, 2, 5),
        ],
        &[0x4B, 0x00, 0x50],
    ));
    // ROUND_XY_TO_GRID | USE_MY_METRICS | SCALED_COMPONENT_OFFSET
    records.push(composite_glyph(
        bbox,
        &[Component::at(base, 3, 4).with_extra_flags(0x0004 | 0x0200 | 0x0800)],
        &[],
    ));

    // …and two levels of nesting, a composite of a composite.
    let nested = first_composite as u16 + 8;
    records.push(composite_glyph(bbox, &[Component::at(nested, 10, 10)], &[]));
    let deeper = records.len() as u16 - 1;
    records.push(composite_glyph(
        bbox,
        &[
            Component::at(deeper, 20, 20),
            Component::at(first_composite as u16 + 7, 0, 0),
        ],
        &[],
    ));

    let glyphs = records.len();
    // A monospaced tail, so the `hmtx` transform has a
    // `leftSideBearing[]` array to carry.
    CoverageFace {
        sfnt: synthetic_face(&records, glyphs as u16 - 3),
        stored_bboxes: bboxes + 1,
        overlaps: overlaps + 1,
    }
}

/// Re-pack one pair of adjacent identical flags in a simple glyph as a
/// `REPEAT` run of length 1, leaving the record exactly as long.
///
/// This is the whole of why "a WOFF2 reconstructs to the original bytes"
/// is not true for every font, in two bytes. The `glyf` transform stores
/// point *deltas*, not the flag byte-stream, so the reconstruction has
/// to re-encode the flags — and a run of exactly two identical flags has
/// two legal encodings of the same length: two plain bytes, which
/// `fontTools`' `compileDeltasGreedy` (and therefore this decoder)
/// writes, or `flag | REPEAT` followed by a count of 1, which some other
/// encoder may have written. Because both are two bytes, the record
/// length is unchanged, the table length is unchanged, and the
/// directory's `origLength` fit — the sharpest check the module has —
/// cannot see the difference.
///
/// Measured over 205 macOS system faces: 132 came back byte-identical,
/// 58 differed in their `glyf` glyph records for this reason, and 14
/// differed only in `head.checkSumAdjustment`. Every one of the 11 000+
/// glyphs compared semantically identical.
///
/// Returns `false` when the glyph has no such pair to fold.
#[must_use]
pub fn fold_a_flag_pair_into_repeat(record: &mut [u8]) -> bool {
    if record.len() < 10 {
        return false;
    }
    let contours = i16::from_be_bytes([record[0], record[1]]);
    if contours <= 0 {
        return false;
    }
    let n_contours = contours as usize;
    let mut p = 10;
    let mut points = 0usize;
    for _ in 0..n_contours {
        if record.len() < p + 2 {
            return false;
        }
        points = usize::from(u16::from_be_bytes([record[p], record[p + 1]])) + 1;
        p += 2;
    }
    if record.len() < p + 2 {
        return false;
    }
    let instructions = usize::from(u16::from_be_bytes([record[p], record[p + 1]]));
    p += 2 + instructions;

    // Walk the flag bytes, tracking how many points each accounts for,
    // and stop at the first run of *exactly* two plain identical bytes.
    let flags_at = p;
    let mut seen = 0usize;
    while seen < points {
        let Some(&flag) = record.get(p) else {
            return false;
        };
        if flag & 0x08 != 0 {
            let Some(&count) = record.get(p + 1) else {
                return false;
            };
            seen += 1 + usize::from(count);
            p += 2;
            continue;
        }
        let next = record.get(p + 1).copied();
        let after = record.get(p + 2).copied();
        let pair_is_a_run_of_two = next == Some(flag)
            && seen + 2 <= points
            && p > flags_at // never the glyph's first flag: OVERLAP_SIMPLE lives there
            && after != Some(flag);
        if pair_is_a_run_of_two {
            record[p] = flag | 0x08;
            record[p + 1] = 1;
            return true;
        }
        seen += 1;
        p += 1;
    }
    false
}

/// Rewrite every glyph record in an sfnt's `glyf` **in place**, then
/// repair the two checksums the edit invalidates.
///
/// `edit` is handed each glyph's slot and returns whether it changed
/// it; it must not change the slot's length, which is what keeps
/// `loca`, every table offset and the file's layout exactly as they
/// were. Returns how many glyphs it changed.
///
/// This is how a *renderable* fixture is derived from a bundled face —
/// the alternative, rebuilding the sfnt around new glyph data, would
/// mean re-laying-out `post`, `cmap` and everything else and would make
/// the fixture a statement about the rebuilder.
///
/// # Panics
///
/// Test support: panics on a font without `glyf` / `loca` / `head`.
pub fn patch_glyf_in_place(
    font: &mut [u8],
    mut edit: impl FnMut(usize, &mut [u8]) -> bool,
) -> usize {
    let num_tables = usize::from(u16::from_be_bytes([font[4], font[5]]));
    let where_is = |want: &[u8; 4]| -> (usize, usize, usize) {
        for i in 0..num_tables {
            let rec = 12 + i * 16;
            if &font[rec..rec + 4] == want {
                let off = u32::from_be_bytes(font[rec + 8..rec + 12].try_into().expect("offset"))
                    as usize;
                let len = u32::from_be_bytes(font[rec + 12..rec + 16].try_into().expect("length"))
                    as usize;
                return (rec, off, len);
            }
        }
        panic!("the face has no `{}` table", String::from_utf8_lossy(want));
    };
    let (glyf_rec, glyf_at, glyf_len) = where_is(b"glyf");
    let (_, loca_at, loca_len) = where_is(b"loca");
    let (_, head_at, _) = where_is(b"head");

    let index_format = u16::from_be_bytes([font[head_at + 50], font[head_at + 51]]);
    let entry = if index_format == 0 { 2 } else { 4 };
    let offsets: Vec<usize> = (0..loca_len / entry)
        .map(|i| {
            let o = loca_at + i * entry;
            if index_format == 0 {
                usize::from(u16::from_be_bytes([font[o], font[o + 1]])) * 2
            } else {
                u32::from_be_bytes(font[o..o + 4].try_into().expect("offset")) as usize
            }
        })
        .collect();

    let mut changed = 0usize;
    for i in 0..offsets.len().saturating_sub(1) {
        let (s, e) = (offsets[i], offsets[i + 1]);
        if e <= s {
            continue;
        }
        if edit(i, &mut font[glyf_at + s..glyf_at + e]) {
            changed += 1;
        }
    }

    // `glyf`'s stored checksum, and then the file's, which depends on
    // it. Both are computed exactly as `build_sfnt` computes them.
    let sum = checksum(&font[glyf_at..glyf_at + glyf_len]);
    font[glyf_rec + 4..glyf_rec + 8].copy_from_slice(&sum.to_be_bytes());
    font[head_at + 8..head_at + 12].fill(0);
    let adjustment = 0xB1B0_AFBAu32.wrapping_sub(checksum(font));
    font[head_at + 8..head_at + 12].copy_from_slice(&adjustment.to_be_bytes());
    changed
}

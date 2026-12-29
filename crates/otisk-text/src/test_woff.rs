//! GH #29 — deterministic in-test builder for a WOFF 1.0 container
//! wrapping an sfnt font, plus (GH #62) a WOFF2 *signature* over a
//! payload no decoder can read, for the malformed-container tests.
//!
//! **Provenance.** No binary `.woff` fixture is committed.
//! The containers are synthesized at test time from the crate's own
//! bundled faces — the same approach [`crate::test_ttc`] takes for
//! `ttcf` — so the bytes are a pure, byte-deterministic function of a
//! font the repo already carries and licenses, and no third-party
//! licensing entry is needed for a test asset.
//!
//! **Format.** W3C WOFF 1.0 §3–4: a 44-byte header, a table directory
//! of 20-byte entries sorted by tag, and each table's data stored
//! either verbatim or as its own zlib stream. [`encode_woff`]
//! compresses every table it can (falling back to verbatim storage
//! when zlib does not shrink the table, exactly as a real encoder must,
//! since §4.1 reads equal `compLength` / `origLength` as "stored") so
//! the decoder's *both* arms are exercised by any real face.
//!
//! Not public API — test support only, mirroring `test_ttc`.

/// Build a WOFF 1.0 container around the sfnt font program `font`.
///
/// Panics on a malformed input font: this is test support, and every
/// caller feeds it one of the crate's own bundled faces.
///
/// # Panics
///
/// If `font` is not a well-formed sfnt with a readable table directory.
#[must_use]
pub fn encode_woff(font: &[u8]) -> Vec<u8> {
    assert!(font.len() >= 12, "sfnt shorter than its header");
    let flavor = u32::from_be_bytes(font[0..4].try_into().expect("flavor"));
    let num_tables = usize::from(u16::from_be_bytes([font[4], font[5]]));
    assert!(num_tables > 0, "sfnt declares no tables");

    // (tag, origChecksum, source offset, original table bytes). The
    // source offset is carried because a WOFF's directory is tag-sorted
    // (§4.2) while its *data blocks* keep the source font's physical
    // order — and reproducing that order is what lets the decoder
    // reconstruct the original file byte-for-byte. An encoder that
    // reshuffled the data would produce a font with the same glyphs and
    // a different byte-string, which downstream is a different face
    // (`otisk-pdf`'s subset tag digests the whole face).
    let mut tables: Vec<(u32, u32, usize, &[u8])> = Vec::with_capacity(num_tables);
    for i in 0..num_tables {
        let rec = 12 + i * 16;
        let tag = u32::from_be_bytes(font[rec..rec + 4].try_into().expect("tag"));
        let checksum = u32::from_be_bytes(font[rec + 4..rec + 8].try_into().expect("checksum"));
        let off = u32::from_be_bytes(font[rec + 8..rec + 12].try_into().expect("offset")) as usize;
        let len = u32::from_be_bytes(font[rec + 12..rec + 16].try_into().expect("length")) as usize;
        tables.push((tag, checksum, off, &font[off..off + len]));
    }
    tables.sort_by_key(|t| t.0);
    // Data-block emission order: the source font's physical layout.
    let mut emission: Vec<usize> = (0..num_tables).collect();
    emission.sort_by_key(|&i| tables[i].2);

    // Compress each table; §4.1 stores a table verbatim when zlib does
    // not shrink it, signalled by compLength == origLength.
    let payloads: Vec<Vec<u8>> = tables
        .iter()
        .map(|(_, _, _, data)| {
            let z = miniz_oxide::deflate::compress_to_vec_zlib(data, 6);
            if z.len() < data.len() {
                z
            } else {
                (*data).to_vec()
            }
        })
        .collect();

    let dir_len = num_tables * 20;
    let data_start = 44 + dir_len;
    // Table data blocks are 4-byte aligned within the WOFF file too,
    // and are laid out in the source font's physical order.
    let mut offsets = vec![0usize; num_tables];
    let mut cursor = data_start;
    for &i in &emission {
        offsets[i] = cursor;
        cursor += payloads[i].len().next_multiple_of(4);
    }
    let total_len = cursor;
    // `totalSfntSize` is the size of the reconstructed sfnt: 12-byte
    // header + 16 bytes per directory entry + each table padded to 4.
    let total_sfnt: usize = 12
        + num_tables * 16
        + tables
            .iter()
            .map(|(_, _, _, d)| d.len().next_multiple_of(4))
            .sum::<usize>();

    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(b"wOFF");
    out.extend_from_slice(&flavor.to_be_bytes());
    out.extend_from_slice(&(total_len as u32).to_be_bytes());
    out.extend_from_slice(&(num_tables as u16).to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes()); // reserved
    out.extend_from_slice(&(total_sfnt as u32).to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes()); // majorVersion
    out.extend_from_slice(&0u16.to_be_bytes()); // minorVersion
    out.extend_from_slice(&0u32.to_be_bytes()); // metaOffset
    out.extend_from_slice(&0u32.to_be_bytes()); // metaLength
    out.extend_from_slice(&0u32.to_be_bytes()); // metaOrigLength
    out.extend_from_slice(&0u32.to_be_bytes()); // privOffset
    out.extend_from_slice(&0u32.to_be_bytes()); // privLength
    debug_assert_eq!(out.len(), 44);

    for (i, (tag, checksum, _, data)) in tables.iter().enumerate() {
        out.extend_from_slice(&tag.to_be_bytes());
        out.extend_from_slice(&(offsets[i] as u32).to_be_bytes());
        out.extend_from_slice(&(payloads[i].len() as u32).to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(&checksum.to_be_bytes());
    }
    debug_assert_eq!(out.len(), data_start);

    for &i in &emission {
        out.extend_from_slice(&payloads[i]);
        out.resize(out.len().next_multiple_of(4), 0);
    }
    out
}

/// Build bytes that sniff as WOFF 2.0 and are **not** a decodable
/// container: the 4-byte signature, a plausible `flavor`, and a
/// zero-filled remainder of the 48-byte WOFF2 header.
///
/// GH #62 wired [`crate::woff::to_sfnt`] to a real WOFF2 decoder, so
/// these bytes stopped being "a WOFF2" and became "a *broken* WOFF2" —
/// which is the more useful fixture, and the reason this helper stayed
/// rather than being deleted. Supporting a format must not turn into
/// accepting anything wearing its signature: a container with
/// `numTables = 0` and no table stream has to fail loudly at every
/// checked door and raise `W0004` at every open one, exactly as
/// unparseable bytes always did.
///
/// A *well-formed* WOFF2 of a real face is built by
/// [`crate::test_woff2::encode_woff2`].
#[must_use]
pub fn malformed_woff2_bytes(font: &[u8]) -> Vec<u8> {
    let mut out = b"wOF2".to_vec();
    // `flavor` — the sfnt version the WOFF2 claims to wrap.
    out.extend_from_slice(font.get(0..4).unwrap_or(&[0x00, 0x01, 0x00, 0x00]));
    // A plausible `length` and the rest of the 48-byte WOFF2 header,
    // zero-filled. Nothing reads past the signature.
    out.resize(48, 0);
    out
}

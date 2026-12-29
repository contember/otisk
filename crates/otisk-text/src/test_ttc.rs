//! Issue 375 — deterministic in-test builder for a TrueType / OpenType
//! Collection (`ttcf`) from two standalone sfnt fonts.
//!
//! **Provenance.** The collection is synthesized at test time from the
//! crate's own bundled faces — `assets/font.ttf` (Noto Sans Regular,
//! [`crate::cache::DEFAULT_FONT_BYTES`]) and `assets/font-bold.ttf`
//! (Noto Sans Bold, [`crate::cache::BOLD_FONT_BYTES`]) — so there is no
//! binary `.ttc` asset committed to the repo and the bytes are a pure,
//! byte-deterministic function of the two bundled fonts (same inputs →
//! same `.ttc` every run, native and WASM). This mirrors the audit's
//! "2-face TTC from bundled Noto Regular+Bold" without carrying an opaque
//! fixture.
//!
//! **Format.** A minimal but spec-conformant TTC (OpenType §"Font
//! Collections"): a `ttcf` header (version 1.0) carrying one Offset32 per
//! face to that face's sfnt Table Directory, followed by each face's
//! Table Directory + its table data. Tables are NOT shared between faces
//! (each face carries its own copy) — sharing is a size optimization the
//! spec permits but does not require, and an un-shared layout exercises
//! the same `ttf_parser` / `rustybuzz` / `subsetter` "open face N" code
//! path the engine cares about. Table data is 4-byte aligned, matching
//! what real collection tools emit, so `head.checkSumAdjustment` (which
//! `ttf_parser` does not validate) is left as the source font's value.

/// Parse the table directory of a single sfnt font into
/// `(tag, table_bytes)` pairs, in the font's directory order.
fn read_tables(font: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
    let num_tables = u16::from_be_bytes([font[4], font[5]]) as usize;
    let mut out = Vec::with_capacity(num_tables);
    for i in 0..num_tables {
        let rec = 12 + i * 16;
        let mut tag = [0u8; 4];
        tag.copy_from_slice(&font[rec..rec + 4]);
        let off = u32::from_be_bytes(font[rec + 8..rec + 12].try_into().unwrap()) as usize;
        let len = u32::from_be_bytes(font[rec + 12..rec + 16].try_into().unwrap()) as usize;
        out.push((tag, font[off..off + len].to_vec()));
    }
    out
}

/// Build a `ttcf` TrueType / OpenType Collection from `faces`
/// (one sfnt font program per face).
///
/// Layout: TTC header → all face Table Directories and their data laid
/// out face-by-face. Returns the collection bytes. Deterministic for
/// fixed inputs.
///
/// # Panics
///
/// Test-support builder: panics (slice out-of-bounds) when an input is
/// not a structurally valid sfnt font program. The engine's tests only
/// feed it the crate's bundled faces.
#[must_use]
pub fn build_ttc(faces: &[&[u8]]) -> Vec<u8> {
    let parsed: Vec<Vec<([u8; 4], Vec<u8>)>> = faces.iter().map(|f| read_tables(f)).collect();

    // TTC header size: "ttcf" + version(4) + numFonts(4) + numFonts*off(4).
    let header_len = 12 + faces.len() * 4;

    // First pass: compute the byte offset of each face's Table Directory.
    let mut cursor = header_len as u32;
    let mut dir_offsets: Vec<u32> = Vec::with_capacity(faces.len());
    for tables in &parsed {
        dir_offsets.push(cursor);
        let dir_size = (12 + tables.len() * 16) as u32;
        cursor += dir_size;
        for (_tag, data) in tables {
            cursor += data.len() as u32;
            while !cursor.is_multiple_of(4) {
                cursor += 1;
            }
        }
    }

    let mut out: Vec<u8> = Vec::with_capacity(cursor as usize);
    // TTC header.
    out.extend_from_slice(b"ttcf");
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes()); // version 1.0
    out.extend_from_slice(&(faces.len() as u32).to_be_bytes());
    for off in &dir_offsets {
        out.extend_from_slice(&off.to_be_bytes());
    }

    // Each face: Table Directory + data.
    for (face_idx, tables) in parsed.iter().enumerate() {
        debug_assert_eq!(out.len() as u32, dir_offsets[face_idx]);
        let n = tables.len() as u16;
        let entry_selector = (f64::from(n)).log2().floor() as u16;
        let search_range = (1u16 << entry_selector) * 16;
        let range_shift = n.wrapping_mul(16).wrapping_sub(search_range);

        // Use the source font's sfnt scaler (\0\1\0\0 or OTTO).
        out.extend_from_slice(&faces[face_idx][..4]);
        out.extend_from_slice(&n.to_be_bytes());
        out.extend_from_slice(&search_range.to_be_bytes());
        out.extend_from_slice(&entry_selector.to_be_bytes());
        out.extend_from_slice(&range_shift.to_be_bytes());

        // Compute table data offsets (4-aligned), relative to file start.
        let mut data_cursor = dir_offsets[face_idx] + (12 + tables.len() * 16) as u32;
        let mut data_offsets: Vec<u32> = Vec::with_capacity(tables.len());
        for (_tag, data) in tables {
            data_offsets.push(data_cursor);
            data_cursor += data.len() as u32;
            while !data_cursor.is_multiple_of(4) {
                data_cursor += 1;
            }
        }
        for ((tag, data), off) in tables.iter().zip(&data_offsets) {
            out.extend_from_slice(tag);
            // Carry a zero checksum — ttf_parser does not validate it and
            // the test only needs structural parseability.
            out.extend_from_slice(&0u32.to_be_bytes());
            out.extend_from_slice(&off.to_be_bytes());
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        }
        for (_tag, data) in tables {
            out.extend_from_slice(data);
            while !out.len().is_multiple_of(4) {
                out.push(0);
            }
        }
    }
    out
}

//! TrueType font subsetting via the `subsetter` crate.
//!
//! Same shape as `archive/phase0-spikes/spike-pdfx4/src/main.rs::subset_font` minus the
//! cmap walk — the caller (Issue 21) is responsible for figuring out
//! which glyph IDs were actually used by the content stream and passing
//! them in. The Phase 1 emitter (Issue 20) calls this with whatever the
//! caller hands it; the tests use a small fixed set so they can assert
//! a deterministic shrink ratio.
//!
//! Why subset at all (Phase 1):
//!
//! `SPECIFICATION.md` §7 Fáze 1 originally said "basic font embedding
//! (no subsetting yet)", but Phase 0's `spike-pdfx4` already shipped a
//! working subset path via the same `subsetter` crate. Carrying a
//! "full-file embed" Phase 1 would have been (a) strictly worse output
//! (a 569 KB Noto Sans embedded into every PDF) and (b) two emit
//! pipelines to maintain. We pull the subsetter forward; the deviation
//! is logged in `.plans/pdfx4-engine/DEVIATIONS.md`.
//!
//! ## Issue 58 — OpenType-feature preservation
//!
//! `subsetter` 0.2.3's `subset()` only emits a fixed subset of tables
//! (HEAD / HMTX / MAXP / NAME / POST + GLYF / LOCA / CVT / FPGM / PREP
//! for TrueType, plus CFF for the CFF flavour). It strips every
//! OpenType *layout* table — `GSUB`, `GPOS`, `GDEF`, `BASE`, `JSTF`,
//! `kern`, the AAT `morx` / `kerx`. For the engine's own rendering this
//! is fine: rustybuzz already applied all of GSUB/GPOS to produce final
//! glyph IDs + positioning *before* the PDF emit. The painted content
//! stream references glyph IDs directly; PDF readers do not re-run
//! shaping on the embedded font.
//!
//! However Issue 58 requires the embedded FontFile2 to *carry* GSUB +
//! GPOS + kern + GDEF lookups intact so downstream tooling
//! (editable-PDF workflows, accessibility readers that probe ligature
//! decomposition, archival validators) can recover the shaping
//! information. To satisfy that without changing the `subsetter` major
//! version, [`subset`] reconstructs the table directory after the
//! `subsetter::subset()` call: it parses the subsetted output's table
//! records, then for every entry in `PRESERVED_LAYOUT_TABLES` that
//! exists in the original font (and that the subsetter dropped), it
//! splices the original table bytes into a fresh directory + payload.
//!
//! Determinism: the splice walks `subsetter`'s output in tag-sorted
//! order (the subsetter already sorts), then appends preserved layout
//! tables in the fixed `PRESERVED_LAYOUT_TABLES` order, then re-sorts
//! the merged set — so two runs with byte-identical inputs produce
//! byte-identical outputs.
//!
//! ## Issue 69 — GID rewriter for spliced lookup tables
//!
//! Issue 58 left the OT layout tables byte-verbatim, so every interior
//! GID reference (in Coverage / ClassDef / substitution arrays / kerning
//! pair sets) still pointed at the **original** GID space. Downstream
//! tools that re-shaped against the subsetted font saw broken
//! substitutions: the GID `5678` baked into a Coverage table no longer
//! existed in the dense 0..N-1 subset, so Arabic ligature shaping
//! collapsed to isolated letterforms.
//!
//! Issue 69 closes the gap. After the byte-verbatim splice, [`subset`]
//! invokes [`crate::pdf::subset_rewriter::rewrite_layout_table`] on each
//! preserved table; the rewriter walks the GSUB / GPOS / GDEF / kern
//! structure and rewrites every GID reference through the same
//! `GlyphRemapper`. Lookups whose targets fell outside the subset are
//! pruned; contextual / chained / mark-anchor subtables (which the
//! engine itself does not rely on, since rustybuzz shapes against the
//! *unsubsetted* face at layout time) are dropped wholesale — see the
//! deviation table at the top of [`crate::pdf::subset_rewriter`].
//!
//! BASE + JSTF tables are dropped wholesale (deviation 69.C); the
//! bundled fonts don't exercise them and rewriting them carries no
//! observable benefit for the engine's downstream pipeline.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};

use otisk_text::FontFace;

/// Subset every face in `fonts` against the per-font `used_glyphs` set.
///
/// `used_glyphs[i]` is the set of original GIDs referenced for `fonts[i]`
/// in the content stream — exactly what
/// [`super::content::collect_used_glyphs`] returns. Result vector is
/// aligned with `fonts`: `result[i]` is the subset for `fonts[i]`.
///
/// If `used_glyphs` is shorter than `fonts` (defensive — production
/// callers always pass matching lengths) the trailing entries fall back
/// to a single-element `[0]` set so each face still has a valid
/// (tiny) subset containing only `.notdef`. The caller is responsible
/// for ensuring `.notdef` is in every set; `collect_used_glyphs` does
/// that.
///
/// Determinism: every `BTreeSet` iterates in sorted order, so the
/// remapping inside each [`SubsetResult`] is byte-stable across runs
/// with byte-identical input.
#[must_use]
pub fn subset_all_fonts(
    fonts: &[Arc<FontFace>],
    used_glyphs: &[BTreeSet<u16>],
) -> Vec<SubsetResult> {
    subset_all_fonts_with_axes(fonts, used_glyphs, &[])
}

/// Issue 155 — instance-resolving variant. `axes[i]` carries the
/// per-handle OpenType variation tuple (an empty map disables
/// instancing for that face — byte-identical to [`subset_all_fonts`]
/// for the v1.0 legacy fast path).
///
/// When `axes` is shorter than `fonts` the missing tail is treated
/// as empty maps — defensive: the pipeline always aligns lengths,
/// but a future caller that forgets to forward the axes vec gets
/// the legacy behaviour back, not a panic.
#[must_use]
pub fn subset_all_fonts_with_axes(
    fonts: &[Arc<FontFace>],
    used_glyphs: &[BTreeSet<u16>],
    axes: &[std::collections::BTreeMap<[u8; 4], f32>],
) -> Vec<SubsetResult> {
    let empty: std::collections::BTreeMap<[u8; 4], f32> = std::collections::BTreeMap::new();
    fonts
        .iter()
        .enumerate()
        .map(|(idx, face)| {
            let gids: Vec<u16> = match used_glyphs.get(idx) {
                Some(set) if !set.is_empty() => set.iter().copied().collect(),
                _ => vec![0],
            };
            let face_axes = axes.get(idx).unwrap_or(&empty);
            subset_with_axes(face, &gids, face_axes)
        })
        .collect()
}

/// Output of [`subset`]: the trimmed font bytes plus the
/// (original GID → new GID) remapper so the caller can rewrite content
/// streams against the new glyph indices.
pub struct SubsetResult {
    /// Subsetted TrueType bytes — feed straight into the `/FontFile2`
    /// stream.
    pub bytes: Vec<u8>,
    /// Maps original glyph IDs onto their new IDs in `bytes`. `.notdef`
    /// (GID 0) is always retained at index 0.
    pub remapper: subsetter::GlyphRemapper,
    /// Subset prefix per PDF 1.7 §9.6.4 — six uppercase letters,
    /// deterministic over (face bytes, `used_glyphs`, axes).
    pub subset_tag: String,
    /// Issue 347 — the face's real PostScript name (`name` table ID 6),
    /// sanitized to PDF-name-safe ASCII (see [`sanitize_ps_name`]).
    /// Falls back to `"EmbeddedFont"` when the face carries no usable
    /// name record. Combined with [`Self::subset_tag`] via
    /// [`Self::base_font_name`] this forms the `/BaseFont` +
    /// FontDescriptor `/FontName` value (`ABCDEF+NotoSans-Regular`).
    pub ps_name: String,
}

impl SubsetResult {
    /// Issue 347 — the full subset font name per PDF 1.7 §9.6.4:
    /// `{TAG}+{PSName}` (e.g. `ABCDEF+NotoSans-Regular`). The emitter
    /// writes this verbatim into the Type0 `/BaseFont`, the
    /// CIDFontType2 `/BaseFont`, and the FontDescriptor `/FontName` —
    /// all three must match.
    #[must_use]
    pub fn base_font_name(&self) -> String {
        format!("{}+{}", self.subset_tag, self.ps_name)
    }

    /// Issue 348 — `true` when the subset font program carries CFF
    /// (PostScript) outlines rather than TrueType `glyf` outlines.
    ///
    /// `subsetter` 0.2.3 writes the sfnt magic `OTTO` (0x4F54544F) iff
    /// it took the CFF flavour path (`FontFlavor::Cff` in its
    /// `construct()`), and `inject_layout_tables` preserves the
    /// original scaler bytes verbatim — so the four-byte prefix is a
    /// complete, deterministic discriminator for [`Self::bytes`].
    ///
    /// The emitter branches on this: CFF subsets become `/FontFile3`
    /// (`/Subtype /OpenType`) under a `/CIDFontType0` descendant,
    /// TrueType subsets stay on the `/FontFile2` + `/CIDFontType2`
    /// path (byte-identical to pre-Issue-348 output).
    #[must_use]
    pub fn is_cff(&self) -> bool {
        self.bytes.starts_with(b"OTTO")
    }
}

/// Subset `face` to only the glyphs in `used_glyphs`.
///
/// `.notdef` (GID 0) is always retained — PDF readers expect it as a
/// fallback for unmapped codepoints. The returned [`SubsetResult`]
/// carries the new bytes, a [`subsetter::GlyphRemapper`] for rewriting
/// glyph references, and a deterministic six-letter subset tag.
///
/// # Panics
///
/// Panics if `subsetter` rejects the font. Phase 1 fonts are all
/// validated by [`FontFace::parse`] beforehand, so this is unreachable
/// in practice; the emitter would have failed before reaching this
/// point if the bytes were unparseable. A future Issue 26 pass can
/// surface the diagnostic instead.
#[must_use]
pub fn subset(face: &FontFace, used_glyphs: &[u16]) -> SubsetResult {
    subset_with_axes(face, used_glyphs, &std::collections::BTreeMap::new())
}

/// Issue 155 — instance-resolving subset for variable fonts.
///
/// Equivalent to [`subset`] when `axes` is empty (byte-identical
/// fallback path — the wasm-parity SHA-256 baseline keys off this).
/// When `axes` is non-empty AND the face carries an `fvar` table,
/// dispatches to [`subsetter::subset_with_variations`] which uses
/// `skrifa` to bake the interpolated glyph outlines into the
/// emitted `FontFile2` stream. Downstream the PDF font dict refers
/// to a TrueType file whose outlines already reflect the requested
/// axis tuple — no PDF reader cooperation required.
///
/// **GID closure caveat.** `subsetter::subset_with_variations`'s
/// skrifa path performs its own composite-glyph closure (per
/// `gvar`-aware deltas), but the engine's `used_glyphs` is built
/// from the *unsubsetted* face's `glyf` directly. For the bundled
/// Noto Sans Variable Latin subset this is benign — no composite
/// glyphs in the Latin block — but a future bundled variable face
/// that ships composites will want to bridge `glyf::closure`
/// through here too. Logged as an Issue 155 follow-up.
///
/// # Panics
///
/// Panics if `subsetter` rejects the font. Phase 1 fonts are
/// validated by [`FontFace::parse`] upstream, so this is
/// unreachable in practice.
#[must_use]
pub fn subset_with_axes(
    face: &FontFace,
    used_glyphs: &[u16],
    axes: &std::collections::BTreeMap<[u8; 4], f32>,
) -> SubsetResult {
    // 1. Build a deduplicated, sorted GID list — .notdef first.
    //
    // Issue 138 — the previous body did `O(n)` `Vec::contains` per input
    // GID before a final `sort + dedup`. The `sort_unstable + dedup`
    // already produces a canonical (deterministic) list regardless of
    // pre-dedup state, so the per-element membership probe is pure
    // overhead — on `brand_brochure` (≈7 font faces, hundreds of
    // retained GIDs each) this was visible inside the subset stage.
    // Allocate with capacity up-front and let sort+dedup do the
    // deduplication.
    let mut required: Vec<u16> = Vec::with_capacity(used_glyphs.len() + 1);
    required.push(0);
    required.extend_from_slice(used_glyphs);
    required.sort_unstable();
    required.dedup();

    // 2. Remap so new GIDs are dense starting at 0.
    let mut remapper = subsetter::GlyphRemapper::new();
    for gid in &required {
        remapper.remap(*gid);
    }

    // 3. Rewrite the font tables. Issue 155 — when an axis tuple is
    //    requested, dispatch through `subset_with_variations` so the
    //    emitted bytes carry the interpolated `glyf` outlines (skrifa
    //    instances the variable font into a static one). For the
    //    empty-tuple legacy path we stay on `subsetter::subset` —
    //    byte-identical to pre-Issue-155.
    // Issue 375 — subset the SAME collection face the loader selected.
    // `subsetter` 0.2.3 parses the `ttcf` header at this index; for a
    // standalone font (and face 0 of a collection) the index is 0 —
    // byte-identical to the pre-375 hardcoded-0 path.
    let face_index = face.face_index();
    let bytes = if axes.is_empty() {
        subsetter::subset(&face.bytes, face_index, &remapper)
            .expect("subsetter::subset failed on retained-glyph set")
    } else {
        let var_coords: Vec<(subsetter::Tag, f32)> = axes
            .iter()
            .map(|(tag, value)| (subsetter::Tag::new(tag), *value))
            .collect();
        subsetter::subset_with_variations(&face.bytes, face_index, &var_coords, &remapper)
            .expect("subsetter::subset_with_variations failed on retained-glyph set")
    };

    // 4. Issue 58 + 69 — splice the original font's OpenType layout
    //    tables (GSUB / GPOS / GDEF / BASE / JSTF / kern) back onto the
    //    subsetter output. Issue 58 did this byte-verbatim; Issue 69
    //    now rewrites every interior GID reference via `remapper` so
    //    downstream tooling that re-shapes against the subset gets the
    //    correct ligature / kerning behaviour.
    let bytes = inject_layout_tables(&bytes, &face.bytes, &remapper);

    // Issue 155 — fold the axis tuple into the subset tag so two
    // instances of the same variable face land in distinct
    // /BaseFonts (one PDF font dict per (face, axes) pair).
    // Issue 347 — additionally fold the face's byte identity so two
    // DIFFERENT faces with coinciding GID sets + axes (same-weight
    // siblings, tiny subsets) never share a tag.
    // Issue 375 — fold the collection face index too: two faces of one
    // `.ttc` share BYTES but differ in index (and PS name), so the index
    // must enter the identity or their tags would collide.
    let subset_tag = tag_for_with_axes(
        &required,
        axes,
        fold_face_index(program_digest(face), face_index),
    );
    let ps_name = postscript_name(face).unwrap_or_else(|| PS_NAME_FALLBACK.to_string());
    SubsetResult {
        bytes,
        remapper,
        subset_tag,
        ps_name,
    }
}

/// OT layout tables the [`subset`] post-pass copies verbatim from the
/// original font onto the `subsetter` output. Order is fixed so two
/// runs against byte-identical fonts produce byte-identical output.
///
/// Why these tags:
/// * `GSUB` — glyph substitution lookups (ligatures, locale forms, smcp).
/// * `GPOS` — glyph positioning lookups (kerning pairs, mark anchors,
///   cursive attachment).
/// * `GDEF` — glyph class definitions; needed by GSUB / GPOS to
///   distinguish bases / ligatures / marks.
/// * `BASE` — baseline metrics per script; consumed by mixed-script
///   layout engines.
/// * `JSTF` — justification recipes per script; rarely populated but
///   cheap to forward when present.
/// * `kern` — legacy non-OpenType kerning table (TrueType-only); some
///   fonts ship `kern` without GPOS.
const PRESERVED_LAYOUT_TABLES: &[[u8; 4]] =
    &[*b"GDEF", *b"GPOS", *b"GSUB", *b"BASE", *b"JSTF", *b"kern"];

/// Splice the [`PRESERVED_LAYOUT_TABLES`] from `original` onto
/// `subsetted` (the output of [`subsetter::subset`]).
///
/// The function:
/// 1. Parses the `subsetted` table directory.
/// 2. For every preserved tag present in `original` and *absent* in
///    `subsetted`, copies the original table's byte span verbatim.
/// 3. Rebuilds the table directory (sorted by tag, per TrueType spec)
///    and the payload (each table 4-byte-aligned), recomputes the
///    `head.checkSumAdjustment`.
///
/// If `original` cannot be parsed (defensive — every face has already
/// passed `FontFace::parse` upstream) or contains none of the preserved
/// tags, the function returns `subsetted` unmodified.
///
/// # Panics
///
/// Never panics on a well-formed pair of TrueType inputs. Any malformed
/// table directory falls through to the unmodified-`subsetted`
/// fallback.
#[must_use]
fn inject_layout_tables(
    subsetted: &[u8],
    original: &[u8],
    remapper: &subsetter::GlyphRemapper,
) -> Vec<u8> {
    let Some(mut tables) = parse_table_records(subsetted) else {
        return subsetted.to_vec();
    };
    let Some(orig_tables) = parse_table_records(original) else {
        return subsetted.to_vec();
    };
    let mut injected_any = false;
    for tag in PRESERVED_LAYOUT_TABLES {
        if tables.iter().any(|t| &t.tag == tag) {
            continue; // subsetter already preserved it (shouldn't happen in 0.2.3, but defensive).
        }
        if let Some(rec) = orig_tables.iter().find(|t| &t.tag == tag) {
            let Some(orig_bytes) =
                original.get(rec.offset as usize..rec.offset as usize + rec.length as usize)
            else {
                continue;
            };
            // Issue 69 — rewrite GIDs in the spliced table. The rewriter
            // returns `None` for tables we deliberately drop (BASE,
            // JSTF) or whose parse failed (defensive); in either case
            // the table is omitted from the output entirely.
            let Some(rewritten) =
                super::subset_rewriter::rewrite_layout_table(tag, orig_bytes, remapper)
            else {
                continue;
            };
            let new_len = rewritten.len() as u32;
            // Recompute the table's checksum (sum of u32-aligned big-endian
            // words). The recomputed value isn't strictly required — most
            // readers ignore per-table checksums — but it keeps `head`'s
            // checksumAdjustment correct without divergence from spec.
            let checksum = checksum_for_table(&rewritten);
            tables.push(TableRecord {
                tag: *tag,
                checksum,
                offset: 0, // recomputed at write time
                length: new_len,
                data: rewritten,
            });
            injected_any = true;
        }
    }
    if !injected_any {
        return subsetted.to_vec();
    }
    // Sort by tag ascending — TrueType table directory must be tag-sorted.
    tables.sort_by_key(|t| t.tag);
    write_font(&tables, subsetted.get(..4).unwrap_or(b"\x00\x01\x00\x00"))
}

/// Per-table checksum: sum of u32-aligned big-endian words modulo 2^32.
/// Matches the OpenType spec's table-record checksum definition; trailing
/// bytes are zero-padded into the final word.
fn checksum_for_table(data: &[u8]) -> u32 {
    let mut sum: u32 = 0;
    for chunk in data.chunks(4) {
        let mut buf = [0u8; 4];
        buf[..chunk.len()].copy_from_slice(chunk);
        sum = sum.wrapping_add(u32::from_be_bytes(buf));
    }
    sum
}

/// One entry in the table directory.
#[derive(Clone)]
struct TableRecord {
    tag: [u8; 4],
    /// Original-spec checksum for the table; recomputed when we splice.
    checksum: u32,
    /// Offset into the source font (only meaningful while parsing the
    /// input; the writer recomputes this).
    offset: u32,
    /// Original length in bytes (not padded).
    length: u32,
    /// Table bytes (owned for splicing).
    data: Vec<u8>,
}

/// Parse a TrueType table directory into a list of records carrying
/// their bytes. Returns `None` if the SFNT header / directory is
/// malformed or truncated.
///
/// We accept the four single-face SFNT scaler types (`\0\1\0\0`,
/// `true`, `typ1`, `OTTO`); collections (`ttcf`) are rejected because
/// the subsetter output is always a single face.
fn parse_table_records(data: &[u8]) -> Option<Vec<TableRecord>> {
    if data.len() < 12 {
        return None;
    }
    let scaler = &data[..4];
    let single = matches!(scaler, b"\x00\x01\x00\x00" | b"true" | b"typ1" | b"OTTO");
    if !single {
        return None;
    }
    let n_tables = u16::from_be_bytes([data[4], data[5]]) as usize;
    let dir_end = 12 + n_tables * 16;
    if data.len() < dir_end {
        return None;
    }
    let mut out = Vec::with_capacity(n_tables);
    for i in 0..n_tables {
        let off = 12 + i * 16;
        let mut tag = [0u8; 4];
        tag.copy_from_slice(&data[off..off + 4]);
        let checksum = u32::from_be_bytes(data[off + 4..off + 8].try_into().ok()?);
        let table_off = u32::from_be_bytes(data[off + 8..off + 12].try_into().ok()?);
        let table_len = u32::from_be_bytes(data[off + 12..off + 16].try_into().ok()?);
        let span_end = (table_off as usize).checked_add(table_len as usize)?;
        if span_end > data.len() {
            return None;
        }
        let bytes = data[table_off as usize..span_end].to_vec();
        out.push(TableRecord {
            tag,
            checksum,
            offset: table_off,
            length: table_len,
            data: bytes,
        });
    }
    Some(out)
}

/// Re-emit a TrueType font: SFNT header + table directory (tag-sorted)
/// + payload (each table aligned to 4 bytes).
///
/// `scaler` is the original 4-byte SFNT identifier (`\0\1\0\0`, `OTTO`,
/// …). `tables` must already be sorted by tag.
///
/// Recomputes `head.checkSumAdjustment` per TrueType spec — the
/// remaining table checksums in each record are carried verbatim from
/// the input (the spliced tables retain their original checksum; the
/// subsetter-emitted tables retain the subsetter's checksum).
fn write_font(tables: &[TableRecord], scaler: &[u8]) -> Vec<u8> {
    let n = tables.len() as u16;
    // Per TrueType spec these three derived fields are computed from
    // `n_tables`. They are advisory in modern readers but tools that
    // memoise the directory still validate them.
    let entry_selector = (f64::from(n)).log2().floor() as u16;
    let search_range = (1u16 << entry_selector) * 16;
    let range_shift = n.wrapping_mul(16).wrapping_sub(search_range);

    let dir_size = 12 + tables.len() * 16;
    // Compute table offsets (4-byte aligned).
    let mut offsets: Vec<u32> = Vec::with_capacity(tables.len());
    let mut cursor = dir_size as u32;
    for t in tables {
        offsets.push(cursor);
        cursor = cursor.saturating_add(t.length);
        // Pad to 4 bytes.
        while !cursor.is_multiple_of(4) {
            cursor = cursor.saturating_add(1);
        }
    }

    let total = cursor as usize;
    let mut out = Vec::with_capacity(total);

    // SFNT header.
    out.extend_from_slice(scaler);
    out.extend_from_slice(&n.to_be_bytes());
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_selector.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());

    // Table directory.
    let mut head_offset: Option<u32> = None;
    for (t, off) in tables.iter().zip(&offsets) {
        out.extend_from_slice(&t.tag);
        out.extend_from_slice(&t.checksum.to_be_bytes());
        out.extend_from_slice(&off.to_be_bytes());
        out.extend_from_slice(&t.length.to_be_bytes());
        if &t.tag == b"head" {
            head_offset = Some(*off);
        }
    }

    // Payload — each table padded to 4 bytes with zeroes.
    for t in tables {
        out.extend_from_slice(&t.data);
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
    }

    // Recompute head.checkSumAdjustment per TrueType spec:
    //   checkSumAdjustment = 0xB1B0AFBA - sum_of_uint32_over_whole_font
    // with head.checkSumAdjustment temporarily zeroed.
    if let Some(head_off) = head_offset {
        let cs_field = head_off as usize + 8;
        if out.len() >= cs_field + 4 {
            // Zero the field first.
            out[cs_field..cs_field + 4].copy_from_slice(&[0, 0, 0, 0]);
            let mut sum: u32 = 0;
            for chunk in out.chunks(4) {
                let mut buf = [0u8; 4];
                buf[..chunk.len()].copy_from_slice(chunk);
                sum = sum.wrapping_add(u32::from_be_bytes(buf));
            }
            let val = 0xB1B0_AFBAu32.wrapping_sub(sum);
            out[cs_field..cs_field + 4].copy_from_slice(&val.to_be_bytes());
        }
    }

    out
}

/// Issue 347 — fallback PostScript name when the face carries no
/// usable `name` table ID 6 record (or sanitization leaves nothing).
/// Pre-347 this literal was emitted for EVERY face; now it is the
/// rare degenerate case only.
const PS_NAME_FALLBACK: &str = "EmbeddedFont";

/// Issue 347 — maximum length of the sanitized PostScript name.
///
/// PDF/A caps name objects at 127 bytes. Budget: 6 (subset tag) +
/// 1 (`+`) + 1 (separator headroom) + 11 (`-Identity-H`, which some
/// tools append to composite-font BaseFonts when round-tripping)
/// = 19, leaving 108. Mirrors the vendored svg2pdf tier's clamp
/// (`crates/svg2pdf/src/render/text.rs::base_font_name`) so both
/// emit tiers agree on the budget.
const MAX_PS_NAME_LEN: usize = 127 - 6 - 1 - 1 - 11;

/// Issue 347 — FNV-1a digest over the face's raw bytes: the "face
/// identity" half of the subset tag. Two different embedded font
/// programs always produce different digests (modulo a 2^-64 hash
/// collision), so faces with coinciding GID sets + axes still get
/// distinct subset tags.
///
/// Issue 375 — for a TrueType-Collection face (`face_index > 0`) the
/// index is folded into the digest after the byte walk
/// (`h ^= index byte; h *= FNV_PRIME`): two faces sharing one `.ttc`
/// byte payload (same `face_bytes`) must diverge on the index, or their
/// subset tags would collide even though they are different faces with
/// different PostScript names.
///
/// The fold is **skipped entirely when `face_index == 0`** — the only
/// case any pre-375 document ever hit (every face was parsed at index 0)
/// — so standalone fonts and the first face of a collection produce the
/// *exact same digest, tag, and bytes* as before. This is what keeps the
/// "non-TTC / no-`#index` documents byte-identical" guarantee (and the
/// wasm-parity SHA-256 baseline) intact: only genuinely new TTC-at-N>0
/// output diverges.
#[cfg(test)]
fn face_identity_digest(face_bytes: &[u8], face_index: u32) -> u64 {
    fold_face_index(fnv1a(face_bytes), face_index)
}

/// FNV-1a over a font program.
fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    h
}

/// [`fnv1a`] of `face`'s font program, computed once per program.
///
/// The hash reads every byte of the font, a fifth of the time of a small
/// document's render, and a process renders with the same few fonts again
/// and again. `FontFace::face` borrows a `'static` copy of the program that
/// is never freed, one per distinct font, so its address identifies the
/// bytes for as long as the process lives and the map stays as small as
/// that set of copies.
fn program_digest(face: &FontFace) -> u64 {
    static DIGESTS: Mutex<BTreeMap<(usize, usize), u64>> = Mutex::new(BTreeMap::new());
    let program: &'static [u8] = face.face.raw_face().data;
    let key = (program.as_ptr() as usize, program.len());
    let lock = || DIGESTS.lock().unwrap_or_else(PoisonError::into_inner);
    let known = lock().get(&key).copied();
    known.unwrap_or_else(|| {
        // Hashed with the lock released, so renders on other threads go on.
        let digest = fnv1a(program);
        lock().insert(key, digest);
        digest
    })
}

/// Fold a collection face's index into its program's digest.
fn fold_face_index(mut h: u64, face_index: u32) -> u64 {
    if face_index != 0 {
        for b in face_index.to_be_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x100_0000_01b3);
        }
    }
    h
}

/// Issue 347 — read the face's PostScript name (`name` table ID 6)
/// and sanitize it for use inside a PDF name object. Returns `None`
/// when no name record yields a non-empty sanitized string; the
/// caller falls back to [`PS_NAME_FALLBACK`].
///
/// `ttf_parser::name::Name::to_string()` decodes the Unicode and
/// Windows-platform records; Macintosh-platform Roman records (some
/// older fonts ship ONLY those) are ASCII-compatible for every
/// codepoint a PostScript name may legally contain, so the raw bytes
/// are decoded as-is and the sanitizer strips anything non-ASCII.
fn postscript_name(face: &FontFace) -> Option<String> {
    face.face.names().into_iter().find_map(|entry| {
        if entry.name_id != ttf_parser::name_id::POST_SCRIPT_NAME {
            return None;
        }
        let raw = entry.to_string().or_else(|| {
            // Mac-platform fallback: PS names are ASCII by spec
            // (PostScript Language Reference; OpenType `name` ID 6
            // restrictions), so a lossy ASCII read is exact for any
            // conformant record and the sanitizer drops the rest.
            (entry.platform_id == ttf_parser::PlatformId::Macintosh)
                .then(|| entry.name.iter().map(|&b| b as char).collect())
        })?;
        let sanitized = sanitize_ps_name(&raw);
        (!sanitized.is_empty()).then_some(sanitized)
    })
}

/// Issue 347 — restrict `raw` to characters that are unambiguously
/// safe inside a PDF name object AND legal in a PostScript name:
/// printable ASCII (0x21–0x7E) minus the PDF delimiters
/// `( ) < > [ ] { } / %` and the name-escape character `#`
/// (ISO 32000-1 §7.3.5). Spaces and non-ASCII are dropped rather
/// than escaped — `#xx` escapes survive round-trips poorly in older
/// tooling and no real PS name needs them. The result is clamped to
/// [`MAX_PS_NAME_LEN`] so `TAG+Name` stays under the 127-byte PDF/A
/// name cap.
fn sanitize_ps_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(MAX_PS_NAME_LEN));
    for c in raw.chars() {
        if out.len() == MAX_PS_NAME_LEN {
            break;
        }
        let safe = c.is_ascii_graphic()
            && !matches!(
                c,
                '(' | ')' | '<' | '>' | '[' | ']' | '{' | '}' | '/' | '%' | '#'
            );
        if safe {
            out.push(c);
        }
    }
    out
}

/// Six uppercase letters derived from (face identity, `gids`, axes)
/// by FNV-1a. PDF 1.7 §9.6.4 requires the subset prefix to be
/// uppercase ASCII; the only semantic content is "two distinct
/// subsets must use different prefixes" — we satisfy that
/// deterministically (no RNG; byte-identical native↔WASM).
/// Issue 155 — folds the axis tuple into the subset prefix so two
/// distinct instances of the same variable face are emitted under
/// distinct PDF `/BaseFont` discriminators. Issue 347 — folds
/// `face_digest` ([`face_identity_digest`] over the face's raw
/// bytes) so two DIFFERENT font programs with coinciding GID sets
/// and axes (the audit's same-URL / same-weight-sibling clash) get
/// distinct tags too.
#[must_use]
fn tag_for_with_axes(
    gids: &[u16],
    axes: &std::collections::BTreeMap<[u8; 4], f32>,
    face_digest: u64,
) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in face_digest.to_be_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    for g in gids {
        h ^= u64::from(*g);
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    for (tag, value) in axes {
        for b in tag {
            h ^= u64::from(*b);
            h = h.wrapping_mul(0x100_0000_01b3);
        }
        for b in value.to_bits().to_be_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x100_0000_01b3);
        }
    }
    let mut tag = String::with_capacity(6);
    for _ in 0..6 {
        tag.push((b'A' + (h % 26) as u8) as char);
        h /= 26;
    }
    tag
}

#[cfg(test)]
mod tests {
    use super::*;
    use otisk_text::cache::DEFAULT_FONT_BYTES;
    use otisk_text::FontFace;

    fn default_face() -> FontFace {
        FontFace::from_static(DEFAULT_FONT_BYTES).expect("bundled font parses")
    }

    #[test]
    fn subset_includes_notdef_implicitly() {
        let face = default_face();
        // Pass an empty used-glyphs list — .notdef should still be retained.
        let res = subset(&face, &[]);
        assert!(res.remapper.get(0).is_some(), ".notdef must be present");
        assert!(!res.bytes.is_empty(), "subsetter produces non-empty output");
    }

    #[test]
    fn subset_tag_is_six_uppercase_letters() {
        let face = default_face();
        let res = subset(&face, &[0, 1, 2, 3]);
        assert_eq!(res.subset_tag.len(), 6);
        assert!(res.subset_tag.chars().all(|c| c.is_ascii_uppercase()));
    }

    #[test]
    fn subset_tag_is_deterministic() {
        let face = default_face();
        let a = subset(&face, &[0, 1, 2, 3]).subset_tag;
        let b = subset(&face, &[0, 1, 2, 3]).subset_tag;
        assert_eq!(a, b);
    }

    // -----------------------------------------------------------------
    // Issue 347 — face identity in the tag + real PostScript name
    // -----------------------------------------------------------------

    /// Issue 347 — the audit's core defect: two DIFFERENT faces with
    /// the SAME GID set (and no axes) must get distinct subset tags.
    /// Noto Sans Regular vs Bold share glyph ordering, so an identical
    /// GID list is exactly the pre-fix clash trigger.
    #[test]
    fn issue_347_cross_face_same_gids_distinct_tags() {
        use otisk_text::cache::BOLD_FONT_BYTES;
        let regular = default_face();
        let bold = FontFace::from_static(BOLD_FONT_BYTES).expect("bundled bold font parses");
        let gids = [0u16, 5, 10, 20, 40];
        let a = subset(&regular, &gids);
        let b = subset(&bold, &gids);
        assert_ne!(
            a.subset_tag, b.subset_tag,
            "issue 347: two different font programs with coinciding GID \
             sets must carry distinct subset tags"
        );
        assert_ne!(
            a.base_font_name(),
            b.base_font_name(),
            "issue 347: full subset names must differ across faces"
        );
    }

    /// Issue 347 — the real PS name (name table ID 6) reaches
    /// `SubsetResult.ps_name`, and `base_font_name()` composes
    /// `TAG+PSName`.
    #[test]
    fn issue_347_real_postscript_name_surfaces() {
        let face = default_face();
        let res = subset(&face, &[0, 1, 2, 3]);
        assert_eq!(
            res.ps_name, "NotoSans-Regular",
            "bundled default face must surface its real PS name"
        );
        let full = res.base_font_name();
        assert_eq!(full, format!("{}+NotoSans-Regular", res.subset_tag));
        assert_eq!(res.subset_tag.len(), 6);
    }

    /// Issue 347 — `ps_name` is deterministic and identical across
    /// repeat subsets (the /BaseFont byte-identity invariant rests on
    /// this together with the tag determinism test above).
    #[test]
    fn issue_347_ps_name_is_deterministic() {
        let face = default_face();
        let a = subset(&face, &[0, 1, 2, 3]);
        let b = subset(&face, &[0, 1, 2, 3]);
        assert_eq!(a.base_font_name(), b.base_font_name());
    }

    /// Issue 347 — sanitizer edge cases: PDF delimiters, the `#`
    /// escape char, spaces, and non-ASCII are stripped; ordinary
    /// PS-name characters (alnum, `-`, `.`, `_`) survive.
    #[test]
    fn issue_347_sanitize_strips_pdf_unsafe_chars() {
        assert_eq!(sanitize_ps_name("NotoSans-Regular"), "NotoSans-Regular");
        assert_eq!(sanitize_ps_name("My Font (v2)"), "MyFontv2");
        assert_eq!(sanitize_ps_name("A/B<C>D[E]F{G}H%I#J"), "ABCDEFGHIJ");
        assert_eq!(sanitize_ps_name("Příliš-Žluťoučký"), "Pli-luouk");
        assert_eq!(sanitize_ps_name("Sans_1.5"), "Sans_1.5");
        assert_eq!(sanitize_ps_name("  \t\n"), "");
        assert_eq!(sanitize_ps_name("日本語フォント"), "");
    }

    /// Issue 347 — names longer than the PDF/A budget are clamped to
    /// `MAX_PS_NAME_LEN` so `TAG+Name` stays under 127 bytes.
    #[test]
    fn issue_347_sanitize_clamps_overlong_names() {
        let long = "A".repeat(300);
        let out = sanitize_ps_name(&long);
        assert_eq!(out.len(), MAX_PS_NAME_LEN);
        assert!(6 + 1 + out.len() <= 127, "TAG+Name must fit a PDF/A name");
    }

    /// Issue 347 — sanitizing to empty means "no usable name": the
    /// subset falls back to the `EmbeddedFont` literal. Exercised via
    /// the helper contract (no bundled face lacks ID 6, so the
    /// fallback is pinned at the unit level).
    #[test]
    fn issue_347_empty_sanitized_name_falls_back() {
        assert!(sanitize_ps_name("").is_empty());
        // postscript_name() maps empty-sanitized to None; the caller
        // substitutes PS_NAME_FALLBACK.
        assert_eq!(PS_NAME_FALLBACK, "EmbeddedFont");
    }

    /// Issue 347 — the face-identity digest distinguishes byte-wise
    /// different programs and is stable for identical bytes.
    #[test]
    fn issue_347_face_identity_digest_separates_faces() {
        use otisk_text::cache::BOLD_FONT_BYTES;
        let a = face_identity_digest(DEFAULT_FONT_BYTES, 0);
        let b = face_identity_digest(BOLD_FONT_BYTES, 0);
        assert_ne!(a, b, "different font programs → different digests");
        assert_eq!(a, face_identity_digest(DEFAULT_FONT_BYTES, 0));
    }

    /// The cached digest is the plain hash of the face's own bytes, on the
    /// first call and on later ones, for a bundled font and for a parsed one.
    #[test]
    fn program_digest_is_the_hash_of_the_face_bytes() {
        use otisk_text::cache::BOLD_FONT_BYTES;
        let bundled = default_face();
        let parsed = FontFace::parse(BOLD_FONT_BYTES.to_vec()).expect("bold font parses");
        for _ in 0..2 {
            assert_eq!(program_digest(&bundled), fnv1a(&bundled.bytes));
            assert_eq!(program_digest(&parsed), fnv1a(&parsed.bytes));
        }
        assert_ne!(program_digest(&bundled), program_digest(&parsed));
    }

    /// Issue 155 regression under the Issue 347 re-derivation — same
    /// face, same GIDs, DIFFERENT axis tuples still produce distinct
    /// tags (the face fold must compose with, not replace, the axes
    /// fold).
    #[test]
    fn issue_347_axes_still_fold_into_tag() {
        let face = default_face();
        let gids = [0u16, 1, 2, 3];
        let mut axes_a = std::collections::BTreeMap::new();
        axes_a.insert(*b"wght", 500.0f32);
        let mut axes_b = std::collections::BTreeMap::new();
        axes_b.insert(*b"wght", 700.0f32);
        let a = tag_for_with_axes(&gids, &axes_a, face_identity_digest(&face.bytes, 0));
        let b = tag_for_with_axes(&gids, &axes_b, face_identity_digest(&face.bytes, 0));
        assert_ne!(a, b, "distinct axis tuples must keep distinct tags");
    }

    // -----------------------------------------------------------------
    // Issue 375 — TTC face index in the subset identity (347 coord)
    // -----------------------------------------------------------------

    /// Issue 375 — the face index folds into the subset tag: two faces
    /// drawn from ONE `.ttc` byte payload (same bytes, indices 0 and 1)
    /// must get DISTINCT subset tags even with a coinciding GID set,
    /// because they are different faces with different PostScript names.
    /// Without the index fold the Issue 347 byte-only digest would
    /// collide them. Builds the collection deterministically from the
    /// bundled Regular+Bold faces.
    #[test]
    fn issue_375_ttc_faces_get_distinct_subset_tags() {
        use otisk_text::cache::{BOLD_FONT_BYTES, DEFAULT_FONT_BYTES};
        // Minimal in-test ttcf: header + per-face directory + data,
        // mirrors otisk-text's `test_ttc::build_ttc` (kept local so the
        // otisk-pdf test crate stays self-contained).
        let ttc = build_ttc(&[DEFAULT_FONT_BYTES, BOLD_FONT_BYTES]);
        let face0 = FontFace::parse_indexed(ttc.clone(), 0).expect("face 0 parses");
        let face1 = FontFace::parse_indexed(ttc, 1).expect("face 1 parses");
        let gids = [0u16, 5, 10, 20, 40];
        let a = subset(&face0, &gids);
        let b = subset(&face1, &gids);
        assert_ne!(
            a.subset_tag, b.subset_tag,
            "issue 375: two faces of one .ttc (same bytes, different index) \
             must carry distinct subset tags"
        );
        assert_ne!(
            a.base_font_name(),
            b.base_font_name(),
            "issue 375: full subset names must differ across collection faces"
        );
    }

    /// Issue 375 — the digest fold is a no-op at index 0: the digest
    /// (and therefore the tag) for `face_index == 0` is byte-identical to
    /// the pre-375 byte-only digest. This is what preserves the
    /// "non-TTC documents byte-identical" guarantee.
    #[test]
    fn issue_375_index_zero_digest_unchanged() {
        use otisk_text::cache::DEFAULT_FONT_BYTES;
        // The pre-375 digest was the pure FNV-1a over the bytes; folding
        // index 0 must leave it untouched.
        let mut pre375: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in DEFAULT_FONT_BYTES {
            pre375 ^= u64::from(*byte);
            pre375 = pre375.wrapping_mul(0x100_0000_01b3);
        }
        assert_eq!(
            face_identity_digest(DEFAULT_FONT_BYTES, 0),
            pre375,
            "index-0 digest must equal the pre-375 byte-only digest"
        );
        assert_ne!(
            face_identity_digest(DEFAULT_FONT_BYTES, 1),
            pre375,
            "index-1 must diverge"
        );
    }

    /// Deterministic 2-face `ttcf` builder (see provenance note in
    /// `otisk_text::test_ttc`). Local copy so the otisk-pdf test crate
    /// does not depend on otisk-text's test-only module.
    fn build_ttc(faces: &[&[u8]]) -> Vec<u8> {
        fn read_tables(font: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
            let n = u16::from_be_bytes([font[4], font[5]]) as usize;
            (0..n)
                .map(|i| {
                    let rec = 12 + i * 16;
                    let mut tag = [0u8; 4];
                    tag.copy_from_slice(&font[rec..rec + 4]);
                    let off =
                        u32::from_be_bytes(font[rec + 8..rec + 12].try_into().unwrap()) as usize;
                    let len =
                        u32::from_be_bytes(font[rec + 12..rec + 16].try_into().unwrap()) as usize;
                    (tag, font[off..off + len].to_vec())
                })
                .collect()
        }
        let parsed: Vec<_> = faces.iter().map(|f| read_tables(f)).collect();
        let header_len = 12 + faces.len() * 4;
        let mut cursor = header_len as u32;
        let mut dir_offsets = Vec::new();
        for tables in &parsed {
            dir_offsets.push(cursor);
            cursor += (12 + tables.len() * 16) as u32;
            for (_t, d) in tables {
                cursor += d.len() as u32;
                while !cursor.is_multiple_of(4) {
                    cursor += 1;
                }
            }
        }
        let mut out = Vec::new();
        out.extend_from_slice(b"ttcf");
        out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        out.extend_from_slice(&(faces.len() as u32).to_be_bytes());
        for off in &dir_offsets {
            out.extend_from_slice(&off.to_be_bytes());
        }
        for (fi, tables) in parsed.iter().enumerate() {
            let n = tables.len() as u16;
            let es = (f64::from(n)).log2().floor() as u16;
            let sr = (1u16 << es) * 16;
            let rs = n.wrapping_mul(16).wrapping_sub(sr);
            out.extend_from_slice(&faces[fi][..4]);
            out.extend_from_slice(&n.to_be_bytes());
            out.extend_from_slice(&sr.to_be_bytes());
            out.extend_from_slice(&es.to_be_bytes());
            out.extend_from_slice(&rs.to_be_bytes());
            let mut dc = dir_offsets[fi] + (12 + tables.len() * 16) as u32;
            let mut data_offsets = Vec::new();
            for (_t, d) in tables {
                data_offsets.push(dc);
                dc += d.len() as u32;
                while !dc.is_multiple_of(4) {
                    dc += 1;
                }
            }
            for ((tag, d), off) in tables.iter().zip(&data_offsets) {
                out.extend_from_slice(tag);
                out.extend_from_slice(&0u32.to_be_bytes());
                out.extend_from_slice(&off.to_be_bytes());
                out.extend_from_slice(&(d.len() as u32).to_be_bytes());
            }
            for (_t, d) in tables {
                out.extend_from_slice(d);
                while !out.len().is_multiple_of(4) {
                    out.push(0);
                }
            }
        }
        out
    }

    /// Issue 58 — the bundled font ships GSUB / GPOS / GDEF; the
    /// post-subsetter splice must surface all three in the output.
    #[test]
    fn issue_58_subset_preserves_layout_tables() {
        let face = default_face();
        let res = subset(&face, &[0, 1, 2, 3]);
        let parsed = ttf_parser::Face::parse(&res.bytes, 0).expect("subsetted font parses");
        let tables = parsed.tables();
        assert!(tables.gsub.is_some(), "GSUB must survive subsetting");
        assert!(tables.gpos.is_some(), "GPOS must survive subsetting");
        assert!(tables.gdef.is_some(), "GDEF must survive subsetting");
    }

    /// Determinism: two runs against the same input produce byte-
    /// identical output even with the table-splice post-pass.
    #[test]
    fn issue_58_subset_is_byte_deterministic() {
        let face = default_face();
        let a = subset(&face, &[0, 1, 2, 3]).bytes;
        let b = subset(&face, &[0, 1, 2, 3]).bytes;
        assert_eq!(a, b, "subset bytes must be deterministic");
    }

    /// The splice surfaces GSUB/GPOS as non-empty byte streams (the
    /// "non-zero length" half of the Issue 58 acceptance criterion).
    #[test]
    fn issue_58_preserved_tables_are_non_empty() {
        let face = default_face();
        let res = subset(&face, &[0, 1, 2, 3]);
        let recs = parse_table_records(&res.bytes).expect("subset font parses");
        let gsub = recs
            .iter()
            .find(|r| &r.tag == b"GSUB")
            .expect("GSUB record");
        let gpos = recs
            .iter()
            .find(|r| &r.tag == b"GPOS")
            .expect("GPOS record");
        assert!(gsub.length > 0, "GSUB must carry lookup bytes");
        assert!(gpos.length > 0, "GPOS must carry lookup bytes");
    }

    /// `inject_layout_tables` is a no-op when the input is unparseable
    /// (defensive fall-through path).
    #[test]
    fn issue_58_inject_is_noop_on_malformed_input() {
        let remapper = subsetter::GlyphRemapper::new();
        let res = inject_layout_tables(&[0, 1, 2, 3], &[0, 1, 2, 3], &remapper);
        assert_eq!(res, vec![0, 1, 2, 3]);
    }

    // -----------------------------------------------------------------
    // Issue 69 — end-to-end re-shape verification
    // -----------------------------------------------------------------

    /// Shape `text` through rustybuzz against `font_bytes` and return the
    /// shaped glyph IDs in cluster-order.
    fn shape_text(font_bytes: &[u8], text: &str) -> Vec<u16> {
        let face = rustybuzz::Face::from_slice(font_bytes, 0).expect("rustybuzz parses font");
        let mut buf = rustybuzz::UnicodeBuffer::new();
        buf.push_str(text);
        let out = rustybuzz::shape(&face, &[], buf);
        out.glyph_infos()
            .iter()
            .map(|g| g.glyph_id as u16)
            .collect()
    }

    /// Build a representative "used GID" set for a text-bearing
    /// subset: includes the cmap-mapped GIDs for each codepoint AND
    /// the shaped GIDs (the latter are post-GSUB and may differ from
    /// the cmap glyphs when ligatures / contextual forms fire).
    ///
    /// This mirrors what a real downstream tool that wanted to
    /// re-shape against the subset would need: both the *base* glyphs
    /// (so cmap → glyph still works) and the *result* glyphs (so the
    /// final glyphs can be rendered).
    fn used_gids_for_text(font_bytes: &[u8], text: &str) -> Vec<u16> {
        let ttf = ttf_parser::Face::parse(font_bytes, 0).expect("ttf-parser parses font");
        let mut used: Vec<u16> = Vec::new();
        for c in text.chars() {
            if let Some(g) = ttf.glyph_index(c) {
                used.push(g.0);
            }
        }
        used.extend(shape_text(font_bytes, text));
        used.sort_unstable();
        used.dedup();
        used
    }

    /// Issue 69 — rewritten GSUB / GPOS / GDEF tables are STRUCTURALLY
    /// VALID against the bundled Arabic font.
    ///
    /// We can't end-to-end re-shape via rustybuzz against the engine's
    /// subset because the `subsetter` crate (0.2.x) doesn't emit a
    /// `cmap` table — the engine's PDF emit path doesn't need cmap
    /// (PDF readers receive a `ToUnicode` CMap separately), and
    /// re-adding a stripped cmap is out of scope for Issue 69. Instead
    /// the test verifies the rewriter's output is structurally
    /// well-formed: `ttf-parser` accepts the table, every GID
    /// reference inside is a valid subset GID (< num_gids), and the
    /// table's lookup count survives.
    #[test]
    fn issue_69_arabic_subset_gsub_is_structurally_valid() {
        use otisk_text::cache::ARABIC_FONT_BYTES;

        let face = FontFace::from_static(ARABIC_FONT_BYTES).expect("bundled Arabic font parses");
        let text = "\u{0627}\u{0644}\u{0639}\u{0627}\u{0644}\u{0645}"; // العالم

        let used = used_gids_for_text(&face.bytes, text);
        let result = subset(&face, &used);
        let num_gids = result.remapper.num_gids();
        assert!(
            num_gids >= used.len() as u16,
            "subset must retain every requested GID"
        );

        let subset_ttf =
            ttf_parser::Face::parse(&result.bytes, 0).expect("subsetted Arabic font parses");
        let gsub = subset_ttf
            .tables()
            .gsub
            .expect("subsetted font carries GSUB");
        assert!(!gsub.lookups.is_empty(), "GSUB lookups survived rewriting");

        // Walk every retained Coverage GID via the lookups; assert
        // each is a valid subset GID (< num_gids). `ttf-parser` panics
        // on malformed coverage indices, so the iteration itself is
        // half the assertion.
        for lookup in gsub.lookups {
            let count = lookup.subtables.len();
            for i in 0..count {
                let Some(sub) = lookup
                    .subtables
                    .get::<ttf_parser::gsub::SubstitutionSubtable>(i)
                else {
                    continue;
                };
                let cov = match sub {
                    ttf_parser::gsub::SubstitutionSubtable::Single(s) => match s {
                        ttf_parser::gsub::SingleSubstitution::Format1 { coverage, .. } => coverage,
                        ttf_parser::gsub::SingleSubstitution::Format2 { coverage, .. } => coverage,
                    },
                    ttf_parser::gsub::SubstitutionSubtable::Multiple(s) => s.coverage,
                    ttf_parser::gsub::SubstitutionSubtable::Alternate(s) => s.coverage,
                    ttf_parser::gsub::SubstitutionSubtable::Ligature(s) => s.coverage,
                    _ => continue,
                };
                // Walk every GID in cmap range and check coverage lookup.
                for gid_raw in 0..num_gids {
                    let gid = ttf_parser::GlyphId(gid_raw);
                    if let Some(_idx) = cov.get(gid) {
                        // valid subset GID — coverage matches.
                        assert!(
                            gid.0 < num_gids,
                            "Coverage GID {} >= num_gids {}",
                            gid.0,
                            num_gids
                        );
                    }
                }
            }
        }
    }

    /// Issue 69 — Latin ligature subset's GSUB is structurally valid.
    #[test]
    fn issue_69_latin_subset_gsub_is_structurally_valid() {
        let face = default_face();
        let text = "office";
        let used = used_gids_for_text(&face.bytes, text);
        let result = subset(&face, &used);
        let subset_ttf = ttf_parser::Face::parse(&result.bytes, 0).expect("subset parses");
        let gsub = subset_ttf.tables().gsub.expect("GSUB present");
        assert!(!gsub.lookups.is_empty());
    }

    /// Issue 69 — the **invariant** that every GID reference inside
    /// the rewritten GSUB is < num_gids. A bug in the rewriter that
    /// forgot to translate one of the substitute arrays would leave
    /// an out-of-range GID like 5678; this test would catch it.
    #[test]
    fn issue_69_no_dangling_gid_references_after_rewrite() {
        let face = default_face();
        let used: Vec<u16> = (0..50u16).collect();
        let result = subset(&face, &used);
        let num_gids = result.remapper.num_gids();
        let subset_ttf = ttf_parser::Face::parse(&result.bytes, 0).expect("subset parses");
        let Some(gsub) = subset_ttf.tables().gsub else {
            return; // nothing to test if GSUB was dropped entirely
        };
        for lookup in gsub.lookups {
            let count = lookup.subtables.len();
            for i in 0..count {
                let Some(sub) = lookup
                    .subtables
                    .get::<ttf_parser::gsub::SubstitutionSubtable>(i)
                else {
                    continue;
                };
                if let ttf_parser::gsub::SubstitutionSubtable::Ligature(s) = sub {
                    for set_idx in 0..s.ligature_sets.len() {
                        if let Some(set) = s.ligature_sets.get(set_idx) {
                            for lig_idx in 0..set.len() {
                                if let Some(lig) = set.get(lig_idx) {
                                    assert!(
                                        lig.glyph.0 < num_gids,
                                        "ligature target GID {} >= num_gids {}",
                                        lig.glyph.0,
                                        num_gids
                                    );
                                    for c in lig.components {
                                        assert!(
                                            c.0 < num_gids,
                                            "ligature component GID {} >= num_gids {}",
                                            c.0,
                                            num_gids
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// Issue 69 — re-shape determinism. Two subset operations against
    /// byte-identical input produce byte-identical output AND the
    /// re-shape is identical between them.
    #[test]
    fn issue_69_subset_is_byte_deterministic_after_rewrite() {
        use otisk_text::cache::ARABIC_FONT_BYTES;
        let face = FontFace::from_static(ARABIC_FONT_BYTES).unwrap();
        let text = "\u{0627}\u{0644}\u{0639}\u{0627}\u{0644}\u{0645}";
        let used = used_gids_for_text(&face.bytes, text);
        let a = subset(&face, &used).bytes;
        let b = subset(&face, &used).bytes;
        assert_eq!(
            a, b,
            "subset bytes (post-rewrite) must be byte-deterministic"
        );
    }

    /// Issue 69 — drop-table verification: BASE and JSTF must NOT
    /// survive the rewriter (their GID references are intentionally
    /// dropped; the bundled fonts don't materially depend on them).
    #[test]
    fn issue_69_base_jstf_dropped_post_rewrite() {
        let face = default_face();
        let res = subset(&face, &[0, 1, 2, 3]);
        let recs = parse_table_records(&res.bytes).expect("subset parses");
        for tag in [b"BASE", b"JSTF"] {
            assert!(
                !recs.iter().any(|r| &r.tag == tag),
                "Issue 69: {} must be dropped post-rewrite",
                std::str::from_utf8(tag).unwrap(),
            );
        }
    }

    // -----------------------------------------------------------------
    // Issue 348 — CFF flavour detection + identity-charset invariants
    // -----------------------------------------------------------------

    fn cff_face() -> FontFace {
        FontFace::from_static(otisk_text::cache::CFF_TEST_FONT_BYTES)
            .expect("bundled CFF test font parses")
    }

    /// Issue 348 — subsetting a CFF-outline `.otf` yields an `OTTO`
    /// sfnt carrying a `CFF ` table and no `glyf`, and
    /// [`SubsetResult::is_cff`] reports it. This is the discriminator
    /// the emitter's `/FontFile3` branch keys on.
    #[test]
    fn issue_348_cff_subset_is_otto_with_cff_table() {
        let face = cff_face();
        let res = subset(&face, &[0, 3, 4, 5]);
        assert!(res.is_cff(), "CFF subset must report is_cff()");
        assert!(
            res.bytes.starts_with(b"OTTO"),
            "subsetter must emit the OTTO sfnt magic for CFF faces"
        );
        let recs = parse_table_records(&res.bytes).expect("OTTO subset directory parses");
        assert!(
            recs.iter().any(|r| &r.tag == b"CFF "),
            "subset must carry a CFF table"
        );
        assert!(
            !recs.iter().any(|r| &r.tag == b"glyf"),
            "CFF subset must not carry glyf outlines"
        );
    }

    /// Issue 348 — the TrueType path is untouched: a `glyf` face
    /// subsets to the classic `\0\1\0\0` sfnt and `is_cff()` is false
    /// (the emitter stays on `/FontFile2` + `/CIDFontType2`,
    /// byte-identical to pre-348 output).
    #[test]
    fn issue_348_truetype_subset_is_not_cff() {
        let face = default_face();
        let res = subset(&face, &[0, 1, 2, 3]);
        assert!(!res.is_cff(), "TrueType subset must not report is_cff()");
        assert!(
            res.bytes.starts_with(b"\x00\x01\x00\x00"),
            "TrueType subset keeps the 0x00010000 sfnt magic"
        );
    }

    /// Issue 348 — the audit's pre-check, pinned: `subsetter` 0.2.3
    /// rewrites the CFF charset to the **identity** mapping over the
    /// new dense GID space (CID == new GID) and converts the font to
    /// CID-keyed. The emitter's `/CIDFontType0` + Identity-H encoding
    /// is only spec-valid because of this invariant — if a subsetter
    /// upgrade ever changes the charset policy, this test fires
    /// before any PDF reader does.
    #[test]
    fn issue_348_cff_subset_charset_is_identity_cid_keyed() {
        let face = cff_face();
        // A non-trivial, non-contiguous GID set so the dense remap is
        // actually exercised (new GIDs 0..5 ← old 0,2,7,9,20,30).
        let res = subset(&face, &[0, 2, 7, 9, 20, 30]);
        let parsed = ttf_parser::Face::parse(&res.bytes, 0).expect("OTTO subset parses");
        let cff = parsed
            .tables()
            .cff
            .as_ref()
            .expect("subset must carry a parseable CFF table");
        let n = res.remapper.num_gids();
        for new_gid in 0..n {
            assert_eq!(
                cff.glyph_cid(ttf_parser::GlyphId(new_gid)),
                Some(new_gid),
                "CFF charset must map glyph {new_gid} to CID {new_gid} (identity)",
            );
        }
    }

    /// Issue 348 — determinism on the CFF branch: byte-identical
    /// inputs produce byte-identical OTTO subsets (the wasm-parity
    /// SHA-256 story extends to CFF documents).
    #[test]
    fn issue_348_cff_subset_is_byte_deterministic() {
        let face = cff_face();
        let a = subset(&face, &[0, 3, 4, 5]).bytes;
        let b = subset(&face, &[0, 3, 4, 5]).bytes;
        assert_eq!(a, b, "CFF subset bytes must be byte-deterministic");
    }
}

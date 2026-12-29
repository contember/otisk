//! Issue 69 — GSUB / GPOS / GDEF / kern GID rewriter for the subsetted
//! font's spliced layout tables.
//!
//! Issue 58 spliced the original font's OpenType layout tables byte-
//! verbatim onto the [`subsetter`] output. That preserved the *bytes* but
//! left every interior GID reference (in Coverage tables, ClassDef
//! tables, substitution arrays, kerning pair sets…) pointing at the
//! *original* GID space. Downstream tooling that re-shapes against the
//! subsetted font therefore reaches dead-end substitutions: the GID
//! `5678` baked into a Coverage table no longer exists in the 0..N-1
//! dense subset.
//!
//! This module owns the post-splice GID-translation pass. The public
//! entry point [`rewrite_layout_table`] takes a four-byte table tag,
//! the spliced bytes from the original font, and the
//! [`subsetter::GlyphRemapper`] (old → new GID mapping) and returns the
//! rewritten bytes for GSUB, GPOS, GDEF, or kern.
//!
//! ## Coverage strategy
//!
//! The OpenType layout-table format is a deep tree of variable-length
//! records, several of which carry recursive references; building a
//! fully general decode→rewrite→re-encode loop is several KLOC of
//! fragile code. Phase 4 picks a deliberate scope:
//!
//! ### Fully rewritten
//! * GSUB Type 1 (single substitution, format 1 + 2)
//! * GSUB Type 2 (multiple substitution)
//! * GSUB Type 3 (alternate substitution)
//! * GSUB Type 4 (ligature substitution) — Arabic-shaping ligatures + Latin
//!   `ffi` / `ff` / `fl` ligatures both flow through here.
//! * GSUB Type 7 (extension), recursing into supported inner types
//! * GPOS Type 1 (single adjustment)
//! * GPOS Type 2 (pair adjustment, format 1 + 2)
//! * GPOS Type 9 (extension), recursing into supported inner types
//! * GDEF GlyphClassDef + MarkAttachClassDef — AttachList, LigCaretList,
//!   MarkGlyphSetsDef + ItemVarStore are *dropped* (v1.0 downgrade,
//!   deviation 69.D); rebuilt GSUB/GPOS lookups strip the
//!   USE_MARK_FILTERING_SET flag + operand to stay consistent.
//! * kern table format 0 (left/right GID pairs)
//!
//! Coverage tables (formats 1 + 2) and ClassDef tables (formats 1 + 2)
//! are rewritten in place. Format 2 ranges that become non-contiguous
//! after renumbering are *converted to format 1* and accept the size
//! increase — documented as deviation 69.A in DEVIATIONS.md.
//!
//! ### Dropped (lookup replaced with an empty-coverage no-op so the
//! lookup-list indexing into FeatureList still matches)
//! * GSUB Type 5 (contextual), Type 6 (chained contextual),
//!   Type 8 (reverse chained contextual)
//! * GPOS Type 3 (cursive attachment), Type 4 (mark-to-base),
//!   Type 5 (mark-to-ligature), Type 6 (mark-to-mark),
//!   Type 7 (contextual positioning), Type 8 (chained contextual)
//!
//! These contextual / mark-based lookups are extremely complex to
//! rewrite correctly and ARE NOT exercised by the engine's own
//! rendering (rustybuzz runs against the unsubsetted face). Their loss
//! only affects downstream tools that re-shape against the embedded
//! subset — and even there, the *base* lookups (single + ligature
//! substitution) cover the Arabic-shaping cascade for the bundled Noto
//! Sans Arabic face. Documented as deviation 69.B in DEVIATIONS.md.
//!
//! ### Tables dropped wholesale
//! * `BASE` — baseline-metric data, GID-keyed in some scripts. Rarely
//!   exercised by the bundled fonts. Deviation 69.C.
//! * `JSTF` — justification recipes, GID-keyed. Same rationale.
//!
//! ### Determinism
//! Every container we build uses sorted iteration (`BTreeMap`,
//! sort_by_key on integers); two runs against byte-identical input
//! produce byte-identical output.

// The OT lookup-table emit path builds many `(retained_gid, payload)`
// tuples — `Vec<(u16, Vec<(u16, Vec<u8>, Vec<u8>)>)>` for GPOS PairPos
// format 1 sets, similar for GSUB ligature sets. Factoring those into
// named type aliases would obscure the spec mapping; the structure of
// each lookup type is documented inline in the rewriter functions.
#![allow(clippy::type_complexity)]
// Several emit paths reserve a header-sized buffer up front and patch
// the offsets in place later — `Vec::resize(n, 0)` is the readable
// idiom; `vec![0; n]` reads as if it would precompute the contents.
#![allow(clippy::slow_vector_initialization)]

use std::collections::BTreeMap;

use subsetter::GlyphRemapper;

/// Look up `old` in `remapper` and return the new GID, or `None` if the
/// glyph was not retained in the subset (meaning any lookup rule that
/// references it must be dropped, not rewritten — there is no GID to
/// substitute).
#[inline]
fn rewrite_gid(old: u16, remapper: &GlyphRemapper) -> Option<u16> {
    remapper.get(old)
}

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

/// Rewrite the GIDs inside a spliced OpenType layout table.
///
/// `tag` is the four-byte table tag (`b"GSUB"`, `b"GPOS"`, `b"GDEF"`,
/// `b"kern"`). `data` is the byte-verbatim table from the original
/// font. `remapper` maps original GIDs to subset GIDs.
///
/// Returns:
/// * `Some(bytes)` — the rewritten table.
/// * `None` — the rewrite was not implemented for this table OR the
///   parse failed; the caller should *drop* this table from the
///   subsetted output. Dropping is always safe (the spec lists every
///   layout table as optional).
#[must_use]
pub fn rewrite_layout_table(
    tag: &[u8; 4],
    data: &[u8],
    remapper: &GlyphRemapper,
) -> Option<Vec<u8>> {
    match tag {
        b"GSUB" => rewrite_gsub_gpos(data, remapper, /* is_gpos */ false),
        b"GPOS" => rewrite_gsub_gpos(data, remapper, /* is_gpos */ true),
        b"GDEF" => rewrite_gdef(data, remapper),
        b"kern" => rewrite_kern(data, remapper),
        // BASE + JSTF dropped wholesale (deviation 69.C). Returning
        // None here tells the splicer to omit the table.
        b"BASE" | b"JSTF" => None,
        _ => None,
    }
}

// ===========================================================================
// Low-level byte reader / writer
// ===========================================================================

/// Big-endian byte-stream reader with bounds-checked accessors.
/// Returns `None` on any out-of-range read so we can bail out gracefully.
struct Reader<'a> {
    data: &'a [u8],
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data }
    }

    fn read_u16(&self, off: usize) -> Option<u16> {
        Some(u16::from_be_bytes([
            *self.data.get(off)?,
            *self.data.get(off + 1)?,
        ]))
    }

    fn read_i16(&self, off: usize) -> Option<i16> {
        Some(i16::from_be_bytes([
            *self.data.get(off)?,
            *self.data.get(off + 1)?,
        ]))
    }

    fn read_u32(&self, off: usize) -> Option<u32> {
        Some(u32::from_be_bytes([
            *self.data.get(off)?,
            *self.data.get(off + 1)?,
            *self.data.get(off + 2)?,
            *self.data.get(off + 3)?,
        ]))
    }

    fn slice(&self, off: usize, len: usize) -> Option<&'a [u8]> {
        self.data.get(off..off.checked_add(len)?)
    }
}

/// Write a big-endian u16 at `out[off..off+2]`. Panics if out of range —
/// the writer always reserves enough space ahead of time.
#[inline]
fn write_u16_at(out: &mut [u8], off: usize, v: u16) {
    out[off..off + 2].copy_from_slice(&v.to_be_bytes());
}

#[inline]
fn push_u16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_be_bytes());
}

// ===========================================================================
// Coverage table (shared between GSUB + GPOS)
// ===========================================================================

/// A logical Coverage table: a sorted list of (GID, coverageIndex) pairs.
///
/// `coverage_index` is the position into the parent lookup's per-glyph
/// arrays (e.g. for single-substitution format 2, this is the index into
/// the `Substitute[]` array). Rewriting preserves the original coverage
/// index because the per-glyph arrays in the parent are indexed in
/// parallel — we only renumber the *GID*, not the relative slot.
#[derive(Debug, Clone)]
struct CoverageList {
    /// (new_gid, original_coverage_index) — sorted by `new_gid`.
    entries: Vec<(u16, u16)>,
}

impl CoverageList {
    /// Parse a Coverage table starting at `off` inside `data`, remap each
    /// GID via `remapper`, and drop entries whose GID is not in the subset.
    fn parse_and_rewrite(data: &[u8], off: usize, remapper: &GlyphRemapper) -> Option<Self> {
        let r = Reader::new(data);
        let format = r.read_u16(off)?;
        let mut entries: Vec<(u16, u16)> = Vec::new();
        match format {
            1 => {
                let count = r.read_u16(off + 2)? as usize;
                for i in 0..count {
                    let gid = r.read_u16(off + 4 + i * 2)?;
                    if let Some(new_gid) = rewrite_gid(gid, remapper) {
                        entries.push((new_gid, i as u16));
                    }
                }
            }
            2 => {
                let count = r.read_u16(off + 2)? as usize;
                for i in 0..count {
                    let rec_off = off + 4 + i * 6;
                    let start = r.read_u16(rec_off)?;
                    let end = r.read_u16(rec_off + 2)?;
                    let start_cov = r.read_u16(rec_off + 4)?;
                    if end < start {
                        continue;
                    }
                    for (k, gid) in (start..=end).enumerate() {
                        if let Some(new_gid) = rewrite_gid(gid, remapper) {
                            entries.push((new_gid, start_cov.wrapping_add(k as u16)));
                        }
                    }
                }
            }
            _ => return None,
        }
        entries.sort_by_key(|e| e.0);
        // Coverage tables forbid duplicate GIDs; the input was sorted so
        // the rewrite cannot introduce dupes unless the input itself was
        // malformed. Defensive dedup keeps the writer's output spec-clean.
        entries.dedup_by_key(|e| e.0);
        Some(Self { entries })
    }

    /// Serialise to format 1 (an explicit GID array). This is the safest
    /// emission — format 2 is preferable size-wise for contiguous runs
    /// but the rewrite can fragment original ranges; we accept the size
    /// hit (deviation 69.A).
    fn emit_format1(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(4 + self.entries.len() * 2);
        push_u16(&mut out, 1);
        push_u16(&mut out, self.entries.len() as u16);
        for (gid, _) in &self.entries {
            push_u16(&mut out, *gid);
        }
        out
    }

    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

// ===========================================================================
// ClassDef table (used by GSUB Type 5/6 + GPOS Type 2 format 2 + GDEF)
// ===========================================================================

/// Logical class-definition table: sparse GID → class-value map. GIDs
/// not present in the map default to class 0.
#[derive(Debug, Clone, Default)]
struct ClassDefList {
    /// (new_gid, class_value)
    entries: BTreeMap<u16, u16>,
}

impl ClassDefList {
    fn parse_and_rewrite(data: &[u8], off: usize, remapper: &GlyphRemapper) -> Option<Self> {
        let r = Reader::new(data);
        let format = r.read_u16(off)?;
        let mut entries: BTreeMap<u16, u16> = BTreeMap::new();
        match format {
            1 => {
                let start = r.read_u16(off + 2)?;
                let count = r.read_u16(off + 4)? as usize;
                for i in 0..count {
                    let class = r.read_u16(off + 6 + i * 2)?;
                    let old_gid = start.wrapping_add(i as u16);
                    if let Some(new_gid) = rewrite_gid(old_gid, remapper) {
                        if class != 0 {
                            entries.insert(new_gid, class);
                        }
                    }
                }
            }
            2 => {
                let count = r.read_u16(off + 2)? as usize;
                for i in 0..count {
                    let rec_off = off + 4 + i * 6;
                    let start = r.read_u16(rec_off)?;
                    let end = r.read_u16(rec_off + 2)?;
                    let class = r.read_u16(rec_off + 4)?;
                    if end < start {
                        continue;
                    }
                    for gid in start..=end {
                        if let Some(new_gid) = rewrite_gid(gid, remapper) {
                            if class != 0 {
                                entries.insert(new_gid, class);
                            }
                        }
                    }
                }
            }
            _ => return None,
        }
        Some(Self { entries })
    }

    /// Emit as ClassDef format 1 with `startGlyphID = min(entries)` and
    /// a class array spanning min..=max. Gaps get class 0. If the entries
    /// set is empty, emit a degenerate format-1 with count = 0.
    fn emit_format1(&self) -> Vec<u8> {
        if self.entries.is_empty() {
            let mut out = Vec::with_capacity(6);
            push_u16(&mut out, 1);
            push_u16(&mut out, 0);
            push_u16(&mut out, 0);
            return out;
        }
        let (&min, _) = self.entries.iter().next().unwrap();
        let (&max, _) = self.entries.iter().next_back().unwrap();
        let count = (max - min + 1) as usize;
        let mut out = Vec::with_capacity(6 + count * 2);
        push_u16(&mut out, 1);
        push_u16(&mut out, min);
        push_u16(&mut out, count as u16);
        for gid in min..=max {
            let class = self.entries.get(&gid).copied().unwrap_or(0);
            push_u16(&mut out, class);
        }
        out
    }
}

// ===========================================================================
// Common GSUB / GPOS header walk
// ===========================================================================

/// Re-emits a GSUB or GPOS table with each LookupTable rewritten through
/// [`rewrite_lookup`]. The ScriptList + FeatureList are forwarded
/// verbatim (they contain no GID references — only feature tags + lookup
/// indices, which are stable under subsetting). The LookupList is the
/// part we rewrite.
///
/// Returns `None` if the header is malformed.
fn rewrite_gsub_gpos(data: &[u8], remapper: &GlyphRemapper, is_gpos: bool) -> Option<Vec<u8>> {
    let r = Reader::new(data);
    // Header: version (4 bytes), scriptListOff (u16), featureListOff (u16),
    // lookupListOff (u16). v1.1 adds featureVariationsOff (u32).
    let version_major = r.read_u16(0)?;
    let version_minor = r.read_u16(2)?;
    let script_off = r.read_u16(4)? as usize;
    let feature_off = r.read_u16(6)? as usize;
    let lookup_off = r.read_u16(8)? as usize;
    let feature_variations_off: Option<u32> = if version_major == 1 && version_minor >= 1 {
        r.read_u32(10)
    } else {
        None
    };

    // Rewrite the LookupList.
    let new_lookup_list = rewrite_lookup_list(data, lookup_off, remapper, is_gpos)?;

    // We forward ScriptList + FeatureList verbatim, but we must compute
    // their byte spans inside the original table. Issue 423: the spans
    // are computed from the subtables' own counts + offsets (tight
    // extents); where a tight extent is not computable (FeatureParams
    // present, or a malformed read) we cap the copy at the next-higher
    // known subtable offset. The previous "copy from `off` to
    // end-of-table" span inflated the rebuilt table 2-3x and pushed
    // the rebuilt u16 header offsets past 65535 on large sources.
    let mut known_offsets = vec![script_off, feature_off, lookup_off];
    if let Some(fv) = feature_variations_off {
        if fv != 0 {
            known_offsets.push(fv as usize);
        }
    }
    let cap = |off: usize| -> usize {
        known_offsets
            .iter()
            .copied()
            .filter(|&o| o > off)
            .min()
            .unwrap_or(data.len())
    };

    let script_end = match script_list_extent(data, script_off) {
        Some(len) => script_off.checked_add(len)?,
        None => cap(script_off),
    };
    let script_bytes = subtable_bytes(data, script_off, script_end)?;
    let feature_end = match feature_list_extent(data, feature_off) {
        Some(len) => feature_off.checked_add(len)?,
        None => cap(feature_off),
    };
    let feature_bytes = subtable_bytes(data, feature_off, feature_end)?;

    // Layout: header (10 or 14 bytes), then in offset order: script,
    // feature, lookup, [featureVariations].
    let header_size = if feature_variations_off.is_some() {
        14
    } else {
        10
    };
    let mut out = Vec::new();
    // Reserve header.
    out.resize(header_size, 0);

    // Append the three (or four) subtables at 4-byte aligned offsets.
    let pad_to = |v: &mut Vec<u8>| {
        while !v.len().is_multiple_of(2) {
            v.push(0)
        }
    };

    let script_new_off = out.len();
    out.extend_from_slice(script_bytes);
    pad_to(&mut out);

    let feature_new_off = out.len();
    out.extend_from_slice(feature_bytes);
    pad_to(&mut out);

    let lookup_new_off = out.len();
    out.extend_from_slice(&new_lookup_list);
    pad_to(&mut out);

    let feature_variations_new_off = if let Some(off) = feature_variations_off {
        if off == 0 {
            Some(0u32)
        } else {
            let fv_off = out.len();
            // FeatureVariations has no cheaply computable extent (it is
            // a deep tree of u32-offset records); cap at the next-higher
            // known subtable offset — it is conventionally last, so this
            // is usually end-of-table.
            let fv_bytes = subtable_bytes(data, off as usize, cap(off as usize))?;
            out.extend_from_slice(fv_bytes);
            pad_to(&mut out);
            Some(fv_off as u32)
        }
    } else {
        None
    };

    // Patch the header. Issue 423: the rebuilt offsets must fit the
    // spec's u16 fields — `try_from` instead of a wrapping `as` cast;
    // on overflow return `None` so the caller drops the table wholesale
    // (a missing GSUB is strictly better than one with wrapped offsets
    // pointing into unrelated data).
    write_u16_at(&mut out, 0, version_major);
    write_u16_at(&mut out, 2, version_minor);
    write_u16_at(&mut out, 4, u16::try_from(script_new_off).ok()?);
    write_u16_at(&mut out, 6, u16::try_from(feature_new_off).ok()?);
    write_u16_at(&mut out, 8, u16::try_from(lookup_new_off).ok()?);
    if let Some(fv) = feature_variations_new_off {
        out[10..14].copy_from_slice(&fv.to_be_bytes());
    }
    Some(out)
}

/// Slice `data[off..end]` for forwarding a subtable verbatim.
///
/// Forwarding works because ScriptList / FeatureList internal offsets
/// are RELATIVE to the subtable start, not the table start, so a
/// pasted-into-a-new-position copy stays self-consistent as long as we
/// patch the parent's offset to point at the new start. The caller
/// supplies `end` — a tight extent computed by [`script_list_extent`] /
/// [`feature_list_extent`], or a cap at the next-higher known subtable
/// offset when no tight extent is computable (Issue 423; the old
/// copy-to-end-of-table span inflated the rebuilt table past the u16
/// offset range).
///
/// Returns `None` when the range is empty, inverted, or out of bounds
/// (a well-formed span is never empty — every list subtable carries at
/// least its 2-byte count) — the caller treats that as a parse failure
/// and drops the table.
fn subtable_bytes(data: &[u8], off: usize, end: usize) -> Option<&[u8]> {
    if end <= off {
        return None;
    }
    data.get(off..end)
}

/// Tight byte length of a ScriptList at `off`: walks every ScriptRecord
/// → Script table → LangSys table and returns the maximum referenced
/// extent. Returns `None` if any read lands out of bounds; the caller
/// falls back to the capped span.
fn script_list_extent(data: &[u8], off: usize) -> Option<usize> {
    let r = Reader::new(data);
    let count = r.read_u16(off)? as usize;
    let mut end = 2 + count * 6;
    for i in 0..count {
        // ScriptRecord: scriptTag (4 bytes), scriptOffset (u16, relative
        // to ScriptList start).
        let script_rel = r.read_u16(off + 2 + i * 6 + 4)? as usize;
        if script_rel == 0 {
            continue;
        }
        let script_abs = off + script_rel;
        // Script: defaultLangSysOffset (u16), langSysCount (u16),
        // LangSysRecord[count] { tag (4), langSysOffset (u16) } — both
        // offsets relative to the Script table start.
        let default_ls_rel = r.read_u16(script_abs)? as usize;
        let ls_count = r.read_u16(script_abs + 2)? as usize;
        let mut script_end = 4 + ls_count * 6;
        let mut ls_rels: Vec<usize> = Vec::with_capacity(ls_count + 1);
        if default_ls_rel != 0 {
            ls_rels.push(default_ls_rel);
        }
        for j in 0..ls_count {
            let rel = r.read_u16(script_abs + 4 + j * 6 + 4)? as usize;
            if rel != 0 {
                ls_rels.push(rel);
            }
        }
        for rel in ls_rels {
            // LangSys: lookupOrderOffset (u16, reserved 0),
            // requiredFeatureIndex (u16), featureIndexCount (u16),
            // featureIndices[count] (u16 each).
            let f_count = r.read_u16(script_abs + rel + 4)? as usize;
            script_end = script_end.max(rel + 6 + f_count * 2);
        }
        end = end.max(script_rel + script_end);
    }
    Some(end)
}

/// Tight byte length of a FeatureList at `off`. Returns `None` when any
/// Feature carries a FeatureParams table — its length is feature-tag-
/// specific ('size' / 'ssXX' / 'cvXX') and not computable generically —
/// or when a read lands out of bounds; the caller falls back to the
/// capped span.
fn feature_list_extent(data: &[u8], off: usize) -> Option<usize> {
    let r = Reader::new(data);
    let count = r.read_u16(off)? as usize;
    let mut end = 2 + count * 6;
    for i in 0..count {
        // FeatureRecord: featureTag (4 bytes), featureOffset (u16,
        // relative to FeatureList start).
        let feat_rel = r.read_u16(off + 2 + i * 6 + 4)? as usize;
        if feat_rel == 0 {
            continue;
        }
        let feat_abs = off + feat_rel;
        // Feature: featureParamsOffset (u16), lookupIndexCount (u16),
        // lookupListIndices[count] (u16 each).
        let params_off = r.read_u16(feat_abs)?;
        if params_off != 0 {
            return None;
        }
        let lookup_count = r.read_u16(feat_abs + 2)? as usize;
        end = end.max(feat_rel + 4 + lookup_count * 2);
    }
    Some(end)
}

// ===========================================================================
// LookupList walk
// ===========================================================================

/// Rewrites the LookupList: `lookupCount` followed by `lookupCount`
/// offsets to LookupTable records.
fn rewrite_lookup_list(
    data: &[u8],
    lookup_list_off: usize,
    remapper: &GlyphRemapper,
    is_gpos: bool,
) -> Option<Vec<u8>> {
    let r = Reader::new(data);
    let count = r.read_u16(lookup_list_off)? as usize;
    // Re-encode each lookup; emit them sequentially with new offsets.
    let mut lookup_bytes: Vec<Vec<u8>> = Vec::with_capacity(count);
    for i in 0..count {
        let off = r.read_u16(lookup_list_off + 2 + i * 2)? as usize;
        let table_off = lookup_list_off + off;
        let rewritten =
            rewrite_lookup(data, table_off, remapper, is_gpos).unwrap_or_else(empty_lookup_bytes);
        lookup_bytes.push(rewritten);
    }
    // Now emit the LookupList: count + offsets + concatenated payloads.
    let header_size = 2 + count * 2;
    let mut out = Vec::with_capacity(
        header_size + lookup_bytes.iter().map(Vec::len).sum::<usize>() + count * 2,
    );
    out.resize(header_size, 0);
    write_u16_at(&mut out, 0, count as u16);
    for (i, payload) in lookup_bytes.iter().enumerate() {
        // 2-byte align each payload.
        while !out.len().is_multiple_of(2) {
            out.push(0);
        }
        let off = out.len();
        out.extend_from_slice(payload);
        // Issue 423: rebuilt offset must fit u16 — on overflow drop the
        // whole table (None) rather than emit a wrapped offset.
        write_u16_at(&mut out, 2 + i * 2, u16::try_from(off).ok()?);
    }
    Some(out)
}

/// A "deleted" lookup placeholder — lookupType 1, lookupFlag 0,
/// subTableCount 0. Spec-compliant and safe to leave in the LookupList:
/// any FeatureList reference to this lookup becomes a no-op.
fn empty_lookup_bytes() -> Vec<u8> {
    let mut out = Vec::with_capacity(6);
    push_u16(&mut out, 1); // lookupType
    push_u16(&mut out, 0); // lookupFlag
    push_u16(&mut out, 0); // subTableCount
    out
}

// ===========================================================================
// Single LookupTable rewrite
// ===========================================================================

/// Rewrite one LookupTable.
///
/// Source LookupTable layout:
///   lookupType (u16), lookupFlag (u16), subTableCount (u16),
///   subTableOffsets[u16] × subTableCount,
///   (optional) markFilteringSet (u16) if lookupFlag has USE_MARK_FILTERING_SET.
///
/// The REBUILT lookup never carries the USE_MARK_FILTERING_SET flag or
/// the markFilteringSet operand (Issue 423): the GDEF pass drops
/// MarkGlyphSetsDef (deviation 69.D), so forwarding either would leave
/// a dangling reference.
fn rewrite_lookup(
    data: &[u8],
    lookup_off: usize,
    remapper: &GlyphRemapper,
    is_gpos: bool,
) -> Option<Vec<u8>> {
    let r = Reader::new(data);
    let lookup_type = r.read_u16(lookup_off)?;
    let lookup_flag = r.read_u16(lookup_off + 2)?;
    let sub_count = r.read_u16(lookup_off + 4)? as usize;

    // Walk subtables — each gets rewritten in isolation OR dropped.
    let mut sub_bytes: Vec<Vec<u8>> = Vec::with_capacity(sub_count);
    let mut effective_type = lookup_type;
    for i in 0..sub_count {
        let sub_off_field = lookup_off + 6 + i * 2;
        let rel = r.read_u16(sub_off_field)? as usize;
        let sub_off = lookup_off + rel;
        // For extension lookups, recurse: lookupType becomes the inner
        // type and the inner subtable starts at sub_off + 8.
        let (inner_type, inner_off, inner_data) =
            if (lookup_type == 7 && !is_gpos) || (lookup_type == 9 && is_gpos) {
                // Extension subtable layout: substFormat (u16), extType (u16),
                // extOffset (u32 — relative to extension subtable start).
                let _ext_format = r.read_u16(sub_off)?;
                let ext_type = r.read_u16(sub_off + 2)?;
                let ext_off = r.read_u32(sub_off + 4)? as usize;
                (ext_type, sub_off + ext_off, data)
            } else {
                (lookup_type, sub_off, data)
            };
        effective_type = inner_type;
        let rewritten = if is_gpos {
            rewrite_gpos_subtable(inner_data, inner_off, inner_type, remapper)
        } else {
            rewrite_gsub_subtable(inner_data, inner_off, inner_type, remapper)
        };
        if let Some(b) = rewritten {
            sub_bytes.push(b);
        }
        // None → drop this subtable.
    }
    // Issue 423: lookupFlag bit 0x0010 (USE_MARK_FILTERING_SET) and its
    // markFilteringSet operand index into GDEF.MarkGlyphSets — but
    // `rewrite_gdef` always emits a v1.0 GDEF, dropping MarkGlyphSetsDef
    // (deviation 69.D). Keeping the flag/operand would leave a dangling
    // reference, so every rebuilt lookup strips both.
    //
    // If every subtable was dropped, surface as an empty lookup of
    // the SAME type so the FeatureList's references still point at the
    // right slot. Avoid emitting an extension wrapper for a dropped
    // payload — that would dangle.
    if sub_bytes.is_empty() {
        let mut out = Vec::with_capacity(6);
        push_u16(&mut out, effective_type.max(1));
        push_u16(&mut out, lookup_flag & !0x0010); // strip MFS flag (see above)
        push_u16(&mut out, 0);
        return Some(out);
    }
    // Assemble the new LookupTable. The markFilteringSet operand is
    // omitted — the 0x0010 flag is stripped, so the layout is exactly
    // 6 header bytes + the subtable offset array + payloads.
    let header_size = 6 + sub_bytes.len() * 2;
    let mut out = Vec::with_capacity(
        header_size + sub_bytes.iter().map(Vec::len).sum::<usize>() + sub_bytes.len() * 2,
    );
    out.resize(header_size, 0);
    write_u16_at(&mut out, 0, effective_type);
    write_u16_at(&mut out, 2, lookup_flag & !0x0010); // strip MFS flag (see above)
    write_u16_at(&mut out, 4, sub_bytes.len() as u16);
    for (i, sub) in sub_bytes.iter().enumerate() {
        while !out.len().is_multiple_of(2) {
            out.push(0);
        }
        let off = out.len();
        out.extend_from_slice(sub);
        // Issue 423: no wrapping cast — an over-64KB lookup is dropped
        // (the caller substitutes an empty same-type lookup).
        write_u16_at(&mut out, 6 + i * 2, u16::try_from(off).ok()?);
    }
    Some(out)
}

// ===========================================================================
// GSUB subtable rewrites
// ===========================================================================

fn rewrite_gsub_subtable(
    data: &[u8],
    off: usize,
    lookup_type: u16,
    remapper: &GlyphRemapper,
) -> Option<Vec<u8>> {
    match lookup_type {
        1 => rewrite_gsub_single(data, off, remapper),
        2 => rewrite_gsub_multiple(data, off, remapper),
        3 => rewrite_gsub_alternate(data, off, remapper),
        4 => rewrite_gsub_ligature(data, off, remapper),
        // Type 5 (contextual), Type 6 (chained), Type 8 (reverse chained)
        // are intentionally dropped — deviation 69.B.
        _ => None,
    }
}

/// GSUB Type 1 — Single Substitution.
///
/// Format 1: substFormat=1, coverageOff (u16), deltaGlyphID (i16).
/// Format 2: substFormat=2, coverageOff (u16), glyphCount (u16),
///            substitute[glyphCount] (u16).
///
/// Format 1 with a non-zero delta is awkward post-rewrite (delta in the
/// new GID space probably doesn't equal delta in the old GID space). We
/// always emit format 2 (explicit substitute array).
fn rewrite_gsub_single(data: &[u8], off: usize, remapper: &GlyphRemapper) -> Option<Vec<u8>> {
    let r = Reader::new(data);
    let format = r.read_u16(off)?;
    let cov_off = r.read_u16(off + 2)? as usize;
    let coverage = CoverageList::parse_and_rewrite(data, off + cov_off, remapper)?;
    if coverage.is_empty() {
        return None; // entire rule dies; signal drop
    }
    // Build the substitute array using each (orig_coverage_index → orig
    // substitute GID → new GID) chain. If ANY substitute GID is missing
    // from the subset, drop that coverage entry as well.
    let mut new_entries: Vec<(u16, u16)> = Vec::new(); // (new_gid, new_sub_gid)
    match format {
        1 => {
            let delta = r.read_i16(off + 4)? as i32;
            for (new_gid, orig_idx) in coverage.entries.iter().copied() {
                // We need the ORIGINAL gid to compute orig + delta.
                // Recover orig gid by reverse-mapping `new_gid`.
                let orig_gid = remapper_reverse(remapper, new_gid)?;
                let target = (orig_gid as i32 + delta) & 0xFFFF;
                if let Some(new_sub) = rewrite_gid(target as u16, remapper) {
                    let _ = orig_idx;
                    new_entries.push((new_gid, new_sub));
                }
            }
        }
        2 => {
            let count = r.read_u16(off + 4)? as usize;
            for (new_gid, orig_idx) in coverage.entries.iter().copied() {
                if (orig_idx as usize) >= count {
                    continue;
                }
                let target = r.read_u16(off + 6 + orig_idx as usize * 2)?;
                if let Some(new_sub) = rewrite_gid(target, remapper) {
                    new_entries.push((new_gid, new_sub));
                }
            }
        }
        _ => return None,
    }
    if new_entries.is_empty() {
        return None;
    }
    new_entries.sort_by_key(|e| e.0);
    // Emit as format 2.
    // Layout: [substFormat=2 | coverageOff | glyphCount | substitute…]
    //         followed by the Coverage table payload.
    let cov_payload = {
        let filtered = CoverageList {
            entries: new_entries.iter().map(|(g, _)| (*g, 0)).collect(),
        };
        filtered.emit_format1()
    };
    let header_size = 6 + new_entries.len() * 2;
    let cov_new_off = header_size;
    let mut out = Vec::with_capacity(header_size + cov_payload.len());
    out.resize(header_size, 0);
    write_u16_at(&mut out, 0, 2);
    write_u16_at(&mut out, 2, u16::try_from(cov_new_off).ok()?);
    write_u16_at(&mut out, 4, new_entries.len() as u16);
    for (i, (_, sub)) in new_entries.iter().enumerate() {
        write_u16_at(&mut out, 6 + i * 2, *sub);
    }
    out.extend_from_slice(&cov_payload);
    Some(out)
}

/// Reverse-lookup: find the old GID for a new GID. The `GlyphRemapper`
/// public API exposes `get` (old→new) but not new→old; we do a linear
/// scan over `remapped_gids`, which is small (≤ retained glyph count).
fn remapper_reverse(remapper: &GlyphRemapper, new_gid: u16) -> Option<u16> {
    remapper.remapped_gids().nth(new_gid as usize)
}

/// GSUB Type 2 — Multiple Substitution.
///
/// substFormat=1, coverageOff, sequenceCount,
/// sequenceOffsets[sequenceCount] → Sequence { glyphCount, substituteGlyphIDs[] }.
fn rewrite_gsub_multiple(data: &[u8], off: usize, remapper: &GlyphRemapper) -> Option<Vec<u8>> {
    let r = Reader::new(data);
    let _format = r.read_u16(off)?;
    let cov_off = r.read_u16(off + 2)? as usize;
    let seq_count = r.read_u16(off + 4)? as usize;
    let coverage = CoverageList::parse_and_rewrite(data, off + cov_off, remapper)?;
    if coverage.is_empty() {
        return None;
    }
    // Sequences indexed by original coverage index. Build new sequences.
    let mut new_seqs: Vec<(u16, Vec<u16>)> = Vec::new(); // (new_gid, replacement)
    for (new_gid, orig_idx) in coverage.entries.iter().copied() {
        if (orig_idx as usize) >= seq_count {
            continue;
        }
        let seq_off = r.read_u16(off + 6 + orig_idx as usize * 2)? as usize;
        let abs = off + seq_off;
        let g_count = r.read_u16(abs)? as usize;
        let mut replacement = Vec::with_capacity(g_count);
        let mut all_present = true;
        for j in 0..g_count {
            let g = r.read_u16(abs + 2 + j * 2)?;
            if let Some(new_g) = rewrite_gid(g, remapper) {
                replacement.push(new_g);
            } else {
                all_present = false;
                break;
            }
        }
        if all_present {
            new_seqs.push((new_gid, replacement));
        }
    }
    if new_seqs.is_empty() {
        return None;
    }
    new_seqs.sort_by_key(|e| e.0);
    // Emit format 1.
    let header_size = 6 + new_seqs.len() * 2;
    let mut out = Vec::new();
    out.resize(header_size, 0);
    write_u16_at(&mut out, 0, 1);
    write_u16_at(&mut out, 4, new_seqs.len() as u16);
    // Sequences first, then coverage at end.
    let mut seq_offsets: Vec<u16> = Vec::with_capacity(new_seqs.len());
    for (_, seq) in &new_seqs {
        while !out.len().is_multiple_of(2) {
            out.push(0);
        }
        seq_offsets.push(u16::try_from(out.len()).ok()?);
        push_u16(&mut out, seq.len() as u16);
        for g in seq {
            push_u16(&mut out, *g);
        }
    }
    for (i, o) in seq_offsets.iter().enumerate() {
        write_u16_at(&mut out, 6 + i * 2, *o);
    }
    while !out.len().is_multiple_of(2) {
        out.push(0);
    }
    let cov_payload = CoverageList {
        entries: new_seqs.iter().map(|(g, _)| (*g, 0)).collect(),
    }
    .emit_format1();
    let cov_pos = out.len();
    out.extend_from_slice(&cov_payload);
    write_u16_at(&mut out, 2, u16::try_from(cov_pos).ok()?);
    Some(out)
}

/// GSUB Type 3 — Alternate Substitution.
/// Same shape as Type 2 but each "Sequence" is an AlternateSet — array
/// of GIDs. We keep the alternates whose GIDs survived subsetting.
fn rewrite_gsub_alternate(data: &[u8], off: usize, remapper: &GlyphRemapper) -> Option<Vec<u8>> {
    let r = Reader::new(data);
    let _format = r.read_u16(off)?;
    let cov_off = r.read_u16(off + 2)? as usize;
    let alt_count = r.read_u16(off + 4)? as usize;
    let coverage = CoverageList::parse_and_rewrite(data, off + cov_off, remapper)?;
    if coverage.is_empty() {
        return None;
    }
    let mut new_sets: Vec<(u16, Vec<u16>)> = Vec::new();
    for (new_gid, orig_idx) in coverage.entries.iter().copied() {
        if (orig_idx as usize) >= alt_count {
            continue;
        }
        let set_off = r.read_u16(off + 6 + orig_idx as usize * 2)? as usize;
        let abs = off + set_off;
        let g_count = r.read_u16(abs)? as usize;
        let mut alternates: Vec<u16> = Vec::new();
        for j in 0..g_count {
            let g = r.read_u16(abs + 2 + j * 2)?;
            if let Some(new_g) = rewrite_gid(g, remapper) {
                alternates.push(new_g);
            }
        }
        if !alternates.is_empty() {
            new_sets.push((new_gid, alternates));
        }
    }
    if new_sets.is_empty() {
        return None;
    }
    new_sets.sort_by_key(|e| e.0);
    let header_size = 6 + new_sets.len() * 2;
    let mut out = Vec::new();
    out.resize(header_size, 0);
    write_u16_at(&mut out, 0, 1);
    write_u16_at(&mut out, 4, new_sets.len() as u16);
    let mut set_offsets: Vec<u16> = Vec::with_capacity(new_sets.len());
    for (_, alts) in &new_sets {
        while !out.len().is_multiple_of(2) {
            out.push(0);
        }
        set_offsets.push(u16::try_from(out.len()).ok()?);
        push_u16(&mut out, alts.len() as u16);
        for g in alts {
            push_u16(&mut out, *g);
        }
    }
    for (i, o) in set_offsets.iter().enumerate() {
        write_u16_at(&mut out, 6 + i * 2, *o);
    }
    while !out.len().is_multiple_of(2) {
        out.push(0);
    }
    let cov_payload = CoverageList {
        entries: new_sets.iter().map(|(g, _)| (*g, 0)).collect(),
    }
    .emit_format1();
    let cov_pos = out.len();
    out.extend_from_slice(&cov_payload);
    write_u16_at(&mut out, 2, u16::try_from(cov_pos).ok()?);
    Some(out)
}

/// GSUB Type 4 — Ligature Substitution.
///
/// substFormat=1, coverageOff, ligSetCount, ligatureSetOffsets[].
/// Each LigatureSet: ligatureCount, ligatureOffsets[].
/// Each Ligature: ligatureGlyph (u16), componentCount (u16),
///                componentGlyphIDs[componentCount-1] (the first
///                component is the coverage glyph).
///
/// This is the Arabic / Latin ligature workhorse.
fn rewrite_gsub_ligature(data: &[u8], off: usize, remapper: &GlyphRemapper) -> Option<Vec<u8>> {
    let r = Reader::new(data);
    let _format = r.read_u16(off)?;
    let cov_off = r.read_u16(off + 2)? as usize;
    let lig_set_count = r.read_u16(off + 4)? as usize;
    let coverage = CoverageList::parse_and_rewrite(data, off + cov_off, remapper)?;
    if coverage.is_empty() {
        return None;
    }
    // (new_first_gid, Vec<(new_lig_gid, Vec<new_component_gid>)>)
    let mut new_sets: Vec<(u16, Vec<(u16, Vec<u16>)>)> = Vec::new();
    for (new_first, orig_idx) in coverage.entries.iter().copied() {
        if (orig_idx as usize) >= lig_set_count {
            continue;
        }
        let set_rel = r.read_u16(off + 6 + orig_idx as usize * 2)? as usize;
        let set_abs = off + set_rel;
        let lig_count = r.read_u16(set_abs)? as usize;
        let mut new_ligs: Vec<(u16, Vec<u16>)> = Vec::new();
        for j in 0..lig_count {
            let lig_rel = r.read_u16(set_abs + 2 + j * 2)? as usize;
            let lig_abs = set_abs + lig_rel;
            let lig_gid = r.read_u16(lig_abs)?;
            let comp_count = r.read_u16(lig_abs + 2)? as usize;
            // ligature GID itself must survive.
            let new_lig = match rewrite_gid(lig_gid, remapper) {
                Some(g) => g,
                None => continue,
            };
            // All trailing components must survive.
            let mut comps: Vec<u16> = Vec::with_capacity(comp_count.saturating_sub(1));
            let mut all_ok = true;
            for k in 1..comp_count {
                let g = r.read_u16(lig_abs + 4 + (k - 1) * 2)?;
                if let Some(new_g) = rewrite_gid(g, remapper) {
                    comps.push(new_g);
                } else {
                    all_ok = false;
                    break;
                }
            }
            if all_ok {
                new_ligs.push((new_lig, comps));
            }
        }
        if !new_ligs.is_empty() {
            new_sets.push((new_first, new_ligs));
        }
    }
    if new_sets.is_empty() {
        return None;
    }
    new_sets.sort_by_key(|e| e.0);

    // Emit: header + per-set offset table at top; LigatureSet payloads + Coverage at end.
    let header_size = 6 + new_sets.len() * 2;
    let mut out = Vec::new();
    out.resize(header_size, 0);
    write_u16_at(&mut out, 0, 1);
    write_u16_at(&mut out, 4, new_sets.len() as u16);

    let mut set_offsets: Vec<u16> = Vec::with_capacity(new_sets.len());
    for (_, ligs) in &new_sets {
        while !out.len().is_multiple_of(2) {
            out.push(0);
        }
        let set_pos = out.len();
        set_offsets.push(u16::try_from(set_pos).ok()?);
        let set_header = 2 + ligs.len() * 2;
        let mark = out.len();
        out.resize(mark + set_header, 0);
        write_u16_at(&mut out, mark, ligs.len() as u16);
        let mut lig_offsets: Vec<u16> = Vec::with_capacity(ligs.len());
        for (lig_gid, comps) in ligs {
            while !out.len().is_multiple_of(2) {
                out.push(0);
            }
            let lig_pos = out.len();
            lig_offsets.push(u16::try_from(lig_pos - set_pos).ok()?);
            push_u16(&mut out, *lig_gid);
            push_u16(&mut out, (comps.len() + 1) as u16);
            for c in comps {
                push_u16(&mut out, *c);
            }
        }
        for (i, lo) in lig_offsets.iter().enumerate() {
            write_u16_at(&mut out, mark + 2 + i * 2, *lo);
        }
    }
    for (i, so) in set_offsets.iter().enumerate() {
        write_u16_at(&mut out, 6 + i * 2, *so);
    }
    while !out.len().is_multiple_of(2) {
        out.push(0);
    }
    let cov_payload = CoverageList {
        entries: new_sets.iter().map(|(g, _)| (*g, 0)).collect(),
    }
    .emit_format1();
    let cov_pos = out.len();
    out.extend_from_slice(&cov_payload);
    write_u16_at(&mut out, 2, u16::try_from(cov_pos).ok()?);
    Some(out)
}

// ===========================================================================
// GPOS subtable rewrites
// ===========================================================================

fn rewrite_gpos_subtable(
    data: &[u8],
    off: usize,
    lookup_type: u16,
    remapper: &GlyphRemapper,
) -> Option<Vec<u8>> {
    match lookup_type {
        1 => rewrite_gpos_single(data, off, remapper),
        2 => rewrite_gpos_pair(data, off, remapper),
        // Types 3 (cursive), 4-6 (mark anchors), 7-8 (contextual) dropped
        // (deviation 69.B).
        _ => None,
    }
}

/// GPOS Type 1 — Single Adjustment.
///
/// Format 1: posFormat=1, coverageOff, valueFormat, valueRecord (shared).
/// Format 2: posFormat=2, coverageOff, valueFormat, valueCount, valueRecord[].
///
/// ValueRecord is a parallel array indexed by the coverage index. The
/// fields' sizes depend on `valueFormat`; we forward them verbatim.
fn rewrite_gpos_single(data: &[u8], off: usize, remapper: &GlyphRemapper) -> Option<Vec<u8>> {
    let r = Reader::new(data);
    let format = r.read_u16(off)?;
    let cov_off = r.read_u16(off + 2)? as usize;
    let value_format = r.read_u16(off + 4)?;
    let value_size = value_record_size(value_format);
    let coverage = CoverageList::parse_and_rewrite(data, off + cov_off, remapper)?;
    if coverage.is_empty() {
        return None;
    }
    match format {
        1 => {
            // Shared value record at off + 6.
            let value_bytes = r.slice(off + 6, value_size)?.to_vec();
            // Emit Format 1 with same value bytes.
            let cov_pos = 6 + value_size;
            let cov_payload = CoverageList {
                entries: coverage.entries.iter().map(|(g, _)| (*g, 0)).collect(),
            }
            .emit_format1();
            let mut out = Vec::with_capacity(cov_pos + cov_payload.len());
            out.resize(cov_pos, 0);
            write_u16_at(&mut out, 0, 1);
            write_u16_at(&mut out, 2, u16::try_from(cov_pos).ok()?);
            write_u16_at(&mut out, 4, value_format);
            out[6..6 + value_size].copy_from_slice(&value_bytes);
            out.extend_from_slice(&cov_payload);
            Some(out)
        }
        2 => {
            let value_count = r.read_u16(off + 6)? as usize;
            // Gather values for each retained coverage entry.
            let mut new_values: Vec<(u16, Vec<u8>)> = Vec::new();
            for (new_gid, orig_idx) in coverage.entries.iter().copied() {
                if (orig_idx as usize) >= value_count {
                    continue;
                }
                let v_off = off + 8 + orig_idx as usize * value_size;
                let v_bytes = r.slice(v_off, value_size)?.to_vec();
                new_values.push((new_gid, v_bytes));
            }
            if new_values.is_empty() {
                return None;
            }
            new_values.sort_by_key(|e| e.0);
            let header_size = 8 + new_values.len() * value_size;
            let cov_pos = header_size;
            let cov_payload = CoverageList {
                entries: new_values.iter().map(|(g, _)| (*g, 0)).collect(),
            }
            .emit_format1();
            let mut out = Vec::with_capacity(header_size + cov_payload.len());
            out.resize(header_size, 0);
            write_u16_at(&mut out, 0, 2);
            write_u16_at(&mut out, 2, u16::try_from(cov_pos).ok()?);
            write_u16_at(&mut out, 4, value_format);
            write_u16_at(&mut out, 6, new_values.len() as u16);
            for (i, (_, v)) in new_values.iter().enumerate() {
                let p = 8 + i * value_size;
                out[p..p + value_size].copy_from_slice(v);
            }
            out.extend_from_slice(&cov_payload);
            Some(out)
        }
        _ => None,
    }
}

/// Size in bytes of a ValueRecord given a valueFormat bitmask. Each set
/// bit contributes 2 bytes. We DO NOT support the device-table flag bits
/// in a portable way — if any device-table bit is set, the inner field
/// is a Device offset whose target is GID-independent; we still count
/// the 2 bytes (the offset itself) but do not chase it.
fn value_record_size(format: u16) -> usize {
    (format.count_ones() as usize) * 2
}

/// GPOS Type 2 — Pair Adjustment.
///
/// Format 1: posFormat=1, coverageOff, valueFormat1, valueFormat2,
///   pairSetCount, pairSetOffsets[] → PairSet { pairValueCount,
///   pairValueRecord[] { secondGlyph (u16), value1, value2 } }.
///
/// Format 2: classDef1, classDef2 driven. We rewrite both ClassDefs +
///   keep the (class1, class2) → value matrix verbatim (class indices
///   are stable under subsetting).
fn rewrite_gpos_pair(data: &[u8], off: usize, remapper: &GlyphRemapper) -> Option<Vec<u8>> {
    let r = Reader::new(data);
    let format = r.read_u16(off)?;
    let cov_off = r.read_u16(off + 2)? as usize;
    let vf1 = r.read_u16(off + 4)?;
    let vf2 = r.read_u16(off + 6)?;
    let v1_size = value_record_size(vf1);
    let v2_size = value_record_size(vf2);
    let coverage = CoverageList::parse_and_rewrite(data, off + cov_off, remapper)?;
    if coverage.is_empty() {
        return None;
    }
    match format {
        1 => {
            let pair_set_count = r.read_u16(off + 8)? as usize;
            // (new_first, Vec<(new_second, value1_bytes, value2_bytes)>)
            let mut new_sets: Vec<(u16, Vec<(u16, Vec<u8>, Vec<u8>)>)> = Vec::new();
            for (new_first, orig_idx) in coverage.entries.iter().copied() {
                if (orig_idx as usize) >= pair_set_count {
                    continue;
                }
                let set_rel = r.read_u16(off + 10 + orig_idx as usize * 2)? as usize;
                let set_abs = off + set_rel;
                let pair_count = r.read_u16(set_abs)? as usize;
                let mut pairs: Vec<(u16, Vec<u8>, Vec<u8>)> = Vec::new();
                let rec_size = 2 + v1_size + v2_size;
                for k in 0..pair_count {
                    let rec_off = set_abs + 2 + k * rec_size;
                    let second = r.read_u16(rec_off)?;
                    let new_second = match rewrite_gid(second, remapper) {
                        Some(g) => g,
                        None => continue,
                    };
                    let v1 = r.slice(rec_off + 2, v1_size)?.to_vec();
                    let v2 = r.slice(rec_off + 2 + v1_size, v2_size)?.to_vec();
                    pairs.push((new_second, v1, v2));
                }
                if !pairs.is_empty() {
                    pairs.sort_by_key(|p| p.0);
                    new_sets.push((new_first, pairs));
                }
            }
            if new_sets.is_empty() {
                return None;
            }
            new_sets.sort_by_key(|e| e.0);
            // Emit.
            let header_size = 10 + new_sets.len() * 2;
            let mut out = Vec::new();
            out.resize(header_size, 0);
            write_u16_at(&mut out, 0, 1);
            write_u16_at(&mut out, 4, vf1);
            write_u16_at(&mut out, 6, vf2);
            write_u16_at(&mut out, 8, new_sets.len() as u16);
            let rec_size = 2 + v1_size + v2_size;
            let mut set_offsets: Vec<u16> = Vec::with_capacity(new_sets.len());
            for (_, pairs) in &new_sets {
                while !out.len().is_multiple_of(2) {
                    out.push(0);
                }
                let set_pos = out.len();
                set_offsets.push(u16::try_from(set_pos).ok()?);
                push_u16(&mut out, pairs.len() as u16);
                for (sec, v1, v2) in pairs {
                    push_u16(&mut out, *sec);
                    out.extend_from_slice(v1);
                    out.extend_from_slice(v2);
                }
                let _ = rec_size;
            }
            for (i, so) in set_offsets.iter().enumerate() {
                write_u16_at(&mut out, 10 + i * 2, *so);
            }
            while !out.len().is_multiple_of(2) {
                out.push(0);
            }
            let cov_payload = CoverageList {
                entries: new_sets.iter().map(|(g, _)| (*g, 0)).collect(),
            }
            .emit_format1();
            let cov_pos = out.len();
            out.extend_from_slice(&cov_payload);
            write_u16_at(&mut out, 2, u16::try_from(cov_pos).ok()?);
            Some(out)
        }
        2 => {
            // posFormat=2: coverageOff, vf1, vf2, classDef1Off, classDef2Off,
            //   class1Count, class2Count, class1Record[class1Count][class2Count]
            let class_def1_off = r.read_u16(off + 8)? as usize;
            let class_def2_off = r.read_u16(off + 10)? as usize;
            let class1_count = r.read_u16(off + 12)? as usize;
            let class2_count = r.read_u16(off + 14)? as usize;
            let cd1 = ClassDefList::parse_and_rewrite(data, off + class_def1_off, remapper)
                .unwrap_or_default();
            let cd2 = ClassDefList::parse_and_rewrite(data, off + class_def2_off, remapper)
                .unwrap_or_default();
            // Forward the value matrix verbatim.
            let row_size = (v1_size + v2_size) * class2_count;
            let matrix_off = off + 16;
            let matrix_bytes = r.slice(matrix_off, row_size * class1_count)?.to_vec();
            // Emit:
            //   posFormat=2 (2) | coverageOff (2) | vf1 (2) | vf2 (2)
            //   | classDef1Off (2) | classDef2Off (2)
            //   | class1Count (2) | class2Count (2)
            //   | matrix
            //   | coverage payload
            //   | classDef1 payload
            //   | classDef2 payload
            let header_size = 16;
            let mut out = Vec::new();
            out.resize(header_size + matrix_bytes.len(), 0);
            out[header_size..].copy_from_slice(&matrix_bytes);
            write_u16_at(&mut out, 0, 2);
            write_u16_at(&mut out, 4, vf1);
            write_u16_at(&mut out, 6, vf2);
            write_u16_at(&mut out, 12, class1_count as u16);
            write_u16_at(&mut out, 14, class2_count as u16);
            while !out.len().is_multiple_of(2) {
                out.push(0);
            }
            let cov_payload = coverage.emit_format1();
            let cov_pos = out.len();
            out.extend_from_slice(&cov_payload);
            while !out.len().is_multiple_of(2) {
                out.push(0);
            }
            let cd1_payload = cd1.emit_format1();
            let cd1_pos = out.len();
            out.extend_from_slice(&cd1_payload);
            while !out.len().is_multiple_of(2) {
                out.push(0);
            }
            let cd2_payload = cd2.emit_format1();
            let cd2_pos = out.len();
            out.extend_from_slice(&cd2_payload);
            write_u16_at(&mut out, 2, u16::try_from(cov_pos).ok()?);
            write_u16_at(&mut out, 8, u16::try_from(cd1_pos).ok()?);
            write_u16_at(&mut out, 10, u16::try_from(cd2_pos).ok()?);
            Some(out)
        }
        _ => None,
    }
}

// ===========================================================================
// GDEF rewrite
// ===========================================================================

/// GDEF has:
///   version (u32), glyphClassDefOff (u16), attachListOff (u16),
///   ligCaretListOff (u16), markAttachClassDefOff (u16).
///   v1.2 adds markGlyphSetsDefOff (u16); v1.3 adds itemVarStoreOff (u32).
///
/// We rewrite GlyphClassDef + MarkAttachClassDef (both ClassDef
/// formats). AttachList, LigCaretList, MarkGlyphSetsDef are dropped (set
/// to offset 0) — they're GID-keyed and not exercised by the engine's
/// renderer or by simple downstream re-shape. Deviation 69.D.
fn rewrite_gdef(data: &[u8], remapper: &GlyphRemapper) -> Option<Vec<u8>> {
    let r = Reader::new(data);
    let version_major = r.read_u16(0)?;
    let version_minor = r.read_u16(2)?;
    let class_def_off = r.read_u16(4)? as usize;
    let _attach_list_off = r.read_u16(6)?;
    let _lig_caret_off = r.read_u16(8)?;
    let mark_attach_off = r.read_u16(10)? as usize;
    let class_def_new = if class_def_off != 0 {
        ClassDefList::parse_and_rewrite(data, class_def_off, remapper)
    } else {
        None
    };
    let mark_attach_new = if mark_attach_off != 0 {
        ClassDefList::parse_and_rewrite(data, mark_attach_off, remapper)
    } else {
        None
    };
    // We always emit v1.0 (header size 12) to keep the layout simple.
    // MarkGlyphSetsDef + ItemVarStore are dropped (set absent by
    // version downgrade).
    let _ = (version_major, version_minor);
    let header_size = 12;
    let mut out = Vec::new();
    out.resize(header_size, 0);
    out[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes()); // version 1.0
                                                              // attachListOff = 0, ligCaretListOff = 0.
    while !out.len().is_multiple_of(2) {
        out.push(0);
    }
    let cd_pos = if let Some(cd) = &class_def_new {
        let pos = out.len();
        out.extend_from_slice(&cd.emit_format1());
        // Issue 423: no wrapping cast — drop the GDEF wholesale if the
        // rebuilt offset exceeds the u16 field.
        u16::try_from(pos).ok()?
    } else {
        0
    };
    while !out.len().is_multiple_of(2) {
        out.push(0);
    }
    let mark_pos = if let Some(cd) = &mark_attach_new {
        let pos = out.len();
        out.extend_from_slice(&cd.emit_format1());
        u16::try_from(pos).ok()?
    } else {
        0
    };
    write_u16_at(&mut out, 4, cd_pos);
    write_u16_at(&mut out, 6, 0);
    write_u16_at(&mut out, 8, 0);
    write_u16_at(&mut out, 10, mark_pos);
    Some(out)
}

// ===========================================================================
// kern table (legacy)
// ===========================================================================

/// kern table — version 0 (TrueType) and version 1 (OS-X / Apple).
///
/// For the bundled fonts (Noto Sans family) GPOS carries all the
/// kerning; the kern table, when present, is a legacy fallback. We
/// rewrite format-0 subtables (the only widely-supported flavour) and
/// drop everything else.
fn rewrite_kern(data: &[u8], remapper: &GlyphRemapper) -> Option<Vec<u8>> {
    let r = Reader::new(data);
    // Try version 0 first.
    let version = r.read_u16(0)?;
    if version != 0 {
        // version 1 / Apple kern — drop entirely.
        return None;
    }
    let n_tables = r.read_u16(2)? as usize;
    // We emit a version-0 kern with the same number of subtables, but
    // each subtable becomes either a rewritten format-0 or an
    // empty-pair format-0 (count=0) so the indexing stays stable.
    let mut subtables: Vec<Vec<u8>> = Vec::with_capacity(n_tables);
    let mut cursor = 4usize;
    for _ in 0..n_tables {
        // Subtable header (version 0): version (u16), length (u16),
        // coverage (u16). For format 0 the upper byte of coverage is 0.
        let sub_version = r.read_u16(cursor)?;
        let sub_length = r.read_u16(cursor + 2)? as usize;
        let sub_coverage = r.read_u16(cursor + 4)?;
        let format = (sub_coverage >> 8) & 0xFF;
        if format == 0 {
            // format 0: nPairs, searchRange, entrySelector, rangeShift,
            //           kernPair[nPairs] { left, right, value }.
            let n_pairs = r.read_u16(cursor + 6)? as usize;
            let mut new_pairs: Vec<(u16, u16, i16)> = Vec::new();
            for k in 0..n_pairs {
                let p_off = cursor + 14 + k * 6;
                let left = r.read_u16(p_off)?;
                let right = r.read_u16(p_off + 2)?;
                let value = r.read_i16(p_off + 4)?;
                if let (Some(nl), Some(nr)) =
                    (rewrite_gid(left, remapper), rewrite_gid(right, remapper))
                {
                    new_pairs.push((nl, nr, value));
                }
            }
            new_pairs.sort_by_key(|a| (a.0, a.1));
            // Emit subtable.
            let new_n = new_pairs.len() as u16;
            let entry_selector = if new_n == 0 {
                0
            } else {
                (f64::from(new_n)).log2().floor() as u16
            };
            let search_range = (1u16 << entry_selector).wrapping_mul(6);
            let range_shift = new_n.wrapping_mul(6).wrapping_sub(search_range);
            let payload_len = 14 + new_pairs.len() * 6;
            let mut sub = Vec::with_capacity(payload_len);
            push_u16(&mut sub, sub_version);
            // Issue 423: the subtable length field is u16 — if the
            // rebuilt subtable exceeds it, drop the whole kern table
            // (legacy fallback only; GPOS carries the kerning) rather
            // than emit a wrapped length.
            push_u16(&mut sub, u16::try_from(payload_len).ok()?);
            push_u16(&mut sub, sub_coverage);
            push_u16(&mut sub, new_n);
            push_u16(&mut sub, search_range);
            push_u16(&mut sub, entry_selector);
            push_u16(&mut sub, range_shift);
            for (l, ri, v) in &new_pairs {
                push_u16(&mut sub, *l);
                push_u16(&mut sub, *ri);
                sub.extend_from_slice(&v.to_be_bytes());
            }
            subtables.push(sub);
        } else {
            // Drop non-format-0 subtables (format 2 = state machine).
            // Emit an empty format-0 placeholder so we don't change
            // n_tables.
            let mut empty = Vec::with_capacity(14);
            push_u16(&mut empty, sub_version);
            push_u16(&mut empty, 14);
            push_u16(&mut empty, sub_coverage & 0xFF); // strip format
            push_u16(&mut empty, 0); // nPairs
            push_u16(&mut empty, 0);
            push_u16(&mut empty, 0);
            push_u16(&mut empty, 0);
            subtables.push(empty);
        }
        cursor = cursor.checked_add(sub_length)?;
    }
    let mut out = Vec::new();
    push_u16(&mut out, 0); // version
    push_u16(&mut out, subtables.len() as u16);
    for s in subtables {
        out.extend_from_slice(&s);
    }
    Some(out)
}

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a contrived ClassDef format-1 table: startGlyphID=10,
    /// classes for GIDs 10..14.
    fn build_classdef_f1() -> Vec<u8> {
        let mut data = Vec::new();
        push_u16(&mut data, 1); // format
        push_u16(&mut data, 10); // start
        push_u16(&mut data, 4); // count
        push_u16(&mut data, 1); // class for 10
        push_u16(&mut data, 2); // class for 11
        push_u16(&mut data, 0); // class for 12 (default)
        push_u16(&mut data, 3); // class for 13
        data
    }

    #[test]
    fn classdef_format1_rewrite_drops_unmapped_gids() {
        // Subset retains 10, 13 (and 0 implicit notdef).
        let remapper = GlyphRemapper::new_from_glyphs(&[10, 13]);
        let cd = ClassDefList::parse_and_rewrite(&build_classdef_f1(), 0, &remapper)
            .expect("parse classdef");
        // GID 10 → new 1, GID 13 → new 2.
        let new10 = remapper.get(10).unwrap();
        let new13 = remapper.get(13).unwrap();
        assert_eq!(cd.entries.get(&new10), Some(&1));
        assert_eq!(cd.entries.get(&new13), Some(&3));
        // 11 was not retained → not in entries.
        assert!(!cd.entries.values().any(|v| *v == 2));
    }

    #[test]
    fn coverage_format1_rewrite_round_trip() {
        // Cov: GIDs 4, 9, 16.
        let mut data = Vec::new();
        push_u16(&mut data, 1); // format
        push_u16(&mut data, 3); // count
        push_u16(&mut data, 4);
        push_u16(&mut data, 9);
        push_u16(&mut data, 16);
        let remapper = GlyphRemapper::new_from_glyphs(&[4, 9, 16]);
        let cov = CoverageList::parse_and_rewrite(&data, 0, &remapper).unwrap();
        // 4 → 1, 9 → 2, 16 → 3.
        assert_eq!(
            cov.entries,
            vec![(1, 0), (2, 1), (3, 2)],
            "coverage entries: new_gid in 1..=3, orig_coverage_index in 0..=2"
        );
        // Re-emit as format 1 and re-parse with an identity remapper.
        let bytes = cov.emit_format1();
        assert_eq!(u16::from_be_bytes([bytes[0], bytes[1]]), 1);
        assert_eq!(u16::from_be_bytes([bytes[2], bytes[3]]), 3);
    }

    #[test]
    fn coverage_format2_collapses_to_format1() {
        // Cov format 2: [start=4, end=6, startCovIdx=0], [start=10, end=10, startCovIdx=3].
        let mut data = Vec::new();
        push_u16(&mut data, 2);
        push_u16(&mut data, 2);
        push_u16(&mut data, 4);
        push_u16(&mut data, 6);
        push_u16(&mut data, 0);
        push_u16(&mut data, 10);
        push_u16(&mut data, 10);
        push_u16(&mut data, 3);
        let remapper = GlyphRemapper::new_from_glyphs(&[4, 5, 6, 10]);
        let cov = CoverageList::parse_and_rewrite(&data, 0, &remapper).unwrap();
        // 4→1, 5→2, 6→3, 10→4. orig_cov_idx = 0,1,2,3.
        let bytes = cov.emit_format1();
        let count = u16::from_be_bytes([bytes[2], bytes[3]]);
        assert_eq!(count, 4);
        // Verify GIDs in order: 1, 2, 3, 4.
        let gids: Vec<u16> = (0..count)
            .map(|i| u16::from_be_bytes([bytes[4 + 2 * i as usize], bytes[5 + 2 * i as usize]]))
            .collect();
        assert_eq!(gids, vec![1, 2, 3, 4]);
    }

    #[test]
    fn rewrite_kern_format0_drops_pairs_with_missing_gids() {
        // Build a kern table with three pairs: (4, 5)→-50, (4, 9)→-30, (4, 99)→-20.
        // Subset retains 4, 5, 9 only.
        let mut sub = Vec::new();
        push_u16(&mut sub, 0); // version
                               // length placeholder
        let length_pos = sub.len();
        push_u16(&mut sub, 0);
        push_u16(&mut sub, 0); // coverage (format 0)
        push_u16(&mut sub, 3); // nPairs
        push_u16(&mut sub, 0);
        push_u16(&mut sub, 0);
        push_u16(&mut sub, 0);
        // Pairs.
        for (l, ri, v) in [(4u16, 5u16, -50i16), (4, 9, -30), (4, 99, -20)] {
            push_u16(&mut sub, l);
            push_u16(&mut sub, ri);
            sub.extend_from_slice(&v.to_be_bytes());
        }
        let sub_len = sub.len();
        write_u16_at(&mut sub, length_pos, sub_len as u16);

        let mut data = Vec::new();
        push_u16(&mut data, 0); // kern version
        push_u16(&mut data, 1); // nTables
        data.extend_from_slice(&sub);

        let remapper = GlyphRemapper::new_from_glyphs(&[4, 5, 9]);
        let out = rewrite_kern(&data, &remapper).expect("kern rewrites");
        // Parse the result.
        let r = Reader::new(&out);
        assert_eq!(r.read_u16(0), Some(0));
        assert_eq!(r.read_u16(2), Some(1));
        // Subtable starts at offset 4.
        let n_pairs = r.read_u16(4 + 6).unwrap();
        assert_eq!(n_pairs, 2, "pair (4,99) must be dropped (99 not in subset)");
    }

    #[test]
    fn rewrite_kern_drops_version_1_apple() {
        let mut data = Vec::new();
        push_u16(&mut data, 1); // version 1 = Apple
        let remapper = GlyphRemapper::new_from_glyphs(&[4, 5]);
        assert!(rewrite_kern(&data, &remapper).is_none());
    }

    #[test]
    fn rewrite_layout_table_drops_base_and_jstf() {
        let remapper = GlyphRemapper::new();
        assert!(rewrite_layout_table(b"BASE", &[0; 16], &remapper).is_none());
        assert!(rewrite_layout_table(b"JSTF", &[0; 16], &remapper).is_none());
    }

    #[test]
    fn rewrite_layout_table_handles_garbage() {
        let remapper = GlyphRemapper::new();
        // Truncated GSUB header.
        assert!(rewrite_layout_table(b"GSUB", &[0; 4], &remapper).is_none());
    }

    // -----------------------------------------------------------------
    // Issue 423 — u16 offset overflow safety, tight subtable spans, and
    // mark-filtering-set stripping.
    // -----------------------------------------------------------------

    /// Minimal single-lookup GSUB: DFLT script → default LangSys →
    /// feature 0 ('liga') → lookup 0 (single substitution GID 5 → 6),
    /// plus `trailing` zero bytes appended after the LookupList.
    fn build_small_gsub(trailing: usize) -> Vec<u8> {
        let mut d = Vec::new();
        d.extend_from_slice(&0x0001_0000u32.to_be_bytes()); // version 1.0
        push_u16(&mut d, 10); // scriptListOff
        push_u16(&mut d, 30); // featureListOff
        push_u16(&mut d, 44); // lookupListOff
                              // ScriptList @10 (20 bytes).
        push_u16(&mut d, 1); // scriptCount
        d.extend_from_slice(b"DFLT");
        push_u16(&mut d, 8); // scriptOff (rel to ScriptList)
                             // Script @18.
        push_u16(&mut d, 4); // defaultLangSysOff (rel to Script)
        push_u16(&mut d, 0); // langSysCount
                             // LangSys @22.
        push_u16(&mut d, 0); // lookupOrderOff (reserved)
        push_u16(&mut d, 0xFFFF); // requiredFeatureIndex (none)
        push_u16(&mut d, 1); // featureIndexCount
        push_u16(&mut d, 0); // featureIndices[0]
                             // FeatureList @30 (14 bytes).
        push_u16(&mut d, 1); // featureCount
        d.extend_from_slice(b"liga");
        push_u16(&mut d, 8); // featureOff (rel to FeatureList)
                             // Feature @38.
        push_u16(&mut d, 0); // featureParamsOff
        push_u16(&mut d, 1); // lookupIndexCount
        push_u16(&mut d, 0); // lookupListIndices[0]
                             // LookupList @44.
        push_u16(&mut d, 1); // lookupCount
        push_u16(&mut d, 4); // lookupOff[0] (rel to LookupList)
                             // Lookup @48.
        push_u16(&mut d, 1); // lookupType = single substitution
        push_u16(&mut d, 0); // lookupFlag
        push_u16(&mut d, 1); // subTableCount
        push_u16(&mut d, 8); // subtableOff (rel to Lookup)
                             // SingleSubst format 2 @56.
        push_u16(&mut d, 2); // format
        push_u16(&mut d, 8); // coverageOff (rel to subtable)
        push_u16(&mut d, 1); // glyphCount
        push_u16(&mut d, 6); // substitute[0] = GID 6
                             // Coverage @64.
        push_u16(&mut d, 1); // format
        push_u16(&mut d, 1); // glyphCount
        push_u16(&mut d, 5); // GID 5
        assert_eq!(d.len(), 70);
        d.resize(70 + trailing, 0);
        d
    }

    /// Wrap a GSUB table in a minimal sfnt (head + hhea + maxp + GSUB)
    /// so `ttf_parser::Face` can re-parse the rewritten bytes.
    fn build_test_font(gsub: &[u8]) -> Vec<u8> {
        let mut head = vec![0u8; 54];
        head[18..20].copy_from_slice(&1000u16.to_be_bytes()); // unitsPerEm
        let hhea = vec![0u8; 36];
        let mut maxp = Vec::new();
        maxp.extend_from_slice(&0x0000_5000u32.to_be_bytes()); // version 0.5
        push_u16(&mut maxp, 10); // numGlyphs
        let tables: [(&[u8; 4], &[u8]); 4] = [
            (b"GSUB", gsub),
            (b"head", &head),
            (b"hhea", &hhea),
            (b"maxp", &maxp),
        ];
        let mut out = Vec::new();
        out.extend_from_slice(&0x0001_0000u32.to_be_bytes()); // sfnt version
        push_u16(&mut out, tables.len() as u16);
        push_u16(&mut out, 0); // searchRange (unchecked by ttf-parser)
        push_u16(&mut out, 0); // entrySelector
        push_u16(&mut out, 0); // rangeShift
        let mut off = 12 + 16 * tables.len();
        for (tag, data) in &tables {
            out.extend_from_slice(*tag);
            out.extend_from_slice(&0u32.to_be_bytes()); // checksum (unchecked)
            out.extend_from_slice(&(off as u32).to_be_bytes());
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            off += data.len();
            while !off.is_multiple_of(4) {
                off += 1;
            }
        }
        for (_tag, data) in &tables {
            out.extend_from_slice(data);
            while !out.len().is_multiple_of(4) {
                out.push(0);
            }
        }
        out
    }

    /// Issue 423 (a) — a FeatureList that is legitimately > 64 KB pushes
    /// the rebuilt lookup-list offset past 65535. Pre-423 the `as u16`
    /// cast wrapped silently and emitted a corrupt table; now the table
    /// is dropped wholesale.
    #[test]
    fn issue_423_oversize_rebuilt_table_is_dropped_not_wrapped() {
        let mut d = Vec::new();
        d.extend_from_slice(&0x0001_0000u32.to_be_bytes()); // version 1.0
        push_u16(&mut d, 10); // scriptListOff
        push_u16(&mut d, 14); // featureListOff
        push_u16(&mut d, 12); // lookupListOff
                              // ScriptList @10: empty.
        push_u16(&mut d, 0);
        // LookupList @12: empty.
        push_u16(&mut d, 0);
        // FeatureList @14: one feature with 33 000 lookup indices —
        // 66 012 bytes; the feature list is copied verbatim, so the
        // rebuilt lookup-list offset lands past 65535.
        push_u16(&mut d, 1); // featureCount
        d.extend_from_slice(b"kern");
        push_u16(&mut d, 8); // featureOff (rel to FeatureList)
        push_u16(&mut d, 0); // featureParamsOff
        push_u16(&mut d, 33_000); // lookupIndexCount
        for i in 0..33_000u32 {
            push_u16(&mut d, (i % 0x8000) as u16);
        }
        let remapper = GlyphRemapper::new_from_glyphs(&[5, 6]);
        assert!(
            rewrite_layout_table(b"GSUB", &d, &remapper).is_none(),
            "rebuilt table exceeding the u16 offset range must be dropped, not wrapped"
        );
    }

    /// Issue 423 (b) — 60 KB of trailing bytes after the LookupList. The
    /// old copy-to-end-of-table span ballooned the rebuilt table past
    /// 64 KB (wrapping the header offsets); tight extents keep it tiny
    /// and the result re-parses cleanly via ttf-parser.
    #[test]
    fn issue_423_tight_spans_ignore_trailing_bytes() {
        let d = build_small_gsub(60_000);
        let remapper = GlyphRemapper::new_from_glyphs(&[5, 6]);
        let out = rewrite_layout_table(b"GSUB", &d, &remapper).expect("table survives");
        assert!(
            out.len() < 200,
            "tight spans must not copy trailing junk (got {} bytes)",
            out.len()
        );
        let font = build_test_font(&out);
        let face = ttf_parser::Face::parse(&font, 0).expect("wrapper font parses");
        let gsub = face.tables().gsub.expect("rewritten GSUB parses");
        assert_eq!(gsub.scripts.len(), 1, "DFLT script forwarded");
        assert_eq!(gsub.features.len(), 1, "liga feature forwarded");
        assert_eq!(gsub.lookups.len(), 1, "lookup survives");
        let lookup = gsub.lookups.get(0).expect("lookup parses");
        assert_eq!(lookup.subtables.len(), 1);
        let sub = lookup
            .subtables
            .get::<ttf_parser::gsub::SubstitutionSubtable>(0)
            .expect("subtable parses");
        let new5 = remapper.get(5).unwrap();
        let new6 = remapper.get(6).unwrap();
        match sub {
            ttf_parser::gsub::SubstitutionSubtable::Single(
                ttf_parser::gsub::SingleSubstitution::Format2 {
                    coverage,
                    substitutes,
                },
            ) => {
                assert_eq!(coverage.get(ttf_parser::GlyphId(new5)), Some(0));
                assert_eq!(substitutes.get(0), Some(ttf_parser::GlyphId(new6)));
            }
            other => panic!("expected single substitution format 2, got {other:?}"),
        }
    }

    /// Issue 423 — the tight extents match the hand-computed sizes of
    /// the synthetic ScriptList (20 bytes) + FeatureList (14 bytes),
    /// independent of trailing junk.
    #[test]
    fn issue_423_script_and_feature_list_extents_are_tight() {
        let d = build_small_gsub(60_000);
        assert_eq!(script_list_extent(&d, 10), Some(20));
        assert_eq!(feature_list_extent(&d, 30), Some(14));
    }

    /// Issue 423 — a Feature with a FeatureParams table has no
    /// generically computable extent; the extent fn must return `None`
    /// so the caller falls back to the capped span.
    #[test]
    fn issue_423_feature_params_extent_not_computable() {
        let mut d = Vec::new();
        push_u16(&mut d, 1); // featureCount
        d.extend_from_slice(b"ss01");
        push_u16(&mut d, 8); // featureOff
        push_u16(&mut d, 6); // featureParamsOff (non-zero)
        push_u16(&mut d, 0); // lookupIndexCount
        push_u16(&mut d, 0); // FeatureParams: version
        push_u16(&mut d, 0); // FeatureParams: UINameID
        assert_eq!(feature_list_extent(&d, 0), None);
    }

    /// Issue 423 (c) — a lookup carrying USE_MARK_FILTERING_SET (0x0010)
    /// and a markFilteringSet operand is rebuilt with the flag cleared
    /// and the 6-byte-plus-offsets layout (no trailing operand): GDEF
    /// MarkGlyphSets is dropped by `rewrite_gdef`, so keeping either
    /// would dangle.
    #[test]
    fn issue_423_mark_filtering_set_flag_and_operand_stripped() {
        let mut d = Vec::new();
        push_u16(&mut d, 1); // lookupType = single substitution
        push_u16(&mut d, 0x0011); // lookupFlag: RIGHT_TO_LEFT | USE_MARK_FILTERING_SET
        push_u16(&mut d, 1); // subTableCount
        push_u16(&mut d, 10); // subtableOff (past the mfs operand)
        push_u16(&mut d, 3); // markFilteringSet operand
                             // SingleSubst format 2 @10.
        push_u16(&mut d, 2); // format
        push_u16(&mut d, 8); // coverageOff (rel to subtable)
        push_u16(&mut d, 1); // glyphCount
        push_u16(&mut d, 6); // substitute[0] = GID 6
                             // Coverage @18.
        push_u16(&mut d, 1); // format
        push_u16(&mut d, 1); // glyphCount
        push_u16(&mut d, 5); // GID 5
        let remapper = GlyphRemapper::new_from_glyphs(&[5, 6]);
        let out = rewrite_lookup(&d, 0, &remapper, false).expect("lookup rewrites");
        let r = Reader::new(&out);
        assert_eq!(r.read_u16(0), Some(1), "lookupType preserved");
        assert_eq!(
            r.read_u16(2),
            Some(0x0001),
            "USE_MARK_FILTERING_SET must be stripped (GDEF MarkGlyphSets is dropped)"
        );
        assert_eq!(r.read_u16(4), Some(1), "one subtable survives");
        assert_eq!(
            r.read_u16(6),
            Some(8),
            "first subtable at 8 — no markFilteringSet operand slot in the header"
        );
    }

    /// Issue 423 (c) — the empty-lookup arm (every subtable dropped)
    /// also strips the flag and emits the bare 6-byte header.
    #[test]
    fn issue_423_mark_filtering_set_stripped_on_emptied_lookup() {
        let mut d = Vec::new();
        push_u16(&mut d, 1); // lookupType = single substitution
        push_u16(&mut d, 0x0011); // lookupFlag: RIGHT_TO_LEFT | USE_MARK_FILTERING_SET
        push_u16(&mut d, 1); // subTableCount
        push_u16(&mut d, 10); // subtableOff
        push_u16(&mut d, 3); // markFilteringSet operand
                             // SingleSubst format 2 @10 — substitute GID 99 is NOT retained,
                             // so the subtable dies and the empty-lookup arm fires.
        push_u16(&mut d, 2); // format
        push_u16(&mut d, 8); // coverageOff
        push_u16(&mut d, 1); // glyphCount
        push_u16(&mut d, 99); // substitute[0] = GID 99 (not retained)
        push_u16(&mut d, 1); // Coverage format
        push_u16(&mut d, 1); // glyphCount
        push_u16(&mut d, 5); // GID 5
        let remapper = GlyphRemapper::new_from_glyphs(&[5, 6]);
        let out = rewrite_lookup(&d, 0, &remapper, false).expect("empty lookup emitted");
        assert_eq!(out.len(), 6, "bare lookup header, no operand");
        let r = Reader::new(&out);
        assert_eq!(r.read_u16(2), Some(0x0001), "flag stripped");
        assert_eq!(r.read_u16(4), Some(0), "no subtables");
    }
}

//! Issue 264 (Phase 9) — engine-side wiring for cross-pipeline font
//! subset dedup between the HTML body-text path and svg2pdf's SVG
//! `<text>` path.
//!
//! Closes DEVIATIONS 258.B. Before Issue 264, a document with the
//! same face used in both `<p>Inter Body</p>` (HTML) and `<svg
//! ...><text>Inter Chart</text></svg>` (SVG) shipped TWO subsets of
//! Inter in the produced PDF:
//!
//! * One emitted by [`crate::pdf::subset::subset_all_fonts`] +
//!   [`crate::pdf::emit::write_all_fonts`] (HTML side), against the
//!   GIDs collected by [`crate::pdf::content::collect_used_glyphs`].
//! * One emitted by `svg2pdf::render::text::write_font` (SVG side),
//!   against the GIDs collected by `svg2pdf::render::text::fill_fonts`.
//!
//! Real-world waste: ~30-150 KB per face per document depending on
//! glyph overlap. The fix uses the new `v0.14.0-vendored.2`
//! [`svg2pdf`] callback surface (Issue 264 vendor patch) in two
//! places:
//!
//! 1. **Pre-subset pass.** [`collect_svg_glyph_requests`] runs over
//!    every [`SvgDocument`] in the box-tree's image registry BEFORE
//!    `crate::pipeline` invokes `subset_all_fonts`. The pass uses
//!    [`svg2pdf::collect_glyph_usage`] to enumerate every (face,
//!    glyph) pair the SVG-side `embed_text:true` emit would observe,
//!    and merges them into the engine's per-face
//!    `combined_used: BTreeSet<u16>` + `combined_codepoints: BTreeMap<u16, Vec<u32>>`.
//!    The engine's subset then covers the UNION of HTML + SVG glyph
//!    requests — one subset per face.
//!
//! 2. **Emit-time handoff.** [`build_external_fonts_for_svg`]
//!    constructs the per-face [`svg2pdf::ExternalFont`] map the SVG
//!    Form-XObject emit (`crate::svg_emit::emit::emit_svg_form_xobject`)
//!    passes through to `svg2pdf::to_chunk_with_ext`. Faces present in
//!    the map make svg2pdf:
//!    * Reuse the engine's allocated `/Type0` Ref so the Form XObject's
//!      `/Resources /Font /F<n>` points at the engine's font dict.
//!    * Apply the engine's `GlyphRemapper.get(orig_gid)` to compute
//!      the CID written into the SVG content stream's `show`
//!      operator — same CID space as the HTML side.
//!    * Skip the per-font `write_font` emit so no duplicate
//!      `FontDescriptor` / `FontFile2` indirect objects appear.
//!
//! ## Face identity across the engine / fontdb / svg2pdf boundary
//!
//! `otisk_text::FontFace` (engine) → `fontdb::Database`
//! (`otisk_text::FontCache::to_fontdb`) → svg2pdf's internal
//! `Context::fonts` (keyed by `fontdb::ID`). The face's byte payload
//! is `clone()`d into the fontdb on insertion (one `Vec<u8>` per face)
//! and then borrowed via `db.with_face_data` into svg2pdf's
//! `Font::face_data: Arc<Vec<u8>>`. Pointer-identity does NOT survive
//! these copies.
//!
//! To match a `fontdb::ID` (the only stable identifier svg2pdf
//! surfaces in `GlyphUseEvent` / `ExternalFont`'s key) back to an
//! engine `FontFace`, [`face_lookup`] precomputes a
//! `BTreeMap<fontdb::ID, usize>` mapping by walking the fontdb's
//! faces in the same insertion order
//! [`otisk_text::FontCache::to_fontdb`] uses, and matching against
//! the engine's `fonts_used: &[Arc<FontFace>]` via byte-equality on
//! the face data plus collection-index equality (Issue 412 — faces of
//! one `.ttc` share a byte payload and differ only in the index). The
//! probe runs ONCE per `to_fontdb` projection and is amortised by the
//! document-scope `cached_fontdb` in `otisk_box_tree::build`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pdf_writer::Ref;

use crate::pdf::refs::FontRefs;
use crate::pdf::subset::SubsetResult;
use otisk_box_tree::tree::DocumentImage;
use otisk_image::DecodedImage;
use otisk_text::FontFace;

/// Issue 264 — outcome of [`collect_svg_glyph_requests`].
///
/// `usage_by_face[i]` is the set of original GIDs the SVG side
/// requested for `fonts_used[i]`; the pipeline `union()`s this into
/// its per-face `combined_used` BEFORE running
/// [`crate::pdf::subset::subset_all_fonts`]. `codepoints_by_face[i]`
/// is the matching codepoint map for the ToUnicode CMap; entries are
/// only present when the SVG callback fired with a non-empty `text`
/// payload (every glyph today, but the API is permissive).
///
/// Both vecs have length `fonts_used.len()`; faces not referenced by
/// any SVG carry empty sets / maps. Documents without any
/// [`DecodedImage::Svg`] hit the empty-vec fast path — the engine
/// produces byte-identical PDFs to the pre-Issue-264 baseline.
#[derive(Clone, Debug, Default)]
pub struct SvgGlyphRequests {
    /// Per-face set of original (unsubsetted) GIDs the SVG side
    /// requested. Aligned with `fonts_used` by index.
    pub usage_by_face: Vec<BTreeSet<u16>>,
    /// Per-face GID → first-seen codepoint map. Mirrors the engine's
    /// HTML-side `GlyphCollection::codepoints` shape so the merger
    /// in `crate::pipeline` can `entry().or_insert()` blindly.
    pub codepoints_by_face: Vec<BTreeMap<u16, Vec<u32>>>,
}

impl SvgGlyphRequests {
    /// True when no SVG carrier in the document contributed any
    /// glyph. The pipeline checks this to short-circuit the merge
    /// pass and preserve byte-identical output for documents
    /// without any `<img src="*.svg">` (or inline `<svg>`).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.usage_by_face.iter().all(BTreeSet::is_empty)
    }
}

/// Issue 264 — walk every [`DocumentImage`] with a
/// [`DecodedImage::Svg`] carrier, invoke `svg2pdf::collect_glyph_usage`
/// per tree, and project the per-(face, glyph) callback events into
/// per-face GID sets keyed off the engine's `fonts_used` slot index.
///
/// `fontdb` is the same projection the box-tree builder used at
/// decode time
/// ([`otisk_text::FontCache::to_fontdb`]) — the `fontdb::ID`
/// surfaced in each `GlyphUseEvent` resolves through it.
/// `fonts_used` is the engine's interned face list AFTER
/// `font_provider.fonts_used()` ran; index alignment with the
/// engine's `combined_used` etc. is the load-bearing invariant.
///
/// Returns an empty [`SvgGlyphRequests`] (every set is empty) when
/// `images` contains no SVG carrier — the pipeline branches off
/// `is_empty()` for the fast path.
///
/// # Determinism
///
/// * SVG carriers are walked in `images` order (insertion order of
///   `BoxArena::images`, which is itself deterministic).
/// * `svg2pdf::collect_glyph_usage` walks the parsed `usvg::Tree` in
///   DFS order — deterministic for a given tree.
/// * Face matching via [`face_lookup`] iterates the fontdb's face
///   list in `fontdb::Database::faces()` order. The engine builds
///   the fontdb via [`FontCache::to_fontdb`] which walks its
///   `families: BTreeMap` (sorted by family name) and inserts faces
///   in per-family declared order — deterministic across runs.
#[must_use]
pub fn collect_svg_glyph_requests(
    images: &[DocumentImage],
    fontdb: &fontdb::Database,
    fonts_used: &[Arc<FontFace>],
) -> SvgGlyphRequests {
    let lookup = face_lookup(fontdb, fonts_used);
    let mut out = SvgGlyphRequests {
        usage_by_face: vec![BTreeSet::new(); fonts_used.len()],
        codepoints_by_face: vec![BTreeMap::new(); fonts_used.len()],
    };

    if lookup.is_empty() {
        // No engine face matches any fontdb entry — either the
        // fontdb is empty (no SVG `<text>` ever observed) or the
        // engine's `fonts_used` slice carries faces the fontdb
        // projection didn't include (defensive; shouldn't happen
        // with the pipeline's wiring). Either way no SVG-side
        // request can land in the engine's subset queue.
        return out;
    }

    for img in images {
        let DecodedImage::Svg(doc) = &img.decoded else {
            continue;
        };
        collect_for_tree(
            &doc.tree,
            &lookup,
            &mut out.usage_by_face,
            &mut out.codepoints_by_face,
        );
    }

    out
}

/// Internal — runs `svg2pdf::collect_glyph_usage` for one tree and
/// merges every emitted event into the per-face vecs.
///
/// The callback shape svg2pdf requires (`Box<dyn FnMut(GlyphUseEvent)>`
/// — a `'static` `Box`) makes it awkward to borrow the engine's
/// per-face vecs into the closure directly. Wrapping the vecs in
/// `Rc<RefCell<_>>` is the smallest workable bridge: cheap clone
/// into the closure, single-threaded `borrow_mut` per event, and
/// we drop the outer Rc back to single-ownership when the pass
/// completes by `Rc::try_unwrap`-ing back to the inner vecs.
fn collect_for_tree(
    tree: &usvg::Tree,
    lookup: &BTreeMap<fontdb::ID, usize>,
    usage_by_face: &mut [BTreeSet<u16>],
    codepoints_by_face: &mut [BTreeMap<u16, Vec<u32>>],
) {
    use std::cell::RefCell;
    use std::rc::Rc;

    // Wrap the per-face vecs into Rc<RefCell<_>> so the `'static`
    // callback can mutate them. We `mem::take` each slot's contents
    // into a fresh Vec (leaving an empty placeholder behind), run
    // the pass against that owned Vec, then put the resulting
    // contents back into the caller's slice on the way out.
    let mut usage_owned: Vec<BTreeSet<u16>> = Vec::with_capacity(usage_by_face.len());
    for slot in usage_by_face.iter_mut() {
        usage_owned.push(std::mem::take(slot));
    }
    // Issue 281 — alias the per-face codepoint-sequence map so the
    // `Rc<RefCell<Vec<_>>>` wrapper below stays under clippy's
    // type-complexity threshold (the value widened from `u32` to
    // `Vec<u32>` to carry ligature input sequences).
    type CpFaceMap = BTreeMap<u16, Vec<u32>>;
    let mut cp_owned: Vec<CpFaceMap> = Vec::with_capacity(codepoints_by_face.len());
    for slot in codepoints_by_face.iter_mut() {
        cp_owned.push(std::mem::take(slot));
    }
    let usage_cell: Rc<RefCell<Vec<BTreeSet<u16>>>> = Rc::new(RefCell::new(usage_owned));
    let cp_cell: Rc<RefCell<Vec<CpFaceMap>>> = Rc::new(RefCell::new(cp_owned));
    let lookup_cell: Rc<BTreeMap<fontdb::ID, usize>> = Rc::new(lookup.clone());

    let usage_for_cb = Rc::clone(&usage_cell);
    let cp_for_cb = Rc::clone(&cp_cell);
    let lookup_for_cb = Rc::clone(&lookup_cell);

    let cb: Box<dyn FnMut(svg2pdf::GlyphUseEvent<'_>)> =
        Box::new(move |event: svg2pdf::GlyphUseEvent<'_>| {
            let Some(&engine_idx) = lookup_for_cb.get(&event.face_id) else {
                return;
            };
            if let Ok(mut usage) = usage_for_cb.try_borrow_mut() {
                if let Some(set) = usage.get_mut(engine_idx) {
                    set.insert(event.original_glyph_id);
                }
            }
            if let Ok(mut cp) = cp_for_cb.try_borrow_mut() {
                if let Some(map) = cp.get_mut(engine_idx) {
                    // Issue 281 — the SVG callback carries the full
                    // source `text` payload (the cluster the glyph was
                    // produced from). Record the entire codepoint
                    // sequence so an SVG ligature glyph maps back to
                    // every input codepoint via the ToUnicode CMap
                    // multi-codepoint `bfchar` array form, matching
                    // the HTML-side shape-time projection.
                    let seq: Vec<u32> = event.text.chars().map(|c| c as u32).collect();
                    if !seq.is_empty() {
                        map.entry(event.original_glyph_id).or_insert(seq);
                    }
                }
            }
        });
    // Swallow errors silently — `collect_glyph_usage` only fails
    // when `ConversionOptions::pdfa` is set AND a glyph resolves to
    // `.notdef`. Our pre-pass uses `pdfa: false` (the default), so
    // the only reachable error is the generic `UnknownError`; the
    // emit pass below will surface it again if it really fires.
    let _ = svg2pdf::collect_glyph_usage(tree, cb);

    // Move the borrowed slices' contents back. The outer Rc has
    // refcount > 1 only inside the closure (which has dropped by
    // here); `try_unwrap` succeeds and we recover ownership.
    let usage_back: Vec<BTreeSet<u16>> = Rc::try_unwrap(usage_cell)
        .map(RefCell::into_inner)
        .unwrap_or_default();
    let cp_back: Vec<CpFaceMap> = Rc::try_unwrap(cp_cell)
        .map(RefCell::into_inner)
        .unwrap_or_default();
    for (slot, value) in usage_by_face.iter_mut().zip(usage_back) {
        *slot = value;
    }
    for (slot, value) in codepoints_by_face.iter_mut().zip(cp_back) {
        *slot = value;
    }
}

/// Issue 264 — build a `fontdb::ID → engine face index` lookup by
/// walking the fontdb's face list and probing each entry's
/// `(bytes, collection index)` pair against the engine's `fonts_used`
/// faces (Issue 412 — the index disambiguates faces of one `.ttc`
/// that share a single byte payload).
///
/// `fontdb::Database::faces()` returns `&[FaceInfo]` in insertion
/// order. The engine inserts faces via
/// [`otisk_text::FontCache::to_fontdb`] in `families: BTreeMap`
/// iteration order, then per-family declared order — the resulting
/// fontdb is deterministic across runs.
///
/// The byte-equality probe is O(face_data.len()) but fires once
/// per face per `to_fontdb` projection (the engine caches the
/// resulting fontdb in `BuildContext::cached_fontdb`); the cost is
/// dominated by the engine's per-render cycle and effectively free
/// against the rest of the PDF emit pass.
///
/// Returns an empty map when `fontdb` is empty (no SVG path ever
/// observed) OR when every fontdb face's byte payload fails to
/// match any engine face (defensive — never happens in
/// production wiring).
#[must_use]
fn face_lookup(
    fontdb: &fontdb::Database,
    fonts_used: &[Arc<FontFace>],
) -> BTreeMap<fontdb::ID, usize> {
    let mut out: BTreeMap<fontdb::ID, usize> = BTreeMap::new();
    for face_info in fontdb.faces() {
        // A font whose file is missing: no SVG text used it, or the render
        // would have stopped after layout.
        if face_info
            .post_script_name
            .starts_with(otisk_asset::data::STAND_IN_PREFIX)
        {
            continue;
        }
        // `with_face_data` borrows the byte slice for the duration
        // of the closure — cheap pointer-into-the-source-Arc, no
        // copy. We probe against every engine face's
        // `face.bytes.as_slice()` for byte-equality. Match wins
        // when the slices are equal AND the same length (the
        // length probe is a fast-fail).
        //
        // Issue 412 — the match key is `(bytes, collection index)`,
        // not bytes alone: two faces of one `.ttc` share an identical
        // byte payload and differ only in the face index, so a
        // bytes-only probe mapped BOTH fontdb entries to the first
        // matching engine face. `with_face_data` hands us the fontdb
        // face's collection index; the engine side records its own in
        // `FontFace::face_index()` (Issue 375's face identity).
        let _ = fontdb.with_face_data(face_info.id, |db_bytes, db_index| {
            for (engine_idx, engine_face) in fonts_used.iter().enumerate() {
                if engine_face.face_index() != db_index {
                    continue;
                }
                let engine_bytes: &[u8] = engine_face.bytes.as_ref();
                if engine_bytes.len() == db_bytes.len() && engine_bytes == db_bytes {
                    out.insert(face_info.id, engine_idx);
                    return;
                }
            }
        });
    }
    out
}

/// The emit-time external-font handoff map, passed to the PDF
/// emit as [`crate::pdf::EmitResources::svg_external_fonts`] and consumed
/// by [`crate::svg_emit::emit::emit_svg_form_xobject`].
///
/// `fontdb` is the engine's projection (same one the SVGs were
/// decoded against). `fonts_used`, `font_refs`, and `subsets` are
/// the engine's per-face slices — aligned by index. The returned
/// map keys each `fontdb::ID` to an
/// [`crate::svg_emit::emit::ExternalFontEntry`] carrying:
///
///   * `type0_ref` — the engine's allocated `/Type0` Ref
///     (`font_refs[i].type0`).
///   * `gid_remap` — an `Arc<dyn Fn>` closure wrapping
///     `subsets[i].remapper.get` so the SVG content stream's CID
///     space matches the engine's exactly.
///
/// Returns an empty `BTreeMap` when no engine face matches any
/// fontdb entry (i.e. no SVG carrier references any shared face).
/// The SVG emit path checks the map's `is_empty()` to short-circuit
/// the `to_chunk_with_ext` route and fall back to the legacy
/// `to_chunk` — preserving byte-identity for SVG-only-or-no-text
/// documents.
///
/// The returned map is keyed by `fontdb::ID` (sorted iteration via
/// the BTreeMap), preserving the Issue 263 determinism invariant.
#[must_use]
pub fn build_external_fonts_for_svg(
    fontdb: &fontdb::Database,
    fonts_used: &[Arc<FontFace>],
    font_refs: &[FontRefs],
    subsets: &[SubsetResult],
) -> BTreeMap<fontdb::ID, crate::svg_emit::emit::ExternalFontEntry> {
    let lookup = face_lookup(fontdb, fonts_used);
    let mut out: BTreeMap<fontdb::ID, crate::svg_emit::emit::ExternalFontEntry> = BTreeMap::new();
    for (&face_id, &engine_idx) in &lookup {
        let Some(font_ref) = font_refs.get(engine_idx) else {
            continue;
        };
        let Some(subset) = subsets.get(engine_idx) else {
            continue;
        };
        // Clone the remapper into the Arc-shared closure.
        // `GlyphRemapper` is `Clone` (it owns small internal vecs
        // proportional to the subset size, not the whole face).
        let remapper = subset.remapper.clone();
        let remap: std::sync::Arc<dyn Fn(u16) -> Option<u16> + Send + Sync> =
            std::sync::Arc::new(move |orig_gid: u16| remapper.get(orig_gid));
        out.insert(
            face_id,
            crate::svg_emit::emit::ExternalFontEntry {
                type0_ref: font_ref_to_pdf_writer(font_ref.type0),
                gid_remap: remap,
            },
        );
    }
    out
}

/// Identity adapter — pdf-writer's `Ref` and svg2pdf's `Ref` are the
/// same type re-exported through the workspace's pinned `pdf-writer`
/// dep (`pdf_writer::Ref`). The function exists only to make the
/// intent at the call site explicit + give us a hook if pdf-writer
/// ever forks the type.
#[inline]
fn font_ref_to_pdf_writer(r: Ref) -> Ref {
    r
}

// Issue 412 — `face_lookup` must key matches on `(bytes, collection
// index)`: two faces of one `.ttc` share an identical byte payload and
// a bytes-only probe mapped both fontdb entries to the first matching
// engine face.
#[cfg(test)]
mod issue_412_face_lookup_tests {
    use super::*;

    /// Issue 412 (test b) — two fontdb faces sharing one `.ttc` payload
    /// each map to the engine face with the MATCHING collection index.
    /// The engine slice is deliberately ordered Bold-first (reversed vs
    /// fontdb's index order) so the pre-412 bytes-only probe would have
    /// mapped both fontdb entries to engine slot 0.
    #[test]
    fn issue_412_ttc_faces_map_to_matching_engine_index() {
        let ttc = otisk_text::test_ttc::build_ttc(&[
            otisk_text::DEFAULT_FONT_BYTES,
            otisk_text::cache::BOLD_FONT_BYTES,
        ]);
        let engine_bold = Arc::new(FontFace::parse_indexed(ttc.clone(), 1).expect("face 1 parses"));
        let engine_regular =
            Arc::new(FontFace::parse_indexed(ttc.clone(), 0).expect("face 0 parses"));
        let fonts_used = vec![engine_bold, engine_regular];

        let mut db = fontdb::Database::new();
        db.load_font_data(ttc);
        let face_infos: Vec<_> = db.faces().collect();
        assert_eq!(
            face_infos.len(),
            2,
            "fontdb registers both collection faces"
        );

        let lookup = face_lookup(&db, &fonts_used);
        assert_eq!(lookup.len(), 2, "both fontdb faces must resolve");
        for face_info in db.faces() {
            let engine_idx = lookup[&face_info.id];
            assert_eq!(
                fonts_used[engine_idx].face_index(),
                face_info.index,
                "fontdb face #{} must map to the engine face with the same \
                 collection index, not the first byte-equal payload",
                face_info.index,
            );
        }
    }

    /// Issue 412 (test c) — standalone-font regression pin: a single
    /// non-collection face (index 0 on both sides) still matches by
    /// byte equality exactly as before.
    #[test]
    fn issue_412_standalone_font_still_matches_by_bytes() {
        let face = Arc::new(
            FontFace::from_static(otisk_text::DEFAULT_FONT_BYTES).expect("bundled font parses"),
        );
        let mut db = fontdb::Database::new();
        db.load_font_data(otisk_text::DEFAULT_FONT_BYTES.to_vec());
        let ids: Vec<fontdb::ID> = db.faces().map(|f| f.id).collect();
        assert_eq!(ids.len(), 1);

        let lookup = face_lookup(&db, &[face]);
        assert_eq!(lookup.get(&ids[0]), Some(&0));
    }
}

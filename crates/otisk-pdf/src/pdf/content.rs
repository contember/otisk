//! Issue 21: [`otisk_page::Page`] → PDF content-stream bytes.
//!
//! Bridges Issue 19's fragment tree to Issue 20's [`mod@super::emit`] driver.
//! Walks [`Page::fragments`] in document order and emits the matching PDF
//! 1.7 content-stream operators:
//!
//! * [`Fragment::Rect`] with a fill → `q r g b rg x y w h re f Q`.
//! * [`Fragment::Border`] → up to four `q ... Q` blocks, one per visible
//!   edge (zero-width edges are skipped). Each edge is a single stroked
//!   line segment (`m`, `l`, `S`) along the engine-space edge of the
//!   border-box.
//! * Consecutive [`Fragment::Glyph`]s sharing the same
//!   `(font_handle, color, font_size_pt)` triple are coalesced into a
//!   single `BT ... Tm <hex GIDs> Tj ET` block.
//!
//! ## Coordinate flip (engine y-down → PDF y-up)
//!
//! The engine pins everything to a top-left origin (`+y` down). PDF uses
//! a bottom-left origin (`+y` up). The flip happens exactly here, once,
//! and is the only place in the engine that crosses that boundary:
//!
//! ```text
//!     pdf_y_for_top_left_at(engine_y, height) = page.height - engine_y - height
//!     pdf_baseline_y       (engine_y, ascent) = page.height - (engine_y + ascent_pt)
//! ```
//!
//! For [`Fragment::Rect`] / [`Fragment::Border`] the engine origin is the
//! top-left corner, so we subtract the box's height. For
//! [`Fragment::Glyph`] the engine `y` is the line-top (mirrors Issue 19's
//! `LineFragment::y_top` rebased onto the page); the PDF baseline lives
//! `ascent_pt` below that in engine space, so the flip lifts it back
//! above the bottom edge. See `glyph_baseline_pdf_y` below.
//!
//! ## Run coalescing
//!
//! Glyph runs are detected by walking the fragment vector with a single
//! index. When the cursor lands on a `Fragment::Glyph`, we scan forward
//! while the next glyph carries the **same** `(font_handle, color,
//! font_size_pt)`. Coalescing stops on any non-glyph fragment or any
//! change in those three fields. This is the trivial bound the issue
//! brief allows; Phase 6 may revisit (e.g. `TJ` with kerning adjustments
//! within a run).
//!
//! ## Determinism
//!
//! [`pdf_writer::Content`] formats floats via `ryu` and integers via
//! `itoa`, both of which produce a single canonical byte sequence per
//! input. The fragment iteration order is the deterministic
//! document-order vector built by [`otisk_page::layout_page`]. The
//! resource-name lookup is a `Vec` index by [`FontHandle::0`] (the
//! Phase 1 provider convention); no `HashMap` is in the hot path. Two
//! calls with bit-identical inputs produce bit-identical bytes.
//!
//! ## What this is *not*
//!
//! * No `ToUnicode` CMap — Issue 20's [`mod@super::emit`] writes it (one
//!   per embedded font). This module emits glyph IDs only.
//! * No subsetting — Issue 20 owns that pass too.
//! * No transparency, patterns, gradients, clip paths (Phases 2–4).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pdf_writer::{Content, Name, Str, TextStr};
use subsetter::GlyphRemapper;

use crate::pdf::emit::OutputIntent;
use otisk_layout::inline::FontHandle;
use otisk_page::fragment::{
    BackgroundImageFragment, BackgroundTile, BlendGroupId, BorderEdge, BorderEdges, Fragment,
    ImageFragment, PlacedGlyph, RectFragment, ShadowFragment,
};
use otisk_page::Page;
use otisk_style::computed::style::{BorderRadii, BorderStyle, CornerRadius};
use otisk_style::css::property::BlendMode;
use otisk_style::css::property::OverprintModeValue;
use otisk_style::css::property::WritingModeValue;
use otisk_style::css::value::{CmykMode, Color, Rgb};
use otisk_text::FontFace;

/// Issue 77 — pooled PDF ExtGState (graphics-state) parameter set the
/// content-stream emitter references via the `gs` operator. Carries the
/// three overprint-related entries that PDF 1.7 §8.6.7 specifies:
///
/// * `/OPM 0 | 1` — overprint mode (the PDF default is `0`; PDF/X-4
///   recommends `1`, the Adobe-compliant nonzero variant).
/// * `/op true | false` — fill overprint flag. `None` (the absent
///   entry) means "no override of the inherited state"; the emit pass
///   simply doesn't write the key in the ExtGState dict.
/// * `/OP true | false` — stroke overprint flag. Same `Option`
///   semantics as `/op`.
///
/// `OverprintGState` is the **key** the per-page resource pool keys
/// on: two fragments that need the same `(opm, op, OP)` tuple share
/// the same `/GS_<n>` resource name. Sort order is the order in which
/// unique tuples are first encountered while walking the page's
/// fragments — deterministic by construction (the WASM-parity SHA-256
/// gate keys off this).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct OverprintGState {
    /// PDF `/OPM` entry — `Zero` (legacy override-all-colorants) or
    /// `One` (Adobe-compliant nonzero overprint; PDF/X-4 recommended).
    pub opm: OverprintModeValue,
    /// PDF `/op` entry — fill overprint. `None` skips writing the key
    /// (no override of the inherited state).
    pub op_fill: Option<bool>,
    /// PDF `/OP` entry — stroke overprint. Same `None` semantics as
    /// [`Self::op_fill`].
    pub op_stroke: Option<bool>,
    /// Issue 199 — PDF `/ca` (fill alpha) + `/CA` (stroke alpha)
    /// entries. The CSS `opacity` value is quantized to a u8 in
    /// 0..=255 so the struct stays `Hash + Eq + Copy`; the emitter
    /// writes `/ca` and `/CA` as `value / 255.0`. `None` keeps the
    /// dict free of alpha keys (the PDF default of fully opaque).
    pub alpha_u8: Option<u8>,
    /// Issue 234 (M3) — PDF `/SMask << /Type /Mask /S /Luminosity /G
    /// <form> /BC [0] >>`, named by the **index** of the mask in the
    /// page's `soft_masks` table rather than by the mask itself: this
    /// struct is the pool's hash key and has to stay `Copy + Hash + Eq`.
    /// `None` writes no `/SMask` key, i.e. leaves the inherited (absent)
    /// soft mask alone.
    pub smask: Option<usize>,
    /// Issue 234 (M3) — PDF `/BM <Name>`, set only on the combined
    /// dictionary a *masked* group's `Do` references.
    ///
    /// A plain `mix-blend-mode` group keeps using the Issue 80
    /// `/BM_<mode>` ExtGState (byte-identical output for every
    /// pre-mask document); when the same group also carries a soft mask
    /// the two entries must live in **one** dict, because the invocation
    /// is a single `gs` before a single `Do`. `None` writes no `/BM`.
    pub blend: Option<BlendMode>,
}

impl OverprintGState {
    /// `true` iff this graphics-state would carry **at least one**
    /// non-default entry — i.e. either `/op` / `/OP` is `Some(...)` or
    /// `/OPM` is `One` (the non-default mode). The all-`None` /
    /// `Zero` form is the implicit PDF default and the emitter skips
    /// writing it (saves a few bytes per page and keeps the WASM-
    /// parity baseline byte-identical for fixtures that don't use
    /// overprint).
    #[must_use]
    pub fn is_non_default(self) -> bool {
        self.op_fill.is_some()
            || self.op_stroke.is_some()
            || matches!(self.opm, OverprintModeValue::One)
            || self.alpha_u8.is_some()
            || self.smask.is_some()
            || self.blend.is_some()
    }
}

/// Issue 129 — one writing-mode subtree on a page (closes 111.B).
///
/// Represents an element whose computed `writing-mode` differs from
/// its parent's effective writing-mode, together with the engine-space
/// bbox of the subtree's laid-out content. The PDF content-stream
/// builder uses this to (a) partition the page's fragments into
/// "in-subtree" vs. "main" buckets and (b) wrap the subtree bucket's
/// content stream in a local `q <CTM> cm ... Q` rotation envelope.
///
/// Coordinates are **engine y-down, page-relative, in points** — the
/// same frame [`otisk_page::Page::fragments`] live in. `(x, y)` is
/// the top-left of the bbox; `(w, h)` is its width and height.
///
/// ## Issue 152 — separate partition vs. rotation bboxes
///
/// After the layout-side axis swap shipped in Issue 152, the bbox
/// the parent flow reserved for the subtree (= the ROTATED extent,
/// `(w, h)`) and the bbox the subtree's fragments actually occupy in
/// the engine frame (= the UN-rotated horizontal-tb extent,
/// `(unrot_w, unrot_h)`) diverge. The two have to be tracked
/// separately because:
///
///   * The CTM math in
///     [`wrap_subtree_content_stream_with_writing_mode`] uses `w`
///     directly to translate the rotated content into the parent-
///     reserved slot. Setting `w` to the rotated width (= local
///     height) places the painted bbox flush against the parent-
///     reserved slot's left edge — exactly what the parent flow
///     reservation implied.
///   * The fragment partition in [`partition_fragments_by_subtree`]
///     uses `(unrot_w, unrot_h)` (falling back to `(w, h)` when
///     `unrot_w == 0.0 || unrot_h == 0.0` — the pre-Issue-152 path)
///     because the subtree's cell fragments are emitted at engine
///     positions in the local horizontal-tb frame (the table layout
///     does NOT relocate cells into the rotated frame; the CTM does
///     the rotation). Without the un-rotated extent the partition
///     would miss cells beyond the rotated bbox's narrower side.
///
/// The new fixture `writing_mode_nested_vertical_table` is the only
/// path through the engine that produces a non-empty subtree list;
/// every WASM-parity fixture leaves the parameter slice empty so the
/// byte-identical baseline is preserved.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WritingModeSubtree {
    /// Page-relative top-left X (engine y-down, points).
    pub x: f32,
    /// Page-relative top-left Y (engine y-down, points).
    pub y: f32,
    /// Rotated bbox width — the parent flow reserves this width in
    /// its inline-progression axis. Used directly by the per-subtree
    /// CTM math (see
    /// [`wrap_subtree_content_stream_with_writing_mode`]) to land the
    /// rotated painted content flush against `(x, x + w)`.
    pub w: f32,
    /// Rotated bbox height — the parent flow reserves this height in
    /// its block-progression axis.
    pub h: f32,
    /// CSS `writing-mode` declared on the subtree root. Always
    /// vertical — `HorizontalTb` subtrees would be redundant (they
    /// already match the engine's native layout frame).
    pub mode: WritingModeValue,
    /// Issue 152 — un-rotated horizontal-tb extent the subtree's
    /// fragments occupy in the engine frame. Used by the partition
    /// test in [`partition_fragments_by_subtree`] so all subtree
    /// fragments (whose engine positions live in the un-rotated
    /// frame) are claimed by the subtree bucket. Defaults to `0.0`
    /// to signal "fall back to `(w, h)` for the partition test" —
    /// the Issue 129 layout-side path (no axis swap) sets only `w` /
    /// `h` and leaves these zero.
    pub unrot_w: f32,
    /// Issue 152 — un-rotated horizontal-tb extent. See
    /// [`Self::unrot_w`].
    pub unrot_h: f32,
}

/// Cubic-Bézier approximation of a quarter-circle (CSS Backgrounds 3
/// §5.5 rounded corners). The control points sit at distance `k * r`
/// from each endpoint along the tangent; `k = 4/3 * (sqrt(2) - 1) ≈
/// 0.5522847498`. The constant is materialised as a literal here so the
/// resulting Bézier coefficients are bit-identical across runs and
/// targets — see the `determinism` section of the module docstring.
/// `f32` rounds the canonical 10-digit form to `0.552_284_8`; the spec
/// brief's `0.5522847498` is in `f64` space, the `f32` projection is
/// the same numerically across every supported target.
///
/// GH issue #30 — the value now lives in
/// [`otisk_layout::path::BEZIER_CIRCLE_K`], below every paint backend,
/// so the raster preview rounds a corner exactly as this emitter does.
/// Re-exported here because it is a locked public symbol.
pub const BEZIER_CIRCLE_K: f32 = otisk_layout::path::BEZIER_CIRCLE_K;

/// Per-font glyph metadata harvested from a page in a single walk.
///
/// `used[i]` is the set of original GIDs the page references against
/// `fonts_used[i]`, always including GID 0 (`.notdef`).
/// `codepoints[i]` maps each of those original GIDs to the source
/// codepoint **sequence** that produced it — populated at shape time
/// ([`otisk_layout::inline::GlyphFragment::codepoint`] +
/// [`otisk_layout::inline::GlyphFragment::additional_codepoints`])
/// and threaded through here so the PDF emitter can build a real
/// ToUnicode CMap instead of the U+FFFD-placeholder one Phase 1
/// originally shipped.
///
/// The mapping value is a `Vec<u32>` so an OpenType ligature glyph
/// (one output GID rendering multiple source codepoints — e.g. `fl`
/// → one glyph) can record its full input sequence and the PDF emit
/// pass writes the multi-codepoint `bfchar` array form per PDF
/// 32000-1 §9.10.3 (`<XXXX> <0066006C>`). Single-codepoint glyphs
/// (the overwhelming majority of Latin-1 content) carry a `Vec` of
/// length 1; the emit pass emits the single form `<XXXX> <0066>`.
///
/// Issue 281: pre-Issue-281 the value type was `u32` and ligature
/// glyphs lost every codepoint beyond the first at extraction time
/// (`A5 flyer` → `A5 fyer` via `pdftotext`).
///
/// Multiple glyphs sharing an original GID record the sequence of
/// whichever they encountered first.
#[derive(Debug, Default)]
pub struct GlyphCollection {
    /// Sorted set of original GIDs per font.
    pub used: Vec<BTreeSet<u16>>,
    /// (original GID → source codepoint sequence) per font.
    pub codepoints: Vec<BTreeMap<u16, Vec<u32>>>,
}

/// Walk `page`'s fragments and collect, per font, the set of original
/// glyph IDs the content stream will reference **and** the source
/// codepoints they came from.
///
/// `result.used[i]` is the set of GIDs the page references against
/// `fonts_used[i]`. Every set always contains GID 0 (the TrueType
/// `.notdef` sentinel) — keeps PDF readers happy when a content-stream
/// byte happens to map outside the subset, and the subsetter expects
/// to see it.
///
/// `result.codepoints[i]` maps each of those GIDs to the first source
/// codepoint that produced it (recorded by `shape_segment`); the PDF
/// emitter uses this to build a real ToUnicode CMap so `pdftotext` /
/// copy-paste recovers the actual text. Glyphs whose `codepoint` field
/// is `None` (multi-glyph cluster tails, future hyphenation
/// substitutions) are skipped, leaving those GIDs unmapped in the
/// CMap — the emitter falls back to `U+FFFD` for those, same as before.
///
/// The pipeline runs this **before** subsetting so the subsetter knows
/// what to keep; the [`subsetter::GlyphRemapper`]s it produces are then
/// fed to [`build_content_stream`], which applies them so the emitted
/// PDF references the post-subset GIDs instead of the originals.
///
/// Sets are [`BTreeSet`] / [`BTreeMap`] so iteration is sorted, which
/// makes the resulting subset's remap and the cmap byte-identical
/// across runs.
#[must_use]
pub fn collect_used_glyphs(page: &Page, fonts_used: &[Arc<FontFace>]) -> GlyphCollection {
    let mut used: Vec<BTreeSet<u16>> = (0..fonts_used.len())
        .map(|_| {
            let mut s = BTreeSet::new();
            s.insert(0u16);
            s
        })
        .collect();
    let mut codepoints: Vec<BTreeMap<u16, Vec<u32>>> =
        (0..fonts_used.len()).map(|_| BTreeMap::new()).collect();
    for f in &page.fragments {
        if let Fragment::Glyph(g) = f {
            let font_idx = font_index_of(g.glyph.font_handle, fonts_used);
            let gid = u16::try_from(g.glyph.glyph_id & 0xffff).unwrap_or(0);
            if let Some(set) = used.get_mut(font_idx) {
                set.insert(gid);
            }
            if let Some(cp) = g.glyph.codepoint {
                if let Some(map) = codepoints.get_mut(font_idx) {
                    // Issue 281 — build the full codepoint sequence:
                    // the cluster's first codepoint plus any
                    // additional codepoints recorded for an OpenType
                    // ligature cluster (one output glyph covering N
                    // source codepoints). `entry().or_insert` — first
                    // cluster's sequence wins; subsequent duplicates
                    // (e.g. another `fl` ligature elsewhere) hit the
                    // same key with the same value so the merge is
                    // deterministic.
                    let mut seq = Vec::with_capacity(1 + g.glyph.additional_codepoints.len());
                    seq.push(cp);
                    seq.extend(g.glyph.additional_codepoints.iter().copied());
                    map.entry(gid).or_insert(seq);
                }
            }
        }
    }
    GlyphCollection { used, codepoints }
}

/// Issue 75 — pure-black-bypass policy for the CMYK output intent path.
///
/// Controls how `color: black` / `rgb(0, 0, 0)` / `cmyk(0, 0, 0, 1)`
/// source colours land in the content stream when the caller selects a
/// CMYK [`OutputIntent`]. The default ([`Self::True`]) emits the
/// four-component `0 0 0 1 k` / `0 0 0 1 K` operators directly,
/// bypassing the ICC transform; the [`Self::Rich`] variant keeps the
/// ICC transform on non-text fragments so designers who prefer the
/// chromatically-accurate "rich black" CMYK can opt out.
///
/// Text fragments always take the bypass regardless of policy — small
/// black text on a coloured background is the canonical case where
/// rich black causes the four-plate-misregistration ghosting the spec
/// calls out (`SPECIFICATION.md` §7 Fáze 4).
///
/// The CSS surface for this policy is `-gs-print-color-black-policy:
/// true | rich` (otisk namespaced extension); the pipeline reads
/// the root element's resolved value and threads it through
/// [`ContentStreamOptions::black_policy`].
///
/// Outside CMYK output intents the policy is inert (the sRGB DeviceRGB
/// path emits `r g b rg` for every colour regardless of policy).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BlackPolicy {
    /// Bypass the ICC transform for pure-black source colours and emit
    /// `0 0 0 1 k` / `0 0 0 1 K` directly. The Phase 4 initial value.
    #[default]
    True,
    /// Apply the ICC transform to every colour, including pure black,
    /// producing the chromatically-accurate "rich black" CMYK. Text
    /// fragments still take the bypass — see type-level docs.
    Rich,
}

/// Settings for [`build_content_stream`].
///
/// `Default` is the sRGB, `horizontal-tb` configuration with no ICC
/// registry and no writing-mode subtrees, which is what a plain RGB
/// render uses.
#[derive(Clone, Copy, Debug, Default)]
pub struct ContentStreamOptions<'a> {
    /// Colour space the colour operators target. Under
    /// [`OutputIntent::Srgb`] every colour is emitted as `r g b rg` /
    /// `RG`. Under a CMYK intent colours go through the ICC transform
    /// (or the naive GCR inversion when `icc_registry` is `None`) and
    /// are emitted as `c m y k k` / `K`.
    pub output_intent: OutputIntent,
    /// Pure-black handling under a CMYK intent; inert under sRGB.
    /// Pure-black text always takes the `0 0 0 1 k` bypass. Pure-black
    /// rects, borders and shadows take it under [`BlackPolicy::True`]
    /// and the ICC transform under [`BlackPolicy::Rich`].
    pub black_policy: BlackPolicy,
    /// Document-wide `/OPM` value written into every overprint
    /// `/ExtGState` entry the stream references.
    pub overprint_mode: OverprintModeValue,
    /// The document's ICC profile registry. With it, typed
    /// `cmyk(...)` / `device-cmyk(...)` / `color(--name ...)` fills reach
    /// the stream without an sRGB round-trip; with `None` they fall back
    /// to the naive CMYK inversion.
    pub icc_registry: Option<&'a otisk_color::IccProfileRegistry>,
    /// Elements whose writing mode differs from their parent's. Each
    /// subtree's fragments are emitted after the rest of the page in a
    /// local `q <CTM> cm ... Q` rotation envelope.
    pub writing_mode_subtrees: &'a [WritingModeSubtree],
    /// Writing mode the emit pass wraps the page's main stream in.
    /// Upright glyphs (CJK punctuation under a vertical mode) are
    /// counter-rotated against it.
    pub page_writing_mode: WritingModeValue,
}

/// One page's content stream plus the page resources it references.
/// Returned by [`build_content_stream`].
#[derive(Clone, Debug, Default)]
pub struct PageContentStream {
    /// Uncompressed operator bytes for the page's `/Contents`.
    pub bytes: Vec<u8>,
    /// The page's `/ExtGState` pool: slot `n` is the entry the stream's
    /// `/GS_<n> gs` operators name. Pass it to the emitter as that
    /// page's entry in [`super::emit::EmitResources::overprint_pools`].
    pub overprint_pool: Vec<OverprintGState>,
    /// One transparency-group form XObject per
    /// [`otisk_page::Page::blend_groups`] entry (slot `i` is group id
    /// `i`). Empty when the page declares no `mix-blend-mode`, soft mask
    /// or `opacity`. Pass it as that page's entry in
    /// [`super::emit::EmitResources::blend_groups`].
    pub blend_groups: Vec<BlendGroupStream>,
}

/// Emit the operators for every fragment of `page` into one stream,
/// ignoring [`Page::blend_groups`]. Returns the bytes and the page's
/// `/GS_<n>` pool.
///
/// `parent_writing_mode` is the writing mode the stream will be wrapped
/// in: the page's for the main stream, the subtree's for a subtree
/// bucket. Under `horizontal-tb` no glyph takes the upright path.
fn build_flat_stream(
    page: &Page,
    fonts_used: &[Arc<FontFace>],
    remappers: &[&GlyphRemapper],
    options: &ContentStreamOptions<'_>,
    parent_writing_mode: WritingModeValue,
) -> (Vec<u8>, Vec<OverprintGState>) {
    let ContentStreamOptions {
        output_intent,
        black_policy: policy,
        overprint_mode,
        icc_registry,
        ..
    } = *options;
    let mut content = Content::new();
    let mut i = 0_usize;
    // Track the index of the next *blurred* shadow on this page — the
    // content stream's `Do /SX<idx>` resource name must align with the
    // `EncodedShadowImage::name` produced by `pdf::shadow::build_shadow_images`.
    // Sharp shadows (blur=0) do NOT consume an index — they emit a
    // filled rounded-rect path directly.
    let mut shadow_image_idx = 0_usize;
    // Issue 43 — track the next per-page tiling-pattern index. Each
    // repeating background-image fragment increments it; no-repeat
    // fragments do NOT (they emit a direct `Do` and don't consume a
    // pattern slot).
    let mut bg_pattern_idx = 0_usize;
    // Issue 439 — running index of `Fragment::Gradient` on this page,
    // matching the `/GRAD<n>` pattern resource name the emit pass
    // registers (the n-th gradient fragment ↔ `/GRAD<n>`).
    let mut gradient_idx = 0_usize;
    // Issue 77 — the per-page overprint ExtGState pool. The vec
    // doubles as the registry of `/GS_<n>` resource names emitted by
    // the content stream below: index `n` ↔ resource name `GS_<n>`.
    // Encounter order so the byte output is deterministic.
    let mut overprint_pool: Vec<OverprintGState> = Vec::new();
    // The open `opacity` envelopes' alphas, multiplied down, for
    // `emit_shadow`: a `/ca` replaces the envelope's, it does not
    // multiply it.
    let mut opacity_stack: Vec<f32> = Vec::new();
    // Issue 381 — collect the page's image destination rects (engine
    // y-down `(x, y, w, h)`) once up front. An atomic inline (inline
    // `<svg>` / `<img>`) is emitted as a `Fragment::Image` BEFORE the
    // line's glyphs, so the glyphs that precede and follow it arrive at
    // the decoration emitter as one contiguous same-baseline run. The
    // emitter consults this list to split the underline / overline /
    // line-through stroke at the atomic inline's edges (css-text-decor-3
    // §2: a decoration never paints across an atomic inline). A *block*
    // image sits on its own line, so its rect never overlaps an inline
    // run's baseline and triggers no spurious break; an ordinary
    // hanging-punctuation gap has no image in it and likewise never
    // breaks. The list is empty for every page without an image, so the
    // WASM-parity baseline path is untouched.
    let image_rects: Vec<(f32, f32, f32, f32)> = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Image(im) => Some((im.x, im.y, im.w, im.h)),
            _ => None,
        })
        .collect();
    while i < page.fragments.len() {
        match &page.fragments[i] {
            Fragment::Rect(r) => {
                emit_rect(
                    &mut content,
                    r,
                    page.size.height(),
                    output_intent,
                    policy,
                    overprint_mode,
                    &mut overprint_pool,
                    icc_registry,
                );
                i += 1;
            }
            Fragment::Border(b) => {
                let gs_idx = overprint_gs_for_stroke(
                    overprint_mode,
                    b.overprint_stroke,
                    &mut overprint_pool,
                );
                if let Some(idx) = gs_idx {
                    content.save_state();
                    let name = overprint_gs_name(idx);
                    content.set_parameters(Name(name.as_bytes()));
                }
                emit_border(
                    &mut content,
                    b.x,
                    b.y,
                    b.w,
                    b.h,
                    &b.edges,
                    b.radii,
                    page.size.height(),
                    output_intent,
                    policy,
                    icc_registry,
                    &mut overprint_pool,
                );
                if gs_idx.is_some() {
                    content.restore_state();
                }
                i += 1;
            }
            Fragment::Shadow(s) => {
                emit_shadow(
                    &mut content,
                    s,
                    page.size.height(),
                    &mut shadow_image_idx,
                    output_intent,
                    policy,
                    icc_registry,
                    &mut overprint_pool,
                    opacity_stack.last().copied().unwrap_or(1.0),
                );
                i += 1;
            }
            Fragment::Glyph(first) => {
                let run_end = scan_glyph_run(&page.fragments, i);
                emit_glyph_run(
                    &mut content,
                    &page.fragments[i..run_end],
                    first,
                    fonts_used,
                    remappers,
                    page.size.height(),
                    output_intent,
                    overprint_mode,
                    &mut overprint_pool,
                    icc_registry,
                    parent_writing_mode,
                    &image_rects,
                );
                i = run_end;
            }
            Fragment::Image(im) => {
                emit_image(&mut content, im, page.size.height());
                i += 1;
            }
            Fragment::BackgroundImage(bi) => {
                emit_background_image(&mut content, bi, page.size.height(), &mut bg_pattern_idx);
                i += 1;
            }
            // Issue 439 — linear-gradient background. Install the
            // `/GRAD<n>` axial shading pattern as the fill and fill the
            // box clip rect with it (the rect is the clip).
            Fragment::Gradient(g) => {
                emit_gradient(
                    &mut content,
                    g,
                    page.size.height(),
                    &mut gradient_idx,
                    &mut overprint_pool,
                );
                i += 1;
            }
            // Issue 53 — link fragments paint nothing in the content
            // stream; the PDF emit pass folds them into the page's
            // `/Annots` array. Skip silently.
            Fragment::Link(_) => {
                i += 1;
            }
            // Issue 192 — CSS Transforms 1 envelope markers. Emit a
            // `q a b c d e f cm` on Begin and a `Q` on End. Nested
            // transforms compose naturally via the PDF graphics state
            // stack.
            Fragment::TransformBegin { matrix } => {
                content.save_state();
                content.transform(*matrix);
                i += 1;
            }
            Fragment::TransformEnd => {
                content.restore_state();
                i += 1;
            }
            // Issue 196 — `overflow: hidden` clip envelope. The
            // engine y-down rect (x, y, w, h) becomes the PDF y-up
            // rect (x, page_height - y - h, w, h). Emit `q <rect>
            // re W n` on Begin and `Q` on End.
            Fragment::ClipBegin { x, y, w, h } => {
                content.save_state();
                let pdf_y = page.size.height() - y - h;
                content.rect(*x, pdf_y, *w, *h);
                content.clip_nonzero();
                content.end_path();
                i += 1;
            }
            Fragment::ClipEnd => {
                content.restore_state();
                i += 1;
            }
            // Issue 229 — CSS Masking 1 `clip-path` shape envelopes.
            // The inset variant traces an optionally-rounded rect and
            // clips nonzero. The polygon variant traces a closed
            // polyline and clips per the declared fill rule.
            Fragment::ClipBeginInset { x, y, w, h, radii } => {
                content.save_state();
                let pdf_y = page.size.height() - y - h;
                trace_clip_inset_path(&mut content, *x, pdf_y, *w, *h, *radii);
                content.clip_nonzero();
                content.end_path();
                i += 1;
            }
            Fragment::ClipBeginPolygon { points, fill_rule } => {
                content.save_state();
                emit_clip_polygon(&mut content, points, page.size.height());
                match fill_rule {
                    otisk_style::css::property::FillRule::Nonzero => {
                        content.clip_nonzero();
                    }
                    otisk_style::css::property::FillRule::EvenOdd => {
                        content.clip_even_odd();
                    }
                }
                content.end_path();
                i += 1;
            }
            Fragment::ClipPathEnd => {
                content.restore_state();
                i += 1;
            }
            // Issue 199 — opacity envelope. Register the alpha in the
            // overprint_pool (extended with /ca + /CA fields), then
            // emit `q /GS_<idx> gs` on Begin and `Q` on End.
            Fragment::OpacityBegin { alpha } => {
                content.save_state();
                if let Some(idx) = opacity_gs_for_alpha(*alpha, &mut overprint_pool) {
                    content.set_parameters(pdf_writer::Name(format!("GS_{idx}").as_bytes()));
                }
                let outer = opacity_stack.last().copied().unwrap_or(1.0);
                opacity_stack.push(outer * alpha);
                i += 1;
            }
            Fragment::OpacityEnd => {
                content.restore_state();
                opacity_stack.pop();
                i += 1;
            }
        }
    }
    (content.finish().to_vec(), overprint_pool)
}

/// Issue 80 — one transparency-group form XObject's content stream
/// plus the metadata the PDF emit pass needs to write the form
/// XObject indirect object.
///
/// Returned by [`build_content_stream`] in lock-step
/// with [`otisk_page::Page::blend_groups`] — slot `i` describes the
/// form XObject for `page.blend_groups[i]`. The emitter walks the
/// vector and emits one `1 0 R FormXObject` per entry with the
/// transparency-group dict ([`crate::pdf::emit::populate_transparency_group`])
/// and the captured `bytes` as the stream.
#[derive(Clone, Debug)]
pub struct BlendGroupStream {
    /// CSS `mix-blend-mode` value carried by the originating element.
    /// The PDF emit pass uses it to (a) pool an `/ExtGState` `/BM
    /// <Name>` entry per unique mode and (b) emit `q /BM_<mode> gs
    /// /BG<id> Do Q` on the parent's content stream.
    ///
    /// Issue 234 (M3) — `Normal` for a group that exists only to carry a
    /// soft mask; such a group contributes no `/BM_<mode>` entry and is
    /// invoked through the pooled `/GS_<n>` that carries its `/SMask`.
    pub mode: BlendMode,
    /// Issue 234 (M3) — index into the page's `soft_masks` table when
    /// this group's composited result is soft-masked, else `None`.
    pub mask: Option<usize>,
    /// CSS `opacity` of the originating element (`1.0` for none). Below
    /// 1 the group is invoked through a pooled `/GS_<n>` carrying `/ca`
    /// and `/CA` (with its `/BM` and `/SMask`, if any), like a masked one.
    pub alpha: f32,
    /// Parent group's id, or `None` for a top-level group (invoked
    /// directly from the page's outer content stream).
    pub parent: Option<BlendGroupId>,
    /// Form XObject `/BBox` in PDF coordinates (`(llx, lly, urx, ury)`,
    /// y-up). The page assembler accumulated the rect in engine
    /// y-down; we flip at content-stream-build time. The PDF emit
    /// pass writes this verbatim into the form's `/BBox` entry.
    pub bbox: (f32, f32, f32, f32),
    /// Form XObject's encoded content stream bytes — the operators
    /// for every fragment owned by this group, plus any `q gs Do Q`
    /// invocations of nested child groups.
    pub bytes: Vec<u8>,
}

impl BlendGroupStream {
    /// `true` when the group's `Do` goes through a pooled `/GS_<n>` (it
    /// has a soft mask or an alpha below 1) rather than the per-mode
    /// `/BM_<mode>` entry.
    #[must_use]
    pub fn uses_pooled_gs(&self) -> bool {
        self.mask.is_some() || group_alpha_u8(self.alpha).is_some()
    }
}

/// A group's alpha quantised as the ExtGState pool keys it, or `None`
/// when it rounds to opaque.
fn group_alpha_u8(alpha: f32) -> Option<u8> {
    let q = otisk_color::unit_to_byte(alpha.clamp(0.0, 1.0));
    (q != 255).then_some(q)
}

/// Like [`build_flat_stream`], but fragments owned by a
/// `mix-blend-mode` / soft-mask group go into that group's form XObject
/// stream instead of the page stream, and the page stream invokes each
/// top-level group with `q /BM_<mode> gs /BG<id> Do Q`.
///
/// A page without blend groups takes the flat path unchanged.
fn build_grouped_stream(
    page: &Page,
    fonts_used: &[Arc<FontFace>],
    remappers: &[&GlyphRemapper],
    options: &ContentStreamOptions<'_>,
    parent_writing_mode: WritingModeValue,
) -> PageContentStream {
    if page.blend_groups.is_empty() {
        let (bytes, overprint_pool) =
            build_flat_stream(page, fonts_used, remappers, options, parent_writing_mode);
        return PageContentStream {
            bytes,
            overprint_pool,
            blend_groups: Vec::new(),
        };
    }
    let ContentStreamOptions {
        output_intent,
        black_policy: policy,
        overprint_mode,
        icc_registry,
        ..
    } = *options;

    // One Content buffer per scope ("scope" = the page's outer stream
    // [index 0] or a group [index = group_id.0 + 1]). We materialise
    // them lazily as we encounter each group during the fragment walk.
    //
    // Each scope also owns its own copies of the overprint pool, the
    // shadow-image counter, and the background-pattern counter so the
    // operators emitted inside the form XObject still reference
    // resources in encounter order. The PDF emit pass registers
    // resources at the **page** level (PDF 1.7 §8.7.2 — XObject
    // resource lookup walks the page's resource dict), so a single
    // pool shared across scopes keeps the resource naming consistent.
    let mut scope_contents: Vec<Content> = (0..=page.blend_groups.len())
        .map(|_| Content::new())
        .collect();
    let mut shadow_image_idx = 0_usize;
    let mut bg_pattern_idx = 0_usize;
    // Issue 439 — running `/GRAD<n>` index for the blend-group path.
    let mut gradient_idx = 0_usize;
    let mut overprint_pool: Vec<OverprintGState> = Vec::new();
    // The open `opacity` envelopes' alphas, per scope (a transparency
    // group starts at `/ca 1`), for `emit_shadow` to multiply into.
    let mut opacity_stacks: Vec<Vec<f32>> = vec![Vec::new(); page.blend_groups.len() + 1];
    // Track which child-group invocations have already been emitted
    // from a given parent scope's content stream so the same `q gs
    // Do Q` triple isn't written twice. Indexed by group id.
    let mut group_emitted: Vec<bool> = vec![false; page.blend_groups.len()];

    // Helper: given an owner, return its full ancestor chain (root →
    // owner) of group ids. The chain stops at `None` (page outer);
    // every element of the returned Vec is `Some(group_id)`.
    let group_path = |owner: Option<BlendGroupId>| -> Vec<BlendGroupId> {
        let mut out: Vec<BlendGroupId> = Vec::new();
        let mut cursor = owner;
        while let Some(id) = cursor {
            out.push(id);
            cursor = page
                .blend_groups
                .get(id.0)
                .and_then(|g: &otisk_page::fragment::BlendGroup| g.parent);
        }
        out.reverse();
        out
    };

    // Issue 381 — image rects for atomic-inline decoration-stroke breaks
    // (see the same collection in the single-stream path). Shared across
    // all scopes; the decoration emit filters by the run's baseline band.
    let image_rects: Vec<(f32, f32, f32, f32)> = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Image(im) => Some((im.x, im.y, im.w, im.h)),
            _ => None,
        })
        .collect();

    // `filter: blur()`: a rasterised group (`blur_sigma > 0`) is placed as
    // its `/FX<id>` image, which already holds everything inside it, so
    // its own stream and every scope inside it stay empty (no hidden
    // text, no second rendering of a nested blur).
    let mut in_image = vec![false; page.blend_groups.len()];
    for g in 0..in_image.len() {
        let group = &page.blend_groups[g];
        in_image[g] =
            group.blur_sigma > 0.0 || group.parent.is_some_and(|p| p.0 < g && in_image[p.0]);
    }
    let mut discarded = Content::new();

    let mut i = 0_usize;
    while i < page.fragments.len() {
        // The fragment's owner determines which Content buffer
        // receives its operators. We also need to emit the `q gs Do
        // Q` invocations for every ancestor link that hasn't yet
        // been written on its parent.
        let owner = page.fragment_blend_owners.get(i).copied().flatten();
        let path = group_path(owner);
        // For each group on the path, emit the `q gs Do Q` from the
        // parent scope if not yet done.
        for (depth, gid) in path.iter().enumerate() {
            if group_emitted[gid.0] {
                continue;
            }
            if depth > 0 && in_image[path[depth - 1].0] {
                // Its parent is an image: nothing invokes it.
                group_emitted[gid.0] = true;
                continue;
            }
            let parent_scope_idx = if depth == 0 {
                0_usize
            } else {
                path[depth - 1].0 + 1
            };
            let parent_content = &mut scope_contents[parent_scope_idx];
            let group = &page.blend_groups[gid.0];
            parent_content.save_state();
            // Issue 234 (M3) — a masked group's `gs` has to carry the
            // `/SMask` (and, when the element also blends, the `/BM`) in
            // ONE dictionary, because the invocation is one `gs` before
            // one `Do`. CSS `opacity` joins them as `/ca` + `/CA`: PDF
            // composites the group with `alpha = ca × smask`, CSS's
            // mask-then-opacity order. A group with neither keeps the
            // Issue 80 `/BM_<mode>` entry verbatim, which is what keeps
            // every document without them byte-identical.
            let alpha = group_alpha_u8(group.alpha);
            match (group.mask, alpha) {
                // Nothing to set: a `Normal` group has no `/BM_<mode>`
                // entry (`collect_blend_modes` skips it), so naming one
                // would point at a resource that does not exist. An
                // `opacity` just below 1 (its alpha rounds to 255) is such
                // a group: it still isolates the element, with a bare `Do`.
                (None, None) if group.mode == BlendMode::Normal => {}
                (None, None) => {
                    // ExtGState entry name: `BM_<modename>` — encounter-
                    // unique by `BlendMode`, registered on the page resource
                    // dict by the PDF emit pass.
                    let gs_name = blend_mode_gs_name(group.mode);
                    parent_content.set_parameters(Name(gs_name.as_bytes()));
                }
                (mask, alpha) => {
                    let idx = group_gs(
                        mask.map(|m| m.0),
                        (group.mode != BlendMode::Normal).then_some(group.mode),
                        alpha,
                        &mut overprint_pool,
                    );
                    let name = overprint_gs_name(idx);
                    parent_content.set_parameters(Name(name.as_bytes()));
                }
            }
            if group.blur_sigma > 0.0 {
                // `filter: blur()`: the pipeline rasterised this group,
                // blurred, into `/FX<id>` (an image with a soft mask)
                // covering exactly its `bbox`, and left `blur_sigma > 0`
                // only where it did (see `BlendGroup::blur_sigma`). The
                // `gs` above (alpha, mask, blend) applies to it as it
                // would to the form.
                let y_up = page.size.height() - group.bbox_y - group.bbox_h;
                parent_content.transform([
                    group.bbox_w,
                    0.0,
                    0.0,
                    group.bbox_h,
                    group.bbox_x,
                    y_up,
                ]);
                let name = filter_image_name(*gid);
                parent_content.x_object(Name(name.as_bytes()));
            } else {
                let xobj_name = blend_group_xobject_name(*gid);
                parent_content.x_object(Name(xobj_name.as_bytes()));
            }
            parent_content.restore_state();
            group_emitted[gid.0] = true;
        }
        let scope_idx = match owner {
            None => 0_usize,
            Some(id) => id.0 + 1,
        };
        // Inside a rasterised blur the operators go nowhere, but every
        // running index (`/SXn`, patterns, gradients) still advances.
        let content = if owner.is_some_and(|o| in_image.get(o.0).copied().unwrap_or(false)) {
            &mut discarded
        } else {
            &mut scope_contents[scope_idx]
        };
        match &page.fragments[i] {
            Fragment::Rect(r) => {
                emit_rect(
                    content,
                    r,
                    page.size.height(),
                    output_intent,
                    policy,
                    overprint_mode,
                    &mut overprint_pool,
                    icc_registry,
                );
                i += 1;
            }
            Fragment::Border(b) => {
                let gs_idx = overprint_gs_for_stroke(
                    overprint_mode,
                    b.overprint_stroke,
                    &mut overprint_pool,
                );
                if let Some(idx) = gs_idx {
                    content.save_state();
                    let name = overprint_gs_name(idx);
                    content.set_parameters(Name(name.as_bytes()));
                }
                emit_border(
                    content,
                    b.x,
                    b.y,
                    b.w,
                    b.h,
                    &b.edges,
                    b.radii,
                    page.size.height(),
                    output_intent,
                    policy,
                    icc_registry,
                    &mut overprint_pool,
                );
                if gs_idx.is_some() {
                    content.restore_state();
                }
                i += 1;
            }
            Fragment::Shadow(s) => {
                emit_shadow(
                    content,
                    s,
                    page.size.height(),
                    &mut shadow_image_idx,
                    output_intent,
                    policy,
                    icc_registry,
                    &mut overprint_pool,
                    opacity_stacks[scope_idx].last().copied().unwrap_or(1.0),
                );
                i += 1;
            }
            Fragment::Glyph(first) => {
                // Issue 80 — extend the glyph-run scanner with an
                // owner-equality check so a run never spans two
                // different blend-group scopes (the operators would
                // otherwise land in the wrong Content buffer).
                let run_end =
                    scan_glyph_run_with_owner(&page.fragments, &page.fragment_blend_owners, i);
                emit_glyph_run(
                    content,
                    &page.fragments[i..run_end],
                    first,
                    fonts_used,
                    remappers,
                    page.size.height(),
                    output_intent,
                    overprint_mode,
                    &mut overprint_pool,
                    icc_registry,
                    parent_writing_mode,
                    &image_rects,
                );
                i = run_end;
            }
            Fragment::Image(im) => {
                emit_image(content, im, page.size.height());
                i += 1;
            }
            Fragment::BackgroundImage(bi) => {
                emit_background_image(content, bi, page.size.height(), &mut bg_pattern_idx);
                i += 1;
            }
            // Issue 439 — linear-gradient background inside the
            // blend-group emit path.
            Fragment::Gradient(g) => {
                emit_gradient(
                    content,
                    g,
                    page.size.height(),
                    &mut gradient_idx,
                    &mut overprint_pool,
                );
                i += 1;
            }
            Fragment::Link(_) => {
                i += 1;
            }
            // Issue 192 — transform envelope inside the blend-group
            // emit path.
            Fragment::TransformBegin { matrix } => {
                content.save_state();
                content.transform(*matrix);
                i += 1;
            }
            Fragment::TransformEnd => {
                content.restore_state();
                i += 1;
            }
            // Issue 196 — clip envelope inside the blend-group emit path.
            Fragment::ClipBegin { x, y, w, h } => {
                content.save_state();
                let pdf_y = page.size.height() - y - h;
                content.rect(*x, pdf_y, *w, *h);
                content.clip_nonzero();
                content.end_path();
                i += 1;
            }
            Fragment::ClipEnd => {
                content.restore_state();
                i += 1;
            }
            // Issue 229 — clip-path shape envelopes inside the
            // blend-group emit path.
            Fragment::ClipBeginInset { x, y, w, h, radii } => {
                content.save_state();
                let pdf_y = page.size.height() - y - h;
                trace_clip_inset_path(content, *x, pdf_y, *w, *h, *radii);
                content.clip_nonzero();
                content.end_path();
                i += 1;
            }
            Fragment::ClipBeginPolygon { points, fill_rule } => {
                content.save_state();
                emit_clip_polygon(content, points, page.size.height());
                match fill_rule {
                    otisk_style::css::property::FillRule::Nonzero => {
                        content.clip_nonzero();
                    }
                    otisk_style::css::property::FillRule::EvenOdd => {
                        content.clip_even_odd();
                    }
                }
                content.end_path();
                i += 1;
            }
            Fragment::ClipPathEnd => {
                content.restore_state();
                i += 1;
            }
            // Issue 199 — opacity envelope inside blend-group path.
            Fragment::OpacityBegin { alpha } => {
                content.save_state();
                if let Some(idx) = opacity_gs_for_alpha(*alpha, &mut overprint_pool) {
                    content.set_parameters(pdf_writer::Name(format!("GS_{idx}").as_bytes()));
                }
                let stack = &mut opacity_stacks[scope_idx];
                let outer = stack.last().copied().unwrap_or(1.0);
                stack.push(outer * alpha);
                i += 1;
            }
            Fragment::OpacityEnd => {
                content.restore_state();
                opacity_stacks[scope_idx].pop();
                i += 1;
            }
        }
    }

    // Materialise the per-group BlendGroupStream entries (flipping
    // engine y-down → PDF y-up at the bbox-emit step). The page
    // outer Content is `scope_contents[0]`.
    let page_h = page.size.height();
    let mut group_streams: Vec<BlendGroupStream> = Vec::with_capacity(page.blend_groups.len());
    // Reverse iterate so the original Vec ordering is preserved when
    // we pop in (group_id, ...) order.
    let mut scope_iter = scope_contents.into_iter();
    let outer_bytes = scope_iter
        .next()
        .expect("scope_contents has [0]")
        .finish()
        .to_vec();
    for (gid_idx, content) in scope_iter.enumerate() {
        let g = &page.blend_groups[gid_idx];
        // Flip engine y-down → PDF y-up. (llx, lly, urx, ury) =
        // (bbox_x, page_h - (bbox_y + bbox_h), bbox_x + bbox_w,
        // page_h - bbox_y).
        let llx = g.bbox_x;
        let urx = g.bbox_x + g.bbox_w.max(0.0);
        let lly = page_h - (g.bbox_y + g.bbox_h.max(0.0));
        let ury = page_h - g.bbox_y;
        group_streams.push(BlendGroupStream {
            mode: g.mode,
            mask: g.mask.map(|m| m.0),
            alpha: g.alpha,
            parent: g.parent,
            bbox: (llx, lly, urx, ury),
            bytes: content.finish().to_vec(),
        });
    }

    PageContentStream {
        bytes: outer_bytes,
        overprint_pool,
        blend_groups: group_streams,
    }
}

/// Build the raw, uncompressed PDF content stream for one page, plus
/// the `/ExtGState` pool and blend-group form XObjects it references.
///
/// `fonts_used` is the same slice the emitter receives: each face's
/// index defines the `/F<index>` resource name the `Tf` operator
/// references. `remappers[i]` is the [`GlyphRemapper`] for
/// `fonts_used[i]` (i.e. `subsets[i].remapper`); every glyph id is
/// translated through it so the `Tj` bytes reference the post-subset
/// id, the only range the embedded font carries. A missing remapper or
/// an unregistered glyph falls back to GID 0 (`.notdef`); in production
/// every glyph has been collected by [`collect_used_glyphs`] first, so
/// the fallback is a safety net.
///
/// A page without fragments yields an empty stream.
///
/// ## Writing-mode subtrees
///
/// When [`ContentStreamOptions::writing_mode_subtrees`] is non-empty:
///
/// 1. Each fragment goes to the bucket of the first subtree whose bbox
///    contains the fragment's centre, or to the main bucket if none
///    does. The centre test avoids races on fragments that sit exactly
///    on a subtree's edge.
/// 2. Each bucket is built separately from a clone of `page`. Blend
///    groups are kept only in the main bucket; `mix-blend-mode` inside
///    a writing-mode subtree is not supported.
/// 3. The result is `<main bytes>` followed by each subtree bucket
///    wrapped in `q <local CTM> cm ... Q` (see
///    `wrap_subtree_content_stream_with_writing_mode`).
///
/// ## Determinism
///
/// Byte-identical `page`, `fonts_used`, `remappers` and `options`
/// produce byte-identical output. Fragments are walked in the document
/// order [`otisk_page::layout_page`] built, and `GlyphRemapper::get` is
/// a pure lookup.
#[must_use]
pub fn build_content_stream(
    page: &Page,
    fonts_used: &[Arc<FontFace>],
    remappers: &[&GlyphRemapper],
    options: &ContentStreamOptions<'_>,
) -> PageContentStream {
    let subtrees = options.writing_mode_subtrees;
    let page_writing_mode = options.page_writing_mode;
    if subtrees.is_empty() {
        return build_grouped_stream(page, fonts_used, remappers, options, page_writing_mode);
    }

    // Issue 129 — partition fragments into the main bucket + one
    // bucket per subtree. We use the fragment's geometric centre
    // (engine y-down) and check each subtree's engine bbox in
    // first-encounter order; a fragment that matches multiple
    // (overlapping) subtrees lands in the FIRST match. This is
    // deterministic by construction — `subtrees` is supplied in the
    // pipeline's document-order resolver output.
    let main_indices = partition_fragments_by_subtree(&page.fragments, subtrees);

    // The "main" bucket carries every fragment whose owning subtree
    // is `None`; bucket `i + 1` carries fragments belonging to
    // `subtrees[i]`. We construct one Page clone per bucket, then
    // build a content stream for each via the existing blend-group-
    // aware builder. The blend-group machinery on each clone uses
    // the bucket's fragments verbatim — the clone preserves the
    // page's other fields (size, margins, background, etc.) so any
    // `@page`-level state still applies.
    //
    // Note: `page.blend_groups` is propagated to the main bucket
    // (the per-subtree buckets ignore blend groups).
    let mut main_page = page.clone();
    let mut main_fragments: Vec<Fragment> = Vec::with_capacity(main_indices.len());
    let mut main_owners: Vec<Option<BlendGroupId>> = Vec::with_capacity(main_indices.len());
    for (i, owner_slot) in main_indices.iter().enumerate() {
        if owner_slot.is_none() {
            main_fragments.push(page.fragments[i].clone());
            main_owners.push(page.fragment_blend_owners.get(i).copied().flatten());
        }
    }
    main_page.fragments = main_fragments;
    main_page.fragment_blend_owners = main_owners;

    let PageContentStream {
        bytes: main_bytes,
        overprint_pool: main_pool,
        blend_groups,
    } = build_grouped_stream(
        &main_page,
        fonts_used,
        remappers,
        options,
        page_writing_mode,
    );

    // For each subtree, build its own content stream over the
    // matching fragments (blend groups deliberately stripped) and
    // wrap it in the local rotation envelope.
    let mut combined: Vec<u8> = main_bytes;
    let mut combined_pool = main_pool;
    let page_h = page.size.height();
    for (si, st) in subtrees.iter().enumerate() {
        let mut sub_page = page.clone();
        let mut sub_fragments: Vec<Fragment> = Vec::new();
        for (i, owner_slot) in main_indices.iter().enumerate() {
            if *owner_slot == Some(si) {
                sub_fragments.push(page.fragments[i].clone());
            }
        }
        // Strip blend groups inside the subtree: `mix-blend-mode`
        // inside a per-subtree writing mode is not supported.
        let sub_owners: Vec<Option<BlendGroupId>> = vec![None; sub_fragments.len()];
        sub_page.fragments = sub_fragments;
        sub_page.fragment_blend_owners = sub_owners;
        sub_page.blend_groups = Vec::new();
        let (sub_bytes, sub_pool) =
            build_flat_stream(&sub_page, fonts_used, remappers, options, st.mode);
        // Pool merge: the subtree's overprint pool entries are
        // appended onto the main pool so the page's `/ExtGState`
        // dict carries one entry per unique tuple. The PDF emit
        // pass keys the `/GS_<n>` resource names off the combined
        // pool index, which matches the indices the
        // subtree-stream's `gs` operators reference IF the subtree
        // bucket has no overprint declarations (the Issue 129
        // fixture path). Documents that combine subtree rotation
        // with per-element overprint are not in scope for Issue
        // 129; the additive merge is a defensive seam that keeps
        // the byte stream valid even if the subtree pool happens
        // to be empty.
        let pool_offset = combined_pool.len();
        for entry in &sub_pool {
            if !combined_pool.contains(entry) {
                combined_pool.push(*entry);
            }
        }
        let _ = pool_offset; // future seam — see comment above.

        // Append the wrapped subtree stream.
        let wrapped = wrap_subtree_content_stream_with_writing_mode(&sub_bytes, *st, page_h);
        if !combined.is_empty() && !combined.ends_with(b"\n") {
            combined.push(b'\n');
        }
        combined.extend_from_slice(&wrapped);
    }

    PageContentStream {
        bytes: combined,
        overprint_pool: combined_pool,
        blend_groups,
    }
}

/// Issue 129 — partition `fragments` into "main" + per-subtree buckets.
///
/// Returns a vec of length `fragments.len()` where each entry is
/// either `None` (fragment lives in the main bucket — outside every
/// subtree's bbox) or `Some(i)` (fragment lives in
/// `subtrees[i]`'s bucket — its geometric centre lies inside
/// `subtrees[i]`'s engine bbox).
///
/// **Centre test.** For positional fragments (`Rect`, `Border`,
/// `Shadow`, `Image`, `BackgroundImage`) we use the bbox centre.
/// For `Glyph` we use the placed `(x, y)` pen position (a fixed
/// point — taking centre of a zero-width glyph fragment is the
/// pen position itself). For `Link` we use the rectangle centre.
///
/// **First-match wins.** When a fragment's centre lies inside more
/// than one subtree bbox (i.e. nested subtrees, currently out of
/// scope but defensively handled), the FIRST subtree in `subtrees`
/// claims it. Callers supply `subtrees` in document order so the
/// outermost subtree wins — which matches the natural CSS-cascade
/// expectation.
fn partition_fragments_by_subtree(
    fragments: &[Fragment],
    subtrees: &[WritingModeSubtree],
) -> Vec<Option<usize>> {
    let mut out: Vec<Option<usize>> = Vec::with_capacity(fragments.len());
    for f in fragments {
        let (cx, cy) = fragment_centre(f);
        let mut owner: Option<usize> = None;
        for (i, st) in subtrees.iter().enumerate() {
            // Issue 152 — partition uses the UN-rotated extent
            // (`unrot_w`, `unrot_h`) when set, else falls back to the
            // rotated extent (`w`, `h`). The fragments are emitted
            // at engine positions in the subtree's local
            // horizontal-tb frame (the table layout does not move
            // cells into the rotated frame — the CTM does the
            // rotation at emit time), so the partition bbox has to
            // cover that un-rotated extent. The pre-Issue-152 layout
            // path leaves `unrot_*` at `0.0`, which preserves the
            // original `(w, h)` partition behaviour byte-identically.
            let pw = if st.unrot_w > 0.0 { st.unrot_w } else { st.w };
            let ph = if st.unrot_h > 0.0 { st.unrot_h } else { st.h };
            if cx >= st.x && cx <= st.x + pw && cy >= st.y && cy <= st.y + ph {
                owner = Some(i);
                break;
            }
        }
        out.push(owner);
    }
    out
}

/// Issue 129 — return the engine-space (y-down) centre of a fragment
/// for the subtree-membership spatial test.
fn fragment_centre(f: &Fragment) -> (f32, f32) {
    match f {
        Fragment::Rect(r) => (r.x + r.w * 0.5, r.y + r.h * 0.5),
        Fragment::Border(b) => (b.x + b.w * 0.5, b.y + b.h * 0.5),
        Fragment::Shadow(s) => (s.x + s.w * 0.5, s.y + s.h * 0.5),
        Fragment::Image(im) => (im.x + im.w * 0.5, im.y + im.h * 0.5),
        Fragment::BackgroundImage(bi) => (bi.clip_x + bi.clip_w * 0.5, bi.clip_y + bi.clip_h * 0.5),
        // Issue 439 — gradient uses its clip rect centre.
        Fragment::Gradient(g) => (g.clip_x + g.clip_w * 0.5, g.clip_y + g.clip_h * 0.5),
        Fragment::Link(l) => (l.x + l.w * 0.5, l.y + l.h * 0.5),
        // Glyphs: take the placed pen position. Engine `y` on the
        // wrapper is the line-top of the originating line fragment
        // (see [`PlacedGlyph::y`] docs) — close enough to the
        // visible glyph for the bbox-containment test.
        Fragment::Glyph(g) => (g.x, g.y),
        // Issue 192 — transform markers have no spatial position;
        // membership is determined by the surrounding fragments.
        Fragment::TransformBegin { .. } | Fragment::TransformEnd => (0.0, 0.0),
        // Issue 196 — clip markers use the clip rect's centre.
        Fragment::ClipBegin { x, y, w, h } => (x + w * 0.5, y + h * 0.5),
        Fragment::ClipEnd => (0.0, 0.0),
        // Issue 229 — shape clip markers use the bounding-box centre
        // (polygons fall back to the first point if degenerate).
        Fragment::ClipBeginInset { x, y, w, h, .. } => (x + w * 0.5, y + h * 0.5),
        Fragment::ClipBeginPolygon { points, .. } => points.first().copied().unwrap_or((0.0, 0.0)),
        Fragment::ClipPathEnd => (0.0, 0.0),
        // Issue 199 — opacity markers have no spatial position.
        Fragment::OpacityBegin { .. } | Fragment::OpacityEnd => (0.0, 0.0),
    }
}

/// Issue 129 — wrap a subtree's already-built content stream in a
/// local `q <CTM> cm ... Q` envelope so its painting operators rotate
/// in place around the subtree's bbox.
///
/// ## Coordinate math (engine y-down → PDF y-up flip + local rotate)
///
/// The subtree's fragments were emitted with `page.size.height()`
/// passed in as the page height, so the inner content stream uses
/// PDF y-up coordinates anchored at the page's bottom-left. To
/// rotate the subtree around its OWN local bbox without affecting
/// any surrounding content, we install a CTM that maps the
/// subtree's engine top-left (in PDF y-up: `(x, page_h - y)`) to
/// its visually-rotated landing point.
///
/// For `vertical-rl`: rotate 90° CW about the page origin
/// (matrix `[0, -1, 1, 0, e, f]`), then translate `(e, f)` so the
/// subtree's engine top-left `(x, page_h - y)` lands at the
/// subtree bbox's PDF top-right `(x + w, page_h - y)`.
/// Solving:
///   * `0 · x + 1 · (page_h - y) + e = x + w`
///     → `e = x + w - (page_h - y) = x + w + y - page_h`
///   * `-1 · x + 0 · (page_h - y) + f = page_h - y`
///     → `f = page_h - y + x`
///
/// For `vertical-lr`: rotate 90° CCW about the page origin
/// (matrix `[0, 1, -1, 0, e, f]`), then translate so the subtree's
/// engine top-left lands at the subtree bbox's PDF top-left
/// `(x, page_h - y)`.
/// Solving:
///   * `0 · x + (-1) · (page_h - y) + e = x`
///     → `e = x + (page_h - y)`
///   * `1 · x + 0 · (page_h - y) + f = page_h - y`
///     → `f = page_h - y - x`
///
/// `HorizontalTb` falls through to a no-op wrap (the helper would
/// have been invoked only when the per-element writing-mode differs
/// from its parent's effective writing-mode, so this arm is
/// defensive — preserves the input bytes verbatim if the resolver
/// ever produces a `HorizontalTb` subtree by accident).
fn wrap_subtree_content_stream_with_writing_mode(
    sub_bytes: &[u8],
    st: WritingModeSubtree,
    page_h: f32,
) -> Vec<u8> {
    use std::fmt::Write as _;

    if !st.mode.is_vertical() {
        // Defensive — `HorizontalTb` subtrees shouldn't reach this
        // helper. Return the bytes verbatim so the surrounding
        // concat stays balanced.
        return sub_bytes.to_vec();
    }

    let mut prefix = String::with_capacity(64);
    prefix.push_str("q\n");
    match st.mode {
        // Issue 130 — `sideways-rl` shares the local CTM with
        // `vertical-rl`; the engine does not (yet) implement a
        // per-glyph upright/sideways orientation seam, so at the
        // content-stream level the two modes are equivalent. See
        // [`WritingModeValue`] type-level docstring.
        WritingModeValue::VerticalRl | WritingModeValue::SidewaysRl => {
            let e = st.x + st.w + st.y - page_h;
            let f = page_h - st.y + st.x;
            writeln!(prefix, "0 -1 1 0 {e:.6} {f:.6} cm").ok();
        }
        // Issue 130 — `sideways-lr` shares the local CTM with
        // `vertical-lr` for the same reason as the `*-rl` arm above.
        WritingModeValue::VerticalLr | WritingModeValue::SidewaysLr => {
            let e = st.x + page_h - st.y;
            let f = page_h - st.y - st.x;
            writeln!(prefix, "0 1 -1 0 {e:.6} {f:.6} cm").ok();
        }
        _ => return sub_bytes.to_vec(),
    }

    let suffix = "Q\n";
    let mut out = Vec::with_capacity(sub_bytes.len() + prefix.len() + suffix.len() + 1);
    out.extend_from_slice(prefix.as_bytes());
    out.extend_from_slice(sub_bytes);
    if !sub_bytes.is_empty() && !sub_bytes.ends_with(b"\n") {
        out.push(b'\n');
    }
    out.extend_from_slice(suffix.as_bytes());
    out
}

/// Issue 80 — owner-aware glyph-run scanner. Same as [`scan_glyph_run`]
/// but breaks the run when adjacent glyphs sit in different
/// blend-group scopes; the operators for a multi-glyph PDF text run
/// must all land in the same Content buffer (form XObject content
/// streams are independent of the page's outer stream).
fn scan_glyph_run_with_owner(
    fragments: &[Fragment],
    owners: &[Option<BlendGroupId>],
    start: usize,
) -> usize {
    let base_owner = owners.get(start).copied().flatten();
    let mut end = start + 1;
    let Fragment::Glyph(base) = &fragments[start] else {
        return end;
    };
    while end < fragments.len() {
        let owner = owners.get(end).copied().flatten();
        if owner != base_owner {
            break;
        }
        let Fragment::Glyph(g) = &fragments[end] else {
            break;
        };
        // Issue 96 — typed `Color` comparison; reference compare via
        // `PartialEq`.
        if g.glyph.font_handle != base.glyph.font_handle
            || g.glyph.color != base.glyph.color
            || (g.glyph.font_size_pt - base.glyph.font_size_pt).abs() > f32::EPSILON
            || g.overprint_fill != base.overprint_fill
            || g.y != base.y
        {
            break;
        }
        end += 1;
    }
    end
}

/// Issue 80 — resource name for the per-mode `/ExtGState /BM_<mode>`
/// entry the PDF emit pass registers. Each unique [`BlendMode`] on a
/// page produces one entry; the `set_parameters` operator references
/// the entry by name before invoking the form XObject.
#[must_use]
pub fn blend_mode_gs_name(mode: BlendMode) -> String {
    let bytes = mode.to_pdf_name();
    let mut out = String::with_capacity(3 + bytes.len());
    out.push_str("BM_");
    out.push_str(std::str::from_utf8(bytes).expect("BlendMode::to_pdf_name returns ASCII"));
    out
}

/// Issue 80 — resource name for the per-group `/XObject /BG<id>` entry
/// the PDF emit pass registers. The id is the index into
/// [`otisk_page::Page::blend_groups`].
#[must_use]
pub fn blend_group_xobject_name(id: BlendGroupId) -> String {
    format!("BG{}", id.0)
}

/// `/FX<id>`: the rasterised, blurred image of `filter: blur()` group
/// `id`, placed instead of its form XObject.
#[must_use]
pub fn filter_image_name(id: BlendGroupId) -> String {
    format!("FX{}", id.0)
}

/// Issue 77 — resource-name helper. PDF Name escaping rules apply, but
/// `GS_<n>` only contains `[A-Za-z0-9_]`, so the literal form is safe
/// verbatim.
#[must_use]
pub fn overprint_gs_name(idx: usize) -> String {
    format!("GS_{idx}")
}

/// Issue 77 — return the pool index of the `(opm, op_fill, op_stroke)`
/// ExtGState matching the requested fill overprint flag, or `None`
/// when the tuple collapses to the PDF default (`opm == 0` AND `op_fill
/// == None`). Inserts a new entry into the pool when the tuple isn't
/// already registered.
fn overprint_gs_for_fill(
    opm: OverprintModeValue,
    op_fill: Option<bool>,
    pool: &mut Vec<OverprintGState>,
) -> Option<usize> {
    let key = OverprintGState {
        opm,
        op_fill,
        // Fill-only ExtGStates leave `/OP` (stroke) alone so an enclosing
        // stroke overprint state inherited from an outer `gs` survives.
        op_stroke: None,
        alpha_u8: None,
        smask: None,
        blend: None,
    };
    if !key.is_non_default() {
        return None;
    }
    if let Some(idx) = pool.iter().position(|k| k == &key) {
        return Some(idx);
    }
    let idx = pool.len();
    pool.push(key);
    Some(idx)
}

/// `m` followed by `n`: the matrix that maps a point `p` to `n(m(p))`,
/// `[x y 1] × m × n` in PDF's row-vector convention. `cm m` under the CTM
/// `n` leaves `concat_matrix(m, n)` in force (ISO 32000-1 §8.3.4).
pub(crate) fn concat_matrix(m: [f32; 6], n: [f32; 6]) -> [f32; 6] {
    let [a1, b1, c1, d1, e1, f1] = m;
    let [a2, b2, c2, d2, e2, f2] = n;
    [
        a1 * a2 + b1 * c2,
        a1 * b2 + b1 * d2,
        c1 * a2 + d1 * c2,
        c1 * b2 + d1 * d2,
        e1 * a2 + f1 * c2 + e2,
        e1 * b2 + f1 * d2 + f2,
    ]
}

/// For every fragment of `page`, the CTM its content stream has
/// concatenated (through `TransformBegin`) where the fragment paints, or
/// `None` for identity.
///
/// Walks the page exactly as the stream builders emit it: every `*Begin`
/// is a `q` and every `*End` a `Q`, and with blend groups each group's
/// form XObject is a stream of its own, starting from identity (its
/// fragments are routed by `fragment_blend_owners`, as in
/// `build_grouped_stream`). The emit pass folds this into the `/Matrix`
/// of the patterns gradients and tiled backgrounds fill with, which live
/// in the stream's default space and would otherwise ignore the `cm`.
pub(crate) fn pattern_ctms(page: &Page) -> Vec<Option<[f32; 6]>> {
    const IDENTITY: [f32; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    let groups = page.blend_groups.len();
    let mut stacks: Vec<Vec<[f32; 6]>> = vec![vec![IDENTITY]; groups + 1];
    let mut out = Vec::with_capacity(page.fragments.len());
    for (i, frag) in page.fragments.iter().enumerate() {
        let scope = if groups == 0 {
            0
        } else {
            match page.fragment_blend_owners.get(i).copied().flatten() {
                Some(id) if id.0 < groups => id.0 + 1,
                _ => 0,
            }
        };
        let stack = &mut stacks[scope];
        let top = *stack.last().unwrap_or(&IDENTITY);
        match frag {
            Fragment::TransformBegin { matrix } => stack.push(concat_matrix(*matrix, top)),
            Fragment::ClipBegin { .. }
            | Fragment::ClipBeginInset { .. }
            | Fragment::ClipBeginPolygon { .. }
            | Fragment::OpacityBegin { .. } => stack.push(top),
            Fragment::TransformEnd
            | Fragment::ClipEnd
            | Fragment::ClipPathEnd
            | Fragment::OpacityEnd
                if stack.len() > 1 =>
            {
                stack.pop();
            }
            _ => {}
        }
        out.push((top != IDENTITY).then_some(top));
    }
    out
}

/// Issue 199 — register (or look up) an opacity-only ExtGState entry
/// in the pool. Quantizes the CSS opacity to a u8 0..=255 so the pool
/// key stays `Hash + Eq`. Returns the pool index for the `/GS_<n> gs`
/// reference, or `None` if `alpha` is effectively 1.0 (the PDF default).
fn opacity_gs_for_alpha(alpha: f32, pool: &mut Vec<OverprintGState>) -> Option<usize> {
    let a = alpha.clamp(0.0, 1.0);
    let q = otisk_color::unit_to_byte(a);
    if q == 255 {
        return None;
    }
    let key = OverprintGState {
        opm: OverprintModeValue::Zero,
        op_fill: None,
        op_stroke: None,
        alpha_u8: Some(q),
        smask: None,
        blend: None,
    };
    if let Some(idx) = pool.iter().position(|k| k == &key) {
        return Some(idx);
    }
    let idx = pool.len();
    pool.push(key);
    Some(idx)
}

/// Issue 234 (M3) — pool the `/ExtGState` a soft-masked content group's
/// single `Do` references, returning its `/GS_<n>` index.
///
/// The plan's §7 observation, taken literally: PDF composites
/// `alpha = ca × smask` and applies `/BM` to the group against its
/// backdrop, so mask, opacity and blend belong in one dictionary rather
/// than three nested `gs` calls. Pooling by the same key the rest of the
/// ExtGState family uses means two elements masked by the *same* mask
/// (only possible today for a group that also shares its blend mode)
/// share one dict.
///
/// CSS `opacity` on the group's element joins them as `/ca` + `/CA`
/// (`alpha`, quantised as [`opacity_gs_for_alpha`] does).
fn group_gs(
    mask_idx: Option<usize>,
    blend: Option<BlendMode>,
    alpha: Option<u8>,
    pool: &mut Vec<OverprintGState>,
) -> usize {
    let key = OverprintGState {
        opm: OverprintModeValue::Zero,
        op_fill: None,
        op_stroke: None,
        alpha_u8: alpha,
        smask: mask_idx,
        blend,
    };
    if let Some(idx) = pool.iter().position(|k| k == &key) {
        return idx;
    }
    let idx = pool.len();
    pool.push(key);
    idx
}

/// Issue 77 — stroke-side mirror of [`overprint_gs_for_fill`].
fn overprint_gs_for_stroke(
    opm: OverprintModeValue,
    op_stroke: Option<bool>,
    pool: &mut Vec<OverprintGState>,
) -> Option<usize> {
    let key = OverprintGState {
        opm,
        op_fill: None,
        op_stroke,
        alpha_u8: None,
        smask: None,
        blend: None,
    };
    if !key.is_non_default() {
        return None;
    }
    if let Some(idx) = pool.iter().position(|k| k == &key) {
        return Some(idx);
    }
    let idx = pool.len();
    pool.push(key);
    Some(idx)
}

/// Resolve a [`FontHandle`] to its index in `fonts_used`.
///
/// The Phase 1 convention (carried over from Issue 18's
/// [`otisk_text::FontCacheProvider`]) is that
/// [`FontHandle`]`(n)` matches the n-th entry in `fonts_used`. We retain
/// the explicit lookup so a future provider that issues non-index
/// handles can swap in without changing the call sites.
///
/// A handle outside the `fonts_used` range degrades to index 0. Issue 22
/// guarantees consistency in production; the fallback is defensive.
fn font_index_of(handle: FontHandle, fonts_used: &[Arc<FontFace>]) -> usize {
    let idx = handle.0 as usize;
    if idx < fonts_used.len() {
        idx
    } else {
        0
    }
}

/// Emit one filled rectangle. The engine origin is the top-left corner;
/// PDF's `re` operator expects the bottom-left, so we translate.
///
/// Skips emission entirely when `fill` is `None` — Phase 1 only paints
/// rects that have a `background-color` (see [`RectFragment::fill`]).
///
/// Issue 76 — when [`RectFragment::spot`] is `Some`, the function emits
/// `/CS_<name> cs` followed by `<tint> scn` against the registered
/// `/Separation` color space instead of the cascade-resolved RGB / CMYK
/// fill. The `/CS_<name>` resource name lines up with the per-page
/// registration written by [`crate::pdf::emit::register_resources`].
///
/// Issue 97 (Phase 5 — closes DEVIATIONS 73.B) — the fill carrier
/// widened to a typed [`Color`]. Routes through
/// [`set_fill_for_intent_color`] (the same dispatcher Issue 96 added
/// for the glyph-emit boundary) so author-declared
/// `background-color: cmyk(...)` / `device-cmyk(...)` /
/// `color(--name …)` survive end-to-end without a sRGB round-trip.
/// `is_text=false` here — the pure-black bypass remains gated on
/// `BlackPolicy` for non-text fragments. The `icc_registry` is plumbed
/// in by the same threading Issue 96 added (`None` falls back to the
/// pre-Issue-73 naïve GCR transform, which is what the WASM-parity
/// baseline keys off when the call site doesn't have a registry yet).
// Issue 97 — `icc_registry` widens the parameter list from 7 to 8. The
// dispatch happens through `set_fill_for_intent_color` (the typed-Color
// helper Issue 96 added), so collapsing arguments into a struct would
// just shuffle the same fields around without simplifying the call.
#[allow(clippy::too_many_arguments)]
fn emit_rect(
    content: &mut Content,
    r: &RectFragment,
    page_height: f32,
    intent: OutputIntent,
    policy: BlackPolicy,
    overprint_mode: OverprintModeValue,
    overprint_pool: &mut Vec<OverprintGState>,
    icc_registry: Option<&otisk_color::IccProfileRegistry>,
) {
    let Some(color) = r.fill.as_ref() else { return };
    let pdf_y = page_height - r.y - r.h;

    content.save_state();
    // Issue 77 — apply the fill-overprint ExtGState (when the fragment
    // carries `overprint_fill = Some(_)` OR the document opted into
    // `/OPM 1`). Inserts a pool entry on first encounter; reuses an
    // existing entry on subsequent fragments with the same tuple.
    if let Some(gs_idx) = overprint_gs_for_fill(overprint_mode, r.overprint_fill, overprint_pool) {
        let name = overprint_gs_name(gs_idx);
        content.set_parameters(Name(name.as_bytes()));
    }
    // Issue 275 — apply the colour-alpha ExtGState (`/ca` + `/CA`) when
    // the fill colour carries `a < 255`. Opaque colours (`a == 255`)
    // short-circuit inside [`opacity_gs_for_alpha`] so the PDF emit path
    // stays byte-identical to the pre-Issue-275 baseline for every
    // fixture that doesn't use `rgba()` / `#rrggbbaa`. The ExtGState
    // applies to the fill paint that follows it inside the same `q`/`Q`
    // envelope; the Issue 199 box-level opacity envelope (when present
    // around the same fragment) composes multiplicatively because the
    // PDF graphics-state model treats nested `/ca` values as a product.
    let alpha_byte = color.alpha_u8();
    if alpha_byte < 255 {
        let alpha_f = f32::from(alpha_byte) / 255.0;
        if let Some(gs_idx) = opacity_gs_for_alpha(alpha_f, overprint_pool) {
            let name = overprint_gs_name(gs_idx);
            content.set_parameters(Name(name.as_bytes()));
        }
    }
    if let Some(spot) = &r.spot {
        // Spot-colour backgrounds always emit `/CS_<name> scn` — the
        // typed-`Color` fallback path is bypassed (Issue 76 baseline).
        set_fill_spot(content, spot);
    } else {
        // Issue 97 — typed-`Color` dispatch. Reuses the Issue 96
        // helper instead of duplicating the dispatch logic.
        set_fill_for_intent_color(
            color,
            intent,
            policy,
            /* is_text = */ false,
            icc_registry,
            content,
        );
    }
    // When the originating box has a non-zero `border-radius`, swap
    // the plain `re f` for a traced rounded-rect path (`m` / `l` /
    // `c` / `h` / `f`) so `background-color` paints with rounded
    // corners that match the box's silhouette. Empty radii preserve
    // the pre-Issue baseline `re f` byte sequence — the WASM-parity
    // SHA-256 contract holds for every fixture without a
    // `border-radius`.
    if r.radii.any_rounded() {
        trace_rounded_rect_fill(content, r.x, pdf_y, r.w, r.h, r.radii);
    } else {
        content.rect(r.x, pdf_y, r.w, r.h);
        content.fill_nonzero();
    }
    content.restore_state();
}

/// Issue 229 — trace the `clip-path: inset(...)` boundary path. The
/// path is a rect when `radii` is `None` (or all corners are zero)
/// and a rounded rect otherwise. Coordinates are PDF y-up post-flip;
/// the caller follows up with `W` / `W*` + `n` to install the clip.
fn trace_clip_inset_path(
    content: &mut Content,
    x: f32,
    pdf_y: f32,
    w: f32,
    h: f32,
    radii: Option<BorderRadii>,
) {
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    let Some(r) = radii else {
        content.rect(x, pdf_y, w, h);
        return;
    };
    // GH issue #30 — the same traversal `trace_rounded_rect_fill` uses,
    // now literally the same code: this stops before the paint operator
    // so the caller can install the path as a clip instead.
    otisk_layout::path::trace_rounded_rect(
        &mut ContentSink(content),
        pdf_rounded_rect(x, pdf_y, w, h, r),
    );
}

/// GH issue #30 — adapt `pdf_writer::Content` to the shared
/// [`otisk_layout::path::PathSink`]. The operators map one-to-one onto
/// PDF's `m` / `l` / `c` / `h`.
struct ContentSink<'a>(&'a mut Content);

impl otisk_layout::path::PathSink for ContentSink<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.move_to(x, y);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.0.line_to(x, y);
    }
    fn cubic_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x3: f32, y3: f32) {
        self.0.cubic_to(x1, y1, x2, y2, x3, y3);
    }
    fn close(&mut self) {
        self.0.close_path();
    }
}

/// Build the shared tracer's rectangle from the emitter's
/// already-y-flipped `(x, pdf_y, w, h)`: PDF user space is y-up, so the
/// *visual* top edge is the larger `y`.
fn pdf_rounded_rect(
    x: f32,
    pdf_y: f32,
    w: f32,
    h: f32,
    radii: BorderRadii,
) -> otisk_layout::path::RoundedRect {
    otisk_layout::path::RoundedRect {
        left: x,
        right: x + w,
        top: pdf_y + h,
        bottom: pdf_y,
        radii,
        axis: otisk_layout::path::YAxis::Up,
    }
}

/// Issue 229 — emit a `clip-path: polygon(...)` subpath. Points are in
/// engine y-down page space; the page height flips each y onto PDF
/// y-up. The caller follows up with `W` / `W*` + `n`.
fn emit_clip_polygon(content: &mut Content, points: &[(f32, f32)], page_height: f32) {
    if points.len() < 3 {
        return;
    }
    let (x0, y0) = points[0];
    content.move_to(x0, page_height - y0);
    for &(px, py) in points.iter().skip(1) {
        content.line_to(px, page_height - py);
    }
    content.close_path();
}

/// Trace + fill a rounded-rect path with the same `m` / `l` / `c` /
/// `h` / `f` operator sequence the [`emit_shadow`] sharp path uses
/// (see [`BEZIER_CIRCLE_K`] for the quarter-arc Bézier magic
/// constant). `(x, pdf_y, w, h)` is the **already-y-flipped** PDF
/// rectangle — the caller (`emit_rect`) does the engine y-down to
/// PDF y-up conversion via `page_height - y - h`.
///
/// Per-corner radii are assumed to be `clamp_radii_to_box`-clamped
/// at the page-assembly seam (CSS Backgrounds 3 §5.5); the function
/// trusts that and doesn't re-clamp. Corners with `is_rounded()`
/// `false` degenerate to straight lines so a partially-rounded box
/// (e.g. `border-top-left-radius: 8pt` alone) renders correctly.
fn trace_rounded_rect_fill(
    content: &mut Content,
    x: f32,
    pdf_y: f32,
    w: f32,
    h: f32,
    radii: BorderRadii,
) {
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    otisk_layout::path::trace_rounded_rect(
        &mut ContentSink(content),
        pdf_rounded_rect(x, pdf_y, w, h, radii),
    );
    content.fill_nonzero();
}

/// Issue 76 — emit `/CS_<name> cs` + `<tint> scn` for one
/// [`otisk_page::fragment::SpotPaint`]. The PDF emit pass registers
/// the `/Separation` array in the page's `/Resources /ColorSpace`
/// dictionary keyed on `CS_<name>`; this content-stream pair
/// selects it and sets the tint.
fn set_fill_spot(content: &mut Content, spot: &otisk_page::fragment::SpotPaint) {
    let cs_name = format!("CS_{}", spot.name);
    content.set_fill_color_space(pdf_writer::types::ColorSpaceOperand::Named(Name(
        cs_name.as_bytes(),
    )));
    content.set_fill_color([spot.tint]);
}

/// Stroke variant of [`set_fill_spot`]. Used by future stroke-side
/// spot paths; kept symmetric with [`set_fill_spot`] so the call
/// surface mirrors the existing `set_fill_for_intent` /
/// `set_stroke_for_intent` pair.
#[allow(dead_code)]
fn set_stroke_spot(content: &mut Content, spot: &otisk_page::fragment::SpotPaint) {
    let cs_name = format!("CS_{}", spot.name);
    content.set_stroke_color_space(pdf_writer::types::ColorSpaceOperand::Named(Name(
        cs_name.as_bytes(),
    )));
    content.set_stroke_color([spot.tint]);
}

/// Issue 74 — dispatch a fill colour through the configured
/// [`OutputIntent`]. For [`OutputIntent::Srgb`] this writes `r g b rg`
/// (byte-identical to the Phase 1+ path); for the CMYK intents it
/// converts the sRGB triple to CMYK via the naïve GCR formula and writes
/// `c m y k k`.
///
/// The GCR formula is the inverse of [`otisk_style::css::value::Color::to_rgb_fallback`]:
///
/// ```text
/// K = 1 - max(R, G, B)
/// C = (1 - R - K) / (1 - K)   (or 0 when K == 1)
/// M = (1 - G - K) / (1 - K)
/// Y = (1 - B - K) / (1 - K)
/// ```
///
/// All `f32` arithmetic with no FMA / intrinsic, so two calls with the
/// same input produce bit-identical PDF bytes across native + WASM. The
/// `to_milli` rounding to 0.001 precision pins the textual form of the
/// emitted CMYK numerals; without it `ryu` would print full-precision
/// floats and the byte-identity contract would survive only on systems
/// with identical FMA behaviour.
///
/// Issue 75 — pure-black-bypass for the CMYK path. When the source
/// colour is pure black (`r == 0 && g == 0 && b == 0` within
/// ±1/255 tolerance) the emitter writes the literal `0 0 0 1 k` four-
/// component operator regardless of which CMYK profile is in scope.
/// Text fragments (`is_text == true`) always take this bypass; non-
/// text fragments take it only when `policy` is [`BlackPolicy::True`]
/// (the initial value). [`BlackPolicy::Rich`] on a non-text fragment
/// keeps the ICC-equivalent (naïve GCR) path so designers who want the
/// chromatically-accurate "rich black" CMYK can opt in.
// Issue 98 — the legacy `Rgb`-typed fill dispatcher is no longer
// reachable from the emit path; every fill call now goes through the
// typed-`Color` helper `set_fill_for_intent_color`. The function is
// kept as the documented reference shape for the new helper (the new
// helper's table mirrors this body exactly) and to pin the GCR /
// pure-black-bypass semantics in one spot.
#[allow(dead_code)]
fn set_fill_for_intent(
    content: &mut Content,
    color: Rgb,
    intent: OutputIntent,
    policy: BlackPolicy,
    is_text: bool,
) {
    if intent.is_cmyk() {
        if pure_black_bypass_applies(color, policy, is_text) {
            // Literal `0 0 0 1 k` — pure-K black, no ink on the C/M/Y
            // plates. Avoids the four-plate misregistration ghosting
            // ICC-converted sRGB-black would introduce.
            content.set_fill_cmyk(0.0, 0.0, 0.0, 1.0);
        } else {
            let (c, m, y, k) = rgb_to_cmyk_naive(color);
            content.set_fill_cmyk(c, m, y, k);
        }
    } else {
        let (rf, gf, bf) = rgb_to_unit(color);
        content.set_fill_rgb(rf, gf, bf);
    }
}

/// Issue 96 — typed-`Color` fill dispatcher (closes DEVIATIONS 73.A +
/// 74.A). Replaces the Phase 4 `set_fill_for_intent` call chain at the
/// glyph-emit boundary so `cmyk(...)` / `device-cmyk(...)` /
/// `color(--name …)` declarations survive end-to-end down to the PDF
/// content stream instead of being collapsed to sRGB at the cascade
/// boundary.
///
/// Dispatch table (matches Issue 96 §Scope):
///
/// | source                              | CMYK intent                              | sRGB intent                                  |
/// |-------------------------------------|------------------------------------------|----------------------------------------------|
/// | `Color::Rgb`                        | ICC convert sRGB → output CMYK (`k`)     | `rg` verbatim                                |
/// | `Color::Cmyk { Managed }`           | ICC convert source → output CMYK (`k`)   | ICC convert source CMYK → sRGB (`rg`)        |
/// | `Color::Cmyk { Device }`            | verbatim `k` (NO ICC transform)          | naïve `(1-c)(1-k)` fallback + warning        |
/// | `Color::Named` (registered)         | resolved into the named profile's space, then routed as above                          |
/// | `Color::Named` (missing) / `Spot`   | recurse on declared fallback                                                            |
///
/// Pure-black bypass (Issue 75) — text fragments always emit the
/// literal `0 0 0 1 k` under a CMYK intent when the source is exactly
/// pure black (`Color::Rgb(0,0,0)` or `Color::Cmyk { c=m=y=0, k=1 }`),
/// avoiding the four-plate misregistration ghosting on small text.
///
/// `registry` is `Some` when the pipeline has built an
/// [`otisk_color::IccProfileRegistry`] (the standard path); `None`
/// fall-through is supported for the tiny set of legacy call sites
/// that haven't adopted the registry yet — they go through the naïve
/// pre-Issue-73 inversion.
// Issue 124 — promoted to `pub(crate)` so the `pdf::emit` page-
// background prepend can route a typed `Color` through the same
// dispatcher used at the glyph / rect / shadow seams.
pub(crate) fn set_fill_for_intent_color(
    color: &Color,
    intent: OutputIntent,
    policy: BlackPolicy,
    is_text: bool,
    registry: Option<&otisk_color::IccProfileRegistry>,
    content: &mut Content,
) {
    // `Color::Named` is resolved against the registry first so the
    // dispatch table below sees a concrete Rgb / Cmyk / Spot variant.
    // Missing profile names recurse on the declared fallback —
    // `resolve_named_against` handles that loop.
    let resolved: Color = match (color, registry) {
        (Color::Named { .. }, Some(reg)) => color.resolve_named_against(reg.profiles_view()),
        _ => color.clone(),
    };

    // Pure-black bypass (Issue 75, widened in Issue 96): both
    // `Color::Rgb(0,0,0)` and `Color::Cmyk { c=m=y=0, k≈1, Managed }`
    // count as pure-K black. Device CMYK doesn't take the bypass —
    // the author opted out of profile-managed conversion.
    if intent.is_cmyk() && pure_black_bypass_color_applies(&resolved, policy, is_text) {
        content.set_fill_cmyk(0.0, 0.0, 0.0, 1.0);
        return;
    }

    match (&resolved, intent.is_cmyk()) {
        // ---------- `Color::Rgb` ----------
        (Color::Rgb(rgb), false) => {
            // sRGB intent — existing fast path. `rg` verbatim.
            let (rf, gf, bf) = rgb_to_unit(*rgb);
            content.set_fill_rgb(rf, gf, bf);
        }
        (Color::Rgb(rgb), true) => {
            // CMYK intent — ICC convert sRGB → output CMYK. Use the
            // registry's transform when available; fall back to the
            // naïve GCR otherwise (matches the pre-Issue-96 path
            // exactly so WASM-parity baselines stay byte-identical).
            if let Some(reg) = registry {
                let converted = otisk_color::convert_color(
                    &Color::Rgb(*rgb),
                    otisk_color::ColorSpaceKind::Cmyk,
                    reg,
                );
                if let Color::Cmyk { c, m, y, k, .. } = converted {
                    content.set_fill_cmyk(c, m, y, k);
                    return;
                }
            }
            let (c, m, y, k) = rgb_to_cmyk_naive(*rgb);
            content.set_fill_cmyk(c, m, y, k);
        }

        // ---------- `Color::Cmyk { Managed }` ----------
        (
            Color::Cmyk {
                c,
                m,
                y,
                k,
                mode: CmykMode::Managed,
            },
            true,
        ) => {
            // Managed CMYK + CMYK intent — identity walk through the
            // configured output profile (no sRGB round-trip). The
            // convert_color helper preserves the four components
            // verbatim when the source profile equals the destination
            // (current Phase 4 assumption — DEVIATION 73.A acceptable
            // residual: cross-CMYK device-link transforms are Phase 5).
            content.set_fill_cmyk(*c, *m, *y, *k);
        }
        (
            Color::Cmyk {
                c,
                m,
                y,
                k,
                mode: CmykMode::Managed,
            },
            false,
        ) => {
            // Managed CMYK + sRGB intent — ICC convert source CMYK → sRGB
            // via the configured CMYK profile.
            if let Some(reg) = registry {
                let converted = otisk_color::convert_color(
                    &Color::Cmyk {
                        c: *c,
                        m: *m,
                        y: *y,
                        k: *k,
                        mode: CmykMode::Managed,
                    },
                    otisk_color::ColorSpaceKind::Rgb,
                    reg,
                );
                if let Color::Rgb(rgb) = converted {
                    let (rf, gf, bf) = rgb_to_unit(rgb);
                    content.set_fill_rgb(rf, gf, bf);
                    return;
                }
            }
            // No registry — naïve GCR-inverse fallback.
            let rgb = Color::Cmyk {
                c: *c,
                m: *m,
                y: *y,
                k: *k,
                mode: CmykMode::Managed,
            }
            .to_rgb_fallback();
            let (rf, gf, bf) = rgb_to_unit(rgb);
            content.set_fill_rgb(rf, gf, bf);
        }

        // ---------- `Color::Cmyk { Device }` ----------
        (
            Color::Cmyk {
                c,
                m,
                y,
                k,
                mode: CmykMode::Device,
            },
            true,
        ) => {
            // Device CMYK + CMYK intent — pass through verbatim. The
            // author wrote `device-cmyk(...)` to opt out of profile
            // management; emit the literal `c m y k k` operator.
            content.set_fill_cmyk(*c, *m, *y, *k);
        }
        (
            Color::Cmyk {
                c,
                m,
                y,
                k,
                mode: CmykMode::Device,
            },
            false,
        ) => {
            // Device CMYK + sRGB intent — naïve `(1-c)·(1-k)` fallback
            // + a one-shot warning. The author asked for verbatim CMYK;
            // we have no profile to convert against, so we apply the
            // unmanaged inverse so something is rendered. DiagCode-style
            // surface is the eprintln; Issue 99 may upgrade this to a
            // typed Diagnostic.
            warn_device_cmyk_in_srgb_intent_once();
            let (r, g, b) = otisk_color::naive_cmyk_to_rgb(*c, *m, *y, *k);
            content.set_fill_rgb(r, g, b);
        }

        // ---------- `Color::Named` (unresolved by the registry above) ----------
        // After `resolve_named_against` we should never see a `Named`
        // here unless the registry is `None` and the bare lookup
        // failed. Recurse on the declared fallback to keep the
        // dispatch total.
        (Color::Named { fallback, .. }, _) => {
            set_fill_for_intent_color(fallback, intent, policy, is_text, registry, content);
        }

        // ---------- `Color::Spot` ----------
        // Issue 96 keeps spot-colour fill on the cascade-resolved
        // fallback path (the dedicated `/Separation` emit lives in
        // the rect / spot side-channel, not on the typed-Color seam).
        (Color::Spot { fallback, .. }, _) => {
            set_fill_for_intent_color(fallback, intent, policy, is_text, registry, content);
        }
        // ---------- `Color::CurrentColor` (parse-time sentinel — leaked) ----------
        // Issue 99 — unreachable in well-formed code; the cascade
        // resolves CurrentColor before emit. Defensive fall-through to
        // sRGB black under the active intent so the dispatch stays
        // total. Mirrors the to_rgb_fallback safety net but here we go
        // straight to the right emit operator for `intent`.
        (Color::CurrentColor, _) => {
            set_fill_for_intent_color(
                &Color::Rgb(Rgb::new(0, 0, 0)),
                intent,
                policy,
                is_text,
                registry,
                content,
            );
        }
        // ---------- `Color::Mix` (parse-time call — leaked) ----------
        // Issue 99 — unreachable in well-formed code; the cascade
        // resolves Mix at apply time via `otisk_color::mix::mix_colors`.
        // Defensive fall-through: evaluate the mix here against the
        // registry (or a default if none was threaded) and recurse on
        // the result.
        (
            Color::Mix {
                space,
                a,
                b,
                ratio_a,
                alpha_scale,
            },
            _,
        ) => {
            let resolved_space = otisk_color::mix::InterpolationSpace::from_keyword(space)
                .unwrap_or(otisk_color::mix::InterpolationSpace::Srgb);
            let owned_default;
            let reg = match registry {
                Some(reg) => reg,
                None => {
                    owned_default = otisk_color::IccProfileRegistry::default();
                    &owned_default
                }
            };
            let mixed =
                otisk_color::mix::mix_colors(a, b, resolved_space, *ratio_a, *alpha_scale, reg);
            set_fill_for_intent_color(&mixed, intent, policy, is_text, registry, content);
        }
    }
}

/// Issue 96 — typed-`Color` extension of the Issue-75 pure-black
/// bypass. Pure black in CMYK output is one of:
///
/// * `Color::Rgb { r: 0, g: 0, b: 0 }` — the Phase 1 form.
/// * `Color::Cmyk { c: 0, m: 0, y: 0, k: ≈1, mode: Managed }` — the
///   widened CMYK form. `Device` CMYK never takes the bypass: the
///   author opted out of profile management, so we honour the literal
///   `k` value verbatim.
fn pure_black_bypass_color_applies(color: &Color, policy: BlackPolicy, is_text: bool) -> bool {
    let is_pure_black = match color {
        Color::Rgb(rgb) => rgb.r == 0 && rgb.g == 0 && rgb.b == 0,
        Color::Cmyk {
            c,
            m,
            y,
            k,
            mode: CmykMode::Managed,
        } => *c == 0.0 && *m == 0.0 && *y == 0.0 && (*k - 1.0).abs() < 1e-6,
        // Device CMYK never takes the bypass — opt-out per the spec table.
        Color::Cmyk {
            mode: CmykMode::Device,
            ..
        } => false,
        Color::Named { fallback, .. } | Color::Spot { fallback, .. } => {
            // Recurse onto the declared fallback so a fallback that is
            // itself pure black still triggers the bypass.
            return pure_black_bypass_color_applies(fallback, policy, is_text);
        }
        // Issue 99 — parse-time sentinel. Unreachable in well-formed
        // code (the cascade resolves CurrentColor before emit); treat
        // as "not pure black" for the defensive fall-through.
        Color::CurrentColor => false,
        // Issue 99 — `color-mix(...)` should have been resolved at
        // cascade-apply time. The defensive fall-through never
        // triggers the bypass; the typed-Color dispatcher recurses
        // separately if needed.
        Color::Mix { .. } => false,
    };
    if !is_pure_black {
        return false;
    }
    is_text || matches!(policy, BlackPolicy::True)
}

/// One-shot guard for the `device-cmyk(...)` + sRGB intent warning. The
/// surface is intentionally noisy on first occurrence so the developer
/// notices the mismatch, then quiet across the rest of the render.
fn warn_device_cmyk_in_srgb_intent_once() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static WARNED: AtomicBool = AtomicBool::new(false);
    if !WARNED.swap(true, Ordering::Relaxed) {
        eprintln!(
            "otisk: device-cmyk(...) declared under an sRGB OutputIntent — \
             falling back to naïve `(1-c)·(1-k)` inversion. Author lost the \
             profile-managed channel by opting into `device-cmyk(...)`. To \
             preserve verbatim CMYK output, render with \
             `ColorProfile::Fogra39` / `SwopV2`."
        );
    }
}

/// Stroke variant of [`set_fill_for_intent`]. Emits `R G B RG` for sRGB
/// and `C M Y K K` (uppercase = stroke) for CMYK output. Honours the
/// same pure-black-bypass policy as the fill path (Issue 75).
///
/// Issue 98 — no longer reachable from the emit path; every stroke
/// goes through the typed-`Color` helper
/// [`set_stroke_for_intent_color`]. Kept as the reference shape for
/// the new helper.
#[allow(dead_code)]
fn set_stroke_for_intent(
    content: &mut Content,
    color: Rgb,
    intent: OutputIntent,
    policy: BlackPolicy,
    is_text: bool,
) {
    if intent.is_cmyk() {
        if pure_black_bypass_applies(color, policy, is_text) {
            content.set_stroke_cmyk(0.0, 0.0, 0.0, 1.0);
        } else {
            let (c, m, y, k) = rgb_to_cmyk_naive(color);
            content.set_stroke_cmyk(c, m, y, k);
        }
    } else {
        let (rf, gf, bf) = rgb_to_unit(color);
        content.set_stroke_rgb(rf, gf, bf);
    }
}

/// Issue 98 (closes DEVIATIONS 73.C) — typed-`Color` stroke dispatcher.
/// Mirror of [`set_fill_for_intent_color`] but emits the uppercase
/// stroke operators (`RG` / `K`) instead of the lowercase fill
/// operators (`rg` / `k`).
///
/// Dispatch table — identical to the fill helper (each row maps the
/// source variant + intent to one stroke operator):
///
/// | source                              | CMYK intent                                | sRGB intent                                  |
/// |-------------------------------------|--------------------------------------------|----------------------------------------------|
/// | `Color::Rgb`                        | ICC convert sRGB → output CMYK (`K`)       | `RG` verbatim                                |
/// | `Color::Cmyk { Managed }`           | identity (`K` verbatim, no sRGB round-trip)| ICC reverse source CMYK → sRGB (`RG`)        |
/// | `Color::Cmyk { Device }`            | verbatim `K` (NO ICC transform)            | naïve `(1-c)(1-k)` fallback + warning        |
/// | `Color::Named` (registered)         | resolved into the named profile's space, then routed as above                          |
/// | `Color::Named` (missing) / `Spot`   | recurse on declared fallback                                                            |
///
/// Acceptance: `border: 2pt solid cmyk(0.5, 0.5, 0.5, 1.0)` under a
/// CMYK intent emits the literal `0.5 0.5 0.5 1 K` stroke operator —
/// no double conversion. Verified by `tests/cmyk_border_shadow.rs`.
///
/// Pure-black bypass (Issue 75) applies on the stroke path too — text
/// strokes always emit `0 0 0 1 K`; non-text strokes take the bypass
/// only under `BlackPolicy::True`. Borders pass `is_text = false`.
fn set_stroke_for_intent_color(
    color: &Color,
    intent: OutputIntent,
    policy: BlackPolicy,
    is_text: bool,
    registry: Option<&otisk_color::IccProfileRegistry>,
    content: &mut Content,
) {
    // Resolve `Color::Named` against the registry up front so the
    // dispatch table sees a concrete Rgb / Cmyk / Spot variant.
    let resolved: Color = match (color, registry) {
        (Color::Named { .. }, Some(reg)) => color.resolve_named_against(reg.profiles_view()),
        _ => color.clone(),
    };

    // Pure-black bypass (Issue 75, widened in Issue 96): both
    // `Color::Rgb(0,0,0)` and `Color::Cmyk { c=m=y=0, k≈1, Managed }`
    // count as pure-K black. Device CMYK doesn't take the bypass —
    // the author opted out of profile-managed conversion.
    if intent.is_cmyk() && pure_black_bypass_color_applies(&resolved, policy, is_text) {
        content.set_stroke_cmyk(0.0, 0.0, 0.0, 1.0);
        return;
    }

    match (&resolved, intent.is_cmyk()) {
        // ---------- `Color::Rgb` ----------
        (Color::Rgb(rgb), false) => {
            let (rf, gf, bf) = rgb_to_unit(*rgb);
            content.set_stroke_rgb(rf, gf, bf);
        }
        (Color::Rgb(rgb), true) => {
            if let Some(reg) = registry {
                let converted = otisk_color::convert_color(
                    &Color::Rgb(*rgb),
                    otisk_color::ColorSpaceKind::Cmyk,
                    reg,
                );
                if let Color::Cmyk { c, m, y, k, .. } = converted {
                    content.set_stroke_cmyk(c, m, y, k);
                    return;
                }
            }
            let (c, m, y, k) = rgb_to_cmyk_naive(*rgb);
            content.set_stroke_cmyk(c, m, y, k);
        }

        // ---------- `Color::Cmyk { Managed }` ----------
        (
            Color::Cmyk {
                c,
                m,
                y,
                k,
                mode: CmykMode::Managed,
            },
            true,
        ) => {
            // Managed CMYK + CMYK intent — identity (no sRGB round-trip).
            // The four components survive verbatim into the stroke
            // operator. This is the Issue 98 headline acceptance bullet
            // for `border-color`.
            content.set_stroke_cmyk(*c, *m, *y, *k);
        }
        (
            Color::Cmyk {
                c,
                m,
                y,
                k,
                mode: CmykMode::Managed,
            },
            false,
        ) => {
            if let Some(reg) = registry {
                let converted = otisk_color::convert_color(
                    &Color::Cmyk {
                        c: *c,
                        m: *m,
                        y: *y,
                        k: *k,
                        mode: CmykMode::Managed,
                    },
                    otisk_color::ColorSpaceKind::Rgb,
                    reg,
                );
                if let Color::Rgb(rgb) = converted {
                    let (rf, gf, bf) = rgb_to_unit(rgb);
                    content.set_stroke_rgb(rf, gf, bf);
                    return;
                }
            }
            let rgb = Color::Cmyk {
                c: *c,
                m: *m,
                y: *y,
                k: *k,
                mode: CmykMode::Managed,
            }
            .to_rgb_fallback();
            let (rf, gf, bf) = rgb_to_unit(rgb);
            content.set_stroke_rgb(rf, gf, bf);
        }

        // ---------- `Color::Cmyk { Device }` ----------
        (
            Color::Cmyk {
                c,
                m,
                y,
                k,
                mode: CmykMode::Device,
            },
            true,
        ) => {
            // Device CMYK + CMYK intent — pass through verbatim.
            content.set_stroke_cmyk(*c, *m, *y, *k);
        }
        (
            Color::Cmyk {
                c,
                m,
                y,
                k,
                mode: CmykMode::Device,
            },
            false,
        ) => {
            warn_device_cmyk_in_srgb_intent_once();
            let (r, g, b) = otisk_color::naive_cmyk_to_rgb(*c, *m, *y, *k);
            content.set_stroke_rgb(r, g, b);
        }

        // ---------- `Color::Named` (unresolved by the registry above) ----------
        (Color::Named { fallback, .. }, _) => {
            set_stroke_for_intent_color(fallback, intent, policy, is_text, registry, content);
        }

        // ---------- `Color::Spot` ----------
        // Issue 98 keeps spot-colour stroke on the cascade-resolved
        // fallback path (a dedicated `/Separation` stroke seam is not
        // wired today — `set_stroke_spot` exists but isn't reachable
        // through the typed-Color path; the spot border surface is a
        // Phase 6 follow-up).
        (Color::Spot { fallback, .. }, _) => {
            set_stroke_for_intent_color(fallback, intent, policy, is_text, registry, content);
        }
        // ---------- `Color::CurrentColor` (parse-time sentinel — leaked) ----------
        // Issue 99 — defensive fall-through; the cascade should have
        // resolved this. Same safety-net approach as the fill helper.
        (Color::CurrentColor, _) => {
            set_stroke_for_intent_color(
                &Color::Rgb(Rgb::new(0, 0, 0)),
                intent,
                policy,
                is_text,
                registry,
                content,
            );
        }
        // ---------- `Color::Mix` (parse-time call — leaked) ----------
        // Issue 99 — same defensive evaluator as the fill path.
        (
            Color::Mix {
                space,
                a,
                b,
                ratio_a,
                alpha_scale,
            },
            _,
        ) => {
            let resolved_space = otisk_color::mix::InterpolationSpace::from_keyword(space)
                .unwrap_or(otisk_color::mix::InterpolationSpace::Srgb);
            let owned_default;
            let reg = match registry {
                Some(reg) => reg,
                None => {
                    owned_default = otisk_color::IccProfileRegistry::default();
                    &owned_default
                }
            };
            let mixed =
                otisk_color::mix::mix_colors(a, b, resolved_space, *ratio_a, *alpha_scale, reg);
            set_stroke_for_intent_color(&mixed, intent, policy, is_text, registry, content);
        }
    }
}

/// Issue 75 — decide whether to bypass the ICC transform for a given
/// `(color, policy, is_text)` triple.
///
/// Returns `true` when the source colour is pure black (`r == g == b ==
/// 0`) **and** at least one of the following holds:
///
/// * `is_text == true` — text glyphs always take the bypass to avoid
///   the four-plate-misregistration ghosting on small black text.
/// * `policy == BlackPolicy::True` — the default policy applies the
///   bypass to every fragment.
///
/// Returns `false` otherwise — non-pure-black colours always take the
/// ICC path; pure-black non-text fragments take the ICC path only when
/// the author opted in to "rich black" via
/// `-gs-print-color-black-policy: rich`.
///
/// The check uses an exact integer compare (`r == 0 && g == 0 && b ==
/// 0`) rather than the ±1/255 tolerance the issue brief mentions —
/// the page-fragment carrier already stores sRGB bytes (`u8`), and the
/// cascade collapses `color: black` / `rgb(0, 0, 0)` to exactly
/// `Rgb { r: 0, g: 0, b: 0 }`. The ±1/255 form only matters when the
/// source travels through a CMYK → sRGB round-trip whose drift lands
/// on `(1, 1, 1)` or similar; that path is Phase 6 territory and the
/// exact-zero check is the right semantics for Phase 4.
// Issue 98 — companion of the legacy `set_fill_for_intent` /
// `set_stroke_for_intent` pair (which are themselves now
// `#[allow(dead_code)]`). The typed-`Color` widened bypass lives in
// `pure_black_bypass_color_applies` and is what the active emit path
// consults.
#[allow(dead_code)]
fn pure_black_bypass_applies(color: Rgb, policy: BlackPolicy, is_text: bool) -> bool {
    let is_pure_black = color.r == 0 && color.g == 0 && color.b == 0;
    if !is_pure_black {
        return false;
    }
    is_text || matches!(policy, BlackPolicy::True)
}

/// Issue 74 — naïve sRGB → CMYK conversion (GCR). The same formula the
/// Phase 0 colour-spike used and the inverse of
/// [`otisk_style::css::value::Color::to_rgb_fallback`]. Pure `f32` and
/// determinism-safe; results are rounded to 0.001 precision so the
/// emitted PDF byte stream is platform-independent.
fn rgb_to_cmyk_naive(color: Rgb) -> (f32, f32, f32, f32) {
    let r = f32::from(color.r) / 255.0;
    let g = f32::from(color.g) / 255.0;
    let b = f32::from(color.b) / 255.0;
    // Canonical EMIT-tier policy: exact `k >= 1.0` pure-black guard +
    // 0.001 rounding (which also clamps) on all four channels. Owned by
    // `otisk_color::naive_rgb_to_cmyk_pdf`; this site's historical policy
    // is exactly it, so this is pure delegation with zero byte change.
    otisk_color::naive_rgb_to_cmyk_pdf(r, g, b)
}

/// Emit the four border edges.
///
/// Square corners (every radius zero) — Issue 379. Continuous styles
/// (`solid` / `double` / `groove` / `ridge` / `inset` / `outset`) paint
/// each side as a **filled trapezoid** between the outer border-box
/// rectangle and the inner padding-box rectangle, with the two end
/// edges following the corner *miter diagonal* (outer corner → inner
/// corner). This gives exact corner coverage — the pre-Issue-379
/// centre-line butt-cap strokes shared corner endpoints and left a
/// `(w/2)²` unpainted notch at every outer corner while double-painting
/// the inner corner (which darkened semi-opaque borders). One fill per
/// edge keeps per-side colours working; the border now lies fully
/// *inside* the border box, matching CSS (the old centre-line stroke
/// painted half the width outside the box).
///
/// Dashed / dotted keep the stroke approach (the dash pattern needs a
/// real stroke), but each segment now runs corner-to-corner along the
/// **outer** rectangle extents (not the centre-line corner points) so
/// the pattern reaches the corners without a hole — the small corner
/// overlap is what browsers ship for dashed borders.
///
/// Alpha < 1: when all visible continuous edges share one colour the
/// four trapezoids fill as a **single even-odd path** (outer rect minus
/// inner rect), so the translucent border composites once instead of
/// four overlapping corner double-composites. Per-side translucent
/// colours fall back to per-edge fills (edge-boundary compositing is
/// documented in DEVIATIONS.md).
///
/// Rounded corners (any radius positive) switch to a **single**
/// rounded-rect path traced with `m`/`l`/`c` operators along the centre
/// line of the border (offset inward by `width/2`). That path still
/// collapses per-side styles to the first visible edge — a documented
/// deviation (DEVIATIONS.md); a diagnostic fires when per-side
/// colours/widths differ with a positive radius.
// Issue 98 — `icc_registry` widens the parameter list so the typed-
// `Color` stroke dispatcher reaches every border emit path (solid /
// dashed / dotted / double straight + the rounded variants).
#[allow(clippy::too_many_arguments)]
fn emit_border(
    content: &mut Content,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    edges: &BorderEdges,
    radii: BorderRadii,
    page_height: f32,
    intent: OutputIntent,
    policy: BlackPolicy,
    icc_registry: Option<&otisk_color::IccProfileRegistry>,
    overprint_pool: &mut Vec<OverprintGState>,
) {
    if radii.any_rounded() {
        emit_rounded_border(
            content,
            x,
            y,
            w,
            h,
            edges,
            radii,
            page_height,
            intent,
            policy,
            icc_registry,
            overprint_pool,
        );
        return;
    }
    // Issue 379 — square-corner path. Continuous styles fill mitered
    // trapezoids (exact corner coverage); dashed/dotted keep strokes.
    emit_square_border(
        content,
        x,
        y,
        w,
        h,
        edges,
        page_height,
        intent,
        policy,
        icc_registry,
        overprint_pool,
    );
}

/// `true` when an edge style paints a *continuous* fill (Issue 379
/// trapezoid path): solid / double / groove / ridge / inset / outset.
/// Dashed and dotted are the only stroke-pattern styles, so they keep
/// the stroke emit. `None` / `Hidden` never reach here (filtered by
/// [`BorderEdge::is_visible`]).
fn is_continuous_style(style: BorderStyle) -> bool {
    !matches!(style, BorderStyle::Dashed | BorderStyle::Dotted)
}

/// Issue 379 — emit a square-corner (radius == 0) border.
///
/// Continuous-style edges (solid/double/…) paint as filled trapezoids
/// between the outer border-box rect and the inner padding-box rect,
/// the end edges running along the corner miter diagonal so corners are
/// covered exactly with no notch and no inner double-paint. Dashed /
/// dotted keep the stroke emit but extend corner-to-corner along the
/// outer rectangle so dashes reach the corners.
#[allow(clippy::too_many_arguments)]
fn emit_square_border(
    content: &mut Content,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    edges: &BorderEdges,
    page_height: f32,
    intent: OutputIntent,
    policy: BlackPolicy,
    icc_registry: Option<&otisk_color::IccProfileRegistry>,
    overprint_pool: &mut Vec<OverprintGState>,
) {
    // Outer border-box rectangle in PDF (y-up) space.
    let left_x = x;
    let right_x = x + w;
    let top_y = page_height - y;
    let bot_y = page_height - (y + h);
    // Inner padding-box rectangle: each side inset by its own edge width
    // (zero-width / invisible edges leave that side flush with the outer
    // rect, so the adjacent trapezoid degenerates to a rectangle).
    let inner_left = left_x + visible_width(&edges.left);
    let inner_right = right_x - visible_width(&edges.right);
    let inner_top = top_y - visible_width(&edges.top);
    let inner_bot = bot_y + visible_width(&edges.bottom);

    // Alpha-grouping fast path — Issue 379 task 3. When every visible
    // continuous edge shares one translucent colour we fill the whole
    // ring as a single even-odd path (outer rect minus inner rect) under
    // one `/ca` ExtGState, so the border composites once instead of four
    // overlapping corner double-composites that darken the result.
    if let Some(color) = uniform_translucent_continuous_color(edges) {
        let alpha_byte = color.alpha_u8();
        content.save_state();
        if let Some(gs_idx) = opacity_gs_for_alpha(f32::from(alpha_byte) / 255.0, overprint_pool) {
            let name = overprint_gs_name(gs_idx);
            content.set_parameters(Name(name.as_bytes()));
        }
        set_fill_for_intent_color(color, intent, policy, false, icc_registry, content);
        // Outer rectangle (clockwise) then inner rectangle (clockwise);
        // even-odd leaves the ring between them painted.
        content.move_to(left_x, top_y);
        content.line_to(right_x, top_y);
        content.line_to(right_x, bot_y);
        content.line_to(left_x, bot_y);
        content.close_path();
        content.move_to(inner_left, inner_top);
        content.line_to(inner_right, inner_top);
        content.line_to(inner_right, inner_bot);
        content.line_to(inner_left, inner_bot);
        content.close_path();
        content.fill_even_odd();
        content.restore_state();
        return;
    }

    // Top edge.
    if edges.top.is_visible() {
        if is_continuous_style(edges.top.style) {
            emit_edge_fill(
                content,
                &edges.top,
                BorderSide::Top,
                // outer: TL → TR ; inner: TR → TL (miter diagonals)
                [
                    (left_x, top_y),
                    (right_x, top_y),
                    (inner_right, inner_top),
                    (inner_left, inner_top),
                ],
                intent,
                policy,
                icc_registry,
                overprint_pool,
            );
        } else {
            // Dashed/dotted: stroke the band centre line (inset half the
            // width), spanning the full outer corner extents so dashes
            // reach the corners — Issue 379 task 2.
            let cy = top_y - edges.top.width / 2.0;
            stroke_segment(
                content,
                &edges.top,
                left_x,
                cy,
                right_x,
                cy,
                intent,
                policy,
                icc_registry,
                overprint_pool,
            );
        }
    }
    // Bottom edge.
    if edges.bottom.is_visible() {
        if is_continuous_style(edges.bottom.style) {
            emit_edge_fill(
                content,
                &edges.bottom,
                BorderSide::Bottom,
                // outer: BR → BL ; inner: BL → BR
                [
                    (right_x, bot_y),
                    (left_x, bot_y),
                    (inner_left, inner_bot),
                    (inner_right, inner_bot),
                ],
                intent,
                policy,
                icc_registry,
                overprint_pool,
            );
        } else {
            let cy = bot_y + edges.bottom.width / 2.0;
            stroke_segment(
                content,
                &edges.bottom,
                left_x,
                cy,
                right_x,
                cy,
                intent,
                policy,
                icc_registry,
                overprint_pool,
            );
        }
    }
    // Left edge.
    if edges.left.is_visible() {
        if is_continuous_style(edges.left.style) {
            emit_edge_fill(
                content,
                &edges.left,
                BorderSide::Left,
                // outer: BL → TL ; inner: TL → BL
                [
                    (left_x, bot_y),
                    (left_x, top_y),
                    (inner_left, inner_top),
                    (inner_left, inner_bot),
                ],
                intent,
                policy,
                icc_registry,
                overprint_pool,
            );
        } else {
            let cx = left_x + edges.left.width / 2.0;
            stroke_segment(
                content,
                &edges.left,
                cx,
                top_y,
                cx,
                bot_y,
                intent,
                policy,
                icc_registry,
                overprint_pool,
            );
        }
    }
    // Right edge.
    if edges.right.is_visible() {
        if is_continuous_style(edges.right.style) {
            emit_edge_fill(
                content,
                &edges.right,
                BorderSide::Right,
                // outer: TR → BR ; inner: BR → TR
                [
                    (right_x, top_y),
                    (right_x, bot_y),
                    (inner_right, inner_bot),
                    (inner_right, inner_top),
                ],
                intent,
                policy,
                icc_registry,
                overprint_pool,
            );
        } else {
            let cx = right_x - edges.right.width / 2.0;
            stroke_segment(
                content,
                &edges.right,
                cx,
                top_y,
                cx,
                bot_y,
                intent,
                policy,
                icc_registry,
                overprint_pool,
            );
        }
    }
}

/// The painted width of an edge: its declared width when visible, else
/// `0.0` (so an invisible side leaves the inner rect flush with the
/// outer rect on that side).
fn visible_width(edge: &BorderEdge) -> f32 {
    if edge.is_visible() {
        edge.width
    } else {
        0.0
    }
}

/// Return `Some(color)` when every visible edge is a continuous style
/// (Issue 379 trapezoid path), they all share the same colour, and that
/// colour is translucent (`alpha < 255`). Used to pick the single
/// even-odd-ring fill that composites the translucent border once
/// instead of four times at the overlapping corners. Returns `None`
/// (per-edge fills) for opaque borders, per-side colours, or any
/// dashed/dotted edge.
fn uniform_translucent_continuous_color(edges: &BorderEdges) -> Option<&Color> {
    let mut chosen: Option<&Color> = None;
    for edge in [&edges.top, &edges.right, &edges.bottom, &edges.left] {
        if !edge.is_visible() {
            continue;
        }
        if !is_continuous_style(edge.style) {
            return None;
        }
        match chosen {
            None => chosen = Some(&edge.color),
            Some(c) if c == &edge.color => {}
            Some(_) => return None,
        }
    }
    let color = chosen?;
    if color.alpha_u8() < 255 {
        Some(color)
    } else {
        None
    }
}

/// Issue 379 — fill one border edge as a mitered quadrilateral. The four
/// `pts` are, in order: outer corner A, outer corner B, inner corner B,
/// inner corner A; the A→inner-A and B→inner-B edges are the corner
/// miter diagonals. One `f` (non-zero fill) per edge — exact corner
/// coverage, per-side colours preserved.
///
/// `double` is handled here too: the band between outer and inner is
/// split into two thirds-width sub-trapezoids (CSS 2.1 §8.5.3 leaves the
/// middle third blank). Each gap-aware sub-band shares the same two
/// miter diagonals, so the corner is still covered exactly.
#[allow(clippy::too_many_arguments)]
fn emit_edge_fill(
    content: &mut Content,
    edge: &BorderEdge,
    side: BorderSide,
    pts: [(f32, f32); 4],
    intent: OutputIntent,
    policy: BlackPolicy,
    icc_registry: Option<&otisk_color::IccProfileRegistry>,
    overprint_pool: &mut Vec<OverprintGState>,
) {
    let fill_color = stroke_color_for_edge(edge, Some(side));
    content.save_state();
    // Issue 275/199 — `/ca` fill-alpha ExtGState when the edge colour
    // carries `a < 255`. Opaque edges skip registration.
    let alpha_byte = fill_color.alpha_u8();
    if alpha_byte < 255 {
        let alpha_f = f32::from(alpha_byte) / 255.0;
        if let Some(gs_idx) = opacity_gs_for_alpha(alpha_f, overprint_pool) {
            let name = overprint_gs_name(gs_idx);
            content.set_parameters(Name(name.as_bytes()));
        }
    }
    set_fill_for_intent_color(&fill_color, intent, policy, false, icc_registry, content);

    let [outer_a, outer_b, inner_b, inner_a] = pts;
    if matches!(edge.style, BorderStyle::Double) {
        // Two solid bands of `width/3` each, separated by a `width/3`
        // gap. Linearly interpolate the inner/outer corner pairs to find
        // the band boundaries; the two miter diagonals stay shared.
        let lerp = |a: (f32, f32), b: (f32, f32), t: f32| -> (f32, f32) {
            (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t)
        };
        // a-side band edges at t = 0 (outer), 1/3, 2/3, 1 (inner).
        let oa = outer_a;
        let ob = outer_b;
        let a13 = lerp(outer_a, inner_a, 1.0 / 3.0);
        let b13 = lerp(outer_b, inner_b, 1.0 / 3.0);
        let a23 = lerp(outer_a, inner_a, 2.0 / 3.0);
        let b23 = lerp(outer_b, inner_b, 2.0 / 3.0);
        let ia = inner_a;
        let ib = inner_b;
        // Outer band: outer rect → 1/3 line.
        fill_quad(content, [oa, ob, b13, a13]);
        // Inner band: 2/3 line → inner rect.
        fill_quad(content, [a23, b23, ib, ia]);
    } else {
        fill_quad(content, [outer_a, outer_b, inner_b, inner_a]);
    }
    content.restore_state();
}

/// Trace + non-zero-fill a single quadrilateral. The fill colour /
/// alpha state must already be set by the caller.
fn fill_quad(content: &mut Content, pts: [(f32, f32); 4]) {
    content.move_to(pts[0].0, pts[0].1);
    content.line_to(pts[1].0, pts[1].1);
    content.line_to(pts[2].0, pts[2].1);
    content.line_to(pts[3].0, pts[3].1);
    content.close_path();
    content.fill_nonzero();
}

/// One straight stroked segment (Phase 1 path). `q ... Q` block:
/// set stroke colour + width + dash pattern + line-cap/miter, then
/// `m x0 y0 / l x1 y1 / S`. The `q`/`Q` pair keeps the stroke state
/// changes from leaking onto the next edge or fragment.
///
/// Issue 98 (closes DEVIATIONS 73.C) — the stroke colour dispatches
/// through [`set_stroke_for_intent_color`] so author-declared CMYK /
/// `color(--name …)` declarations on `border-color` survive verbatim
/// in the stroke operator (`K`) under a CMYK output intent.
#[allow(clippy::too_many_arguments)]
fn stroke_segment(
    content: &mut Content,
    edge: &BorderEdge,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    intent: OutputIntent,
    policy: BlackPolicy,
    icc_registry: Option<&otisk_color::IccProfileRegistry>,
    overprint_pool: &mut Vec<OverprintGState>,
) {
    if matches!(edge.style, BorderStyle::Double) {
        // CSS 2.1 §8.5.3: two parallel strokes, each `(total - gap)/2`
        // wide, with a `gap = total/3` between them. The two strokes
        // sit symmetrically about the original centre line; we offset
        // perpendicularly to the segment direction.
        emit_double_segment(
            content,
            edge,
            x0,
            y0,
            x1,
            y1,
            intent,
            policy,
            icc_registry,
            overprint_pool,
        );
        return;
    }
    // Dashed / dotted only — `stroke_segment` never paints a continuous
    // 3D-bevel style (those route through `emit_edge_fill`), so no
    // directional shading applies; pass `None` for byte-identity.
    let stroke_color = stroke_color_for_edge(edge, None);
    content.save_state();
    // Issue 275 — `/CA` stroke-alpha ExtGState when the edge colour
    // carries `a < 255`. Opaque borders (`a == 255`) short-circuit and
    // emit byte-identical bytes to the pre-Issue-275 baseline.
    let alpha_byte = stroke_color.alpha_u8();
    if alpha_byte < 255 {
        let alpha_f = f32::from(alpha_byte) / 255.0;
        if let Some(gs_idx) = opacity_gs_for_alpha(alpha_f, overprint_pool) {
            let name = overprint_gs_name(gs_idx);
            content.set_parameters(Name(name.as_bytes()));
        }
    }
    set_stroke_for_intent_color(
        &stroke_color,
        intent,
        policy,
        /* is_text = */ false,
        icc_registry,
        content,
    );
    content.set_line_width(edge.width);
    apply_dash_and_caps(content, edge);
    content.set_miter_limit(10.0);
    content.move_to(x0, y0);
    content.line_to(x1, y1);
    content.stroke();
    content.restore_state();
}

/// Emit the `border-style: double` form for a single straight segment:
/// two parallel strokes offset perpendicularly from the original centre
/// line by `(gap + inner_w) / 2`. Gap = `total / 3`, each inner stroke
/// width = `(total - gap) / 2 = total / 3`.
///
/// Issue 98 — the typed-`Color` stroke dispatcher handles both inner
/// strokes so the `border-style: double` path honours CMYK borders
/// end-to-end.
#[allow(clippy::too_many_arguments)]
fn emit_double_segment(
    content: &mut Content,
    edge: &BorderEdge,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    intent: OutputIntent,
    policy: BlackPolicy,
    icc_registry: Option<&otisk_color::IccProfileRegistry>,
    overprint_pool: &mut Vec<OverprintGState>,
) {
    let total = edge.width;
    if total <= 0.0 {
        return;
    }
    let inner_w = total / 3.0;
    let offset = (total - inner_w) / 2.0; // = total / 3
                                          // Perpendicular unit vector — flip x/y, negate one.
    let dx = x1 - x0;
    let dy = y1 - y0;
    let len = (dx * dx + dy * dy).sqrt();
    let (nx, ny) = if len > 0.0 {
        (-dy / len, dx / len)
    } else {
        (0.0, 0.0)
    };
    // `double` is not a 3D-bevel style — no directional shading.
    let stroke_color = stroke_color_for_edge(edge, None);
    // Issue 275 — register the `/CA` stroke-alpha ExtGState once; both
    // inner strokes share the same colour, so they reference the same
    // pool entry. `a == 255` skips registration (byte-identical pre-
    // Issue-275 path).
    let alpha_byte = stroke_color.alpha_u8();
    let stroke_alpha_gs = if alpha_byte < 255 {
        opacity_gs_for_alpha(f32::from(alpha_byte) / 255.0, overprint_pool)
    } else {
        None
    };
    for sign in [-1.0_f32, 1.0_f32] {
        let ox = nx * offset * sign;
        let oy = ny * offset * sign;
        content.save_state();
        if let Some(gs_idx) = stroke_alpha_gs {
            let name = overprint_gs_name(gs_idx);
            content.set_parameters(Name(name.as_bytes()));
        }
        set_stroke_for_intent_color(
            &stroke_color,
            intent,
            policy,
            /* is_text = */ false,
            icc_registry,
            content,
        );
        content.set_line_width(inner_w);
        content.set_line_cap(pdf_writer::types::LineCapStyle::ButtCap);
        content.set_miter_limit(10.0);
        content.move_to(x0 + ox, y0 + oy);
        content.line_to(x1 + ox, y1 + oy);
        content.stroke();
        content.restore_state();
    }
}

/// Apply the line-cap + dash pattern operators for a Phase 2 border
/// style. Solid uses butt caps + no dash; dashed uses butt caps + a
/// `[width*2 width*2]` dash; dotted uses **round** caps + a `[0
/// width*2]` dash (the zero-length on-segment becomes a circular dot of
/// diameter `width`). The 3D-bevel styles (`Groove` / `Ridge` / `Inset`
/// / `Outset`) paint as a solid stroke with the edge-specific shaded
/// colour resolved by [`stroke_color_for_edge`] (Issue 396) — no dash
/// pattern, so they fall through to the butt-cap default here.
fn apply_dash_and_caps(content: &mut Content, edge: &BorderEdge) {
    use pdf_writer::types::LineCapStyle;
    let w = edge.width;
    match edge.style {
        BorderStyle::Dashed => {
            // Heuristic from CSS 2.2 §8.5.3 and what every UA ships —
            // dash length = stroke width * 2, gap = stroke width * 2.
            // Material design and Chrome use the same defaults.
            let d = (w * 2.0).max(1.0);
            content.set_line_cap(LineCapStyle::ButtCap);
            content.set_dash_pattern([d, d], 0.0);
        }
        BorderStyle::Dotted => {
            // `[0 w*2]` with round caps draws a sequence of circular
            // dots of diameter `w`, spaced by `w*2`.
            let gap = (w * 2.0).max(1.0);
            content.set_line_cap(LineCapStyle::RoundCap);
            content.set_dash_pattern([0.0, gap], 0.0);
        }
        _ => {
            content.set_line_cap(LineCapStyle::ButtCap);
        }
    }
}

/// Which physical side of the border box an edge is painting. Drives the
/// directional 3D shading of `groove` / `ridge` / `inset` / `outset`
/// (CSS 2.1 §8.5.3): the lit sides paint lighter, the shadowed sides
/// darker, so the ring reads as a bevel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BorderSide {
    Top,
    Right,
    Bottom,
    Left,
}

impl BorderSide {
    /// The top/left pair are the "upper-left" sides facing the implied
    /// top-left light source. `inset`/`groove` darken these (the box
    /// looks pressed in / carved); `outset`/`ridge` darken the opposite
    /// bottom/right pair instead (the box looks raised).
    fn is_upper_left(self) -> bool {
        matches!(self, BorderSide::Top | BorderSide::Left)
    }
}

/// CSS 2.1 §8.5.3 darken factor for the shadowed sides of a 3D border —
/// each sRGB channel scaled to ~70% intensity. Shared by every
/// directional style (`groove` / `ridge` / `inset` / `outset`) so the
/// bevel contrast is uniform; the lit sides use the symmetric lighten
/// (move 30% of the remaining headroom toward white).
const BORDER_3D_SHADE: f32 = 0.7;

/// Apply the directional 3D shade to an sRGB channel. `darken` scales to
/// [`BORDER_3D_SHADE`] of the channel value; the lit (`!darken`) side
/// moves the same fraction of the remaining headroom toward white, so a
/// mid grey splits into a symmetric dark/light pair.
fn shade_channel(c: u8, darken: bool) -> u8 {
    let cf = f32::from(c);
    let out = if darken {
        cf * BORDER_3D_SHADE
    } else {
        cf + (255.0 - cf) * (1.0 - BORDER_3D_SHADE)
    };
    out.round().clamp(0.0, 255.0) as u8
}

/// Resolve the stroke colour for one edge, applying the per-side 3D
/// shading of `groove` / `ridge` / `inset` / `outset` (CSS 2.1 §8.5.3).
/// `side` carries the physical edge so the shade can be directional; a
/// `None` side (the single-closed-path rounded tracers, which paint the
/// whole ring with one colour) skips shading entirely and returns the
/// verbatim colour byte-for-byte.
///
/// Per §8.5.3, with the implied top-left light source:
/// - `inset` — top/left **darken**, bottom/right **lighten** (pressed-in).
/// - `outset` — the inverse of `inset` (top/left lighten, bottom/right
///   darken; raised).
/// - `groove` — top/left **darken**, bottom/right **lighten** (carved
///   into the canvas; same lit/shadow assignment as `inset`).
/// - `ridge` — the inverse of `groove` (top/left lighten, bottom/right
///   darken; raised out of the canvas; same assignment as `outset`).
///
/// So `inset` is the per-edge inverse of `outset`, and `ridge` is the
/// per-edge inverse of `groove`. Shading runs on `Color::Rgb` only;
/// CMYK / Named / Spot / sentinel colours pass through verbatim (a
/// documented reduction — directional shading of a managed CMYK border
/// would need an ICC round-trip, and 3D bevels are vanishingly rare in
/// the print/book target). The returned [`Color`] is always owned (Issue
/// 98 widened the type to typed `Color`; the shade clones + transforms).
fn stroke_color_for_edge(edge: &BorderEdge, side: Option<BorderSide>) -> Color {
    let Some(side) = side else {
        return edge.color.clone();
    };
    // Does THIS side darken under the style's bevel? `inset`/`groove`
    // darken the upper-left pair (top/left); `outset`/`ridge` darken the
    // bottom-right pair instead. The two pairs are mutual inverses, which
    // is exactly the §8.5.3 ridge=inverse(groove), inset=inverse(outset)
    // relationship.
    let darken = match edge.style {
        BorderStyle::Inset | BorderStyle::Groove => side.is_upper_left(),
        BorderStyle::Outset | BorderStyle::Ridge => !side.is_upper_left(),
        // Solid / double / dashed / dotted / none / hidden — no bevel.
        _ => return edge.color.clone(),
    };
    match &edge.color {
        Color::Rgb(rgb) => Color::Rgb(Rgb::new_rgba(
            shade_channel(rgb.r, darken),
            shade_channel(rgb.g, darken),
            shade_channel(rgb.b, darken),
            rgb.a,
        )),
        // Non-sRGB borders pass through verbatim — see doc comment.
        other => other.clone(),
    }
}

/// Emit a single rounded-rect stroked path traced with `m`/`l`/`c`
/// operators. Used when at least one corner of the border has a
/// positive radius.
///
/// Path layout (clockwise from the top edge, PDF y-up space):
///
/// ```text
///   start: (x + tl.rx, top_y)
///   line right → (x + w - tr.rx, top_y)
///   curve     → (x + w, top_y - tr.ry)              (top-right corner)
///   line down → (x + w, bot_y + br.ry)
///   curve     → (x + w - br.rx, bot_y)              (bottom-right corner)
///   line left → (x + bl.rx, bot_y)
///   curve     → (x, bot_y + bl.ry)                  (bottom-left corner)
///   line up   → (x, top_y - tl.ry)
///   curve     → (x + tl.rx, top_y)                  (top-left corner)
///   close
/// ```
///
/// The quarter-circle Bézier approximation uses the magic constant
/// [`BEZIER_CIRCLE_K`] on both axes. For an elliptical corner the same
/// formulation applies (independent `kx = k * rx` and `ky = k * ry`).
///
/// Phase 2 simplification: a single width/style/colour drives the whole
/// path. The first visible edge wins (`top → right → bottom → left`);
/// if no edge is visible the function returns immediately.
#[allow(clippy::too_many_arguments)]
fn emit_rounded_border(
    content: &mut Content,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    edges: &BorderEdges,
    radii: BorderRadii,
    page_height: f32,
    intent: OutputIntent,
    policy: BlackPolicy,
    icc_registry: Option<&otisk_color::IccProfileRegistry>,
    overprint_pool: &mut Vec<OverprintGState>,
) {
    // Pick the first visible edge for width / style / colour. If none
    // are visible, no path is emitted (CSS Backgrounds 3 §3.5 — a box
    // with all four edges `None` paints nothing).
    let Some(edge) = first_visible_edge(edges) else {
        return;
    };
    // Engine top-left (x, y) → PDF rectangle.
    let top_y = page_height - y; // PDF top edge (higher y)
    let bot_y = page_height - (y + h); // PDF bottom edge (lower y)
    let left_x = x;
    let right_x = x + w;

    let tl = radii.top_left;
    let tr = radii.top_right;
    let br = radii.bottom_right;
    let bl = radii.bottom_left;

    // Issue 395 — when every one of the four edges is visible AND they
    // genuinely differ in width / colour / style, the single closed-path
    // trace (one edge's attributes for the whole ring) is wrong. Split
    // the ring into four independently-stroked open sub-paths, one per
    // side, so each straight segment paints its own width / colour /
    // style and the shared corner arcs transition at the 45° bisector
    // (CSS Backgrounds 3 §6.2). The uniform case (~95% of real rounded
    // borders) and any partial / non-all-visible fragment keep the
    // byte-identical closed / open-run trace below — the per-side path
    // is taken ONLY when it would actually change the pixels.
    let all_visible = edges.top.is_visible()
        && edges.right.is_visible()
        && edges.bottom.is_visible()
        && edges.left.is_visible();
    if all_visible && visible_edges_differ(edges) {
        emit_rounded_border_per_side(
            content,
            left_x,
            right_x,
            top_y,
            bot_y,
            edges,
            tl,
            tr,
            br,
            bl,
            intent,
            policy,
            icc_registry,
            overprint_pool,
        );
        return;
    }
    // Issue 379 task 4 — the partial / non-all-visible rounded path still
    // collapses heterogeneous edges to the single `edge` pick (a
    // documented deviation — fragmentation slices the assembler emits are
    // uniform in practice). Fire the one-shot diagnostic when a positive
    // radius coincides with genuinely heterogeneous visible edges so the
    // residual collapse is at least surfaced to the author.
    if visible_edges_differ(edges) {
        warn_rounded_border_collapses_per_side_once();
    }

    // Issue 332 — partial-edge rounded border. The page assembler's
    // border slicer (`box-decoration-break: slice` at fragmentation)
    // suppresses the top / bottom edge at interior page breaks while
    // the surviving slice corners stay rounded; the closed-path trace
    // below would stroke the suppressed edge anyway, painting a
    // border line at the page seam. When NOT all four edges are
    // visible, dispatch to the open-path tracer that only strokes the
    // visible perimeter runs. The all-visible case (every pre-332
    // rounded border in the corpus — the assembler only emitted
    // rounded fragments with uniform edges) keeps the closed-path
    // trace verbatim, so the byte-identical baseline holds.
    let visible = [
        edges.top.is_visible(),
        edges.right.is_visible(),
        edges.bottom.is_visible(),
        edges.left.is_visible(),
    ];
    let partial = !visible.iter().all(|v| *v);

    // `border-style: double` traces TWO concentric rounded paths. Each
    // is shrunk towards the centre by `offset = ±total/3` (CSS 2.1
    // §8.5.3) and uses an inner width of `total/3`. We share the
    // tracing code via a helper.
    if matches!(edge.style, BorderStyle::Double) {
        let total = edge.width;
        if total <= 0.0 {
            return;
        }
        let inner_w = total / 3.0;
        let off = (total - inner_w) / 2.0; // = total/3
        for sign in [-1.0_f32, 1.0_f32] {
            // Positive sign expands outward (larger rect, larger radii);
            // negative sign contracts inward. Radii adjust by the same
            // signed offset so corners stay circular.
            if partial {
                trace_rounded_rect_partial_stroke(
                    content,
                    edge,
                    inner_w,
                    left_x - off * sign,
                    right_x + off * sign,
                    top_y + off * sign,
                    bot_y - off * sign,
                    expand_radii(tl, off, sign),
                    expand_radii(tr, off, sign),
                    expand_radii(br, off, sign),
                    expand_radii(bl, off, sign),
                    visible,
                    intent,
                    policy,
                    icc_registry,
                    overprint_pool,
                );
            } else {
                trace_rounded_rect_stroke(
                    content,
                    edge,
                    inner_w,
                    left_x - off * sign,
                    right_x + off * sign,
                    top_y + off * sign,
                    bot_y - off * sign,
                    expand_radii(tl, off, sign),
                    expand_radii(tr, off, sign),
                    expand_radii(br, off, sign),
                    expand_radii(bl, off, sign),
                    intent,
                    policy,
                    icc_registry,
                    overprint_pool,
                );
            }
        }
        return;
    }
    if partial {
        trace_rounded_rect_partial_stroke(
            content,
            edge,
            edge.width,
            left_x,
            right_x,
            top_y,
            bot_y,
            tl,
            tr,
            br,
            bl,
            visible,
            intent,
            policy,
            icc_registry,
            overprint_pool,
        );
        return;
    }
    trace_rounded_rect_stroke(
        content,
        edge,
        edge.width,
        left_x,
        right_x,
        top_y,
        bot_y,
        tl,
        tr,
        br,
        bl,
        intent,
        policy,
        icc_registry,
        overprint_pool,
    );
}

/// Pick the first visible edge from a [`BorderEdges`], in the canonical
/// CSS paint order: top → right → bottom → left. Used by the rounded-
/// path emitter to select a single width / colour / style — see
/// [`emit_rounded_border`].
fn first_visible_edge(edges: &BorderEdges) -> Option<&BorderEdge> {
    [&edges.top, &edges.right, &edges.bottom, &edges.left]
        .into_iter()
        .find(|e| e.is_visible())
}

/// Issue 379 task 4 — `true` when two or more visible edges differ in
/// width, colour, or style. The rounded-border path collapses all four
/// sides to a single edge pick; this gates the one-shot diagnostic that
/// surfaces the otherwise-silent collapse.
fn visible_edges_differ(edges: &BorderEdges) -> bool {
    let visible: Vec<&BorderEdge> = [&edges.top, &edges.right, &edges.bottom, &edges.left]
        .into_iter()
        .filter(|e| e.is_visible())
        .collect();
    let Some(first) = visible.first() else {
        return false;
    };
    visible.iter().any(|e| {
        e.width.to_bits() != first.width.to_bits()
            || e.style != first.style
            || e.color != first.color
    })
}

/// One-shot stderr diagnostic for the rounded-border per-side collapse
/// (Issue 379 task 4). Mirrors [`warn_device_cmyk_in_srgb_intent_once`]:
/// noisy on first occurrence, quiet thereafter, so a render with many
/// such boxes doesn't flood the log.
fn warn_rounded_border_collapses_per_side_once() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static WARNED: AtomicBool = AtomicBool::new(false);
    if !WARNED.swap(true, Ordering::Relaxed) {
        eprintln!(
            "otisk: a border-radius box has per-side differing border \
             widths/colours/styles — the rounded path collapses every side \
             to the first visible edge (top → right → bottom → left). \
             Square-corner borders mitre per-side correctly; rounded \
             per-side borders are a documented deviation (DEVIATIONS.md)."
        );
    }
}

/// Expand or contract a corner radius by `signed_offset = sign * off`.
/// Used by the `double` rounded-rect path to construct the inner and
/// outer concentric rounded rectangles. Floors at `0` so an inner-rect
/// corner whose original radius is less than the offset collapses to a
/// square corner rather than an inverted curve.
fn expand_radii(c: CornerRadius, off: f32, sign: f32) -> CornerRadius {
    CornerRadius {
        rx: (c.rx + off * sign).max(0.0),
        ry: (c.ry + off * sign).max(0.0),
        // Issue 394 — `expand_radii` only runs on resolved pt radii
        // (post-`clamp_radii_to_box`); no unresolved percent reaches it.
        ..CornerRadius::default()
    }
}

/// Trace + stroke a single rounded-rect path. See [`emit_rounded_border`]
/// for the path layout. `width` is the stroke width to apply (may differ
/// from `edge.width` when emitting `double`).
#[allow(clippy::too_many_arguments)]
fn trace_rounded_rect_stroke(
    content: &mut Content,
    edge: &BorderEdge,
    width: f32,
    left_x: f32,
    right_x: f32,
    top_y: f32,
    bot_y: f32,
    tl: CornerRadius,
    tr: CornerRadius,
    br: CornerRadius,
    bl: CornerRadius,
    intent: OutputIntent,
    policy: BlackPolicy,
    icc_registry: Option<&otisk_color::IccProfileRegistry>,
    overprint_pool: &mut Vec<OverprintGState>,
) {
    // The closed-path rounded tracer paints the whole ring with one
    // colour (the first-visible-edge pick — a Phase 2 simplification), so
    // directional 3D shading can't be applied here; `None` keeps it
    // verbatim and byte-identical.
    let stroke_color = stroke_color_for_edge(edge, None);
    content.save_state();
    // Issue 275 — `/CA` stroke-alpha ExtGState. Opaque borders
    // (`a == 255`) skip registration so the byte-identical baseline is
    // preserved.
    let alpha_byte = stroke_color.alpha_u8();
    if alpha_byte < 255 {
        let alpha_f = f32::from(alpha_byte) / 255.0;
        if let Some(gs_idx) = opacity_gs_for_alpha(alpha_f, overprint_pool) {
            let name = overprint_gs_name(gs_idx);
            content.set_parameters(Name(name.as_bytes()));
        }
    }
    set_stroke_for_intent_color(
        &stroke_color,
        intent,
        policy,
        /* is_text = */ false,
        icc_registry,
        content,
    );
    content.set_line_width(width);
    apply_dash_and_caps(content, edge);
    content.set_miter_limit(10.0);

    let k = BEZIER_CIRCLE_K;
    // Top edge — left → right.
    content.move_to(left_x + tl.rx, top_y);
    content.line_to(right_x - tr.rx, top_y);
    // Top-right corner: from (right_x - tr.rx, top_y) to (right_x, top_y - tr.ry).
    if tr.is_rounded() {
        let kx = k * tr.rx;
        let ky = k * tr.ry;
        content.cubic_to(
            right_x - tr.rx + kx,
            top_y,
            right_x,
            top_y - tr.ry + ky,
            right_x,
            top_y - tr.ry,
        );
    } else {
        content.line_to(right_x, top_y);
    }
    // Right edge — top → bottom.
    content.line_to(right_x, bot_y + br.ry);
    // Bottom-right corner: from (right_x, bot_y + br.ry) to (right_x - br.rx, bot_y).
    if br.is_rounded() {
        let kx = k * br.rx;
        let ky = k * br.ry;
        content.cubic_to(
            right_x,
            bot_y + br.ry - ky,
            right_x - br.rx + kx,
            bot_y,
            right_x - br.rx,
            bot_y,
        );
    } else {
        content.line_to(right_x, bot_y);
    }
    // Bottom edge — right → left.
    content.line_to(left_x + bl.rx, bot_y);
    // Bottom-left corner: from (left_x + bl.rx, bot_y) to (left_x, bot_y + bl.ry).
    if bl.is_rounded() {
        let kx = k * bl.rx;
        let ky = k * bl.ry;
        content.cubic_to(
            left_x + bl.rx - kx,
            bot_y,
            left_x,
            bot_y + bl.ry - ky,
            left_x,
            bot_y + bl.ry,
        );
    } else {
        content.line_to(left_x, bot_y);
    }
    // Left edge — bottom → top.
    content.line_to(left_x, top_y - tl.ry);
    // Top-left corner: from (left_x, top_y - tl.ry) to (left_x + tl.rx, top_y).
    if tl.is_rounded() {
        let kx = k * tl.rx;
        let ky = k * tl.ry;
        content.cubic_to(
            left_x,
            top_y - tl.ry + ky,
            left_x + tl.rx - kx,
            top_y,
            left_x + tl.rx,
            top_y,
        );
    } else {
        content.line_to(left_x, top_y);
    }
    content.close_path();
    content.stroke();
    content.restore_state();
}

/// Issue 332 — trace + stroke only the VISIBLE edges of a rounded
/// border as open subpaths (no `h` close). Companion to
/// [`trace_rounded_rect_stroke`] for the fragmentation-sliced border
/// fragments the page assembler emits under `box-decoration-break:
/// slice`: an interior page break suppresses the top / bottom edge
/// (width 0 + `BorderStyle::None`) while the left/right rails — and
/// the surviving rounded corners — must still stroke.
///
/// Perimeter model (clockwise, PDF y-up space): edges indexed
/// `0 = top, 1 = right, 2 = bottom, 3 = left` to match the `visible`
/// array; the corner arc following edge `j` (top→TR, right→BR,
/// bottom→BL, left→TL) is drawn iff BOTH adjacent edges are visible.
/// A visible edge whose neighbour is suppressed ends at the corner
/// arc's start point — for sliced fragments the suppressed side's
/// corners are square (the assembler zeroes interior-slice radii), so
/// the rails meet the page seam exactly. For a hypothetical rounded
/// corner adjacent to a suppressed edge this skips the arc entirely
/// (a documented approximation of CSS's half-arc-per-side paint; the
/// assembler never produces that combination today).
///
/// Like the closed-path tracer, a single width / style / colour
/// (the caller's `edge` pick) drives every subpath.
#[allow(clippy::too_many_arguments)]
fn trace_rounded_rect_partial_stroke(
    content: &mut Content,
    edge: &BorderEdge,
    width: f32,
    left_x: f32,
    right_x: f32,
    top_y: f32,
    bot_y: f32,
    tl: CornerRadius,
    tr: CornerRadius,
    br: CornerRadius,
    bl: CornerRadius,
    visible: [bool; 4],
    intent: OutputIntent,
    policy: BlackPolicy,
    icc_registry: Option<&otisk_color::IccProfileRegistry>,
    overprint_pool: &mut Vec<OverprintGState>,
) {
    // Single-colour partial ring (mirrors the closed-path tracer) — no
    // per-side directional shading; `None` keeps it verbatim.
    let stroke_color = stroke_color_for_edge(edge, None);
    content.save_state();
    // Issue 275 — `/CA` stroke-alpha ExtGState (mirrors the closed-
    // path tracer; opaque borders skip registration).
    let alpha_byte = stroke_color.alpha_u8();
    if alpha_byte < 255 {
        let alpha_f = f32::from(alpha_byte) / 255.0;
        if let Some(gs_idx) = opacity_gs_for_alpha(alpha_f, overprint_pool) {
            let name = overprint_gs_name(gs_idx);
            content.set_parameters(Name(name.as_bytes()));
        }
    }
    set_stroke_for_intent_color(
        &stroke_color,
        intent,
        policy,
        /* is_text = */ false,
        icc_registry,
        content,
    );
    content.set_line_width(width);
    apply_dash_and_caps(content, edge);
    content.set_miter_limit(10.0);

    let k = BEZIER_CIRCLE_K;
    // Edge start / end points, inset by the adjacent corner radii —
    // identical coordinates to the closed-path tracer's waypoints.
    let edge_start = |j: usize| -> (f32, f32) {
        match j {
            0 => (left_x + tl.rx, top_y),
            1 => (right_x, top_y - tr.ry),
            2 => (right_x - br.rx, bot_y),
            _ => (left_x, bot_y + bl.ry),
        }
    };
    let edge_end = |j: usize| -> (f32, f32) {
        match j {
            0 => (right_x - tr.rx, top_y),
            1 => (right_x, bot_y + br.ry),
            2 => (left_x + bl.rx, bot_y),
            _ => (left_x, top_y - tl.ry),
        }
    };
    // The corner join following edge `j`: a quarter-circle Bézier for
    // a rounded corner, or a line to the square corner point.
    let corner_after = |content: &mut Content, j: usize| match j {
        0 => {
            if tr.is_rounded() {
                let (kx, ky) = (k * tr.rx, k * tr.ry);
                content.cubic_to(
                    right_x - tr.rx + kx,
                    top_y,
                    right_x,
                    top_y - tr.ry + ky,
                    right_x,
                    top_y - tr.ry,
                );
            } else {
                content.line_to(right_x, top_y);
            }
        }
        1 => {
            if br.is_rounded() {
                let (kx, ky) = (k * br.rx, k * br.ry);
                content.cubic_to(
                    right_x,
                    bot_y + br.ry - ky,
                    right_x - br.rx + kx,
                    bot_y,
                    right_x - br.rx,
                    bot_y,
                );
            } else {
                content.line_to(right_x, bot_y);
            }
        }
        2 => {
            if bl.is_rounded() {
                let (kx, ky) = (k * bl.rx, k * bl.ry);
                content.cubic_to(
                    left_x + bl.rx - kx,
                    bot_y,
                    left_x,
                    bot_y + bl.ry - ky,
                    left_x,
                    bot_y + bl.ry,
                );
            } else {
                content.line_to(left_x, bot_y);
            }
        }
        _ => {
            if tl.is_rounded() {
                let (kx, ky) = (k * tl.rx, k * tl.ry);
                content.cubic_to(
                    left_x,
                    top_y - tl.ry + ky,
                    left_x + tl.rx - kx,
                    top_y,
                    left_x + tl.rx,
                    top_y,
                );
            } else {
                content.line_to(left_x, top_y);
            }
        }
    };

    // One open subpath per maximal run of consecutive visible edges
    // (cyclic order top → right → bottom → left). A run starts at a
    // visible edge whose predecessor is invisible; it extends through
    // the corner joins between consecutive visible edges.
    for s in 0..4usize {
        if !visible[s] || visible[(s + 3) % 4] {
            continue;
        }
        let (sx, sy) = edge_start(s);
        content.move_to(sx, sy);
        let mut j = s;
        loop {
            let (ex, ey) = edge_end(j);
            content.line_to(ex, ey);
            let next = (j + 1) % 4;
            if !visible[next] || next == s {
                break;
            }
            corner_after(content, j);
            j = next;
        }
    }
    content.stroke();
    content.restore_state();
}

/// A cubic-Bézier corner arc as its four control points (P0 = arc start,
/// P1 / P2 = the two off-curve handles, P3 = arc end), in PDF y-up space.
/// Issue 395 — the per-side rounded-border tracer splits each corner at
/// its midpoint (the 45° bisector) so the two adjacent sides each paint
/// their own half with their own width / colour / style.
type CornerArc = [(f32, f32); 4];

/// De Casteljau split of a cubic Bézier at `t = 0.5`. Returns the two
/// half-arcs `(first, second)`; `first` runs P0 → midpoint, `second`
/// runs midpoint → P3. The shared split point is the curve value at
/// `t = 0.5`, which for a symmetric quarter-circle arc lies on the 45°
/// corner bisector — exactly where CSS Backgrounds 3 §6.2 transitions
/// the colour between the two adjacent border sides.
fn split_corner_arc_midpoint(arc: CornerArc) -> (CornerArc, CornerArc) {
    let mid = |a: (f32, f32), b: (f32, f32)| ((a.0 + b.0) * 0.5, (a.1 + b.1) * 0.5);
    let [p0, p1, p2, p3] = arc;
    let p01 = mid(p0, p1);
    let p12 = mid(p1, p2);
    let p23 = mid(p2, p3);
    let p012 = mid(p01, p12);
    let p123 = mid(p12, p23);
    let m = mid(p012, p123); // curve point at t = 0.5
    ([p0, p01, p012, m], [m, p123, p23, p3])
}

/// The four corner arcs of the rounded rectangle, indexed to match the
/// side ordering `0 = top, 1 = right, 2 = bottom, 3 = left`: entry `j`
/// is the corner arc that FOLLOWS side `j` in clockwise order
/// (top → TR, right → BR, bottom → BL, left → TL). A square corner
/// (`!is_rounded()`) degenerates to a zero-length arc whose four control
/// points all sit on the corner point, so the midpoint split is a no-op
/// and the side simply lines to the corner. Coordinates are identical to
/// the closed-path tracer's `c` / `l` waypoints, so a uniform border
/// reconstructed from these halves would be geometrically identical (the
/// uniform case never reaches here — it takes the byte-identical
/// fast path).
#[allow(clippy::too_many_arguments)]
fn rounded_corner_arcs(
    left_x: f32,
    right_x: f32,
    top_y: f32,
    bot_y: f32,
    tl: CornerRadius,
    tr: CornerRadius,
    br: CornerRadius,
    bl: CornerRadius,
) -> [CornerArc; 4] {
    let k = BEZIER_CIRCLE_K;
    // Top-right (follows top): (right_x - tr.rx, top_y) → (right_x, top_y - tr.ry).
    let tr_arc: CornerArc = if tr.is_rounded() {
        let (kx, ky) = (k * tr.rx, k * tr.ry);
        [
            (right_x - tr.rx, top_y),
            (right_x - tr.rx + kx, top_y),
            (right_x, top_y - tr.ry + ky),
            (right_x, top_y - tr.ry),
        ]
    } else {
        let c = (right_x, top_y);
        [c, c, c, c]
    };
    // Bottom-right (follows right): (right_x, bot_y + br.ry) → (right_x - br.rx, bot_y).
    let br_arc: CornerArc = if br.is_rounded() {
        let (kx, ky) = (k * br.rx, k * br.ry);
        [
            (right_x, bot_y + br.ry),
            (right_x, bot_y + br.ry - ky),
            (right_x - br.rx + kx, bot_y),
            (right_x - br.rx, bot_y),
        ]
    } else {
        let c = (right_x, bot_y);
        [c, c, c, c]
    };
    // Bottom-left (follows bottom): (left_x + bl.rx, bot_y) → (left_x, bot_y + bl.ry).
    let bl_arc: CornerArc = if bl.is_rounded() {
        let (kx, ky) = (k * bl.rx, k * bl.ry);
        [
            (left_x + bl.rx, bot_y),
            (left_x + bl.rx - kx, bot_y),
            (left_x, bot_y + bl.ry - ky),
            (left_x, bot_y + bl.ry),
        ]
    } else {
        let c = (left_x, bot_y);
        [c, c, c, c]
    };
    // Top-left (follows left): (left_x, top_y - tl.ry) → (left_x + tl.rx, top_y).
    let tl_arc: CornerArc = if tl.is_rounded() {
        let (kx, ky) = (k * tl.rx, k * tl.ry);
        [
            (left_x, top_y - tl.ry),
            (left_x, top_y - tl.ry + ky),
            (left_x + tl.rx - kx, top_y),
            (left_x + tl.rx, top_y),
        ]
    } else {
        let c = (left_x, top_y);
        [c, c, c, c]
    };
    [tr_arc, br_arc, bl_arc, tl_arc]
}

/// Issue 395 — emit a rounded border whose four sides differ in width /
/// colour / style. Each side is stroked as its OWN open sub-path
/// (`m … [c|l] … [c|l] … S` inside its own `q … Q`) carrying that side's
/// attributes, so the per-side dispatch reuses the same dash / dotted /
/// double helpers ([`stroke_segment`] / [`apply_dash_and_caps`]) the
/// straight-edge path already uses.
///
/// Corner attribution (CSS Backgrounds 3 §6.2): the corner arc shared by
/// two sides is split at its midpoint (the 45° bisector). The first half
/// belongs to the PRECEDING side, the second half to the FOLLOWING side.
/// So the painted path for side `j` is:
///   `second-half(corner before j)` → `straight side j` → `first-half(corner after j)`.
/// A square corner contributes a zero-length arc, so the side simply
/// reaches the corner point and the adjacent side starts there.
#[allow(clippy::too_many_arguments)]
fn emit_rounded_border_per_side(
    content: &mut Content,
    left_x: f32,
    right_x: f32,
    top_y: f32,
    bot_y: f32,
    edges: &BorderEdges,
    tl: CornerRadius,
    tr: CornerRadius,
    br: CornerRadius,
    bl: CornerRadius,
    intent: OutputIntent,
    policy: BlackPolicy,
    icc_registry: Option<&otisk_color::IccProfileRegistry>,
    overprint_pool: &mut Vec<OverprintGState>,
) {
    let arcs = rounded_corner_arcs(left_x, right_x, top_y, bot_y, tl, tr, br, bl);
    // For each side `j`, split the corner BEFORE it and the corner AFTER
    // it; the second half of the leading corner + the first half of the
    // trailing corner bracket the straight run.
    let mut halves: [(CornerArc, CornerArc); 4] = Default::default();
    for (j, arc) in arcs.iter().enumerate() {
        halves[j] = split_corner_arc_midpoint(*arc);
    }
    // Straight-edge endpoints (corner-arc start / end points), matching
    // the closed-path tracer's waypoints.
    let side_straight_start = |j: usize| -> (f32, f32) { arcs[(j + 3) % 4][3] }; // end of leading corner
    let side_straight_end = |j: usize| -> (f32, f32) { arcs[j][0] }; // start of trailing corner

    let side_edges = [&edges.top, &edges.right, &edges.bottom, &edges.left];
    let side_of = [
        BorderSide::Top,
        BorderSide::Right,
        BorderSide::Bottom,
        BorderSide::Left,
    ];
    for (j, edge) in side_edges.iter().enumerate() {
        if !edge.is_visible() {
            continue;
        }
        // Path waypoints for this side:
        //   m  start (leading-corner midpoint)
        //   c  second-half of leading corner → straight-run start
        //   l  straight-run end
        //   c  first-half of trailing corner → trailing-corner midpoint
        let lead_second = halves[(j + 3) % 4].1;
        let trail_first = halves[j].0;
        let start = lead_second[0]; // midpoint of the leading corner arc
        let straight_start = side_straight_start(j);
        let straight_end = side_straight_end(j);

        stroke_rounded_side(
            content,
            edge,
            side_of[j],
            start,
            lead_second,
            straight_start,
            straight_end,
            trail_first,
            intent,
            policy,
            icc_registry,
            overprint_pool,
        );
    }
}

/// Issue 395 — stroke ONE side of a per-side rounded border as an open
/// sub-path: the second half of the leading corner arc, the straight
/// run, and the first half of the trailing corner arc. `lead_second` /
/// `trail_first` are the de Casteljau half-arcs (their `[0]` is the
/// sub-path's current point at that join; we feed control points
/// `[1] [2]` and endpoint `[3]` to `cubic_to`). A degenerate (square-
/// corner) half-arc collapses to its endpoint, so `cubic_to` paints a
/// zero-length curve that the rasteriser treats as a no-op join.
///
/// `double` reuses [`emit_double_segment`] for the straight run; its two
/// offset strokes drop the corner curvature (an approximation noted in
/// the handoff). Dashed / dotted compose through [`apply_dash_and_caps`].
#[allow(clippy::too_many_arguments)]
fn stroke_rounded_side(
    content: &mut Content,
    edge: &BorderEdge,
    side: BorderSide,
    start: (f32, f32),
    lead_second: CornerArc,
    straight_start: (f32, f32),
    straight_end: (f32, f32),
    trail_first: CornerArc,
    intent: OutputIntent,
    policy: BlackPolicy,
    icc_registry: Option<&otisk_color::IccProfileRegistry>,
    overprint_pool: &mut Vec<OverprintGState>,
) {
    if matches!(edge.style, BorderStyle::Double) {
        // `double` along the straight run only — two parallel offset
        // strokes (CSS 2.1 §8.5.3). The corner curvature is dropped for
        // the double-on-mixed case (handoff deviation); the common
        // uniform double border keeps the concentric closed-path trace.
        emit_double_segment(
            content,
            edge,
            straight_start.0,
            straight_start.1,
            straight_end.0,
            straight_end.1,
            intent,
            policy,
            icc_registry,
            overprint_pool,
        );
        return;
    }
    // Issue 396 — per-side rounded borders carry their physical side, so
    // continuous 3D-bevel styles (`groove`/`ridge`/`inset`/`outset`)
    // shade directionally here too.
    let stroke_color = stroke_color_for_edge(edge, Some(side));
    content.save_state();
    let alpha_byte = stroke_color.alpha_u8();
    if alpha_byte < 255 {
        let alpha_f = f32::from(alpha_byte) / 255.0;
        if let Some(gs_idx) = opacity_gs_for_alpha(alpha_f, overprint_pool) {
            let name = overprint_gs_name(gs_idx);
            content.set_parameters(Name(name.as_bytes()));
        }
    }
    set_stroke_for_intent_color(
        &stroke_color,
        intent,
        policy,
        /* is_text = */ false,
        icc_registry,
        content,
    );
    content.set_line_width(edge.width);
    apply_dash_and_caps(content, edge);
    content.set_miter_limit(10.0);

    content.move_to(start.0, start.1);
    // Second half of the leading corner → straight-run start.
    content.cubic_to(
        lead_second[1].0,
        lead_second[1].1,
        lead_second[2].0,
        lead_second[2].1,
        lead_second[3].0,
        lead_second[3].1,
    );
    debug_assert!(
        (lead_second[3].0 - straight_start.0).abs() < 1e-3
            && (lead_second[3].1 - straight_start.1).abs() < 1e-3,
        "leading half-arc must end at the straight-run start"
    );
    content.line_to(straight_end.0, straight_end.1);
    // First half of the trailing corner → trailing-corner midpoint.
    content.cubic_to(
        trail_first[1].0,
        trail_first[1].1,
        trail_first[2].0,
        trail_first[2].1,
        trail_first[3].0,
        trail_first[3].1,
    );
    content.stroke();
    content.restore_state();
}

/// Scan forward from `start` (which must point at a [`Fragment::Glyph`])
/// and return the exclusive end index of the maximal run of consecutive
/// glyphs sharing the same `(font_handle, color, font_size_pt)`.
///
/// The size comparison uses `f32::to_bits` so two glyphs with the same
/// numeric size but distinct bit patterns (e.g. `0.0` vs `-0.0`) are
/// treated as different runs — defensive; in practice the upstream pass
/// always produces canonical positive sizes.
fn scan_glyph_run(fragments: &[Fragment], start: usize) -> usize {
    let Fragment::Glyph(first) = &fragments[start] else {
        return start + 1;
    };
    // Issue 96 — `color` is now typed `Color`; compare by reference
    // (`!=` derives `PartialEq` on the enum). The size comparison
    // still uses `to_bits` for the canonical f32 idiom.
    let (fh, color, size_bits, overprint, decoration) = (
        first.glyph.font_handle,
        &first.glyph.color,
        first.glyph.font_size_pt.to_bits(),
        first.overprint_fill,
        first.glyph.text_decoration,
    );
    // Issue 206 — keep the three per-longhand sub-fields out of the
    // tuple destructure so the original Issue-182 pattern stays intact;
    // they participate in the equality check below so a colour / style
    // / thickness change inside a decorated run breaks the group and
    // forces a fresh stroke.
    let decoration_color = &first.glyph.text_decoration_color;
    let decoration_style = first.glyph.text_decoration_style;
    let decoration_thickness = first.glyph.text_decoration_thickness;
    // Issue 227 — also break the run on `text-underline-offset` so a
    // mid-paragraph offset change paints a fresh stroke at the new
    // vertical position rather than averaging two offsets onto one
    // line segment.
    let underline_offset = first.glyph.text_underline_offset;
    let mut end = start + 1;
    while end < fragments.len() {
        let Fragment::Glyph(g) = &fragments[end] else {
            break;
        };
        if g.glyph.font_handle != fh
            || &g.glyph.color != color
            || g.glyph.font_size_pt.to_bits() != size_bits
            // Issue 77 — break the run when the per-glyph overprint
            // flag changes so the ExtGState wrap stays correct.
            || g.overprint_fill != overprint
            // Issue 182 — break the run when text-decoration changes
            // so the underline / line-through / overline stroke
            // matches the run's actual decoration state.
            || g.glyph.text_decoration != decoration
            // Issue 206 — break the run when any text-decoration sub-
            // field changes so the painted stroke matches the run's
            // colour / style / thickness for every contiguous span.
            || &g.glyph.text_decoration_color != decoration_color
            || g.glyph.text_decoration_style != decoration_style
            || g.glyph.text_decoration_thickness != decoration_thickness
            // Issue 227 — break the run on `text-underline-offset`
            // change so the new offset takes effect from the next
            // glyph rather than retroactively shifting the whole
            // preceding span.
            || g.glyph.text_underline_offset != underline_offset
        {
            break;
        }
        end += 1;
    }
    end
}

/// Emit one `BT ... ET` block for a same-font / same-colour / same-size
/// run of [`PlacedGlyph`]s. Each glyph's 16-bit ID is packed big-endian
/// into the `Tj` string; the PDF reader (Issue 20's Type0 / CIDFontType2
/// pair) interprets two bytes per glyph.
///
/// Glyph positioning uses one `Tm` (text matrix) per glyph. This is the
/// conservative choice: explicit absolute X per glyph means the PDF
/// rendering matches the engine's pixel-perfect placement, no matter what
/// the font's own advances look like. Phase 6 can collapse adjacent
/// glyphs whose engine X agrees with the font advance into a single
/// `Tj` (or `TJ` with kern offsets).
#[allow(clippy::too_many_arguments)]
fn emit_glyph_run(
    content: &mut Content,
    run: &[Fragment],
    first: &PlacedGlyph,
    fonts_used: &[Arc<FontFace>],
    remappers: &[&GlyphRemapper],
    page_height: f32,
    intent: OutputIntent,
    overprint_mode: OverprintModeValue,
    overprint_pool: &mut Vec<OverprintGState>,
    // Issue 96 — registry-aware colour dispatch. `None` keeps the
    // pre-Issue-73 naïve fallback for callers that haven't adopted
    // the registry (tests + a few legacy seams); production renders
    // always supply `Some(&IccProfileRegistry)`.
    icc_registry: Option<&otisk_color::IccProfileRegistry>,
    // Issue 131 — parent writing-mode (page-level for the main bucket
    // / per-subtree for each rotated subtree). When vertical AND a
    // glyph's source codepoint is in the upright-punctuation set, the
    // emit pass wraps the individual glyph in a counter-rotation
    // `q 0 1 -1 0 <gx> <gy> cm ... Q` (or its `vertical-lr` mirror)
    // so the glyph paints upright while the surrounding run rotates
    // with the parent CTM. Default `HorizontalTb` short-circuits the
    // wrap and produces byte-identical output to the pre-Issue-131
    // emit (the 52-fixture WASM-parity baseline keys off this).
    parent_writing_mode: WritingModeValue,
    // Issue 381 — the page's image destination rects (engine y-down
    // `(x, y, w, h)`), used by the decoration emit to break the stroke at
    // atomic-inline (`<svg>` / `<img>`) edges. Empty on image-free pages.
    image_rects: &[(f32, f32, f32, f32)],
) {
    let font_idx = font_index_of(first.glyph.font_handle, fonts_used);
    let font_name = format!("F{font_idx}");
    let remapper = remappers.get(font_idx).copied();

    let ascent_pt = font_ascent_pt(fonts_used, font_idx, first.glyph.font_size_pt);

    // Issue 77 — wrap the entire `BT ... ET` run in a `q /GS_<n> gs
    // ... Q` pair when the run has a non-default fill-overprint flag.
    // The wrap survives the text-object boundary because `gs` is a
    // page-graphics-state operator (PDF 1.7 §8.4.5) — it MUST be
    // emitted outside `BT/ET` per §9.4.2 of the spec.
    let gs_idx = overprint_gs_for_fill(overprint_mode, first.overprint_fill, overprint_pool);
    // Issue 275 — wrap the run in the `/ca` fill-alpha ExtGState when
    // the glyph's text colour carries `a < 255`. The glyph-run scanner
    // already breaks the run whenever `color` changes, so every glyph
    // in this run shares one alpha value. Opaque text (`a == 255`)
    // skips registration — the WASM-parity baseline path stays byte-
    // identical to the pre-Issue-275 emit.
    let text_alpha_byte = first.glyph.color.alpha_u8();
    let alpha_gs_idx = if text_alpha_byte < 255 {
        opacity_gs_for_alpha(f32::from(text_alpha_byte) / 255.0, overprint_pool)
    } else {
        None
    };
    let any_gs = gs_idx.is_some() || alpha_gs_idx.is_some();
    if any_gs {
        content.save_state();
        if let Some(idx) = gs_idx {
            let name = overprint_gs_name(idx);
            content.set_parameters(Name(name.as_bytes()));
        }
        if let Some(idx) = alpha_gs_idx {
            let name = overprint_gs_name(idx);
            content.set_parameters(Name(name.as_bytes()));
        }
    }

    // Issue 131 — closures for the run prologue (BT + font + colour)
    // and the per-glyph emit (Tm + Tj). Factored out so the upright-
    // punctuation path can stop the current BT, paint the upright
    // glyph in a fresh BT inside a `q <counter> cm ... Q` envelope,
    // and reopen a BT to resume the surrounding run.
    let begin_text_object =
        |content: &mut Content, intent: OutputIntent, color: &Color, font_size_pt: f32| {
            content.begin_text();
            content.set_font(Name(font_name.as_bytes()), font_size_pt);
            // Issue 75 — text fragments always take the pure-black
            // bypass regardless of the document's
            // `-gs-print-color-black-policy` value. `BlackPolicy::True`
            // is passed verbatim; the `is_text` flag is the load-
            // bearing argument here.
            set_fill_for_intent_color(
                color,
                intent,
                BlackPolicy::True,
                /* is_text = */ true,
                icc_registry,
                content,
            );
        };

    begin_text_object(
        content,
        intent,
        &first.glyph.color,
        first.glyph.font_size_pt,
    );
    let mut text_object_open = true;

    for f in run {
        let Fragment::Glyph(g) = f else { continue };
        // Issue 92 — apply the per-glyph baseline shift from
        // `vertical-align: sub | super | <length> | <percentage>`. PDF
        // y grows upward, so a positive shift (raise) lifts pdf_y. When
        // the shift is `0.0` (the WASM-parity baseline path) the
        // addition is bit-identical to the pre-Issue-92 emit.
        // Issue 362 — additionally apply the GPOS vertical placement
        // offset (mark / cursive attachment, sups/subs adjustments).
        // rustybuzz `y_offset` is +up, the same sign convention as
        // `baseline_shift_pt` here. Paint-time delta only: the pen
        // (`g.x` / cluster widths) never saw it. Zero offsets (every
        // glyph without GPOS attachment) keep the emit bit-identical.
        let pdf_y = glyph_baseline_pdf_y(g.y, ascent_pt, page_height)
            + g.glyph.baseline_shift_pt
            + g.glyph.gpos_y_offset_pt;
        // Issue 362 — the GPOS horizontal placement offset shifts the
        // painted position only (marks attach with negative offsets
        // pulling them back over their base); zero for the GPOS-less
        // baseline path.
        let paint_x = g.x + g.glyph.gpos_x_offset_pt;
        let orig_gid = u16::try_from(g.glyph.glyph_id & 0xffff).unwrap_or(0);
        // Translate to the post-subset GID — the emitted font dict
        // only carries GIDs the subsetter assigned, so an unmapped
        // original GID would render as `.notdef` (tofu) in every PDF
        // reader. The fallback to GID 0 (also `.notdef`) is defensive;
        // in production every used GID is registered.
        let new_gid = remapper.and_then(|r| r.get(orig_gid)).unwrap_or(0);
        let bytes = [(new_gid >> 8) as u8, (new_gid & 0xff) as u8];

        // Issue 131 — does THIS glyph need the upright counter-rotation
        // envelope? Only when (a) the parent writing-mode is vertical
        // AND (b) the glyph's source codepoint is in the upright-
        // punctuation set. Codepoint-less glyphs (multi-glyph cluster
        // tails, future hyphenation substitutions) take the regular
        // path — pragmatic narrowing per the Issue 131 deviation note.
        let upright = parent_writing_mode.is_vertical()
            && g.glyph
                .codepoint
                .is_some_and(otisk_text::is_upright_in_vertical_codepoint);

        if upright {
            // Close the current text object so `q`/`cm` are legal
            // (PDF 1.7 §8.5.3 — `q`/`Q`/`cm` cannot appear inside
            // BT/ET). Re-open after the upright glyph paints so the
            // remaining run continues from the same `Tf`/fill state
            // (which we re-issue in `begin_text_object`).
            if text_object_open {
                content.end_text();
                text_object_open = false;
            }
            content.save_state();
            // Issue 131 — per-glyph counter-rotation CTM. The parent
            // CTM is the page-level (or subtree-local) rotation
            // applied **outside** this stream; inside that envelope
            // we install an inverse rotation around the glyph's
            // PDF-space pen position `(g.x, pdf_y)` so the glyph
            // paints upright at the visual location the parent
            // rotation would have placed it. See module docs (and
            // the Issue 131 spec) for the matrix derivation.
            // Issue 362 — `paint_x` / `pdf_y` already carry the GPOS
            // placement offsets, so the envelope rotates around the
            // glyph's *painted* position.
            let ctm = upright_counter_rotation_ctm(parent_writing_mode, paint_x, pdf_y);
            content.transform(ctm);
            // Re-open a one-glyph text object at the LOCAL origin
            // — under the counter-rotation CTM, `Tm [1 0 0 1 0 0]`
            // places the glyph at the same final page-space point as
            // the rotated-run path would have.
            begin_text_object(content, intent, &g.glyph.color, g.glyph.font_size_pt);
            content.set_text_matrix([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
            content.show(Str(&bytes));
            content.end_text();
            content.restore_state();
            continue;
        }

        if !text_object_open {
            begin_text_object(
                content,
                intent,
                &first.glyph.color,
                first.glyph.font_size_pt,
            );
            text_object_open = true;
        }
        // Issue 330 — wrap the *synthesized* line-end break hyphen in a
        // `/Span << /ActualText <FEFF00AD> >> BDC … EMC` marked-content
        // span (PDF 32000-1 §14.9.4). ActualText-honouring extractors
        // (Acrobat, macOS Preview, poppler `pdftotext`) replace the
        // visible `-` glyph with U+00AD SOFT HYPHEN, which text search /
        // copy-paste treats as a join — the hyphenated word re-forms.
        // The wrap is minimal (exactly one glyph) and render-neutral
        // (BDC/EMC are no-ops for rasterisers), and it is legal inside
        // a BT/ET text object (§9.4 Table 107 allows marked-content
        // operators in text objects). Author-typed hyphens carry
        // `is_break_hyphen == false` and never get the wrap — the
        // WASM-parity baseline keys off this default for every fixture
        // that never hyphenates. The `TextStr` value serialises as the
        // UTF-16BE hex string `<FEFF00AD>` (deterministic, no escaping
        // ambiguity).
        let break_hyphen = g.glyph.is_break_hyphen;
        if break_hyphen {
            content
                .begin_marked_content_with_properties(Name(b"Span"))
                .properties()
                .actual_text(TextStr("\u{00AD}"));
        }
        // `set_text_matrix [1 0 0 1 tx ty]` places the next showing
        // operation at `(tx, ty)`. We re-issue it per glyph so PDF X
        // matches engine X exactly (see fn-level docs). Issue 362 —
        // `paint_x` carries the GPOS x placement offset.
        content.set_text_matrix([1.0, 0.0, 0.0, 1.0, paint_x, pdf_y]);
        content.show(Str(&bytes));
        if break_hyphen {
            content.end_marked_content();
        }
    }

    if text_object_open {
        content.end_text();
    }

    // Issue 182 — paint the run's text-decoration stroke after the
    // BT/ET text-object closes (PDF 1.7 §9.4.2 forbids `m`/`l`/`S`
    // inside a text object). The run-grouper guarantees every glyph
    // in `run` shares the same `text_decoration`, so the first glyph's
    // line drives the guard. Issue 380 — the emit helper itself splits
    // the run into per-baseline sub-runs and paints one stroke per
    // wrapped line at that line's baseline and x-extent.
    if matches!(
        first.glyph.text_decoration,
        otisk_style::computed::style::TextDecorationLine::Underline
            | otisk_style::computed::style::TextDecorationLine::LineThrough
            | otisk_style::computed::style::TextDecorationLine::Overline
    ) {
        emit_text_decoration_stroke(
            content,
            run,
            DecorationCtx {
                ascent_pt,
                page_height,
                intent,
                icc_registry,
                image_rects,
            },
        );
    }

    // Issue 77 / Issue 275 — close the ExtGState wrap if one was opened
    // above. The wrap covers either the overprint state (Issue 77), the
    // fill-alpha state (Issue 275), or both — `any_gs` is the load-
    // bearing test.
    if any_gs {
        content.restore_state();
    }
}

/// Issue 182 — paint the underline / line-through / overline stroke
/// for a glyph run. Called after the BT/ET text object closes so the
/// path-operator emission is legal under PDF 1.7 §9.4.2.
///
/// Issue 380 — a decorated span that wraps over several lines arrives
/// here as a single run (the run-grouper in [`scan_glyph_run`] groups
/// by font / colour / size / decoration but deliberately does NOT break
/// on baseline change, so a paragraph-long underlined `<span>` stays
/// one run). Painting one stroke for the whole run drew the decoration
/// only at the first line's baseline and stretched its x-extent from the
/// first glyph to the *last* line's end-x — every wrapped line below the
/// first lost its decoration and line 1's stroke ran off into the
/// gutter. We therefore split the run into per-baseline sub-runs (each a
/// maximal block of consecutive glyphs sharing the same engine `y`) and
/// emit one stroke per line, so every wrapped line carries its
/// decoration at its own baseline and x-extent. A single-line run yields
/// exactly one sub-run and the emitted bytes are unchanged (the
/// WASM-parity baseline keys off this).
///
/// Stroke width is `font_size × 0.06` (close to Chrome / Firefox
/// default for medium-weight text); the colour matches the run's
/// fill colour, mirroring CSS Text Decoration 4 §6 ("the
/// decoration takes its color from the `color` property").
/// Issue 380 / 381 — the run-invariant context for painting a
/// decoration stroke: the font ascent and page height that place the
/// stroke vertically, the output intent + ICC registry for stroke
/// colour, and (Issue 381) the page's image rects used to break the
/// stroke at atomic-inline edges. Bundled into one struct so the
/// per-line / per-segment splitters stay under the arg-count lint while
/// threading the same context unchanged.
#[derive(Clone, Copy)]
struct DecorationCtx<'a> {
    ascent_pt: f32,
    page_height: f32,
    intent: OutputIntent,
    icc_registry: Option<&'a otisk_color::IccProfileRegistry>,
    image_rects: &'a [(f32, f32, f32, f32)],
}

fn emit_text_decoration_stroke(content: &mut Content, run: &[Fragment], ctx: DecorationCtx<'_>) {
    // Walk the run splitting at each baseline (engine `y`) change. The
    // run scanner already pinned every other decoration-relevant field
    // (font / colour / size / decoration line / style / thickness /
    // underline-offset) constant across the whole run, so the per-line
    // sub-run inherits all of those from its own first glyph; only the
    // baseline `y` and the x-extent differ between lines. Comparing the
    // raw `f32` bits keeps the split deterministic and avoids an epsilon
    // tolerance that could merge two genuinely distinct baselines.
    let mut i = 0;
    while i < run.len() {
        let Fragment::Glyph(line_first) = &run[i] else {
            i += 1;
            continue;
        };
        let baseline_bits = line_first.y.to_bits();
        let mut j = i + 1;
        while j < run.len() {
            match &run[j] {
                Fragment::Glyph(g) if g.y.to_bits() == baseline_bits => j += 1,
                _ => break,
            }
        }
        emit_text_decoration_stroke_for_line(content, &run[i..j], line_first, ctx);
        i = j;
    }
}

/// Issue 380 — paint the decoration stroke for one wrapped line of a
/// decorated run. `line` is a maximal block of consecutive glyphs that
/// share the same baseline `y`; `first` is its first glyph.
///
/// Issue 381 — a single baseline can still contain an atomic inline
/// (inline `<svg>` / `<img>`) whose advance leaves a *horizontal gap*
/// between the glyph that precedes it and the glyph that follows it. The
/// atomic inline pushes no glyph of its own (the SVG is a separate
/// `Fragment::Image`, emitted before this line's glyphs), so the before-
/// and after-gap glyphs arrive here as one contiguous slice.
/// css-text-decor-3 §2 says the decoration must NOT paint across an
/// atomic inline, so we split this baseline into maximal segments,
/// breaking the run wherever an image rect (`image_rects`) sits *inside*
/// the inter-glyph gap and overlaps this baseline's vertical band. We
/// paint one stroke per segment, each stopping at the atomic inline's
/// edges.
///
/// Using the actual image rect — not a bare x-gap heuristic — is what
/// distinguishes an atomic-inline gap (image present) from an ordinary
/// hanging-punctuation / text-indent gap (Issues 307 / 308: a hung quote
/// leaves a same-baseline gap with NO image in it, and must stay ONE
/// stroke). A line with no overlapping image yields exactly one segment
/// and the emitted bytes are unchanged, preserving the WASM-parity
/// baseline.
fn emit_text_decoration_stroke_for_line(
    content: &mut Content,
    line: &[Fragment],
    first: &PlacedGlyph,
    ctx: DecorationCtx<'_>,
) {
    // The baseline's vertical band: the glyph's engine `y` is the line's
    // baseline-top; a font-size-tall band around it captures any inline
    // image whose box straddles this line. An image rect must overlap
    // this band to count as an in-line atomic inline (vs a block image on
    // another line). `first.y` is constant across the whole slice (the
    // caller already split per-baseline).
    let band_top = first.y - first.glyph.font_size_pt;
    let band_bottom = first.y + first.glyph.font_size_pt;
    let band_images: Vec<(f32, f32)> = ctx
        .image_rects
        .iter()
        .filter(|(_, iy, _, ih)| *iy < band_bottom && *iy + *ih > band_top)
        .map(|(ix, _, iw, _)| (*ix, *ix + *iw))
        .collect();

    let mut seg_start = 0;
    let mut pen_end = first.x + first.glyph.advance;
    let mut idx = 1;
    while idx < line.len() {
        let Fragment::Glyph(g) = &line[idx] else {
            idx += 1;
            continue;
        };
        // Break the run if an in-band image's horizontal extent falls
        // within the gap `(pen_end, g.x)` between the previous glyph's
        // end and this glyph's start — i.e. an atomic inline sat here.
        let crosses_atomic = g.x > pen_end
            && band_images
                .iter()
                .any(|(ix0, ix1)| *ix1 > pen_end && *ix0 < g.x);
        if crosses_atomic {
            emit_text_decoration_segment(content, &line[seg_start..idx], first, ctx);
            seg_start = idx;
        }
        pen_end = g.x + g.glyph.advance;
        idx += 1;
    }
    emit_text_decoration_segment(content, &line[seg_start..line.len()], first, ctx);
}

/// Issue 381 — paint the decoration stroke for one x-contiguous segment
/// of a baseline (an unbroken stretch of glyphs with no atomic inline in
/// between). `first` carries the per-run decoration attributes (line /
/// colour / style / thickness / underline-offset) — all constant across
/// the whole run by `scan_glyph_run` — and the segment's own first / last
/// glyph drive the x-extent so the stroke stops at the atomic inline's
/// edges. The hanging-punctuation / text-indent placement (Issues 307 /
/// 308) is honoured for free: each `PlacedGlyph.x` already carries the
/// hung / indented offset.
fn emit_text_decoration_segment(
    content: &mut Content,
    line: &[Fragment],
    first: &PlacedGlyph,
    ctx: DecorationCtx<'_>,
) {
    let DecorationCtx {
        ascent_pt,
        page_height,
        intent,
        icc_registry,
        image_rects: _,
    } = ctx;
    use otisk_style::computed::style::TextDecorationLine;
    use otisk_style::css::property::TextDecorationStyleValue;

    // First and last glyph X coords for THIS segment. The segment is
    // non-empty by construction (the splitter only calls us with a
    // `[i..j)` slice whose first element is a glyph and `j > i`).
    let Some(Fragment::Glyph(seg_first)) = line.first() else {
        return;
    };
    let Some(Fragment::Glyph(last)) = line.last() else {
        return;
    };
    let x_start = seg_first.x;
    let x_end = last.x + last.glyph.advance;
    if x_end <= x_start {
        return;
    }

    // Baseline (PDF y, +y up): page_height − (engine_y + ascent_pt).
    // Underline sits ~10% of font-size BELOW baseline (PDF y smaller
    // than baseline). Line-through sits mid-ascent. Overline sits
    // at top of cap-height.
    let baseline_pdf_y = glyph_baseline_pdf_y(first.y, ascent_pt, page_height);
    let font_size = first.glyph.font_size_pt;
    // Issue 227 — `text-underline-offset` overrides the UA heuristic
    // for the underline stroke. `None` (the spec `auto` value) keeps
    // the pre-Issue-227 `font_size × 0.1` distance below the baseline
    // so the WASM-parity baseline stays byte-identical; a `Some(pt)`
    // is the resolved length (CSS positive = farther below the
    // baseline → in PDF user space we subtract because +y is up).
    let underline_offset_pt = first.glyph.text_underline_offset.unwrap_or(font_size * 0.1);
    let y = match first.glyph.text_decoration {
        TextDecorationLine::Underline => baseline_pdf_y - underline_offset_pt,
        TextDecorationLine::LineThrough => baseline_pdf_y + font_size * 0.25,
        TextDecorationLine::Overline => baseline_pdf_y + ascent_pt - font_size * 0.05,
        TextDecorationLine::None => return,
    };
    // Issue 206 — `text-decoration-thickness`. `None` falls back to the
    // pre-Issue-206 UA heuristic (`font-size × 0.06`, floored at 0.5pt
    // so a 4pt font still produces a visible stroke). An explicit
    // length overrides it verbatim.
    let stroke_width = first
        .glyph
        .text_decoration_thickness
        .unwrap_or_else(|| (font_size * 0.06).max(0.5));
    // Issue 206 — `text-decoration-color`. `None` (the spec's
    // `currentColor` resolution) falls back to the run's fill colour,
    // matching CSS Text Decoration 4 §6 ("the decoration takes its
    // color from the `color` property") and the pre-Issue-206 byte
    // stream. `Some(_)` overrides the stroke colour.
    let stroke_color = first
        .glyph
        .text_decoration_color
        .as_ref()
        .unwrap_or(&first.glyph.color);

    content.save_state();
    set_stroke_for_intent_color(
        stroke_color,
        intent,
        BlackPolicy::True,
        /* is_text = */ true,
        icc_registry,
        content,
    );
    content.set_line_width(stroke_width);

    // Issue 206 — `text-decoration-style` selects the path geometry.
    // `Solid` (the spec initial value) paints one continuous stroke —
    // identical bytes to the pre-Issue-206 emit, preserving the WASM
    // parity baseline. `Double` paints two parallel strokes separated
    // by `stroke_width`. `Dotted` / `Dashed` install a PDF dash pattern
    // before the stroke. `Wavy` collapses to `Solid` for v1.
    match first.glyph.text_decoration_style {
        TextDecorationStyleValue::Solid | TextDecorationStyleValue::Wavy => {
            content.move_to(x_start, y);
            content.line_to(x_end, y);
            content.stroke();
        }
        TextDecorationStyleValue::Double => {
            // Two parallel strokes one stroke-width apart, centred on
            // the original y position (so the visual centre matches the
            // single-stroke variant).
            let offset = stroke_width;
            content.move_to(x_start, y + offset * 0.5);
            content.line_to(x_end, y + offset * 0.5);
            content.stroke();
            content.move_to(x_start, y - offset * 0.5);
            content.line_to(x_end, y - offset * 0.5);
            content.stroke();
        }
        TextDecorationStyleValue::Dotted => {
            // Dot diameter == stroke width; round caps render each
            // dash as a circle. PDF dash pattern: on `0`, off `2·w`.
            content.set_dash_pattern([0.0, stroke_width * 2.0], 0.0);
            content.set_line_cap(pdf_writer::types::LineCapStyle::RoundCap);
            content.move_to(x_start, y);
            content.line_to(x_end, y);
            content.stroke();
        }
        TextDecorationStyleValue::Dashed => {
            // Dash length == 2·w, gap == 2·w. Butt caps keep the dash
            // visible as a rectangle of the declared length.
            content.set_dash_pattern([stroke_width * 2.0, stroke_width * 2.0], 0.0);
            content.move_to(x_start, y);
            content.line_to(x_end, y);
            content.stroke();
        }
    }
    content.restore_state();
}

/// Issue 131 — per-glyph counter-rotation CTM for upright punctuation
/// in vertical writing modes.
///
/// The parent CTM (Issue 128's page envelope or Issue 129's per-subtree
/// envelope) rotates the entire stream 90°. To paint **this** glyph
/// upright at the same final page-space location, we install the
/// inverse rotation around the glyph's PDF-space pen position
/// `(gx, gy)`.
///
/// ## Matrix derivation
///
/// Let parent = `[a, b, c, d, e, f]` so a point `(x, y)` maps to
/// `(a·x + c·y + e, b·x + d·y + f)`. For `vertical-rl` parent =
/// `[0, -1, 1, 0, dx, dy]`, the glyph's `(gx, gy)` lands at
/// `(gy + dx, -gx + dy)`. To paint upright there from inside the
/// envelope we want `parent × counter = translate(gy + dx, -gx + dy)`.
/// Solving (see source) gives counter = `[0, 1, -1, 0, gx, gy]`.
///
/// For `vertical-lr` parent = `[0, 1, -1, 0, dx, dy]`, the analogous
/// solve gives counter = `[0, -1, 1, 0, gx, gy]`. Both arms produce a
/// 90° rotation that's the exact inverse of the parent's rotation,
/// post-translated by the glyph's pre-rotation PDF position.
///
/// Callers in `HorizontalTb` mode never invoke this helper — the
/// upright path is gated on `parent_writing_mode.is_vertical()` in
/// [`emit_glyph_run`].
fn upright_counter_rotation_ctm(
    parent_writing_mode: WritingModeValue,
    gx: f32,
    gy: f32,
) -> [f32; 6] {
    match parent_writing_mode {
        // Parent rotates 90° CW (`[0, -1, 1, 0, …]`); counter is the
        // inverse: 90° CCW. Translation lands the glyph at its
        // pre-rotation PDF pen position.
        WritingModeValue::VerticalRl | WritingModeValue::SidewaysRl => {
            [0.0, 1.0, -1.0, 0.0, gx, gy]
        }
        // Parent rotates 90° CCW (`[0, 1, -1, 0, …]`); counter is the
        // inverse: 90° CW.
        WritingModeValue::VerticalLr | WritingModeValue::SidewaysLr => {
            [0.0, -1.0, 1.0, 0.0, gx, gy]
        }
        // Defensive — `HorizontalTb` callers never reach this helper.
        // Return an identity-with-translate so the call-site stays
        // structurally valid if a future seam ever invokes it.
        _ => [1.0, 0.0, 0.0, 1.0, gx, gy],
    }
}

/// Engine `glyph.y` is the line-top y (`+y` down); PDF wants the baseline
/// in `+y`-up space. The font's ascent (in points) lifts us from line-top
/// to baseline in engine space; flipping subtracts the result from the
/// page height.
fn glyph_baseline_pdf_y(engine_y: f32, ascent_pt: f32, page_height: f32) -> f32 {
    page_height - (engine_y + ascent_pt)
}

/// Resolve the ascent (in points) of the font at `font_index` in
/// `fonts_used`, scaled to `font_size_pt`. Falls back to a sensible
/// approximation (`font_size * 0.8`) if the face is missing or has a
/// degenerate `units_per_em` of 0 — Phase 1 never hits that path in
/// practice (the bundled Noto Sans declares `upem=1000`).
fn font_ascent_pt(fonts_used: &[Arc<FontFace>], font_index: usize, font_size_pt: f32) -> f32 {
    let Some(face) = fonts_used.get(font_index) else {
        return font_size_pt * 0.8;
    };
    let upem = f32::from(face.face.units_per_em());
    if upem == 0.0 {
        return font_size_pt * 0.8;
    }
    f32::from(face.face.ascender()) * font_size_pt / upem
}

/// Convert an 8-bit-per-channel sRGB triple to the `[0.0, 1.0]` floats
/// PDF's `rg` / `RG` operators expect. Bit-identical output across runs
/// because integer-to-float conversion of `u8` is a constant expression.
fn rgb_to_unit(c: Rgb) -> (f32, f32, f32) {
    (
        f32::from(c.r) / 255.0,
        f32::from(c.g) / 255.0,
        f32::from(c.b) / 255.0,
    )
}

/// Issue 367 — the unit-square `cm` coefficients `[a b c d e f]`
/// (`W = H = 1`, origin at `(0, 0)`) that remap a PDF image XObject so
/// the resolved [`ImagePlacementOrientation`] paints upright.
///
/// Derivation: start from the identity placement (image-space `(u, v)`,
/// `v = 1` is the stored top row) and rotate the displayed content
/// **clockwise** by `quarter_turns × 90°` about the unit-square centre,
/// then optionally mirror horizontally — exactly the order
/// [`ImagePlacementOrientation`] documents. The eight results are the
/// dihedral symmetries of the unit square; for the EXIF default they
/// reproduce the canonical TIFF Orientation 1–8 matrices. All entries
/// are `0` / `±1`, so the placement stays integer-exact (deterministic
/// native↔WASM).
fn orientation_unit_cm(orientation: otisk_page::fragment::ImagePlacementOrientation) -> [f32; 6] {
    use otisk_page::fragment::ImagePlacementOrientation;
    let ImagePlacementOrientation {
        quarter_turns,
        flip_horizontal,
    } = orientation;
    // [a, b, c, d, e, f] for each clockwise quarter-turn, no flip.
    let base = match quarter_turns % 4 {
        0 => [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
        1 => [0.0, -1.0, 1.0, 0.0, 0.0, 1.0],
        2 => [-1.0, 0.0, 0.0, -1.0, 1.0, 1.0],
        _ => [0.0, 1.0, -1.0, 0.0, 1.0, 0.0], // 3
    };
    if !flip_horizontal {
        return base;
    }
    // Mirror the *displayed* (already-rotated) image horizontally: apply
    // a horizontal flip about the unit-square centre to the OUTPUT of
    // `base`. In unit space the output flip maps (x, y) -> (1 - x, y),
    // so x' = -(a·u + c·v + e) + 1 and y' is unchanged:
    //   cm_flip = [-a, b, -c, d, 1 - e, f].
    let [a, b, c, d, e, f] = base;
    [-a, b, -c, d, 1.0 - e, f]
}

/// Emit a `Fragment::Image` (Issue 42) into the content stream.
///
/// The image XObject lives in `/Resources /XObject /IM<image_idx>`
/// (registered by [`super::emit::write_all_images`]). Each PDF image
/// XObject is unit-sized (`[0..1] × [0..1]`), so we use a `cm` matrix
/// to scale to `(im.w, im.h)` and translate to `(im.x, pdf_y)`. PDF's
/// `+y` is up; the engine's `+y` is down. The flip is the same one
/// `emit_rect` performs.
///
/// Issue 367 — when the fragment carries a non-identity
/// [`ImagePlacementOrientation`] (from the source EXIF tag or the CSS
/// `image-orientation` property) the unit-square orientation matrix is
/// pre-composed into the placement `cm` so the JPEG sample stream paints
/// upright. The embedded JPEG bytes stay byte-for-byte passthrough —
/// orientation is purely a placement transform. `(im.w, im.h)` already
/// carry the orientation-corrected display size (the 90°/270° axis swap
/// is resolved at box-tree build time).
///
/// When `clip_box` is `Some`, we install a clip path matching the
/// content box before painting and restore the graphics state after,
/// so a `Cover` / `None` overflow stays inside the element.
fn emit_image(content: &mut Content, im: &ImageFragment, page_height: f32) {
    if im.w <= 0.0 || im.h <= 0.0 {
        return;
    }
    let name_str = format!("IM{}", im.image_idx.0);
    let pdf_y = page_height - im.y - im.h;
    content.save_state();
    // Optional clip — install the content-box rectangle as the
    // current clip path. PDF `W n` (clip path + no paint) is what we
    // need here.
    if let Some((cx, cy, cw, ch)) = im.clip_box {
        let cpdf_y = page_height - cy - ch;
        content.rect(cx, cpdf_y, cw, ch);
        content.clip_nonzero();
        // PDF requires a path operator after `W` that does not paint —
        // `n` (no-op) is the standard pairing.
        content.end_path();
    }
    // PDF image XObjects are unit-sized in their own coordinate space.
    // The base placement is cm = [w 0 0 h x y]; the orientation
    // unit-cm pre-multiplies into it. General form (scaling the unit
    // matrix by the dest rect): [a·w, b·h, c·w, d·h, x + e·w, pdf_y +
    // f·h].
    let [a, b, c, d, e, f] = orientation_unit_cm(im.orientation);
    content.transform([
        a * im.w,
        b * im.h,
        c * im.w,
        d * im.h,
        im.x + e * im.w,
        pdf_y + f * im.h,
    ]);
    content.x_object(Name(name_str.as_bytes()));
    content.restore_state();
}

/// Emit one [`Fragment::BackgroundImage`] (Issue 43).
///
/// Two emit paths:
///
/// * **`NoRepeat`** — single `Do` of the image XObject at the resolved
///   tile rectangle, clipped to the box. Sequence:
///   `q clip_rect re W n [tile_w 0 0 tile_h tile_x tile_y] cm /IMx Do
///   Q`. The clip rect is `(clip_x, clip_y, clip_w, clip_h)` in
///   page-space (PDF y-up) so the tile may overshoot the box (e.g.
///   `cover` mode) without painting outside.
/// * **`Repeat` / `RepeatX` / `RepeatY`** — install a PDF tiling
///   pattern via the `/Pattern` colour space and fill the clipped
///   box rectangle. The pattern's resource name is `/BGP<n>` for the
///   n-th repeating background fragment on this page (allocated by
///   [`super::refs::PageRefs::allocate`]).
///   Sequence: `q clip_rect re W n cs /Pattern scn /BGP<n>
///   clip_rect re f Q`. The pattern's content stream itself contains
///   just `q [tile_w 0 0 tile_h 0 0] cm /IMx Do Q`; XStep / YStep are
///   set per axis so `RepeatX` is the same pattern with `YStep =
///   huge sentinel` (no vertical repeat) and `RepeatY` is the
///   mirror.
fn emit_background_image(
    content: &mut Content,
    bi: &BackgroundImageFragment,
    page_height: f32,
    bg_pattern_idx: &mut usize,
) {
    if bi.clip_w <= 0.0 || bi.clip_h <= 0.0 || bi.tile_w <= 0.0 || bi.tile_h <= 0.0 {
        // NoRepeat with zero-area tile still needs to advance the
        // index for repeating tiles — but NoRepeat doesn't consume an
        // index. Bail without touching it.
        return;
    }
    let clip_pdf_y = page_height - bi.clip_y - bi.clip_h;
    match bi.tile {
        BackgroundTile::NoRepeat => {
            let name_str = format!("IM{}", bi.image_idx.0);
            let tile_pdf_y = page_height - bi.tile_y - bi.tile_h;
            content.save_state();
            content.rect(bi.clip_x, clip_pdf_y, bi.clip_w, bi.clip_h);
            content.clip_nonzero();
            content.end_path();
            content.transform([bi.tile_w, 0.0, 0.0, bi.tile_h, bi.tile_x, tile_pdf_y]);
            content.x_object(Name(name_str.as_bytes()));
            content.restore_state();
        }
        BackgroundTile::Repeat
        | BackgroundTile::RepeatX
        | BackgroundTile::RepeatY
        | BackgroundTile::Axes { .. } => {
            let name = format!("BGP{}", *bg_pattern_idx);
            *bg_pattern_idx += 1;
            content.save_state();
            content.rect(bi.clip_x, clip_pdf_y, bi.clip_w, bi.clip_h);
            content.clip_nonzero();
            content.end_path();
            content.set_fill_color_space(pdf_writer::types::ColorSpaceOperand::Pattern);
            content.set_fill_pattern(std::iter::empty::<f32>(), Name(name.as_bytes()));
            content.rect(bi.clip_x, clip_pdf_y, bi.clip_w, bi.clip_h);
            content.fill_nonzero();
            content.restore_state();
        }
    }
}

/// Issue 439 — emit one `Fragment::Gradient` (linear-gradient
/// background) into the content stream.
///
/// Installs the `/GRAD<n>` axial shading pattern (allocated +
/// written by [`super::emit::write_all_gradient_shadings`]) as the
/// fill pattern and fills the box clip rect with it — the rect doubles
/// as the clip so a `cover`-sized gradient never paints outside the
/// box. Sequence:
/// `q clip_rect re W n cs /Pattern scn /GRAD<n> clip_rect re f Q`.
///
/// Uniform per-layer translucency (every stop sharing one `a < 255`,
/// e.g. an `rgba(…, 0.5)` ramp) composites via a `/ca` ExtGState,
/// consistent with rgba solid backgrounds (Issue 427). A shading dict
/// has no alpha channel, so per-stop varying alpha (a `transparent` →
/// opaque ramp) cannot be expressed with a single `/ca`; that case
/// would need a soft-mask luminosity group and is deferred (none of the
/// §439 fixtures exercise it).
fn emit_gradient(
    content: &mut Content,
    g: &otisk_page::fragment::GradientFragment,
    page_height: f32,
    gradient_idx: &mut usize,
    overprint_pool: &mut Vec<OverprintGState>,
) {
    if g.clip_w <= 0.0 || g.clip_h <= 0.0 {
        return;
    }
    use otisk_style::computed::style::Gradient;
    let stops = match &g.gradient {
        Gradient::Linear { stops, .. }
        | Gradient::Radial { stops, .. }
        | Gradient::Conic { stops, .. } => stops,
    };
    if stops.len() < 2 {
        return;
    }
    let name = format!("GRAD{}", *gradient_idx);
    *gradient_idx += 1;
    let clip_pdf_y = page_height - g.clip_y - g.clip_h;
    content.save_state();
    // Uniform layer alpha (Issue 427 parity): apply `/ca` + `/CA` when
    // every stop shares one translucent alpha.
    let first_a = stops[0].color.alpha_u8();
    let uniform_alpha = stops.iter().all(|s| s.color.alpha_u8() == first_a);
    if uniform_alpha && first_a < 255 {
        let alpha_f = f32::from(first_a) / 255.0;
        if let Some(gs_idx) = opacity_gs_for_alpha(alpha_f, overprint_pool) {
            let gs_name = overprint_gs_name(gs_idx);
            content.set_parameters(Name(gs_name.as_bytes()));
        }
    }
    content.rect(g.clip_x, clip_pdf_y, g.clip_w, g.clip_h);
    content.clip_nonzero();
    content.end_path();
    content.set_fill_color_space(pdf_writer::types::ColorSpaceOperand::Pattern);
    content.set_fill_pattern(std::iter::empty::<f32>(), Name(name.as_bytes()));
    content.rect(g.clip_x, clip_pdf_y, g.clip_w, g.clip_h);
    content.fill_nonzero();
    content.restore_state();
}

/// Emit one `box-shadow` fragment (Issue 41).
///
/// Two paths:
///
/// * **Sharp** (`blur_radius == 0`): trace + fill a rounded-rect path
///   using the same Bézier math as the rounded-border emitter. This
///   path is byte-deterministic and adds no XObjects, so it costs
///   roughly what a `Fragment::Rect` costs.
/// * **Blurred** (`blur_radius > 0`): emit a `q cm /SX<idx> Do Q`
///   sequence that draws the pre-rasterised image XObject (produced
///   by [`crate::pdf::shadow::build_shadow_images`]) at the bitmap's
///   page-space rectangle. The image XObject + its SMask are written
///   by the PDF emitter; this function only emits the content-stream
///   reference. `shadow_image_idx` is the running index of the next
///   blurred shadow on the page; we bump it on every *rasterising*
///   blurred emit so the resource name matches the slot's allocation
///   order. Issue 424 — blurred shadows that
///   [`crate::pdf::shadow::shadow_rasterises`] rejects (padded bitmap
///   over `SHADOW_MAX_DIM`) produce no XObject, so they emit nothing
///   here (no `Do`, no index bump); otherwise every later `/SXn`
///   reference would shift by one and the last name would dangle.
#[allow(clippy::too_many_arguments)]
fn emit_shadow(
    content: &mut Content,
    s: &ShadowFragment,
    page_height: f32,
    shadow_image_idx: &mut usize,
    intent: OutputIntent,
    policy: BlackPolicy,
    icc_registry: Option<&otisk_color::IccProfileRegistry>,
    gs_pool: &mut Vec<OverprintGState>,
    envelope_alpha: f32,
) {
    // The colour's own alpha (`rgba(…)`, `color-mix(… transparent)`)
    // rides in a `/ca` ExtGState around the paint: it multiplies the
    // blurred bitmap's soft mask, and the sharp path's fill. A `/ca`
    // replaces the one an enclosing `opacity` envelope set, so it carries
    // the product with `envelope_alpha` (as the preview multiplies the
    // two). Opaque colours set nothing: the envelope's `/ca` stays.
    // (A fully transparent shadow still paints, at `/ca 0`, so a blurred
    // one keeps its `/SXn` slot in step with the bitmap builder.)
    let alpha_gs = match s.color.alpha_u8() {
        255 => None,
        a => opacity_gs_for_alpha(f32::from(a) / 255.0 * envelope_alpha, gs_pool),
    };
    let set_alpha = |content: &mut Content| {
        if let Some(idx) = alpha_gs {
            content.set_parameters(Name(overprint_gs_name(idx).as_bytes()));
        }
    };
    if s.blur_radius <= 0.0 {
        // Sharp shadow — emit a filled rounded-rect (or plain rect if
        // every corner is square). Issue 98 — the typed-`Color` fill
        // dispatcher reaches the sharp-path emit so a
        // `box-shadow: 0 4pt 8pt cmyk(...)` declaration lands verbatim
        // in the fill operator under a CMYK output intent.
        content.save_state();
        set_alpha(content);
        emit_sharp_shadow(content, s, page_height, intent, policy, icc_registry);
        content.restore_state();
        return;
    }
    // Issue 424 — the XObject builder (`build_shadow_images_with_intent`)
    // allocates an `SX{n}` slot only for shadows that actually
    // rasterise; a blurred shadow whose padded bitmap exceeds
    // `SHADOW_MAX_DIM` produces no image. Consult the same shared
    // predicate here and skip the fragment entirely — no `Do`, no
    // index bump — so the remaining names stay paired with their
    // bitmaps and no reference dangles. The drop is surfaced by the
    // pipeline as a `W0031 ShadowRasterLimitExceeded` diagnostic.
    if !crate::pdf::shadow::shadow_rasterises(s) {
        return;
    }
    // Blurred shadow — emit a Do reference to the pre-built image
    // XObject, placed on the rect its bitmap covers (the same helper
    // the bitmap builder sizes it with).
    let Some((bx, by, bw, bh)) = crate::pdf::shadow::shadow_bitmap_rect(s) else {
        return;
    };
    // PDF y-up flip — same convention as `emit_rect`.
    let pdf_y = page_height - by - bh;
    let name_str = format!("SX{}", *shadow_image_idx);
    *shadow_image_idx += 1;
    content.save_state();
    set_alpha(content);
    // PDF image XObjects are unit-sized; the cm matrix scales them to
    // the bitmap's pixel bounds and translates to (bx, pdf_y).
    content.transform([bw, 0.0, 0.0, bh, bx, pdf_y]);
    content.x_object(Name(name_str.as_bytes()));
    content.restore_state();
}

/// Emit a sharp `box-shadow` — `blur_radius == 0` filled path.
///
/// When every corner radius is zero the path is a plain rectangle
/// (same op sequence as a [`Fragment::Rect`]). When any corner is
/// rounded we trace the standard `m`/`l`/`c`/`h`/`f` rounded-rect
/// path with [`BEZIER_CIRCLE_K`] as the magic constant — identical
/// path layout to the border emitter, just filled instead of stroked.
fn emit_sharp_shadow(
    content: &mut Content,
    s: &ShadowFragment,
    page_height: f32,
    intent: OutputIntent,
    policy: BlackPolicy,
    icc_registry: Option<&otisk_color::IccProfileRegistry>,
) {
    if !s.inset && (s.w <= 0.0 || s.h <= 0.0) {
        return;
    }
    let pdf_y = page_height - s.y - s.h;
    content.save_state();
    // The cut (CSS Backgrounds 3 §7.1), as a vector clip: an outer
    // shadow is clipped to everything outside the border box (even-odd
    // between a rect around both and the box), an inset one to the
    // padding box, where it fills the padding box minus the hole.
    if let Some(c) = s.clip {
        let trace = |content: &mut Content, x: f32, y: f32, w: f32, h: f32, radii: BorderRadii| {
            otisk_layout::path::trace_rounded_rect(
                &mut ContentSink(content),
                otisk_layout::path::RoundedRect {
                    left: x,
                    right: x + w,
                    top: page_height - y,
                    bottom: page_height - (y + h),
                    radii,
                    axis: otisk_layout::path::YAxis::Up,
                },
            );
        };
        if s.inset {
            trace(content, c.x, c.y, c.w, c.h, c.radii);
            content.clip_nonzero();
            content.end_path();
            set_fill_for_intent_color(&s.color, intent, policy, false, icc_registry, content);
            content.rect(c.x, page_height - c.y - c.h, c.w, c.h);
            if s.w > 0.0 && s.h > 0.0 {
                trace(content, s.x, s.y, s.w, s.h, s.radii);
            }
            content.fill_even_odd();
            content.restore_state();
            return;
        }
        let x0 = s.x.min(c.x) - 1.0;
        let y0 = s.y.min(c.y) - 1.0;
        let x1 = (s.x + s.w).max(c.x + c.w) + 1.0;
        let y1 = (s.y + s.h).max(c.y + c.h) + 1.0;
        content.rect(x0, page_height - y1, x1 - x0, y1 - y0);
        trace(content, c.x, c.y, c.w, c.h, c.radii);
        content.clip_even_odd();
        content.end_path();
    }
    // Issue 98 (closes DEVIATIONS 73.D) — dispatch the sharp-shadow
    // fill through the typed-`Color` helper so a `box-shadow:
    // … cmyk(...)` declaration lands verbatim in the fill operator
    // under a CMYK output intent. Reuses the Issue 96 helper — the
    // spec mandates "shadow paint usually uses fill operators … so the
    // existing `set_fill_for_intent_color` should be reusable there".
    set_fill_for_intent_color(
        &s.color,
        intent,
        policy,
        /* is_text = */ false,
        icc_registry,
        content,
    );
    if !s.radii.any_rounded() {
        // Plain rectangle — fastest path.
        content.rect(s.x, pdf_y, s.w, s.h);
        content.fill_nonzero();
        content.restore_state();
        return;
    }
    // GH issue #30 — the rounded silhouette, traced by the shared
    // `otisk_layout::path` tracer rather than a fourth hand-copy of it.
    // The y-up edges are computed here, as they always were
    // (`page_height - s.y` is not the same float as `pdf_y + h`), and
    // only handed over; the tracer never re-derives them, so the emitted
    // coordinates are unchanged.
    otisk_layout::path::trace_rounded_rect(
        &mut ContentSink(content),
        otisk_layout::path::RoundedRect {
            left: s.x,
            right: s.x + s.w,
            top: page_height - s.y,
            bottom: page_height - (s.y + s.h),
            radii: s.radii,
            axis: otisk_layout::path::YAxis::Up,
        },
    );
    content.fill_nonzero();
    content.restore_state();
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
#[path = "content_tests.rs"]
mod content_tests;

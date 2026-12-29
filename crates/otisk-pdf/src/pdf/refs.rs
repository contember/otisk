//! Indirect-object allocation for the Phase 1 RGB PDF emitter.
//!
//! Same pattern as `archive/phase0-spikes/spike-pdfx4/src/main.rs::Refs`: a single
//! struct that owns every `Ref` the emitter hands out, so the cross-
//! reference graph is auditable in one place. The Phase 1 surface is a
//! strict subset of the PDF/X-4 spike's: we keep catalog / page tree /
//! page / contents / info; we drop metadata (no XMP), ICC stream, ICC
//! colour space, tint function, and separation colour space.
//!
//! Fonts are allocated lazily per-face. [`PageRefs`] owns the document-
//! wide refs; each font face gets its own [`FontRefs`] tuple pushed onto
//! [`PageRefs::fonts`] in the order the emitter visits them, so the
//! generated `/F<n>` resource names line up with the font index.

use pdf_writer::Ref;

/// Document-wide indirect-object IDs for one PDF.
///
/// Constructed by [`PageRefs::allocate`], which assigns sequential
/// references starting at 1 — the same order spike-pdfx4 uses, so the
/// xref table is comparable between the two crates.
///
/// Issue 35 turned the single-page-only emitter into a multi-page one
/// by widening `page` / `contents` into [`Vec`]s of [`PerPageRefs`].
/// The allocation order for a **single-page** document is
/// byte-identical to the Phase 1 layout — `catalog`, `page_tree`,
/// `page[0]`, `contents[0]`, `info`, `metadata`, `icc_stream`,
/// `fonts` — so the WASM parity SHA-256s carry over. A multi-page
/// document interleaves the per-page refs after `page_tree` and
/// shifts `info` / `metadata` / `icc_stream` / `fonts` accordingly.
pub struct PageRefs {
    /// `/Catalog` root object.
    pub catalog: Ref,
    /// `/Pages` root node.
    pub page_tree: Ref,
    /// One `/Page` + `/Contents` ref pair per page in document order.
    /// `pages.len()` matches the [`otisk_page::Document::pages`] length
    /// it was allocated for. Always non-empty (a zero-page allocation
    /// is rejected upstream).
    pub pages: Vec<PerPageRefs>,
    /// `/Info` document-information dictionary.
    pub info: Ref,
    /// XMP metadata stream — required by PDF/X-4 (`pdfxid:GTS_PDFXVersion`
    /// + friends live here). Referenced from `/Catalog /Metadata`.
    pub metadata: Ref,
    /// `/DestOutputProfile` ICC stream — the sRGB ICC blob the Output
    /// Intent points at. PDF/X-4 (ISO 15930-7:2010) requires it whenever
    /// the document uses any device-dependent colour space; we always
    /// emit `DeviceRGB`, so we always emit this.
    pub icc_stream: Ref,
    /// Per-font reference bundles, in the order the emitter writes them.
    /// The slot index doubles as the resource name suffix (`/F0`, `/F1`,
    /// …).
    pub fonts: Vec<FontRefs>,
    /// Per-page shadow image refs (Issue 41 — blurred `box-shadow`).
    /// `shadow_images_per_page[i][j]` is the (image, smask) ref pair
    /// for the j-th blurred shadow on page i. Sharp shadows
    /// (`blur_radius == 0`) are emitted directly into the content
    /// stream as filled rounded-rect paths and don't allocate refs.
    ///
    /// Documents with no shadows on any page leave every inner Vec
    /// empty, no Refs are allocated, and the numbering is byte-
    /// identical to the Phase 1 / Issue 35 layout — the WASM parity
    /// SHA-256 gate keys off this.
    pub shadow_images_per_page: Vec<Vec<ShadowImageRefs>>,
    /// Issue 42 — document-wide image XObject refs, one per
    /// deduplicated source image. `embedded_images[i].image` is
    /// referenced from the content stream as `/IM<i>`; the optional
    /// `smask` ref is allocated only for PNGs whose decoded alpha
    /// channel had at least one translucent pixel.
    ///
    /// Documents with no `<img>` elements leave the vector empty and
    /// no refs are allocated — the numbering is byte-identical to
    /// the pre-Issue-42 layout for shadow- and image-free fixtures
    /// (the WASM parity SHA-256 gate keys off this invariant).
    pub embedded_images: Vec<EmbeddedImageRefs>,
    /// Issue 43 — per-page tiling-pattern refs. One [`Ref`] per
    /// `Fragment::BackgroundImage` with a repeating tile mode on each
    /// page; the j-th repeating background-image fragment on page i
    /// references the pattern via the resource name `/BGP<j>` and the
    /// pattern's PDF object is `background_patterns_per_page[i][j]`.
    /// `NoRepeat` fragments do **not** allocate a pattern ref — they
    /// emit a direct `Do /IM<idx>` from the content stream.
    ///
    /// Documents without any background-image declaration leave every
    /// inner vec empty so the WASM-parity SHA-256 baseline preserves
    /// byte-identical output for the seed corpus.
    pub background_patterns_per_page: Vec<Vec<Ref>>,
    /// Issue 53 — per-page link-annotation refs. One [`Ref`] per
    /// emitted `Fragment::Link` on each page; the j-th link on
    /// page i lives at `link_annots_per_page[i][j]` and the
    /// matching `/Annots` array on the page-dict references it
    /// directly.
    ///
    /// Documents without any `<a href>` element leave every inner
    /// vec empty so the WASM-parity SHA-256 baseline preserves
    /// byte-identical output for the seed corpus.
    pub link_annots_per_page: Vec<Vec<Ref>>,
    /// Issue 54 — `/Outlines` root indirect object ref. `Some`
    /// when the document carries at least one `<h1>`–`<h6>`
    /// heading and the PDF emit pass will write a bookmark tree;
    /// `None` when the document has no headings and the catalog
    /// omits the `/Outlines` entry entirely (this is the byte-
    /// identical pre-Issue-54 path — the WASM-parity SHA-256
    /// baseline keys off it).
    pub outline_root: Option<Ref>,
    /// Issue 54 — one indirect ref per outline item, in document
    /// order. `outline_items.len()` matches
    /// [`otisk_page::Document::outline`] length. Empty when
    /// [`Self::outline_root`] is `None`.
    pub outline_items: Vec<Ref>,
    /// Issue 79 — per-pool-entry ICC profile stream refs. One
    /// indirect object per unique profile blob in
    /// [`otisk_box_tree::tree::BoxArena::icc_pool`]; the j-th image's
    /// `/ColorSpace [/ICCBased <ref>]` array references
    /// `image_icc_profiles[arena.images[j].icc_pool_idx]`.
    ///
    /// Documents without any `<img>` element leave the vec empty and
    /// no refs are allocated, preserving the pre-Issue-79 numbering
    /// byte-for-byte (the WASM-parity SHA-256 baseline keys off this
    /// invariant — none of the 5 baseline fixtures embed an image).
    pub image_icc_profiles: Vec<Ref>,
    /// Issue 80 — per-page form-XObject refs for `mix-blend-mode`
    /// transparency groups. `blend_groups_per_page[i][j]` is the
    /// indirect ref the j-th group on page i lives under; the PDF
    /// emit pass writes one `/Type /XObject /Subtype /Form /Group
    /// /S /Transparency /I true /K false` object per slot and the
    /// page's resource dict references it as `/BG<j>`.
    ///
    /// Documents without any `mix-blend-mode` declaration leave every
    /// inner vec empty and no refs are allocated, preserving the
    /// pre-Issue-80 numbering byte-for-byte (the WASM-parity SHA-256
    /// baseline keys off this invariant — none of the 5 baseline
    /// fixtures declares a non-`Normal` blend mode).
    pub blend_groups_per_page: Vec<Vec<Ref>>,
    /// The indirect `/Resources` dictionary the group forms on page `i`
    /// share, `None` for a page without groups. Filled from
    /// [`Self::tail_alloc`] by [`Self::allocate_group_resources`].
    pub group_resources_per_page: Vec<Option<Ref>>,
    /// Issue 105 — indirect DeviceN colour-space object backing the
    /// `/All_registration` resource name. PDF/A-4 §6.2.4.4 testNumber 1
    /// requires a `/Colorants` attrs entry mapping every DeviceN
    /// colorant to a Separation colour-space array; pdf-writer 0.14's
    /// typed `Colorants` writer (`TypedDict<Dict>`) constrains entry
    /// values to `Dict`, so an inline Separation array cannot be
    /// written through the public API. The workaround: move the whole
    /// DeviceN colour-space array into an indirect object the page
    /// resource dict references via `Ref`, and write its bytes by hand
    /// (including the attrs dict + Colorants entry + inline Separation
    /// array) using pdf-writer's lower-level `Obj` / `Array` / `Dict`
    /// primitives. Allocated only when at least one page declares
    /// `marks: registration`; `None` otherwise.
    pub registration_devicen_cs: Option<Ref>,
    /// Issue 439 — per-page linear-gradient shading refs. One
    /// [`GradientShadingRefs`] per `Fragment::Gradient` on each page;
    /// the j-th gradient on page i references the shading pattern via
    /// the resource name `/GRAD<j>` and the pattern's PDF object is
    /// `gradient_shadings_per_page[i][j].pattern`.
    ///
    /// These refs are allocated from [`Self::tail_alloc`] *after* every
    /// other pre-allocation tier (the same cursor the SVG splice bumps),
    /// so a document with zero gradients keeps byte-identical numbering
    /// to the pre-Issue-439 layout — the WASM-parity SHA-256 baseline is
    /// unaffected.
    pub gradient_shadings_per_page: Vec<Vec<GradientShadingRefs>>,
    /// Issue 234 (M3) — per-page soft-mask refs. One
    /// [`SoftMaskRefs`] per entry of `otisk_page::Page::soft_masks`; the
    /// i-th mask on page p is referenced from the `/SMask` of the
    /// `/ExtGState` its group's `Do` uses, and its coverage plane from the
    /// mask form's own `/Resources /XObject /MSKP<i>`.
    ///
    /// Allocated from [`Self::tail_alloc`] *after* every other tier (the
    /// same cursor the gradient shadings and the SVG splice bump), so a
    /// mask-free document keeps byte-identical numbering — the WASM-parity
    /// SHA-256 baseline depends on it (masking plan §5.4).
    pub mask_groups_per_page: Vec<Vec<SoftMaskRefs>>,
    /// Issue 234 (M7) — the document's single inverting transfer function
    /// `<< /FunctionType 2 /Domain [0 1] /Range [0 1] /C0 [1] /C1 [0]
    /// /N 1 >>`, i.e. `y = 1 - x`.
    ///
    /// `Some` only when at least one mask stack composites a layer with
    /// `mask-composite: subtract`, which reaches `s * (1 - d)` by putting
    /// this function in the nested soft mask's `/TR` (masking plan §A4).
    /// One object per document, shared by every such boundary.
    pub mask_invert_transfer: Option<Ref>,
    /// Issue 253 (Phase 8) — the `Allocator` state at the end of every
    /// pre-allocation tier. Callers that need to allocate additional
    /// indirect refs after [`PageRefs::allocate`] returns (the SVG
    /// Form XObject splice from
    /// [`crate::svg_emit::emit::emit_svg_form_xobject`] in particular)
    /// continue bumping this allocator so the new refs land strictly
    /// after every pre-allocated Ref. Documents with zero SVG `<img>`
    /// elements never touch this field; the existing 5-fixture WASM
    /// parity baseline produces byte-identical output regardless.
    pub tail_alloc: Allocator,
}

/// One pair of indirect refs per emitted page: the `/Page` dict itself
/// and its `/Contents` stream.
#[derive(Clone, Copy)]
pub struct PerPageRefs {
    /// `/Type /Page` indirect object.
    pub page: Ref,
    /// `/Contents` stream backing the page.
    pub contents: Ref,
}

/// One image-XObject + soft-mask pair allocated for a single blurred
/// box-shadow (Issue 41). Allocation happens **after** the fonts so
/// a document with zero shadows on any page reuses the Phase 1
/// numbering exactly (the WASM-parity SHA-256s for the 5-fixture
/// baseline key off this — none of the baseline fixtures has a
/// shadow, so [`PageRefs::shadow_images_per_page`] is `vec![Vec::new();
/// page_count]` for them and no shadow refs are emitted).
///
/// Sharp shadows (`blur_radius == 0`) are emitted as filled rounded
/// rect paths in the content stream and do **not** allocate refs.
#[derive(Clone, Copy)]
pub struct ShadowImageRefs {
    /// `/Type /XObject /Subtype /Image /ColorSpace /DeviceRGB` —
    /// carries the solid-colour pixel plane. Pairs with [`Self::smask`]
    /// via the parent image's `/SMask` field.
    pub image: Ref,
    /// `/Type /XObject /Subtype /Image /ColorSpace /DeviceGray` —
    /// alpha-only soft mask. The Gaussian-blurred shadow alpha lives
    /// here.
    pub smask: Ref,
}

/// Indirect refs for one embedded `<img>` image XObject + optional
/// `/SMask` alpha companion (Issue 42).
///
/// `image` is the `/Type /XObject /Subtype /Image` stream that the
/// content stream references via `Do /IM<index>`. `smask` is `Some`
/// for PNGs with a non-trivial alpha channel and JPEGs are
/// always-opaque (no alpha → `None`).
#[derive(Clone, Copy)]
pub struct EmbeddedImageRefs {
    /// `/Type /XObject /Subtype /Image`. Always allocated.
    pub image: Ref,
    /// `/Type /XObject /Subtype /Image /ColorSpace /DeviceGray` — the
    /// alpha companion for translucent PNGs. `None` when the source
    /// had no translucent pixels (JPEG passthrough or fully opaque
    /// PNG).
    pub smask: Option<Ref>,
}

/// Issue 439 — indirect refs for one linear-gradient axial shading.
///
/// A CSS `linear-gradient()` becomes a PDF `/PatternType 2` shading
/// pattern (`pattern`) whose `/Shading` is a `/ShadingType 2` axial
/// shading driven by a `/FunctionType 3` stitching function
/// (`stitching`) over `/FunctionType 2` exponential sub-functions
/// (`subfns`, one per adjacent stop pair). A two-stop gradient still
/// uses a stitching wrapper with a single sub-function so the emit path
/// stays uniform (and extensible for Issue 440's radial shading, which
/// reuses the same stitching-over-exponentials function tree).
#[derive(Clone, Debug)]
pub struct GradientShadingRefs {
    /// `/Type /Pattern /PatternType 2` shading pattern object.
    pub pattern: Ref,
    /// `/FunctionType 3` stitching function object.
    pub stitching: Ref,
    /// `/FunctionType 2` exponential sub-functions, one per adjacent
    /// stop pair (`stops.len() - 1` entries).
    pub subfns: Vec<Ref>,
}

/// Indirect references for one embedded subsetted Type0 composite
/// font (`/CIDFontType2` descendant for TrueType faces,
/// `/CIDFontType0` for CFF-outline faces — Issue 348). Mirrors the
/// spike's font block, minus anything PDF/X-4-specific (the spike
/// never had any — these refs port unchanged).
// `PartialEq` / `Eq` / `Debug` back the Issue 430 lockstep
// `debug_assert_eq!` in `otisk::pipeline` (the SVG external-font
// handoff replicates this allocator's font numbering and must never
// silently desync from it).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FontRefs {
    /// `/Type /Font /Subtype /Type0` — the composite top-level font.
    pub type0: Ref,
    /// `/Type /Font /Subtype /CIDFontType2` (TrueType) or
    /// `/CIDFontType0` (CFF) — the descendant CID font.
    pub cid: Ref,
    /// `/Type /FontDescriptor`.
    pub descriptor: Ref,
    /// `/FontFile2` (TrueType) or `/FontFile3 /Subtype /OpenType`
    /// (CFF) — the subsetted font program bytes, flate-compressed.
    pub font_file: Ref,
    /// `/CIDToGIDMap` stream (identity, 2 bytes per CID). Written for
    /// TrueType (`/CIDFontType2`) faces only — the Issue 348 CFF
    /// branch (`/CIDFontType0`) has no `/CIDToGIDMap` key, so the ref
    /// stays unwritten there and surfaces as a free xref entry.
    /// Allocation is unconditional so the TrueType numbering (and the
    /// wasm-parity SHA-256 baseline) is untouched by the branch.
    pub cid_to_gid: Ref,
    /// `/ToUnicode` CMap stream.
    pub to_unicode: Ref,
    /// `/CIDSet` bitfield stream.
    pub cid_set: Ref,
}

/// Sequential `Ref` allocator. Hands out IDs 1, 2, 3, … in call order.
///
/// PDF reference IDs are `NonZeroI32` under the hood; we never wrap
/// because no realistic Phase 1 PDF approaches 2^31 objects.
#[derive(Clone, Copy, Debug)]
pub struct Allocator {
    pub(crate) next: i32,
}

impl Allocator {
    /// Start allocating from `1` — the lowest valid PDF indirect ID.
    #[must_use]
    pub const fn new() -> Self {
        Self { next: 1 }
    }

    /// Allocate the next sequential `Ref`.
    ///
    /// Named `bump` (not `next`) so the type doesn't shadow
    /// `Iterator::next` — Clippy's `should_implement_trait` lint would
    /// otherwise flag a method with the same name and a non-`Option`
    /// return.
    pub fn bump(&mut self) -> Ref {
        let r = Ref::new(self.next);
        self.next += 1;
        r
    }
}

impl Default for Allocator {
    fn default() -> Self {
        Self::new()
    }
}

/// How many objects of each kind [`PageRefs::allocate`] reserves refs
/// for. `Default` is one page, no fonts and nothing else.
///
/// A per-page slice shorter than the page count is padded with zeros.
#[derive(Clone, Copy, Debug, Default)]
pub struct RefCounts<'a> {
    /// Pages in the document. Zero is bumped to one: every PDF needs a
    /// page, and the page-flow loop emits an empty page for an empty
    /// document.
    pub pages: usize,
    /// Embedded font faces; seven refs each ([`FontRefs`]).
    pub fonts: usize,
    /// Blurred box shadows per page; an (image, smask) pair each.
    pub shadows_per_page: &'a [usize],
    /// One entry per document-wide embedded image; `true` reserves an
    /// `/SMask` ref next to the image ref.
    pub image_needs_smask: &'a [bool],
    /// Repeating background-image tiling patterns per page.
    pub bg_patterns_per_page: &'a [usize],
    /// Link annotations per page.
    pub link_annots_per_page: &'a [usize],
    /// Outline (bookmark) items. Non-zero also reserves the
    /// `/Outlines` root.
    pub outline_items: usize,
    /// Entries in the image ICC profile pool.
    pub icc_profiles: usize,
    /// `mix-blend-mode` / soft-mask transparency groups per page.
    pub blend_groups_per_page: &'a [usize],
    /// Reserve the indirect `/All_registration` colour space used by
    /// `marks: registration`.
    pub registration_colorant: bool,
}

impl PageRefs {
    /// Allocate every indirect reference the emitter pre-allocates for a
    /// document of the given shape, numbered sequentially from 1.
    ///
    /// Order: `catalog, page_tree, (page, contents)` per page, `info,
    /// metadata, icc_stream`, the seven [`FontRefs`] per font, then the
    /// optional tiers: shadows, images, background patterns, link
    /// annotations, outline root and items, ICC profiles, blend groups,
    /// the registration colour space. A tier with a zero count reserves
    /// nothing, so it never shifts a ref of a document that does not use
    /// it. [`Self::tail_alloc`] is left pointing past the last ref, for
    /// the tiers allocated later (gradients, soft masks, SVG splices).
    #[must_use]
    pub fn allocate(counts: &RefCounts<'_>) -> Self {
        let page_count = counts.pages.max(1);
        let per_page = |slice: &[usize], page_idx: usize| slice.get(page_idx).copied().unwrap_or(0);
        let mut alloc = Allocator::new();
        let catalog = alloc.bump();
        let page_tree = alloc.bump();
        let pages: Vec<PerPageRefs> = (0..page_count)
            .map(|_| PerPageRefs {
                page: alloc.bump(),
                contents: alloc.bump(),
            })
            .collect();
        let info = alloc.bump();
        let metadata = alloc.bump();
        let icc_stream = alloc.bump();
        let fonts: Vec<FontRefs> = (0..counts.fonts)
            .map(|_| FontRefs {
                type0: alloc.bump(),
                cid: alloc.bump(),
                descriptor: alloc.bump(),
                font_file: alloc.bump(),
                cid_to_gid: alloc.bump(),
                to_unicode: alloc.bump(),
                cid_set: alloc.bump(),
            })
            .collect();
        let shadow_images_per_page: Vec<Vec<ShadowImageRefs>> = (0..page_count)
            .map(|page_idx| {
                (0..per_page(counts.shadows_per_page, page_idx))
                    .map(|_| ShadowImageRefs {
                        image: alloc.bump(),
                        smask: alloc.bump(),
                    })
                    .collect()
            })
            .collect();
        let embedded_images: Vec<EmbeddedImageRefs> = counts
            .image_needs_smask
            .iter()
            .map(|&needs_smask| EmbeddedImageRefs {
                image: alloc.bump(),
                smask: needs_smask.then(|| alloc.bump()),
            })
            .collect();
        let mut bump_per_page = |slice: &[usize]| -> Vec<Vec<Ref>> {
            (0..page_count)
                .map(|page_idx| {
                    (0..per_page(slice, page_idx))
                        .map(|_| alloc.bump())
                        .collect()
                })
                .collect()
        };
        let background_patterns_per_page = bump_per_page(counts.bg_patterns_per_page);
        let link_annots_per_page = bump_per_page(counts.link_annots_per_page);
        let (outline_root, outline_items) = if counts.outline_items == 0 {
            (None, Vec::new())
        } else {
            let root = alloc.bump();
            (
                Some(root),
                (0..counts.outline_items).map(|_| alloc.bump()).collect(),
            )
        };
        let image_icc_profiles: Vec<Ref> = (0..counts.icc_profiles).map(|_| alloc.bump()).collect();
        let blend_groups_per_page: Vec<Vec<Ref>> = (0..page_count)
            .map(|page_idx| {
                (0..per_page(counts.blend_groups_per_page, page_idx))
                    .map(|_| alloc.bump())
                    .collect()
            })
            .collect();
        let registration_devicen_cs = counts.registration_colorant.then(|| alloc.bump());
        Self {
            catalog,
            page_tree,
            pages,
            info,
            metadata,
            icc_stream,
            fonts,
            shadow_images_per_page,
            embedded_images,
            background_patterns_per_page,
            link_annots_per_page,
            outline_root,
            outline_items,
            image_icc_profiles,
            blend_groups_per_page,
            // Filled from `tail_alloc` by `allocate_group_resources`.
            group_resources_per_page: vec![None; page_count],
            registration_devicen_cs,
            // Filled from `tail_alloc` by `allocate_gradient_shadings`.
            gradient_shadings_per_page: vec![Vec::new(); page_count],
            // Filled from `tail_alloc` by `allocate_soft_masks`.
            mask_groups_per_page: vec![Vec::new(); page_count],
            mask_invert_transfer: None,
            tail_alloc: alloc,
        }
    }

    /// Issue 439 — allocate linear-gradient shading refs from
    /// [`Self::tail_alloc`], strictly after every other pre-allocation
    /// tier. `subfns_per_gradient_per_page[i][j]` is the number of
    /// `/FunctionType 2` exponential sub-functions the j-th
    /// `Fragment::Gradient` on page i needs (one per adjacent stop pair
    /// for a non-repeating gradient; the tiled count for a repeating
    /// one — the emit pass and this allocator both derive it from
    /// `gradient_subfunction_count`). A gradient-free document leaves
    /// the field as the constructor's `vec![Vec::new(); page_count]` and
    /// bumps nothing, so the pre-Issue-439 numbering (and the
    /// WASM-parity baseline) is byte-identical.
    ///
    /// Allocating from `tail_alloc` (the cursor the SVG splice also
    /// bumps) keeps this additive: it never shifts an existing ref.
    pub fn allocate_gradient_shadings(&mut self, subfns_per_gradient_per_page: &[Vec<usize>]) {
        let mut by_page: Vec<Vec<GradientShadingRefs>> =
            Vec::with_capacity(self.gradient_shadings_per_page.len());
        for page_idx in 0..self.gradient_shadings_per_page.len() {
            let gradients = subfns_per_gradient_per_page
                .get(page_idx)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let mut page_refs: Vec<GradientShadingRefs> = Vec::with_capacity(gradients.len());
            for &sub_count in gradients {
                let pattern = self.tail_alloc.bump();
                let stitching = self.tail_alloc.bump();
                let n = sub_count.max(1);
                let subfns = (0..n).map(|_| self.tail_alloc.bump()).collect();
                page_refs.push(GradientShadingRefs {
                    pattern,
                    stitching,
                    subfns,
                });
            }
            by_page.push(page_refs);
        }
        self.gradient_shadings_per_page = by_page;
    }

    /// Issue 234 (M3) — allocate one [`SoftMaskRefs`] pair per resolved
    /// soft mask on each page, from [`Self::tail_alloc`].
    ///
    /// `masks_per_page[i]` is `otisk_page::Page::soft_masks.len()` for page
    /// `i`. A document with no mask bumps nothing and leaves the field as
    /// the constructor's empty vectors, so the emitted bytes are identical
    /// to the pre-mask layout.
    pub fn allocate_soft_masks(&mut self, masks_per_page: &[usize]) {
        let mut by_page: Vec<Vec<SoftMaskRefs>> =
            Vec::with_capacity(self.mask_groups_per_page.len());
        for page_idx in 0..self.mask_groups_per_page.len() {
            let n = masks_per_page.get(page_idx).copied().unwrap_or(0);
            let mut page_refs: Vec<SoftMaskRefs> = Vec::with_capacity(n);
            for _ in 0..n {
                let form = self.tail_alloc.bump();
                let plane = self.tail_alloc.bump();
                page_refs.push(SoftMaskRefs {
                    form,
                    plane,
                    extra_planes: Vec::new(),
                    nested_forms: Vec::new(),
                });
            }
            by_page.push(page_refs);
        }
        self.mask_groups_per_page = by_page;
    }

    /// Issue 234 (M7) — top up [`Self::mask_groups_per_page`] with the
    /// objects a **multi-layer** mask stack needs beyond the single form
    /// and plane [`Self::allocate_soft_masks`] already reserved.
    ///
    /// Deliberately a *second* pass rather than a wider first one: a
    /// document whose masks are all single-layer passes all-zero shapes,
    /// bumps nothing, and keeps the exact object numbering M3 and M4
    /// emitted — which is what makes "a stack of one costs nothing"
    /// checkable at the byte level rather than merely plausible.
    ///
    /// `shapes[page][mask]` must be
    /// [`crate::pdf::emit::soft_mask_stack_shape`] for that mask; the
    /// writer derives the same shape from the same function, so the two
    /// cannot desync over a resource index (the Issue 424 lesson).
    pub fn allocate_soft_mask_stacks(&mut self, shapes: &[Vec<SoftMaskStackShape>]) {
        let mut needs_invert = false;
        for (page_idx, page_refs) in self.mask_groups_per_page.iter_mut().enumerate() {
            let Some(page_shapes) = shapes.get(page_idx) else {
                continue;
            };
            for (mask_refs, shape) in page_refs.iter_mut().zip(page_shapes) {
                for _ in 0..shape.extra_planes {
                    mask_refs.extra_planes.push(self.tail_alloc.bump());
                }
                for _ in 0..shape.nested_groups {
                    mask_refs.nested_forms.push(self.tail_alloc.bump());
                }
                needs_invert |= shape.needs_invert_transfer;
            }
        }
        if needs_invert {
            self.mask_invert_transfer = Some(self.tail_alloc.bump());
        }
    }

    /// One shared `/Resources` dictionary per page that has transparency
    /// groups, from [`Self::tail_alloc`]: every group form on the page
    /// points its `/Resources` at it instead of carrying its own copy of
    /// the page's registration (which lists every `/BG<n>` on the page, so
    /// the copies grew with the square of the group count). A page without
    /// groups bumps nothing.
    pub fn allocate_group_resources(&mut self) {
        self.group_resources_per_page = self
            .blend_groups_per_page
            .clone()
            .iter()
            .map(|groups| (!groups.is_empty()).then(|| self.tail_alloc.bump()))
            .collect();
    }
}

/// Issue 234 (M7) — the object counts one mask's layer stack needs beyond
/// the form + plane pair [`PageRefs::allocate_soft_masks`] reserves.
///
/// All-zero for the single-layer `mask-composite: add` mask M3 shipped.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SoftMaskStackShape {
    /// Coverage planes beyond the bottom layer's — one per further layer.
    pub extra_planes: usize,
    /// Nested below-stack luminosity groups: one per `intersect` /
    /// `subtract` boundary in the stack, since both operators discard the
    /// accumulation below them and therefore split the layer list
    /// (masking plan §A4.3).
    pub nested_groups: usize,
    /// Whether any boundary is `subtract`, which reaches its `s * (1 - d)`
    /// through the shared inverting `/TR`
    /// ([`PageRefs::mask_invert_transfer`]).
    pub needs_invert_transfer: bool,
}

/// Issue 234 (M3, widened by M7) — the indirect objects one CSS soft mask
/// needs.
#[derive(Clone, Debug)]
pub struct SoftMaskRefs {
    /// The **outermost** luminosity group: `/Type /XObject /Subtype /Form`
    /// with `/Group << /Type /Group /S /Transparency /CS /DeviceGray
    /// /I true /K false >>`. Referenced from the page ExtGState's
    /// `/SMask /G`.
    pub form: Ref,
    /// The bottom-most layer's coverage plane: `/Type /XObject /Subtype
    /// /Image /ColorSpace /DeviceGray /BitsPerComponent 8`.
    pub plane: Ref,
    /// Issue 234 (M7) — one further coverage plane per layer above the
    /// bottom, in bottom-up order. Empty for a single-layer mask.
    pub extra_planes: Vec<Ref>,
    /// Issue 234 (M7) — the nested below-stack groups, **innermost
    /// first**; the outermost group is [`Self::form`], so this holds
    /// `segments - 1` refs and is empty unless the stack contains an
    /// `intersect` or `subtract` boundary.
    pub nested_forms: Vec<Ref>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(x: Ref) -> String {
        format!("{x:?}")
    }

    #[test]
    fn allocator_starts_at_one() {
        let mut a = Allocator::new();
        // Use Debug formatting to confirm sequential numbering; pdf-writer
        // does not expose the inner i32, but Debug prints `Ref(N)`.
        assert_eq!(r(a.bump()), "Ref(1)");
        assert_eq!(r(a.bump()), "Ref(2)");
        assert_eq!(r(a.bump()), "Ref(3)");
    }

    /// Single page, zero fonts: the document-wide refs are 1 to 7. The
    /// WASM-parity SHA-256s key off this exact numbering.
    #[test]
    fn single_page_no_fonts_numbering() {
        let refs = PageRefs::allocate(&RefCounts {
            pages: 1,
            ..RefCounts::default()
        });
        assert!(refs.fonts.is_empty());
        assert_eq!(r(refs.catalog), "Ref(1)");
        assert_eq!(r(refs.page_tree), "Ref(2)");
        assert_eq!(r(refs.pages[0].page), "Ref(3)");
        assert_eq!(r(refs.pages[0].contents), "Ref(4)");
        assert_eq!(r(refs.info), "Ref(5)");
        assert_eq!(r(refs.metadata), "Ref(6)");
        assert_eq!(r(refs.icc_stream), "Ref(7)");
    }

    #[test]
    fn two_fonts_single_page() {
        let refs = PageRefs::allocate(&RefCounts {
            pages: 1,
            fonts: 2,
            ..RefCounts::default()
        });
        assert_eq!(refs.fonts.len(), 2);
        // Each font owns 7 refs, starting after the 7 document-wide refs.
        assert_eq!(r(refs.fonts[0].type0), "Ref(8)");
        assert_eq!(r(refs.fonts[0].cid_set), "Ref(14)");
        assert_eq!(r(refs.fonts[1].type0), "Ref(15)");
        assert_eq!(r(refs.fonts[1].cid_set), "Ref(21)");
    }

    /// N pages interleave N (page, contents) pairs after the page tree.
    #[test]
    fn two_pages_one_font() {
        let refs = PageRefs::allocate(&RefCounts {
            pages: 2,
            fonts: 1,
            ..RefCounts::default()
        });
        assert_eq!(refs.pages.len(), 2);
        assert_eq!(r(refs.pages[0].page), "Ref(3)");
        assert_eq!(r(refs.pages[0].contents), "Ref(4)");
        assert_eq!(r(refs.pages[1].page), "Ref(5)");
        assert_eq!(r(refs.pages[1].contents), "Ref(6)");
        assert_eq!(r(refs.info), "Ref(7)");
        assert_eq!(r(refs.metadata), "Ref(8)");
        assert_eq!(r(refs.icc_stream), "Ref(9)");
        assert_eq!(r(refs.fonts[0].type0), "Ref(10)");
    }

    #[test]
    fn zero_pages_promoted_to_one() {
        let refs = PageRefs::allocate(&RefCounts::default());
        assert_eq!(refs.pages.len(), 1);
        assert_eq!(refs.shadow_images_per_page.len(), 1);
        assert_eq!(refs.blend_groups_per_page.len(), 1);
    }

    /// A tier with zero counts reserves nothing, so a document that does
    /// not use it keeps the numbering it would have without it.
    #[test]
    fn zero_count_tiers_reserve_nothing() {
        let plain = PageRefs::allocate(&RefCounts {
            pages: 2,
            fonts: 1,
            ..RefCounts::default()
        });
        let zeros = PageRefs::allocate(&RefCounts {
            pages: 2,
            fonts: 1,
            shadows_per_page: &[0, 0],
            image_needs_smask: &[],
            bg_patterns_per_page: &[0, 0],
            link_annots_per_page: &[0, 0],
            outline_items: 0,
            icc_profiles: 0,
            blend_groups_per_page: &[0, 0],
            registration_colorant: false,
        });
        assert_eq!(plain.tail_alloc.next, 17);
        assert_eq!(zeros.tail_alloc.next, plain.tail_alloc.next);
        assert!(zeros.outline_root.is_none());
        assert!(zeros.registration_devicen_cs.is_none());
        assert!(zeros.shadow_images_per_page.iter().all(Vec::is_empty));
        assert!(zeros.blend_groups_per_page.iter().all(Vec::is_empty));
    }

    /// An image without an alpha channel (JPEG passthrough or fully
    /// opaque PNG) allocates only the main image ref.
    #[test]
    fn image_without_smask_only_allocates_image_ref() {
        let refs = PageRefs::allocate(&RefCounts {
            pages: 1,
            image_needs_smask: &[false],
            ..RefCounts::default()
        });
        assert_eq!(refs.embedded_images.len(), 1);
        assert!(refs.embedded_images[0].smask.is_none());
        assert_eq!(r(refs.embedded_images[0].image), "Ref(8)");
        assert_eq!(refs.tail_alloc.next, 9);
    }

    /// Every optional tier in one document lands after the fonts in
    /// the documented order: shadows, images, background patterns,
    /// links, outline, ICC profiles, blend groups, registration.
    #[test]
    fn every_tier_lands_in_order() {
        let refs = PageRefs::allocate(&RefCounts {
            pages: 2,
            fonts: 1,
            shadows_per_page: &[1, 0],
            image_needs_smask: &[true],
            bg_patterns_per_page: &[0, 1],
            link_annots_per_page: &[2, 0],
            outline_items: 2,
            icc_profiles: 1,
            blend_groups_per_page: &[0, 1],
            registration_colorant: true,
        });
        // catalog=1, page_tree=2, pages 3..=6, info=7, metadata=8,
        // icc_stream=9, font 10..=16.
        assert_eq!(r(refs.fonts[0].cid_set), "Ref(16)");
        assert_eq!(r(refs.shadow_images_per_page[0][0].image), "Ref(17)");
        assert_eq!(r(refs.shadow_images_per_page[0][0].smask), "Ref(18)");
        assert!(refs.shadow_images_per_page[1].is_empty());
        assert_eq!(r(refs.embedded_images[0].image), "Ref(19)");
        assert_eq!(r(refs.embedded_images[0].smask.unwrap()), "Ref(20)");
        assert!(refs.background_patterns_per_page[0].is_empty());
        assert_eq!(r(refs.background_patterns_per_page[1][0]), "Ref(21)");
        assert_eq!(r(refs.link_annots_per_page[0][0]), "Ref(22)");
        assert_eq!(r(refs.link_annots_per_page[0][1]), "Ref(23)");
        assert_eq!(r(refs.outline_root.unwrap()), "Ref(24)");
        assert_eq!(r(refs.outline_items[0]), "Ref(25)");
        assert_eq!(r(refs.outline_items[1]), "Ref(26)");
        assert_eq!(r(refs.image_icc_profiles[0]), "Ref(27)");
        assert!(refs.blend_groups_per_page[0].is_empty());
        assert_eq!(r(refs.blend_groups_per_page[1][0]), "Ref(28)");
        assert_eq!(r(refs.registration_devicen_cs.unwrap()), "Ref(29)");
        assert_eq!(refs.tail_alloc.next, 30);
    }
}

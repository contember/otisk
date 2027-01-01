use pdf_writer::{Chunk, Content, Filter, Ref};
use usvg::Tree;

#[cfg(feature = "text")]
use {
    crate::render::text,
    crate::render::text::{write_font, Font},
    // otisk local patch (v0.14.0-vendored.1, Issue 263): swapped
    // `HashMap` for `BTreeMap` so the `fonts` table below iterates in a
    // platform-independent order. Upstream's `HashMap` iterates in
    // hash-seed order, which differs between native and WASM runtimes;
    // that broke cross-runtime byte-identity for `embed_text:true`
    // PDFs because `write_global_objects` walks `fonts.values_mut()`
    // (see below) and allocates secondary refs (cid/descriptor/cmap/data)
    // as it goes — different iteration order produces different ref
    // numbering and a different PDF.
    std::collections::BTreeMap,
    usvg::fontdb::ID,
};

use super::helper::deflate;
use crate::util::allocate::RefAllocator;
use crate::Result;
use crate::{ConversionOptions, GRAY_ICC_DEFLATED, SRGB_ICC_DEFLATED};
#[cfg(feature = "text")]
use crate::{ConversionOptionsExt, ExternalFont};

/// Holds all of the necessary information for the conversion process.
pub struct Context {
    /// Options that where passed by the user.
    pub options: ConversionOptions,
    /// The refs of the fonts
    // otisk local patch (v0.14.0-vendored.1, Issue 263):
    // `HashMap` → `BTreeMap` for cross-runtime deterministic iteration
    // order. See the import block above for rationale.
    #[cfg(feature = "text")]
    pub fonts: BTreeMap<ID, Option<Font>>,
    srgb_ref: Option<Ref>,
    sgray_ref: Option<Ref>,
    pub ref_allocator: RefAllocator,
    /// otisk local patch (v0.14.0-vendored.2, Issue 264):
    /// per-face external-handoff table populated from
    /// [`ConversionOptionsExt::external_fonts`]. When a face's
    /// `fontdb::ID` is keyed here, [`write_global_objects`] below
    /// SKIPS the per-font emit (the engine has already written the
    /// face's font dict against the engine-allocated `Ref` inside
    /// `external.type0_ref`). `render::text::render` consults the
    /// same table to substitute the engine's `Ref` + gid-remap into
    /// the content stream's resource-name binding + CID operands.
    ///
    /// `None` (the default) is the pre-Issue-264 behaviour — every
    /// face flows through the upstream emit unchanged.
    #[cfg(feature = "text")]
    pub external_fonts: Option<BTreeMap<ID, ExternalFont>>,
    /// otisk local patch: `ConversionOptionsExt::cmyk_jpeg_profiles` by the
    /// address of the JPEG, which the tree keeps alive.
    cmyk_jpeg_profiles: std::collections::HashMap<*const Vec<u8>, Ref>,
}

impl Context {
    pub fn new(
        #[allow(unused_variables)] tree: &Tree,
        options: ConversionOptions,
    ) -> Result<Self> {
        #[allow(unused_mut)]
        let mut ctx = Self {
            ref_allocator: RefAllocator::new(),
            options,
            // otisk local patch (v0.14.0-vendored.1, Issue 263):
            // `HashMap::new()` → `BTreeMap::new()`.
            #[cfg(feature = "text")]
            fonts: BTreeMap::new(),
            srgb_ref: None,
            sgray_ref: None,
            // otisk local patch (v0.14.0-vendored.2, Issue 264):
            // legacy [`Self::new`] callers never set external fonts.
            #[cfg(feature = "text")]
            external_fonts: None,
            cmyk_jpeg_profiles: std::collections::HashMap::new(),
        };

        #[cfg(feature = "text")]
        if options.embed_text {
            text::fill_fonts(tree.root(), &mut ctx, tree.fontdb().as_ref(), None)?;
        }

        Ok(ctx)
    }

    /// otisk local patch (v0.14.0-vendored.2, Issue 264): construct
    /// a context from a [`ConversionOptionsExt`]. Forwards
    /// `ext.base` into [`Self::new`]'s storage and threads
    /// `ext.external_fonts` into [`Self::external_fonts`].
    ///
    /// When `ext.external_fonts` is `None`, the produced context is
    /// byte-identical to [`Self::new`] (the legacy fast-path).
    #[cfg(feature = "text")]
    pub fn new_with_ext(tree: &Tree, ext: &mut ConversionOptionsExt) -> Result<Self> {
        let options = ext.base;
        let external_fonts = ext.external_fonts.take();
        let mut ctx = Self {
            ref_allocator: RefAllocator::new(),
            options,
            fonts: BTreeMap::new(),
            srgb_ref: None,
            sgray_ref: None,
            external_fonts,
            cmyk_jpeg_profiles: ext
                .cmyk_jpeg_profiles
                .iter()
                .map(|(jpeg, profile)| (std::sync::Arc::as_ptr(jpeg), *profile))
                .collect(),
        };

        if options.embed_text {
            text::fill_fonts(tree.root(), &mut ctx, tree.fontdb().as_ref(), None)?;
        }

        Ok(ctx)
    }

    /// otisk local patch: the ICC profile the caller has for this
    /// four-component JPEG.
    #[cfg(feature = "image")]
    pub fn cmyk_profile_ref(&self, jpeg: &std::sync::Arc<Vec<u8>>) -> Option<Ref> {
        self.cmyk_jpeg_profiles.get(&std::sync::Arc::as_ptr(jpeg)).copied()
    }

    /// Allocate a new reference.
    pub fn alloc_ref(&mut self) -> Ref {
        self.ref_allocator.alloc_ref()
    }

    pub fn srgb_ref(&mut self) -> Ref {
        let alloc = &mut self.ref_allocator;
        let srgb_ref = &mut self.srgb_ref;

        *srgb_ref.get_or_insert_with(|| alloc.alloc_ref())
    }

    pub fn sgray_ref(&mut self) -> Ref {
        let alloc = &mut self.ref_allocator;
        let sgray_ref = &mut self.sgray_ref;

        *sgray_ref.get_or_insert_with(|| alloc.alloc_ref())
    }

    #[cfg(feature = "text")]
    pub fn font_ref(&self, id: ID) -> Option<&Font> {
        self.fonts.get(&id).and_then(|f| f.as_ref())
    }

    pub fn write_global_objects(&mut self, pdf: &mut Chunk) -> Result<()> {
        #[cfg(feature = "text")]
        {
            let allocator = &mut self.ref_allocator;
            // otisk local patch (v0.14.0-vendored.2, Issue 264):
            // skip per-font emit for faces handed off to the engine.
            // The engine has already emitted the font dict + descriptor
            // + FontFile2 + ToUnicode against `external.type0_ref`;
            // emitting again here would write a duplicate set of
            // indirect objects into the chunk.
            let external = self.external_fonts.as_ref();

            for (font_id, font) in self.fonts.iter_mut() {
                if let Some(font) = font.as_mut() {
                    let handed_off =
                        external.map(|map| map.contains_key(font_id)).unwrap_or(false);
                    if handed_off {
                        continue;
                    }
                    write_font(pdf, allocator, font)?
                }
            }
        }

        if let Some(srgb_ref) = self.srgb_ref {
            pdf.icc_profile(srgb_ref, &SRGB_ICC_DEFLATED)
                .n(3)
                .range([0.0, 1.0, 0.0, 1.0, 0.0, 1.0])
                .filter(Filter::FlateDecode);
        }

        if let Some(sgray_ref) = self.sgray_ref {
            pdf.icc_profile(sgray_ref, &GRAY_ICC_DEFLATED)
                .n(1)
                .range([0.0, 1.0])
                .filter(Filter::FlateDecode);
        }

        Ok(())
    }

    /// Just a helper method so that we don't have to manually compress the content if this was
    /// set in the [ConversionOptions] struct.
    pub fn finish_content(&self, content: Content) -> Vec<u8> {
        if self.options.compress {
            deflate(&content.finish())
        } else {
            content.finish().into_vec()
        }
    }
}

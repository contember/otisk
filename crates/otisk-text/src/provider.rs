//! [`FontProvider`] — read-only access to a set of font faces.
//!
//! The trait lived in `layout::inline` historically, but its `face()`
//! method returns a [`FontFace`] (owned by this `text` module), so `text`
//! had to import the trait from `layout` — the last `text -> layout`
//! dependency edge. Defining it here (next to `FontFace` and its production
//! implementor `FontCacheProvider`) inverts that edge: `layout` now imports
//! `FontProvider` from `text` (a dependency that already exists — the
//! `layout::inline::FontFace` alias and `BundledFontProvider` both reach
//! into `text`), and `text` no longer depends on `layout` at all. This is
//! crate-split groundwork. `layout::inline` re-exports the trait so the
//! many `crate::layout::inline::FontProvider` references keep resolving.

use otisk_style::font::{FontHandle, FontStyle};

use super::face::FontFace;
use otisk_style::atom::AtomString;

/// Reads-only access to a set of font faces.
///
/// The Issue 17 stub provider `layout::inline::BundledFontProvider` is a
/// thin wrapper around the real Issue 18 [`crate::FontCache`] /
/// [`crate::FontCacheProvider`] — see the type's docs.
pub trait FontProvider {
    /// Resolve `(family chain, weight, style)` to a [`FontHandle`].
    ///
    /// `family` is a list of CSS-style family names tried in order;
    /// implementations may also fall back to a default face when nothing in
    /// `family` matches. Returns `None` only when even the fallback chain
    /// is empty (impossible for `BundledFontProvider` — it always returns
    /// the bundled handle).
    fn lookup(&self, family: &[AtomString], weight: u16, style: FontStyle) -> Option<FontHandle>;

    /// Borrow the [`FontFace`] for a previously-issued handle.
    fn face(&self, handle: FontHandle) -> &FontFace;

    /// `true` when the fallback face behind `handle` need not be tried for
    /// `text`, a cluster no earlier face could draw.
    ///
    /// Only a face whose data file is missing is ever passed over, and only
    /// when trying the real one could not change the result (or the render
    /// has already failed). Every other provider keeps the default.
    fn passes_over(&self, handle: FontHandle, text: &str) -> bool {
        let _ = (handle, text);
        false
    }

    /// Issue 59 — resolve `(family chain, weight, style)` to the
    /// **ordered list** of fallback handles the inline shaping pass
    /// should try in turn.
    ///
    /// `chain[0]` is the primary face (same handle [`Self::lookup`]
    /// would return). `chain[1..]` are tried only when a cluster
    /// shaped against the previous face produced a `.notdef` glyph
    /// (`glyph_id == 0`). The default impl returns a single-element
    /// vec wrapping [`Self::lookup`] — every legacy provider stays
    /// observable as a single-face provider with no behavioural
    /// change.
    ///
    /// The production [`crate::FontCacheProvider`] overrides
    /// this to thread the engine-bundled Hebrew + Arabic fallback
    /// faces in after the author's CSS chain.
    fn lookup_chain(
        &self,
        family: &[AtomString],
        weight: u16,
        style: FontStyle,
    ) -> Vec<FontHandle> {
        // Default impl preserves the pre-Issue-59 single-face
        // behaviour for legacy providers (test stubs in particular).
        self.lookup(family, weight, style)
            .map(|h| vec![h])
            .unwrap_or_default()
    }

    /// Issue 155 — variation-aware resolution. Returns the same
    /// `(author chain ⊕ fallback chain)` ordered list as
    /// [`Self::lookup_chain`], but threads the resolved OpenType
    /// variation tuple into the provider's intern key so two
    /// segments that share a face but request different
    /// `font-variation-settings` resolve to **distinct**
    /// [`FontHandle`]s. Each handle then drives its own subset and
    /// its own PDF font dict (the "instance resolution" path called
    /// out in the Issue 155 spec).
    ///
    /// Default impl ignores `axes` and forwards to
    /// [`Self::lookup_chain`] — every legacy provider (the
    /// `BundledFontProvider` test stub in particular) stays
    /// observable as a single-instance provider with no behavioural
    /// change. The production [`crate::FontCacheProvider`]
    /// overrides this method to honour the tuple.
    fn lookup_chain_with_axes(
        &self,
        family: &[AtomString],
        weight: u16,
        style: FontStyle,
        axes: &std::collections::BTreeMap<[u8; 4], f32>,
    ) -> Vec<FontHandle> {
        let _ = axes;
        self.lookup_chain(family, weight, style)
    }
}

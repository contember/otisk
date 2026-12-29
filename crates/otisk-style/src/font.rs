//! Font primitives shared by the cascade, the font cache and layout:
//! [`FontStyle`], the narrow style the font matcher keys on, and
//! [`FontHandle`], the opaque id a font provider hands out.
//!
//! `FontProvider` is not here: its `face()` method returns a
//! `text::FontFace`, so it lives with the font cache in `otisk-text`.

/// CSS Fonts 4 §1.3 `font-style` — narrow enum the font matcher
/// keys on. `Italic` and `Oblique` (the latter shipped in Issue 194)
/// collapse to a single "slanted" variant here because the matcher
/// scores them indistinguishably; the parser-facing enum
/// `style::css::property::FontStyleValue` (engine) preserves the
/// distinction in case a future issue widens this.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum FontStyle {
    /// `font-style: normal` (initial value, the only Issue-pre-194
    /// variant — every fixture used `Normal` so the WASM-parity SHA
    /// gate keys off it).
    Normal,
    /// `font-style: italic | oblique` (Issue 194). The matcher
    /// prefers a face registered with this style; if none exists,
    /// the engine falls back to the regular face per the
    /// `font-synthesis: none` policy (Issue 171.A).
    Italic,
}

/// Opaque handle to a font owned by some `FontProvider`.
///
/// Different providers assign different meanings: the engine's
/// `BundledFontProvider` always returns [`FontHandle::BUNDLED`]; the
/// real `text::FontCacheProvider` uses it as an index into its intern
/// table.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct FontHandle(pub u32);

impl FontHandle {
    /// The only handle the engine's `BundledFontProvider` returns.
    pub const BUNDLED: FontHandle = FontHandle(0);
}

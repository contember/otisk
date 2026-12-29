//! The text engine: fonts, hyphenation and text substitutions
//! (SPECIFICATION.md §3.6 font handling, §3.7 asset resolver).
//!
//! Fonts are hermetic: the engine never scans system fonts. A
//! [`cache::FontCache`] holds the bundled Noto faces (Latin, Hebrew,
//! Arabic, CJK punctuation, variable) plus whatever `@font-face` rules
//! and the embedder register. `FontCache::to_fontdb` projects the same
//! faces into a `fontdb::Database` so SVG `<text>` resolves to them too.
//!
//! * [`error`]: [`FontError`] (`Fetch`, `Parse`, `Container`,
//!   `RestrictedEmbedding`, ...).
//! * [`face`]: [`FontFace`], owned bytes + parsed
//!   `ttf_parser::Face<'static>` + the OS/2 embedding-policy check.
//! * [`cache`]: [`FontCache`], keyed on `BTreeMap<AtomString, …>` so
//!   lookups are deterministic, and the [`FontCacheProvider`] adapter.
//! * [`provider`]: the [`FontProvider`] trait the layout engine shapes
//!   through.
//! * [`loader`]: CSS `@font-face` rules to [`FontFace`]s via an
//!   [`otisk_asset::AssetResolver`].
//! * [`mod@woff`], [`mod@woff2`]: font container sniffing and WOFF / WOFF2
//!   to sfnt reconstruction.
//! * [`mod@hyphenation`]: the bundled Knuth-Liang dictionaries.
//! * [`smart_quotes`], [`smart_dashes`], [`smart_numbers`]: the opt-in
//!   ČSN 01 6910 typographic substitutions.
//! * [`vertical`], [`cursive`]: codepoint classifiers for vertical
//!   writing and `word-break: break-all`.

pub mod cache;
pub mod cursive;
pub mod error;
pub mod face;
pub mod hyphenation;
pub mod loader;
pub mod provider;
pub mod smart_dashes;
pub mod smart_numbers;
pub mod smart_quotes;
pub mod vertical;
/// Font container sniffing (sfnt / `ttcf` / WOFF / WOFF2) and
/// WOFF1 → sfnt reconstruction. See the module docs for how each
/// container reaches the engine.
pub mod woff;
/// WOFF 2.0 → sfnt reconstruction: brotli, the varint table
/// directory, and the `glyf` / `loca` / `hmtx` transforms.
/// [`woff::to_sfnt`] routes every `wOF2` here.
pub mod woff2;

// Test support: in-memory builders for TrueType collections, WOFF and
// WOFF2 containers, so the font-container tests across the workspace
// need no committed binary fixtures. `pub` because the tests that use
// them live in other crates (`otisk-page`, `otisk-pdf`, `otisk`,
// `otisk-wasm`), which enable `test-support` from `[dev-dependencies]`.
// Never compiled into a release build or the wasm bundle.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub mod test_ttc;
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub mod test_woff;
// Builds a container whose table directory keeps the source font's
// physical order, which is what makes the WOFF2-vs-TTF byte-identity
// gate possible; see its module docs for why `fontTools`' own writer
// cannot serve that purpose.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub mod test_woff2;
#[cfg(test)]
mod tests;

pub use cache::{
    FontCache, FontCacheProvider, RegisteredFace, ARABIC_FAMILY, ARABIC_FONT_BYTES, CJK_FAMILY,
    CJK_FONT_BYTES, DEFAULT_FAMILY, DEFAULT_FONT_BYTES, HEBREW_FAMILY, HEBREW_FONT_BYTES,
};
pub use cursive::{is_cursive_joining, is_cursive_joining_codepoint};
pub use error::FontError;
pub use face::FontFace;
pub use hyphenation::{by_variant, from_lang, Hyphenator, Lang};
pub use loader::{load_from_face_rules, FontLoadError, LoadedFace};
pub use provider::FontProvider;
pub use smart_dashes::{substitute_run as substitute_smart_dashes, SmartDashState};
pub use smart_numbers::substitute_run as substitute_smart_numbers;
pub use smart_quotes::{substitute_run as substitute_smart_quotes, SmartQuoteState};
pub use vertical::{is_upright_in_vertical, is_upright_in_vertical_codepoint};
pub use woff::{decode_woff, sniff, to_sfnt, FontContainer, WoffError};
pub use woff2::decode_woff2;

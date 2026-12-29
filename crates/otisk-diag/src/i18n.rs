//! The typed [`Locale`] a caller picks diagnostic messages in.
//!
//! The messages themselves live in the Fluent bundles
//! (`locales/{en,cs}.ftl`), which [`super::bundle::LocaleBundle`]
//! formats; [`Locale`] maps to the BCP-47 tag the bundle resolves
//! against.
//!
//! ## Adding a new locale
//!
//! 1. Append a variant to [`Locale`] and an arm to every `match` in
//!    this file (the compiler will tell you which ones).
//! 2. Add `locales/<tag>.ftl` with a message for every `DiagCode` and
//!    list it in `super::bundle`'s `BUILTIN_LOCALES`. The build checks
//!    every bundle there covers every code.

/// The set of locales the engine ships diagnostic messages for.
///
/// `En` is the canonical fallback. New locales land as new variants;
/// `#[non_exhaustive]` keeps that addition non-breaking.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Default)]
#[non_exhaustive]
pub enum Locale {
    /// English. The fallback for any unrecognised BCP-47 tag.
    #[default]
    En,
    /// Czech (cs-CZ).
    Cs,
}

impl Locale {
    /// All locales the engine ships with, in their canonical order
    /// (English first — it is the fallback). Used by the test suite to
    /// enumerate the surface without reflection.
    pub const ALL: &'static [Locale] = &[Locale::En, Locale::Cs];

    /// BCP-47 tag for this locale (`"en"` / `"cs"`). Stable across
    /// releases — the WASM-parity SHA-256 baseline keys off the tag
    /// resolution in `super::bundle::pick_locale`.
    #[must_use]
    pub fn as_bcp47(&self) -> &'static str {
        match self {
            Locale::En => "en",
            Locale::Cs => "cs",
        }
    }

    /// Parse a BCP-47 prefix into a [`Locale`]. Case-insensitive on the
    /// language subtag; the region subtag (`"cs-CZ"`, `"en-US"`) is
    /// ignored. Unknown tags fall back to [`Locale::En`] — matching
    /// the behaviour of [`super::bundle::LocaleBundle::new`].
    #[must_use]
    pub fn from_bcp47(tag: &str) -> Self {
        let lower = tag.to_ascii_lowercase();
        let prefix: &str = lower.split(['-', '_']).next().unwrap_or(&lower);
        match prefix {
            "cs" => Locale::Cs,
            // Anything that isn't an explicit match (including "en",
            // empty input, malformed input) falls through to the
            // English default — spec §4.6 mandates a graceful
            // fallback so a downstream CLI passing `"de"` still gets
            // a readable diagnostic.
            _ => Locale::En,
        }
    }
}

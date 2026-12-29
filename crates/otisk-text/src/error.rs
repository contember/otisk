//! Font loading and parsing errors.
//!
//! All error variants are *recoverable* at the cache-building layer: the
//! loader collects them into a `Vec<FontError>` rather than aborting, so a
//! single bad `@font-face` rule does not poison the whole stylesheet. The
//! engine high-level pipeline (Issue 22) decides per-error whether to warn
//! or to escalate.
//!
//! See `SPECIFICATION.md` §3.6 — `fsType=2` ("restricted") is the only
//! variant the spec promotes to a *hard* error; everything else is "warn
//! and fall back".

use thiserror::Error;

use otisk_asset::FetchError;

/// Errors that can occur while loading a font face referenced by an
/// `@font-face` rule (or, in tests, by direct construction).
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum FontError {
    /// The asset resolver refused or could not return bytes for the URL.
    #[error("font fetch failed: {0}")]
    Fetch(#[from] FetchError),

    /// `ttf-parser` rejected the bytes as malformed.
    #[error("font parse failed: {0}")]
    Parse(String),

    /// GH #29 — the bytes are a font *container* the engine cannot turn
    /// into an sfnt: a `wOFF` or (GH #62) a `wOF2` whose container is
    /// malformed. See [`crate::woff`].
    ///
    /// Kept distinct from [`Self::Parse`] on purpose. "This is a WOFF2
    /// whose brotli stream is truncated" is something a caller can act
    /// on; "font parse failed" is not, and conflating the two is what
    /// made `registerFont(family, woffBytes)` look like a working call.
    /// The
    /// pipeline maps it to the same `W0004 FontNotFound` diagnostic a
    /// malformed `@font-face` source raises, and the checked
    /// registration doors — `EngineBuilder::try_with_font`,
    /// `OtiskEngine.tryRegisterFont` — hand it straight to the caller.
    #[error("{0}")]
    Container(#[from] crate::woff::WoffError),

    /// The font's `OS/2.fsType` flag is `2` ("Restricted License"),
    /// which `SPECIFICATION.md` §3.6 promotes to a hard error: the
    /// license forbids embedding into a document.
    #[error("font embedding forbidden by OS/2.fsType=2 (restricted license)")]
    RestrictedEmbedding,

    /// `OS/2.fsType` is missing or carries an unrecognised bit pattern.
    /// Distinguished from [`Self::RestrictedEmbedding`] so callers can
    /// downgrade this to a warning (the font might still be safely
    /// embeddable; we just can't prove it).
    #[error("font OS/2.fsType is malformed or unknown: 0x{0:04x}")]
    InvalidFsType(u16),

    /// Issue 375 — a `url(...#N)` fragment selected face `N` of a
    /// TrueType / OpenType Collection, but the collection only has
    /// `count` faces (valid indices `0..count`). The load fails and the
    /// pipeline falls back to the bundled face; the diagnostic
    /// (`E0004`-family) names the real count so the author can fix the
    /// fragment.
    #[error("font collection has {count} face(s); requested #index {index} is out of range")]
    TtcIndexOutOfRange {
        /// The out-of-range face index requested via the `#index`
        /// fragment.
        index: u32,
        /// The collection's real face count (valid indices `0..count`).
        count: u32,
    },

    /// Issue 375 — a fetched font is a TrueType / OpenType Collection
    /// with more than one face and the `@font-face` source gave no
    /// `#index` fragment, so the loader defaulted to face 0. The face
    /// loads successfully (this is a *warning*, not a load failure — the
    /// `LoadedFace` is still produced), but the author probably wants a
    /// specific face: the diagnostic surfaces the count and tells them to
    /// add `#index` (`W`-family). Carries the collection's face count.
    #[error("font collection has {0} faces; defaulting to face 0 — specify a #index fragment")]
    TtcFaceIndexDefaulted(u32),
}

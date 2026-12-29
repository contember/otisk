//! Translate `@font-face` rules into loaded [`FontFace`]s by resolving each
//! `url(...)` source through an [`AssetResolver`].
//!
//! This is the bridge between Issue 13's CSS parser (which produces
//! [`FontFaceRule`]s purely as data) and Issue 18's runtime cache. Spec
//! §3.6 — "Failed `@font-face` fetch policy: defaultly warn + fallback to
//! the next font in chain". We implement that by collecting one
//! [`FontLoadError`] per failed source and trying the next source until
//! either a `url(...)` succeeds or the rule is exhausted.
//!
//! `local(...)` is parsed at the CSS layer but treated as a permanent
//! miss here: spec §3.6 / §10.1 forbids system font scanning in Phase 1.
//! We emit a `FontError::Fetch(FetchError::NotPermitted)` for every
//! `local(...)` source so the diagnostic surface (Issue 26) can surface
//! it.

use std::sync::Arc;

use otisk_asset::{AssetResolver, FetchError};
use otisk_style::atom::AtomString;
use otisk_style::css::parse::{FontFaceRule, FontSrc};
use otisk_style::font::FontStyle;

use super::error::FontError;
use super::face::{face_count, FontFace};

/// Issue 375 — split an `@font-face` `url(...)` value into the bytes URL
/// and the optional TrueType-Collection face index carried by a trailing
/// `#N` fragment.
///
/// Returns `(url_without_fragment, Some(N))` when the URL ends in
/// `#<decimal>`, and `(url, None)` otherwise. The fragment is stripped
/// *before* the URL reaches the asset resolver — pre-375 the whole
/// `foo.ttc#1` string was handed to the filesystem resolver verbatim and
/// failed as a missing path (the audit's `E0004 FontNotFound`).
///
/// Only a *purely numeric* fragment is treated as a face index; a
/// non-numeric fragment (or an empty one) is left attached to the URL so
/// resolvers that legitimately use fragments are unaffected and the
/// behaviour for ordinary `url(foo.ttf)` is byte-identical to pre-375.
/// The split keys on the LAST `#` so a URL whose path contains `#` keeps
/// everything up to the final fragment.
#[must_use]
fn split_face_fragment(url: &str) -> (&str, Option<u32>) {
    match url.rsplit_once('#') {
        Some((base, frag)) if !frag.is_empty() && frag.bytes().all(|b| b.is_ascii_digit()) => {
            match frag.parse::<u32>() {
                Ok(index) => (base, Some(index)),
                // Overflowing u32 — leave the URL untouched (it will miss
                // at the resolver, surfacing the ordinary FontNotFound).
                Err(_) => (url, None),
            }
        }
        _ => (url, None),
    }
}

/// One successfully loaded face, ready to push into the cache.
pub struct LoadedFace {
    /// The author-supplied `font-family` name.
    pub family: AtomString,
    /// Numeric `font-weight` (100..=900). Defaults to 400 if the rule
    /// did not declare one.
    pub weight: u16,
    /// `font-style`. Defaults to [`FontStyle::Normal`].
    pub style: FontStyle,
    /// The parsed face. `Arc` so the cache and the inline-shaping pass
    /// can share the bytes without copying.
    pub face: Arc<FontFace>,
}

/// A failed `@font-face` source, carrying enough context for the
/// diagnostic builder to render a designer-friendly message (Issue 26).
///
/// Phase 1's `Vec<FontError>` was sufficient for "presence" but lost the
/// family / URL the rule referenced; the typed `Diagnostic` surface
/// needs both. The struct stays in this module rather than `diag` so
/// `text::cache` can produce it without depending on the diagnostic
/// layer.
#[derive(Debug)]
pub struct FontLoadError {
    /// `font-family` from the rule (e.g. `"Custom Serif"`). Always
    /// populated — the parser refuses rules without a family.
    pub family: AtomString,
    /// The source the loader was trying when the error happened —
    /// either the URL string (`url("foo.ttf")` → `"foo.ttf"`) or the
    /// local face name (`local("Arial")` → `"Arial"`).
    pub source: String,
    /// The underlying error.
    pub error: FontError,
}

/// Resolve every `@font-face` rule against `resolver`, returning the
/// successfully-loaded faces plus a list of non-fatal errors for the
/// failures.
///
/// One rule can contribute at most one [`LoadedFace`]: we walk its
/// sources in order and stop at the first success. If every source
/// fails the rule contributes 0 faces and one error per attempted source.
///
/// ## Issue 337 — load-time face dedup
///
/// Multiple `@font-face` rules pointing at the same font program (a
/// common real-world pattern: one file declared under several family
/// names / weights) share ONE `Arc<FontFace>`:
///
/// * **URL fast path** — a `url(...)` that already loaded successfully
///   is never fetched (or parsed) again; the rule reuses the cached
///   `Arc`. With no opt-in [`otisk_asset::AssetCache`] this is what
///   guarantees one fetch per URL per render.
/// * **Content identity** — two *different* URLs serving byte-identical
///   font programs also collapse into one `Arc`. The identity key is
///   the full fetched byte string (byte equality — the strictest, and
///   trivially deterministic, form of the spec's "content hash"; the
///   face list is tiny so a linear scan beats hashing). Byte-equal
///   inputs parse identically ([`FontFace::parse`] is a pure function
///   of the bytes), so skipping the re-parse is observationally
///   equivalent.
///
/// Downstream, `FontCacheProvider::intern_with_axes` keys on
/// `Arc::as_ptr` + axis tuple, so the shared `Arc` is what collapses
/// two families into ONE `FontHandle` → ONE union subset → ONE
/// `/FontFile2` stream. Distinct `font-variation-settings` on the
/// same face still intern separately (the axes half of the key).
///
/// Failed sources are deliberately NOT cached: a URL that fails to
/// fetch or parse is retried for every rule that names it, so the
/// per-rule diagnostic surface (one [`FontLoadError`] per attempted
/// source per rule) is unchanged from the pre-dedup behaviour.
///
/// Issue 375 — the dedup identity is `(font file bytes, face index)`.
/// A `url(...#N)` fragment selects face `N` of a TrueType / OpenType
/// Collection; the fragment is stripped before the resolver fetch (so
/// the bytes URL is what hits the filesystem) and parsed as the index.
/// `loaded_by_content` keys on `(bytes, index)` and `loaded_by_url` keys
/// on the full fragment-bearing URL, so two faces drawn from ONE fetched
/// `.ttc` (one byte blob, two indices) are two distinct `FontFace`s that
/// never collapse onto face 0 — exactly the extension point Issues 337
/// and 347 left open.
///
/// Determinism: rules are processed in source order; within a rule,
/// sources are tried in source order; both dedup tables are scanned in
/// insertion order; the resolver is the only nondeterminism boundary.
pub fn load_from_face_rules(
    rules: &[FontFaceRule],
    resolver: &dyn AssetResolver,
) -> (Vec<LoadedFace>, Vec<FontLoadError>) {
    let mut out: Vec<LoadedFace> = Vec::new();
    let mut errors: Vec<FontLoadError> = Vec::new();
    // Issue 337 — dedup tables, insertion-ordered (determinism).
    // `loaded_by_url` short-circuits repeat fetches of the same URL;
    // `loaded_by_content` collapses distinct URLs serving identical
    // bytes. Successful loads only — failures stay per-rule.
    //
    // Issue 375 — both keys widen to `(bytes, face_index)`:
    // * `loaded_by_url` keys on the FULL `url(...)` string *including* the
    //   `#index` fragment, so `foo.ttc#0` and `foo.ttc#1` are distinct
    //   cache entries (one fetch, two faces — see below).
    // * `loaded_by_content` keys on `(bytes, index)`, so two `@font-face`
    //   rules selecting different faces of the same fetched collection
    //   each get their own `FontFace` rather than collapsing onto face 0.
    let mut loaded_by_url: Vec<(String, Arc<FontFace>)> = Vec::new();
    let mut loaded_by_content: Vec<(Arc<Vec<u8>>, u32, Arc<FontFace>)> = Vec::new();
    for rule in rules {
        let mut chosen: Option<Arc<FontFace>> = None;
        for src in &rule.src {
            match src {
                FontSrc::Url(url) => {
                    // Issue 337 fast path: same URL (fragment included)
                    // already fetched + parsed → reuse the Arc, no second
                    // fetch.
                    if let Some((_, face)) = loaded_by_url.iter().find(|(u, _)| u == url) {
                        chosen = Some(face.clone());
                        break;
                    }
                    // Issue 375 — strip the `#N` fragment BEFORE fetch and
                    // parse it as the collection face index. The resolver
                    // sees only the bytes URL (`foo.ttc`); a missing
                    // fragment defaults to face 0.
                    //
                    // Issue 384 — note the ordering: the `#index` face
                    // selector is stripped HERE, before the resolver runs.
                    // Percent-decoding of the path (`my%20font.ttf` →
                    // `my font.ttf`) happens INSIDE the filesystem /
                    // in-memory resolver, on the post-`split_face_fragment`
                    // bytes URL — so a `url(my%20font.ttf#1)` resolves the
                    // space-named collection AND selects face 1. The two
                    // transforms compose without either clobbering the
                    // other (the digits of `#1` are never percent-escaped).
                    let (fetch_url, frag_index) = split_face_fragment(url);
                    // Issue 372 — `resolve` intercepts inline `data:`
                    // font sources (`@font-face { src: url(data:font/ttf;
                    // base64,…) }`, common in tool exports) before
                    // resolver dispatch; other URLs fall through to
                    // `fetch`.
                    match resolver.resolve(fetch_url) {
                        Ok(bytes) => {
                            let count = face_count(&bytes);
                            // Issue 375 ambiguity (task 2): a multi-face
                            // collection fetched with no explicit `#index`
                            // silently used face 0 pre-375. The face still
                            // loads, but we record a *warning* so the
                            // silent-wrong-face trap is discoverable.
                            if frag_index.is_none() && count > 1 {
                                errors.push(FontLoadError {
                                    family: rule.family.clone(),
                                    source: url.clone(),
                                    error: FontError::TtcFaceIndexDefaulted(count),
                                });
                            }
                            let index = frag_index.unwrap_or(0);
                            // Issue 337 content identity, widened to
                            // (bytes, index): a different URL serving
                            // byte-identical bytes at the SAME index
                            // shares the already-parsed face; the same
                            // bytes at a DIFFERENT index parse a new face.
                            if let Some((_, _, face)) = loaded_by_content
                                .iter()
                                .find(|(b, i, _)| **b == bytes && *i == index)
                            {
                                loaded_by_url.push((url.clone(), face.clone()));
                                chosen = Some(face.clone());
                                break;
                            }
                            match FontFace::parse_indexed(bytes, index) {
                                Ok(face) => {
                                    let face = Arc::new(face);
                                    loaded_by_url.push((url.clone(), face.clone()));
                                    loaded_by_content.push((
                                        face.bytes.clone(),
                                        index,
                                        face.clone(),
                                    ));
                                    chosen = Some(face);
                                    break;
                                }
                                Err(e) => errors.push(FontLoadError {
                                    family: rule.family.clone(),
                                    source: url.clone(),
                                    error: e,
                                }),
                            }
                        }
                        Err(e) => errors.push(FontLoadError {
                            family: rule.family.clone(),
                            source: url.clone(),
                            error: FontError::Fetch(e),
                        }),
                    }
                }
                FontSrc::Local(name) => {
                    // Phase 1: no system-font scanning. Record a
                    // NotPermitted error and fall through to the next
                    // source in the rule (spec §3.6 fallback policy).
                    errors.push(FontLoadError {
                        family: rule.family.clone(),
                        source: name.clone(),
                        error: FontError::Fetch(FetchError::NotPermitted),
                    });
                }
            }
        }
        if let Some(face) = chosen {
            out.push(LoadedFace {
                family: rule.family.clone(),
                weight: rule.weight,
                style: rule.style,
                face,
            });
        }
    }
    (out, errors)
}

#[cfg(test)]
mod loader_tests {
    use super::{load_from_face_rules, split_face_fragment};
    use crate::cache::DEFAULT_FONT_BYTES;
    use otisk_asset::FilesystemResolver;
    use otisk_style::css::parse::parse_stylesheet;
    use std::fs;

    fn tmp_root(tag: &str) -> std::path::PathBuf {
        let mut p = std::env::temp_dir();
        p.push(format!("otisk-loader-384-{}-{}", std::process::id(), tag));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    /// Issue 384 — a `@font-face` whose `src` carries a percent-escaped
    /// space (`url(my%20font.ttf)`) must resolve the space-named file on
    /// disk through the filesystem resolver. Pre-384 the resolver looked
    /// for a literal `my%20font.ttf` and the rule failed with a font-not-
    /// found error.
    #[test]
    fn font_url_with_percent_space_resolves() {
        let root = tmp_root("font-space");
        fs::write(root.join("my font.ttf"), DEFAULT_FONT_BYTES).unwrap();
        let resolver = FilesystemResolver::new(&root);
        let sheet =
            parse_stylesheet(r#"@font-face { font-family: "Spaced"; src: url("my%20font.ttf"); }"#);
        let (loaded, errors) = load_from_face_rules(&sheet.font_face_rules, &resolver);
        assert_eq!(
            loaded.len(),
            1,
            "the space-named font must load; errors={errors:?}"
        );
        assert_eq!(loaded[0].family.as_str(), "Spaced");
    }

    /// Issue 384 / 375 ordering — the `#index` TTC face selector is
    /// stripped by `split_face_fragment` BEFORE the resolver percent-
    /// decodes the path, so a percent-escaped name plus a face index
    /// compose: the resolver fetches the decoded `my font.ttf` and the
    /// index is parsed separately. (Our bundled font is single-face, so
    /// `#0` is the only valid index; this pins the split, not multi-face
    /// selection.)
    #[test]
    fn percent_escaped_font_with_face_index_composes() {
        // The split keys on the LAST `#`; the percent-escape is untouched.
        let (base, idx) = split_face_fragment("my%20font.ttf#0");
        assert_eq!(base, "my%20font.ttf");
        assert_eq!(idx, Some(0));

        let root = tmp_root("font-space-idx");
        fs::write(root.join("my font.ttf"), DEFAULT_FONT_BYTES).unwrap();
        let resolver = FilesystemResolver::new(&root);
        let sheet = parse_stylesheet(
            r#"@font-face { font-family: "SpacedIdx"; src: url("my%20font.ttf#0"); }"#,
        );
        let (loaded, errors) = load_from_face_rules(&sheet.font_face_rules, &resolver);
        assert_eq!(
            loaded.len(),
            1,
            "decoded path + face index must load; errors={errors:?}"
        );
    }
}

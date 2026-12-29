//! Issue 44: hyphenation pattern dictionaries (CS, EN-US, EN-GB, DE-1996, FR).
//!
//! Czech uses the CC BY patterns of contember/hyph-cs, not the crate's GPL
//! `hyph-cs.tex`; see the note above `CS_BYTES`.
//!
//! Wraps the [`hyphenation`] crate so the inline layout pipeline (Issue 45)
//! can break long words at language-correct points instead of only at
//! whitespace. **This issue ships only the dictionary layer** — Issue 45
//! wires the break-point offsets into the Knuth-Plass item stream.
//!
//! ## Storage strategy
//!
//! The `hyphenation` crate offers two embed feature gates: `embed_en-us`
//! (only US English — too narrow for our four-language spec scope) and
//! `embed_all` (every TeX language, ~80 of them — ~2.8 MiB of dictionary
//! data, which would balloon the WASM bundle past the spec §4.2 5 MB
//! compressed budget).
//!
//! Neither matches the issue's per-language requirement, so we vendor
//! the five `.bincode` dictionary files (cs, en-us, en-gb, de-1996, fr)
//! under `crates/otisk/assets/hyphenation/` and load them via
//! [`include_bytes!`] + [`hyphenation::Standard::from_reader`] behind a
//! [`OnceLock`]. The combined embed is ~360 KiB — well within budget —
//! and the language surface is a closed set the engine controls (Phase 3
//! can grow it without changing the crate feature matrix).
//!
//! The `hyphenation` crate is pure Rust with `forbid(unsafe_code)` and
//! builds clean for `wasm32-unknown-unknown`.
//!
//! ## API
//!
//! * [`Lang`]   — the four spec-named languages, plus a hidden discriminator
//!   so [`Lang::as_str`] can echo the BCP-47 tag back for diagnostics.
//! * [`Hyphenator`] — newtype wrapper around the loaded [`hyphenation::Standard`]
//!   dictionary; the inner type is intentionally not re-exported so the
//!   engine's downstream surface doesn't lock onto a specific hyphenation
//!   crate version. Issue 45 calls [`Hyphenator::hyphenate`] only.
//! * [`from_lang`] — BCP-47 → `&'static Hyphenator` fallback chain. The
//!   matrix is documented on the function itself.
//!
//! ## Determinism
//!
//! Patterns are static (bincode blobs baked into the binary). The
//! [`hyphenation::Standard`] hyphenator's output is a deterministic
//! function of input (Knuth-Liang patterns + the dictionary's exception
//! list, both fixed at compile time). Issue 31's WASM parity gate is
//! unaffected: no Issue-44 code path runs unless a layout consumer asks
//! for it, and the five baseline fixtures don't trigger hyphenation.
//!
//! ## CSS surface
//!
//! `hyphens: none | manual | auto` (Phase 2, Issue 44 — see
//! [`otisk_style::css::property::HyphensValue`]). The keyword is parsed
//! and recorded on every element but Phase 2 layout (Issue 45) is what
//! reads it; today the field is inert.
//!
//! The HTML `lang` attribute is read by Issue 45's box-tree walk via
//! [`Lang::from_bcp47`] to pick the active hyphenator per inline run.
//!
//! ## See also
//!
//! * SPECIFICATION.md §7 Fáze 2 row "Hyphenation (CS, EN, DE, FR patterns)".
//! * `crates/otisk/src/layout/inline.rs` — Issue 45 wires this module into
//!   the K-P pipeline.

use std::io::Cursor;
use std::sync::OnceLock;

use otisk_asset::data::{self, DataItem};

use hyphenation::{Language, Load, Standard};
// `Hyphenator` is the crate's *trait*; we re-export only the inherent
// `hyphenate` adaptation below. Renaming the trait import avoids a name
// clash with our public [`Hyphenator`] newtype.
use hyphenation::Hyphenator as HyphenatorTrait;

// ---------------------------------------------------------------------------
// Vendored dictionary blobs.
// ---------------------------------------------------------------------------
//
// Each blob is the `Standard`-suffix bincode the `hyphenation` crate
// emits under `target/.../build/hyphenation-*/out/dictionaries/` when
// the matching feature is on. We freeze a verbatim copy under
// `assets/hyphenation/` so the embed is identical across native and
// wasm32 builds and survives a `hyphenation` crate point upgrade
// (Phase 3 will re-bake them if `hyphenation` ships a breaking change
// to the bincode format).
//
// Czech is the exception: its blob is NOT the crate's. The crate's `cs`
// dictionary is tex-hyphen `hyph-cs.tex` (Ševeček, 1995), GPL-2.0-or-later,
// which cannot ship inside an Apache-2.0 otisk. `cs.standard.bincode` is
// built instead from `assets/hyphenation/cs-hyph-cs.pat`, the CC BY 4.0
// patterns of hyph-cs (<https://github.com/contember/hyph-cs>, generated from
// Czech National Corpus word forms labelled by the ÚJČ handbook's rules), with
// the crate's own builder and the Czech minima (2, 3), and no exception
// list. `tests/cs_hyphenation_source.rs` rebuilds it and fails if the
// committed bytes differ.

const CS_BYTES: &[u8] = include_bytes!("../assets/hyphenation/cs.standard.bincode");
const EN_US_BYTES: &[u8] = include_bytes!("../assets/hyphenation/en-us.standard.bincode");
const EN_GB_BYTES: &[u8] = include_bytes!("../assets/hyphenation/en-gb.standard.bincode");
const DE_1996_BYTES: &[u8] = include_bytes!("../assets/hyphenation/de-1996.standard.bincode");
const FR_BYTES: &[u8] = include_bytes!("../assets/hyphenation/fr.standard.bincode");

// ---------------------------------------------------------------------------
// Soft hyphen (U+00AD) — author break hints (Issue 319).
// ---------------------------------------------------------------------------

/// U+00AD SOFT HYPHEN — the Unicode "author break hint" codepoint.
///
/// Under `hyphens: manual` (the CSS default) and `hyphens: auto` the
/// line-breaker MAY break at each soft-hyphen position, rendering a
/// hyphen glyph at the line end; mid-line the soft hyphen is invisible.
/// `hyphens: none` ignores it entirely (CSS Text 3 §6.4).
pub const SOFT_HYPHEN: char = '\u{00AD}';

/// Byte offsets of every U+00AD SOFT HYPHEN in `text` (Issue 319).
///
/// These are author-supplied break hints, honoured regardless of `lang`
/// (the soft hyphen is a literal in the source text — no dictionary
/// lookup is involved, unlike [`Hyphenator::hyphenate`]). Each returned
/// offset is the byte index at which the U+00AD codepoint *starts*; the
/// inline item builder maps it onto the matching cluster boundary and
/// emits a flagged hyphenation `Item::Penalty` there.
///
/// Returns an empty `Vec` for text with no soft hyphen — the inline
/// pipeline gates the soft-hyphen code path on this being non-empty so
/// soft-hyphen-free paragraphs stay byte-identical to the pre-Issue-319
/// fast path (the WASM-parity fixtures contain no U+00AD).
///
/// # Examples
///
/// ```
/// use otisk_text::hyphenation::soft_hyphen_indices;
///
/// assert_eq!(soft_hyphen_indices("co\u{00AD}operate"), vec![2]);
/// assert!(soft_hyphen_indices("cooperate").is_empty());
/// ```
#[must_use]
pub fn soft_hyphen_indices(text: &str) -> Vec<usize> {
    text.char_indices()
        .filter_map(|(i, c)| (c == SOFT_HYPHEN).then_some(i))
        .collect()
}

// ---------------------------------------------------------------------------
// Public language enum.
// ---------------------------------------------------------------------------

/// One of the four spec-named hyphenation languages (Issue 44 / Phase 2).
///
/// The variants pin onto the BCP-47 tags Phase 2 supports. Issue 45's
/// box-tree walk maps HTML `lang="…"` attributes to this enum via
/// [`Lang::from_bcp47`] — see that function's docstring for the
/// fallback matrix.
///
/// `EnglishUS` is the *primary* English variant: an unattributed `<html>`
/// (no `lang` set anywhere on the ancestor chain) and most `en-*` tags
/// fall back here. `EnglishGB` is reached only via an explicit `en-gb`
/// (or `en-AU` / `en-CA` / `en-NZ` / `en-IE` — see [`Lang::from_bcp47`]).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Lang {
    /// `cs` — Czech.
    Czech,
    /// `en-us` — US English (and the primary English fallback).
    EnglishUS,
    /// `en-gb` — UK English. Also covers `en-AU` / `en-CA` / `en-NZ` /
    /// `en-IE` (see [`Lang::from_bcp47`]).
    EnglishGB,
    /// `de-1996` — German, modern (1996 reform) orthography. Also covers
    /// `de` / `de-DE` / `de-AT` / `de-CH` (the engine doesn't ship the
    /// pre-1996 patterns; modern orthography is what current authors
    /// write).
    German1996,
    /// `fr` — French.
    French,
    /// `tr` — Turkish (Issue 342). **No hyphenation patterns shipped** —
    /// the variant exists so the inline pipeline's locale-aware
    /// `text-transform` tailoring (dotted/dotless i casing) can key off
    /// the resolved segment language. [`by_variant`] returns `None`;
    /// hyphenation degrades to whitespace-only breaking.
    Turkish,
    /// `az` — Azerbaijani (Issue 342). Same Turkic dotted/dotless i
    /// casing tailoring as [`Lang::Turkish`]; no hyphenation patterns
    /// shipped.
    Azerbaijani,
}

impl Lang {
    /// The canonical BCP-47 tag for this language.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Lang::Czech => "cs",
            Lang::EnglishUS => "en-us",
            Lang::EnglishGB => "en-gb",
            Lang::German1996 => "de-1996",
            Lang::French => "fr",
            Lang::Turkish => "tr",
            Lang::Azerbaijani => "az",
        }
    }

    /// Issue 342 — `true` iff the engine ships Knuth-Liang patterns for
    /// this language (i.e. [`by_variant`] returns `Some`). Cheap (no
    /// dictionary load) — the inline pipeline's `can_hyphenate` gate
    /// uses it so a Turkish/Azerbaijani run (a casing-only variant)
    /// stays on the no-hyphenation fast path.
    #[must_use]
    pub fn has_hyphenation_patterns(self) -> bool {
        !matches!(self, Lang::Turkish | Lang::Azerbaijani)
    }

    /// Map a BCP-47 language tag onto one of the five supported [`Lang`]
    /// variants, applying the fallback matrix documented on the variants.
    ///
    /// Matching is case-insensitive and ignores anything after a region or
    /// script subtag we don't explicitly model. The full matrix:
    ///
    /// | Input                                      | Result                |
    /// |--------------------------------------------|-----------------------|
    /// | `cs`, `cs-CZ`, `cs-*`                      | [`Lang::Czech`]       |
    /// | `en`, `en-US`                              | [`Lang::EnglishUS`]   |
    /// | `en-GB`, `en-AU`, `en-CA`, `en-NZ`, `en-IE`| [`Lang::EnglishGB`]   |
    /// | `en-*` (other regions / no region)         | [`Lang::EnglishUS`]   |
    /// | `de`, `de-1996`, `de-DE`, `de-AT`, `de-CH` | [`Lang::German1996`]  |
    /// | `fr`, `fr-FR`, `fr-CA`, `fr-*`             | [`Lang::French`]      |
    /// | `tr`, `tr-*`                               | [`Lang::Turkish`]     |
    /// | `az`, `az-*`                               | [`Lang::Azerbaijani`] |
    /// | anything else                              | `None`                |
    ///
    /// Turkish / Azerbaijani (Issue 342) resolve for the inline
    /// pipeline's locale-aware `text-transform` casing only — they ship
    /// no hyphenation patterns (see [`Lang::has_hyphenation_patterns`]).
    ///
    /// Returning `None` is **not** an error — Issue 45's caller falls back
    /// to whitespace-only breaking when no hyphenator is available.
    #[must_use]
    pub fn from_bcp47(tag: &str) -> Option<Self> {
        // Normalize to ASCII lowercase and split on `-`. We don't pull in
        // the `unic-langid` parser here because we only need to match the
        // primary subtag + first region/variant subtag, and the strict
        // BCP-47 grammar (scripts, extensions, private-use) is overkill.
        let lower = tag.to_ascii_lowercase();
        let mut parts = lower.split('-');
        let primary = parts.next()?;
        let region_or_variant = parts.next();

        match primary {
            "cs" => Some(Lang::Czech),
            "en" => match region_or_variant {
                Some("gb" | "au" | "ca" | "nz" | "ie") => Some(Lang::EnglishGB),
                _ => Some(Lang::EnglishUS),
            },
            "de" => Some(Lang::German1996),
            "fr" => Some(Lang::French),
            "tr" => Some(Lang::Turkish),
            "az" => Some(Lang::Azerbaijani),
            _ => None,
        }
    }

    /// Issue 306 — the set of single-character "words" that must not be
    /// left dangling at the end of a line (the line-breaker keeps the
    /// space *after* them non-breaking).
    ///
    /// These are short prepositions / conjunctions whose typographic
    /// convention is to bind to the following word:
    ///
    /// | Lang                    | Keep set (lowercase)        | Source           |
    /// |-------------------------|-----------------------------|------------------|
    /// | [`Lang::Czech`]         | `k a s o u v z i`           | Czech typography |
    /// | English (`en-*`)        | `a i`                       | `a` / `I`        |
    /// | German / French / other | *(empty — rule off)*        | —                |
    ///
    /// The match is performed against the **ASCII-lowercased** single
    /// char of a one-letter word, so an uppercase `K` / `A` / `I` (e.g.
    /// a sentence-initial Czech `K`, or English `I`) is covered without
    /// listing the uppercase variants here.
    ///
    /// Returning an empty slice means "the keep rule does not apply for
    /// this language" — the inline item builder then never fires the
    /// single-char-word penalty for that segment, preserving the
    /// pre-Issue-306 break positions byte-for-byte.
    #[must_use]
    pub fn single_char_keep_set(self) -> &'static [char] {
        match self {
            // Czech one-letter prepositions + conjunctions (CSN 01 6910
            // typography rules): k, s, v, z (prepositions), o, u
            // (prepositions), a, i (conjunctions). Lowercase only — the
            // caller lowercases before lookup so `K`/`V`/`A`/… match too.
            Lang::Czech => &['k', 's', 'v', 'z', 'o', 'u', 'a', 'i'],
            // English: the article `a` and the pronoun `I` (lowercased
            // to `i`). `O` (vocative) is rare enough to leave out.
            Lang::EnglishUS | Lang::EnglishGB => &['a', 'i'],
            // No standardised single-letter keep set shipped for these.
            Lang::German1996 | Lang::French | Lang::Turkish | Lang::Azerbaijani => &[],
        }
    }
}

// ---------------------------------------------------------------------------
// Hyphenator newtype + lazily-deserialized per-language statics.
// ---------------------------------------------------------------------------

/// Loaded hyphenation dictionary for one [`Lang`].
///
/// Wraps an opaque [`hyphenation::Standard`] dictionary. The inner type
/// is *not* re-exported — Issue 45 (and any downstream user) interacts
/// only with [`Hyphenator::hyphenate`].
///
/// The `Standard` dictionary itself implements [`Send`] + [`Sync`] (no
/// interior mutability, only `Vec` / `HashMap` / `fst::Map` over byte
/// slices), so a `&'static Hyphenator` is safe to share across threads.
pub struct Hyphenator {
    inner: Standard,
}

impl Hyphenator {
    /// Return the byte offsets within `word` at which a hyphen-break is
    /// allowable, per the Knuth-Liang patterns for [`Lang`].
    ///
    /// The offsets are **into the original `word` string**, suitable for
    /// `&word[..offset]` / `&word[offset..]` slicing. They never split
    /// a UTF-8 codepoint and never include positions at the very start
    /// or very end of the word (the dictionary's `(left_min, right_min)`
    /// boundaries forbid those — typically `(2, 3)` for the languages
    /// we ship).
    ///
    /// Both promises are **enforced here**, not inherited from the
    /// upstream `hyphenation` crate (Issue 402): the crate lowercases
    /// the word before pattern matching and remaps the resulting byte
    /// offsets back onto the original string, but its remap only
    /// special-cases İ (U+0130). Other case-foldings that change UTF-8
    /// byte length — U+212A KELVIN SIGN (3 bytes → 1-byte `k`),
    /// U+1E9E LATIN CAPITAL LETTER SHARP S (3 bytes → 2-byte `ß`) — are
    /// not remapped, so the raw upstream offsets can land mid-codepoint
    /// (e.g. `"wor\u{212A}ing"` yields raw offset 4, inside the Kelvin
    /// sign). We filter every returned offset through
    /// [`str::is_char_boundary`] (and defensively drop word-edge
    /// offsets), losing at most one break opportunity in such a
    /// pathological word instead of panicking in the consumer's slice.
    ///
    /// The function is case-insensitive: passing `"Hyphenation"` yields
    /// the same offsets as `"hyphenation"`.
    ///
    /// # Examples
    ///
    /// ```
    /// use otisk_text::hyphenation::{from_lang, Lang};
    ///
    /// let h = from_lang("en-us").unwrap();
    /// assert_eq!(h.hyphenate("hyphenation"), vec![2, 6, 7]);
    /// ```
    #[must_use]
    pub fn hyphenate(&self, word: &str) -> Vec<usize> {
        // `hyphenation::Standard::hyphenate` returns a `Word<'t, usize>`
        // whose `.breaks` field is the byte offsets we want. We clone
        // the Vec out so the borrow doesn't outlive the call (and the
        // crate's own `Word` type stays an implementation detail).
        let mut breaks = self.inner.hyphenate(word).breaks;
        // Issue 402: enforce the documented contract — every offset is a
        // char boundary strictly inside `word`. The upstream crate's
        // case-fold offset remap is incomplete (only İ/U+0130 is
        // handled; U+212A and U+1E9E shift offsets), so a raw break can
        // land mid-codepoint and panic every `&word[..offset]` consumer.
        breaks.retain(|&b| b > 0 && b < word.len() && word.is_char_boundary(b));
        breaks
    }

    /// The [`Lang`] this hyphenator was loaded for.
    #[must_use]
    pub fn lang(&self) -> Lang {
        // We don't store the Lang directly because each
        // `Hyphenator` is reached through a `static_*` accessor that
        // already knows the variant. Match on the dictionary's reported
        // `Language` instead so a future refactor can't drift.
        match self.inner.language() {
            Language::Czech => Lang::Czech,
            Language::EnglishUS => Lang::EnglishUS,
            Language::EnglishGB => Lang::EnglishGB,
            Language::German1996 => Lang::German1996,
            Language::French => Lang::French,
            // Unreachable: every static we expose loads one of the five
            // languages above. A panic here would catch a future
            // mis-bound `include_bytes!` at the test layer (the
            // canonical_breaks tests below call `lang()` on every
            // hyphenator).
            other => unreachable!("Hyphenator wraps unsupported language {other:?}"),
        }
    }
}

// Per-language `OnceLock`s. `OnceLock` is the stable equivalent of
// `LazyLock` from std::sync (which only stabilised in 1.80); we already
// use it elsewhere in the engine.
//
// First call to `from_lang(...)` deserializes the bincode once and
// returns a `&'static Hyphenator` for the rest of the process. The
// `Standard` type is heap-allocated (a `HashMap` + a few `Vec`s) and
// weighs in around the bincode size; deserialising once and sharing is
// cheaper than re-loading on every paragraph.

static CZECH: OnceLock<Hyphenator> = OnceLock::new();
static ENGLISH_US: OnceLock<Hyphenator> = OnceLock::new();
static ENGLISH_GB: OnceLock<Hyphenator> = OnceLock::new();
static GERMAN_1996: OnceLock<Hyphenator> = OnceLock::new();
static FRENCH: OnceLock<Hyphenator> = OnceLock::new();

fn deserialize(bytes: &[u8], lang: Language) -> Hyphenator {
    // `from_reader` verifies the dictionary's recorded language matches
    // the expected one — catches a future asset swap that ships an
    // English bincode under the French slot. Panic on mismatch: the
    // bytes are baked into the binary, so a mismatch is a build-time
    // bug, not a runtime condition Phase 2 needs to recover from.
    let mut cursor = Cursor::new(bytes);
    let inner = Standard::from_reader(lang, &mut cursor).unwrap_or_else(|e| {
        panic!(
            "otisk_text::hyphenation: failed to deserialize {} dictionary: {e}",
            lang.code()
        )
    });
    Hyphenator { inner }
}

/// The hyphenator for `lang`, or `None` when it has no patterns, or when the
/// build leaves them out and the host has not supplied them: that is
/// recorded in [`otisk_asset::data`] and fails the render.
fn load(lang: Lang) -> Option<&'static Hyphenator> {
    let (cell, item, bundled, language) = match lang {
        Lang::Czech => (&CZECH, DataItem::HyphenationCs, CS_BYTES, Language::Czech),
        Lang::EnglishUS => (
            &ENGLISH_US,
            DataItem::HyphenationEnUs,
            EN_US_BYTES,
            Language::EnglishUS,
        ),
        Lang::EnglishGB => (
            &ENGLISH_GB,
            DataItem::HyphenationEnGb,
            EN_GB_BYTES,
            Language::EnglishGB,
        ),
        Lang::German1996 => (
            &GERMAN_1996,
            DataItem::HyphenationDe,
            DE_1996_BYTES,
            Language::German1996,
        ),
        Lang::French => (&FRENCH, DataItem::HyphenationFr, FR_BYTES, Language::French),
        Lang::Turkish | Lang::Azerbaijani => return None,
    };
    match data::bytes(item, bundled) {
        Some(bytes) => Some(cell.get_or_init(|| deserialize(bytes, language))),
        None => {
            data::record_missing(item);
            None
        }
    }
}

/// [`load`] for a language that has patterns.
fn loaded(lang: Lang) -> &'static Hyphenator {
    load(lang).expect("this build's hyphenation patterns have to be supplied first")
}

/// The static hyphenator for [`Lang::Czech`]. Like the other four, it panics
/// in a build that leaves its data out until the patterns are supplied;
/// [`by_variant`] does not.
#[must_use]
pub fn czech() -> &'static Hyphenator {
    loaded(Lang::Czech)
}

/// The static hyphenator for [`Lang::EnglishUS`].
#[must_use]
pub fn english_us() -> &'static Hyphenator {
    loaded(Lang::EnglishUS)
}

/// The static hyphenator for [`Lang::EnglishGB`].
#[must_use]
pub fn english_gb() -> &'static Hyphenator {
    loaded(Lang::EnglishGB)
}

/// The static hyphenator for [`Lang::German1996`].
#[must_use]
pub fn german_1996() -> &'static Hyphenator {
    loaded(Lang::German1996)
}

/// The static hyphenator for [`Lang::French`].
#[must_use]
pub fn french() -> &'static Hyphenator {
    loaded(Lang::French)
}

/// Pick the hyphenator for an arbitrary BCP-47 tag.
///
/// Applies the fallback matrix documented on [`Lang::from_bcp47`]: any
/// `en-*` tag we don't explicitly recognise falls onto [`Lang::EnglishUS`],
/// any `de-*` onto [`Lang::German1996`], any `fr-*` onto [`Lang::French`],
/// and any `cs-*` onto [`Lang::Czech`]. Tags outside the supported
/// primary subtags return `None` — Issue 45 (or any downstream consumer)
/// should fall back to whitespace-only breaking in that case. So do
/// `tr` / `az` (Issue 342) — those variants exist for locale-aware
/// casing only and ship no patterns.
///
/// # Examples
///
/// ```
/// use otisk_text::hyphenation::{from_lang, Lang};
///
/// assert_eq!(from_lang("en-us").unwrap().lang(), Lang::EnglishUS);
/// assert_eq!(from_lang("EN").unwrap().lang(), Lang::EnglishUS);
/// assert_eq!(from_lang("en-AU").unwrap().lang(), Lang::EnglishGB);
/// assert_eq!(from_lang("cs-CZ").unwrap().lang(), Lang::Czech);
/// assert_eq!(from_lang("de").unwrap().lang(), Lang::German1996);
/// assert_eq!(from_lang("fr-CA").unwrap().lang(), Lang::French);
/// assert!(from_lang("ja-JP").is_none());
/// assert!(from_lang("tr").is_none()); // casing-only variant, no patterns
/// ```
#[must_use]
pub fn from_lang(tag: &str) -> Option<&'static Hyphenator> {
    Lang::from_bcp47(tag).and_then(by_variant)
}

/// Pick the hyphenator for a known [`Lang`] variant. Useful when the
/// caller has already resolved the BCP-47 tag (e.g. through an HTML `lang`
/// attribute walk).
///
/// Returns `None` for the casing-only variants ([`Lang::Turkish`] /
/// [`Lang::Azerbaijani`], Issue 342) — no dictionary is shipped for
/// them, and the `None` arm performs no lazy dictionary load.
#[must_use]
pub fn by_variant(lang: Lang) -> Option<&'static Hyphenator> {
    load(lang)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // -- soft_hyphen_indices (Issue 319) -------------------------------------

    #[test]
    fn soft_hyphen_indices_finds_every_u00ad() {
        // ASCII surrounds: U+00AD is a 2-byte codepoint, so offsets after
        // it advance by 2.
        assert_eq!(soft_hyphen_indices("co\u{00AD}operate"), vec![2]);
        assert_eq!(
            soft_hyphen_indices("a\u{00AD}b\u{00AD}c"),
            vec![1, 1 + 2 + 1]
        );
        // No soft hyphen → empty (the gate the inline fast path keys off).
        assert!(soft_hyphen_indices("cooperate").is_empty());
        assert!(soft_hyphen_indices("").is_empty());
        // Lang-independent: works on multi-byte text too. `č` is 2 bytes,
        // so the U+00AD after it starts at byte 2.
        assert_eq!(soft_hyphen_indices("č\u{00AD}d"), vec![2]);
    }

    // -- Lang::from_bcp47 fallback matrix ------------------------------------

    #[test]
    fn from_bcp47_primary_tags() {
        assert_eq!(Lang::from_bcp47("cs"), Some(Lang::Czech));
        assert_eq!(Lang::from_bcp47("en"), Some(Lang::EnglishUS));
        assert_eq!(Lang::from_bcp47("de"), Some(Lang::German1996));
        assert_eq!(Lang::from_bcp47("fr"), Some(Lang::French));
    }

    #[test]
    fn from_bcp47_case_insensitive() {
        assert_eq!(Lang::from_bcp47("EN"), Some(Lang::EnglishUS));
        assert_eq!(Lang::from_bcp47("Cs"), Some(Lang::Czech));
        assert_eq!(Lang::from_bcp47("DE-1996"), Some(Lang::German1996));
    }

    #[test]
    fn from_bcp47_english_region_fallback() {
        assert_eq!(Lang::from_bcp47("en-US"), Some(Lang::EnglishUS));
        assert_eq!(Lang::from_bcp47("en-GB"), Some(Lang::EnglishGB));
        assert_eq!(Lang::from_bcp47("en-AU"), Some(Lang::EnglishGB));
        assert_eq!(Lang::from_bcp47("en-CA"), Some(Lang::EnglishGB));
        assert_eq!(Lang::from_bcp47("en-NZ"), Some(Lang::EnglishGB));
        assert_eq!(Lang::from_bcp47("en-IE"), Some(Lang::EnglishGB));
        // Other English regions fall onto US per the documented matrix.
        assert_eq!(Lang::from_bcp47("en-ZA"), Some(Lang::EnglishUS));
        assert_eq!(Lang::from_bcp47("en-IN"), Some(Lang::EnglishUS));
    }

    #[test]
    fn from_bcp47_german_region_fallback() {
        assert_eq!(Lang::from_bcp47("de-DE"), Some(Lang::German1996));
        assert_eq!(Lang::from_bcp47("de-AT"), Some(Lang::German1996));
        assert_eq!(Lang::from_bcp47("de-CH"), Some(Lang::German1996));
        assert_eq!(Lang::from_bcp47("de-1996"), Some(Lang::German1996));
    }

    #[test]
    fn from_bcp47_french_region_fallback() {
        assert_eq!(Lang::from_bcp47("fr-FR"), Some(Lang::French));
        assert_eq!(Lang::from_bcp47("fr-CA"), Some(Lang::French));
        assert_eq!(Lang::from_bcp47("fr-BE"), Some(Lang::French));
    }

    #[test]
    fn from_bcp47_czech_region_fallback() {
        assert_eq!(Lang::from_bcp47("cs-CZ"), Some(Lang::Czech));
    }

    #[test]
    fn from_bcp47_unsupported_returns_none() {
        assert_eq!(Lang::from_bcp47("ja"), None);
        assert_eq!(Lang::from_bcp47("ja-JP"), None);
        assert_eq!(Lang::from_bcp47("es"), None);
        assert_eq!(Lang::from_bcp47("zh-Hans"), None);
        assert_eq!(Lang::from_bcp47(""), None);
    }

    // -- Issue 342: casing-only Turkic variants -------------------------------

    #[test]
    fn from_bcp47_turkic_casing_variants() {
        assert_eq!(Lang::from_bcp47("tr"), Some(Lang::Turkish));
        assert_eq!(Lang::from_bcp47("tr-TR"), Some(Lang::Turkish));
        assert_eq!(Lang::from_bcp47("az"), Some(Lang::Azerbaijani));
        assert_eq!(Lang::from_bcp47("az-Latn"), Some(Lang::Azerbaijani));
    }

    #[test]
    fn turkic_variants_have_no_hyphenation_patterns() {
        // The casing-only variants resolve a Lang (so the inline
        // pipeline's text-transform tailoring sees them) but expose no
        // dictionary — hyphenation must degrade to whitespace breaks.
        assert!(!Lang::Turkish.has_hyphenation_patterns());
        assert!(!Lang::Azerbaijani.has_hyphenation_patterns());
        assert!(by_variant(Lang::Turkish).is_none());
        assert!(by_variant(Lang::Azerbaijani).is_none());
        assert!(from_lang("tr").is_none());
        // The five dictionary-backed languages are unaffected.
        for &lang in &[
            Lang::Czech,
            Lang::EnglishUS,
            Lang::EnglishGB,
            Lang::German1996,
            Lang::French,
        ] {
            assert!(lang.has_hyphenation_patterns());
            assert!(by_variant(lang).is_some());
        }
    }

    // -- Lang::as_str ---------------------------------------------------------

    #[test]
    fn lang_as_str_round_trip() {
        // Round-trip: as_str -> from_bcp47 -> Lang.
        for &lang in &[
            Lang::Czech,
            Lang::EnglishUS,
            Lang::EnglishGB,
            Lang::German1996,
            Lang::French,
            Lang::Turkish,
            Lang::Azerbaijani,
        ] {
            assert_eq!(Lang::from_bcp47(lang.as_str()), Some(lang));
        }
    }

    // -- Per-language canonical break points ---------------------------------
    //
    // The expected offsets below come from the canonical TeX Knuth-Liang
    // pattern output for each language (verified against the
    // `hyphenation` crate's `Standard::from_reader` output in a probe
    // before bake-in). Pinning ≥ 10 words per language is the issue
    // 44 acceptance bar; we pin a sample that mixes common dictionary
    // words and a few longer compounds where applicable.

    #[test]
    fn english_us_canonical_breaks() {
        let h = english_us();
        // 10 anchor words from the standard `en-us` dictionary. Expected
        // offsets are the canonical TeX Knuth-Liang output bundled with
        // the `hyphenation` crate's `hyph-en-us.standard.bincode`.
        let cases: &[(&str, &[usize])] = &[
            ("hyphenation", &[2, 6, 7][..]),
            ("computer", &[3][..]),
            ("algorithm", &[2, 4][..]),
            ("dictionary", &[3, 6][..]),
            ("typography", &[2, 5, 7][..]),
            ("language", &[3][..]),
            ("anfractuous", &[2, 6, 8][..]),
            ("ribonuclease", &[2, 6, 9][..]),
            ("encyclopedia", &[2, 4, 7, 9][..]),
            ("Mississippi", &[3, 6][..]),
        ];
        for (word, expected) in cases {
            let got = h.hyphenate(word);
            assert_eq!(
                got, *expected,
                "en-us hyphenation diverged for `{word}`: got {got:?}, expected {expected:?}",
            );
        }
    }

    #[test]
    fn english_gb_canonical_breaks() {
        let h = english_gb();
        // British-English patterns differ from US in subtle places (e.g.
        // `algorithm` only allows the `al-` break, `dictionary` is split
        // `dic-tion-ary` not `dic-tio-nary`). Anchored against the canonical
        // TeX `hyph-en-gb.tex` output.
        let cases: &[(&str, &[usize])] = &[
            ("hyphenation", &[2, 6, 7][..]),
            ("computer", &[3][..]),
            ("algorithm", &[2][..]),
            ("dictionary", &[3, 7][..]),
            ("language", &[3][..]),
            ("oxygen", &[3][..]),
            ("knowledge", &[4][..]),
            ("information", &[2, 6, 7][..]),
            ("government", &[3, 6][..]),
            ("typography", &[2, 4][..]),
        ];
        for (word, expected) in cases {
            let got = h.hyphenate(word);
            assert_eq!(
                got, *expected,
                "en-gb hyphenation diverged for `{word}`: got {got:?}, expected {expected:?}",
            );
        }
    }

    #[test]
    fn czech_canonical_breaks() {
        let h = czech();
        // Czech patterns from hyph-cs (CC BY 4.0, see
        // `assets/hyphenation/cs-hyph-cs.pat`). Anchors are common Czech words
        // long enough to permit at least one break (Czech `(left_min,
        // right_min) = (2, 3)`).
        let cases: &[(&str, &[usize])] = &[
            ("literatura", &[2, 4, 6][..]),
            // Multi-byte UTF-8 (`Č`, `š`, `é`) — offsets are byte indices, not
            // grapheme positions. `Če-s-ko-s-lo-ven-sko`: the handbook lets `s`
            // go to either side of `sk` and `sl` (the tex-hyphen set had only `Čes-`).
            ("Československo", &[3, 4, 6, 7, 9, 12][..]),
            ("programování", &[3, 6, 8][..]),
            ("dokumentace", &[2, 4, 7][..]),
            ("počítač", &[2, 6][..]),
            ("matematika", &[2, 4, 6][..]),
            ("univerzita", &[3, 6][..]),
            ("informace", &[2, 5][..]),
            ("technologie", &[4, 6, 8][..]),
            // Not a Czech spelling: the handbook's rules read `ph` as two
            // consonants and split between them, `hyp-he-nace`.
            ("hyphenace", &[3, 5][..]),
        ];
        for (word, expected) in cases {
            let got = h.hyphenate(word);
            assert_eq!(
                got, *expected,
                "cs hyphenation diverged for `{word}`: got {got:?}, expected {expected:?}",
            );
        }
    }

    /// KNOWN REGRESSION, not the correct break. `doopravdy` is do + opravdy,
    /// and the handbook splits it `do-oprav-dy`; the tex-hyphen set gave
    /// `do-opravdy`. hyph-cs a9b15798 does not see the prefix `do-` (the
    /// remainder `opravdy` is too rare in its corpus) and its pattern `oop3r`
    /// splits around the `p` of `pr` after the one-letter prefix `o`, giving
    /// `doo-p-ravdy` (offsets 3 and 4), and no split after `do-`.
    /// To be fixed in hyph-cs's labels; when a newer pin fixes it, this test
    /// fails and should become a canonical case with `[2]`.
    #[test]
    fn czech_known_regression_doopravdy() {
        assert_eq!(
            czech().hyphenate("doopravdy"),
            vec![3, 4],
            "doopravdy changed; if it is now `do-opravdy` ([2]), the known regression is fixed: \
             move it to czech_canonical_breaks"
        );
    }

    #[test]
    fn german_1996_canonical_breaks() {
        let h = german_1996();
        // German 1996 reform patterns. `(left_min, right_min) = (2, 2)`.
        let cases: &[(&str, &[usize])] = &[
            ("Wissenschaft", &[3, 6][..]),
            ("Hyphenierung", &[2, 5, 8][..]),
            ("Buchstabe", &[4, 7][..]),
            ("Mathematik", &[2, 5, 7][..]),
            // `ä` and `ü` are 2-byte UTF-8; offsets are byte indices.
            ("Universität", &[3, 6, 8][..]),
            ("Computer", &[3, 5][..]),
            ("Information", &[2, 5, 7, 9][..]),
            ("Bücher", &[3][..]),
            ("Sprache", &[4][..]),
            ("Programmierung", &[3, 7, 10][..]),
        ];
        for (word, expected) in cases {
            let got = h.hyphenate(word);
            assert_eq!(
                got, *expected,
                "de-1996 hyphenation diverged for `{word}`: got {got:?}, expected {expected:?}",
            );
        }
    }

    #[test]
    fn french_canonical_breaks() {
        let h = french();
        // French patterns from `hyph-fr.tex`. `(left_min, right_min) = (2, 3)`.
        // Multi-byte UTF-8 in `université`, `bibliothèque`, `mathématique`.
        let cases: &[(&str, &[usize])] = &[
            ("beaucoup", &[4][..]),
            ("typographie", &[2, 4, 7][..]),
            ("ordinateur", &[2, 4, 6][..]),
            ("algorithme", &[2, 4][..]),
            ("dictionnaire", &[3, 7][..]),
            ("information", &[2, 5, 7][..]),
            ("université", &[3, 6][..]),
            ("bibliothèque", &[2, 6][..]),
            ("programmation", &[3, 7, 9][..]),
            ("mathématique", &[2, 6, 8][..]),
        ];
        for (word, expected) in cases {
            let got = h.hyphenate(word);
            assert_eq!(
                got, *expected,
                "fr hyphenation diverged for `{word}`: got {got:?}, expected {expected:?}",
            );
        }
    }

    // -- from_lang() end-to-end ---------------------------------------------

    #[test]
    fn from_lang_returns_loaded_hyphenator() {
        // Spec acceptance: `from_lang("en-us")` returns the en-US
        // dictionary and hyphenates "hyphenation" at the expected
        // offsets.
        let h = from_lang("en-us").expect("en-us should resolve");
        assert_eq!(h.lang(), Lang::EnglishUS);
        assert_eq!(h.hyphenate("hyphenation"), vec![2, 6, 7]);
    }

    #[test]
    fn from_lang_unknown_returns_none() {
        // Spec acceptance: unknown language -> None, no panic.
        assert!(from_lang("ja-JP").is_none());
        assert!(from_lang("xx").is_none());
        assert!(from_lang("").is_none());
    }

    #[test]
    fn from_lang_static_identity_is_stable() {
        // Two calls return the same `&'static Hyphenator` — the OnceLock
        // caches the load. Pointer equality is the load-bearing check
        // because Issue 45 will key paragraph-shaping caches off the
        // hyphenator address.
        let a = from_lang("en-us").unwrap();
        let b = from_lang("en-US").unwrap();
        assert!(std::ptr::eq(a, b));
    }

    #[test]
    fn hyphenate_is_case_insensitive() {
        // The `hyphenation` crate's `Standard::hyphenate` lower-cases
        // before pattern lookup. Test against `Mississippi` (mixed case)
        // matching the all-lowercase output — byte offsets are the same
        // because both strings have identical UTF-8 length per char.
        let h = english_us();
        assert_eq!(h.hyphenate("Mississippi"), h.hyphenate("mississippi"));
        assert_eq!(h.hyphenate("HYPHENATION"), h.hyphenate("hyphenation"));
    }

    #[test]
    fn short_words_have_no_breaks() {
        // Words shorter than `left_min + right_min` produce zero break
        // points — the boundary checks in `Hyphenator::boundaries` short-
        // circuit. Phase 2's K-P loop will treat these as atomic.
        let h = english_us();
        assert!(h.hyphenate("a").is_empty());
        assert!(h.hyphenate("ab").is_empty());
        assert!(h.hyphenate("abc").is_empty());
    }

    #[test]
    fn empty_word_produces_no_breaks() {
        // Empty input is well-defined: zero breaks, no panic. Defensive
        // test because the inline layout (Issue 45) may pass empty
        // segments from punctuation-only runs.
        let h = english_us();
        assert!(h.hyphenate("").is_empty());
    }

    #[test]
    fn issue_306_single_char_keep_set_per_locale() {
        // Czech: the eight one-letter prepositions / conjunctions.
        let cs = Lang::Czech.single_char_keep_set();
        for c in ['k', 's', 'v', 'z', 'o', 'u', 'a', 'i'] {
            assert!(cs.contains(&c), "cs keep set missing {c:?}");
        }
        assert_eq!(cs.len(), 8);

        // English (both regional variants): the article `a` and the
        // pronoun `I` (stored lowercased as `i`).
        for lang in [Lang::EnglishUS, Lang::EnglishGB] {
            let en = lang.single_char_keep_set();
            assert!(en.contains(&'a'), "{lang:?} keep set missing `a`");
            assert!(en.contains(&'i'), "{lang:?} keep set missing `i`");
            assert_eq!(en.len(), 2);
        }

        // German / French ship no keep set → rule off for them.
        assert!(Lang::German1996.single_char_keep_set().is_empty());
        assert!(Lang::French.single_char_keep_set().is_empty());
    }

    // -- Issue 402: offsets never split a multi-byte codepoint ----------------
    //
    // The upstream `hyphenation` crate lowercases the word before
    // pattern matching and remaps the byte offsets back onto the
    // original string — but its remap only special-cases İ (U+0130).
    // U+212A KELVIN SIGN (3 bytes → 1-byte `k`) and U+1E9E CAPITAL
    // SHARP S (3 bytes → 2-byte `ß`) shrink when lowercased, so the
    // raw upstream offsets shift and can land mid-codepoint. The
    // wrapper enforces the documented char-boundary contract itself.

    /// Assert the [`Hyphenator::hyphenate`] contract for one word: every
    /// offset is a char boundary strictly inside the word, and the
    /// documented `&word[..b]` / `&word[b..]` slicing cannot panic.
    fn assert_breaks_are_valid(h: &Hyphenator, word: &str) {
        for b in h.hyphenate(word) {
            assert!(
                b > 0 && b < word.len(),
                "edge offset {b} leaked for {word:?} (len {})",
                word.len()
            );
            assert!(
                word.is_char_boundary(b),
                "mid-codepoint offset {b} leaked for {word:?}"
            );
            // The documented consumer pattern — must not panic.
            let (head, tail) = (&word[..b], &word[b..]);
            assert_eq!(head.len() + tail.len(), word.len());
        }
    }

    #[test]
    fn issue_402_kelvin_sign_offsets_are_char_boundaries() {
        // The review repro: the upstream crate matches the lowercased
        // "working" and returns raw offset 4 — inside the 3-byte
        // KELVIN SIGN (bytes 3..6) of the original string. Pre-fix,
        // `&word[..4]` panicked in every consumer.
        let word = "wor\u{212A}ing";
        let h = from_lang("en-us").expect("en-us should resolve");
        assert_breaks_are_valid(h, word);
        // The same word must be harmless under every shipped dictionary
        // (any of them could receive it via the HTML `lang` walk).
        for lang in [
            Lang::Czech,
            Lang::EnglishUS,
            Lang::EnglishGB,
            Lang::German1996,
            Lang::French,
        ] {
            assert_breaks_are_valid(by_variant(lang).unwrap(), word);
        }
    }

    #[test]
    fn issue_402_capital_sharp_s_offsets_are_char_boundaries() {
        // U+1E9E lowercases to ß (3 bytes → 2), shifting every
        // upstream offset after it back by one byte relative to the
        // original string — so a remapped break can land inside a
        // *later* multi-byte char too. German-shaped words through the
        // de-1996 dictionary.
        let h = german_1996();
        for word in [
            "STRA\u{1E9E}E",
            "GRO\u{1E9E}ARTIG",
            "FU\u{1E9E}BALLMANNSCHAFT",
            // ẞ followed by a 2-byte umlaut: a shifted offset could
            // land inside the Ä.
            "GRO\u{1E9E}V\u{C4}TER",
        ] {
            assert_breaks_are_valid(h, word);
        }
        // Synthetic en-us variant per the issue brief — the pattern
        // set doesn't matter, only that no raw offset leaks.
        assert_breaks_are_valid(english_us(), "mi\u{1E9E}i\u{1E9E}ippi");
    }

    #[test]
    fn issue_402_ordinary_hyphenation_unchanged() {
        // Sanity: the boundary filter is a no-op for well-behaved
        // words — the doctest anchor still holds, including for
        // multi-byte (but non-casefold-shrinking) input.
        assert_eq!(english_us().hyphenate("hyphenation"), vec![2, 6, 7]);
        assert_eq!(czech().hyphenate("Československo"), vec![3, 4, 6, 7, 9, 12]);
    }
}

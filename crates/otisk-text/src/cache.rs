//! In-memory font cache keyed by `(family, weight, style)`.
//!
//! Replaces Issue 17's temporary `BundledFontProvider`. The cache is
//! deterministic — its public lookup never observes a HashMap iteration
//! order — by keying families on a `BTreeMap<AtomString, …>` and selecting
//! the best weight (CSS Fonts 4 §5.2 directional search, Issue 406) via a
//! stable scan.
//!
//! Fallback semantics: when [`FontCache::lookup`] fails to find a matching
//! family, the caller (or the inline shaping pass via
//! [`FontCacheProvider`]) retries against the bundled `"GsEngine Default"`
//! family. The cache itself does not synthesise fallback links — that is a
//! higher-level policy decision folded into the [`FontProvider`] impl
//! below.
//!
//! ## Issue 59 — multi-face fallback chain
//!
//! Phase 3 widens the cache so a single CSS family can fall back to *other
//! faces* for codepoints it doesn't cover. The mechanism is a separate
//! [`FontCache::fallback_chain`] field — an ordered list of family names
//! the [`FontCacheProvider`] consults **after** the author's
//! `font-family` chain has been exhausted. The default cache
//! ([`FontCache::with_default`]) seeds the chain with
//! `[DEFAULT_FAMILY, "Noto Sans Hebrew", "Noto Sans Arabic", "Noto Sans CJK JP"]`
//! so a Latin paragraph mixing in Hebrew / Arabic / CJK codepoints picks up
//! real glyphs instead of `.notdef` tofu.
//!
//! ## Issue 154 — CJK punctuation fallback
//!
//! Phase 6 Issue 131 shipped the CJK upright counter-rotation envelope
//! around per-glyph rendering in vertical text. The remaining defect was
//! pure font coverage: the bundled Noto Sans Regular face does not contain
//! the 11 CJK upright-punctuation codepoints (U+300C / U+300D / U+300E /
//! U+300F / U+3001 / U+3002 / U+30FB / U+FF0C / U+FF0E / U+FF61 / U+FF64).
//! Issue 154 closes the gap by appending a tiny (~2.3 KB) Noto Sans CJK JP
//! subset — covering just those 11 codepoints — to the bundled fallback
//! chain under family name [`CJK_FAMILY`]. The fallback is bundled on **both**
//! native AND WASM targets so `wasm_parity` byte-identity holds; the
//! ~2.3 KB subset costs essentially nothing against the §4.2 5 MB compressed
//! budget. See `assets/README.md` for provenance and the subsetting recipe.
//!
//! Two methods cooperate:
//!
//! * [`FontCacheProvider::lookup`] (unchanged for ASCII / Latin paths) —
//!   returns the *first* face along the chain that registered for the
//!   requested family.
//! * [`FontCacheProvider::lookup_chain`] (new) — returns the **full
//!   ordered list** of faces along (author chain ⊕ fallback chain), each
//!   interned to a stable [`FontHandle`]. The inline shaping pass walks
//!   the list and re-shapes any cluster that produced a `.notdef` glyph
//!   against the next face.

use std::cell::OnceCell;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use otisk_asset::data::{self, DataItem};
use otisk_asset::AssetResolver;
use otisk_style::font::{FontHandle, FontStyle};

use crate::provider::FontProvider;
use otisk_style::atom::AtomString;
use otisk_style::css::parse::Stylesheet;

use super::face::FontFace;
use super::loader::{load_from_face_rules, FontLoadError, LoadedFace};

/// The family name reserved for the bundled fallback face. Lookups that
/// miss every author-supplied family retry against this name.
///
/// ## Generic-family mapping (Issue 354)
///
/// The cache has **no** dedicated handling for the CSS generic family
/// keywords (`serif`, `sans-serif`, `monospace`, `cursive`,
/// `fantasy`): no face is registered under those names, so a chain
/// like `["monospace"]` misses the author walk and resolves through
/// [`FontCache::fallback_chain`] to this bundled Noto Sans Regular.
/// That is a *deliberate documented mapping*, not an accident — the
/// bundle ships no fixed-pitch face (the synthetic `CFF Test` /
/// `Morx Test` faces are test-only and deliberately kept out of the
/// fallback chain), so the UA `pre` / `code` / `kbd` / `samp` / `tt`
/// `font-family: monospace` defaults (Issue 354) render in the same
/// proportional default face as body text. **Fidelity gap:** code
/// spans are not visually distinguished by pitch until a real
/// monospace face is bundled (deferred — bundle-budget + baseline
/// decision); authors get true fixed-pitch today by supplying a
/// monospace face via `@font-face` and naming it in `font-family`.
pub const DEFAULT_FAMILY: &str = "GsEngine Default";

/// Issue 59 — family name for the bundled Noto Sans Hebrew RTL fallback.
/// The face is registered automatically by [`FontCache::with_default`]
/// and threaded into [`FontCache::fallback_chain`] so a CSS family chain
/// like `["sans-serif"]` (which currently maps to the bundled default
/// Latin face for ASCII text) gains real Hebrew glyph coverage on the
/// fallback walk.
pub const HEBREW_FAMILY: &str = "Noto Sans Hebrew";

/// Issue 59 — family name for the bundled Noto Sans Arabic RTL
/// fallback. See [`HEBREW_FAMILY`] for the rationale.
pub const ARABIC_FAMILY: &str = "Noto Sans Arabic";

/// Issue 154 — family name for the bundled Noto Sans CJK JP fallback.
/// The face is registered automatically by [`FontCache::with_default`]
/// and threaded into [`FontCache::fallback_chain`] so a CSS family
/// chain like `["sans-serif"]` (which currently maps to the bundled
/// default Latin face) gains real CJK punctuation coverage on the
/// fallback walk — fixing the Issue 131 `.notdef` boxes in
/// `writing_mode_vertical_cjk_punct`.
pub const CJK_FAMILY: &str = "Noto Sans CJK JP";

/// Bundled Noto Sans Regular bytes. OFL-licensed (see `assets/README.md`).
/// Same asset Issue 17 baked in via `inline.rs`; the bytes are shared so
/// the binary size does not double.
pub const DEFAULT_FONT_BYTES: &[u8] = include_bytes!("../assets/font.ttf");

/// Bundled Noto Sans Bold bytes (weight 700). OFL-licensed (see
/// `assets/README.md`). Registered alongside the Regular face under
/// [`DEFAULT_FAMILY`] so author CSS that requests `font-weight: bold`
/// (and UA defaults for `<h1>..<h6>`, `<strong>`, `<b>`, `<th>`)
/// resolves to a real bold face instead of falling back to Regular.
/// Coverage is narrower than the Regular bundle — glyphs missing in
/// Bold fall through to the `.notdef` re-shape chain.
pub const BOLD_FONT_BYTES: &[u8] = include_bytes!("../assets/font-bold.ttf");

/// Issue 59 — bundled Noto Sans Hebrew Regular bytes. OFL-licensed (see
/// `assets/README.md`). ~27 KB — small enough that we bundle the full
/// face rather than a subset.
pub const HEBREW_FONT_BYTES: &[u8] = include_bytes!("../assets/NotoSansHebrew-Regular.ttf");

/// Issue 59 — bundled Noto Sans Arabic Regular bytes. OFL-licensed (see
/// `assets/README.md`). ~230 KB — keeps the WASM bundle under the
/// §4.2 5 MB compressed budget by a wide margin.
pub const ARABIC_FONT_BYTES: &[u8] = include_bytes!("../assets/NotoSansArabic-Regular.ttf");

/// Issue 154 — bundled Noto Sans CJK JP Regular subset bytes.
/// OFL-licensed (see `assets/README.md`). ~2.3 KB — subsetted from the
/// full Noto Sans CJK JP Regular (~16 MB) via fontTools' subsetter to
/// just the 11 CJK upright-punctuation codepoints used by
/// `is_upright_in_vertical_codepoint`. Sized so the WASM bundle stays
/// well under the §4.2 5 MB compressed budget and so native and WASM
/// targets stay byte-identical through `wasm_parity`.
pub const CJK_FONT_BYTES: &[u8] = include_bytes!("../assets/NotoSansCJKjp-Regular-subset.ttf");

/// Issue 155 — bundled **variable** Noto Sans (axes `wght` 100..900,
/// `wdth` 62.5..100), Latin/Latin-1/punctuation subset.
/// OFL-licensed (see `assets/README.md`). ~106 KB — subsetted via
/// fontTools' `pyftsubset` from upstream `NotoSans[wdth,wght].ttf`
/// preserving `fvar` / `gvar` / `HVAR` / `MVAR` so CSS Fonts 4 §6
/// `font-variation-settings` (plus the §3.1 continuous `font-weight`
/// / §3.2 percentage `font-stretch` / §3.3 `font-style: oblique
/// <angle>` widenings) can interpolate live at shape + emit time
/// via [`crate::pdf::subset::subset_with_axes`] (instance resolution,
/// see Issue 155 spec).
///
/// Registered under the family name [`VARIABLE_FAMILY`] so the
/// pseudo-class `font-family: "Noto Sans Variable"` in author CSS
/// reaches the variable face. NOT threaded into
/// [`FontCache::fallback_chain`] — variable-font instancing produces
/// distinct per-axis-tuple PDF font dicts, and threading the face
/// into the default chain would shift the wasm-parity SHA-256
/// baseline on every existing fixture (which currently fall back to
/// `DEFAULT_FAMILY` for ASCII text).
pub const VARIABLE_FONT_BYTES: &[u8] =
    include_bytes!("../assets/NotoSans-VariableFont_wdth_wght.ttf");

/// Issue 155 — family name for the bundled variable Noto Sans face.
/// Authors opt in explicitly via `font-family: "Noto Sans Variable"`.
pub const VARIABLE_FAMILY: &str = "Noto Sans Variable";

/// Issue 159 — bundled synthetic AAT-`morx` test font bytes (~850 B).
/// The font is hand-built by the script at
/// `crates/otisk/assets/synth/morx_test_font.py` (committed alongside
/// the binary so the corpus can be regenerated deterministically).
///
/// The font has exactly four glyphs (`.notdef`, `A`, `B`, `C`) and a
/// single `morx` chain carrying a Noncontextual (format-4) subtable
/// that maps glyph `A` (gid 1) -> glyph `C` (gid 3). There is **no**
/// `GSUB` table — so a shaper that only understands OpenType layout
/// will leave the input untouched. Rustybuzz 0.20.1 carries a full
/// AAT-`morx` implementation that activates automatically whenever the
/// face exposes a `morx` table and the direction is horizontal (the
/// engine's default), so the engine's existing
/// `rustybuzz::shape(&rb_face, &features, buf)` call inherits the
/// substitution without any new code path. See
/// `tests/issue_159_aat_morx.rs` for the parser-availability pin and
/// the shape-time application pin.
///
/// Test support: compiled only under `cfg(test)` or the `test-support`
/// feature, so a release build neither carries the bytes nor resolves
/// `font-family: "Morx Test"`. A document that needs the face in
/// production declares it with `@font-face`, as the
/// `aat_morx_substitutions` fixture does.
#[cfg(any(test, feature = "test-support"))]
pub const MORX_TEST_FONT_BYTES: &[u8] = include_bytes!("../assets/MorxTest-Regular.ttf");

/// Issue 159 — family name for the bundled synthetic AAT-`morx` test
/// font. Authors opt in explicitly via `font-family: "Morx Test"`. The
/// face is deliberately **NOT** appended to [`FontCache::fallback_chain`]
/// — its only legitimate use is the `aat_morx_substitutions` fixture and
/// the Issue 159 integration tests, and threading it into the default
/// chain would risk shifting the wasm-parity SHA-256 baseline on every
/// existing fixture that misses every author-supplied family.
#[cfg(any(test, feature = "test-support"))]
pub const MORX_TEST_FAMILY: &str = "Morx Test";

/// Issue 348 — bundled synthetic CFF-outline OpenType test font bytes
/// (~2 KB, sfnt magic `OTTO`, outlines in a `CFF ` table). The face is
/// hand-built by the script at
/// `crates/otisk/assets/synth/cff_test_font.py` (committed alongside
/// the binary so the corpus can be regenerated deterministically); it
/// is an original work of the otisk contributors under the repository's
/// own licence, Apache-2.0, like [`MORX_TEST_FONT_BYTES`].
///
/// 55 glyphs (`.notdef`, `space`, `period`, `A`–`Z`, `a`–`z`) with a
/// plain SID-keyed CFF — the same shape as real-world non-CID `.otf`
/// faces — so the PDF emit pipeline's CFF branch (`/FontFile3`
/// `/Subtype /OpenType` + `/CIDFontType0`, Issue 348) is exercised
/// end-to-end: `subsetter` 0.2.3 converts the CFF to CID-keyed with an
/// identity charset at subset time. See
/// `tests/issue_348_cff_fontfile3.rs`.
///
/// Test support, gated like [`MORX_TEST_FONT_BYTES`].
#[cfg(any(test, feature = "test-support"))]
pub const CFF_TEST_FONT_BYTES: &[u8] = include_bytes!("../assets/CFFTest-Regular.otf");

/// Issue 348 — family name for the bundled synthetic CFF test font.
/// Authors opt in explicitly via `font-family: "CFF Test"`. Like
/// [`MORX_TEST_FAMILY`], the face is deliberately **NOT** appended to
/// [`FontCache::fallback_chain`] — its only legitimate use is the
/// Issue 348 integration tests, and threading it into the default
/// chain would risk shifting the wasm-parity SHA-256 baseline on
/// every existing fixture.
#[cfg(any(test, feature = "test-support"))]
pub const CFF_TEST_FAMILY: &str = "CFF Test";

/// One concrete face registered under some `(family, weight, style)` key.
///
/// Multiple faces can share a family (e.g. Regular + Bold + Italic of the
/// same typeface). The cache stores them as a flat `Vec` per family;
/// lookup walks the vec linearly — small families (≤ 5 faces in practice)
/// make a `BTreeMap`-on-`(weight, style)` overkill.
#[derive(Clone)]
pub struct RegisteredFace {
    /// CSS numeric weight (100–900).
    pub weight: u16,
    /// `font-style` axis. Phase 1 only emits [`FontStyle::Normal`]; the
    /// field is kept so a follow-up can land italic without changing the
    /// public type.
    pub style: FontStyle,
    /// The actual face. `Arc` so the same bytes can be shared between the
    /// cache and any shaper / PDF emitter that grabs a handle.
    pub face: Arc<FontFace>,
    /// Issue 464 — where this face came from, used **only** to break an
    /// otherwise exact tie in [`FontCache::lookup`] (same family, same
    /// resolved weight key, same style). Lower wins:
    ///
    /// | rank | origin |
    /// |------|--------|
    /// | 0 | the document's own `@font-face` |
    /// | 1 | a caller-registered face (`EngineBuilder::with_font`) |
    /// | 2 | a bundled fallback face |
    ///
    /// Without this the tie went to whichever face was registered first,
    /// and the bundled faces are seeded first — so a caller provisioning
    /// their own cut of a bundled family (`Noto Sans Hebrew`, …) was
    /// silently ignored in favour of the bundled one. Private because
    /// only the `register*` methods construct a `RegisteredFace`.
    rank: u8,
}

/// Issue 464 — [`FontCache::lookup`]'s sort key: the CSS Fonts 4 §5.2
/// weight-match key first, then the origin rank as an exact-tie break.
/// Lower wins.
type LookupKey = ((u8, u16), u8);

/// Issue 464 — tie-break ranks for [`RegisteredFace::rank`].
const RANK_AUTHOR: u8 = 0;
const RANK_REGISTERED: u8 = 1;
const RANK_BUNDLED: u8 = 2;

/// Resolves CSS `font-family` chains to [`FontFace`]s.
///
/// Public API:
/// * [`Self::new`] / [`Self::with_default`] — constructors.
/// * [`Self::register`] — push one face under a family/weight/style key.
/// * [`Self::lookup`] — exact `(family, weight, style)` match with the
///   CSS Fonts 4 §5.2 directional weight search (Issue 406).
/// * [`Self::build_from_stylesheet`] — high-level constructor that
///   resolves every `@font-face` rule against an [`AssetResolver`] and
///   folds the results into a cache pre-populated with the default
///   fallback.
///
/// Determinism: `BTreeMap` keyed on [`AtomString`] gives stable iteration
/// order; [`Self::register`] appends to a `Vec` in insertion order;
/// [`Self::lookup`]'s tie-break is "best §5.2 directional weight key,
/// then earliest insertion" (equal keys imply equal weights — duplicate
/// registrations — so the earliest-registered face wins).
#[derive(Default)]
pub struct FontCache {
    /// One entry per CSS `font-family` name. Each value is a list of
    /// faces registered under that family, in insertion order.
    pub families: BTreeMap<AtomString, Vec<RegisteredFace>>,
    /// Issue 59 — ordered list of family names tried *after* the
    /// author's `font-family` chain has been exhausted. The default
    /// cache populates this with `[DEFAULT_FAMILY, HEBREW_FAMILY,
    /// ARABIC_FAMILY, CJK_FAMILY]` (CJK appended by Issue 154); an
    /// empty vec disables fallback entirely.
    ///
    /// [`FontCacheProvider::lookup`] consults the chain when the
    /// author chain misses; [`FontCacheProvider::lookup_chain`]
    /// returns the **union** of both chains so the inline shaping
    /// pass can re-shape `.notdef` clusters against later faces.
    pub fallback_chain: Vec<AtomString>,
}

impl FontCache {
    /// Empty cache. Lookups against an empty cache return `None`; the
    /// caller is responsible for falling back. Most callers want
    /// [`Self::with_default`] instead.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Empty cache pre-populated with the bundled Noto Sans Regular under
    /// the family name [`DEFAULT_FAMILY`], weight 400, style Normal,
    /// plus the bundled RTL fallback faces ([`HEBREW_FAMILY`],
    /// [`ARABIC_FAMILY`]) and the CJK punctuation fallback
    /// ([`CJK_FAMILY`], Issue 154).
    ///
    /// The [`Self::fallback_chain`] is seeded with all four family
    /// names in priority order so a CSS chain that misses every
    /// author-supplied family (or whose chosen face has no glyph for
    /// the input codepoint) still recovers real glyphs from the bundled
    /// Latin / Hebrew / Arabic / CJK faces.
    ///
    /// # Panics
    ///
    /// Panics if any of the bundled fonts fail to parse. The assets ship
    /// with the crate and are verified in tests, so this is only
    /// reachable on a corrupted build.
    #[must_use]
    pub fn with_default() -> Self {
        let bundled = bundled_faces();
        let mut cache = Self::default();
        cache.register_ranked(
            AtomString::from(DEFAULT_FAMILY),
            400,
            FontStyle::Normal,
            Arc::clone(&bundled.regular),
            RANK_BUNDLED,
        );
        cache.register_ranked(
            AtomString::from(DEFAULT_FAMILY),
            700,
            FontStyle::Normal,
            Arc::clone(&bundled.bold),
            RANK_BUNDLED,
        );
        // Issue 59 — bundle Noto Sans Hebrew + Arabic as fallback faces.
        // They're registered under their own family names AND threaded
        // into the cache's `fallback_chain` so author CSS does NOT need
        // to mention them explicitly — RTL codepoints inside a default
        // sans-serif paragraph still pick up real glyphs via the
        // `.notdef` re-shape pass in [`crate::layout::inline`].
        cache.register_ranked(
            AtomString::from(HEBREW_FAMILY),
            400,
            FontStyle::Normal,
            Arc::clone(&bundled.hebrew),
            RANK_BUNDLED,
        );
        cache.register_ranked(
            AtomString::from(ARABIC_FAMILY),
            400,
            FontStyle::Normal,
            Arc::clone(&bundled.arabic),
            RANK_BUNDLED,
        );
        // Issue 154 — bundle a tiny Noto Sans CJK JP subset covering the
        // 11 CJK upright-punctuation codepoints. Same mechanism as the
        // RTL fallback: registered under its own family name and
        // appended to `fallback_chain` so a default Latin paragraph
        // mixing in CJK punctuation (e.g. `「Hello」、World。`) picks
        // up real glyphs through the inline shaping pass's `.notdef`
        // re-shape.
        cache.register_ranked(
            AtomString::from(CJK_FAMILY),
            400,
            FontStyle::Normal,
            Arc::clone(&bundled.cjk),
            RANK_BUNDLED,
        );
        // Issue 155 — register the bundled variable Noto Sans face
        // under [`VARIABLE_FAMILY`]. Authors reach it by spelling
        // `font-family: "Noto Sans Variable"`. Deliberately NOT
        // appended to `fallback_chain`: the variable face's per-
        // axis-tuple PDF font dicts would otherwise change the
        // existing wasm-parity baseline.
        cache.register_ranked(
            AtomString::from(VARIABLE_FAMILY),
            400,
            FontStyle::Normal,
            Arc::clone(&bundled.variable),
            RANK_BUNDLED,
        );
        #[cfg(any(test, feature = "test-support"))]
        cache.register_test_faces(&bundled);
        cache.fallback_chain = vec![
            AtomString::from(DEFAULT_FAMILY),
            AtomString::from(HEBREW_FAMILY),
            AtomString::from(ARABIC_FAMILY),
            AtomString::from(CJK_FAMILY),
        ];
        cache
    }

    /// Register the two synthetic test faces, [`MORX_TEST_FAMILY`] and
    /// [`CFF_TEST_FAMILY`], so tests reach them by family name.
    ///
    /// Called from [`Self::with_default`] in test builds only. Neither
    /// face joins [`Self::fallback_chain`], so a document that never
    /// names them renders exactly as it does in a release build.
    #[cfg(any(test, feature = "test-support"))]
    fn register_test_faces(&mut self, bundled: &BundledFaces) {
        // Issue 159: the synthetic AAT-`morx` face, pinned by the
        // `aat_morx_substitutions` fixture and the Issue 159 tests.
        self.register_ranked(
            AtomString::from(MORX_TEST_FAMILY),
            400,
            FontStyle::Normal,
            Arc::clone(&bundled.morx_test),
            RANK_BUNDLED,
        );
        // Issue 348: the synthetic CFF-outline face that pins the
        // `/FontFile3` + `/CIDFontType0` emit branch.
        self.register_ranked(
            AtomString::from(CFF_TEST_FAMILY),
            400,
            FontStyle::Normal,
            Arc::clone(&bundled.cff_test),
            RANK_BUNDLED,
        );
    }

    /// Register `face` under `(family, weight, style)`.
    ///
    /// Subsequent registrations for the same triple *append* — the cache
    /// preserves every registered face. Lookup tie-break is "first match
    /// wins" within a `(weight, style)` bucket; multiple faces with the
    /// exact same key effectively shadow each other in insertion order.
    pub fn register(
        &mut self,
        family: AtomString,
        weight: u16,
        style: FontStyle,
        face: Arc<FontFace>,
    ) {
        self.register_ranked(family, weight, style, face, RANK_AUTHOR);
    }

    /// Issue 464 — [`Self::register`] with an explicit precedence rank.
    fn register_ranked(
        &mut self,
        family: AtomString,
        weight: u16,
        style: FontStyle,
        face: Arc<FontFace>,
        rank: u8,
    ) {
        self.families
            .entry(family)
            .or_default()
            .push(RegisteredFace {
                weight,
                style,
                face,
                rank,
            });
    }

    /// Look up the best matching face for `(family, weight, style)`.
    ///
    /// Algorithm:
    /// 1. If no face is registered for `family` → `None`.
    /// 2. Else: scan the family's faces and pick the one with the
    ///    matching `style` and the best CSS Fonts 4 §5.2 directional
    ///    weight key (see [`weight_match_key`], Issue 406). Ties (only
    ///    possible between duplicate registrations of the *same* weight)
    ///    go to the earliest-registered face (stable scan).
    /// 3. If no face matches the requested `style`, fall back to the
    ///    §5.2-best weight among *all* faces of that family.
    #[must_use]
    pub fn lookup(
        &self,
        family: &AtomString,
        weight: u16,
        style: FontStyle,
    ) -> Option<Arc<FontFace>> {
        let faces = self.families.get(family)?;
        if faces.is_empty() {
            return None;
        }
        // Prefer matching style. Issue 464 — the sort key is
        // `(weight_key, rank)`, so the CSS Fonts 4 §5.2 weight search still
        // decides first and `rank` only breaks an otherwise exact tie
        // (author `@font-face` > caller-registered > bundled). Before this
        // the tie went to the earliest registration, which is always a
        // bundled face.
        let mut best: Option<(&RegisteredFace, LookupKey)> = None;
        for f in faces {
            if f.style != style {
                continue;
            }
            let key = (weight_match_key(weight, f.weight), f.rank);
            match best {
                Some((_, k)) if k <= key => {}
                _ => best = Some((f, key)),
            }
        }
        if let Some((f, _)) = best {
            return Some(f.face.clone());
        }
        // Style mismatch: fall back to any face in the family, same
        // §5.2 directional weight rule.
        let mut any: Option<(&RegisteredFace, LookupKey)> = None;
        for f in faces {
            let key = (weight_match_key(weight, f.weight), f.rank);
            match any {
                Some((_, k)) if k <= key => {}
                _ => any = Some((f, key)),
            }
        }
        any.map(|(f, _)| f.face.clone())
    }

    /// Build a cache from a parsed [`Stylesheet`] by resolving every
    /// `@font-face` rule against `resolver`.
    ///
    /// The cache is pre-populated with the bundled default face (so the
    /// fallback chain in the inline shaping pass always succeeds). Any
    /// per-rule failure is collected into the returned
    /// `Vec<FontLoadError>` rather than aborting — the caller decides
    /// whether to escalate. Each `FontLoadError` carries the family +
    /// source URL so the diagnostic builder (Issue 26) can produce a
    /// designer-readable message.
    ///
    /// Determinism: rules are processed in source order; `BTreeMap`
    /// iteration is stable; the resolver is the only nondeterminism
    /// boundary (callers supply a deterministic resolver).
    #[must_use]
    pub fn build_from_stylesheet(
        stylesheet: &Stylesheet,
        resolver: &dyn AssetResolver,
    ) -> (Self, Vec<FontLoadError>) {
        let mut cache = Self::with_default();
        let (loaded, errors) = load_from_face_rules(&stylesheet.font_face_rules, resolver);
        for LoadedFace {
            family,
            weight,
            style,
            face,
        } in loaded
        {
            cache.register(family, weight, style, face);
        }
        (cache, errors)
    }

    /// Issue 252 (Phase 8) — build a [`fontdb::Database`] from this
    /// cache's registered faces.
    ///
    /// Walks `self.families` in `BTreeMap` (deterministic) order; for
    /// each registered face, calls
    /// [`fontdb::Database::load_font_data`] with a fresh `Vec<u8>` copy
    /// of the face's bytes. `fontdb` re-parses each face on insertion
    /// to extract its own family-name + weight + style metadata (via
    /// `ttf-parser`); the engine's cached metadata is not propagated
    /// through this boundary, so a face registered under a CSS-only
    /// family name (e.g. an `@font-face src` aliased to "MyHeading"
    /// against bytes whose `name` table says "Inter") will appear in
    /// the fontdb under "Inter", not "MyHeading". This matches what
    /// `usvg` queries against (SVG resolves family names against the
    /// font's `name` table, not against a CSS alias) and keeps the
    /// determinism story simple — fontdb's iteration order is
    /// SlotMap-stable as long as we insert faces in the same order
    /// every time.
    ///
    /// Cost: one `Vec<u8>` clone per registered face. The PDF-emit
    /// subsetter (`subsetter` crate) reads its own copy of the bytes
    /// downstream, so the duplication is unavoidable without API
    /// surgery on `fontdb`; the heap cost is bounded by the font count
    /// (≤ 5 in the default cache, ≤ 50 in practice for a heavy
    /// `@font-face` document — tens of MB at worst).
    ///
    /// The returned database is not pre-populated with system fonts;
    /// the caller is responsible for any host-side `load_system_fonts`
    /// call if they want SVG `<text>` to reach beyond the engine's
    /// CSS-registered face set. The engine's default pipeline does
    /// NOT enable system-font discovery, preserving the spec's §3.7
    /// sandboxed-by-default posture.
    #[must_use]
    pub fn to_fontdb(&self) -> fontdb::Database {
        let mut db = fontdb::Database::new();
        // Insertion order is family-name (BTreeMap-ordered) then
        // per-family insertion order — both stable, so the resulting
        // fontdb's internal SlotMap keys are deterministic across
        // runs.
        for (family, faces) in &self.families {
            // The alias a face gets below, when its own names lack it.
            let add_alias = |info: &mut fontdb::FaceInfo| {
                let already_named = info
                    .families
                    .iter()
                    .any(|(name, _)| name.as_str() == family.as_str());
                if !already_named {
                    info.families
                        .push((family.to_string(), fontdb::Language::English_UnitedStates));
                }
            };
            for face in faces {
                if let Some(item) = face.face.missing() {
                    if let Some(mut info) = missing_face_info(item, &face.face) {
                        add_alias(&mut info);
                        db.push_face_info(info);
                    }
                    continue;
                }
                let bytes: Vec<u8> = (*face.face.bytes).clone();
                // Issue 464 — expose the face under the family name the
                // engine knows it by, as well as the ones its own `name`
                // table declares.
                //
                // `load_font_source` names each face from its `name`
                // table only, so a face registered under a CSS-only
                // family (an `@font-face { font-family: 'Brand' }` over
                // bytes whose name table says "Inter") was invisible to
                // SVG `<text font-family="Brand">` — measured as zero
                // painted glyphs. HTML text never had this problem
                // because it resolves through this cache, not fontdb.
                //
                // The face is parsed in a scratch database and re-pushed
                // with the alias MERGED INTO the existing entry, so the
                // output holds exactly **one** entry per face. The first
                // cut pushed a second, aliased entry alongside the
                // original; that duplication made svg2pdf emit a PDF
                // carrying a reference to a font object it never wrote
                // (`img_svg_with_text` rendered pixel-identically but
                // `pdf-extract` could not resolve object 25). One entry
                // per face, several names on it, is the shape that
                // cannot desynchronise.
                let mut scratch = fontdb::Database::new();
                let source = fontdb::Source::Binary(Arc::new(bytes));
                for id in scratch.load_font_source(source) {
                    let Some(info) = scratch.face(id) else {
                        continue;
                    };
                    let mut info = info.clone();
                    info.id = fontdb::ID::dummy();
                    // The alias is APPENDED, never inserted at the front:
                    // fontdb treats `families[0]` as the primary name, and
                    // usvg / svg2pdf carry that through to the embedded
                    // font. Displacing a face's own primary name perturbs
                    // resolution, and the emitted font objects, for
                    // documents that never asked for the alias. Appending
                    // adds a way to find the face without changing what it
                    // is called.
                    add_alias(&mut info);
                    db.push_face_info(info);
                }
            }
        }
        // NOT wired here: the CSS generic families (`sans-serif`,
        // `serif`, …). Pointing usvg's `family_sans_serif` &c. at the
        // bundled face was tried and reverted — it changed which face SVG
        // text with **no** `font-family` resolves to, which perturbed the
        // `img_svg_with_text` fixture's embedded font objects and tripped
        // an svg2pdf `embed_text` emit path on Linux that produced a PDF
        // referencing a font object it never wrote. It is also out of
        // scope: generic-family handling is a deliberate documented gap
        // (see `DEFAULT_FAMILY`, Issue 354), and closing it belongs with
        // that issue and its golden regen, not smuggled in alongside an
        // alias fix.
        db
    }

    /// Issue 464 — register raw font `bytes` under `family`.
    ///
    /// This is the primitive behind the caller-facing font registry: it
    /// parses the bytes through [`FontFace::parse`] — so the OS/2
    /// embedding-permission check (`fsType=2` rejection) applies exactly
    /// as it does to an `@font-face` load, and registration is **not** a
    /// way around it — then derives weight and style from the face's own
    /// metadata rather than making the caller restate them.
    ///
    /// # Errors
    ///
    /// Propagates [`FontError`] from the parse: malformed bytes, a
    /// restricted-embedding face, or a face carrying no embeddable
    /// outline table.
    pub fn register_bytes(
        &mut self,
        family: AtomString,
        bytes: Vec<u8>,
    ) -> Result<(), super::error::FontError> {
        let face = FontFace::parse(bytes)?;
        let weight = face.face.weight().to_number();
        let style = if face.face.is_italic() {
            FontStyle::Italic
        } else {
            FontStyle::Normal
        };
        self.register_ranked(family, weight, style, Arc::new(face), RANK_REGISTERED);
        Ok(())
    }

    /// Render the cache to a deterministic, byte-stable string for
    /// the determinism test. One line per registered face:
    ///
    /// ```text
    /// family="MyFont" weight=700 style=Normal bytes=12345
    /// ```
    ///
    /// The byte count proves two byte-equal `@font-face` inputs produce
    /// byte-equal caches; the family / weight / style line up with the
    /// `register` argument order.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn format_cache(&self) -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        for (family, faces) in &self.families {
            for f in faces {
                let _ = writeln!(
                    out,
                    "family={:?} weight={} style={:?} bytes={}",
                    family.as_str(),
                    f.weight,
                    f.style,
                    f.face.bytes.len(),
                );
            }
        }
        out
    }
}

/// Issue 406 — CSS Fonts 4 §5.2 directional weight-match key. Lower
/// keys are better; [`FontCache::lookup`] minimises this key over a
/// family's registered faces with a stable scan (earliest-registered
/// wins ties, which can only arise between duplicate registrations of
/// the same weight).
///
/// Encoding (group, distance), compared lexicographically:
///
/// * group 0 — exact match;
/// * desired in **[400, 500]**: group 1 = candidates above the desired
///   weight up to 500 (ascending), group 2 = candidates below the
///   desired weight (descending), group 3 = candidates above 500
///   (ascending);
/// * desired **< 400**: group 1 = candidates below (descending),
///   group 2 = candidates above (ascending);
/// * desired **> 500**: group 1 = candidates above (ascending),
///   group 2 = candidates below (descending).
///
/// This replaces the pre-Issue-406 `|requested - candidate|`
/// minimisation, which diverged from the spec on e.g. desired 600
/// against {500, 700} (abs-distance ties and the stable scan kept 500;
/// §5.2's ">500 → ascending first" requires 700).
fn weight_match_key(desired: u16, candidate: u16) -> (u8, u16) {
    if candidate == desired {
        (0, 0)
    } else if (400..=500).contains(&desired) {
        if candidate > desired && candidate <= 500 {
            (1, candidate - desired)
        } else if candidate < desired {
            (2, desired - candidate)
        } else {
            (3, candidate - desired)
        }
    } else if desired < 400 {
        if candidate < desired {
            (1, desired - candidate)
        } else {
            (2, candidate - desired)
        }
    } else {
        // desired > 500
        if candidate > desired {
            (1, candidate - desired)
        } else {
            (2, desired - candidate)
        }
    }
}

/// Issue 155 — canonical byte form of an axis tuple, used as an
/// intern-table key and PDF font-dict-name discriminator. Format:
/// `tag_bytes(4) ‖ value.to_bits().to_be_bytes()(4)` per axis, in
/// `BTreeMap`-sorted tag order. Two byte-equal tuples produce
/// byte-equal output → deterministic key; two byte-distinct tuples
/// cannot collide because the BTreeMap iteration is total + stable.
#[must_use]
pub(crate) fn canonical_axes_bytes(axes: &std::collections::BTreeMap<[u8; 4], f32>) -> Vec<u8> {
    let mut out = Vec::with_capacity(axes.len() * 8);
    for (tag, value) in axes {
        out.extend_from_slice(tag);
        out.extend_from_slice(&value.to_bits().to_be_bytes());
    }
    out
}

/// The bundled faces, parsed once per process and shared by every
/// [`FontCache::with_default`].
///
/// `with_default` runs on every render. Parsing the bundled set there
/// re-read 1.3 MB of fonts each time and, until GH #187, leaked a copy of
/// each one, which is most of what a long-lived `@otisk/preview` lost per
/// render. Sharing the faces also shares each face's cached rustybuzz
/// face and shape plans across renders. That changes no output: the
/// rustybuzz face depends only on the font, and a plan only on the font
/// and the key it is looked up by.
///
/// In a build that leaves its data out, a font the host has not supplied yet
/// is a stand-in ([`FontFace::stand_in`]), and the next render after
/// `otisk_asset::data::supply` gets the real one.
struct BundledFaces {
    regular: Arc<FontFace>,
    bold: Arc<FontFace>,
    hebrew: Arc<FontFace>,
    arabic: Arc<FontFace>,
    cjk: Arc<FontFace>,
    variable: Arc<FontFace>,
    #[cfg(any(test, feature = "test-support"))]
    morx_test: Arc<FontFace>,
    #[cfg(any(test, feature = "test-support"))]
    cff_test: Arc<FontFace>,
}

/// [`BundledFaces`], each parsed on first use.
///
/// # Panics
///
/// Panics if a bundled font fails to parse, which only a corrupted build
/// can reach (see [`FontCache::with_default`]).
fn bundled_faces() -> BundledFaces {
    static CJK: OnceLock<Arc<FontFace>> = OnceLock::new();
    #[cfg(any(test, feature = "test-support"))]
    static MORX_TEST: OnceLock<Arc<FontFace>> = OnceLock::new();
    #[cfg(any(test, feature = "test-support"))]
    static CFF_TEST: OnceLock<Arc<FontFace>> = OnceLock::new();
    BundledFaces {
        regular: item_face(DataItem::Regular, DEFAULT_FONT_BYTES),
        bold: item_face(DataItem::Bold, BOLD_FONT_BYTES),
        hebrew: item_face(DataItem::Hebrew, HEBREW_FONT_BYTES),
        arabic: item_face(DataItem::Arabic, ARABIC_FONT_BYTES),
        cjk: parsed_once(&CJK, CJK_FONT_BYTES, "Noto Sans CJK JP subset"),
        variable: item_face(DataItem::Variable, VARIABLE_FONT_BYTES),
        #[cfg(any(test, feature = "test-support"))]
        morx_test: parsed_once(&MORX_TEST, MORX_TEST_FONT_BYTES, "Morx Test font"),
        #[cfg(any(test, feature = "test-support"))]
        cff_test: parsed_once(&CFF_TEST, CFF_TEST_FONT_BYTES, "CFF Test font"),
    }
}

/// The face of a bundled font the build may leave out: the real one, or a
/// stand-in while its file is missing.
fn item_face(item: DataItem, bundled: &'static [u8]) -> Arc<FontFace> {
    static REAL: [OnceLock<Arc<FontFace>>; DataItem::ALL.len()] =
        [const { OnceLock::new() }; DataItem::ALL.len()];
    static STAND_INS: [OnceLock<Arc<FontFace>>; DataItem::ALL.len()] =
        [const { OnceLock::new() }; DataItem::ALL.len()];
    match data::bytes(item, bundled) {
        Some(bytes) => parsed_once(&REAL[item as usize], bytes, item.name()),
        None => {
            Arc::clone(STAND_INS[item as usize].get_or_init(|| Arc::new(FontFace::stand_in(item))))
        }
    }
}

fn parsed_once(
    cell: &'static OnceLock<Arc<FontFace>>,
    bytes: &'static [u8],
    what: &str,
) -> Arc<FontFace> {
    Arc::clone(cell.get_or_init(|| {
        Arc::new(
            FontFace::from_static(bytes)
                .unwrap_or_else(|e| panic!("bundled {what} must parse: {e:?}")),
        )
    }))
}

/// Characters neither the Hebrew nor the Arabic font has: CJK, Hangul,
/// arrows and symbols, emoji.
const NOT_IN_RTL_FONTS: [std::ops::RangeInclusive<u32>; 10] = [
    0x2190..=0x2219,
    0x221B..=0x25CB,
    0x25CD..=0x2BFF,
    0x2E80..=0x9FFF,
    0xAC00..=0xD7AF,
    0xF900..=0xFAFF,
    0xFF00..=0xFFEF,
    0x1F000..=0x1FAFF,
    0x20000..=0x2FFFF,
    0x30000..=0x3FFFF,
];

/// Arabic letters and digits, which the Hebrew font does not have. Combining
/// marks and shared punctuation are left out.
const ARABIC_LETTERS: [std::ops::RangeInclusive<u32>; 5] = [
    0x0620..=0x064A,
    0x0660..=0x0669,
    0x0671..=0x06D3,
    0xFB50..=0xFBB1,
    0xFE80..=0xFEFC,
];

/// What a script's own font is for, to guess from text alone.
const HEBREW_BLOCKS: [std::ops::RangeInclusive<u32>; 2] = [0x0590..=0x05FF, 0xFB1D..=0xFB4F];
const ARABIC_BLOCKS: [std::ops::RangeInclusive<u32>; 5] = [
    0x0600..=0x06FF,
    0x0750..=0x077F,
    0x0870..=0x08FF,
    0xFB50..=0xFDFF,
    0xFE70..=0xFEFC,
];

fn in_ranges(c: char, ranges: &[std::ops::RangeInclusive<u32>]) -> bool {
    ranges.iter().any(|range| range.contains(&(c as u32)))
}

/// [`FontProvider::passes_over`] for the fallback font `item`, whose file is
/// missing. `failed` says the render already lacks something.
///
/// Until then passing over must be exact, because the render may succeed. A
/// single character the real font does not have shapes there to one
/// `.notdef`, which the next face in the chain (the CJK subset, always
/// present, is the last) then replaces, so skipping the font leaves the same
/// result. For anything else the font counts as needed.
///
/// Once the render has failed, `text` may be here only because the default
/// font is missing too, so a script's font is asked for only when its own
/// script is in `text`.
fn passes_over_missing(item: DataItem, text: &str, failed: bool) -> bool {
    if failed {
        return match item {
            DataItem::Hebrew => !text.chars().any(|c| in_ranges(c, &HEBREW_BLOCKS)),
            DataItem::Arabic => !text.chars().any(|c| in_ranges(c, &ARABIC_BLOCKS)),
            _ => false,
        };
    }
    let mut chars = text.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else {
        return false;
    };
    match item {
        DataItem::Hebrew => in_ranges(c, &NOT_IN_RTL_FONTS) || in_ranges(c, &ARABIC_LETTERS),
        DataItem::Arabic => in_ranges(c, &NOT_IN_RTL_FONTS),
        _ => false,
    }
}

/// The bytes of a missing font in an SVG font database. `fontdb` picks a face
/// by the metadata beside it and asks for the bytes only to use the face, so
/// that is when the item is recorded.
struct MissingFontData {
    item: DataItem,
    stand_in: Arc<FontFace>,
}

impl AsRef<[u8]> for MissingFontData {
    fn as_ref(&self) -> &[u8] {
        // Looking for a character the chosen font lacks, usvg opens every
        // face in turn. When the chosen font is missing that says nothing
        // about the others, so then only the default faces are recorded.
        // The text laid out with this one is still wrong, whoever reads it.
        if !data::any_missing() || matches!(self.item, DataItem::Regular | DataItem::Bold) {
            data::record_missing(self.item);
        } else {
            data::count_stand_in_read();
        }
        self.stand_in.bytes.as_slice()
    }
}

/// What `fontdb` reads from the file of the bundled font `item`: its family
/// name, PostScript name and weight. All of them are upright, of normal
/// width and proportional.
fn svg_metadata(item: DataItem) -> Option<(&'static str, &'static str, u16)> {
    match item {
        DataItem::Regular => Some(("Noto Sans", "NotoSans-Regular", 400)),
        DataItem::Bold => Some(("Noto Sans", "NotoSans-Bold", 700)),
        DataItem::Hebrew => Some(("Noto Sans Hebrew", "NotoSansHebrew-Regular", 400)),
        DataItem::Arabic => Some(("Noto Sans Arabic", "NotoSansArabic-Regular", 400)),
        DataItem::Variable => Some(("Noto Sans", "NotoSans-Regular", 400)),
        _ => None,
    }
}

/// The `fontdb` entry of a font whose file is missing.
fn missing_face_info(item: DataItem, stand_in: &Arc<FontFace>) -> Option<fontdb::FaceInfo> {
    let (family, post_script_name, weight) = svg_metadata(item)?;
    Some(fontdb::FaceInfo {
        id: fontdb::ID::dummy(),
        source: fontdb::Source::Binary(Arc::new(MissingFontData {
            item,
            stand_in: Arc::clone(stand_in),
        })),
        index: 0,
        families: vec![(family.to_owned(), fontdb::Language::English_UnitedStates)],
        post_script_name: format!("{}{post_script_name}", data::STAND_IN_PREFIX),
        style: fontdb::Style::Normal,
        weight: fontdb::Weight(weight),
        stretch: fontdb::Stretch::Normal,
        monospaced: false,
    })
}

// ---------------------------------------------------------------------------
// FontProvider adapter
// ---------------------------------------------------------------------------

/// Adapter from [`FontCache`] to [`FontProvider`] (Issue 17's trait used by
/// the inline-layout pass).
///
/// `FontProvider::face` must return a `&FontFace` that outlives the
/// intern table's `RefCell` borrow. The provider keeps each interned face's
/// `Arc` in [`FaceSlots`], where an entry never moves once written, so the
/// reference borrows from the provider and everything it holds is freed
/// when the provider drops. Until GH #187 the provider leaked a
/// `Box<Arc<FontFace>>` per interned face instead, which kept every face a
/// render used (and its bytes) alive for the rest of the process.
pub struct FontCacheProvider<'a> {
    cache: &'a FontCache,
    /// Interior mutability for the intern table. The inline shaping pass
    /// is single-threaded per render, so `RefCell` is enough.
    interned: RefCell<Vec<InternedFace>>,
    /// The face behind each handle, by handle index.
    faces: FaceSlots,
}

/// An append-only list of faces whose entries stay put.
///
/// Slot `k` holds `2^k` entries and is allocated on first use, so pushing
/// never moves an earlier entry and 32 slots cover every `u32` handle. That
/// is what lets [`FontCacheProvider`] hand out a `&FontFace` tied to
/// `&self` without `unsafe` or a leak.
struct FaceSlots {
    slots: [OnceCell<Slot>; 32],
}

/// One [`FaceSlots`] slot: its entries, each written once.
type Slot = Box<[OnceCell<Arc<FontFace>>]>;

impl FaceSlots {
    fn new() -> Self {
        Self {
            slots: std::array::from_fn(|_| OnceCell::new()),
        }
    }

    /// The slot and the offset in it of entry `index`.
    fn position(index: usize) -> (usize, usize) {
        let n = index + 1;
        let slot = (usize::BITS - 1 - n.leading_zeros()) as usize;
        (slot, n - (1 << slot))
    }

    /// Store `face` as entry `index`. Entries are written once, in order.
    fn set(&self, index: usize, face: Arc<FontFace>) {
        let (slot, offset) = Self::position(index);
        let entries =
            self.slots[slot].get_or_init(|| (0..1usize << slot).map(|_| OnceCell::new()).collect());
        let stored = entries[offset].set(face);
        debug_assert!(stored.is_ok(), "face slot {index} written twice");
    }

    fn get(&self, index: usize) -> Option<&FontFace> {
        let (slot, offset) = Self::position(index);
        let face = self.slots.get(slot)?.get()?.get(offset)?.get()?;
        Some(face)
    }
}

struct InternedFace {
    /// Pointer-identity key into the cache: two faces equal iff the
    /// underlying `Arc` points at the same allocation **and** the
    /// requested OT variation tuple matches. Issue 155 widened the
    /// intern key from the face pointer alone to `(arc_ptr,
    /// axes_key)` so two segments that share a face but request
    /// different `font-variation-settings` resolve to distinct
    /// [`FontHandle`]s — each handle then drives its own subset and
    /// its own PDF font dict, the "instance resolution" path called
    /// out in the Issue 155 spec.
    arc_ptr: *const FontFace,
    /// Issue 155 — canonical byte form of the variation tuple
    /// (`tag_bytes ‖ value.to_bits_be()`, BTreeMap-sorted, total
    /// length `6 * n_axes`). Empty for non-variable / no-variation
    /// requests; equal-byte tuples collide into one intern entry
    /// (so two segments that request identical axes share the
    /// subset + font dict).
    axes_key: Vec<u8>,
    /// Clone of the `Arc<FontFace>` that produced this entry. Kept so the
    /// pipeline (Issue 22) can recover the ordered list of used faces via
    /// [`FontCacheProvider::fonts_used`] — the PDF emit + content-stream
    /// passes both need the same slice + handle order.
    arc: Arc<FontFace>,
    /// Issue 155 — resolved variation axes as the cascade saw them
    /// (post-consolidation). Aligned with [`Self::axes_key`] but
    /// kept as a typed map so the PDF emit pass can forward it
    /// verbatim into [`crate::pdf::subset::subset_with_axes`].
    axes: std::collections::BTreeMap<[u8; 4], f32>,
}

impl<'a> FontCacheProvider<'a> {
    /// Wrap a [`FontCache`] for use through the [`FontProvider`] trait.
    #[must_use]
    pub fn new(cache: &'a FontCache) -> Self {
        Self {
            cache,
            interned: RefCell::new(Vec::new()),
            faces: FaceSlots::new(),
        }
    }

    /// Intern `face` (with no requested OT variations) and return its
    /// [`FontHandle`]. Convenience for the legacy fast path —
    /// equivalent to [`Self::intern_with_axes`] passing an empty map.
    fn intern(&self, face: Arc<FontFace>) -> FontHandle {
        self.intern_with_axes(face, &std::collections::BTreeMap::new())
    }

    /// Issue 155 — intern `face` against the requested OT variation
    /// tuple and return its [`FontHandle`].
    ///
    /// Two intern requests collide into one [`FontHandle`] iff they
    /// share both the underlying [`FontFace`] pointer **and** the
    /// canonical axis-tuple bytes. An empty `axes` map preserves the
    /// pre-Issue-155 pointer-identity behaviour exactly — the
    /// wasm-parity SHA-256 baseline keys off this.
    fn intern_with_axes(
        &self,
        face: Arc<FontFace>,
        axes: &std::collections::BTreeMap<[u8; 4], f32>,
    ) -> FontHandle {
        let arc_ptr: *const FontFace = Arc::as_ptr(&face);
        let axes_key = canonical_axes_bytes(axes);
        let mut table = self.interned.borrow_mut();
        for (idx, existing) in table.iter().enumerate() {
            if existing.arc_ptr == arc_ptr && existing.axes_key == axes_key {
                return FontHandle(idx as u32);
            }
        }
        // `faces` backs [`FontProvider::face`]; the intern table keeps its
        // own clone so [`Self::fonts_used`] can hand the pipeline the
        // ordered face list.
        let idx = table.len() as u32;
        self.faces.set(table.len(), Arc::clone(&face));
        table.push(InternedFace {
            arc_ptr,
            axes_key,
            arc: face,
            axes: axes.clone(),
        });
        FontHandle(idx)
    }

    /// Issue 155 — ordered list of per-handle variation axes, aligned
    /// with [`Self::fonts_used`]'s index space. Empty map at index `i`
    /// means "no variations requested for that handle" — the PDF
    /// emit path then routes through the legacy
    /// [`crate::pdf::subset::subset`] entry point byte-for-byte.
    #[must_use]
    pub fn axes_used(&self) -> Vec<std::collections::BTreeMap<[u8; 4], f32>> {
        self.interned
            .borrow()
            .iter()
            .map(|e| e.axes.clone())
            .collect()
    }

    /// Return the ordered list of faces handed out via [`FontProvider::lookup`].
    ///
    /// Index `i` corresponds to [`FontHandle`]`(i as u32)` — the same
    /// convention every `FontProvider` consumer relies on. The Issue 22
    /// pipeline forwards this slice to both [`crate::pdf::emit()`] and
    /// [`crate::pdf::build_content_stream`] so the two passes agree on
    /// which `/F<index>` resource a glyph belongs to.
    ///
    /// Returns an empty `Vec` when no lookup has happened yet.
    #[must_use]
    pub fn fonts_used(&self) -> Vec<Arc<FontFace>> {
        self.interned
            .borrow()
            .iter()
            .map(|e| e.arc.clone())
            .collect()
    }

    /// Issue 59 — return the **ordered fallback chain of font handles**
    /// for a `(family chain, weight, style)` lookup.
    ///
    /// The returned vec is non-empty: at least one handle (the bundled
    /// default fallback) is always interned. Handle ordering is
    /// "(author chain in order) ⊕ (cache's `fallback_chain` in order)"
    /// with duplicates de-duped by face pointer identity — the inline
    /// shaping pass walks the list and re-shapes any cluster whose
    /// glyph_id is 0 (`.notdef`) against the next entry.
    ///
    /// **WASM-parity invariant.** When every cluster's glyphs come
    /// from the *first* handle (i.e. the chain's primary face covers
    /// every codepoint — the case for ASCII / Latin text against the
    /// bundled Noto Sans), only that one handle is *used* downstream
    /// and only it appears in [`Self::fonts_used`]. Interning happens
    /// at face-lookup time (so we can hand back stable `FontHandle`s),
    /// but `fonts_used` is consulted **after** layout and is keyed off
    /// the glyphs actually emitted by [`crate::pdf::content::collect_used_glyphs`];
    /// see `crate::pipeline::render`'s `combined_used` walk. Faces
    /// that the shape loop never assigned to a glyph therefore do not
    /// produce a PDF font dict, and the baseline byte stream is
    /// preserved.
    #[must_use]
    pub fn lookup_chain_for(
        &self,
        family: &[AtomString],
        weight: u16,
        style: FontStyle,
    ) -> Vec<FontHandle> {
        self.lookup_chain_for_with_axes(family, weight, style, &std::collections::BTreeMap::new())
    }

    /// Issue 155 — like [`Self::lookup_chain_for`] but also threads
    /// the resolved OpenType variation tuple into the intern key.
    ///
    /// Two intern requests against the same face but distinct axes
    /// resolve to **distinct** [`FontHandle`]s. The PDF emit pass
    /// then writes one font dict per (face, axis tuple) pair, with
    /// a deterministic discriminator on the BaseFont name. The
    /// shape pass calls `rb_face.set_variations(...)` against the
    /// per-handle tuple before each shape so the buffer of glyphs +
    /// advances reflects the interpolated outlines.
    ///
    /// **WASM-parity invariant.** When `axes` is empty (the v1.0
    /// fast path — any fixture that doesn't touch `font-weight: <N>`,
    /// `font-stretch: <%>`, `font-style: oblique <angle>`, or
    /// `font-variation-settings`), `intern_with_axes` collides into
    /// the pre-Issue-155 pointer-identity slot and the resulting
    /// PDF byte stream is bit-identical to the legacy output. The
    /// 67-fixture wasm-parity SHA-256 baseline therefore does not
    /// shift.
    #[must_use]
    pub fn lookup_chain_for_with_axes(
        &self,
        family: &[AtomString],
        weight: u16,
        style: FontStyle,
        axes: &std::collections::BTreeMap<[u8; 4], f32>,
    ) -> Vec<FontHandle> {
        let mut out: Vec<FontHandle> = Vec::new();
        let mut seen: Vec<*const FontFace> = Vec::new();
        let push = |face: Arc<FontFace>,
                    out: &mut Vec<FontHandle>,
                    seen: &mut Vec<*const FontFace>,
                    this: &Self| {
            let ptr = Arc::as_ptr(&face);
            if seen.contains(&ptr) {
                return;
            }
            seen.push(ptr);
            let h = this.intern_with_axes(face, axes);
            out.push(h);
        };
        // 1. Author chain — walk in document order, retain first match
        //    per family name (lookup() handles weight/style nearest).
        for f in family {
            if let Some(face) = self.cache.lookup(f, weight, style) {
                push(face, &mut out, &mut seen, self);
            }
        }
        // 2. Engine fallback chain — registered in
        //    `FontCache::with_default`. Tried after the author chain so
        //    a CSS chain that resolves to a Latin face still benefits
        //    from the bundled Hebrew / Arabic faces for RTL codepoints.
        for f in &self.cache.fallback_chain {
            if let Some(face) = self.cache.lookup(f, weight, style) {
                push(face, &mut out, &mut seen, self);
            }
        }
        // 3. Last-ditch safety net: if the cache's fallback chain is
        //    empty (e.g. a hand-rolled empty cache) the default face
        //    is still always interned. This preserves the pre-Issue-59
        //    invariant that the provider never returns an empty
        //    list / `None` for any callable lookup.
        if out.is_empty() {
            let default_family = AtomString::from(DEFAULT_FAMILY);
            if let Some(face) = self.cache.lookup(&default_family, 400, FontStyle::Normal) {
                push(face, &mut out, &mut seen, self);
            }
        }
        out
    }
}

impl<'a> FontProvider for FontCacheProvider<'a> {
    fn lookup(&self, family: &[AtomString], weight: u16, style: FontStyle) -> Option<FontHandle> {
        // Walk the requested family chain.
        for f in family {
            if let Some(face) = self.cache.lookup(f, weight, style) {
                return Some(self.intern(face));
            }
        }
        // Issue 59 — walk the cache's bundled fallback chain. The
        // legacy single-default behaviour is a `fallback_chain` of
        // `[DEFAULT_FAMILY]`, which `FontCache::with_default`
        // populates by default.
        for f in &self.cache.fallback_chain {
            if let Some(face) = self.cache.lookup(f, weight, style) {
                return Some(self.intern(face));
            }
        }
        // Last-ditch — preserves the pre-Issue-59 contract that the
        // provider never returns `None` for any callable lookup when
        // the cache holds at least the default face.
        let default_family = AtomString::from(DEFAULT_FAMILY);
        let face = self.cache.lookup(&default_family, 400, FontStyle::Normal)?;
        Some(self.intern(face))
    }

    fn face(&self, handle: FontHandle) -> &FontFace {
        let face = self
            .faces
            .get(handle.0 as usize)
            .expect("FontHandle issued by this provider must be valid");
        // Shaping and every metric go through here, and a face that is only
        // interned as part of a chain does not, so this is where a missing
        // font turns out to be needed.
        if let Some(item) = face.missing() {
            data::record_missing(item);
        }
        face
    }

    fn passes_over(&self, handle: FontHandle, text: &str) -> bool {
        let face = self.faces.get(handle.0 as usize);
        face.and_then(FontFace::missing)
            .is_some_and(|item| passes_over_missing(item, text, data::any_missing()))
    }

    fn lookup_chain(
        &self,
        family: &[AtomString],
        weight: u16,
        style: FontStyle,
    ) -> Vec<FontHandle> {
        // Delegate to the inherent multi-face implementation
        // ([`FontCacheProvider::lookup_chain_for`]). Trait dispatch
        // through `dyn FontProvider` therefore reaches the same body
        // as a direct method call.
        self.lookup_chain_for(family, weight, style)
    }

    fn lookup_chain_with_axes(
        &self,
        family: &[AtomString],
        weight: u16,
        style: FontStyle,
        axes: &std::collections::BTreeMap<[u8; 4], f32>,
    ) -> Vec<FontHandle> {
        // Issue 155 — delegate to the inherent variation-aware
        // implementation so the (face, axis tuple) intern key
        // collapses correctly across both trait dispatch and direct
        // calls. An empty `axes` map degenerates to the legacy
        // pointer-identity behaviour byte-for-byte.
        self.lookup_chain_for_with_axes(family, weight, style, axes)
    }
}

#[cfg(test)]
#[path = "missing_font_tests.rs"]
mod missing_font_tests;

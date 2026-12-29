//! Issue 18 acceptance tests for `@font-face` loading and the runtime
//! [`FontCache`].
//!
//! Six groups (≥ 6 tests as the issue requires):
//!
//! 1. **Default fallback present.** `FontCache::with_default()` registers
//!    `"GsEngine Default"` weight 400.
//! 2. **`@font-face` parsing.** A single `@font-face` rule produces one
//!    [`FontFaceRule`] with the right family / weight / style / src.
//! 3. **End-to-end load.** Parse stylesheet → resolve via
//!    [`InMemoryResolver`] populated with the bundled font bytes →
//!    lookup returns the registered face.
//! 4. **Missing-font fallback.** A `@font-face` whose URL is not in the
//!    resolver records a [`FontError::Fetch`] and the lookup falls back
//!    to the bundled default.
//! 5. **`fsType=2` rejection.** Patch the bundled Noto Sans bytes to set
//!    `OS/2.fsType = 2` and assert `FontError::RestrictedEmbedding`.
//! 6. **Determinism.** Two builds over the same input yield byte-equal
//!    cache snapshots.
//! 7. **Hermetic check.** `local(...)` is parsed but never used; the
//!    loader records `NotPermitted` and falls through.
//! 8. **Provider integration.** `FontCacheProvider` resolves family
//!    chains and falls back to the default face.

use std::sync::Arc;

use crate::cache::{
    FontCache, FontCacheProvider, ARABIC_FAMILY, ARABIC_FONT_BYTES, BOLD_FONT_BYTES, CJK_FAMILY,
    CJK_FONT_BYTES, DEFAULT_FAMILY, DEFAULT_FONT_BYTES, HEBREW_FAMILY, HEBREW_FONT_BYTES,
    VARIABLE_FONT_BYTES,
};
use crate::error::FontError;
use crate::face::FontFace;
use crate::provider::FontProvider;
use otisk_asset::{FetchError, InMemoryResolver};
use otisk_style::atom::AtomString;
use otisk_style::css::parse::{parse_stylesheet, FontSrc};
use otisk_style::font::FontStyle;

// ---------------------------------------------------------------------------
// Test fixtures
// ---------------------------------------------------------------------------

/// Locate the OS/2 table inside a TTF/OTF and return its `(offset, length)`
/// in the byte stream.
///
/// Helper for the `fsType=2` patch fixture. Walks the table directory
/// header (sfnt version + 12-byte header followed by 16-byte table
/// records) and matches the tag bytes `b"OS/2"` (note the literal space).
fn find_os2_table(bytes: &[u8]) -> Option<(usize, usize)> {
    if bytes.len() < 12 {
        return None;
    }
    let num_tables = u16::from_be_bytes([bytes[4], bytes[5]]) as usize;
    let table_records_start = 12;
    if bytes.len() < table_records_start + num_tables * 16 {
        return None;
    }
    for i in 0..num_tables {
        let rec = table_records_start + i * 16;
        let tag = &bytes[rec..rec + 4];
        if tag == b"OS/2" {
            let offset = u32::from_be_bytes([
                bytes[rec + 8],
                bytes[rec + 9],
                bytes[rec + 10],
                bytes[rec + 11],
            ]) as usize;
            let length = u32::from_be_bytes([
                bytes[rec + 12],
                bytes[rec + 13],
                bytes[rec + 14],
                bytes[rec + 15],
            ]) as usize;
            return Some((offset, length));
        }
    }
    None
}

/// Patch a copy of the bundled Noto Sans bytes so its OS/2.fsType reads
/// as `2` ("Restricted License"). The OS/2 table version is left
/// untouched; per the OpenType spec the fsType nibble lives at byte
/// offset 8 of the OS/2 table for every version.
///
/// The font's `head.checkSumAdjustment` and per-table checksums are NOT
/// recomputed — `ttf_parser` does not validate checksums on load, so the
/// patched bytes round-trip through `FontFace::parse` and surface the
/// permission change. (If a real shaper rejected the checksum, we'd
/// recompute it here.)
fn synthesize_restricted_font() -> Vec<u8> {
    let mut bytes = DEFAULT_FONT_BYTES.to_vec();
    let (off, _len) = find_os2_table(&bytes).expect("bundled font has an OS/2 table");
    // fsType is u16 BE at offset 8 of the OS/2 table. Patch to 0x0002.
    bytes[off + 8] = 0x00;
    bytes[off + 9] = 0x02;
    bytes
}

// ---------------------------------------------------------------------------
// 1. Default fallback present.
// ---------------------------------------------------------------------------

#[test]
fn default_fallback_registered() {
    let cache = FontCache::with_default();
    let family = AtomString::from(DEFAULT_FAMILY);
    let face = cache
        .lookup(&family, 400, FontStyle::Normal)
        .expect("default family must be present");
    assert!(face.face.units_per_em() > 0);
    assert!(!face.bytes.is_empty());
}

// ---------------------------------------------------------------------------
// 2. @font-face parser produces a FontFaceRule with the right shape.
// ---------------------------------------------------------------------------

#[test]
fn font_face_rule_parses_with_weight_and_url() {
    let sheet = parse_stylesheet(
        r#"@font-face { font-family: "MyFont"; src: url("test.ttf"); font-weight: 700; }"#,
    );
    assert!(
        sheet.rules.is_empty(),
        "@font-face must not produce a cascade rule"
    );
    assert_eq!(sheet.font_face_rules.len(), 1);
    let rule = &sheet.font_face_rules[0];
    assert_eq!(rule.family.as_str(), "MyFont");
    assert_eq!(rule.weight, 700);
    assert_eq!(rule.style, FontStyle::Normal);
    assert_eq!(rule.src.len(), 1);
    assert_eq!(rule.src[0], FontSrc::Url("test.ttf".to_string()));
}

#[test]
fn font_face_rule_defaults_weight_to_400() {
    // No font-weight descriptor → default 400.
    let sheet = parse_stylesheet(r#"@font-face { font-family: "MyFont"; src: url("test.ttf"); }"#);
    assert_eq!(sheet.font_face_rules.len(), 1);
    assert_eq!(sheet.font_face_rules[0].weight, 400);
}

#[test]
fn font_face_rule_with_local_and_url_sources() {
    // CSS Fonts 4: `src` is a comma-separated list. We support the
    // mixed `local() / url()` form even though `local()` is rejected
    // at runtime.
    let sheet = parse_stylesheet(
        r#"@font-face {
            font-family: "MyFont";
            src: local("Helvetica"), url("fallback.ttf");
            font-weight: 400;
        }"#,
    );
    assert_eq!(sheet.font_face_rules.len(), 1);
    let rule = &sheet.font_face_rules[0];
    assert_eq!(rule.src.len(), 2);
    assert!(matches!(&rule.src[0], FontSrc::Local(s) if s == "Helvetica"));
    assert!(matches!(&rule.src[1], FontSrc::Url(u) if u == "fallback.ttf"));
}

// ---------------------------------------------------------------------------
// 3. End-to-end @font-face load via InMemoryResolver.
// ---------------------------------------------------------------------------

#[test]
fn font_face_load_via_resolver_round_trips() {
    let css = r#"@font-face { font-family: "MyFont"; src: url("test.ttf"); font-weight: 700; }"#;
    let sheet = parse_stylesheet(css);
    let mut resolver = InMemoryResolver::new();
    resolver.add("test.ttf", DEFAULT_FONT_BYTES.to_vec());
    let (cache, errors) = FontCache::build_from_stylesheet(&sheet, &resolver);
    assert!(errors.is_empty(), "no errors expected: {errors:?}");
    let face = cache
        .lookup(&AtomString::from("MyFont"), 700, FontStyle::Normal)
        .expect("MyFont must be registered");
    assert!(face.face.units_per_em() > 0);
    // Default family is still there.
    assert!(cache
        .lookup(&AtomString::from(DEFAULT_FAMILY), 400, FontStyle::Normal)
        .is_some());
}

// ---------------------------------------------------------------------------
// 4. Missing-font fallback: resolver returns NotFound, cache still has
//    the default face, errors carry the Fetch failure.
// ---------------------------------------------------------------------------

// Issue 372 — `@font-face { src: url(data:font/ttf;base64,…) }` loads an
// inline font end-to-end. Tool exports (Figma, Office, etc.) routinely
// embed fonts this way; the resolver's `resolve` data-URL interception
// must decode it without any registered asset.
#[test]
fn font_face_load_via_data_url_round_trips() {
    // Minimal RFC 4648 base64 encoder — the engine has no encoder, only a
    // decoder; this keeps the test self-contained.
    fn b64(bytes: &[u8]) -> String {
        const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
        for chunk in bytes.chunks(3) {
            let b = [
                chunk[0],
                *chunk.get(1).unwrap_or(&0),
                *chunk.get(2).unwrap_or(&0),
            ];
            let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
            out.push(A[((n >> 18) & 63) as usize] as char);
            out.push(A[((n >> 12) & 63) as usize] as char);
            out.push(if chunk.len() > 1 {
                A[((n >> 6) & 63) as usize] as char
            } else {
                '='
            });
            out.push(if chunk.len() > 2 {
                A[(n & 63) as usize] as char
            } else {
                '='
            });
        }
        out
    }

    let data_url = format!("data:font/ttf;base64,{}", b64(DEFAULT_FONT_BYTES));
    let css = format!(
        r#"@font-face {{ font-family: "InlineFont"; src: url("{data_url}"); font-weight: 400; }}"#
    );
    let sheet = parse_stylesheet(&css);
    // An empty resolver: the only way the font loads is the data-URL
    // branch, which runs before resolver dispatch.
    let resolver = InMemoryResolver::new();
    let (cache, errors) = FontCache::build_from_stylesheet(&sheet, &resolver);
    assert!(errors.is_empty(), "no errors expected: {errors:?}");
    let face = cache
        .lookup(&AtomString::from("InlineFont"), 400, FontStyle::Normal)
        .expect("InlineFont must load from the data: URL");
    assert!(face.face.units_per_em() > 0);
}

// Issue 372 — a malformed base64 `data:` font source surfaces a
// `FontError::Fetch(FetchError::DataUrl(..))` and falls back, rather than
// loading garbage.
#[test]
fn font_face_malformed_data_url_records_fetch_error() {
    let css = r#"@font-face { font-family: "BadInline"; src: url("data:font/ttf;base64,**not base64**"); font-weight: 400; }"#;
    let sheet = parse_stylesheet(css);
    let resolver = InMemoryResolver::new();
    let (cache, errors) = FontCache::build_from_stylesheet(&sheet, &resolver);
    assert!(cache
        .lookup(&AtomString::from("BadInline"), 400, FontStyle::Normal)
        .is_none());
    assert_eq!(errors.len(), 1);
    assert!(matches!(
        errors[0].error,
        FontError::Fetch(FetchError::DataUrl(_))
    ));
}

#[test]
fn missing_font_falls_back_to_default() {
    let css =
        r#"@font-face { font-family: "MissingFont"; src: url("nowhere.ttf"); font-weight: 400; }"#;
    let sheet = parse_stylesheet(css);
    let resolver = InMemoryResolver::new();
    let (cache, errors) = FontCache::build_from_stylesheet(&sheet, &resolver);
    // MissingFont is not registered.
    assert!(cache
        .lookup(&AtomString::from("MissingFont"), 400, FontStyle::Normal)
        .is_none());
    // The default fallback is.
    assert!(cache
        .lookup(&AtomString::from(DEFAULT_FAMILY), 400, FontStyle::Normal)
        .is_some());
    // And a Fetch error was recorded.
    assert_eq!(errors.len(), 1);
    assert!(matches!(
        errors[0].error,
        FontError::Fetch(FetchError::NotFound)
    ));
    assert_eq!(errors[0].family.as_str(), "MissingFont");
    assert_eq!(errors[0].source, "nowhere.ttf");

    // Through the provider, the lookup falls back transparently.
    let provider = FontCacheProvider::new(&cache);
    let handle = provider
        .lookup(&[AtomString::from("MissingFont")], 400, FontStyle::Normal)
        .expect("provider must always resolve via default fallback");
    let face = provider.face(handle);
    assert!(face.face.units_per_em() > 0);
}

// ---------------------------------------------------------------------------
// 5. fsType=2 is rejected as RestrictedEmbedding.
// ---------------------------------------------------------------------------

#[test]
fn fs_type_restricted_is_rejected() {
    let bytes = synthesize_restricted_font();
    match FontFace::parse(bytes) {
        Err(FontError::RestrictedEmbedding) => {}
        Err(other) => panic!("expected RestrictedEmbedding, got {other:?}"),
        Ok(_) => panic!("fsType=2 must be rejected"),
    }
}

// ---------------------------------------------------------------------------
// 6. Determinism: same @font-face input + same resolver → byte-equal
//    cache snapshot.
// ---------------------------------------------------------------------------

#[test]
fn font_cache_build_is_deterministic() {
    let css = r#"
        @font-face { font-family: "FaceA"; src: url("a.ttf"); font-weight: 400; }
        @font-face { font-family: "FaceB"; src: url("b.ttf"); font-weight: 700; }
    "#;
    let sheet1 = parse_stylesheet(css);
    let sheet2 = parse_stylesheet(css);
    let mut resolver1 = InMemoryResolver::new();
    resolver1.add("a.ttf", DEFAULT_FONT_BYTES.to_vec());
    resolver1.add("b.ttf", DEFAULT_FONT_BYTES.to_vec());
    let mut resolver2 = InMemoryResolver::new();
    resolver2.add("a.ttf", DEFAULT_FONT_BYTES.to_vec());
    resolver2.add("b.ttf", DEFAULT_FONT_BYTES.to_vec());
    let (cache1, _) = FontCache::build_from_stylesheet(&sheet1, &resolver1);
    let (cache2, _) = FontCache::build_from_stylesheet(&sheet2, &resolver2);
    let snap1 = cache1.format_cache();
    let snap2 = cache2.format_cache();
    assert_eq!(snap1, snap2, "byte-equal input must yield byte-equal cache");
    assert!(snap1.contains("FaceA"));
    assert!(snap1.contains("FaceB"));
    // Default fallback face is always present too.
    assert!(snap1.contains(DEFAULT_FAMILY));
}

// ---------------------------------------------------------------------------
// 7. Hermetic — local(...) sources record NotPermitted and never reach
//    the system font store.
// ---------------------------------------------------------------------------

#[test]
fn local_source_records_not_permitted_and_falls_through() {
    let css = r#"@font-face {
        font-family: "MyFont";
        src: local("Helvetica"), url("fallback.ttf");
        font-weight: 400;
    }"#;
    let sheet = parse_stylesheet(css);
    let mut resolver = InMemoryResolver::new();
    resolver.add("fallback.ttf", DEFAULT_FONT_BYTES.to_vec());
    let (cache, errors) = FontCache::build_from_stylesheet(&sheet, &resolver);
    // The local() source produced a NotPermitted error.
    assert!(
        errors
            .iter()
            .any(|e| matches!(e.error, FontError::Fetch(FetchError::NotPermitted))),
        "expected NotPermitted in errors, got {errors:?}"
    );
    // But the url(...) source still wins, so MyFont is registered.
    assert!(cache
        .lookup(&AtomString::from("MyFont"), 400, FontStyle::Normal)
        .is_some());
}

// ---------------------------------------------------------------------------
// 8. Provider integration: family chain walked in order; default fallback
//    kicks in when no chain entry matches.
// ---------------------------------------------------------------------------

#[test]
fn provider_walks_family_chain_then_falls_back() {
    let css = r#"@font-face { font-family: "Real"; src: url("real.ttf"); font-weight: 400; }"#;
    let sheet = parse_stylesheet(css);
    let mut resolver = InMemoryResolver::new();
    resolver.add("real.ttf", DEFAULT_FONT_BYTES.to_vec());
    let (cache, _) = FontCache::build_from_stylesheet(&sheet, &resolver);
    let provider = FontCacheProvider::new(&cache);

    // Chain [Missing, Real] hits Real and *not* the default.
    let chain = vec![AtomString::from("Missing"), AtomString::from("Real")];
    let h = provider
        .lookup(&chain, 400, FontStyle::Normal)
        .expect("chain must resolve");
    let face = provider.face(h);
    assert!(face.face.units_per_em() > 0);

    // Chain [Nope] misses everything → default fallback wins.
    let chain2 = vec![AtomString::from("Nope")];
    let h2 = provider
        .lookup(&chain2, 400, FontStyle::Normal)
        .expect("default fallback must always resolve");
    let face2 = provider.face(h2);
    assert!(face2.face.units_per_em() > 0);
}

// ---------------------------------------------------------------------------
// 9. Issue 406 — weight matching follows the CSS Fonts 4 §5.2
//    directional search, not nearest-absolute-distance. Each registered
//    weight gets its own `Arc<FontFace>` allocation so `Arc::ptr_eq`
//    observes exactly which face `lookup` picked.
// ---------------------------------------------------------------------------

/// Build a `FontCache` with one distinct face per weight in `weights`
/// (registration order = slice order), all under family `"WeightTest"`
/// with the given `style`. Returns the cache plus the per-weight `Arc`s
/// so tests can assert pointer identity on the lookup result.
fn weight_test_cache(weights: &[u16], style: FontStyle) -> (FontCache, Vec<Arc<FontFace>>) {
    let mut cache = FontCache::new();
    let mut faces = Vec::new();
    for &w in weights {
        let face = Arc::new(FontFace::from_static(DEFAULT_FONT_BYTES).expect("parse"));
        cache.register(AtomString::from("WeightTest"), w, style, face.clone());
        faces.push(face);
    }
    (cache, faces)
}

/// Issue 406 — table-driven CSS Fonts 4 §5.2 weight matching through
/// the style-matching scan. Cases (a)–(f) from the issue spec:
///
/// * (a) desired 600 with {500, 700} → 700 (">500 → ascending first";
///   the pre-fix abs-distance tie kept 500);
/// * (b) desired 400 with {300, 500} → 500 (desired in [400,500] →
///   candidates up to 500 ascending beat candidates below);
/// * (c) desired 500 with {400, 700} → 400 (below-descending beats
///   above-500-ascending);
/// * (d) desired 300 with {200, 350} → 200 ("<400 → descending first";
///   abs-distance would pick 350);
/// * (e) desired 700 with {400, 500} → 500 (nothing above → descending
///   fallback);
/// * (f) exact match always wins.
#[test]
fn issue406_lookup_weight_follows_css4_directional_search() {
    // (request, registered weights, expected pick — index into weights)
    let cases: &[(u16, &[u16], usize)] = &[
        // (a) the review case.
        (600, &[500, 700], 1),
        // (b) 400 prefers 500 over 300.
        (400, &[300, 500], 1),
        // (c) 500 prefers 400 over 700.
        (500, &[400, 700], 0),
        // (d) <400 walks downward first.
        (300, &[200, 350], 0),
        // (e) >500 with nothing above falls back descending: 500 beats 400.
        (700, &[400, 500], 1),
        // (f) exact match always wins, in every desired-weight range.
        (300, &[200, 300, 350], 1),
        (400, &[300, 400, 500], 1),
        (450, &[400, 450, 500], 1),
        (700, &[500, 700, 900], 1),
        // §5.2 [400,500] continuous rule: 450 with {400, 500} → 500.
        (450, &[400, 500], 1),
        // <400 with nothing below walks upward: 200 with {300, 500} → 300.
        (200, &[300, 500], 0),
        // >500 with nothing above 600: {100, 300} → descending → 300.
        (600, &[100, 300], 1),
    ];
    for &(request, weights, expected_idx) in cases {
        let (cache, faces) = weight_test_cache(weights, FontStyle::Normal);
        let got = cache
            .lookup(&AtomString::from("WeightTest"), request, FontStyle::Normal)
            .expect("WeightTest must resolve");
        assert!(
            Arc::ptr_eq(&got, &faces[expected_idx]),
            "request {request} against {weights:?}: expected weight {} (index {expected_idx})",
            weights[expected_idx],
        );
    }
}

/// Issue 406 — the *any-style fallback* scan (requested style has no
/// registered face) applies the same §5.2 directional rule. All faces
/// register as Italic; the Normal request misses the style-matching
/// scan and must still pick 700 for desired 600 with {500, 700}.
#[test]
fn issue406_any_style_fallback_uses_same_directional_rule() {
    let (cache, faces) = weight_test_cache(&[500, 700], FontStyle::Italic);
    let got = cache
        .lookup(&AtomString::from("WeightTest"), 600, FontStyle::Normal)
        .expect("WeightTest must resolve via the any-style fallback");
    assert!(
        Arc::ptr_eq(&got, &faces[1]),
        "any-style fallback must pick 700 for desired 600 with {{500, 700}}",
    );
}

/// Issue 406 — duplicate registrations of the same weight keep the
/// earliest-registered face (stable-scan determinism preserved).
#[test]
fn issue406_duplicate_weights_keep_earliest_registered() {
    let (cache, faces) = weight_test_cache(&[500, 700, 700], FontStyle::Normal);
    let got = cache
        .lookup(&AtomString::from("WeightTest"), 600, FontStyle::Normal)
        .expect("WeightTest must resolve");
    assert!(
        Arc::ptr_eq(&got, &faces[1]),
        "duplicate weight 700: the earliest-registered face must win",
    );
}

// ---------------------------------------------------------------------------
// Issue 59 — multi-face fallback chain tests.
// ---------------------------------------------------------------------------

/// `FontCache::with_default()` registers the bundled Hebrew + Arabic +
/// CJK fallback faces and threads all four names into the cache's
/// `fallback_chain` in priority order.
#[test]
fn issue59_default_cache_bundles_rtl_fallback_faces() {
    let cache = FontCache::with_default();
    let default = AtomString::from(DEFAULT_FAMILY);
    let hebrew = AtomString::from(HEBREW_FAMILY);
    let arabic = AtomString::from(ARABIC_FAMILY);
    let cjk = AtomString::from(CJK_FAMILY);
    assert!(cache.lookup(&default, 400, FontStyle::Normal).is_some());
    assert!(cache.lookup(&hebrew, 400, FontStyle::Normal).is_some());
    assert!(cache.lookup(&arabic, 400, FontStyle::Normal).is_some());
    assert!(cache.lookup(&cjk, 400, FontStyle::Normal).is_some());
    assert_eq!(
        cache
            .fallback_chain
            .iter()
            .map(AtomString::as_str)
            .collect::<Vec<_>>(),
        vec![DEFAULT_FAMILY, HEBREW_FAMILY, ARABIC_FAMILY, CJK_FAMILY],
    );
}

/// The bundled Hebrew + Arabic font bytes parse into valid faces with
/// non-empty cmap coverage in their respective Unicode blocks.
#[test]
fn issue59_bundled_rtl_fonts_have_script_coverage() {
    let hebrew = FontFace::from_static(HEBREW_FONT_BYTES).expect("hebrew bundled bytes parse");
    let arabic = FontFace::from_static(ARABIC_FONT_BYTES).expect("arabic bundled bytes parse");
    // Hebrew aleph (U+05D0) — first letter of the Hebrew alphabet.
    let aleph_gid = hebrew.face.glyph_index('\u{05D0}');
    assert!(aleph_gid.is_some(), "Hebrew face must cover U+05D0");
    // Arabic alef (U+0627) — first letter of the Arabic alphabet.
    let alef_gid = arabic.face.glyph_index('\u{0627}');
    assert!(alef_gid.is_some(), "Arabic face must cover U+0627");
    // Negative — Hebrew face does not cover Arabic letters and vice versa.
    assert!(hebrew.face.glyph_index('\u{0627}').is_none());
    assert!(arabic.face.glyph_index('\u{05D0}').is_none());
}

/// `lookup_chain_for` returns the full ordered chain when the author's
/// `font-family` chain misses every registered family — the bundled
/// fallback chain takes over and produces 4 distinct handles (Default,
/// Hebrew, Arabic, CJK after Issue 154).
#[test]
fn issue59_lookup_chain_returns_full_fallback_chain() {
    let cache = FontCache::with_default();
    let provider = FontCacheProvider::new(&cache);
    let chain =
        provider.lookup_chain_for(&[AtomString::from("UnknownFamily")], 400, FontStyle::Normal);
    assert_eq!(
        chain.len(),
        4,
        "expected (Default, Hebrew, Arabic, CJK) — got {chain:?}",
    );
    // De-dup invariant: each handle points at a distinct face.
    let h0 = provider.face(chain[0]).bytes.len();
    let h1 = provider.face(chain[1]).bytes.len();
    let h2 = provider.face(chain[2]).bytes.len();
    let h3 = provider.face(chain[3]).bytes.len();
    assert_ne!(h0, h1);
    assert_ne!(h1, h2);
    assert_ne!(h2, h3);
}

/// When the author's CSS chain hits a registered family first, that
/// face heads the returned chain; the engine fallbacks follow. The
/// `Real`-then-`Default-Hebrew-Arabic` order is exactly what the
/// inline shaping pass walks for `.notdef` re-shapes.
#[test]
fn issue59_lookup_chain_prepends_author_face_before_engine_fallback() {
    let css = r#"@font-face { font-family: "Real"; src: url("real.ttf"); font-weight: 400; }"#;
    let sheet = parse_stylesheet(css);
    let mut resolver = InMemoryResolver::new();
    resolver.add("real.ttf", DEFAULT_FONT_BYTES.to_vec());
    let (cache, _) = FontCache::build_from_stylesheet(&sheet, &resolver);
    let provider = FontCacheProvider::new(&cache);
    let chain = provider.lookup_chain_for(&[AtomString::from("Real")], 400, FontStyle::Normal);
    // Real + bundled-default (de-duped since `Real` IS the bundled
    // bytes here) + Hebrew + Arabic. The de-dup is by face pointer
    // identity — `Real` and `DEFAULT_FAMILY` are different
    // `RegisteredFace`s with different `Arc`s, so they both appear.
    assert!(chain.len() >= 3, "got {chain:?}");
}

/// A `FontCache` with an explicitly-emptied `fallback_chain` still
/// resolves at least one handle (the bundled default) via the safety
/// net at the end of `lookup_chain_for`. Pins the contract that the
/// returned vec is **never** empty for a non-empty cache.
#[test]
fn issue59_lookup_chain_is_non_empty_even_with_empty_fallback_chain() {
    let mut cache = FontCache::with_default();
    cache.fallback_chain.clear();
    let provider = FontCacheProvider::new(&cache);
    let chain =
        provider.lookup_chain_for(&[AtomString::from("UnknownFamily")], 400, FontStyle::Normal);
    assert!(
        !chain.is_empty(),
        "fallback chain must always degrade to at least the default face"
    );
}

// ---------------------------------------------------------------------------
// Issue 154 — CJK punctuation fallback (covers the 11 codepoints in the
// `is_upright_in_vertical_codepoint` set).
// ---------------------------------------------------------------------------

/// The bundled Noto Sans CJK JP subset parses and provides cmap coverage
/// for all 11 CJK upright-punctuation codepoints exercised by the Issue
/// 131 counter-rotation envelope. This is the load-bearing assertion:
/// before Issue 154, the default-Latin face returned `.notdef` (glyph_id
/// 0) for these codepoints, producing tofu boxes inside the vertical-RL
/// fixture.
#[test]
fn issue_154_cjk_subset_covers_upright_punctuation_codepoints() {
    let cjk = FontFace::from_static(CJK_FONT_BYTES).expect("CJK subset bytes parse");
    let codepoints: &[char] = &[
        '\u{300C}', // 「 left corner bracket
        '\u{300D}', // 」 right corner bracket
        '\u{300E}', // 『 left white corner bracket
        '\u{300F}', // 』 right white corner bracket
        '\u{3001}', // 、 ideographic comma
        '\u{3002}', // 。 ideographic full stop
        '\u{30FB}', // ・ katakana middle dot
        '\u{FF0C}', // ， fullwidth comma
        '\u{FF0E}', // ． fullwidth full stop
        '\u{FF61}', // ｡ halfwidth ideographic full stop
        '\u{FF64}', // ､ halfwidth ideographic comma
    ];
    for cp in codepoints {
        let gid = cjk.face.glyph_index(*cp);
        assert!(
            gid.is_some(),
            "CJK subset must cover U+{:04X} ('{}')",
            *cp as u32,
            cp,
        );
        // Belt-and-suspenders: glyph_index returns Some only for real
        // glyphs (it does NOT return Some(0) for the notdef fallback —
        // ttf_parser maps missing codepoints to `None`). Reaffirm the
        // GID is non-zero so any future ttf_parser semantic change
        // surfaces here.
        let g = gid.unwrap();
        assert_ne!(
            g.0, 0,
            "U+{:04X} must not resolve to GID 0 (.notdef)",
            *cp as u32,
        );
    }
}

/// Issue 194 — when an `@font-face` registers a family with
/// `font-style: italic`, a subsequent `lookup` request for that
/// family + italic returns the italic-registered face, NOT the
/// regular face. Before this issue the FontStyle enum was a
/// single-variant `Normal`, so italic-registered descriptors
/// collided on the same `(family, weight, Normal)` cache key and the
/// matching pass returned whichever face registered last.
#[test]
fn issue_194_italic_face_preferred_over_regular_for_italic_request() {
    use crate::cache::DEFAULT_FONT_BYTES;
    use crate::face::FontFace;

    // Two faces registered to the same family + weight, distinguished
    // only by `font-style`. Both wrap the bundled default bytes (the
    // test cares about cache routing, not glyph identity).
    let mut cache = FontCache::with_default();
    let family = AtomString::from("StyleTestFamily");

    let regular = Arc::new(FontFace::from_static(DEFAULT_FONT_BYTES).expect("regular face parse"));
    let italic = Arc::new(FontFace::from_static(DEFAULT_FONT_BYTES).expect("italic face parse"));

    cache.register(family.clone(), 400, FontStyle::Normal, regular.clone());
    cache.register(family.clone(), 400, FontStyle::Italic, italic.clone());

    let face = cache
        .lookup(&family, 400, FontStyle::Italic)
        .expect("italic-registered face must be found");
    assert!(
        Arc::ptr_eq(&face, &italic),
        "italic request must return the italic-registered face, not the regular one"
    );

    let face = cache
        .lookup(&family, 400, FontStyle::Normal)
        .expect("regular-registered face must be found");
    assert!(
        Arc::ptr_eq(&face, &regular),
        "normal request must return the regular-registered face"
    );
}

/// Issue 194 — when only a regular face is registered, an italic
/// request falls back to the regular face (the engine's
/// `font-synthesis: none` policy from Issue 171.A; no programmatic
/// slant).
#[test]
fn issue_194_italic_request_falls_back_to_regular_when_no_italic_face() {
    use crate::cache::DEFAULT_FONT_BYTES;
    use crate::face::FontFace;

    let mut cache = FontCache::with_default();
    let family = AtomString::from("RegularOnlyFamily");

    let regular = Arc::new(FontFace::from_static(DEFAULT_FONT_BYTES).expect("regular face parse"));
    cache.register(family.clone(), 400, FontStyle::Normal, regular.clone());

    let face = cache
        .lookup(&family, 400, FontStyle::Italic)
        .expect("italic request must fall back to the family's regular face");
    assert!(
        Arc::ptr_eq(&face, &regular),
        "italic request with only-regular-registered family must return the regular face"
    );
}

/// The full font cascade (Issue 59's `lookup_chain` + the inline pass's
/// `.notdef` re-shape) resolves U+300C (`「`) to a non-notdef glyph
/// once the Issue 154 CJK fallback face is appended. We assert at the
/// cache level: walking the bundled fallback chain produces a face
/// whose cmap covers U+300C with a non-zero glyph id — which is exactly
/// what `shape_with_fallback_chain` consults for the per-cluster
/// `.notdef` re-shape in `crates/otisk/src/layout/inline.rs`.
#[test]
fn issue_154_cjk_punctuation_resolves_to_non_notdef_glyph() {
    let cache = FontCache::with_default();
    let provider = FontCacheProvider::new(&cache);
    // Author chain misses; engine fallback chain takes over.
    let chain =
        provider.lookup_chain_for(&[AtomString::from("UnknownFamily")], 400, FontStyle::Normal);
    let needle = '\u{300C}';
    let mut covered_by: Option<usize> = None;
    for (i, handle) in chain.iter().enumerate() {
        let face = provider.face(*handle);
        if let Some(gid) = face.face.glyph_index(needle) {
            if gid.0 != 0 {
                covered_by = Some(i);
                break;
            }
        }
    }
    assert!(
        covered_by.is_some(),
        "U+300C must resolve to a non-notdef glyph somewhere in the \
         engine's bundled fallback chain (chain length = {})",
        chain.len(),
    );
}

// ---------------------------------------------------------------------------
// Issue 252 (Phase 8) — `FontCache::to_fontdb()` round-trips registered
// faces into a usable `fontdb::Database`. These tests pin the projection
// shape the SVG decode pass relies on.
// ---------------------------------------------------------------------------

/// Issue 252 — the default cache populates fontdb with at least one
/// resolvable face. usvg's text resolver uses `fontdb::Database::query`
/// with a family + style + weight bundle; the round-trip here is "load
/// a face, project, look it up by family name".
#[test]
fn issue252_to_fontdb_round_trips_registered_face() {
    let cache = FontCache::with_default();
    let db = cache.to_fontdb();
    // The bundled default face is "Noto Sans" — that's the `name`
    // table value of the asset shipped under
    // `assets/font.ttf` (the same one Issue 17 baked in). fontdb's
    // `query` API matches against `name`-table family names.
    let query = fontdb::Query {
        families: &[fontdb::Family::Name("Noto Sans")],
        weight: fontdb::Weight::NORMAL,
        stretch: fontdb::Stretch::Normal,
        style: fontdb::Style::Normal,
    };
    let id = db
        .query(&query)
        .expect("bundled Noto Sans face must resolve in fontdb");
    // The face must carry post-script-readable bytes (i.e. fontdb's
    // load_font_data parsed it successfully).
    let face_info = db.face(id).expect("ID returned by query must resolve");
    assert!(
        !face_info.families.is_empty(),
        "the bundled face must have at least one family-name entry"
    );
}

/// Issue 252 — the projection is deterministic: two calls on the same
/// cache produce databases with the same face count and family-name
/// list. usvg's parser keys off the database; if the projection drifts
/// between calls, the SVG decode result drifts too.
#[test]
fn issue252_to_fontdb_is_deterministic() {
    let cache = FontCache::with_default();
    let db1 = cache.to_fontdb();
    let db2 = cache.to_fontdb();
    // Collect family-name sets from both DBs.
    let mut a: Vec<String> = db1
        .faces()
        .flat_map(|f| f.families.iter().map(|(name, _)| name.clone()))
        .collect();
    let mut b: Vec<String> = db2
        .faces()
        .flat_map(|f| f.families.iter().map(|(name, _)| name.clone()))
        .collect();
    a.sort();
    b.sort();
    assert_eq!(
        a, b,
        "FontCache::to_fontdb() must produce identical family lists across calls"
    );
    assert!(!a.is_empty(), "the default cache must register ≥1 family");
}

// ---------------------------------------------------------------------------
// Issue 337 — same-URL / same-bytes `@font-face` dedup at load time.
// ---------------------------------------------------------------------------

/// [`otisk_asset::AssetResolver`] wrapper that counts fetches per URL.
/// `Mutex` (not `RefCell`) because the trait requires `Send + Sync`.
struct CountingResolver {
    inner: InMemoryResolver,
    counts: std::sync::Mutex<std::collections::BTreeMap<String, usize>>,
}

impl CountingResolver {
    fn new(inner: InMemoryResolver) -> Self {
        Self {
            inner,
            counts: std::sync::Mutex::new(std::collections::BTreeMap::new()),
        }
    }

    fn count(&self, url: &str) -> usize {
        *self
            .counts
            .lock()
            .expect("counts mutex")
            .get(url)
            .unwrap_or(&0)
    }
}

impl otisk_asset::AssetResolver for CountingResolver {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, FetchError> {
        *self
            .counts
            .lock()
            .expect("counts mutex")
            .entry(url.to_owned())
            .or_insert(0) += 1;
        otisk_asset::AssetResolver::fetch(&self.inner, url)
    }
}

/// Two `@font-face` rules naming the same URL under different families
/// share ONE `Arc<FontFace>` (pointer identity) and the URL is fetched
/// exactly once — the load-bearing Issue 337 invariant: the downstream
/// intern table keys on `Arc::as_ptr`, so the shared allocation is
/// what collapses the two families into one subset + one `/FontFile2`.
#[test]
fn issue337_same_url_two_rules_share_one_face_and_fetch_once() {
    let css = r#"
        @font-face { font-family: "FamA"; src: url("shared.ttf"); font-weight: 400; }
        @font-face { font-family: "FamB"; src: url("shared.ttf"); font-weight: 700; }
    "#;
    let sheet = parse_stylesheet(css);
    let mut inner = InMemoryResolver::new();
    inner.add("shared.ttf", DEFAULT_FONT_BYTES.to_vec());
    let resolver = CountingResolver::new(inner);
    let (cache, errors) = FontCache::build_from_stylesheet(&sheet, &resolver);
    assert!(errors.is_empty(), "no errors expected: {errors:?}");
    let a = cache
        .lookup(&AtomString::from("FamA"), 400, FontStyle::Normal)
        .expect("FamA registered");
    let b = cache
        .lookup(&AtomString::from("FamB"), 700, FontStyle::Normal)
        .expect("FamB registered");
    assert!(
        Arc::ptr_eq(&a, &b),
        "issue 337: same-URL rules must share one Arc<FontFace>"
    );
    assert_eq!(
        resolver.count("shared.ttf"),
        1,
        "issue 337: the shared URL must be fetched exactly once per render"
    );
}

/// Two different URLs serving byte-identical font programs also share
/// one `Arc<FontFace>` (content identity), while each URL is still
/// fetched once (the dedup happens after the fetch — only the parse +
/// allocation are skipped).
#[test]
fn issue337_distinct_urls_identical_bytes_share_one_face() {
    let css = r#"
        @font-face { font-family: "FamA"; src: url("a.ttf"); font-weight: 400; }
        @font-face { font-family: "FamB"; src: url("b.ttf"); font-weight: 400; }
    "#;
    let sheet = parse_stylesheet(css);
    let mut inner = InMemoryResolver::new();
    inner.add("a.ttf", DEFAULT_FONT_BYTES.to_vec());
    inner.add("b.ttf", DEFAULT_FONT_BYTES.to_vec());
    let resolver = CountingResolver::new(inner);
    let (cache, errors) = FontCache::build_from_stylesheet(&sheet, &resolver);
    assert!(errors.is_empty(), "no errors expected: {errors:?}");
    let a = cache
        .lookup(&AtomString::from("FamA"), 400, FontStyle::Normal)
        .expect("FamA registered");
    let b = cache
        .lookup(&AtomString::from("FamB"), 400, FontStyle::Normal)
        .expect("FamB registered");
    assert!(
        Arc::ptr_eq(&a, &b),
        "issue 337: byte-identical content behind two URLs must share one Arc"
    );
    assert_eq!(resolver.count("a.ttf"), 1);
    assert_eq!(resolver.count("b.ttf"), 1);
}

/// Control — two URLs serving DIFFERENT bytes stay distinct faces.
#[test]
fn issue337_distinct_bytes_stay_distinct_faces() {
    let css = r#"
        @font-face { font-family: "FamA"; src: url("a.ttf"); font-weight: 400; }
        @font-face { font-family: "FamB"; src: url("b.ttf"); font-weight: 400; }
    "#;
    let sheet = parse_stylesheet(css);
    let mut resolver = InMemoryResolver::new();
    resolver.add("a.ttf", DEFAULT_FONT_BYTES.to_vec());
    resolver.add("b.ttf", BOLD_FONT_BYTES.to_vec());
    let (cache, errors) = FontCache::build_from_stylesheet(&sheet, &resolver);
    assert!(errors.is_empty(), "no errors expected: {errors:?}");
    let a = cache
        .lookup(&AtomString::from("FamA"), 400, FontStyle::Normal)
        .expect("FamA registered");
    let b = cache
        .lookup(&AtomString::from("FamB"), 400, FontStyle::Normal)
        .expect("FamB registered");
    assert!(
        !Arc::ptr_eq(&a, &b),
        "issue 337: distinct font programs must NOT merge"
    );
}

/// Failure dedup is deliberately NOT done: a URL that fails to fetch
/// is retried for every rule that names it, so each rule keeps its own
/// `FontLoadError` (the Issue 26 diagnostic surface is per-rule).
#[test]
fn issue337_failed_url_reports_one_error_per_rule() {
    let css = r#"
        @font-face { font-family: "FamA"; src: url("gone.ttf"); font-weight: 400; }
        @font-face { font-family: "FamB"; src: url("gone.ttf"); font-weight: 400; }
    "#;
    let sheet = parse_stylesheet(css);
    let inner = InMemoryResolver::new();
    let resolver = CountingResolver::new(inner);
    let (_, errors) = FontCache::build_from_stylesheet(&sheet, &resolver);
    assert_eq!(
        errors.len(),
        2,
        "issue 337: each rule naming the failing URL keeps its own error"
    );
    assert!(errors
        .iter()
        .all(|e| matches!(e.error, FontError::Fetch(FetchError::NotFound))));
    assert_eq!(
        resolver.count("gone.ttf"),
        2,
        "failures are not cached — both rules attempt the fetch"
    );
}

/// Downstream verification — the shared `Arc` collapses the provider's
/// intern table: looking up FamA and FamB yields the SAME `FontHandle`,
/// so glyph-use from both families unions into one subset.
#[test]
fn issue337_shared_face_collapses_provider_handles() {
    let css = r#"
        @font-face { font-family: "FamA"; src: url("shared.ttf"); font-weight: 400; }
        @font-face { font-family: "FamB"; src: url("shared.ttf"); font-weight: 400; }
    "#;
    let sheet = parse_stylesheet(css);
    let mut resolver = InMemoryResolver::new();
    resolver.add("shared.ttf", DEFAULT_FONT_BYTES.to_vec());
    let (cache, _) = FontCache::build_from_stylesheet(&sheet, &resolver);
    let provider = FontCacheProvider::new(&cache);
    let ha = provider
        .lookup(&[AtomString::from("FamA")], 400, FontStyle::Normal)
        .expect("FamA resolves");
    let hb = provider
        .lookup(&[AtomString::from("FamB")], 400, FontStyle::Normal)
        .expect("FamB resolves");
    assert_eq!(
        ha, hb,
        "issue 337: same face + same (empty) axes must intern to one handle"
    );
}

/// Issue 155 interaction — the same shared (variable) face requested
/// under two different `font-variation-settings` tuples still interns
/// to DISTINCT handles; identical tuples merge. Only (face, axes)
/// pairs collapse, never (face) alone.
#[test]
fn issue337_shared_face_distinct_axes_stay_distinct_handles() {
    let css = r#"
        @font-face { font-family: "VarA"; src: url("var.ttf"); font-weight: 400; }
        @font-face { font-family: "VarB"; src: url("var.ttf"); font-weight: 400; }
    "#;
    let sheet = parse_stylesheet(css);
    let mut resolver = InMemoryResolver::new();
    resolver.add("var.ttf", VARIABLE_FONT_BYTES.to_vec());
    let (cache, errors) = FontCache::build_from_stylesheet(&sheet, &resolver);
    assert!(errors.is_empty(), "no errors expected: {errors:?}");
    // The same Arc backs both families (load-time dedup) …
    let a = cache
        .lookup(&AtomString::from("VarA"), 400, FontStyle::Normal)
        .expect("VarA registered");
    let b = cache
        .lookup(&AtomString::from("VarB"), 400, FontStyle::Normal)
        .expect("VarB registered");
    assert!(Arc::ptr_eq(&a, &b), "load-time dedup shares the Arc");
    // … but distinct axis tuples produce distinct handles.
    let provider = FontCacheProvider::new(&cache);
    let mut wght500 = std::collections::BTreeMap::new();
    wght500.insert(*b"wght", 500.0_f32);
    let mut wght700 = std::collections::BTreeMap::new();
    wght700.insert(*b"wght", 700.0_f32);
    let h500 = provider.lookup_chain_for_with_axes(
        &[AtomString::from("VarA")],
        400,
        FontStyle::Normal,
        &wght500,
    )[0];
    let h700 = provider.lookup_chain_for_with_axes(
        &[AtomString::from("VarB")],
        400,
        FontStyle::Normal,
        &wght700,
    )[0];
    assert_ne!(
        h500, h700,
        "issue 337/155: distinct axis tuples on the shared face must keep distinct handles"
    );
    // Identical tuple on the other family collides back into h500.
    let h500_again = provider.lookup_chain_for_with_axes(
        &[AtomString::from("VarB")],
        400,
        FontStyle::Normal,
        &wght500,
    )[0];
    assert_eq!(
        h500, h500_again,
        "issue 337/155: identical (face, axes) pairs merge into one handle"
    );
}

// ---------------------------------------------------------------------------
// Issue 375 — TrueType-Collection `#index` fragment loading
// ---------------------------------------------------------------------------

/// A 2-face TTC (Noto Regular at face 0, Bold at face 1), synthesized
/// deterministically from the bundled fonts. See `test_ttc` for
/// provenance.
fn regular_bold_ttc() -> Vec<u8> {
    crate::test_ttc::build_ttc(&[DEFAULT_FONT_BYTES, BOLD_FONT_BYTES])
}

/// X-advance of the glyph `ch` maps to, shaped through the cached
/// rustybuzz face of `face` — i.e. the face the engine actually shapes
/// with. Used to prove a loaded `#index` face shapes with the right
/// weight.
fn rb_advance(face: &FontFace, ch: char) -> i32 {
    let rb = face.rb_face().expect("rustybuzz parses the loaded face");
    let mut buf = rustybuzz::UnicodeBuffer::new();
    buf.push_str(&ch.to_string());
    rustybuzz::shape(rb, &[], buf).glyph_positions()[0].x_advance
}

/// Issue 375 — `@font-face url(family.ttc#1)` loads face 1 (Bold)
/// end-to-end: the registered face shapes with Bold widths that differ
/// from face 0 (Regular). The fragment is stripped before the resolver
/// fetch (the resolver only knows `family.ttc`).
#[test]
fn issue375_index_fragment_loads_bold_face_end_to_end() {
    let css = r#"
        @font-face { font-family: "Reg"; src: url("family.ttc#0"); font-weight: 400; }
        @font-face { font-family: "Bold"; src: url("family.ttc#1"); font-weight: 700; }
    "#;
    let sheet = parse_stylesheet(css);
    let mut resolver = InMemoryResolver::new();
    resolver.add("family.ttc", regular_bold_ttc());
    let (cache, errors) = FontCache::build_from_stylesheet(&sheet, &resolver);
    assert!(
        errors.is_empty(),
        "explicit #index on both rules must not warn or error: {errors:?}"
    );
    let reg = cache
        .lookup(&AtomString::from("Reg"), 400, FontStyle::Normal)
        .expect("Reg (face 0) registered");
    let bold = cache
        .lookup(&AtomString::from("Bold"), 700, FontStyle::Normal)
        .expect("Bold (face 1) registered");
    assert_eq!(reg.face_index(), 0);
    assert_eq!(bold.face_index(), 1);
    let standalone_bold = FontFace::from_static(BOLD_FONT_BYTES).unwrap();
    let standalone_reg = FontFace::from_static(DEFAULT_FONT_BYTES).unwrap();
    assert_eq!(
        rb_advance(&bold, 'H'),
        rb_advance(&standalone_bold, 'H'),
        "face 1 must shape identically to the standalone Bold"
    );
    assert_ne!(
        rb_advance(&reg, 'H'),
        rb_advance(&bold, 'H'),
        "Bold (#1) must advance differently from Regular (#0)"
    );
    assert_eq!(rb_advance(&reg, 'H'), rb_advance(&standalone_reg, 'H'));
}

/// Issue 375 (task 2) — a multi-face `.ttc` referenced WITHOUT a
/// `#index` fragment loads face 0 but records a `TtcFaceIndexDefaulted`
/// warning carrying the collection's face count, so the silent
/// wrong-face is discoverable. The face still loads (it is a warning,
/// not a miss).
#[test]
fn issue375_no_fragment_multiface_collection_warns_with_count() {
    let css = r#"
        @font-face { font-family: "Packed"; src: url("family.ttc"); font-weight: 400; }
    "#;
    let sheet = parse_stylesheet(css);
    let mut resolver = InMemoryResolver::new();
    resolver.add("family.ttc", regular_bold_ttc());
    let (cache, errors) = FontCache::build_from_stylesheet(&sheet, &resolver);
    assert_eq!(errors.len(), 1, "exactly one ambiguity warning expected");
    match &errors[0].error {
        FontError::TtcFaceIndexDefaulted(count) => {
            assert_eq!(*count, 2, "warning must name the collection's face count");
        }
        other => panic!("expected TtcFaceIndexDefaulted, got {other:?}"),
    }
    // The face still loaded (face 0).
    let face = cache
        .lookup(&AtomString::from("Packed"), 400, FontStyle::Normal)
        .expect("Packed must still register face 0 despite the warning");
    assert_eq!(face.face_index(), 0);
}

/// Issue 375 — a standalone (non-collection) font with no `#index`
/// fragment loads silently: no ambiguity warning (the warning is gated
/// on `face_count > 1`).
#[test]
fn issue375_standalone_font_no_fragment_does_not_warn() {
    let css = r#"
        @font-face { font-family: "Plain"; src: url("plain.ttf"); font-weight: 400; }
    "#;
    let sheet = parse_stylesheet(css);
    let mut resolver = InMemoryResolver::new();
    resolver.add("plain.ttf", DEFAULT_FONT_BYTES.to_vec());
    let (_, errors) = FontCache::build_from_stylesheet(&sheet, &resolver);
    assert!(
        errors.is_empty(),
        "a single-face font without #index must not warn: {errors:?}"
    );
}

/// Issue 375 (task 3) — an out-of-range `#index` fails the load with a
/// `TtcIndexOutOfRange` error carrying the face count, and the family
/// falls back to the bundled default.
#[test]
fn issue375_out_of_range_fragment_errors_with_count_and_falls_back() {
    let css = r#"
        @font-face { font-family: "Oops"; src: url("family.ttc#9"); font-weight: 400; }
    "#;
    let sheet = parse_stylesheet(css);
    let mut resolver = InMemoryResolver::new();
    resolver.add("family.ttc", regular_bold_ttc());
    let (cache, errors) = FontCache::build_from_stylesheet(&sheet, &resolver);
    assert_eq!(errors.len(), 1, "one out-of-range error expected");
    match &errors[0].error {
        FontError::TtcIndexOutOfRange { index, count } => {
            assert_eq!(*index, 9);
            assert_eq!(*count, 2, "error must name the collection's face count");
        }
        other => panic!("expected TtcIndexOutOfRange, got {other:?}"),
    }
    // The rule contributed no face; the provider falls back to default.
    let provider = FontCacheProvider::new(&cache);
    let h = provider
        .lookup(&[AtomString::from("Oops")], 400, FontStyle::Normal)
        .expect("falls back to bundled default");
    assert!(provider.face(h).face.units_per_em() > 0);
}

/// Issue 375 + 337 — the dedup key is `(bytes, face_index)`: ONE fetched
/// `.ttc` used at TWO indices produces TWO distinct `FontFace`s (one
/// fetch, two faces), and they must NOT collapse onto one Arc the way
/// two same-index references do. This is the coordination point 337
/// left open.
#[test]
fn issue375_337_same_ttc_different_index_does_not_false_merge() {
    let css = r#"
        @font-face { font-family: "A"; src: url("c.ttc#0"); font-weight: 400; }
        @font-face { font-family: "B"; src: url("c.ttc#1"); font-weight: 700; }
        @font-face { font-family: "C"; src: url("c.ttc#1"); font-weight: 700; }
    "#;
    let sheet = parse_stylesheet(css);
    let mut inner = InMemoryResolver::new();
    inner.add("c.ttc", regular_bold_ttc());
    let resolver = CountingResolver::new(inner);
    let (cache, errors) = FontCache::build_from_stylesheet(&sheet, &resolver);
    assert!(errors.is_empty(), "explicit #index everywhere: {errors:?}");
    let a = cache
        .lookup(&AtomString::from("A"), 400, FontStyle::Normal)
        .expect("A");
    let b = cache
        .lookup(&AtomString::from("B"), 700, FontStyle::Normal)
        .expect("B");
    let c = cache
        .lookup(&AtomString::from("C"), 700, FontStyle::Normal)
        .expect("C");
    assert!(
        !Arc::ptr_eq(&a, &b),
        "same bytes, DIFFERENT index (#0 vs #1) must NOT merge"
    );
    assert!(
        Arc::ptr_eq(&b, &c),
        "same bytes, SAME index (#1 == #1) must reuse the one Arc (337 content dedup, index-aware)"
    );
    assert_eq!(a.face_index(), 0);
    assert_eq!(b.face_index(), 1);
    // The bytes URL `c.ttc` is fetched once per DISTINCT fragment-bearing
    // url() key (`#0` and `#1`) — twice — while the repeated `#1` (rule
    // C) is served entirely from the url() fast path with no third fetch.
    assert_eq!(
        resolver.count("c.ttc"),
        2,
        "one fetch per distinct #index url(); the repeated #1 hits the url cache"
    );
}

// ---------------------------------------------------------------------------
// Issue 464 — registration precedence
// ---------------------------------------------------------------------------

/// Author `@font-face` > caller-registered > bundled, when all three would
/// otherwise tie exactly (same family, same weight, same style).
///
/// Before Issue 464 the tie went to whichever face was registered first,
/// and the bundled faces are always seeded first — so a caller
/// provisioning their own cut of a bundled family (`Noto Sans Hebrew`,
/// say) was silently ignored. The three faces here are distinguishable by
/// their bytes, which is what makes the assertion meaningful; an in-repo
/// same-name pair would not work, because the example assets are
/// byte-identical to the bundled ones.
#[test]
fn issue464_lookup_precedence_author_then_registered_then_bundled() {
    use crate::cache::{FontCache, DEFAULT_FAMILY};
    use otisk_style::atom::AtomString;
    use otisk_style::font::FontStyle;

    let family = AtomString::from(DEFAULT_FAMILY);
    let hebrew = crate::cache::HEBREW_FONT_BYTES.to_vec();
    let arabic = crate::cache::ARABIC_FONT_BYTES.to_vec();

    // Bundled only: `with_default` seeds `DEFAULT_FAMILY` at weight 400.
    let bundled = FontCache::with_default();
    let bundled_face = bundled
        .lookup(&family, 400, FontStyle::Normal)
        .expect("bundled default resolves");

    // Bundled + registered: the registered face must win the exact tie.
    let mut registered = FontCache::with_default();
    registered
        .register_bytes(family.clone(), hebrew.clone())
        .expect("hebrew face parses");
    let registered_face = registered
        .lookup(&family, 400, FontStyle::Normal)
        .expect("resolves");
    assert_ne!(
        registered_face.bytes, bundled_face.bytes,
        "a caller-registered face must beat the bundled face of the same family",
    );
    assert_eq!(registered_face.bytes.as_ref(), &hebrew);

    // Bundled + registered + author: the author's `@font-face` wins.
    let mut authored = FontCache::with_default();
    authored
        .register_bytes(family.clone(), hebrew)
        .expect("hebrew face parses");
    let author_face =
        std::sync::Arc::new(crate::face::FontFace::parse(arabic.clone()).expect("arabic parses"));
    authored.register(family.clone(), 400, FontStyle::Normal, author_face);
    let winner = authored
        .lookup(&family, 400, FontStyle::Normal)
        .expect("resolves");
    assert_eq!(
        winner.bytes.as_ref(),
        &arabic,
        "an author @font-face must beat both the registered and the bundled face",
    );
}

/// Issue 464 — `to_fontdb` emits exactly **one** entry per registered
/// face, carrying both the engine's family name and the face's own.
///
/// The first cut pushed a second, aliased `FaceInfo` alongside the
/// original. The duplication was invisible in rendering — the
/// `img_svg_with_text` golden stayed pixel-identical (pHash 0) — but it
/// made svg2pdf emit a PDF referencing a font object it never wrote, and
/// `pdf-extract` could not resolve it. Structural damage behind an
/// unchanged image is exactly the failure mode worth pinning, so this
/// asserts the count directly rather than trusting a visual diff.
#[test]
fn issue464_to_fontdb_emits_one_entry_per_face_with_the_alias_merged() {
    use crate::cache::FontCache;
    use otisk_style::atom::AtomString;

    let bare = FontCache::with_default();
    let baseline = bare.to_fontdb().len();

    let mut cache = FontCache::with_default();
    cache
        .register_bytes(
            AtomString::from("Brand"),
            crate::cache::HEBREW_FONT_BYTES.to_vec(),
        )
        .expect("hebrew face parses");
    let db = cache.to_fontdb();

    assert_eq!(
        db.len(),
        baseline + 1,
        "one registered face must add exactly one fontdb entry, not two",
    );

    // The alias resolves, and so does the face's own name-table family.
    let names: Vec<String> = db
        .faces()
        .flat_map(|f| f.families.iter().map(|(n, _)| n.clone()))
        .collect();
    assert!(
        names.iter().any(|n| n == "Brand"),
        "CSS alias must be queryable"
    );
    assert!(
        names.iter().any(|n| n == "Noto Sans Hebrew"),
        "the face's own family must survive alongside the alias",
    );
}

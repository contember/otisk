//! Issue 337 (Prince 16 parity audit) — same font URL referenced by
//! multiple `@font-face` rules must embed the font program ONCE.
//!
//! Pre-Issue-337, every `@font-face` rule produced its own
//! `Arc<FontFace>` allocation; the `FontCacheProvider` intern table
//! keys on `Arc::as_ptr` (pointer identity), so two rules pointing at
//! the same URL produced two `FontHandle`s → two subsets → two
//! `/FontFile2` streams (and, without the opt-in `AssetCache`, two
//! fetches of the same URL). The fix dedups at load time
//! (`otisk_text::loader::load_from_face_rules`): faces are keyed by
//! URL (fast path, one fetch per URL per render) and by fetched-byte
//! content (two URLs serving identical bytes also merge), so the
//! shared `Arc` collapses everything downstream for free.
//!
//! Assertions mirror `issue_264_svg_font_dedup.rs` (the HTML↔SVG
//! byte-equality dedup): `/FontFile2` occurrence counting is the
//! load-bearing dedup signal; `+NotoSans-Regular` BaseFont prefixes
//! (mirroring `issue_155_variable_fonts.rs`; Issue 347 renamed the
//! subsets from `+EmbeddedFont` to `TAG+RealPSName`) pin instance
//! identity for the variable-axes control.

use otisk::text::cache::{BOLD_FONT_BYTES, DEFAULT_FONT_BYTES, VARIABLE_FONT_BYTES};
use otisk::{AssetResolver, Engine, FetchError, InMemoryResolver};

#[path = "support/pdf_streams.rs"]
mod pdf_streams;

/// Two families, ONE URL — the dedup fixture. Paragraph texts are
/// chosen so each contributes glyphs the other does not ('Q' is only
/// in FamA's run, 'j'/'z' only in FamB's run) — the union-subset
/// assertion keys off this.
const CSS_SHARED_URL: &str = r#"
    @page { size: A4; margin: 1cm; }
    @font-face { font-family: "FamA"; src: url("shared-font.ttf"); }
    @font-face { font-family: "FamB"; src: url("shared-font.ttf"); }
    body { font-size: 12pt; }
    .a { font-family: "FamA"; }
    .b { font-family: "FamB"; }
"#;

const HTML_TWO_FAMILIES: &str = r#"<!DOCTYPE html>
<html><head><title>Issue 337</title></head>
<body>
  <p class="a">Quick HEADING text</p>
  <p class="b">jumbled prose with za zigzag</p>
</body></html>
"#;

/// Control — two families, two URLs, DIFFERENT font programs
/// (Noto Sans Regular vs Bold). No merge expected.
const CSS_DISTINCT_URLS: &str = r#"
    @page { size: A4; margin: 1cm; }
    @font-face { font-family: "FamA"; src: url("font-a.ttf"); }
    @font-face { font-family: "FamB"; src: url("font-b.ttf"); }
    body { font-size: 12pt; }
    .a { font-family: "FamA"; }
    .b { font-family: "FamB"; }
"#;

/// Count occurrences of a substring in `haystack` (same helper as
/// `issue_264_svg_font_dedup.rs` — indirect-object headers + dict
/// keys survive `pdf.finish()` uncompressed, so byte-grep is the
/// load-bearing signal).
fn count_substr(haystack: &[u8], needle: &[u8]) -> usize {
    if needle.is_empty() || haystack.len() < needle.len() {
        return 0;
    }
    haystack
        .windows(needle.len())
        .filter(|w| *w == needle)
        .count()
}

/// Extract the sorted, deduped set of 6-letter `+NotoSans-Regular`
/// subset prefixes (same helper as `issue_155_variable_fonts.rs`;
/// every face this file renders — bundled default + bundled variable
/// — carries the PS name `NotoSans-Regular`).
fn embedded_font_prefixes(pdf: &[u8]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let marker = b"+NotoSans-Regular";
    let mut i = 0;
    while i + marker.len() <= pdf.len() {
        if &pdf[i..i + marker.len()] == marker {
            let mut start = i;
            while start > 0 && (pdf[start - 1].is_ascii_uppercase() && (i - (start - 1)) <= 6) {
                start -= 1;
            }
            let prefix = std::str::from_utf8(&pdf[start..i])
                .expect("subset prefix is ASCII uppercase")
                .to_string();
            if prefix.len() == 6 {
                out.push(prefix);
            }
            i += marker.len();
        } else {
            i += 1;
        }
    }
    out.sort();
    out.dedup();
    out
}

fn render(html: &str, css: &str, resolver: InMemoryResolver) -> Vec<u8> {
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .expect("engine builder");
    engine.render(html, css).expect("render must succeed").bytes
}

fn shared_url_resolver() -> InMemoryResolver {
    let mut resolver = InMemoryResolver::new();
    resolver.add("shared-font.ttf", DEFAULT_FONT_BYTES.to_vec());
    resolver
}

/// Counting wrapper so the fetch-once acceptance can be asserted at
/// the engine level. `Mutex` because [`AssetResolver`] is
/// `Send + Sync`.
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
}

impl AssetResolver for CountingResolver {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, FetchError> {
        *self
            .counts
            .lock()
            .expect("counts mutex")
            .entry(url.to_owned())
            .or_insert(0) += 1;
        self.inner.fetch(url)
    }
}

/// Acceptance #1 — two `@font-face` rules → same URL, both families
/// used → exactly ONE `/FontFile2` stream (the union subset) and one
/// subset BaseFont. Pre-Issue-337 this rendered TWO of each.
#[test]
fn issue337_same_url_two_families_ships_one_fontfile2() {
    let pdf = render(HTML_TWO_FAMILIES, CSS_SHARED_URL, shared_url_resolver());
    let font_file_count = count_substr(&pdf, b"/FontFile2");
    assert_eq!(
        font_file_count, 1,
        "issue 337: two @font-face rules on the same URL must ship ONE \
         /FontFile2 (the union subset); got {font_file_count} — \
         pre-Issue-337 each rule embedded its own copy"
    );
    let prefixes = embedded_font_prefixes(&pdf);
    assert_eq!(
        prefixes.len(),
        1,
        "issue 337: one shared face → one subset BaseFont; got {prefixes:?}"
    );
}

/// Acceptance #1b — the single subset is the UNION of both families'
/// glyph use, with a correct ToUnicode CMap covering both runs: 'Q'
/// (U+0051) appears only in FamA's paragraph, 'j' (U+006A) and 'z'
/// (U+007A) only in FamB's. With the streams inflated, the
/// `<GGGG> <ssUUUU>` bfchar targets byte-grep (same technique as
/// `issue_331_word_space_extraction.rs`).
#[test]
fn issue337_union_subset_tounicode_covers_both_families() {
    let pdf = pdf_streams::inflate_streams(&render(
        HTML_TWO_FAMILIES,
        CSS_SHARED_URL,
        shared_url_resolver(),
    ));
    for (ch, cp) in [('Q', " <0051>"), ('j', " <006A>"), ('z', " <007A>")] {
        assert!(
            count_substr(&pdf, cp.as_bytes()) >= 1,
            "issue 337: the union subset's ToUnicode CMap must map {ch:?} \
             (bfchar target `{cp}`) — glyph-use from both families must \
             merge into the single subset"
        );
    }
}

/// Acceptance #1c — both families' text round-trips through a real
/// text extractor (ToUnicode + widths correct for the union subset).
#[test]
fn issue337_both_families_extract_correctly() {
    let pdf = render(HTML_TWO_FAMILIES, CSS_SHARED_URL, shared_url_resolver());
    let text = pdf_extract::extract_text_from_mem(&pdf).expect("pdf-extract must parse");
    for needle in ["Quick HEADING text", "jumbled prose with za zigzag"] {
        assert!(
            text.contains(needle),
            "issue 337: extracted text must contain {needle:?}; got {text:?}"
        );
    }
}

/// Control — two different URLs serving DIFFERENT font programs ship
/// two `/FontFile2` streams. No false merge.
#[test]
fn issue337_distinct_urls_distinct_bytes_no_false_merge() {
    let mut resolver = InMemoryResolver::new();
    resolver.add("font-a.ttf", DEFAULT_FONT_BYTES.to_vec());
    resolver.add("font-b.ttf", BOLD_FONT_BYTES.to_vec());
    let pdf = render(HTML_TWO_FAMILIES, CSS_DISTINCT_URLS, resolver);
    let font_file_count = count_substr(&pdf, b"/FontFile2");
    assert_eq!(
        font_file_count, 2,
        "issue 337 control: two distinct font programs must ship TWO \
         /FontFile2 streams; got {font_file_count}"
    );
}

/// Content-identity path — two DIFFERENT URLs serving byte-identical
/// programs also merge into one `/FontFile2` (the "more robust"
/// content key from the spec; catches mirrored/aliased URLs).
#[test]
fn issue337_distinct_urls_identical_bytes_one_fontfile2() {
    let mut resolver = InMemoryResolver::new();
    resolver.add("font-a.ttf", DEFAULT_FONT_BYTES.to_vec());
    resolver.add("font-b.ttf", DEFAULT_FONT_BYTES.to_vec());
    let pdf = render(HTML_TWO_FAMILIES, CSS_DISTINCT_URLS, resolver);
    let font_file_count = count_substr(&pdf, b"/FontFile2");
    assert_eq!(
        font_file_count, 1,
        "issue 337: byte-identical programs behind two URLs must merge \
         into ONE /FontFile2; got {font_file_count}"
    );
}

/// Variable-axes control (Issue 155 interaction) — the same URL under
/// two families with DIFFERENT `font-variation-settings` still
/// produces two distinct embedded instances: dedup merges (face, axes)
/// pairs, never the face alone.
#[test]
fn issue337_same_url_distinct_axes_two_instances() {
    let css = r#"
        @page { size: A4; margin: 1cm; }
        @font-face { font-family: "VarA"; src: url("var-font.ttf"); }
        @font-face { font-family: "VarB"; src: url("var-font.ttf"); }
        body { font-size: 12pt; }
        .a { font-family: "VarA"; font-variation-settings: "wght" 500; }
        .b { font-family: "VarB"; font-variation-settings: "wght" 700; }
    "#;
    let mut resolver = InMemoryResolver::new();
    resolver.add("var-font.ttf", VARIABLE_FONT_BYTES.to_vec());
    let pdf = render(HTML_TWO_FAMILIES, css, resolver);
    let prefixes = embedded_font_prefixes(&pdf);
    assert_eq!(
        prefixes.len(),
        2,
        "issue 337/155: same URL + distinct axis tuples must keep two \
         distinct embedded instances; got {prefixes:?}"
    );
    let font_file_count = count_substr(&pdf, b"/FontFile2");
    assert_eq!(
        font_file_count, 2,
        "issue 337/155: each (face, axes) instance carries its own \
         /FontFile2; got {font_file_count}"
    );
}

/// Acceptance — fetch count: with no opt-in `AssetCache`, the shared
/// URL is fetched exactly ONCE per render (pre-Issue-337: once per
/// rule).
#[test]
fn issue337_shared_url_fetched_once_per_render() {
    let resolver = CountingResolver::new(shared_url_resolver());
    let counts_handle = std::sync::Arc::new(resolver);
    // `Engine::builder` takes ownership of the boxed resolver; route
    // through a tiny forwarding shim so the test side keeps the
    // counter readable after the render.
    struct Shim(std::sync::Arc<CountingResolver>);
    impl AssetResolver for Shim {
        fn fetch(&self, url: &str) -> Result<Vec<u8>, FetchError> {
            self.0.fetch(url)
        }
    }
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(Shim(counts_handle.clone())))
        .build()
        .expect("engine builder");
    let _ = engine
        .render(HTML_TWO_FAMILIES, CSS_SHARED_URL)
        .expect("render must succeed");
    let count = *counts_handle
        .counts
        .lock()
        .expect("counts mutex")
        .get("shared-font.ttf")
        .unwrap_or(&0);
    assert_eq!(
        count, 1,
        "issue 337: the shared @font-face URL must be fetched exactly \
         once per render; got {count}"
    );
}

/// Determinism — the dedup tables are insertion-ordered Vecs; two
/// renders of the dedup fixture are byte-identical (native↔WASM
/// parity rests on this).
#[test]
fn issue337_dedup_render_is_deterministic() {
    let a = render(HTML_TWO_FAMILIES, CSS_SHARED_URL, shared_url_resolver());
    let b = render(HTML_TWO_FAMILIES, CSS_SHARED_URL, shared_url_resolver());
    assert_eq!(
        a, b,
        "issue 337: deterministic rendering invariant violated by the \
         load-time dedup tables"
    );
}

/// Size anchor (mirrors `issue264_file_size_under_ceiling`) — the
/// dedup'd fixture ships ONE ~200 KB Noto Sans subset; the
/// pre-Issue-337 per-rule embed shipped two (measured on this exact
/// fixture: 405,066 bytes / 2 `/FontFile2` before → 208,859 bytes /
/// 1 `/FontFile2` after — a 48.4% size win). The 300 KB ceiling sits
/// between the two so any regression that re-introduces the second
/// copy trips it with ~95 KB of margin on either side.
#[test]
fn issue337_file_size_under_single_subset_ceiling() {
    let pdf = render(HTML_TWO_FAMILIES, CSS_SHARED_URL, shared_url_resolver());
    let size_kb = pdf.len() / 1024;
    eprintln!(
        "Issue 337 dedup fixture: {} bytes ({} KB); /FontFile2: {}",
        pdf.len(),
        size_kb,
        count_substr(&pdf, b"/FontFile2"),
    );
    assert!(
        size_kb < 300,
        "issue 337: the same-URL fixture must ship under 300 KB (one \
         subset, measured 203 KB); got {size_kb} KB — a regression \
         re-introducing the per-rule embed lands at ~395 KB"
    );
}

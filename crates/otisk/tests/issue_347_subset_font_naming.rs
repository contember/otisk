//! Issue 347 (Prince 15 parity audit) — subset font names must fold
//! face identity into the 6-letter tag AND carry the face's real
//! PostScript name.
//!
//! Pre-Issue-347 the subset tag hashed only (GID set, axes) and the
//! name after `+` was the literal `EmbeddedFont`: two different
//! embedded font programs with coinciding GID sets + axes (same-weight
//! siblings, tiny subsets) deterministically collided on
//! `/BaseFont` — e.g. `ZQSEAF+EmbeddedFont` twice — breaking Acrobat
//! font resolution/editing and printer preflight. Post-fix the tag
//! also hashes an FNV-1a digest of the face's raw bytes
//! (`face_identity_digest` in `otisk-pdf::pdf::subset`) and the name
//! is `TAG+RealPSName` per PDF 1.7 §9.6.4 (`ABCDEF+NotoSans-Regular`),
//! with `EmbeddedFont` demoted to a no-name-table fallback.
//!
//! The clash trigger fixture mirrors `issue_337_same_url_font_dedup.rs`
//! but serves two DIFFERENT font programs (Noto Sans Regular vs Bold —
//! same glyph order, so identical text yields coinciding GID sets)
//! behind two URLs with IDENTICAL paragraph text and no variation
//! axes: exactly the cross-face collision class that survived Issue
//! 337's load-time byte dedup.

use otisk::text::cache::{BOLD_FONT_BYTES, DEFAULT_FONT_BYTES};
use otisk::{Engine, InMemoryResolver};

/// Two families → two URLs → two DIFFERENT font programs, with
/// byte-identical paragraph text under each family. Identical text
/// means identical codepoints → coinciding GID sets across the
/// sibling faces — the pre-fix tag inputs were indistinguishable.
const CSS_TWO_FACES: &str = r#"
    @page { size: A4; margin: 1cm; }
    @font-face { font-family: "FamA"; src: url("face-regular.ttf"); }
    @font-face { font-family: "FamB"; src: url("face-bold.ttf"); }
    body { font-size: 12pt; }
    .a { font-family: "FamA"; }
    .b { font-family: "FamB"; }
"#;

const HTML_IDENTICAL_TEXT: &str = r#"<!DOCTYPE html>
<html><head><title>Issue 347</title></head>
<body>
  <p class="a">The same exact words</p>
  <p class="b">The same exact words</p>
</body></html>
"#;

fn two_face_resolver() -> InMemoryResolver {
    let mut resolver = InMemoryResolver::new();
    resolver.add("face-regular.ttf", DEFAULT_FONT_BYTES.to_vec());
    resolver.add("face-bold.ttf", BOLD_FONT_BYTES.to_vec());
    resolver
}

fn render(html: &str, css: &str, resolver: InMemoryResolver) -> Vec<u8> {
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .expect("engine builder");
    engine.render(html, css).expect("render must succeed").bytes
}

/// Count occurrences of a substring (indirect-object headers + dict
/// keys survive `pdf.finish()` uncompressed, so byte-grep is the
/// load-bearing signal — same helper as `issue_337`).
fn count_substr(haystack: &[u8], needle: &[u8]) -> usize {
    if needle.is_empty() || haystack.len() < needle.len() {
        return 0;
    }
    haystack
        .windows(needle.len())
        .filter(|w| *w == needle)
        .count()
}

/// Extract every full subset font name (`TAG+PSName` with a 6-letter
/// uppercase tag) from the PDF bytes, sorted + deduped. Walks each
/// `+`, requires a PDF-name solidus + exactly 6 uppercase ASCII
/// letters before it (`/ABCDEF+` — the emitter writes BaseFont /
/// FontName as literal uncompressed `Name` tokens, so anchoring on
/// the `/` keeps random bytes inside Flate streams from matching),
/// and consumes PS-name characters (alnum / `-` / `_` / `.`) after
/// it.
fn subset_font_names(pdf: &[u8]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (i, &b) in pdf.iter().enumerate() {
        if b != b'+' || i < 7 {
            continue;
        }
        let tag = &pdf[i - 6..i];
        if !tag.iter().all(u8::is_ascii_uppercase) {
            continue;
        }
        // Anchor: the tag must be the start of a PDF name token.
        if pdf[i - 7] != b'/' {
            continue;
        }
        let mut j = i + 1;
        while j < pdf.len()
            && (pdf[j].is_ascii_alphanumeric() || matches!(pdf[j], b'-' | b'_' | b'.'))
        {
            j += 1;
        }
        if j == i + 1 {
            continue; // bare '+' with no name
        }
        let name = std::str::from_utf8(&pdf[i - 6..j])
            .expect("subset name is ASCII")
            .to_string();
        out.push(name);
    }
    out.sort();
    out.dedup();
    out
}

/// Acceptance #1 — the audit's collision class: two DIFFERENT faces,
/// IDENTICAL text, no axes → two `/FontFile2` streams under two
/// DISTINCT `/BaseFont` names, each carrying its face's real PS name.
#[test]
fn issue347_cross_face_identical_text_distinct_base_fonts() {
    let pdf = render(HTML_IDENTICAL_TEXT, CSS_TWO_FACES, two_face_resolver());
    let font_file_count = count_substr(&pdf, b"/FontFile2");
    assert_eq!(
        font_file_count, 2,
        "two distinct font programs must ship two /FontFile2 streams; \
         got {font_file_count}"
    );
    let names = subset_font_names(&pdf);
    assert_eq!(
        names.len(),
        2,
        "issue 347: two embedded font programs must carry two DISTINCT \
         subset names (pre-fix both were the same TAG+EmbeddedFont); \
         got {names:?}"
    );
    assert!(
        names.iter().any(|n| n.ends_with("+NotoSans-Regular")),
        "the regular face must surface its real PS name; got {names:?}"
    );
    assert!(
        names.iter().any(|n| n.ends_with("+NotoSans-Bold")),
        "the bold face must surface its real PS name; got {names:?}"
    );
    // Tags must differ too — the PS-name suffix alone is not a valid
    // discriminator for readers that key on the prefix.
    let tags: Vec<&str> = names.iter().map(|n| &n[..6]).collect();
    assert_ne!(
        tags[0], tags[1],
        "issue 347: the 6-letter subset tags must fold face identity \
         and therefore differ across faces; got {tags:?}"
    );
}

/// Acceptance #2 — `/BaseFont` (Type0 + CIDFontType2) and the
/// FontDescriptor `/FontName` carry the SAME name: each unique subset
/// name must appear at least 3 times in the PDF bytes.
#[test]
fn issue347_basefont_and_fontname_match() {
    let pdf = render(HTML_IDENTICAL_TEXT, CSS_TWO_FACES, two_face_resolver());
    let names = subset_font_names(&pdf);
    assert!(!names.is_empty(), "fixture must embed fonts");
    for name in &names {
        let occurrences = count_substr(&pdf, name.as_bytes());
        assert!(
            occurrences >= 3,
            "subset name {name:?} must appear in the Type0 /BaseFont, \
             the CIDFontType2 /BaseFont, and the FontDescriptor \
             /FontName (>= 3 occurrences); got {occurrences}"
        );
    }
}

/// Acceptance #3 — no embedded face with a real `name` table ID 6
/// falls back to the `EmbeddedFont` literal anymore.
#[test]
fn issue347_no_embedded_font_literal_for_named_faces() {
    let pdf = render(HTML_IDENTICAL_TEXT, CSS_TWO_FACES, two_face_resolver());
    assert_eq!(
        count_substr(&pdf, b"+EmbeddedFont"),
        0,
        "faces with a PostScript name must not emit the EmbeddedFont \
         fallback literal"
    );
}

/// Acceptance #4 — determinism: the tag derivation (FNV-1a over face
/// digest + GID set + axes) has no randomness; two renders of the
/// clash fixture are byte-identical (native↔WASM parity rests on
/// this).
#[test]
fn issue347_subset_naming_is_deterministic() {
    let a = render(HTML_IDENTICAL_TEXT, CSS_TWO_FACES, two_face_resolver());
    let b = render(HTML_IDENTICAL_TEXT, CSS_TWO_FACES, two_face_resolver());
    assert_eq!(
        a, b,
        "issue 347: two renders must be byte-identical — the subset \
         tag derivation must be deterministic"
    );
}

/// Acceptance #5 — global uniqueness across a multi-face document
/// (Latin default + Bold + Hebrew fallback): no two embedded font
/// programs share a `/BaseFont`, i.e. distinct names == distinct
/// `/FontFile2` streams.
#[test]
fn issue347_multi_face_document_all_base_fonts_unique() {
    let html = r#"<!DOCTYPE html>
<html><head><title>Issue 347 multi</title></head>
<body>
  <p class="a">The same exact words</p>
  <p class="b">The same exact words</p>
  <p style="font-family: 'Noto Sans Hebrew'">שלום עולם</p>
</body></html>
"#;
    let pdf = render(html, CSS_TWO_FACES, two_face_resolver());
    let names = subset_font_names(&pdf);
    let font_file_count = count_substr(&pdf, b"/FontFile2");
    assert_eq!(
        names.len(),
        font_file_count,
        "every embedded font program must carry its own unique subset \
         name; names = {names:?}, /FontFile2 = {font_file_count}"
    );
    assert!(
        names.iter().any(|n| n.ends_with("+NotoSansHebrew-Regular")),
        "the Hebrew fallback face must surface its real PS name; got {names:?}"
    );
}

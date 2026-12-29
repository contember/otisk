//! Issue 102 — PDF/X-4 forbidden annotation enforcement, integration
//! tier.
//!
//! Renders the `hyperlinks` visual-regression fixture through the
//! public `Engine::render` API and asserts:
//!
//! 1. The PDF byte stream contains zero PDF/X-4 §6.4 forbidden
//!    `/Subtype /<name>` Names (Movie / Sound / FileAttachment /
//!    Widget / Screen / PrinterMark / TrapNet) — verified via the
//!    public [`otisk::pdf::validate_no_forbidden_annotations`]
//!    scanner.
//! 2. The PDF byte stream DOES contain `/Subtype /Link` Names (the
//!    fixture has two `<a href>` anchors — one external + one
//!    internal — so two Link annotations are expected).
//! 3. Every Link `/A` action carries `/S /URI` (the only
//!    PDF/X-4-permitted action for Link). No `/S /JavaScript`,
//!    `/S /Launch`, `/S /SubmitForm`, etc. tokens appear.
//!
//! The integration test is `cargo test`-friendly — no Cargo feature
//! gate, no external binary. It works against the engine's own
//! deterministic emit path, so a regression that smuggles a
//! forbidden subtype through the cascade or the emit pipeline trips
//! it on every CI run.
//!
//! See `crates/otisk/src/pdf/emit.rs` for the `validate_no_forbidden_annotations`
//! scanner shape + `forbidden_annotation_tests` unit module.

use otisk::pdf::{
    validate_no_forbidden_annotations, PDFX4_ALLOWED_ANNOTATION_SUBTYPES,
    PDFX4_FORBIDDEN_ANNOTATION_SUBTYPES,
};
use otisk::{AssetResolver, Engine, InMemoryResolver};

/// The `hyperlinks` visual-regression fixture, inlined so this test
/// doesn't reach across the workspace for fixture files. Same shape
/// as `crates/otisk/tests/fixtures/visual/hyperlinks.{html,css}`.
const HTML: &str = "\
<!doctype html><html><body>\
<h1>Hyperlinks demo</h1>\
<p>Click the external <a href=\"https://example.com/foo\">example link</a> to visit example.com.</p>\
<p>Or jump down to <a href=\"#sec2\">Section 2</a> using an internal anchor.</p>\
<h2 id=\"sec2\">Section 2</h2>\
<p>This is Section 2 — the internal anchor above points here.</p>\
</body></html>";

const CSS: &str = "\
body { font-size: 14pt; }\n\
h1 { font-size: 24pt; color: #222; }\n\
h2 { font-size: 18pt; color: #222; }\n\
p  { margin-top: 10pt; margin-bottom: 10pt; color: #333; }\n";

/// Render the `hyperlinks` fixture through the public API.
fn render_hyperlinks() -> Vec<u8> {
    let resolver: Box<dyn AssetResolver> = Box::new(InMemoryResolver::new());
    let engine = Engine::builder()
        .with_asset_resolver(resolver)
        .build()
        .expect("default builder must succeed");
    engine.render(HTML, CSS).expect("render must succeed").bytes
}

/// Count occurrences of a byte-pattern in a buffer — used to assert
/// presence + multiplicity of `/Subtype /Link` Names.
fn count_subslices(haystack: &[u8], needle: &[u8]) -> usize {
    if needle.is_empty() || needle.len() > haystack.len() {
        return 0;
    }
    haystack
        .windows(needle.len())
        .filter(|w| *w == needle)
        .count()
}

/// The headline Issue 102 acceptance — the engine's emitted PDF for
/// the `hyperlinks` fixture (the canonical Link-bearing corpus
/// entry) carries no PDF/X-4 forbidden annotation subtypes.
#[test]
fn hyperlinks_fixture_emits_no_pdfx4_forbidden_annotations() {
    let pdf_bytes = render_hyperlinks();
    assert!(pdf_bytes.starts_with(b"%PDF-1.7"));
    let result = validate_no_forbidden_annotations(&pdf_bytes);
    assert!(
        result.is_ok(),
        "hyperlinks fixture must emit zero PDF/X-4 forbidden \
         annotation subtypes; got violations: {result:?}",
    );
}

/// Sanity check — the fixture DOES emit Link annotations. The
/// scanner returning `Ok` would be trivially satisfied by a PDF
/// with no annotations at all; pinning the Link count guarantees
/// the scanner ran over a meaningful corpus.
#[test]
fn hyperlinks_fixture_emits_link_annotations() {
    let pdf_bytes = render_hyperlinks();
    // The fixture has two anchors (one external + one internal) →
    // exactly two `/Subtype /Link` Names. The byte token includes
    // the leading space so we don't accidentally match
    // `/SubtypeName /LinkAlike` constructs.
    let link_count = count_subslices(&pdf_bytes, b"/Subtype /Link");
    assert_eq!(
        link_count, 2,
        "hyperlinks fixture must emit exactly two /Link annotations \
         (one external + one internal); got {link_count}",
    );
    // The allowed-subtype constant carries exactly this Name —
    // sanity-pin so the integration tier still trips if the
    // emit-side allowed list is widened without spec coordination.
    assert_eq!(PDFX4_ALLOWED_ANNOTATION_SUBTYPES, &[b"Link" as &[u8]]);
}

/// PDF/X-4 §6.4 Link-action restriction — every `/A` dict on a Link
/// annotation must declare `/S /URI`. Internal-target links use
/// `/Dest` (a destination array, not an action) which is also
/// permitted; external-target links use `/S /URI`.
///
/// The fixture has one external (`https://example.com/foo`) + one
/// internal (`#sec2`) anchor — so we expect exactly one `/S /URI`
/// token. Forbidden action sub-types (`/S /JavaScript`, `/S /Launch`,
/// `/S /SubmitForm`, `/S /ImportData`, `/S /Hide`, `/S /Named`,
/// `/S /GoToR`, `/S /GoToE`) must NOT appear anywhere in the PDF.
#[test]
fn hyperlinks_fixture_action_dicts_use_only_uri() {
    let pdf_bytes = render_hyperlinks();

    // One external anchor → exactly one /S /URI action.
    let uri_action_count = count_subslices(&pdf_bytes, b"/S /URI");
    assert_eq!(
        uri_action_count, 1,
        "hyperlinks fixture must emit exactly one /S /URI action \
         (the one external `<a href=\"https://…\">` anchor); got {uri_action_count}",
    );

    // Every forbidden action subtype must be absent. PDF 1.7
    // §12.6.4 enumerates ~18 action types; we pin the ones
    // PDF/X-4 §6.4 explicitly forbids on Link annotations.
    let forbidden_actions: &[&[u8]] = &[
        b"/S /JavaScript",
        b"/S /Launch",
        b"/S /SubmitForm",
        b"/S /ImportData",
        b"/S /Hide",
        b"/S /ResetForm",
        b"/S /Sound",
        b"/S /Movie",
        b"/S /Rendition",
        b"/S /Trans",
        b"/S /SetOCGState",
        b"/S /GoToE",
        b"/S /GoToR",
    ];
    for forbidden in forbidden_actions {
        // Issue 105 — `/S /Trans` (slide-transition action) is a
        // prefix of `/S /Transparency` (Group dict subtype the page-
        // level `/Group << /S /Transparency >>` emits since Issue
        // 105). Distinguish PDF Names via a trailing delimiter so a
        // raw substring match doesn't false-positive across the two.
        // PDF 1.7 §7.2.2 defines the Name delimiter set as `(`, `)`,
        // `<`, `>`, `[`, `]`, `{`, `}`, `/`, `%`, and whitespace; we
        // count matches followed by any of those bytes.
        let n = count_subslices_word_bounded(&pdf_bytes, forbidden);
        assert_eq!(
            n,
            0,
            "PDF/X-4 §6.4 forbids action subtype `{}` — found {n} occurrences",
            String::from_utf8_lossy(forbidden),
        );
    }
}

/// Count occurrences of `needle` in `haystack` that are followed by a
/// PDF 1.7 §7.2.2 delimiter byte (or end-of-input). Distinguishes
/// `/S /Trans` (slide-transition action) from `/S /Transparency`
/// (transparency Group subtype) — the two Names are distinct per the
/// PDF 1.7 lexer but share a prefix.
fn count_subslices_word_bounded(haystack: &[u8], needle: &[u8]) -> usize {
    if needle.is_empty() {
        return 0;
    }
    const DELIMS: &[u8] = b"()<>[]{}/% \t\r\n\x0c\0";
    let mut count = 0usize;
    let mut start = 0usize;
    while start + needle.len() <= haystack.len() {
        if &haystack[start..start + needle.len()] == needle {
            let after = start + needle.len();
            let bounded = after >= haystack.len() || DELIMS.contains(&haystack[after]);
            if bounded {
                count += 1;
            }
            start = after;
        } else {
            start += 1;
        }
    }
    count
}

/// Cross-check that every Name in the forbidden table is genuinely
/// absent from the emitted byte stream — exercises the scanner via
/// a parallel direct grep so a regression that lets a forbidden
/// subtype through one path but not the other is caught.
#[test]
fn no_forbidden_subtype_name_appears_in_emitted_pdf() {
    let pdf_bytes = render_hyperlinks();
    for forbidden in PDFX4_FORBIDDEN_ANNOTATION_SUBTYPES {
        // The grep token includes the `/Subtype /` prefix so a
        // generic occurrence of e.g. the word "Movie" inside a
        // string body wouldn't trip a false positive. PDF Names are
        // case-sensitive (PDF 1.7 §7.3.5).
        let mut token: Vec<u8> = Vec::from(b"/Subtype /" as &[u8]);
        token.extend_from_slice(forbidden);
        let n = count_subslices(&pdf_bytes, &token);
        assert_eq!(
            n,
            0,
            "PDF/X-4 §6.4 forbids annotation /Subtype /{} — found \
             {n} occurrences in the emitted byte stream",
            String::from_utf8_lossy(forbidden),
        );
    }
}

/// Determinism — two renders of the same fixture produce
/// byte-identical PDFs, so the scanner's verdict is invariant
/// across runs. Pins the Issue 102 surfaces into the existing
/// determinism contract (Issue 30 / WASM parity).
#[test]
fn forbidden_annotation_check_is_deterministic() {
    let a = render_hyperlinks();
    let b = render_hyperlinks();
    assert_eq!(
        a, b,
        "hyperlinks render must be byte-deterministic; the Issue 102 \
         scanner verdict is meaningful only over a deterministic emit",
    );
    assert_eq!(
        validate_no_forbidden_annotations(&a),
        validate_no_forbidden_annotations(&b),
    );
}

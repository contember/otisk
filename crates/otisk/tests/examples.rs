//! Integration tests for the examples gallery under
//! [`examples/`](../../../examples/).
//!
//! Originally one test per slug (Issue 160 Phases B + C). After the
//! Issue 160 follow-up refactor that collapsed the ten per-example
//! Rust runners into a single `cargo example` binary,
//! the test surface is data-driven too: one walk over the same
//! directory layout the runner discovers covers every example with
//! a `%PDF-` header + non-trivial byte-count assertion.
//!
//! Two examples carry feature-specific checks that are too valuable
//! to lose in the collapse: the brand brochure must declare the
//! FOGRA39 PDF/X-4 output intent (Phase 4 colour-management
//! deliverable) and the letterhead must emit a `/TrimBox` page-dict
//! entry (the `@page { bleed: 3mm; marks: ... }` rule). Those keep
//! their dedicated test arms.
//!
//! The `web-ui` preset-extension smoke test and the
//! committed-`output.pdf` cross-cutting check are preserved verbatim
//! — both cover non-renderable surfaces (a static browser bundle and
//! an on-disk artefact) the data-driven walk does not exercise.
//!
//! # Issue 299 — visual overlap gate
//!
//! The byte-level `%PDF-` + size checks above are blind to geometry:
//! a page that ships text painted over text, or a float/image painted
//! squarely on top of body text, still emerges with a valid header and
//! a fat byte count. Issue 298 shipped exactly that (a drop-cap
//! overlapping its paragraph, a float leaking across a page break, and
//! stacked "New Zealand…" text-over-text on page 6 of `examples/book`)
//! while `examples` stayed green.
//!
//! [`every_example_passes_overlap_gate`] closes that gap with a
//! dependency-free geometric check over the engine's own per-page
//! [`otisk::page::fragment::Fragment`] display list (no pdfium, no
//! committed golden PNGs). The gate re-derives each example's pages by
//! reproducing the pre-emit half of the render pipeline
//! ([`render_pages`]) and runs two detectors over the fragments:
//!
//! 1. **Glyph/line-box collision (text-over-text).** Glyphs are grouped
//!    into line boxes by baseline (`y` within
//!    [`BASELINE_GROUP_TOL_PT`]); each line box gets a tight vertical
//!    extent `[baseline − ascent, baseline + descent]` derived from the
//!    run's font sizes. Two line boxes on the same page that share x
//!    range and overlap vertically by more than
//!    [`LINE_VERTICAL_OVERLAP_TOL_PT`] (a small leading/descender
//!    allowance) are flagged. The page-6 stacking Issue 298 fixed trips
//!    this; ordinary tight leading and descenders do not.
//! 2. **Image ↔ body-text overlap.** A glyph whose box sits *squarely
//!    inside* a [`Fragment::Image`] / [`Fragment::BackgroundImage`] rect
//!    (intersection area ≥ [`GLYPH_IN_IMAGE_AREA_FRAC`] of the glyph
//!    box, and the glyph's center inside the image) is flagged. A
//!    correctly-wrapped float leaves a clear gutter, so no body glyph's
//!    box lands inside the image; the pre-fix frontispiece
//!    caption-over-image would trip this.
//!
//! Tolerances are deliberately conservative — tuned on the NOW-FIXED
//! gallery (all four book bugs landed: Issues 298/301/302/303) so it
//! PASSES clean while still catching the gross breakage class above.
//! The gate runs inside the existing `examples` surface so a normal
//! `cargo test -p otisk --test examples` catches regressions, and is
//! applied to ALL slugs in [`EXAMPLE_SLUGS`] that produce an
//! `output.pdf`.
//!
//! The detectors themselves are unit-tested with synthetic geometry
//! (see the `overlap_detector_tests` submodule) so a future refactor
//! can't silently defang them: stacked lines and text-painted-over-an-
//! image trip the gate; normal leading, side-by-side columns and a
//! wrapped-float gutter do not.

use std::path::PathBuf;

use otisk::{
    AssetResolver, ColorProfile, Engine, FetchError, FilesystemResolver, InMemoryResolver,
};

/// Common PDF-header prefix every test asserts on. `pdf-writer` emits
/// a 1.7 header regardless of the configured profile / preflight
/// level, so a single constant works for every example.
const PDF_HEADER: &[u8] = b"%PDF-";

/// Every slug rendered by the data-driven walk + the web-ui /
/// committed-`output.pdf` smoke tests. Mirrors the discovery the
/// generic runner does (`crates/otisk/examples/render.rs`), but
/// kept as an explicit list so adding a new example is a deliberate
/// two-line change in this file rather than a silent "discovered new
/// directory" expansion of the test surface.
const EXAMPLE_SLUGS: &[&str] = &[
    "book",
    "brand-brochure",
    "business-card",
    "contract",
    "czech-book",
    "data-table",
    "invoice",
    "letterhead",
    "paper",
    "poster",
    "report-with-notes",
    "vertical-jp",
    "visacka",
];

/// Repo root: `<CARGO_MANIFEST_DIR>/../../`.
fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .map(PathBuf::from)
        .expect("`crates/otisk` lives two levels under the repo root")
}

/// Returns the example directory under `<repo-root>/examples/<slug>/`.
fn example_dir(slug: &str) -> PathBuf {
    repo_root().join("examples").join(slug)
}

/// Read `(html, css)` for the example with the given slug.
fn read_sources(slug: &str) -> (String, String) {
    let dir = example_dir(slug);
    let html = std::fs::read_to_string(dir.join(format!("{slug}.html")))
        .unwrap_or_else(|e| panic!("read {slug}.html: {e}"));
    let css = std::fs::read_to_string(dir.join(format!("{slug}.css")))
        .unwrap_or_else(|e| panic!("read {slug}.css: {e}"));
    (html, css)
}

/// `true` if `pdf` contains the byte substring `needle`.
fn contains(pdf: &[u8], needle: &[u8]) -> bool {
    pdf.windows(needle.len()).any(|w| w == needle)
}

/// Build the same asset resolver the generic runner wires for
/// `<slug>`: a [`FilesystemResolver`] rooted at the example
/// directory, layered with an in-memory pre-load of the bundled
/// `CoatedFOGRA39.icc` when the brochure (the only example that
/// references a non-shipped asset) is rendered.
fn resolver_for(slug: &str) -> Box<dyn AssetResolver> {
    let fs = FilesystemResolver::new(example_dir(slug));
    if slug == "brand-brochure" {
        let mut mem = InMemoryResolver::new();
        mem.add(
            "CoatedFOGRA39.icc",
            otisk::color::IccProfile::fogra39().bytes().to_vec(),
        );
        Box::new(Layered {
            primary: mem,
            fallback: fs,
        })
    } else {
        Box::new(fs)
    }
}

struct Layered {
    primary: InMemoryResolver,
    fallback: FilesystemResolver,
}

impl AssetResolver for Layered {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, FetchError> {
        match self.primary.fetch(url) {
            Ok(b) => Ok(b),
            Err(FetchError::NotFound) => self.fallback.fetch(url),
            Err(e) => Err(e),
        }
    }
}

/// Build the engine the runner builds for `<slug>` — same colour
/// profile, same asset resolver. Brochure → FOGRA39; everything else
/// → engine defaults.
fn engine_for(slug: &str) -> Engine {
    let mut b = Engine::builder().with_asset_resolver(resolver_for(slug));
    if slug == "brand-brochure" {
        b = b.with_color_profile(ColorProfile::Fogra39);
    }
    b.build()
        .unwrap_or_else(|e| panic!("{slug}: engine build: {e}"))
}

// ---------------------------------------------------------------------
// Data-driven walk — every example renders cleanly
// ---------------------------------------------------------------------

/// Every example in [`EXAMPLE_SLUGS`] renders without error,
/// produces a byte stream that starts with the `%PDF-` header,
/// carries the `%%EOF` trailer, and is large enough to prove the
/// body content survived (the lower bound is intentionally
/// generous — visual-regression tests cover the precise pixel
/// shape). This single test replaces the ten near-identical
/// `example_<slug>_renders` arms that shipped with Phases B + C.
#[test]
fn every_example_renders_cleanly() {
    let mut failures: Vec<String> = Vec::new();
    for slug in EXAMPLE_SLUGS {
        let (html, css) = read_sources(slug);
        let engine = engine_for(slug);
        let result = match engine.render(&html, &css) {
            Ok(r) => r,
            Err(e) => {
                failures.push(format!("{slug}: render: {e}"));
                continue;
            }
        };
        if !result.bytes.starts_with(PDF_HEADER) {
            failures.push(format!("{slug}: missing %PDF- header"));
            continue;
        }
        if !contains(&result.bytes, b"%%EOF") {
            failures.push(format!("{slug}: missing %%EOF trailer"));
            continue;
        }
        // 5 KB floor catches the case where the body content
        // silently disappears. Real renders are 29 KB - 1.7 MB.
        if result.bytes.len() < 5_000 {
            failures.push(format!(
                "{slug}: PDF unexpectedly small ({} bytes)",
                result.bytes.len()
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "examples failed:\n  {}",
        failures.join("\n  ")
    );
}

// ---------------------------------------------------------------------
// Feature-specific: brand-brochure declares FOGRA39 PDF/X-4 intent
// ---------------------------------------------------------------------

/// The brochure is the Phase 4 colour-management deliverable; the
/// `/OutputIntent` dictionary it emits is the single most load-bearing
/// surface check in the gallery. Kept as a dedicated arm so a CMYK
/// regression cannot hide behind the generic "renders cleanly" walk.
#[test]
fn example_brand_brochure_declares_fogra39_output_intent() {
    let (html, css) = read_sources("brand-brochure");
    let result = engine_for("brand-brochure")
        .render(&html, &css)
        .expect("brand-brochure renders");
    assert!(
        contains(&result.bytes, b"/S /GTS_PDFX"),
        "brand-brochure: /OutputIntent must declare /S /GTS_PDFX (PDF/X-4)",
    );
    assert!(
        contains(&result.bytes, b"/OutputConditionIdentifier (FOGRA39)"),
        "brand-brochure: /OutputConditionIdentifier must be FOGRA39",
    );
}

// ---------------------------------------------------------------------
// Feature-specific: letterhead emits /TrimBox for the @page bleed
// ---------------------------------------------------------------------

/// The letterhead's `@page { bleed: 3mm; marks: ... }` rule expands
/// the MediaBox beyond the TrimBox, which forces the page-emit pass
/// to write a dedicated `/TrimBox` entry. The other bleed-bearing
/// examples (`business-card`, `poster`) exercise the same code path
/// — the letterhead is the canonical arm we keep dedicated.
#[test]
fn example_letterhead_emits_trimbox_for_bleed() {
    let (html, css) = read_sources("letterhead");
    let result = engine_for("letterhead")
        .render(&html, &css)
        .expect("letterhead renders");
    assert!(
        contains(&result.bytes, b"/TrimBox"),
        "letterhead: @page bleed must emit /TrimBox in the page dict",
    );
    assert!(
        contains(&result.bytes, b"/MediaBox"),
        "letterhead: every PDF page must declare /MediaBox",
    );
}

// ---------------------------------------------------------------------
// Issue 280: invoice letterhead + parties flex content must be present
// ---------------------------------------------------------------------

/// Issue 280 — the invoice's top-level `<header class="letterhead">`
/// and `<section class="parties">` flex bands hold ACME PRESS / FROM
/// / BILL TO content. Pre-fix the engine silently dropped every glyph
/// inside those flex containers because flex items with `width: auto`
/// were measured at zero max-content width and shrank to zero. We
/// pin the user-visible recovery: `pdf-extract` (the same ToUnicode-
/// CMap-aware extractor used in the Phase 4 brochure round-trip)
/// recovers the canonical strings from the rendered PDF.
///
/// The strings cover every flex band:
///   * `.letterhead` (left column / `.brand`): `ACME PRESS`,
///     `Coated paper since 1947`
///   * `.letterhead` (right column / `.meta`): `INV-2026-0042`
///   * `.parties` (left party / FROM): `Acme Press Ltd.`
///   * `.parties` (right party / BILL TO): `Lorem Boutique s.r.o.`
#[test]
fn example_invoice_contains_letterhead_and_parties_text() {
    let (html, css) = read_sources("invoice");
    let result = engine_for("invoice")
        .render(&html, &css)
        .expect("invoice renders");
    let text = pdf_extract::extract_text_from_mem(&result.bytes)
        .expect("invoice: pdf-extract must read the rendered PDF");

    for needle in [
        "ACME PRESS",
        "Coated paper since 1947",
        "INV-2026-0042",
        "Acme Press Ltd.",
        "Lorem Boutique s.r.o.",
    ] {
        assert!(
            text.contains(needle),
            "Issue 280: invoice PDF must contain {needle:?} in the rendered text — flex containers dropped their inline content pre-fix. Extracted text was:\n{text}",
        );
    }
    // Issue 286 — the invoice's `<footer class="footer-band">` is
    // hoisted out of body flow via `position: running(footer)` and
    // re-painted in `@bottom-center` per CSS GCPM 3 §3.2. The
    // footer-specific text (the bank-account row, IBAN reference)
    // appears nowhere else in the document; if the engine drops the
    // running element on the floor (the pre-Issue-286 disposition)
    // these needles disappear from the rendered PDF.
    for footer_needle in ["Bank:", "IBAN", "1234567890/0100"] {
        assert!(
            text.contains(footer_needle),
            "Issue 286: invoice PDF must contain {footer_needle:?} from the .footer-band running element. Extracted text was:\n{text}",
        );
    }
    // Issue 287 — the `<footer class="footer-band">` carrier carries
    // `display: flex; justify-content: space-between` with two
    // `.footer-col` children. Pre-Issue-287 the margin-box paint pass
    // flattened the flex children to inline runs (Issue 286 v1 MVP
    // limitation), collapsing the two columns to one wrapping line.
    // The structural assertion — both `.footer-col` rects sit at the
    // same y at distinct x coordinates, the right one anchored at
    // the slot's right edge — is pinned in
    // `tests/issue_287_flex_running_element_margin_box.rs`; here we
    // assert the textual-side surface (both columns' text survives
    // the render).
}

// ---------------------------------------------------------------------
// Issue 285: invoice parties block must lay out horizontally
// ---------------------------------------------------------------------

/// Issue 285 — the invoice's `<section class="parties">` flex band
/// holds two `<div class="party">` siblings declared `width: 48%`.
/// Pre-fix the engine collapsed every `SizeValue::Percent(_)` to
/// `Dimension::auto()` inside `taffy_bridge::size_value_to_dim`, so
/// taffy saw no definite main-axis size, fell back on cross-axis
/// stretch, and the two parties stacked VERTICALLY at full container
/// width instead of laying out side by side under `justify-content:
/// space-between`.
///
/// Drive the assertion from the engine's own layout pipeline (not the
/// rendered PDF). pdf-extract emits glyphs in PDF stream order, which
/// for a multi-page document with multiple text objects per page does
/// not preserve visual reading order; pdftotext is heavier and not
/// guaranteed to be on every CI runner. The engine's `LayoutTree` is
/// the authoritative source for "did the parties block lay out
/// horizontally?": render → walk box-tree → find the two `.party`
/// blocks → assert they share `y` and sit at distinct `x` coordinates
/// each at ~48 % of the page-content width.
#[test]
fn example_invoice_parties_block_lays_out_horizontally() {
    use otisk::box_tree::build;
    use otisk::dom::{parse_html, NodeKind};
    use otisk::layout::block::layout_with_inline_measure;
    use otisk::layout::inline::{BundledFontProvider, EngineInlineMeasurer};
    use otisk::style::computed::tree::{cascade_with_ua, compute_tree, ComputeOptions};
    use otisk::style::css::parse::parse_stylesheet;

    let (html, css) = read_sources("invoice");

    // Same content-width the engine itself derives for A4 page +
    // 18mm side margins: 595.2756pt − 2 × 18 mm = 595.2756 −
    // 102.0472 ≈ 493.2284pt. Hard-code so the test pins the actual
    // page geometry, not a heuristic.
    let content_width_pt = 595.275_6 - (18.0 * 72.0 / 25.4) * 2.0;

    let doc = parse_html(&html);
    let author = parse_stylesheet(&css);
    let matched = cascade_with_ua(&doc, &author);
    let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
    let arena = build(&doc, &styles);
    let provider = BundledFontProvider::new();
    let mut measurer = EngineInlineMeasurer::new(&arena, &provider);
    let tree = layout_with_inline_measure(&arena, content_width_pt, &mut measurer);

    // Locate the two `<div class="party">` blocks by class attribute.
    let mut parties: Vec<otisk::box_tree::tree::BoxId> = Vec::new();
    for (idx, b) in arena.boxes.iter().enumerate() {
        let dom = match b {
            otisk::box_tree::tree::Box::Block { dom_node, .. }
            | otisk::box_tree::tree::Box::Flex { dom_node, .. } => *dom_node,
            _ => continue,
        };
        let Some(n) = dom else { continue };
        let NodeKind::Element { classes, .. } = &doc.node(n).kind else {
            continue;
        };
        let is_party = classes.iter().any(|c| &**c == "party");
        if is_party {
            parties.push(otisk::box_tree::tree::BoxId(idx as u32));
        }
    }
    assert_eq!(
        parties.len(),
        2,
        "Issue 285: invoice must produce exactly two `.party` blocks (FROM + BILL TO); found {}",
        parties.len()
    );
    let a = tree.boxes[&parties[0]];
    let b = tree.boxes[&parties[1]];

    // Horizontal layout signature:
    //   * both items at the same y (within 1pt)
    //   * each item ~48% × content_width wide (within 2pt)
    //   * the two items sit at distinct x coordinates, one near the
    //     left edge and one near the right
    let expected_w = 0.48 * content_width_pt;
    assert!(
        (a.y - b.y).abs() < 1.0,
        "Issue 285: parties must share y (horizontal layout); got a.y={} b.y={}",
        a.y,
        b.y
    );
    assert!(
        (a.w - expected_w).abs() < 2.0,
        "Issue 285: first party `width: 48%` must resolve to ≈{expected_w}pt; got {}",
        a.w
    );
    assert!(
        (b.w - expected_w).abs() < 2.0,
        "Issue 285: second party `width: 48%` must resolve to ≈{expected_w}pt; got {}",
        b.w
    );
    assert!(
        (b.x - a.x).abs() > 1.0,
        "Issue 285: parties must sit at distinct x coordinates (horizontal layout); got a.x={} b.x={}",
        a.x,
        b.x
    );
    // `justify-content: space-between` anchors the first item at
    // x = 0 and the last at x = content_width - w. Order in the
    // arena follows document order (FROM first, BILL TO second).
    let (left, right) = if a.x < b.x { (a, b) } else { (b, a) };
    assert!(
        left.x.abs() < 1.0,
        "Issue 285: first party must anchor at left edge under space-between; got x={}",
        left.x
    );
    assert!(
        (right.x + right.w - content_width_pt).abs() < 1.0,
        "Issue 285: second party must anchor at right edge under space-between; got x+w={}",
        right.x + right.w
    );
}

// ---------------------------------------------------------------------
// Web-ui preset extension (Phase C, file-only smoke)
// ---------------------------------------------------------------------

/// The Phase C extension to `examples/web-ui/` ships preset bundles
/// the browser-side console can switch between (invoice / brochure /
/// paper / letterhead / vertical-jp / business-card / data-table /
/// contract / poster / report-with-notes). The Rust side does not
/// drive the browser — this test is intentionally a file-existence
/// smoke check so future re-orgs cannot silently drop the preset
/// directory from the bundle.
#[test]
fn web_ui_preset_extension_files_exist() {
    let web_ui = example_dir("web-ui");
    assert!(
        web_ui.exists(),
        "web-ui: examples/web-ui/ must exist (Phase B prerequisite)",
    );
    for file in ["index.html", "app.js", "styles.css", "README.md"] {
        let p = web_ui.join(file);
        assert!(p.exists(), "web-ui: examples/web-ui/{file} must exist",);
    }
    let presets_dir = web_ui.join("presets");
    assert!(
        presets_dir.exists() && presets_dir.is_dir(),
        "web-ui: examples/web-ui/presets/ must exist (Phase C extension)",
    );
    let manifest = presets_dir.join("manifest.json");
    assert!(
        manifest.exists(),
        "web-ui: examples/web-ui/presets/manifest.json must list the available presets",
    );
    for slug in EXAMPLE_SLUGS {
        let html = presets_dir.join(format!("{slug}.html"));
        let css = presets_dir.join(format!("{slug}.css"));
        assert!(
            html.exists(),
            "web-ui: examples/web-ui/presets/{slug}.html must exist (preset payload)",
        );
        assert!(
            css.exists(),
            "web-ui: examples/web-ui/presets/{slug}.css must exist (preset payload)",
        );
    }
}

// ---------------------------------------------------------------------
// Cross-cutting — committed `output.pdf` files exist
// ---------------------------------------------------------------------

/// Every example ships a committed `output.pdf` next to its source.
/// This test catches the case where a future re-org accidentally
/// removes one of the artefacts (the generic runner regenerates it
/// from source via `cargo example <slug>`, but the
/// committed artefact is what readers see when they browse the repo).
///
/// `examples/web-ui/` is intentionally excluded — it is a static
/// browser bundle, not a renderable example, so it has no committed
/// `output.pdf` to assert on. `examples/_template/` is excluded for
/// the same reason: it is pattern documentation, not a runnable
/// example.
#[test]
fn every_example_ships_a_committed_output_pdf() {
    for slug in EXAMPLE_SLUGS {
        let pdf = example_dir(slug).join("output.pdf");
        assert!(
            pdf.exists(),
            "{slug}: examples/{slug}/output.pdf must be committed alongside the source",
        );
        let bytes = std::fs::read(&pdf).unwrap_or_else(|e| panic!("read {slug} output.pdf: {e}"));
        assert!(
            bytes.starts_with(PDF_HEADER),
            "{slug}: committed output.pdf must be a valid PDF (missing %PDF- header)",
        );
    }
}

/// Issue 346 — no committed `output.pdf` may carry a `beginbfchar`
/// or `beginbfrange` block exceeding the Adobe CMap spec's 100-entry
/// cap (referenced by PDF 32000-1 §9.10.3). Pre-fix, `examples/book`
/// shipped a single 101-entry block and `examples/czech-book` a
/// 128-entry block; the emitter now chunks at 100
/// (`build_to_unicode_cmap` in `otisk-pdf`), and this gate keeps the
/// committed artefacts honest — the worst-case examples (book,
/// czech-book) are exactly the ones whose subsets exceed 100 glyphs.
///
/// The walk inflates every FlateDecode stream with `miniz_oxide`
/// (the ToUnicode CMaps are always Flate-compressed by the emitter)
/// and parses each `{n} beginbfchar` / `{n} beginbfrange` block
/// header it finds.
#[test]
fn every_committed_output_pdf_chunks_bfchar_blocks_at_100() {
    for slug in EXAMPLE_SLUGS {
        let pdf = example_dir(slug).join("output.pdf");
        let bytes = std::fs::read(&pdf).unwrap_or_else(|e| panic!("read {slug} output.pdf: {e}"));
        let mut saw_cmap = false;
        let mut i = 0;
        while i + 7 < bytes.len() {
            if &bytes[i..i + 7] == b"stream\n" {
                let start = i + 7;
                let mut j = start;
                while j + 10 <= bytes.len() && &bytes[j..j + 10] != b"\nendstream" {
                    j += 1;
                }
                if j + 10 > bytes.len() {
                    break;
                }
                if let Ok(out) = miniz_oxide::inflate::decompress_to_vec_zlib(&bytes[start..j]) {
                    let text = String::from_utf8_lossy(&out);
                    if text.contains("begincmap") {
                        saw_cmap = true;
                        for line in text.lines() {
                            let count = line
                                .strip_suffix(" beginbfchar")
                                .or_else(|| line.strip_suffix(" beginbfrange"));
                            if let Some(count) = count {
                                let n: usize = count.parse().unwrap_or_else(|e| {
                                    panic!("{slug}: bfchar/bfrange count {count:?} parses: {e}")
                                });
                                assert!(
                                    n <= 100,
                                    "{slug}: committed output.pdf has a {n}-entry \
                                     bfchar/bfrange block — the CMap spec caps blocks \
                                     at 100 entries; regenerate via `cargo example {slug}`",
                                );
                            }
                        }
                    }
                }
                i = j + 10;
            } else {
                i += 1;
            }
        }
        assert!(
            saw_cmap,
            "{slug}: committed output.pdf must embed at least one CMap stream",
        );
    }
}

/// Every example also ships a `chrome.pdf` next to `output.pdf` —
/// the Chrome `--headless --print-to-pdf` reference for visual
/// comparison. Maintainers regenerate it via
/// `xtask/regen-example-chrome.sh <slug>` (or `--all`) when an
/// example's HTML / CSS changes meaningfully. Chrome's print path
/// is an imperfect oracle (no CMYK pipeline, partial `@page`
/// support across multi-page documents) but it's the only
/// always-available cross-renderer baseline.
#[test]
fn every_example_ships_a_committed_chrome_pdf() {
    for slug in EXAMPLE_SLUGS {
        let pdf = example_dir(slug).join("chrome.pdf");
        assert!(
            pdf.exists(),
            "{slug}: examples/{slug}/chrome.pdf must be committed alongside output.pdf — \
             regenerate via `xtask/regen-example-chrome.sh {slug}`",
        );
        let bytes = std::fs::read(&pdf).unwrap_or_else(|e| panic!("read {slug} chrome.pdf: {e}"));
        assert!(
            bytes.starts_with(PDF_HEADER),
            "{slug}: committed chrome.pdf must be a valid PDF (missing %PDF- header)",
        );
    }
}

// ---------------------------------------------------------------------
// Discovery parity: the generic runner walks the same slug set
// ---------------------------------------------------------------------

/// Discoverable example directories under `examples/` match the
/// [`EXAMPLE_SLUGS`] list this test file declares. Catches the case
/// where someone drops a new example directory in without adding the
/// matching entry here — the data-driven walk above would otherwise
/// silently skip it.
#[test]
fn discovery_matches_declared_slug_list() {
    let examples_root = repo_root().join("examples");
    let mut found: Vec<String> = Vec::new();
    for entry in std::fs::read_dir(&examples_root).expect("read examples/") {
        let entry = entry.expect("dir entry");
        if !entry.file_type().expect("file type").is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        // Same exclusion set the generic runner uses.
        if matches!(name.as_str(), "_template" | "web-ui") {
            continue;
        }
        // Only count dirs that actually carry a runnable example.
        if entry.path().join(format!("{name}.html")).is_file() {
            found.push(name);
        }
    }
    found.sort();
    let mut expected: Vec<String> = EXAMPLE_SLUGS.iter().map(|s| s.to_string()).collect();
    expected.sort();
    assert_eq!(
        found, expected,
        "examples/ directory walk diverged from EXAMPLE_SLUGS — update both lists together"
    );
}

// =====================================================================
// Issue 299 — geometric visual-overlap gate
// =====================================================================
//
// See the module-level docstring for the rationale + the two
// detectors. The code below has three layers:
//
//   * `render_pages` — reproduce the pre-emit half of the render
//     pipeline (parse → cascade → box-tree → multi-page layout) so the
//     test can inspect the per-page `Fragment` display list. The full
//     `Engine::render` only hands back PDF bytes; the `page` /
//     `box_tree` / `layout` modules it walks are all `pub`, so the
//     gate re-derives the same `Vec<Page>` the emit pass consumes.
//   * `Box2D` + the two detectors (`text_over_text_collisions`,
//     `glyph_in_image_collisions`) — pure geometry over a flat
//     `Fragment` slice; unit-tested below with synthetic inputs.
//   * `every_example_passes_overlap_gate` — runs both detectors over
//     every slug and asserts a clean gallery.

use otisk::page::fragment::Fragment;

/// Baseline-grouping tolerance (points). Glyphs whose page-relative
/// baseline `y` falls within this window are treated as one line box.
/// Sized to absorb sub-/super-script jitter and rounding without
/// merging genuinely distinct lines (body leading in the gallery is
/// ≥ ~13pt).
const BASELINE_GROUP_TOL_PT: f32 = 2.0;

/// Allowed vertical overlap between two distinct line boxes (points)
/// before it counts as text-over-text. Generous enough that a
/// descender from one line dipping into the next line's ascent box, or
/// tight negative leading, never trips; far below the gross
/// whole-line-on-line stacking (Issue 298 page 6 overlapped by a full
/// line height).
const LINE_VERTICAL_OVERLAP_TOL_PT: f32 = 3.0;

/// Minimum horizontal overlap (points) two line boxes must share
/// before their vertical overlap is even considered. Two columns side
/// by side, or a folio in the margin vs. body text, share little/no x
/// range and must not be flagged.
const LINE_HORIZONTAL_MIN_OVERLAP_PT: f32 = 4.0;

/// Fraction of a glyph's own box that must lie inside an image rect
/// before the glyph counts as "painted over the image". A correctly
/// wrapped float leaves a gutter so this is ~0 for body text; a
/// caption sitting squarely on the image is ~1.0.
const GLYPH_IN_IMAGE_AREA_FRAC: f32 = 0.6;

/// How far inside an image rect (points, all four edges) a glyph's
/// center must sit before it counts as "painted over the image". A
/// float whose wrap gutter rounds to a near-zero clearance can leave a
/// glyph clipping the image edge by a fraction of a point (book page 4:
/// two body glyphs tuck ~3pt under a fig-left float's edge); a caption
/// or paragraph genuinely painted ON the image sits many points
/// inside. The inset draws that line conservatively so edge-tuck does
/// not false-positive while squarely-inside text still trips.
const IMAGE_EDGE_INSET_PT: f32 = 6.0;

/// Ascent as a fraction of font size, and descent as a fraction of
/// font size — coarse metrics used to give each glyph/line a vertical
/// box without re-reading font tables. Intentionally tight (sum < 1.0)
/// so adjacent single-spaced lines don't overlap by construction; the
/// real failures stack lines by a full line height.
const ASCENT_FRAC: f32 = 0.62;
const DESCENT_FRAC: f32 = 0.18;

/// An axis-aligned box in page-relative engine coordinates
/// (points, +y down, origin top-left). Mirrors the fragment
/// coordinate system documented on `otisk::page::fragment`.
#[derive(Clone, Copy, Debug)]
struct Box2D {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl Box2D {
    fn right(&self) -> f32 {
        self.x + self.w
    }
    fn bottom(&self) -> f32 {
        self.y + self.h
    }
    fn area(&self) -> f32 {
        (self.w.max(0.0)) * (self.h.max(0.0))
    }
    fn center(&self) -> (f32, f32) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }
    /// Overlap length on the x axis (0 when disjoint).
    fn x_overlap(&self, o: &Box2D) -> f32 {
        (self.right().min(o.right()) - self.x.max(o.x)).max(0.0)
    }
    /// Overlap length on the y axis (0 when disjoint).
    fn y_overlap(&self, o: &Box2D) -> f32 {
        (self.bottom().min(o.bottom()) - self.y.max(o.y)).max(0.0)
    }
    fn intersection_area(&self, o: &Box2D) -> f32 {
        self.x_overlap(o) * self.y_overlap(o)
    }
    fn contains_point(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.right() && py >= self.y && py <= self.bottom()
    }
}

/// One placed glyph reduced to the geometry the detectors need.
#[derive(Clone, Copy, Debug)]
struct GlyphBox {
    /// Pen X (left edge of the glyph's advance).
    x: f32,
    /// Baseline Y (page-relative).
    baseline: f32,
    advance: f32,
    font_size: f32,
}

impl GlyphBox {
    /// Tight box around the glyph: advance width × (ascent+descent)
    /// fraction of font size, anchored on the baseline.
    fn box2d(&self) -> Box2D {
        let ascent = self.font_size * ASCENT_FRAC;
        let descent = self.font_size * DESCENT_FRAC;
        Box2D {
            x: self.x,
            y: self.baseline - ascent,
            // Zero-advance glyphs (combining marks) still get a sliver
            // so the box is non-degenerate for the area test.
            w: self.advance.max(0.5),
            h: ascent + descent,
        }
    }
}

/// A line box: the union x-range of a baseline-grouped glyph run plus
/// its baseline and the max font size on the line (drives the extent).
#[derive(Clone, Copy, Debug)]
struct LineBox {
    x: f32,
    right: f32,
    baseline: f32,
    max_font_size: f32,
}

impl LineBox {
    fn box2d(&self) -> Box2D {
        let ascent = self.max_font_size * ASCENT_FRAC;
        let descent = self.max_font_size * DESCENT_FRAC;
        Box2D {
            x: self.x,
            y: self.baseline - ascent,
            w: (self.right - self.x).max(0.5),
            h: ascent + descent,
        }
    }
}

/// Pull every placed glyph out of a page's flat fragment list as a
/// [`GlyphBox`] in baseline-anchored form.
///
/// `PlacedGlyph::y` is **not** the glyph's baseline — per
/// `crate::pdf::content` (`pdf_baseline_y = page.height − (engine_y +
/// ascent_pt)`), it is the line-top-relative engine y, and the true
/// baseline lives `ascent_pt` below it. For mixed-font lines the inline
/// pass bakes a per-glyph `y_offset_pt` into that `y` so every glyph on
/// one visual line shares a single baseline (`y_top + max_ascent`). We
/// reconstruct that baseline here as `y + ascent` (using the
/// [`ASCENT_FRAC`] proxy for the font's real ascent ratio — every
/// gallery face is Noto Sans, so the ratio is effectively constant).
/// Anchoring on the baseline is what lets an inline `<code>` run at a
/// smaller font size group onto the SAME line as the surrounding body
/// text instead of registering as a phantom second line a few points
/// off (which would false-positive the text-over-text detector).
fn page_glyph_boxes(fragments: &[Fragment]) -> Vec<GlyphBox> {
    fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) => Some(GlyphBox {
                x: g.x,
                baseline: g.y + g.glyph.font_size_pt * ASCENT_FRAC,
                advance: g.glyph.advance,
                font_size: g.glyph.font_size_pt,
            }),
            _ => None,
        })
        .collect()
}

/// Group glyphs into line boxes by baseline. Glyphs whose baseline is
/// within [`BASELINE_GROUP_TOL_PT`] of an existing group's baseline
/// join it; the group's x-range and max font size grow to cover them.
/// Returns one [`LineBox`] per distinct baseline cluster.
fn group_into_lines(glyphs: &[GlyphBox]) -> Vec<LineBox> {
    let mut lines: Vec<LineBox> = Vec::new();
    for g in glyphs {
        let gb = g.box2d();
        let slot = lines
            .iter_mut()
            .find(|l| (l.baseline - g.baseline).abs() <= BASELINE_GROUP_TOL_PT);
        match slot {
            Some(l) => {
                l.x = l.x.min(gb.x);
                l.right = l.right.max(gb.right());
                l.max_font_size = l.max_font_size.max(g.font_size);
            }
            None => lines.push(LineBox {
                x: gb.x,
                right: gb.right(),
                baseline: g.baseline,
                max_font_size: g.font_size,
            }),
        }
    }
    lines
}

/// Detector 1 — text-over-text. Returns a human-readable description
/// for every pair of distinct line boxes that share an x range and
/// overlap vertically beyond [`LINE_VERTICAL_OVERLAP_TOL_PT`].
fn text_over_text_collisions(fragments: &[Fragment]) -> Vec<String> {
    text_over_text_in_glyphs(&page_glyph_boxes(fragments))
}

/// Inner detector over an already-extracted glyph slice. Split out so
/// the self-tests can drive it with synthetic [`GlyphBox`]es without
/// having to construct the heavy `GlyphFragment` struct.
fn text_over_text_in_glyphs(glyphs: &[GlyphBox]) -> Vec<String> {
    let lines = group_into_lines(glyphs);
    let mut hits = Vec::new();
    for i in 0..lines.len() {
        for j in (i + 1)..lines.len() {
            let a = lines[i].box2d();
            let b = lines[j].box2d();
            if a.x_overlap(&b) < LINE_HORIZONTAL_MIN_OVERLAP_PT {
                continue;
            }
            let v = a.y_overlap(&b);
            if v > LINE_VERTICAL_OVERLAP_TOL_PT {
                hits.push(format!(
                    "text-over-text: line baseline y={:.1} overlaps line baseline y={:.1} by {:.1}pt (x∈[{:.1},{:.1}] vs [{:.1},{:.1}])",
                    lines[i].baseline, lines[j].baseline, v, a.x, a.right(), b.x, b.right()
                ));
            }
        }
    }
    hits
}

/// Collect every image / background-image destination rect on a page.
fn page_image_boxes(fragments: &[Fragment]) -> Vec<Box2D> {
    fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Image(im) => Some(Box2D {
                x: im.x,
                y: im.y,
                w: im.w,
                h: im.h,
            }),
            // Background images paint inside their box's clip rect; the
            // clip rect is the body region the image occupies, which is
            // what body text must not be painted on top of.
            Fragment::BackgroundImage(bg) => Some(Box2D {
                x: bg.clip_x,
                y: bg.clip_y,
                w: bg.clip_w,
                h: bg.clip_h,
            }),
            _ => None,
        })
        .collect()
}

/// Detector 2 — glyph squarely inside an image. Flags glyphs whose box
/// center sits inside an image rect AND whose box overlaps the image
/// by at least [`GLYPH_IN_IMAGE_AREA_FRAC`] of the glyph's own area. A
/// wrapped float leaves a gutter so body glyphs never satisfy both.
fn glyph_in_image_collisions(fragments: &[Fragment]) -> Vec<String> {
    glyph_in_image_in_geometry(&page_glyph_boxes(fragments), &page_image_boxes(fragments))
}

/// Inner detector over already-extracted glyph + image geometry. Split
/// out for the self-tests (see [`text_over_text_in_glyphs`]).
fn glyph_in_image_in_geometry(glyphs: &[GlyphBox], images: &[Box2D]) -> Vec<String> {
    let mut hits = Vec::new();
    for g in glyphs {
        let gb = g.box2d();
        let (cx, cy) = gb.center();
        let area = gb.area();
        if area <= 0.0 {
            continue;
        }
        for img in images {
            // Center must sit inside the image *inset* from its edges
            // (so an edge-tuck from a tight float gutter is ignored),
            // AND the glyph box must overlap the full image rect by a
            // substantial fraction of its own area.
            let inner = Box2D {
                x: img.x + IMAGE_EDGE_INSET_PT,
                y: img.y + IMAGE_EDGE_INSET_PT,
                w: (img.w - 2.0 * IMAGE_EDGE_INSET_PT).max(0.0),
                h: (img.h - 2.0 * IMAGE_EDGE_INSET_PT).max(0.0),
            };
            if inner.contains_point(cx, cy)
                && gb.intersection_area(img) / area >= GLYPH_IN_IMAGE_AREA_FRAC
            {
                hits.push(format!(
                    "glyph-in-image: glyph at ({:.1},{:.1}) sits inside image rect ({:.1},{:.1} {:.1}×{:.1})",
                    gb.x, gb.y, img.x, img.y, img.w, img.h
                ));
                break;
            }
        }
    }
    hits
}

/// Reproduce the pre-emit half of the render pipeline for `slug` and
/// return its per-page fragment lists.
///
/// This mirrors `crate::pipeline::render` up to (but not including) the
/// PDF emit pass — parse, cascade, box-tree build (with the same asset
/// resolver the gallery runner wires), then the multi-page page-flow
/// loop via the public `page::layout_document_with_links`. It honours
/// the `@page { size; margin }` precedence stack (builder explicit >
/// `@page` > default) the pipeline applies, which the gallery examples
/// rely on (book = facing pages, letterhead/poster = custom sizes).
///
/// The margin-box / per-page-geometry passes that run *after* this in
/// the pipeline paint running headers / folios / footers; they do not
/// move body glyphs or images, so omitting them does not affect the
/// body-overlap detectors. Footnotes, classic floats and endnotes ARE
/// threaded through (they're body content and exactly the surfaces
/// Issue 298 broke).
fn render_pages(slug: &str) -> Vec<Vec<Fragment>> {
    use otisk::box_tree::build_with_resolver_pseudos_and_fonts;
    use otisk::color::IccProfileRegistry;
    use otisk::color_bridge::{build_color_profile_registry, build_spot_color_registry};
    use otisk::dom::parse_html;
    use otisk::page::assemble::layout_document_with_links;
    use otisk::page::{Margins, Orientation, PageSize};
    use otisk::style::computed::counters::resolve_counters;
    use otisk::style::computed::tree::{cascade_with_ua_pseudos, compute_tree, ComputeOptions};
    use otisk::style::css::parse::parse_stylesheet_with_resolver;
    use otisk::text::{FontCache, FontCacheProvider};

    let (html, css) = read_sources(slug);
    let resolver = resolver_for(slug);
    let resolver = resolver.as_ref();

    // Step 1-2 — parse HTML + CSS (with @import resolution).
    // Issue 344 — run the Issue 329 TOC normalization so the gate sees
    // the generated `.otisk-toc-entry` rows (and their substituted
    // folios, below) for the czech-book example, mirroring
    // `pipeline::render`.
    let mut document = parse_html(&html);
    otisk::dom::generate_toc(&mut document);
    let stylesheet = parse_stylesheet_with_resolver(&css, Some(resolver));

    // Step 3 — fonts.
    let (font_cache, _errs) = FontCache::build_from_stylesheet(&stylesheet, resolver);
    let font_provider = FontCacheProvider::new(&font_cache);

    // Step 4c — @page geometry precedence. No builder override in the
    // gallery (the runner only sets a colour profile), so this reduces
    // to "bare @page value if present, else engine default". Issue 415
    // — the bare bucket folds per declaration (mirrors `pipeline.rs`).
    let (css_size, css_orientation, css_margins) =
        otisk::style::css::fold_bare_page_geometry(&stylesheet.page_rules);
    let page_size = css_size.unwrap_or(PageSize::A4);
    let orientation = css_orientation.unwrap_or(Orientation::Portrait);
    let margins = css_margins.unwrap_or(Margins::DEFAULT);

    let (page_w, page_h) = page_size.dimensions_for_orientation(orientation);
    let oriented = match orientation {
        Orientation::Portrait => page_size,
        Orientation::Landscape => PageSize::custom(page_w, page_h),
    };

    // Step 4-5 — cascade + computed styles (with ICC / spot registries
    // so colour-managed examples like brand-brochure compute cleanly).
    let (matched, pseudo_matched) = cascade_with_ua_pseudos(&document, &stylesheet);
    // Issue 414 — the gallery examples ship valid profiles; load
    // failures are surfaced as W0030 diagnostics by the real pipeline,
    // not by this pre-emit reproduction.
    let icc = IccProfileRegistry::new(build_color_profile_registry(&stylesheet, resolver).0);
    let spot = build_spot_color_registry(&stylesheet, &icc);
    let (style_map, mut pseudo_style_map) = compute_tree(
        &document,
        &matched,
        &ComputeOptions {
            pseudo_matched: Some(&pseudo_matched),
            icc_registry: Some(&icc),
            spot_registry: Some(&spot),
        },
    );
    resolve_counters(&document, &style_map, &mut pseudo_style_map);

    // Step 6 — box tree (with resolver for <img> + pseudos + fonts).
    // Issue 344 — `max_pages` mirrors the page-flow loop's cap below so
    // the target-counter folio placeholder reserves honest width.
    let build = build_with_resolver_pseudos_and_fonts(
        &document,
        &style_map,
        &pseudo_style_map,
        resolver,
        &font_cache,
        100,
        None,
    );

    // Step 7 — multi-page page-flow loop. Footnotes / floats / endnotes
    // threaded through; max_pages generous so nothing truncates.
    let mut doc = layout_document_with_links(
        &build.arena,
        oriented,
        margins,
        &font_provider,
        100,
        &build.link_targets,
        &build.element_ids,
        &build.heading_outline,
        &build.footnotes,
        &build.endnotes,
        &build.floats,
        &stylesheet.page_rules,
        stylesheet.endnotes_at_rule.as_ref(),
        false, // Issue 351 — smart-quotes off for the overlap gate
        false, // Issue 352 — smart-dashes off for the overlap gate
        false, // Issue 354 — smart-numbers off for the overlap gate
    );

    // Issue 344 — resolve target-counter folios so the overlap gate
    // sees the SUBSTITUTED TOC geometry (the czech-book folio column),
    // not the build-time placeholder digits. The dangling-id list is
    // irrelevant to overlap detection.
    let _dangling = otisk::page::substitute_target_counters(&mut doc, &font_provider);

    doc.pages.into_iter().map(|p| p.fragments).collect()
}

/// Issue 299 — the geometric visual-overlap gate. Every slug in
/// [`EXAMPLE_SLUGS`] is re-rendered to its per-page fragment list and
/// run through both detectors; any collision on any page fails the
/// test with the offending coordinates. This is the cheap,
/// dependency-free guard that would have caught the Issue 298 book
/// breakage (drop-cap-over-paragraph, stacked page-6 text, float
/// painted over text) that shipped green.
#[test]
fn every_example_passes_overlap_gate() {
    let mut failures: Vec<String> = Vec::new();
    for slug in EXAMPLE_SLUGS {
        let pages = render_pages(slug);
        for (pi, frags) in pages.iter().enumerate() {
            for hit in text_over_text_collisions(frags) {
                failures.push(format!("{slug} page {}: {hit}", pi + 1));
            }
            for hit in glyph_in_image_collisions(frags) {
                failures.push(format!("{slug} page {}: {hit}", pi + 1));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "Issue 299 overlap gate: {} collision(s) on the gallery:\n  {}",
        failures.len(),
        failures.join("\n  ")
    );
}

// ---------------------------------------------------------------------
// Issue 299 — detector self-tests (synthetic fragment lists)
// ---------------------------------------------------------------------

#[cfg(test)]
mod overlap_detector_tests {
    use super::{glyph_in_image_in_geometry, text_over_text_in_glyphs, Box2D, GlyphBox};

    /// A run of `n` glyphs along one baseline starting at pen `x0`.
    fn line(x0: f32, baseline: f32, n: usize, font_size: f32) -> Vec<GlyphBox> {
        let adv = font_size * 0.5;
        (0..n)
            .map(|i| GlyphBox {
                x: x0 + i as f32 * adv,
                baseline,
                advance: adv,
                font_size,
            })
            .collect()
    }

    /// Two text lines stacked nearly on top of each other (baselines a
    /// few points apart so their boxes overlap by most of a line height,
    /// sharing the same x range) — the page-6 "New Zealand…" stacking
    /// shape Issue 298 fixed. The detector MUST flag it.
    #[test]
    fn detector_flags_two_lines_same_baseline() {
        let mut glyphs = line(72.0, 200.0, 8, 12.0);
        // Second line only 5pt below the first: at 12pt the line boxes
        // (~9.6pt tall) overlap by ~4.6pt, well past the 3pt tolerance.
        glyphs.extend(line(72.0, 205.0, 8, 12.0));
        let hits = text_over_text_in_glyphs(&glyphs);
        assert!(
            !hits.is_empty(),
            "two lines stacked 5pt apart (boxes overlap a full line) must be flagged; got none"
        );
    }

    /// Normal single-spaced body text (lines a full leading apart) must
    /// NOT be flagged — guards against a false-positive that would make
    /// the whole gallery red.
    #[test]
    fn detector_ignores_normal_leading() {
        let mut glyphs = line(72.0, 200.0, 8, 12.0);
        // 12pt text at 15pt leading — adjacent lines, no gross overlap.
        glyphs.extend(line(72.0, 215.0, 8, 12.0));
        glyphs.extend(line(72.0, 230.0, 8, 12.0));
        let hits = text_over_text_in_glyphs(&glyphs);
        assert!(
            hits.is_empty(),
            "normal single-spaced leading must not trip the gate; got {hits:?}"
        );
    }

    /// Two text columns side by side at the same baselines (no shared x
    /// range) must NOT be flagged — multi-column body / a folio in the
    /// margin must survive.
    #[test]
    fn detector_ignores_side_by_side_columns() {
        let mut glyphs = line(72.0, 200.0, 8, 12.0); // left column
        glyphs.extend(line(320.0, 200.0, 8, 12.0)); // right column, same baseline
        let hits = text_over_text_in_glyphs(&glyphs);
        assert!(
            hits.is_empty(),
            "side-by-side columns sharing a baseline but no x range must not be flagged; got {hits:?}"
        );
    }

    /// A correctly-wrapped float: an image rect with body text laid out
    /// in a clear gutter beside it (no glyph box inside the image).
    /// Must NOT be flagged.
    #[test]
    fn detector_ignores_wrapped_float_gutter() {
        let image = Box2D {
            x: 72.0,
            y: 100.0,
            w: 120.0,
            h: 120.0,
        };
        // Body text starts to the RIGHT of the image (x ≥ 200 > 192 =
        // image right edge) — the gutter a wrapped float leaves.
        let mut glyphs = Vec::new();
        for ln in 0..6 {
            glyphs.extend(line(200.0, 110.0 + ln as f32 * 15.0, 10, 11.0));
        }
        let hits = glyph_in_image_in_geometry(&glyphs, &[image]);
        assert!(
            hits.is_empty(),
            "text in the gutter beside a wrapped float must not be flagged; got {hits:?}"
        );
    }

    /// A caption / paragraph painted squarely ON TOP of an image (the
    /// pre-fix frontispiece bug) — every glyph center sits inside the
    /// image rect. Must be flagged.
    #[test]
    fn detector_flags_text_painted_over_image() {
        let image = Box2D {
            x: 72.0,
            y: 100.0,
            w: 200.0,
            h: 200.0,
        };
        let mut glyphs = Vec::new();
        for ln in 0..4 {
            glyphs.extend(line(90.0, 140.0 + ln as f32 * 15.0, 12, 11.0));
        }
        let hits = glyph_in_image_in_geometry(&glyphs, &[image]);
        assert!(
            !hits.is_empty(),
            "text painted inside an image rect must be flagged; got none"
        );
    }
}

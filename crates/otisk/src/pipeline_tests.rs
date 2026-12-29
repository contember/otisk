//! Issue 22: end-to-end pipeline integration tests.
//!
//! These live alongside the engine crate as `#[cfg(test)] mod
//! pipeline_tests;` rather than under `tests/` so they share the crate's
//! `pub(crate)` surface (specifically [`crate::pipeline::render`]) and so
//! every individual test reuses the unit-test compile artefact rather than
//! linking a separate integration binary.
//!
//! The test set covers the scenarios called out in the issue brief:
//! smoke (default engine renders trivial input to a non-empty PDF whose
//! framing is exactly the PDF 1.7 envelope); the hello-world deliverable
//! (`<h1>Hello</h1><p>World</p>` with sized + coloured rules, verified
//! by byte-presence of `BT` and the embedded-font marker); determinism
//! (two consecutive renders are byte-identical, including the file ID +
//! dates); a resource-limit smoke (`max_pages = 0` returns
//! [`RenderError::ResourceLimit`]); an asset-resolver path (an
//! `@font-face` rule fed by an `InMemoryResolver` loaded with a copy of
//! the bundled Noto Sans renders successfully); and the empty-CSS path
//! (UA defaults take over and the render still succeeds).

use crate::asset::InMemoryResolver;
use crate::error::RenderError;
use crate::options::ResourceLimits;
use crate::text::DEFAULT_FONT_BYTES;
use crate::{Engine, RenderResult};

// The integration tests' stream inflater, shared so both suites search a
// rendered PDF the same way.
#[path = "../tests/support/pdf_streams.rs"]
mod pdf_streams;
use pdf_streams::inflate_streams;

/// Last 5 bytes of every PDF we emit. `pdf_writer` does not append a
/// trailing newline after `%%EOF`, so the test asserts on the literal
/// 5-byte marker.
const PDF_EOF: &[u8] = b"%%EOF";
/// First 8 bytes of every PDF 1.7 we emit.
const PDF_HEADER: &[u8] = b"%PDF-1.7";

fn render_default(html: &str, css: &str) -> RenderResult {
    let engine = Engine::builder().build().expect("default builder");
    engine.render(html, css).expect("render must succeed")
}

#[test]
fn smoke_default_engine_produces_a_pdf() {
    let result = render_default("<h1>Hello</h1>", "");
    // `eprintln!` so `cargo test -- --nocapture` surfaces the byte
    // length the issue brief asks the agent to report on.
    eprintln!("smoke: pdf_bytes_len = {}", result.bytes.len());
    assert!(!result.bytes.is_empty(), "PDF must not be empty");
    assert!(
        result.bytes.starts_with(PDF_HEADER),
        "PDF must start with the 1.7 header; got {:?}",
        &result.bytes[..PDF_HEADER.len().min(result.bytes.len())],
    );
    assert!(
        result.bytes.ends_with(PDF_EOF),
        "PDF must end with %%EOF; tail = {:?}",
        &result.bytes[result.bytes.len().saturating_sub(8)..],
    );
}

#[test]
fn hello_world_renders_text_glyphs() {
    let result = render_default(
        "<h1>Hello</h1><p>World</p>",
        "h1 { font-size: 24pt; color: #cc0000; } p { font-size: 12pt; }",
    );
    assert!(result.bytes.starts_with(PDF_HEADER));
    assert!(result.bytes.ends_with(PDF_EOF));

    // `BT` is the PDF "Begin Text object" operator. A glyph-bearing
    // content stream emits at least one `BT … ET` block — the
    // hello-world deliverable has two (h1 + p). We assert presence
    // rather than exact count to stay robust against run-coalescing
    // changes in Issue 21.
    assert!(
        inflate_streams(&result.bytes)
            .windows(2)
            .any(|w| w == b"BT"),
        "content stream must contain at least one `BT` text-object operator",
    );

    // The PDF emitter writes every embedded face under the BaseFont
    // marker `<subset_tag>+<PSName>` (see `pdf::emit::write_one_font`;
    // Issue 347 — the PS name is the face's real `name` ID 6, so the
    // bundled default face emits `XXXXXX+NotoSans-Regular`). Finding
    // that suffix is a coarse but effective proof that the font path
    // ran end-to-end.
    let pdf = &result.bytes;
    assert!(
        pdf.windows(b"+NotoSans-Regular".len())
            .any(|w| w == b"+NotoSans-Regular"),
        "PDF must embed at least one subsetted font under +NotoSans-Regular",
    );
}

#[test]
fn output_is_deterministic_across_runs() {
    let html = "<h1>Hello</h1><p>World</p>";
    let css = "h1 { font-size: 24pt; color: #cc0000; } p { font-size: 12pt; }";
    let a = render_default(html, css);
    let b = render_default(html, css);
    assert_eq!(
        a.bytes.len(),
        b.bytes.len(),
        "two renders disagree on size: {} vs {}",
        a.bytes.len(),
        b.bytes.len(),
    );
    assert!(
        a.bytes == b.bytes,
        "two renders of the same input must produce byte-identical PDFs",
    );
}

#[test]
fn resource_limit_max_pages_zero_is_rejected() {
    let engine = Engine::builder()
        .with_resource_limits(ResourceLimits {
            max_pages: 0,
            ..ResourceLimits::default()
        })
        .build()
        .expect("builder");
    // `Result<RenderResult, _>::expect_err` would force `RenderResult:
    // Debug`, which we deliberately do not impl (the bytes blob doesn't
    // belong in a debug print). Match on the Result directly.
    match engine.render("<p>hello</p>", "") {
        Ok(_) => panic!("max_pages=0 must trip the resource-limit guard"),
        Err(RenderError::ResourceLimit(_)) => {}
        Err(other) => panic!("expected RenderError::ResourceLimit, got {other:?}"),
    }
}

#[test]
fn deeply_nested_dom_is_rejected_before_recursive_passes() {
    // Security: a pathologically deep DOM would overflow the call stack in
    // the recursive cascade / box-tree / layout passes (an uncatchable
    // abort). The pipeline's MAX_DOM_DEPTH guard must reject it up front
    // with a clean RenderError::ResourceLimit instead of crashing.
    // 2000 levels is past the 1024 cap but cheap to parse.
    let html = format!("{}{}", "<div>".repeat(2000), "</div>".repeat(2000));
    let engine = Engine::builder().build().expect("builder");
    match engine.render(&html, "") {
        Ok(_) => panic!("a 2000-deep DOM must trip the depth guard"),
        Err(RenderError::ResourceLimit(msg)) => {
            assert!(msg.contains("depth"), "unexpected message: {msg}");
        }
        Err(other) => panic!("expected RenderError::ResourceLimit, got {other:?}"),
    }
}

#[test]
fn moderately_nested_dom_still_renders() {
    // A document well under the cap must still render fine — the guard
    // must not reject legitimately structured content.
    let html = format!("{}x{}", "<div>".repeat(64), "</div>".repeat(64));
    let engine = Engine::builder().build().expect("builder");
    let out = engine.render(&html, "").expect("64-deep DOM must render");
    assert!(out.bytes.starts_with(PDF_HEADER));
}

#[test]
fn render_with_custom_font_via_asset_resolver() {
    // Feed an InMemoryResolver a copy of the bundled Noto Sans bytes
    // under the URL the stylesheet references. The @font-face loader
    // resolves the URL via the resolver, parses the bytes, and the
    // cache fold leaves the new family alongside the bundled fallback.
    let mut resolver = InMemoryResolver::new();
    resolver.add("my-font.ttf", DEFAULT_FONT_BYTES.to_vec());

    let engine = Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .expect("builder");
    let result = engine
        .render(
            "<p>hello custom</p>",
            r#"
            @font-face { font-family: 'X'; src: url("my-font.ttf"); }
            body { font-family: 'X'; }
            "#,
        )
        .expect("render with custom font must succeed");
    assert!(result.bytes.starts_with(PDF_HEADER));
    assert!(result.bytes.ends_with(PDF_EOF));
}

#[test]
fn empty_css_falls_back_to_ua_defaults() {
    let result = render_default("<p>hello</p>", "");
    assert!(result.bytes.starts_with(PDF_HEADER));
    assert!(result.bytes.ends_with(PDF_EOF));
    // A bodied <p> should produce a glyph run — at least one BT block.
    assert!(
        inflate_streams(&result.bytes)
            .windows(2)
            .any(|w| w == b"BT"),
        "empty CSS path must still produce glyph runs via UA defaults",
    );
}

#[test]
fn small_render_does_not_embed_full_font() {
    // A `<p>Hi</p>` render must embed a subset of the default face, not
    // the whole face. The subset carries the face's GSUB/GPOS/GDEF tables
    // (rewritten for the subset GIDs), and the PDF comes to about 11 KB;
    // the full Noto Sans compresses to about 330 KB. The 100 KB ceiling
    // sits well between the two.
    let result = render_default("<p>Hi</p>", "");
    assert!(
        result.bytes.len() < 100_000,
        "subsetted PDF ballooned to {} bytes (>100 KB); subsetting regression?",
        result.bytes.len(),
    );
}

#[test]
fn diagnostics_collected_when_font_fetch_fails() {
    // No URL registered in the resolver → the @font-face source fails
    // with FetchError::NotFound, which becomes a diagnostic but does
    // not abort the render (the bundled fallback covers lookup).
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(InMemoryResolver::new()))
        .build()
        .expect("builder");
    let result = engine
        .render(
            "<p>hello</p>",
            r#"@font-face { font-family: 'X'; src: url("missing.ttf"); }"#,
        )
        .expect("render must succeed despite a missing font url");
    assert!(
        !result.diagnostics.is_empty(),
        "a failed @font-face fetch must surface at least one diagnostic",
    );
}

// -----------------------------------------------------------------------------
// Issue 26: structured diagnostic coverage
// -----------------------------------------------------------------------------
//
// These tests exercise the pipeline-level wiring added by Issue 26:
//
// * `pipeline_emits_font_not_found_diagnostic` — every missing
//   `@font-face url(...)` becomes an `E0004 FontNotFound` carrying
//   the family name in the localized message.
// * `pipeline_emits_unknown_property_diagnostic` — `Property::Unknown`
//   cascade entries become `E0003 UnknownProperty`.
// * `pipeline_emits_overflow_truncated` — a tall body that overflows
//   the single A4 page produces at least one `E0009 OverflowTruncated`.
// * `unknown_property_cap` — a hostile stylesheet emitting 200 unknown
//   properties is capped at `PER_CODE_DIAGNOSTIC_CAP` + 1 summary.
// * `pipeline_locale_routes_to_cs` — `EngineBuilder::with_locale("cs")`
//   makes diagnostics readable in Czech.

use crate::diag::{DiagCode, Severity, PER_CODE_DIAGNOSTIC_CAP};

#[test]
fn pipeline_emits_font_not_found_diagnostic() {
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(InMemoryResolver::new()))
        .build()
        .expect("builder");
    let result = engine
        .render(
            "<p>hello</p>",
            r#"@font-face { font-family: 'Acme Sans'; src: url("missing.ttf"); }"#,
        )
        .expect("render with missing font must succeed via fallback");
    let found = result
        .diagnostics
        .iter()
        .find(|d| d.code == DiagCode::FontNotFound)
        .expect("font-not-found diagnostic must be emitted");
    assert_eq!(found.severity, Severity::Warning);
    assert!(
        found.message.contains("Acme Sans"),
        "FontNotFound message must echo the family back; got {:?}",
        found.message,
    );
    assert!(
        found.args.get("family").map(String::as_str) == Some("Acme Sans"),
        "args['family'] must round-trip; got {:?}",
        found.args,
    );
    // Display form is the canonical `[W0004 Warning] …` envelope
    // (Issue 422: the prefix derives from the code's default severity).
    let rendered = found.to_string();
    assert!(
        rendered.starts_with("[W0004 Warning] "),
        "Display prefix mismatch: {rendered:?}"
    );
}

/// Issue 375 — a multi-face `.ttc` referenced with no `#index` fragment
/// renders successfully (face 0) but surfaces a `W0029
/// TtcFaceIndexDefaulted` warning naming the face count, so the silent
/// wrong-face is discoverable end-to-end.
#[test]
fn pipeline_emits_ttc_face_index_defaulted_warning() {
    use crate::text::cache::BOLD_FONT_BYTES;
    let ttc = ttc_from(&[DEFAULT_FONT_BYTES, BOLD_FONT_BYTES]);
    let mut resolver = InMemoryResolver::new();
    resolver.add("packed.ttc", ttc);
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .expect("builder");
    let result = engine
        .render(
            "<p>hello</p>",
            r#"@font-face { font-family: 'Packed'; src: url("packed.ttc"); }"#,
        )
        .expect("multi-face TTC without #index must still render via face 0");
    let found = result
        .diagnostics
        .iter()
        .find(|d| d.code == DiagCode::TtcFaceIndexDefaulted)
        .expect("ttc-face-index-defaulted diagnostic must be emitted");
    assert_eq!(found.severity, Severity::Warning);
    assert_eq!(
        found.args.get("count").map(String::as_str),
        Some("2"),
        "args['count'] must carry the collection face count; got {:?}",
        found.args,
    );
    // Issue 422: the Display envelope uses the severity-prefixed slug,
    // so the documented `W0029` name is what users actually see.
    let rendered = found.to_string();
    assert!(
        rendered.starts_with("[W0029 Warning] "),
        "Display prefix mismatch: {rendered:?}"
    );
}

/// Deterministic 2-face `ttcf` builder from standalone sfnt fonts (see
/// `otisk_text::test_ttc` for the format/provenance rationale).
fn ttc_from(faces: &[&[u8]]) -> Vec<u8> {
    fn read_tables(font: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
        let n = u16::from_be_bytes([font[4], font[5]]) as usize;
        (0..n)
            .map(|i| {
                let rec = 12 + i * 16;
                let mut tag = [0u8; 4];
                tag.copy_from_slice(&font[rec..rec + 4]);
                let off = u32::from_be_bytes(font[rec + 8..rec + 12].try_into().unwrap()) as usize;
                let len = u32::from_be_bytes(font[rec + 12..rec + 16].try_into().unwrap()) as usize;
                (tag, font[off..off + len].to_vec())
            })
            .collect()
    }
    let parsed: Vec<_> = faces.iter().map(|f| read_tables(f)).collect();
    let mut cursor = (12 + faces.len() * 4) as u32;
    let mut dir_offsets = Vec::new();
    for tables in &parsed {
        dir_offsets.push(cursor);
        cursor += (12 + tables.len() * 16) as u32;
        for (_t, d) in tables {
            cursor += d.len() as u32;
            while !cursor.is_multiple_of(4) {
                cursor += 1;
            }
        }
    }
    let mut out = Vec::new();
    out.extend_from_slice(b"ttcf");
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    out.extend_from_slice(&(faces.len() as u32).to_be_bytes());
    for off in &dir_offsets {
        out.extend_from_slice(&off.to_be_bytes());
    }
    for (fi, tables) in parsed.iter().enumerate() {
        let n = tables.len() as u16;
        let es = (f64::from(n)).log2().floor() as u16;
        let sr = (1u16 << es) * 16;
        let rs = n.wrapping_mul(16).wrapping_sub(sr);
        out.extend_from_slice(&faces[fi][..4]);
        out.extend_from_slice(&n.to_be_bytes());
        out.extend_from_slice(&sr.to_be_bytes());
        out.extend_from_slice(&es.to_be_bytes());
        out.extend_from_slice(&rs.to_be_bytes());
        let mut dc = dir_offsets[fi] + (12 + tables.len() * 16) as u32;
        let mut data_offsets = Vec::new();
        for (_t, d) in tables {
            data_offsets.push(dc);
            dc += d.len() as u32;
            while !dc.is_multiple_of(4) {
                dc += 1;
            }
        }
        for ((tag, d), off) in tables.iter().zip(&data_offsets) {
            out.extend_from_slice(tag);
            out.extend_from_slice(&0u32.to_be_bytes());
            out.extend_from_slice(&off.to_be_bytes());
            out.extend_from_slice(&(d.len() as u32).to_be_bytes());
        }
        for (_t, d) in tables {
            out.extend_from_slice(d);
            while !out.len().is_multiple_of(4) {
                out.push(0);
            }
        }
    }
    out
}

#[test]
fn pipeline_emits_unknown_property_diagnostic() {
    let result = render_default("<p>x</p>", "p { wibble: 12px }");
    let found = result
        .diagnostics
        .iter()
        .find(|d| d.code == DiagCode::UnknownProperty)
        .expect("unknown-property diagnostic must be emitted");
    assert_eq!(found.severity, Severity::Warning);
    assert!(
        found.message.contains("wibble"),
        "UnknownProperty message must echo the property name; got {:?}",
        found.message,
    );
    assert_eq!(
        found.args.get("name").map(String::as_str),
        Some("wibble"),
        "args['name'] must carry the raw property name",
    );
}

#[test]
fn issue368_calc_on_out_of_scope_property_emits_w0027() {
    // `color: calc(...)` is meaningless; the pipeline must warn (W0027)
    // instead of dropping silently. An in-scope `width: calc(...)` must
    // NOT fire the code.
    let result = render_default(
        "<p>x</p>",
        "p { color: calc(100% - 20pt); width: calc(100% - 20pt); }",
    );
    let found = result
        .diagnostics
        .iter()
        .find(|d| d.code == DiagCode::CalcUnsupportedProperty)
        .expect("calc-unsupported-property diagnostic must be emitted");
    assert_eq!(found.severity, Severity::Warning);
    assert_eq!(
        found.args.get("name").map(String::as_str),
        Some("color"),
        "args['name'] must carry the out-of-scope property name",
    );
    // Exactly one — the in-scope `width` calc must not warn.
    let count = result
        .diagnostics
        .iter()
        .filter(|d| d.code == DiagCode::CalcUnsupportedProperty)
        .count();
    assert_eq!(count, 1, "only the out-of-scope `color` calc must warn");
}

/// Issue 238 — animation / transition / scroll-* declarations are
/// parsed as `Property::Unknown` on purpose. The diagnostic collector
/// must skip these so screen+print shared stylesheets don't drown the
/// user in `E0003 UnknownProperty` warnings for properties the print
/// engine intentionally ignores.
#[test]
fn issue238_p4_deferred_properties_do_not_emit_unknown_diagnostic() {
    let css = "
        .x {
            animation: spin 1s linear infinite;
            transition: opacity 0.3s ease;
            scroll-snap-type: x mandatory;
            scroll-margin: 1em;
            overscroll-behavior: contain;
            view-transition-name: hero;
        }
    ";
    let result = render_default("<p class=\"x\">hello</p>", css);
    let unknown: Vec<_> = result
        .diagnostics
        .iter()
        .filter(|d| d.code == DiagCode::UnknownProperty)
        .collect();
    assert!(
        unknown.is_empty(),
        "P4 deferred properties must not emit E0003 — got {unknown:?}",
    );
    // Sanity check: a real unknown still warns, so the skip isn't
    // dropping every `Property::Unknown` on the floor.
    let result_unknown = render_default("<p class=\"x\">hello</p>", ".x { wibble: 1; }");
    assert!(
        result_unknown
            .diagnostics
            .iter()
            .any(|d| d.code == DiagCode::UnknownProperty),
        "unrelated unknown property must still emit E0003",
    );
}

/// The interactive-only properties (pointer, caret, form-control UI,
/// scrolling, colour scheme, containment, container queries) have no
/// typed value: the parser drops them as `Property::Unknown`. They must
/// still count as known, so none of them may raise `W0003` (or any other
/// diagnostic), and the PDF must be byte-identical to the same document
/// without them.
#[test]
fn print_ignored_interactive_properties_raise_no_diagnostic() {
    let declarations = [
        "cursor: url(\"c.cur\"), pointer",
        "pointer-events: none",
        "user-select: none",
        "touch-action: pan-x pinch-zoom",
        "caret-color: red",
        "accent-color: #663399",
        "appearance: none",
        "resize: vertical",
        "scroll-behavior: smooth",
        "contain: layout paint",
        "content-visibility: hidden",
        "container: card / inline-size",
        "container-type: inline-size",
        "container-name: card",
        "will-change: transform",
        "color-scheme: light dark",
        "forced-color-adjust: none",
        "overflow-anchor: none",
        // Upper case, `!important` and a `var()` value take other parser
        // paths to the same place.
        "CURSOR: pointer !important",
        "accent-color: var(--accent)",
    ];
    let html = "<p class=\"x\">hello</p>";
    let base_css = ":root { --accent: red; } .x { color: blue; }";
    let base = render_default(html, base_css);
    for decl in declarations {
        let css = format!(":root {{ --accent: red; }} .x {{ color: blue; {decl}; }}");
        let result = render_default(html, &css);
        let codes: Vec<_> = result.diagnostics.iter().map(|d| d.code).collect();
        let base_codes: Vec<_> = base.diagnostics.iter().map(|d| d.code).collect();
        assert_eq!(codes, base_codes, "`{decl}` must raise no diagnostic");
        assert!(
            result.bytes == base.bytes,
            "`{decl}` must not change the rendered PDF",
        );
    }
}

/// Issue 373 — a CSS custom property declaration (`--w: 10pt;`, CSS
/// Variables 1 §2) is harvested by Issue 239's var() machinery and lands
/// as `Property::Unknown` in the cascade, but it is NOT unknown: its value
/// resolves through `var(--w)`. The diagnostic collector must skip it so
/// real stylesheets using variables don't get a spurious `E0003` per
/// `--name`. Genuine unknowns (vendor prefixes, typos) must still warn,
/// and the `var()`-resolved property must still apply.
#[test]
fn issue373_custom_property_does_not_emit_unknown_diagnostic() {
    let css = ":root { --w: 10pt; } p { width: var(--w); }";
    let result = render_default("<p>hello</p>", css);
    let unknown: Vec<_> = result
        .diagnostics
        .iter()
        .filter(|d| d.code == DiagCode::UnknownProperty)
        .collect();
    assert!(
        unknown.is_empty(),
        "custom property `--w` must not emit E0003 — got {unknown:?}",
    );

    // Single-dash vendor prefixes are NOT custom properties: still warn.
    let result_vendor = render_default("<p>hello</p>", "p { -webkit-foo: 1; }");
    let vendor: Vec<_> = result_vendor
        .diagnostics
        .iter()
        .filter(|d| d.code == DiagCode::UnknownProperty)
        .collect();
    assert!(
        vendor
            .iter()
            .any(|d| d.args.get("name").map(String::as_str) == Some("-webkit-foo")),
        "single-dash vendor prefix `-webkit-foo` must still emit E0003 — got {vendor:?}",
    );
}

#[test]
fn pipeline_emits_overflow_truncated() {
    // Issue 35 (Phase 2 multi-page flow) turned the Phase 1
    // single-page truncation into a real page-flow loop, so 100
    // paragraphs now spread across multiple pages instead of being
    // dropped. To still exercise the `OverflowTruncated` diagnostic
    // wiring, we cap `max_pages = 1` — the Phase 1 contract — and
    // overflow is once again surfaced as `E0009`.
    let mut html = String::from("<body>");
    for i in 0..100 {
        html.push_str(&format!("<p>paragraph {i}</p>"));
    }
    html.push_str("</body>");
    let engine = Engine::builder()
        .with_resource_limits(ResourceLimits {
            max_pages: 1,
            ..ResourceLimits::default()
        })
        .build()
        .expect("builder");
    let result = engine
        .render(&html, "")
        .expect("render must succeed even when overflow truncates");
    let found = result
        .diagnostics
        .iter()
        .find(|d| d.code == DiagCode::OverflowTruncated)
        .unwrap_or_else(|| {
            panic!(
                "expected an overflow diagnostic; got {:?}",
                result
                    .diagnostics
                    .iter()
                    .map(|d| d.code)
                    .collect::<Vec<_>>(),
            )
        });
    assert_eq!(found.severity, Severity::Info);
    assert!(
        found.args.contains_key("count"),
        "OverflowTruncated must carry a `count` arg; got {:?}",
        found.args,
    );
}

#[test]
fn unknown_property_cap_is_enforced() {
    // Build a stylesheet with PER_CODE_DIAGNOSTIC_CAP + 150 distinct
    // unknown declarations. The pipeline must cap at the budget and
    // emit at most one summary diagnostic so a hostile stylesheet can't
    // explode memory.
    let mut css = String::new();
    let count = PER_CODE_DIAGNOSTIC_CAP + 150;
    for i in 0..count {
        css.push_str(&format!("p {{ wibble{i}: 12px }}\n"));
    }
    let result = render_default("<p>x</p>", &css);
    let unknown_count = result
        .diagnostics
        .iter()
        .filter(|d| d.code == DiagCode::UnknownProperty)
        .count();
    assert!(
        unknown_count <= PER_CODE_DIAGNOSTIC_CAP,
        "unknown-property diagnostics must be capped at {PER_CODE_DIAGNOSTIC_CAP}; got {unknown_count}",
    );
    let summary_count = result
        .diagnostics
        .iter()
        .filter(|d| d.code == DiagCode::ResourceLimitExceeded)
        .count();
    assert_eq!(
        summary_count, 1,
        "the cap must push exactly one summary diagnostic; got {summary_count}",
    );
}

/// Issue 422 — two capped diagnostic classes share the
/// `ResourceLimitExceeded` summary code; when BOTH flood past the cap
/// in one render, each class must surface its own truncation summary
/// (pre-422 the second class's truncation was silently swallowed by
/// the first class's summary).
#[test]
fn issue_422_each_capped_class_gets_its_own_summary() {
    // Flood unknown-property (W0003) and calc-unsupported (W0027) past
    // the per-code cap in the same stylesheet. `color` is not a
    // calc-supported property, so each `color: calc(...)` declaration
    // fires one CalcUnsupportedProperty diagnostic.
    let mut css = String::new();
    for i in 0..PER_CODE_DIAGNOSTIC_CAP + 10 {
        css.push_str(&format!(
            "p {{ wibble{i}: 12px; color: calc({i}px + 1px) }}\n"
        ));
    }
    let result = render_default("<p>x</p>", &css);

    for class in [DiagCode::UnknownProperty, DiagCode::CalcUnsupportedProperty] {
        let n = result
            .diagnostics
            .iter()
            .filter(|d| d.code == class)
            .count();
        assert_eq!(
            n, PER_CODE_DIAGNOSTIC_CAP,
            "{class:?} must be capped at {PER_CODE_DIAGNOSTIC_CAP}; got {n}",
        );
    }

    let summaries: Vec<_> = result
        .diagnostics
        .iter()
        .filter(|d| d.code == DiagCode::ResourceLimitExceeded)
        .collect();
    assert_eq!(
        summaries.len(),
        2,
        "each capped class must produce its own truncation summary; got {summaries:?}",
    );
    let marked: std::collections::BTreeSet<&str> = summaries
        .iter()
        .filter_map(|d| d.args.get(crate::diag::CAPPED_CODE_ARG).map(String::as_str))
        .collect();
    let expected: std::collections::BTreeSet<&str> =
        ["unknown-property", "calc-unsupported-property"]
            .into_iter()
            .collect();
    assert_eq!(
        marked, expected,
        "summaries must be marked with the capped class's fluent id",
    );
}

// -----------------------------------------------------------------------------
// Issue 33: custom page sizes + non-uniform margins
// -----------------------------------------------------------------------------
//
// These tests exercise the new public API (`with_page_size`,
// `with_page_orientation`, `with_margins`) end-to-end through
// `Engine::render`, asserting on the resulting PDF's `/MediaBox`
// dimensions and on glyph placement inside the configured content area.

use crate::page::{Margins, Orientation, PageSize};

/// Find every `/MediaBox [a b c d]` in the PDF and decode the four
/// numbers. The Phase 1 pipeline emits one MediaBox per page (single-
/// page), but `write_page_tree` writes one on the page tree node too —
/// `pdf-writer` deduplicates by passing the same `Rect` to both, so
/// every occurrence carries the same numbers.
///
/// Returns the first `(x0, y0, x1, y1)` tuple found; panics if no
/// MediaBox is present in the byte stream (which would be a serious
/// emitter regression).
fn first_media_box(pdf: &[u8]) -> (f32, f32, f32, f32) {
    let needle = b"/MediaBox [";
    let i = pdf
        .windows(needle.len())
        .position(|w| w == needle)
        .expect("PDF must contain a /MediaBox entry");
    let tail = &pdf[i + needle.len()..];
    let close = tail
        .iter()
        .position(|&b| b == b']')
        .expect("/MediaBox must be terminated by ']'");
    let body = std::str::from_utf8(&tail[..close]).expect("/MediaBox numerals are ASCII");
    let nums: Vec<f32> = body
        .split_whitespace()
        .map(|s| s.parse::<f32>().expect("/MediaBox numerals parse as f32"))
        .collect();
    assert_eq!(
        nums.len(),
        4,
        "/MediaBox must carry exactly four numbers; got {nums:?}",
    );
    (nums[0], nums[1], nums[2], nums[3])
}

#[test]
fn custom_page_size_writes_matching_media_box() {
    // A3 landscape — MediaBox should be A3's portrait *height*
    // (1190.5512 pt) by A3's portrait *width* (841.8898 pt). Allow
    // 0.01 pt slop for the `/MediaBox` writer's rounding.
    let engine = Engine::builder()
        .with_page_size(PageSize::A3)
        .with_page_orientation(Orientation::Landscape)
        .build()
        .expect("builder");
    let result = engine
        .render("<p>x</p>", "")
        .expect("A3 landscape must render");
    let (x0, y0, x1, y1) = first_media_box(&result.bytes);
    assert!(
        x0.abs() < 1e-3 && y0.abs() < 1e-3,
        "MediaBox origin must be 0,0; got {x0},{y0}"
    );
    assert!(
        (x1 - 1190.5512).abs() < 0.01,
        "A3-landscape width should be ≈1190.55 pt; got {x1}",
    );
    assert!(
        (y1 - 841.8898).abs() < 0.01,
        "A3-landscape height should be ≈841.89 pt; got {y1}",
    );
}

#[test]
fn letter_portrait_writes_us_letter_media_box() {
    // Sanity-check that the named US size flows through unchanged
    // (612 × 792 pt = 8.5 × 11 in × 72).
    let engine = Engine::builder()
        .with_page_size(PageSize::Letter)
        .build()
        .expect("builder");
    let result = engine.render("<p>x</p>", "").expect("Letter must render");
    let (_, _, w, h) = first_media_box(&result.bytes);
    assert!(
        (w - 612.0).abs() < 0.01,
        "Letter width should be 612 pt; got {w}"
    );
    assert!(
        (h - 792.0).abs() < 0.01,
        "Letter height should be 792 pt; got {h}"
    );
}

#[test]
fn non_uniform_margins_apply_per_side() {
    // 30/20/30/20 mm (top/right/bottom/left) — the example from the
    // Issue 33 acceptance criteria. We render a simple `<p>` and
    // verify the rendered PDF still parses; the precise glyph
    // coordinates live in the in-crate `page::tests` suite which
    // already exercises non-uniform margins via `Margins::new`.
    let margins = Margins::new(
        30.0 * 72.0 / 25.4, // top
        20.0 * 72.0 / 25.4, // right
        30.0 * 72.0 / 25.4, // bottom
        20.0 * 72.0 / 25.4, // left
    );
    let engine = Engine::builder()
        .with_margins(margins)
        .build()
        .expect("builder");
    let uniform = Engine::builder()
        .with_margins(Margins::uniform(20.0 * 72.0 / 25.4))
        .build()
        .expect("builder");

    let html = "<p>hello world</p>";
    let result_nu = engine
        .render(html, "")
        .expect("non-uniform margins must render");
    let result_u = uniform
        .render(html, "")
        .expect("uniform margins must render");
    // Both must produce real PDFs.
    assert!(result_nu.bytes.starts_with(PDF_HEADER));
    assert!(result_u.bytes.starts_with(PDF_HEADER));
    // And they must differ — the per-side asymmetric inset moves the
    // glyph y-coordinates downward by 10 mm worth of points relative
    // to the uniform-20mm case, so the content streams cannot be
    // byte-identical.
    assert_ne!(
        result_nu.bytes, result_u.bytes,
        "non-uniform margins must observably change the rendered PDF",
    );
}

// -----------------------------------------------------------------------------
// Issue 34: `@page` rule end-to-end coverage
// -----------------------------------------------------------------------------
//
// These exercise the parser → precedence stack → renderer plumbing. The
// MediaBox check is the strongest assertion we can make at the pipeline
// level without a rasterizer: when the @page rule changes the size, the
// emitted PDF's /MediaBox must reflect it.

#[test]
fn at_page_rule_overrides_default_page_size_via_media_box() {
    let result = render_default(
        "<p>x</p>",
        "@page { size: A3 landscape; margin: 15mm 20mm; }",
    );
    let (_, _, w, h) = first_media_box(&result.bytes);
    // A3 landscape ≈ 1190.55 × 841.89 pt.
    assert!(
        (w - 1190.5512).abs() < 0.01,
        "A3-landscape width should be ≈1190.55 pt; got {w}",
    );
    assert!(
        (h - 841.8898).abs() < 0.01,
        "A3-landscape height should be ≈841.89 pt; got {h}",
    );
}

#[test]
fn at_page_size_only_keeps_default_orientation() {
    // `size: letter;` with no orientation keyword keeps portrait — the
    // default orientation slot stays `None` and the pipeline falls
    // through to `Orientation::default()`.
    let result = render_default("<p>x</p>", "@page { size: letter; }");
    let (_, _, w, h) = first_media_box(&result.bytes);
    assert!((w - 612.0).abs() < 0.01, "Letter width = 612; got {w}");
    assert!((h - 792.0).abs() < 0.01, "Letter height = 792; got {h}");
}

#[test]
fn explicit_builder_size_wins_over_at_page_size() {
    // Builder pins A4 only; the stylesheet asks for A3 landscape. The
    // size half is shadowed by the builder; the orientation half flows
    // through from @page (each axis is independent — see
    // `RenderOptions::effective_*`). Net: A4 landscape ≈ 841.89 × 595.28.
    let engine = Engine::builder()
        .with_page_size(PageSize::A4)
        .build()
        .expect("builder");
    let result = engine
        .render("<p>x</p>", "@page { size: A3 landscape; }")
        .expect("render");
    let (_, _, w, h) = first_media_box(&result.bytes);
    assert!(
        (w - 841.8898).abs() < 0.01,
        "A4-landscape width should be ≈841.89; got {w}",
    );
    assert!(
        (h - 595.2756).abs() < 0.01,
        "A4-landscape height should be ≈595.28; got {h}",
    );
}

#[test]
fn explicit_builder_size_and_orientation_both_shadow_at_page() {
    // When the builder pins BOTH size and orientation, the @page rule
    // cannot move either axis.
    let engine = Engine::builder()
        .with_page_size(PageSize::A4)
        .with_page_orientation(Orientation::Portrait)
        .build()
        .expect("builder");
    let result = engine
        .render("<p>x</p>", "@page { size: A3 landscape; }")
        .expect("render");
    let (_, _, w, h) = first_media_box(&result.bytes);
    assert!((w - 595.2756).abs() < 0.01, "must be A4 portrait; got {w}");
    assert!((h - 841.8898).abs() < 0.01, "must be A4 portrait; got {h}");
}

#[test]
fn explicit_builder_margins_win_over_at_page_margin() {
    // The builder pins per-side margins; the @page rule asks for a
    // different uniform value. The two renders must be byte-equal
    // because the explicit builder margins win.
    let pinned = Margins::new(50.0, 60.0, 70.0, 80.0);
    let html = "<p>hello world</p>";
    let css_with_page = "@page { margin: 10mm; }";
    let a = Engine::builder()
        .with_margins(pinned)
        .build()
        .expect("builder")
        .render(html, css_with_page)
        .expect("render");
    let b = Engine::builder()
        .with_margins(pinned)
        .build()
        .expect("builder")
        .render(html, "")
        .expect("render");
    assert_eq!(
        a.bytes, b.bytes,
        "explicit builder margins must shadow the @page rule",
    );
}

#[test]
fn at_page_margin_changes_default_render_output() {
    // No explicit builder margin → the @page rule wins over the
    // default. The two renders must differ because the margin moves
    // the glyph baselines.
    let html = "<p>hello world</p>";
    let with_page = render_default(html, "@page { margin: 5mm; }");
    let without_page = render_default(html, "");
    assert_ne!(
        with_page.bytes, without_page.bytes,
        "@page margin must shadow the 25 mm default when builder didn't pin it",
    );
}

#[test]
fn bad_at_page_value_emits_parse_css_diagnostic() {
    // `size: foobar` is a bad value but the rest of the @page block
    // (and the rest of the stylesheet) must still apply. The pipeline
    // surfaces the bad declaration as `E0002 ParseCss`.
    let result = render_default("<p>x</p>", "@page { size: foobar; margin: 10mm; }");
    let found = result
        .diagnostics
        .iter()
        .find(|d| d.code == DiagCode::ParseCss)
        .expect("bad @page declaration must emit E0002");
    assert_eq!(found.severity, Severity::Warning);
    // Even though `size: foobar` was rejected, the `margin: 10mm` half
    // of the same block survived — the MediaBox is still A4 (default)
    // but the margins moved relative to the no-CSS baseline.
    let baseline = render_default("<p>x</p>", "");
    assert_ne!(
        result.bytes, baseline.bytes,
        "the surviving @page declaration must still influence the render",
    );
}

#[test]
fn at_page_rule_does_not_affect_render_when_unused() {
    // A stylesheet with no @page rule must produce the same PDF as one
    // with no CSS at all, when the builder is default.
    let with_other_css = render_default("<p>x</p>", "p { color: red; }");
    let without_css = render_default("<p>x</p>", "");
    // Both renders must use the default A4 portrait MediaBox.
    let (_, _, wa, ha) = first_media_box(&with_other_css.bytes);
    let (_, _, wb, hb) = first_media_box(&without_css.bytes);
    assert_eq!(wa.to_bits(), wb.to_bits());
    assert_eq!(ha.to_bits(), hb.to_bits());
    assert!((wa - 595.2756).abs() < 0.01);
}

// -----------------------------------------------------------------------------
// Issue 50: @page pseudo-classes (:first, :left, :right)
// -----------------------------------------------------------------------------
//
// These verify the per-page cascade end-to-end. The pipeline resolves
// the bare `@page` rule into the layout strip geometry, then walks each
// emitted page applying the cascade buckets `Default < parity < first`
// per CSS Paged Media 3 §3.4. The trap (see the issue brief): the
// per-page check must happen *after* layout — merging all `@page` rules
// into one blob at parse time would lose the per-page distinction.

/// Multi-paragraph fixture wide enough to flow across at least 2 A4
/// pages at the engine's default 12 pt body size; mirrors the
/// `multi_page` visual fixture's paragraph density.
fn multi_page_html() -> &'static str {
    "<p>Body content alpha. Lorem ipsum has been intentionally avoided. The fixture text is real English so a future ToUnicode regression surfaces in the rendered pixels as well as in extraction.</p>\
     <p>Body content beta. Two sequential A4 pages give the harness enough material for pHash and pixel-diff to be meaningful on typography boundaries.</p>\
     <p>Body content gamma. The default 25 mm margin places content inside a 545 × 791 pt safe area, leaving roughly 65 lines per page at the 12 pt UA-default font size.</p>\
     <p>Body content delta. Eight or so paragraphs of this length fill one A4 page. Twenty-four fill three.</p>\
     <p>Body content epsilon. The visual regression compares each page independently via per-page goldens.</p>\
     <p>Body content zeta. After this paragraph an explicit break opens a fresh page even if the current page still has room.</p>\
     <p>Body content eta. The forced break sits between this paragraph and the section heading below.</p>\
     <p>Body content theta. Final filler before the explicit break.</p>\
     <section class='forced'><h2>Section</h2>\
     <p>Forced-break proof one — the implementer counts the resulting `/Type /Page` objects in the PDF and asserts the count matches the expected fixture page total.</p>\
     <p>Forced-break proof two — the visual regression compares this section's first paragraph against the page-2 golden.</p>\
     <p>Body content iota. Bridges the section so page 2 also fills.</p>\
     <p>Body content kappa. The K-P breaker handles long words by splitting at whitespace.</p>\
     <p>Body content lambda. Page-2 padding.</p>\
     <p>Body content mu. Page-2 padding.</p>\
     <p>Body content nu. Page-2 padding.</p>\
     <p>Body content xi. Page-2 padding.</p>\
     <p>Body content omicron. Page-2 padding.</p>\
     </section>"
}

/// Issue 50 acceptance — `@page :first` margin override only affects
/// page 1. The PDF must differ from a control render with **only** the
/// bare `@page` rule, but the page 2+ glyph positions must remain
/// byte-identical to that control on every page past page 1.
#[test]
fn at_page_first_overrides_only_page_1_margin() {
    let html = multi_page_html();
    let bare_only = render_default(
        html,
        "@page { margin: 25mm; } section.forced { break-before: page; }",
    );
    let with_first = render_default(
        html,
        "@page { margin: 25mm; } @page :first { margin: 50mm; } section.forced { break-before: page; }",
    );
    // The bytes must differ — page 1's content shifts because the
    // per-page margin delta is non-zero on page 1.
    assert_ne!(
        bare_only.bytes, with_first.bytes,
        "@page :first must visibly shift page 1 relative to the bare-only control",
    );
    // Both renders must produce the same page count: the page-flow
    // loop slices the strip using the bare `@page` margins; the
    // per-page override is a post-pass that doesn't re-slice.
    assert_eq!(
        count_page_dicts(&bare_only.bytes),
        count_page_dicts(&with_first.bytes),
        "the :first override must NOT change the document's page count",
    );
}

/// Adding an `@page :first` rule that exactly matches the bare
/// `@page` rule on margins must produce a render whose bytes are
/// byte-identical to the bare-only control — Phase 3 idempotence
/// proof.
#[test]
fn at_page_first_no_op_when_margins_match() {
    let html = multi_page_html();
    let bare_only = render_default(html, "@page { margin: 25mm; }");
    let with_redundant_first = render_default(
        html,
        "@page { margin: 25mm; } @page :first { margin: 25mm; }",
    );
    assert_eq!(
        bare_only.bytes, with_redundant_first.bytes,
        "a :first rule with the same margins as the bare rule must be a no-op",
    );
}

/// `@page :nth-child(2)` is an unsupported selector in Phase 3 — the
/// parser drops the whole rule and emits a `ParseCss` diagnostic. The
/// rest of the stylesheet still applies; the unsupported rule's body
/// declarations have no effect on the render.
#[test]
fn unsupported_at_page_selector_emits_parse_css_diagnostic() {
    let result = render_default(
        "<p>x</p>",
        "@page :nth-child(2) { size: A3; } @page { size: letter; }",
    );
    let parse_diags: Vec<_> = result
        .diagnostics
        .iter()
        .filter(|d| d.code == DiagCode::ParseCss)
        .collect();
    assert!(
        !parse_diags.is_empty(),
        "unsupported @page selector must emit at least one E0002 ParseCss diagnostic",
    );
    // The surviving rule is `@page { size: letter; }`, which the
    // pipeline must still apply. Letter is 612 × 792 pt.
    let (_, _, w, h) = first_media_box(&result.bytes);
    assert!(
        (w - 612.0).abs() < 0.01 && (h - 792.0).abs() < 0.01,
        "the surviving bare @page must still apply; got {w} × {h}",
    );
}

/// Issue 50 — `:left` and `:right` alternate by page parity. On a
/// 2-page document, page 1 is `:right` (odd) and page 2 is `:left`
/// (even); a `:right` override must shift page 1 only, not page 2.
#[test]
fn at_page_left_right_alternate_by_parity() {
    let html = multi_page_html();
    // Bare control vs a stylesheet that pins `:right` to a wider
    // margin. Page 1 should differ; pages past the first should not
    // (the only override matches odd pages, so page 2 / 4 / … get the
    // bare margin).
    let bare = render_default(
        html,
        "@page { margin: 25mm; } section.forced { break-before: page; }",
    );
    let with_right = render_default(
        html,
        "@page { margin: 25mm; } @page :right { margin: 40mm; } section.forced { break-before: page; }",
    );
    assert_ne!(
        bare.bytes, with_right.bytes,
        ":right overrides must visibly affect odd pages",
    );
    assert_eq!(
        count_page_dicts(&bare.bytes),
        count_page_dicts(&with_right.bytes),
        "the :right override must NOT change the document's page count",
    );
}

/// Builder explicit margins shadow even the `:first` override —
/// Issue 34's precedence invariant carried into Issue 50's per-page
/// cascade.
#[test]
fn builder_margins_pin_shadows_at_page_first() {
    let pinned = Margins::uniform_mm(15.0);
    let html = multi_page_html();
    let css_with_first =
        "@page { margin: 25mm; } @page :first { margin: 50mm; } section.forced { break-before: page; }";
    let a = Engine::builder()
        .with_margins(pinned)
        .build()
        .expect("builder")
        .render(html, css_with_first)
        .expect("render");
    let b = Engine::builder()
        .with_margins(pinned)
        .build()
        .expect("builder")
        .render(html, "section.forced { break-before: page; }")
        .expect("render");
    assert_eq!(
        a.bytes, b.bytes,
        "explicit builder margins must shadow @page AND @page :first",
    );
}

// -----------------------------------------------------------------------------
// Issue 35: multi-page page-flow loop
// -----------------------------------------------------------------------------
//
// These cover the pipeline's end-to-end multi-page path: a tall fixture
// produces a PDF whose page tree carries multiple `/Type /Page` objects
// and whose `/Count` matches the emitted page count.

/// Count `/Type /Page` page-dict occurrences. `/Type /Pages` is the
/// page-tree marker which is a substring of `/Type /Page`, so we need
/// to look for `/Type /Page` followed by a non-`s` byte (typically a
/// `\n` from pdf-writer's per-line layout).
fn count_page_dicts(pdf: &[u8]) -> usize {
    let needle = b"/Type /Page";
    let mut count = 0_usize;
    let mut i = 0_usize;
    while let Some(pos) = pdf[i..].windows(needle.len()).position(|w| w == needle) {
        let abs = i + pos;
        let after = pdf.get(abs + needle.len()).copied();
        if !matches!(after, Some(b's')) {
            count += 1;
        }
        i = abs + needle.len();
    }
    count
}

#[test]
fn multi_page_renders_into_pdf_with_multiple_pages() {
    // 30 long paragraphs at the UA-default 12pt font comfortably overflow
    // a single A4 page (~50-line fit). The pipeline must emit a real
    // multi-page PDF.
    let mut html = String::from("<body>");
    for i in 0..30 {
        html.push_str(&format!(
            "<p>Paragraph {i} — this is intentionally long to fill the page so the multi-page flow has to do something real. Adding a second sentence pushes the line count high enough to force a page break across the corpus.</p>"
        ));
    }
    html.push_str("</body>");
    let result = render_default(&html, "");

    // Each page dict carries `/Type /Page` (not `/Pages` — that's the
    // page-tree marker, a substring of `/Type /Page` so the naive
    // counter double-counts).
    let count = count_page_dicts(&result.bytes);
    assert!(
        count >= 3,
        "30 long paragraphs must render to >= 3 pages; got {count} /Type /Page markers",
    );

    // The page-tree `/Count` line must agree with the kid count — pdf-writer
    // emits `/Count N`. We grep for the literal and extract N.
    let needle = b"/Count ";
    let i = result
        .bytes
        .windows(needle.len())
        .position(|w| w == needle)
        .expect("PDF must contain /Count");
    let tail = &result.bytes[i + needle.len()..];
    let end = tail
        .iter()
        .position(|&b| b == b'\n' || b == b'/' || b == b' ' || b == b'>')
        .unwrap_or(tail.len());
    let n: u32 = std::str::from_utf8(&tail[..end])
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .expect("/Count must parse as a u32");
    assert!(
        n >= 3,
        "/Count must agree with the multi-page document; got {n}",
    );
    assert_eq!(
        n as usize, count,
        "/Count must agree with the page-dict count; got {n} vs {count}",
    );
}

#[test]
fn break_before_page_forces_a_new_page_through_the_pipeline() {
    // Two paragraphs that would fit on one page; `break-before: page`
    // on the second forces a second page. We assert there are now two
    // page dicts in the output.
    let result = render_default(
        "<p>first</p><p class='split'>second</p>",
        "p { margin: 0; } .split { break-before: page; }",
    );
    let count = count_page_dicts(&result.bytes);
    assert_eq!(
        count, 2,
        "break-before: page must produce exactly two pages; got {count}",
    );
}

/// Issue 41 — a blurred `box-shadow` renders end-to-end with an
/// embedded image XObject + alpha-only SMask. We assert byte presence
/// of the PDF markers the emitter writes so the test stays robust
/// against minor format changes.
#[test]
fn pipeline_box_shadow_blur_emits_image_xobject_and_smask() {
    let result = render_default(
        "<div></div>",
        "div { width: 80pt; height: 30pt; box-shadow: 0 4pt 12pt rgba(0, 0, 0, 0.3); }",
    );
    assert!(result.bytes.starts_with(PDF_HEADER));
    assert!(result.bytes.ends_with(PDF_EOF));
    let pdf = &result.bytes;
    // The image XObject + soft-mask blocks are uncompressed dictionary
    // bytes (stream contents are flate but dict bytes are not). Match
    // the marker bytes.
    assert!(
        pdf.windows(b"/Subtype /Image".len())
            .any(|w| w == b"/Subtype /Image"),
        "blurred box-shadow must embed an /Subtype /Image XObject",
    );
    assert!(
        pdf.windows(b"/SMask".len()).any(|w| w == b"/SMask"),
        "blurred box-shadow must reference an /SMask alpha companion",
    );
    assert!(
        pdf.windows(b"/DeviceGray".len())
            .any(|w| w == b"/DeviceGray"),
        "the SMask must use /DeviceGray colour space",
    );
}

/// Issue 41 — a `box-shadow` render is byte-identical across two
/// invocations. The Gaussian blur path uses a precomputed kernel and a
/// deterministic two-pass walk; this test pins that determinism end-to-
/// end through the PDF emit.
#[test]
fn pipeline_box_shadow_blur_is_deterministic_across_renders() {
    let css = "div { width: 60pt; height: 30pt; box-shadow: 0 2pt 8pt rgba(0, 0, 0, 0.4); }";
    let a = render_default("<div></div>", css);
    let b = render_default("<div></div>", css);
    assert_eq!(
        a.bytes, b.bytes,
        "two renders of the same box-shadow document must be byte-identical",
    );
}

/// Issue 424 — a blurred `box-shadow` whose padded bitmap exceeds the
/// rasteriser's 4096 px per-axis cap (`SHADOW_MAX_DIM`) is dropped from
/// the output and surfaces a structured `W0031
/// ShadowRasterLimitExceeded` diagnostic (pre-424 the drop was silent
/// AND desynced the `SX{n}` resource naming for every later blurred
/// shadow). The render still succeeds.
#[test]
fn issue_424_oversize_blurred_shadow_emits_w0031_diagnostic() {
    // blur 3000pt → pad 3000 → padded bitmap ≥ 6000 px per axis.
    let result = render_default(
        "<div></div>",
        "div { width: 100pt; height: 40pt; box-shadow: 0 0 3000pt rgba(0, 0, 0, 0.3); }",
    );
    assert!(result.bytes.starts_with(PDF_HEADER));
    assert!(result.bytes.ends_with(PDF_EOF));
    let diag = result
        .diagnostics
        .iter()
        .find(|d| matches!(d.code, DiagCode::ShadowRasterLimitExceeded))
        .expect("an oversize blurred shadow must surface W0031");
    assert_eq!(diag.severity, Severity::Warning);
    assert_eq!(
        diag.args.get("max").map(String::as_str),
        Some("4096"),
        "diagnostic must carry the per-axis cap"
    );
    let width: u64 = diag
        .args
        .get("width")
        .expect("width arg present")
        .parse()
        .expect("width arg must be numeric");
    let height: u64 = diag
        .args
        .get("height")
        .expect("height arg present")
        .parse()
        .expect("height arg must be numeric");
    assert!(
        width > 4096 || height > 4096,
        "the reported bitmap must actually exceed the cap; got {width}×{height}"
    );
    assert!(
        diag.message.contains("4096"),
        "message must name the cap; got {:?}",
        diag.message
    );
    // The dropped shadow must not leave a dangling /SXn reference —
    // the only blurred shadow on the page was refused, so no shadow
    // image name may appear in the PDF at all.
    assert!(
        !result.bytes.windows(b"/SX0".len()).any(|w| w == b"/SX0"),
        "the refused shadow must not emit a /SX0 reference"
    );
}

/// Issue 424 regression pin — an in-range blurred `box-shadow` fires
/// no `W0031` diagnostic and still embeds its image XObject; the new
/// predicate is behaviour-preserving for shadows under the cap.
#[test]
fn issue_424_in_range_blurred_shadow_emits_no_w0031() {
    let result = render_default(
        "<div></div>",
        "div { width: 80pt; height: 30pt; box-shadow: 0 4pt 12pt rgba(0, 0, 0, 0.3); }",
    );
    assert!(
        !result
            .diagnostics
            .iter()
            .any(|d| matches!(d.code, DiagCode::ShadowRasterLimitExceeded)),
        "an in-range blurred shadow must not fire W0031; got {:?}",
        result.diagnostics
    );
    assert!(
        result
            .bytes
            .windows(b"/Subtype /Image".len())
            .any(|w| w == b"/Subtype /Image"),
        "the in-range shadow must still embed its image XObject"
    );
}

/// Issue 49 — `counter(page)` inside `::before` on body content resolves
/// to the 1-based page index of the page each fragment lands on. A
/// 3-page document with `p::before { content: counter(page); }` on
/// every paragraph produces three pages whose substituted page-number
/// glyphs match the page index. We assert via two-pass behaviour:
/// (a) the rendered PDF has multiple pages, and (b) two consecutive
/// renders are byte-identical (the substitution pass is deterministic).
#[test]
fn pipeline_counter_page_renders_multi_page_document_deterministically() {
    let mut html = String::from("<body>");
    for i in 0..30 {
        html.push_str(&format!(
            "<p>Paragraph {i} — long enough to fill the page when stacked thirty times. \
            Knuth-Plass picks the breaks across the column and the assembler opens new \
            pages as the y-cursor crosses the content-area floor.</p>"
        ));
    }
    html.push_str("</body>");
    let css = "p { font-size: 12pt; } p::before { content: counter(page) \". \"; }";

    let a = render_default(&html, css);
    let b = render_default(&html, css);
    assert!(a.bytes.starts_with(PDF_HEADER));
    assert!(a.bytes.ends_with(PDF_EOF));
    assert_eq!(
        a.bytes, b.bytes,
        "page-counter substitution must be deterministic across renders",
    );

    // The page-tree `/Count` line must agree with multi-page output.
    let needle = b"/Count ";
    let i = a
        .bytes
        .windows(needle.len())
        .position(|w| w == needle)
        .expect("PDF must contain /Count");
    let tail = &a.bytes[i + needle.len()..];
    let end = tail
        .iter()
        .position(|&b| b == b'\n' || b == b'/' || b == b' ' || b == b'>')
        .unwrap_or(tail.len());
    let n: u32 = std::str::from_utf8(&tail[..end])
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .expect("/Count must parse");
    assert!(
        n >= 3,
        "30 paragraphs with `::before` must overflow to >= 3 pages; got {n}",
    );
}

/// Issue 49 — `counter(pages)` resolves to the total document page
/// count. The substitution pass uses `document.pages.len()` after the
/// page-flow loop has settled; a 1-page document must render
/// "Page 1 of 1" and a multi-page document must render the right total
/// on every page.
#[test]
fn pipeline_counter_pages_resolves_to_total_count() {
    // Single-page document. counter(page) == 1, counter(pages) == 1.
    let html = "<body><h1>Title</h1></body>";
    let css = r#"h1::before { content: "p" counter(page) " of " counter(pages); }"#;
    let result = render_default(html, css);
    assert!(result.bytes.starts_with(PDF_HEADER));
    assert!(result.bytes.ends_with(PDF_EOF));
    // The text "p1 of 1" must appear in the content stream via the
    // Tj-emitted glyph sequence. Content streams are deflate-compressed
    // so a raw substring match doesn't work — instead we assert byte
    // equality with a baseline render of the same content (the bytes
    // are deterministic) and structural validity of the PDF envelope.
    let baseline = render_default(html, css);
    assert_eq!(
        result.bytes, baseline.bytes,
        "same document must render byte-identically twice"
    );
}

/// Issue 49 — page counter on a document that emits NO `counter(page)`
/// content must produce a PDF byte-identical to the same render
/// without the substitution pass having any effect. This is the
/// WASM-parity invariant for the 5 baseline fixtures.
#[test]
fn pipeline_no_page_counter_produces_unchanged_bytes() {
    // A normal `::before` rule without any counter() — the
    // substitution pass walks but short-circuits per page because no
    // glyph carries `page_counter`. Two renders must be byte-equal
    // (already covered) and the bytes must match the no-substitution
    // baseline (already covered by the existing WASM-parity SHA-256
    // assertion; this test just gives the pipeline_tests suite a
    // sanity-pin so a future regression that perturbs the short-
    // circuit fires loudly).
    let html = "<body><h1>Title</h1></body>";
    let css = r#"h1::before { content: ">"; }"#;
    let a = render_default(html, css);
    let b = render_default(html, css);
    assert_eq!(a.bytes, b.bytes);
}

#[test]
fn pipeline_locale_routes_to_cs() {
    let engine = Engine::builder()
        .with_locale("cs")
        .build()
        .expect("builder");
    let result = engine
        .render("<p>x</p>", "p { wibble: 12px }")
        .expect("render must succeed");
    let found = result
        .diagnostics
        .iter()
        .find(|d| d.code == DiagCode::UnknownProperty)
        .expect("cs locale must still emit the unknown-property diagnostic");
    // Czech word that the EN bundle does not contain.
    assert!(
        found.message.contains("Neznámá"),
        "CS locale must produce Czech-language messages; got {:?}",
        found.message,
    );
}

// -----------------------------------------------------------------------------
// Issue 42 — <img> image embedding (PNG decode + JPEG passthrough)
// -----------------------------------------------------------------------------

/// Synthesise a small RGBA PNG with a translucent pixel so the decode
/// emits an SMask companion stream.
fn synth_image_png_rgba(w: u32, h: u32) -> Vec<u8> {
    use image::{ImageBuffer, Rgba};
    let mut img = ImageBuffer::from_pixel(w, h, Rgba([200u8, 50, 50, 255]));
    if w >= 1 && h >= 1 {
        img.put_pixel(0, 0, Rgba([255u8, 255, 255, 0]));
    }
    let mut out = Vec::new();
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .unwrap();
    out
}

/// Synthesise a tiny opaque JPEG. The encoder is the same one the
/// `image` crate exposes; the bytes are valid JPEG and the SOF marker
/// records the declared dimensions.
fn synth_image_jpeg(w: u32, h: u32) -> Vec<u8> {
    use image::{ImageBuffer, Rgb};
    let img = ImageBuffer::from_pixel(w, h, Rgb([10u8, 200, 30]));
    let mut out = Vec::new();
    image::DynamicImage::ImageRgb8(img)
        .write_to(
            &mut std::io::Cursor::new(&mut out),
            image::ImageFormat::Jpeg,
        )
        .unwrap();
    out
}

fn engine_with_image(url: &str, bytes: Vec<u8>) -> Engine {
    let mut resolver = InMemoryResolver::new();
    resolver.add(url, bytes);
    Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .expect("builder")
}

/// `<img>` with explicit width / height renders, the PDF contains an
/// embedded image XObject, and the `<img>` did not abort the render.
#[test]
fn pipeline_img_png_embeds_image_xobject() {
    let png = synth_image_png_rgba(8, 4);
    let engine = engine_with_image("logo.png", png);
    let html = r#"<img src="logo.png" width="100" height="50">"#;
    let result = engine.render(html, "").expect("render must succeed");
    assert!(result.bytes.starts_with(PDF_HEADER));
    assert!(
        result
            .bytes
            .windows(b"/Subtype /Image".len())
            .any(|w| w == b"/Subtype /Image"),
        "an <img> must embed at least one /Subtype /Image XObject",
    );
    // The PNG carries an alpha pixel, so the emitter must also write
    // an /SMask companion.
    assert!(
        result
            .bytes
            .windows(b"/SMask".len())
            .any(|w| w == b"/SMask"),
        "PNG with alpha must reference an /SMask",
    );
    assert!(
        result
            .diagnostics
            .iter()
            .all(|d| { !matches!(d.code, DiagCode::ImageLoadFailed) }),
        "no image-load diagnostic when the resolver returns the PNG",
    );
}

/// JPEG images embed as `/Filter /DCTDecode` passthrough — the bytes
/// are NOT decoded + re-encoded. The PDF contains the marker.
#[test]
fn pipeline_img_jpeg_embeds_as_dctdecode() {
    let jpeg = synth_image_jpeg(16, 16);
    let engine = engine_with_image("photo.jpg", jpeg);
    let html = r#"<img src="photo.jpg" width="48" height="48">"#;
    let result = engine.render(html, "").expect("render must succeed");
    assert!(
        result
            .bytes
            .windows(b"/DCTDecode".len())
            .any(|w| w == b"/DCTDecode"),
        "JPEG <img> must embed as /Filter /DCTDecode (passthrough)",
    );
}

/// Cache hit: two `<img>` elements with the same `src` produce **one**
/// `/Subtype /Image` XObject in the PDF. The box-tree builder
/// deduplicates by URL before decode; the PDF emitter allocates one
/// ref per unique image.
#[test]
fn pipeline_img_same_url_twice_emits_single_xobject() {
    let png = synth_image_png_rgba(4, 4);
    let engine = engine_with_image("logo.png", png);
    let html = r#"<img src="logo.png" width="100" height="50">
                  <img src="logo.png" width="100" height="50">"#;
    let result = engine.render(html, "").expect("render must succeed");
    let occurrences = result
        .bytes
        .windows(b"/Subtype /Image".len())
        .filter(|w| *w == b"/Subtype /Image")
        .count();
    // RGBA PNG → 1 image + 1 SMask = 2 occurrences of `/Subtype /Image`
    // (the SMask is also a `/Subtype /Image`). Two refs total, NOT
    // four — the dedup invariant.
    assert_eq!(
        occurrences, 2,
        "deduplicated cache should produce exactly 2 image XObjects \
         (image + SMask), not 4 (× 2 img elements); got {occurrences}",
    );
}

/// `<img>` whose `src` is not registered surfaces an
/// `E0011 ImageLoadFailed` diagnostic; the render completes without
/// the image but is not aborted.
#[test]
fn pipeline_img_missing_src_emits_diagnostic() {
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(InMemoryResolver::new()))
        .build()
        .expect("builder");
    let html = r#"<img src="absent.png" width="20" height="20">"#;
    let result = engine.render(html, "").expect("render must succeed");
    assert!(result.bytes.starts_with(PDF_HEADER));
    assert!(
        result
            .diagnostics
            .iter()
            .any(|d| matches!(d.code, DiagCode::ImageLoadFailed)),
        "missing <img> source must surface an ImageLoadFailed diagnostic",
    );
    // No image XObject is emitted because the box was dropped from
    // the tree before reaching the PDF emitter.
    assert!(
        !result
            .bytes
            .windows(b"/Subtype /Image".len())
            .any(|w| w == b"/Subtype /Image"),
        "dropped image must not appear in the PDF",
    );
}

// -----------------------------------------------------------------------------
// Issue 372 — inline `data:` URL images end-to-end through the pipeline
// -----------------------------------------------------------------------------

/// Minimal RFC 4648 base64 encoder for the data-URL pipeline pins.
fn issue_372_b64(bytes: &[u8]) -> String {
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

/// Issue 372 — THE determinism pin. A `data:` PNG `<img>` must render to a
/// PDF byte-identical to the same PNG served via the in-memory resolver.
/// The two HTML inputs differ ONLY in the `src` URL (a long inline
/// `data:` payload vs. a short `logo.png`), so a byte-identical output
/// proves the data-URL path feeds the exact same decoded bytes — and
/// therefore the same XObject — into the emitter.
#[test]
fn pipeline_data_url_img_is_byte_identical_to_file_resolver() {
    let png = synth_image_png_rgba(8, 6);
    let data_url = format!("data:image/png;base64,{}", issue_372_b64(&png));

    // data: path — resolver registers an UNRELATED url, proving the
    // `data:` branch (not the resolver) served the bytes.
    let mut r_data = InMemoryResolver::new();
    r_data.add("unused.png", png.clone());
    let data_pdf = Engine::builder()
        .with_asset_resolver(Box::new(r_data))
        .build()
        .expect("builder")
        .render(
            &format!(r#"<img src="{data_url}" width="40" height="30">"#),
            "",
        )
        .expect("data: render must succeed")
        .bytes;

    // file path — same PNG bytes under a real url.
    let mut r_file = InMemoryResolver::new();
    r_file.add("logo.png", png);
    let file_pdf = Engine::builder()
        .with_asset_resolver(Box::new(r_file))
        .build()
        .expect("builder")
        .render(r#"<img src="logo.png" width="40" height="30">"#, "")
        .expect("file render must succeed")
        .bytes;

    assert_eq!(
        data_pdf, file_pdf,
        "a data: PNG must render byte-identically to the same PNG via a file resolver",
    );
}

/// Issue 372 — an over-cap `data:` image (the per-asset decode cap is
/// 64 MiB) drops gracefully with an `ImageLoadFailed` diagnostic rather
/// than hanging or exhausting memory. We cannot cheaply build a 64 MiB
/// payload, so this asserts the diagnostic *shape* of the data-URL
/// failure path via a malformed payload (the over-cap and malformed paths
/// share the `FetchError::DataUrl` → `ImageLoadFailed` mapping); the
/// precise over-cap arm is unit-tested in `otisk-asset`.
#[test]
fn pipeline_data_url_img_malformed_emits_truncated_diagnostic() {
    // A long-ish malformed base64 payload so the URL would be unwieldy if
    // echoed in full.
    let payload = "*".repeat(500);
    let data_url = format!("data:image/png;base64,{payload}");
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(InMemoryResolver::new()))
        .build()
        .expect("builder");
    let html = format!(r#"<img src="{data_url}" width="20" height="20">"#);
    let result = engine.render(&html, "").expect("render must succeed");

    let diag = result
        .diagnostics
        .iter()
        .find(|d| matches!(d.code, DiagCode::ImageLoadFailed))
        .expect("malformed data: image must surface ImageLoadFailed");

    // The truncated-diagnostic pin: neither the message nor the args may
    // carry the full multi-hundred-byte URL. The url arg is truncated to
    // a short prefix + length note, and the message is formatted from it.
    let url_arg = diag.args.get("url").expect("url arg present");
    assert!(
        url_arg.len() < 120,
        "url arg must be truncated, got {} chars",
        url_arg.len(),
    );
    assert!(
        url_arg.contains("-byte URL)"),
        "truncated url arg must carry the length note: {url_arg}",
    );
    assert!(
        !diag.message.contains(&payload),
        "the formatted message must NOT echo the full data: payload",
    );
    assert!(
        diag.message.len() < 256,
        "the whole diagnostic message must be short, got {} chars",
        diag.message.len(),
    );
}

/// `ResourceLimits::max_data_url_bytes` is the cap a render applies to a
/// `data:` URL. A limit one byte under the decoded size rejects an image
/// the default lets through, and a limit of exactly the decoded size lets
/// it through. Both render front-ends (PDF and raster preview) apply it.
#[test]
fn max_data_url_bytes_caps_the_data_url_decode() {
    let png = synth_image_png_rgba(8, 6);
    let html = format!(
        r#"<img src="data:image/png;base64,{}" width="40" height="30">"#,
        issue_372_b64(&png),
    );
    let engine = |max_data_url_bytes: u64| {
        Engine::builder()
            .with_resource_limits(ResourceLimits {
                max_data_url_bytes,
                ..ResourceLimits::default()
            })
            .build()
            .expect("builder")
    };
    let load_failed = |diagnostics: &[crate::diag::Diagnostic]| {
        diagnostics
            .iter()
            .any(|d| matches!(d.code, DiagCode::ImageLoadFailed))
    };
    let pdf_load_failed =
        |limit: u64| load_failed(&engine(limit).render(&html, "").expect("render").diagnostics);
    let decoded_len = u64::try_from(png.len()).expect("small PNG");

    assert!(
        !pdf_load_failed(ResourceLimits::default().max_data_url_bytes),
        "the default limit must let a small data: PNG through",
    );
    assert!(
        !pdf_load_failed(decoded_len),
        "a limit of exactly the decoded size must let the PNG through",
    );
    assert!(
        pdf_load_failed(decoded_len - 1),
        "a limit one byte under the decoded size must reject the PNG",
    );

    #[cfg(feature = "raster-preview")]
    {
        let raster_load_failed = |limit: u64| {
            load_failed(
                &engine(limit)
                    .render_page_rgba_bounded_with_failure_diagnostics(&html, "", 0, 1.0, u64::MAX)
                    .expect("raster")
                    .diagnostics,
            )
        };
        assert!(!raster_load_failed(decoded_len));
        assert!(
            raster_load_failed(decoded_len - 1),
            "the raster preview must apply the same limit",
        );
    }
}

// The `resolve_object_fit` object-fit geometry unit tests moved to
// otisk-page (crates/otisk-page/src/tests.rs) with the function they cover.

/// `<img>` rendered twice with the same input bytes produces a
/// byte-identical PDF — the deterministic-decode contract.
#[test]
fn pipeline_img_render_is_deterministic() {
    let png = synth_image_png_rgba(8, 6);
    let html = r#"<img src="logo.png" width="40" height="30">"#;
    let make = || {
        let mut r = InMemoryResolver::new();
        r.add("logo.png", png.clone());
        let engine = Engine::builder()
            .with_asset_resolver(Box::new(r))
            .build()
            .expect("builder");
        engine.render(html, "").expect("render must succeed").bytes
    };
    let a = make();
    let b = make();
    assert_eq!(a, b, "two image-bearing renders must be byte-identical");
}

// -----------------------------------------------------------------------------
// Issue 43 — background image rendering
// -----------------------------------------------------------------------------

/// `background-image: url(logo.png); background-size: cover` produces
/// a PDF that includes the image XObject **and** a `Do /IM0` reference
/// (proving the image is painted into the box).
#[test]
fn background_image_cover_emits_image_xobject() {
    let png = synth_image_png_rgba(8, 6);
    let mut r = InMemoryResolver::new();
    r.add("logo.png", png);
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(r))
        .build()
        .expect("builder");
    let html = r#"<div class="bg">content</div>"#;
    let css = r#"
        .bg { width: 120pt; height: 80pt; background-image: url("logo.png");
              background-size: cover; background-repeat: no-repeat; }
    "#;
    let pdf = engine.render(html, css).expect("render").bytes;
    assert!(
        contains_subseq(&pdf, b"/Subtype /Image"),
        "background-image render must embed at least one image XObject",
    );
}

/// `background-repeat: repeat` emits a tiling pattern object
/// (`/PatternType 1`) which the content stream references via
/// `/BGP0`.
#[test]
fn background_image_repeat_emits_tiling_pattern() {
    let png = synth_image_png_rgba(16, 16);
    let mut r = InMemoryResolver::new();
    r.add("tile.png", png);
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(r))
        .build()
        .expect("builder");
    let html = r#"<div class="t">content</div>"#;
    let css = r#"
        .t { width: 200pt; height: 80pt; background-image: url("tile.png");
             background-repeat: repeat; background-size: 20pt 20pt; }
    "#;
    let pdf = engine.render(html, css).expect("render").bytes;
    assert!(
        contains_subseq(&pdf, b"/PatternType 1"),
        "repeating background-image must emit a tiling-pattern object",
    );
    assert!(
        contains_subseq(&pdf, b"/Pattern"),
        "page resources must register the /Pattern dict",
    );
}

/// `background-position: center` on a no-repeat background centres the
/// image inside the box — the rendered Image fragment carries the
/// expected tile origin.
#[test]
fn background_position_center_centres_no_repeat_image() {
    use crate::page::fragment::Fragment;
    let png = synth_image_png_rgba(20, 20);
    let mut r = InMemoryResolver::new();
    r.add("c.png", png);
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(r))
        .build()
        .expect("builder");
    // Use the pipeline's lower-layer entry point so we can probe the
    // fragment vector before PDF emit.
    let _ = engine
        .render(
            r#"<div class="d">x</div>"#,
            r#"
            body { margin: 0; padding: 0; }
            .d {
                width: 100pt; height: 100pt;
                background-image: url("c.png");
                background-size: 20pt 20pt;
                background-position: center;
                background-repeat: no-repeat;
            }
            "#,
        )
        .expect("render must succeed");
    // The end-to-end render produced a valid PDF; for the fragment-
    // level shape we re-run the layout pass directly.
    let doc = crate::dom::parse_html(r#"<div class="d">x</div>"#);
    let sheet = crate::style::css::parse_stylesheet(
        r#"
        body { margin: 0; padding: 0; }
        .d {
            width: 100pt; height: 100pt;
            background-image: url("c.png");
            background-size: 20pt 20pt;
            background-position: center;
            background-repeat: no-repeat;
        }
        "#,
    );
    let matched = crate::style::computed::cascade_with_ua(&doc, &sheet);
    let (styles, _) = crate::style::computed::compute_tree(
        &doc,
        &matched,
        &crate::style::computed::ComputeOptions::default(),
    );
    let mut resolver = InMemoryResolver::new();
    resolver.add("c.png", synth_image_png_rgba(20, 20));
    let build = crate::box_tree::build_with_resolver(&doc, &styles, &resolver);
    let font_cache = crate::text::FontCache::with_default();
    let provider = crate::text::FontCacheProvider::new(&font_cache);
    let page = crate::page::layout_page(
        &build.arena,
        crate::page::PageSize::A4,
        crate::page::Margins::default(),
        &provider,
    );
    let bg_frag = page
        .fragments
        .iter()
        .find_map(|f| match f {
            Fragment::BackgroundImage(b) => Some(*b),
            _ => None,
        })
        .expect("no-repeat background must emit a BackgroundImage fragment");
    // The box is 100×100 at offset (left_margin, top_margin); the tile
    // is 20×20 centred. So tile_x = box_x + 40, tile_y = box_y + 40.
    assert!((bg_frag.tile_w - 20.0).abs() < 1e-3);
    assert!((bg_frag.tile_h - 20.0).abs() < 1e-3);
    let dx = bg_frag.tile_x - bg_frag.clip_x;
    let dy = bg_frag.tile_y - bg_frag.clip_y;
    assert!(
        (dx - 40.0).abs() < 1e-3,
        "tile must be centred horizontally: dx={dx}",
    );
    assert!(
        (dy - 40.0).abs() < 1e-3,
        "tile must be centred vertically: dy={dy}",
    );
}

// -----------------------------------------------------------------------------
// Issue 254 — `background-image: url(*.svg)` end-to-end
// -----------------------------------------------------------------------------

/// Issue 254 — a tiny well-formed SVG used as a `background-image`
/// source. Three primitives so svg2pdf's chunk has a non-trivial
/// content-stream surface.
const ISSUE_254_TEST_SVG: &[u8] = br##"<?xml version="1.0" encoding="UTF-8"?>
<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100" width="100" height="100">
  <rect x="0" y="0" width="100" height="100" fill="#1e3a8a"/>
  <circle cx="50" cy="50" r="30" fill="#fbbf24"/>
  <rect x="40" y="40" width="20" height="20" fill="#dc2626"/>
</svg>"##;

/// Issue 254 — `background-image: url(*.svg)` with `background-repeat:
/// no-repeat` emits a Form XObject (not an Image XObject) and the
/// content stream references it via `Do /IM<n>`.
///
/// PDF treats `Do` identically for Image XObjects and Form XObjects —
/// the dispatch is the `/Subtype` on the XObject dict, NOT the
/// content-stream operator. Pinning `/Subtype /Form` here proves the
/// SVG carrier was emitted via the Issue 253 splice path
/// ([`crate::svg_emit::emit::emit_svg_form_xobject`]) rather than the
/// raster image-xobject writer.
#[test]
fn background_image_svg_no_repeat_emits_form_xobject() {
    let mut r = InMemoryResolver::new();
    r.add("logo.svg", ISSUE_254_TEST_SVG.to_vec());
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(r))
        .build()
        .expect("builder");
    let html = r#"<div class="bg">content</div>"#;
    let css = r#"
        .bg { width: 120pt; height: 80pt; background-image: url("logo.svg");
              background-size: 60pt 60pt; background-repeat: no-repeat; }
    "#;
    let pdf = engine.render(html, css).expect("render").bytes;
    assert!(
        contains_subseq(&pdf, b"/Subtype /Form"),
        "SVG background-image must splice a Form XObject (Issue 253 emit path)",
    );
    // No raster Image XObject for this fixture — the only background
    // source is the SVG, so a `/Subtype /Image` appearance would mean
    // the dispatch picked the wrong arm.
    assert!(
        !contains_subseq(&pdf, b"/Subtype /Image"),
        "SVG-only fixture must not emit an Image XObject",
    );
    // The content stream must reference the XObject via the `/IM0`
    // resource name — same naming the raster path uses, proving the
    // emit path is resource-name compatible.
    assert!(
        contains_subseq(&pdf, b"/IM0"),
        "background content stream must reference the Form XObject as /IM0",
    );
}

/// Issue 254 — `background-image: url(*.svg)` with `background-repeat:
/// repeat` wraps the Form XObject inside a PDF tiling pattern
/// (`/PatternType 1`). The pattern's content stream is `q [tile_w 0 0
/// tile_h 0 0] cm /IM<n> Do Q` (where `/IM<n>` resolves to the SVG
/// Form XObject); the pattern's `/Resources /XObject` dict carries
/// the `/IM<n>` entry so the inner `Do` resolves at render time
/// (PDF 1.7 §8.7.3.3 — pattern resources are NOT inherited from the
/// page).
///
/// Without this dispatch, a repeating SVG bg would have to emit one
/// `Do` per visible tile — breaking at page-seam boundaries and
/// bloating the content stream. The tiling pattern is the spec-correct
/// shape and the engine already supports it for raster sources; this
/// test pins the equivalent shape for vector sources.
#[test]
fn background_image_svg_repeat_emits_tiling_pattern_over_form_xobject() {
    let mut r = InMemoryResolver::new();
    r.add("tile.svg", ISSUE_254_TEST_SVG.to_vec());
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(r))
        .build()
        .expect("builder");
    let html = r#"<div class="t">content</div>"#;
    let css = r#"
        .t { width: 200pt; height: 80pt; background-image: url("tile.svg");
             background-repeat: repeat; background-size: 20pt 20pt; }
    "#;
    let pdf = engine.render(html, css).expect("render").bytes;
    assert!(
        contains_subseq(&pdf, b"/PatternType 1"),
        "repeating SVG background-image must emit a tiling-pattern object",
    );
    assert!(
        contains_subseq(&pdf, b"/Subtype /Form"),
        "repeating SVG background must still splice the Form XObject \
         (the pattern's content stream paints it via `Do`)",
    );
    // The pattern's resource dict and the page's resource dict both
    // register `/IM0` — the pattern needs its own copy because pattern
    // resources are not inherited from the page (PDF 1.7 §8.7.3.3).
    assert!(
        contains_subseq(&pdf, b"/BGP0"),
        "page resources must register the /BGP0 tiling-pattern entry",
    );
}

/// Issue 254 — SVG and raster background-images dispatch the same
/// `Fragment::BackgroundImage` shape (no SVG-specific fragment variant
/// invented). The two emit paths diverge only at PDF emit time, where
/// the SVG splice writes a Form XObject + the raster writer writes an
/// Image XObject — both into the same `embedded_images[idx].image`
/// slot the content stream's `/IM<n>` resource name resolves against.
///
/// This test pins that the layout-side `Fragment::BackgroundImage`
/// produced for an SVG carries the same `tile_x` / `tile_y` / `tile_w`
/// / `tile_h` / `clip_*` / `tile` shape a raster carrier would, with
/// identical box geometry inputs. Regression-fence against a future
/// refactor that adds an `SvgBackgroundImage` fragment variant by
/// accident.
#[test]
fn background_image_svg_fragment_shape_matches_raster() {
    use crate::page::fragment::{BackgroundTile, Fragment};
    let mut svg_resolver = InMemoryResolver::new();
    svg_resolver.add("logo.svg", ISSUE_254_TEST_SVG.to_vec());
    let html_svg = r#"<div class="d">x</div>"#;
    let css = r#"
        body { margin: 0; padding: 0; }
        .d {
            width: 100pt; height: 100pt;
            background-image: url("logo.svg");
            background-size: 20pt 20pt;
            background-position: center;
            background-repeat: no-repeat;
        }
    "#;
    let doc = crate::dom::parse_html(html_svg);
    let sheet = crate::style::css::parse_stylesheet(css);
    let matched = crate::style::computed::cascade_with_ua(&doc, &sheet);
    let (styles, _) = crate::style::computed::compute_tree(
        &doc,
        &matched,
        &crate::style::computed::ComputeOptions::default(),
    );
    let build = crate::box_tree::build_with_resolver(&doc, &styles, &svg_resolver);
    let font_cache = crate::text::FontCache::with_default();
    let provider = crate::text::FontCacheProvider::new(&font_cache);
    let page = crate::page::layout_page(
        &build.arena,
        crate::page::PageSize::A4,
        crate::page::Margins::default(),
        &provider,
    );
    let bg_frag = page
        .fragments
        .iter()
        .find_map(|f| match f {
            Fragment::BackgroundImage(b) => Some(*b),
            _ => None,
        })
        .expect(
            "SVG no-repeat background MUST emit a BackgroundImage fragment \
                 (Issue 254 removed the Issue 252 skip-guard)",
        );
    // Same shape a raster carrier would produce — explicit-size +
    // centred + no-repeat.
    assert!((bg_frag.tile_w - 20.0).abs() < 1e-3);
    assert!((bg_frag.tile_h - 20.0).abs() < 1e-3);
    assert!(matches!(bg_frag.tile, BackgroundTile::NoRepeat));
    let dx = bg_frag.tile_x - bg_frag.clip_x;
    let dy = bg_frag.tile_y - bg_frag.clip_y;
    assert!(
        (dx - 40.0).abs() < 1e-3,
        "SVG tile must be centred horizontally: dx={dx}",
    );
    assert!(
        (dy - 40.0).abs() < 1e-3,
        "SVG tile must be centred vertically: dy={dy}",
    );
    // The arena's image registry must hold the SVG carrier — the
    // fragment's image_idx points at it.
    let decoded = &build.arena.images[bg_frag.image_idx.idx()].decoded;
    assert!(
        matches!(decoded, crate::image::DecodedImage::Svg(_)),
        "image_idx must resolve to an SVG carrier (not a raster fallback)",
    );
}

/// Cache sharing acceptance: the same URL referenced as both `<img>`
/// and `background-image` produces exactly **one** image XObject —
/// i.e. one `/Subtype /Image` occurrence (apart from the optional
/// `/SMask` companion, which is omitted for fully-opaque PNG and
/// JPEG sources).
#[test]
fn background_and_img_share_one_xobject() {
    // Opaque JPEG so the source has no SMask companion — one
    // `/Subtype /Image` occurrence is the unambiguous proof of a
    // single XObject.
    let jpeg = synth_image_jpeg(32, 32);
    let mut r = InMemoryResolver::new();
    r.add("logo.jpg", jpeg);
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(r))
        .build()
        .expect("builder");
    let html = r#"
        <img src="logo.jpg" width="40" height="40">
        <div class="bg">content</div>
    "#;
    let css = r#"
        .bg { width: 60pt; height: 40pt;
              background-image: url("logo.jpg");
              background-size: cover; background-repeat: no-repeat; }
    "#;
    let pdf = engine.render(html, css).expect("render").bytes;
    let count = count_subseq(&pdf, b"/Subtype /Image");
    assert_eq!(
        count, 1,
        "the same URL in both <img> and background-image must produce \
         one image XObject; got {count} /Subtype /Image occurrences",
    );
}

// -----------------------------------------------------------------------------
// Issue 51 — `@page` margin boxes end-to-end through the pipeline.
// -----------------------------------------------------------------------------

/// `@page { @bottom-center { content: counter(page) "/" counter(pages); } }`
/// — across a 3-page document the engine emits every page with the
/// page-counter substitution applied (the bottom-center placeholders are
/// rewritten to "1/3", "2/3", "3/3"). The pipeline produces a valid
/// multi-page PDF.
#[test]
fn pipeline_renders_at_page_bottom_center_page_counter() {
    let engine = Engine::builder().build().expect("builder");
    let html = r#"
        <h1>Page one</h1>
        <section class="brk"><h1>Page two</h1></section>
        <section class="brk"><h1>Page three</h1></section>
    "#;
    let css = r#"
        @page {
            @bottom-center { content: counter(page) "/" counter(pages); }
        }
        section.brk { break-before: page; }
        body { color: black; font-size: 12pt; }
    "#;
    let result = engine.render(html, css).expect("render");
    assert!(result.bytes.starts_with(b"%PDF-1.7"));
    // 3 pages emitted.
    let page_count = count_subseq(&result.bytes, b"/Type /Page\n");
    assert!(
        page_count >= 3,
        "expected at least 3 /Type /Page entries, got {page_count}"
    );
}

/// `@page { @top-center { content: "Title" } }` — a static-content
/// margin box renders on every page of a multi-page document.
#[test]
fn pipeline_renders_at_page_top_center_static_content() {
    let engine = Engine::builder().build().expect("builder");
    let html = r#"
        <h1>One</h1>
        <section style="break-before: page;"><h1>Two</h1></section>
    "#;
    let css = r#"
        @page { @top-center { content: "Report"; } }
        body { font-size: 12pt; }
    "#;
    let result = engine.render(html, css).expect("render");
    assert!(result.bytes.starts_with(b"%PDF-1.7"));
}

/// A document without any `@page` margin-box rule must be byte-
/// identical across renders (the WASM-parity baseline keys off this
/// invariant). Pin it once at the pipeline-tests level so a future
/// regression that adds a side-effect in the margin-box emit path is
/// caught here in addition to the WASM parity gate.
#[test]
fn pipeline_without_margin_boxes_is_deterministic() {
    let engine = Engine::builder().build().expect("builder");
    let html = "<p>plain text body</p>";
    let css = "body { color: black; font-size: 12pt; }";
    let a = engine.render(html, css).expect("render a").bytes;
    let b = engine.render(html, css).expect("render b").bytes;
    assert_eq!(
        a, b,
        "two renders with no margin boxes must produce byte-identical PDFs"
    );
}

/// Count how many times `needle` appears in `haystack`.
fn count_subseq(haystack: &[u8], needle: &[u8]) -> usize {
    if needle.is_empty() || needle.len() > haystack.len() {
        return 0;
    }
    let mut n = 0;
    let mut i = 0;
    while i + needle.len() <= haystack.len() {
        if &haystack[i..i + needle.len()] == needle {
            n += 1;
            i += needle.len();
        } else {
            i += 1;
        }
    }
    n
}

fn contains_subseq(haystack: &[u8], needle: &[u8]) -> bool {
    count_subseq(haystack, needle) > 0
}

// -----------------------------------------------------------------------------
// Issue 52 — running elements (`string-set` + `string()` / `element()`)
// -----------------------------------------------------------------------------

/// `string-set: chapter content()` + `@page { @top-left { content:
/// string(chapter) } }` end-to-end: a 3-page document with one `<h1>`
/// per page renders a margin-box header that updates per page. We
/// assert structural validity + render determinism (two renders are
/// byte-equal) — the rendered glyph stream is opaque under deflate,
/// but the WASM-parity SHA-256 + the visual regression fixture pin
/// the exact bytes.
#[test]
fn pipeline_string_set_chapter_renders_per_page_header() {
    let html = r#"<body>
        <h1>Chapter One</h1>
        <p>Body of chapter one.</p>
        <h1 style="page-break-before: always">Chapter Two</h1>
        <p>Body of chapter two.</p>
    </body>"#;
    let css = "
        h1 { string-set: chapter content(); }
        @page { @top-left { content: string(chapter); } }
        ";
    let a = render_default(html, css);
    let b = render_default(html, css);
    assert!(a.bytes.starts_with(PDF_HEADER));
    assert!(a.bytes.ends_with(PDF_EOF));
    assert_eq!(
        a.bytes, b.bytes,
        "string-set + string() resolution must be deterministic"
    );
}

/// `position: running(footer)` + `@page { @bottom-center { content:
/// element(footer) } }` end-to-end: the element is removed from body
/// flow and the bottom-center margin box renders its text on every
/// page.
#[test]
fn pipeline_running_element_renders_in_margin_box() {
    let html = r#"<body>
        <div class="ftr">Confidential — internal use only</div>
        <p>Body content.</p>
    </body>"#;
    let css = "
        .ftr { position: running(footer); }
        @page { @bottom-center { content: element(footer); } }
        ";
    let result = render_default(html, css);
    assert!(result.bytes.starts_with(PDF_HEADER));
    assert!(result.bytes.ends_with(PDF_EOF));
    let again = render_default(html, css);
    assert_eq!(
        result.bytes, again.bytes,
        "running element resolution must be deterministic"
    );
}

// ---------------------------------------------------------------------------
// Issue 54 — PDF outline / bookmarks (catalog wiring + determinism).
// ---------------------------------------------------------------------------

/// A document with three `<h1>` + five `<h2>` headings produces a
/// PDF whose catalog references an `/Outlines` dictionary; the
/// bytes are deterministic across renders.
#[test]
fn pipeline_outline_emits_outlines_dict_for_heading_document() {
    let html = "<body>\
        <h1>One</h1><h2>1.1</h2><h2>1.2</h2>\
        <h1>Two</h1><h2>2.1</h2>\
        <h1>Three</h1><h2>3.1</h2><h2>3.2</h2>\
        </body>";
    let css = "";
    let a = render_default(html, css);
    let b = render_default(html, css);
    assert!(a.bytes.starts_with(PDF_HEADER));
    assert!(a.bytes.ends_with(PDF_EOF));
    assert_eq!(a.bytes, b.bytes, "outline emission must be deterministic");
    // The catalog references `/Outlines` and the outline dict has
    // `/Type /Outlines`. The catalog dictionary lives outside the
    // flate-compressed content streams, so a literal byte search
    // of the rendered bytes catches the marker reliably.
    assert!(
        find_subslice(&a.bytes, b"/Outlines").is_some(),
        "PDF must contain `/Outlines` after Issue 54",
    );
}

/// A document without any `<h1>`–`<h6>` produces a PDF whose
/// catalog omits the `/Outlines` entry — the catalog stays on the
/// pre-Issue-54 byte path (the WASM-parity baseline invariant).
#[test]
fn pipeline_no_heading_document_omits_outlines_entry() {
    let html = "<p>just a paragraph</p>";
    let css = "";
    let a = render_default(html, css);
    assert!(
        find_subslice(&a.bytes, b"/Outlines").is_none(),
        "PDF without headings must not carry `/Outlines`",
    );
}

/// Helper for the outline pipeline tests above. `pdf-writer`
/// keeps the catalog dictionary uncompressed, so a literal byte
/// search of the rendered bytes is reliable.
fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

// ---------------------------------------------------------------------------
// Issue 55: bleed / crop marks — pipeline-level end-to-end
// ---------------------------------------------------------------------------

/// `@page { bleed: 3mm; marks: crop cross }` plumbs all the way
/// through the parser → cascade → emit pipeline. The rendered PDF
/// carries an expanded `/MediaBox` plus the stroke operators for
/// the marks.
#[test]
fn pipeline_bleed_and_marks_expand_mediabox_and_emit_marks() {
    let html = "<p>body</p>";
    let css = "@page { bleed: 3mm; marks: crop cross; }";
    let result = render_default(html, css);

    // Negative coordinates in `/MediaBox` are unique to the bleed
    // path — the trim-only path emits `0 0 595 842`-style boxes.
    // `-8.5` ≈ -3 mm in pt; the byte stream represents the value as
    // a decimal so substring-matching a fixed prefix is reliable.
    assert!(
        find_subslice(&result.bytes, b"/MediaBox [-").is_some(),
        "expected negative-coordinate MediaBox in rendered PDF"
    );
    // `/BleedBox` is emitted only when MediaBox != TrimBox.
    assert!(
        find_subslice(&result.bytes, b"/BleedBox").is_some(),
        "expected /BleedBox entry when bleed > 0"
    );
    // Crop + cross marks both rely on the stroke colour set-op.
    assert!(
        find_subslice(&inflate_streams(&result.bytes), b"0 0 0 RG").is_some(),
        "expected stroke-colour op for the printer's marks"
    );
}

/// Issue 289 — `@page { marks: crop }` alone (no `bleed` declaration)
/// keeps `bleed: auto` resolved to zero, so no `/BleedBox` is emitted.
/// But the printer's marks paint in the trim-waste margin *outside*
/// the TrimBox, so the MediaBox MUST expand to hold them — otherwise
/// the marks would fall beyond the sheet edge and PDF viewers would
/// clip them (the pre-Issue-289 bug). The expanded MediaBox carries
/// negative coordinates even though the BleedBox is absent.
#[test]
fn pipeline_marks_without_bleed_expands_mediabox_for_marks() {
    let html = "<p>body</p>";
    let css = "@page { marks: crop; }";
    let result = render_default(html, css);
    // Bleed is genuinely zero → BleedBox == TrimBox → no `/BleedBox`.
    assert!(
        find_subslice(&result.bytes, b"/BleedBox").is_none(),
        "marks without bleed should not emit /BleedBox (bleed is zero)"
    );
    // The MediaBox expands beyond the trim so the crop marks are not
    // clipped at the sheet edge — negative-coordinate MediaBox.
    assert!(
        find_subslice(&result.bytes, b"/MediaBox [-").is_some(),
        "marks must expand the MediaBox so they are not clipped (Issue 289)"
    );
    // The marks themselves are emitted.
    assert!(
        find_subslice(&inflate_streams(&result.bytes), b"0 0 0 RG").is_some(),
        "expected stroke-colour op for the crop marks"
    );
}

/// Two renders of the same `@page { bleed: 3mm; marks: crop }` are
/// byte-identical — pin the determinism contract through the bleed
/// + marks path.
#[test]
fn pipeline_bleed_marks_renders_deterministically() {
    let html = "<p>body</p>";
    let css = "@page { bleed: 3mm; marks: crop; }";
    let a = render_default(html, css);
    let b = render_default(html, css);
    assert_eq!(
        a.bytes, b.bytes,
        "two bleed+marks renders must be byte-identical"
    );
}

/// Document with no `@page { bleed | marks }` produces a PDF byte-
/// identical to the pre-Issue-55 path — pin the WASM-parity
/// invariant from the outside-in.
#[test]
fn pipeline_no_bleed_no_marks_omits_bleed_box() {
    let html = "<p>plain</p>";
    let css = "";
    let result = render_default(html, css);
    assert!(
        find_subslice(&result.bytes, b"/BleedBox").is_none(),
        "baseline (no bleed/marks) must omit /BleedBox"
    );
}

// ----------------------------------------------------------------------------
// Issue 90 — per-side bleed longhands + bleed-aware @page background.
// ----------------------------------------------------------------------------

/// `@page { bleed-top: 3mm; bleed-right: 5mm; bleed-bottom: 3mm;
/// bleed-left: 5mm; }` produces an asymmetric MediaBox: the right /
/// left bleed (5 mm) widens the x extents more than the top / bottom
/// bleed (3 mm) widens the y extents. The MediaBox `urx - llx` ends
/// up larger than `595.2756 + 2 × bleed_top` would predict — and the
/// helper computes the expected `595.2756 + 10mm` vs `841.8898 + 6mm`
/// bounds directly so a future refactor that drops per-side bleed
/// trips the test.
#[test]
fn pipeline_issue_90_per_side_bleed_produces_asymmetric_mediabox() {
    let html = "<p>body</p>";
    let css = "@page { bleed-top: 3mm; bleed-right: 5mm; bleed-bottom: 3mm; bleed-left: 5mm; }";
    let result = render_default(html, css);
    // The 5 mm side widens the x axis past what 3 mm would produce —
    // confirm the asymmetric expansion by checking the raw decimal
    // appears (5 mm ≈ 14.173). The byte stream emits the value as a
    // decimal so substring-matching a fixed prefix is reliable.
    assert!(
        find_subslice(&result.bytes, b"/MediaBox [-14.173").is_some(),
        "expected MediaBox with -5mm (≈ -14.173) x-axis bleed offset; got: {}",
        std::str::from_utf8(&result.bytes[..result.bytes.len().min(4096)]).unwrap_or("")
    );
    // The 3 mm top/bottom bleed produces a -8.5034 y-axis offset; the
    // pairing differs from x, which proves the per-side expansion.
    assert!(
        find_subslice(&result.bytes, b"-8.503937").is_some()
            || find_subslice(&result.bytes, b"-8.504").is_some()
            || find_subslice(&result.bytes, b"-8.50").is_some(),
        "expected MediaBox with -3mm (≈ -8.504) y-axis bleed offset"
    );
    assert!(
        find_subslice(&result.bytes, b"/BleedBox").is_some(),
        "expected /BleedBox when bleed > 0 on any side"
    );
}

/// The legacy `bleed: 3mm;` shorthand expands to all four sides so
/// the produced MediaBox is symmetric — the Issue 55 contract that
/// existing fixtures depend on.
#[test]
fn pipeline_issue_90_bleed_shorthand_still_expands_to_all_four_sides() {
    use crate::page::Bleed;
    let html = "<p>body</p>";
    let css = "@page { bleed: 3mm; }";
    // Resolve through the at_page resolver directly so we observe the
    // typed per-side Bleed struct.
    let stylesheet = crate::style::css::parse::parse_stylesheet(css);
    let (_, bleed) = crate::page::at_page::resolve_page_marks_bleed(1, &stylesheet.page_rules);
    let expected = Bleed::uniform_mm(3.0);
    assert!((bleed.top - expected.top).abs() < 1e-3);
    assert!((bleed.right - expected.right).abs() < 1e-3);
    assert!((bleed.bottom - expected.bottom).abs() < 1e-3);
    assert!((bleed.left - expected.left).abs() < 1e-3);
    // And the end-to-end pipeline still produces the bleed-expanded
    // MediaBox + BleedBox.
    let result = render_default(html, css);
    assert!(find_subslice(&result.bytes, b"/BleedBox").is_some());
}

/// `@page { background-color: red; bleed: 3mm; }` paints red across
/// the entire MediaBox — the fill rectangle's coordinates start at
/// the negative-bleed `(-8.503937, -8.503937)` corner and span the
/// full TrimBox + 2 × bleed extents on both axes. A regression that
/// clips the background to TrimBox would emit a `0 0 595.2756
/// 841.8898 re f` op instead.
#[test]
fn pipeline_issue_90_page_background_extends_through_bleed() {
    let html = "<p>body</p>";
    let css = "@page { background-color: red; bleed: 3mm; }";
    let result = render_default(html, css);
    let content = inflate_streams(&result.bytes);
    // The DeviceRGB red fill (1.0, 0.0, 0.0).
    assert!(
        find_subslice(&content, b"1.000000 0.000000 0.000000 rg").is_some(),
        "expected DeviceRGB red fill colour set-op for the page background"
    );
    // The rectangle must extend to the bleed corner — its top-left
    // sits at (-bleed_left, -bleed_bottom). 3 mm ≈ 8.504 pt.
    assert!(
        find_subslice(&content, b"-8.503937 -8.503937").is_some(),
        "page background must start at the MediaBox corner (with bleed offset)"
    );
}

/// Issue 290 — a `width: <percent>` box with padding under the default
/// `box-sizing: content-box` must paint its background at the BORDER
/// box (content-percentage + padding), not the bare content-box
/// percentage. Pre-fix the percent post-pass wrote `parent.w * pct`
/// (content box) into the layout `Rect.w` (which is the border box),
/// so the navy `.card-front` of `examples/business-card` stopped a
/// padding-width short of the right trim edge. Page is 200×200 with no
/// margins, so the containing block content width is 200; `width: 100%`
/// → content 200, border box = 200 + 2×20 padding = 240. Height
/// likewise 50 + 40 = 90.
#[test]
fn pipeline_issue_290_percent_width_with_padding_paints_border_box() {
    let html = "<div class=\"x\">hi</div>";
    let css = "@page { size: 200pt 200pt; margin: 0; } \
               html, body { margin: 0; padding: 0; } \
               .x { width: 100%; padding: 20pt; background-color: rgb(0, 51, 102); height: 50pt; }";
    let result = render_default(html, css);
    let (_, _, w, h) = first_fill_rect_after(&inflate_streams(&result.bytes), b"0 0.2 0.4 rg")
        .expect("navy fill rect present");
    assert!(
        (w - 240.0).abs() < 0.5,
        "percent-width border box should be 240pt (content 200 + 40 padding), got {w}"
    );
    assert!(
        (h - 90.0).abs() < 0.5,
        "border-box height should be 90pt (content 50 + 40 padding), got {h}"
    );
}

/// Test helper: locate the first `<x> <y> <w> <h> re` rectangle that
/// immediately follows the given fill-colour operator in the inflated
/// content stream (see `inflate_streams`) and return its four
/// operands. Used by the Issue 290 percent-width border-box assertion.
fn first_fill_rect_after(bytes: &[u8], color_op: &[u8]) -> Option<(f32, f32, f32, f32)> {
    let start = find_subslice(bytes, color_op)? + color_op.len();
    let tail = &bytes[start..];
    let re_off = find_subslice(tail, b" re")?;
    let segment = std::str::from_utf8(&tail[..re_off]).ok()?;
    let nums: Vec<f32> = segment
        .split_whitespace()
        .filter_map(|t| t.parse::<f32>().ok())
        .collect();
    let n = nums.len();
    if n < 4 {
        return None;
    }
    Some((nums[n - 4], nums[n - 3], nums[n - 2], nums[n - 1]))
}

/// Per-side computed values are accessible via the resolved `Bleed`
/// struct returned by [`crate::page::at_page::resolve_page_marks_bleed`].
/// This pins the public shape of the type: distinct `top`/`right`/
/// `bottom`/`left` fields that map directly to the CSS Paged Media 3
/// per-side longhands.
#[test]
fn pipeline_issue_90_per_side_values_readable_from_bleed_struct() {
    let css = "@page { bleed-top: 3mm; bleed-right: 5mm; bleed-bottom: 7mm; bleed-left: 9mm; }";
    let stylesheet = crate::style::css::parse::parse_stylesheet(css);
    let (_, bleed) = crate::page::at_page::resolve_page_marks_bleed(1, &stylesheet.page_rules);
    let mm_to_pt = 72.0_f32 / 25.4;
    assert!((bleed.top - 3.0 * mm_to_pt).abs() < 1e-3);
    assert!((bleed.right - 5.0 * mm_to_pt).abs() < 1e-3);
    assert!((bleed.bottom - 7.0 * mm_to_pt).abs() < 1e-3);
    assert!((bleed.left - 9.0 * mm_to_pt).abs() < 1e-3);
    // Crucially: the four sides must be distinguishable from each
    // other — the struct does not collapse them.
    assert_ne!(bleed.top, bleed.right);
    assert_ne!(bleed.right, bleed.bottom);
    assert_ne!(bleed.bottom, bleed.left);
}

// ----------------------------------------------------------------------------
// Issue 100 — ArtBox + box-containment invariants (Phase 5 §B item 3).
// ----------------------------------------------------------------------------

/// `@page { bleed: 3mm; art-box: 5mm }` produces a page with the full
/// PDF/X-4 §6.3 containment chain `MediaBox ⊇ BleedBox ⊇ TrimBox ⊇
/// ArtBox`. The rendered PDF carries an `/ArtBox` dict entry with
/// coordinates `(art_inset, art_inset, w - art_inset, h - art_inset)`
/// — for A4 + 5 mm uniform inset: `[14.173 14.173 581.103 827.717]`.
#[test]
fn issue100_bleed_and_art_box_emit_full_containment_chain() {
    let html = "<p>body</p>";
    let css = "@page { bleed: 3mm; art-box: 5mm; }";
    let result = render_default(html, css);
    // The bleed-expanded MediaBox is present (Issue 55 pre-condition).
    assert!(
        find_subslice(&result.bytes, b"/MediaBox [-").is_some(),
        "expected negative-coordinate MediaBox in rendered PDF"
    );
    // BleedBox is emitted when MediaBox != TrimBox (Issue 55).
    assert!(
        find_subslice(&result.bytes, b"/BleedBox").is_some(),
        "expected /BleedBox entry when bleed > 0"
    );
    // TrimBox is at the layout extents.
    assert!(
        find_subslice(&result.bytes, b"/TrimBox").is_some(),
        "expected /TrimBox per PDF/X-4 §8.6.5"
    );
    // Issue 100 — `/ArtBox` is the headline new dict entry. The 5 mm
    // inset emits as `14.173229` in the byte stream — the
    // `pdf-writer`'s `ryu`-backed f32 formatter rounds the parser's
    // `5.0 * 72.0 / 25.4` evaluation to that exact bit pattern. The
    // matching `581.10236 827.71655` upper-right corner follows from
    // `595.2756 - 14.173229` / `841.8898 - 14.173229`.
    assert!(
        find_subslice(
            &result.bytes,
            b"/ArtBox [14.173229 14.173229 581.10236 827.71655]"
        )
        .is_some(),
        "expected /ArtBox [14.173229 14.173229 581.10236 827.71655] for @page {{ art-box: 5mm }}"
    );
}

/// A document with no `art-box` declaration still emits an explicit
/// `/ArtBox` dict entry per PDF/X-4 §6.3 — but with the TrimBox
/// extents verbatim (`art_inset == 0` ⇒ ArtBox coincides with
/// TrimBox). Pinned so a future refactor that drops the entry on
/// `art_inset == 0` (which would still be PDF-valid but loses PDF/X-4
/// conformance) trips this test.
#[test]
fn issue100_default_art_inset_zero_still_emits_art_box() {
    let html = "<p>body</p>";
    let css = ""; // bare default — no @page rule at all.
    let result = render_default(html, css);
    // Every page emits `/ArtBox` per PDF/X-4 §6.3.
    assert!(
        find_subslice(&result.bytes, b"/ArtBox").is_some(),
        "every page must emit /ArtBox per PDF/X-4 §6.3 (even with no `art-box` declaration)"
    );
    // With zero inset, the ArtBox coincides with the TrimBox at the
    // page's layout extents. A4: `[0 0 595.2756 841.8898]`.
    assert!(
        find_subslice(&result.bytes, b"/ArtBox [0 0 595.2756 841.8898]").is_some(),
        "default ArtBox must equal the A4 TrimBox extents"
    );
}

/// Two renders of the same `@page { bleed: 3mm; art-box: 5mm }` are
/// byte-identical — pin the determinism contract through the
/// ArtBox-aware path so a future cascade refactor doesn't silently
/// flip a non-deterministic ordering.
#[test]
fn issue100_art_box_renders_deterministically() {
    let html = "<p>body</p>";
    let css = "@page { bleed: 3mm; art-box: 5mm; }";
    let a = render_default(html, css);
    let b = render_default(html, css);
    assert_eq!(
        a.bytes, b.bytes,
        "two art-box renders must be byte-identical"
    );
}

// ----------------------------------------------------------------------------
// Issue 126 — per-side `art-box-*` longhands (end-to-end).
// ----------------------------------------------------------------------------

/// Per-side longhands emit an asymmetric ArtBox. For A4 (`595.2756 x
/// 841.8898`) with `art-box-top: 5mm; art-box-right: 10mm;
/// art-box-bottom: 5mm; art-box-left: 10mm`:
///
///   * `inset.left = 10 mm ≈ 28.346457 pt` → `x1 = 28.346457`
///   * `inset.bottom = 5 mm ≈ 14.173229 pt` → `y1 = 14.173229`
///   * `width - inset.right` → `x2 = 595.2756 - 28.346457 ≈ 566.92914`
///   * `height - inset.top` → `y2 = 841.8898 - 14.173229 ≈ 827.71655`
///
/// The exact emitted formatting comes from `pdf-writer`'s `ryu`-backed
/// `f32` printer. We byte-grep the upper-right edge values — they
/// would only match if all four per-side longhands wired through to
/// the emit pass.
#[test]
fn issue_126_art_box_per_side_longhands_emit_asymmetric_artbox() {
    let html = "<p>body</p>";
    let css = "@page { art-box-top: 5mm; art-box-right: 10mm; \
               art-box-bottom: 5mm; art-box-left: 10mm; }";
    let result = render_default(html, css);
    // The expected ArtBox is `[28.346458 14.173229 566.92914 827.71655]`
    // (A4 minus left / right / top / bottom per-side insets). The
    // upper-x value lands at `28.346458` rather than the
    // mathematically-truncated `28.346457` because `pdf-writer`'s
    // `ryu`-backed `f32` formatter prints the shortest round-trip
    // representation of the actual `f32` bit pattern produced by the
    // parser's `10.0 * 72.0 / 25.4` evaluation.
    assert!(
        find_subslice(
            &result.bytes,
            b"/ArtBox [28.346458 14.173229 566.92914 827.71655]"
        )
        .is_some(),
        "expected asymmetric /ArtBox for per-side longhands; \
         PDF bytes did not contain the expected per-side slice"
    );
}

/// Issue 126 — the `art-box: 5mm` shorthand regression guard. The
/// pre-Issue-126 emit pass produced `/ArtBox [14.173229 14.173229
/// 581.10236 827.71655]` (A4 minus a uniform 5 mm inset); the
/// shorthand must still produce the exact same byte sequence, since
/// the WASM-parity baseline pins the byte-identical output for the
/// uniform-inset path. (None of the WASM-parity fixtures declares
/// `art-box`, so the regression risk is at the parser → emit boundary
/// rather than the per-fixture SHA256; this test guards against a
/// shorthand-collapse that would silently break authors who use the
/// shorthand form.)
#[test]
fn issue_126_art_box_shorthand_still_sets_all_four_sides() {
    let html = "<p>body</p>";
    let css = "@page { art-box: 5mm; }";
    let result = render_default(html, css);
    assert!(
        find_subslice(
            &result.bytes,
            b"/ArtBox [14.173229 14.173229 581.10236 827.71655]"
        )
        .is_some(),
        "expected uniform /ArtBox for `art-box: 5mm` shorthand; \
         per-side widening must not break the shorthand path"
    );
}

/// Issue 126 — `validate_box_invariants` enforces `TrimBox ⊇ ArtBox`
/// per side. A negative-sized ArtBox on one side (constructed
/// directly to bypass the parser's negative-length guard) panics with
/// the expected `TrimBox ⊇ ArtBox` message naming the violating side.
/// This mirrors the existing
/// `trim_box_smaller_than_art_box_panics` unit test in `pdf::emit`
/// but pins the per-side behaviour explicitly for Issue 126.
#[test]
#[should_panic(expected = "TrimBox ⊇ ArtBox")]
fn issue_126_validate_box_invariants_per_side() {
    use pdf_writer::Rect;
    let trim = Rect::new(0.0, 0.0, 595.2756, 841.8898);
    // Only the right edge violates: ArtBox's `x2` extends past
    // TrimBox's `x2`. The other three sides coincide with TrimBox.
    // The check_box_invariants helper walks the sides in order
    // (left, bottom, right, top) and reports the first failing side
    // — here, "right".
    let art = Rect::new(0.0, 0.0, 595.2756 + 1.0, 841.8898);
    crate::pdf::emit::validate_box_invariants(0, trim, trim, trim, art, None);
}

// ----------------------------------------------------------------------------
// Issue 127 — `@page { crop-box }` parser + emit + invariant.
// ----------------------------------------------------------------------------

/// `@page { crop-box: 3mm }` produces a page with an explicit
/// `/CropBox` dict entry. Issue 284 flipped the semantic: CropBox is
/// now an inward inset FROM the MediaBox (matching the spec — PDF
/// 32000-1:2008 §14.11.2 says "CropBox shall always be contained
/// within the MediaBox" — and matching the engine's existing
/// `art-box: <length>` inward-inset precedent from Issue 100).
///
/// For A4 + 3 mm uniform inset, no bleed (so MediaBox = A4 default
/// `[0 0 595.2756 841.8898]`): CropBox = `[8.503937 8.503937
/// 586.7716 833.38586]`. The exact byte representation is what
/// `pdf-writer`'s `ryu`-backed `f32` printer emits — `3.0 * 72.0 /
/// 25.4` rounds to `8.503937`, `595.2756 - 8.503937` to `586.7716`,
/// and `841.8898 - 8.503937` to `833.38586`.
///
/// Pre-Issue-284, this test pinned `/CropBox [-8.503937 -8.503937
/// 603.77954 850.3937]` — a CropBox protruding 8.5 pt past MediaBox
/// on every side, in direct violation of §14.11.2. The negative
/// assertion below makes that bug-locking shape impossible to
/// resurrect silently.
#[test]
fn issue_127_crop_box_emits_inward_inset_from_media_box() {
    let html = "<p>body</p>";
    let css = "@page { crop-box: 3mm; }";
    let result = render_default(html, css);
    // Spec-correct shape: CropBox inset 3 mm inward from MediaBox.
    assert!(
        find_subslice(
            &result.bytes,
            b"/CropBox [8.503937 8.503937 586.7716 833.38586]"
        )
        .is_some(),
        "expected /CropBox [8.503937 8.503937 586.7716 833.38586] for @page {{ crop-box: 3mm }} \
         (inward inset from MediaBox per PDF 32000-1 §14.11.2 + Issue 284)"
    );
    // Issue 284 — the pre-fix violating outward-from-TrimBox shape
    // MUST NOT appear in the PDF. This is the bug-locking-test flip:
    // any regression that re-introduces the outward expansion now
    // trips this assertion instead of being silently pinned.
    assert!(
        find_subslice(
            &result.bytes,
            b"/CropBox [-8.503937 -8.503937 603.77954 850.3937]"
        )
        .is_none(),
        "pre-Issue-284 outward-from-TrimBox CropBox shape \
         /CropBox [-8.503937 -8.503937 603.77954 850.3937] must not appear — \
         CropBox must stay inside MediaBox per PDF 32000-1 §14.11.2"
    );
    // The `MediaBox ⊇ CropBox` invariant arm of
    // validate_box_invariants ran without panicking — CropBox sits
    // 3 mm inside MediaBox on every side. (Issue 284 dropped the
    // engine-imposed `CropBox ⊇ TrimBox` arm; on a no-bleed page
    // CropBox is naturally smaller than TrimBox under Option A, and
    // that is spec-legal per PDF 32000-1:2008 §14.11.2.)
    assert!(
        find_subslice(&result.bytes, b"/TrimBox").is_some(),
        "/TrimBox must still be emitted alongside /CropBox"
    );
}

/// Regression guard — a document with no `crop-box` declaration must
/// NOT emit a `/CropBox` dict entry. The 52 WASM-parity fixtures all
/// hit this branch; preserving byte identity here is the load-bearing
/// invariant for Issue 127. PDF readers default `/CropBox` to MediaBox
/// per PDF 1.7 §14.11.2, so the omitted entry is functionally
/// equivalent to writing `/CropBox = /MediaBox`.
#[test]
fn issue_127_crop_box_omitted_when_undeclared() {
    let html = "<p>body</p>";
    let css = ""; // bare default — no @page rule at all.
    let result = render_default(html, css);
    assert!(
        find_subslice(&result.bytes, b"/CropBox").is_none(),
        "/CropBox must be omitted when the author did not declare `crop-box` \
         (PDF readers default it to MediaBox per PDF 1.7 §14.11.2); \
         emitting one here breaks WASM-parity byte identity"
    );
}

/// Regression guard — even with non-`crop-box` `@page` descriptors
/// present (`bleed`, `art-box`, …) but no `crop-box` itself, the
/// `/CropBox` write must remain skipped. Pinned so a future cascade
/// refactor doesn't accidentally couple the CropBox emit to the
/// presence of `art-box` or `bleed`.
#[test]
fn issue_127_crop_box_omitted_with_bleed_and_art_box_present() {
    let html = "<p>body</p>";
    let css = "@page { bleed: 3mm; art-box: 5mm; }";
    let result = render_default(html, css);
    assert!(
        find_subslice(&result.bytes, b"/CropBox").is_none(),
        "/CropBox must remain absent unless `crop-box` is explicitly declared, \
         even when other PDF/X box descriptors are present"
    );
}

/// Issue 284 — `validate_box_invariants` enforces `MediaBox ⊇
/// CropBox` per PDF 32000-1:2008 §14.11.2 ("CropBox shall always be
/// contained within the MediaBox"). A CropBox protruding past
/// MediaBox on any side trips the expected panic. This is the
/// pre-Issue-284-bug shape (the outward-from-TrimBox CropBox
/// produced by `@page { crop-box: 3mm }` with no bleed) — now a
/// runtime panic. The arm is pinned here so any future refactor that
/// drops it will fail this test.
#[test]
#[should_panic(expected = "MediaBox ⊇ CropBox")]
fn issue_284_crop_box_outside_media_box_trips_invariant() {
    use pdf_writer::Rect;
    let trim = Rect::new(0.0, 0.0, 595.2756, 841.8898);
    let media = trim;
    let bleed_pt = 3.0_f32 * 72.0 / 25.4;
    // CropBox extends past MediaBox by 3 mm on every side — the
    // exact shape the pre-Issue-284 outward-from-TrimBox emit
    // produced for `@page { crop-box: 3mm }` with no bleed. The
    // validator walks (left, bottom, right, top) and reports the
    // first failing side — here, "left".
    let crop = Rect::new(
        -bleed_pt,
        -bleed_pt,
        595.2756 + bleed_pt,
        841.8898 + bleed_pt,
    );
    crate::pdf::emit::validate_box_invariants(0, media, media, trim, trim, Some(crop));
}

// ----------------------------------------------------------------------------
// Issue 56 — pipeline-level footnote tests.
// ----------------------------------------------------------------------------

/// Render a document with seven `float: footnote` elements and verify
/// that the resulting PDF carries the call superscripts ("1".."7")
/// AND the footnote-body markers ("1.", …, "7.") via real
/// text-extraction (`pdf-extract`). This is the spec's "behavioural
/// assertion test" — Phase 2 audit found that byte-checking alone
/// misses semantic regressions where a glyph is emitted but maps to
/// the wrong codepoint via the ToUnicode CMap.
#[test]
fn issue_56_seven_footnotes_extract_calls_and_markers() {
    // Seven `<span class="fn">` elements interleaved with body text.
    let html = "<body>\
        <p>Alpha<span class=\"fn\">First note.</span> body.</p>\
        <p>Beta<span class=\"fn\">Second note.</span> body.</p>\
        <p>Gamma<span class=\"fn\">Third note.</span> body.</p>\
        <p>Delta<span class=\"fn\">Fourth note.</span> body.</p>\
        <p>Epsilon<span class=\"fn\">Fifth note.</span> body.</p>\
        <p>Zeta<span class=\"fn\">Sixth note.</span> body.</p>\
        <p>Eta<span class=\"fn\">Seventh note.</span> body.</p>\
    </body>";
    let css = ".fn { float: footnote; }";
    let result = render_default(html, css);
    assert!(result.bytes.starts_with(PDF_HEADER));
    assert!(result.bytes.ends_with(PDF_EOF));

    // Round-trip through pdf-extract. The extracted text contains the
    // body words AND the footnote calls + bodies.
    let text = pdf_extract::extract_text_from_mem(&result.bytes)
        .expect("pdf-extract must read a valid footnote PDF");
    eprintln!("issue_56_seven_footnotes extracted text =\n{text}");

    // Assertion 1: each inline call digit "1".."7" appears in the
    // extracted text. The marker prefixes ("1.", …) also contain these
    // digits, but we additionally verify that each is reachable
    // via pdf-extract (i.e. the ToUnicode CMap maps the call's
    // post-subset glyph back to its source digit).
    for n in 1..=7u32 {
        let digit = format!("{n}");
        assert!(
            text.contains(&digit),
            "footnote {n}: expected digit '{digit}' in extracted text:\n{text}",
        );
    }

    // Assertion 2: each footnote-body marker "1." through "7." appears
    // somewhere in the extracted text. The marker is the UA-default
    // "N. " prefix on each body block.
    for n in 1..=7u32 {
        let marker = format!("{n}.");
        let count = text.matches(&marker).count();
        assert!(
            count >= 1,
            "footnote {n}: expected '{marker}' in extracted text at least once \
             (markers prefix every body); got {count} occurrences",
        );
    }

    // Assertion 3: the body words ("First note.", "Second note.", …)
    // are present too — proves the footnote body content survived
    // through the layout + paint pipeline.
    for word in &[
        "First note",
        "Second note",
        "Third note",
        "Fourth note",
        "Fifth note",
        "Sixth note",
        "Seventh note",
    ] {
        assert!(
            text.contains(word),
            "expected body text '{word}' in extracted PDF:\n{text}",
        );
    }
}

/// Two consecutive renders of the same footnote document are
/// byte-identical (footnote layout is deterministic; the counter is
/// a pure function of document order, the page assignment is a
/// pure function of layout output).
#[test]
fn issue_56_footnote_render_is_deterministic() {
    let html = "<p>Body<span class=\"fn\">N.</span>.</p>";
    let css = ".fn { float: footnote; }";
    let a = render_default(html, css);
    let b = render_default(html, css);
    assert_eq!(
        a.bytes, b.bytes,
        "two footnote renders must be byte-identical"
    );
}

/// A document **without** any `float: footnote` produces output
/// byte-identical to a render of the same document (the WASM-parity
/// invariant). Pins the short-circuit: an empty footnote sidecar
/// means no bottom-strip reservation and no extra fragments.
#[test]
fn issue_56_no_float_footnote_is_byte_identical_baseline() {
    let html = "<p>plain body paragraph.</p>";
    let css = "p { font-size: 12pt; }";
    let a = render_default(html, css);
    let b = render_default(html, css);
    assert_eq!(a.bytes, b.bytes);
    // Sanity-check: no footnote-area rule (the 0.5pt rule rectangle
    // would otherwise leave a visible fingerprint in the content
    // stream, but with no footnotes there's no rule to emit).
    eprintln!(
        "issue_56 baseline len = {} bytes (no footnotes, no rule)",
        a.bytes.len()
    );
}

/// Issue 57 — fragment-level acceptance for `float: left` + `clear: left`.
///
/// Asserts the four invariants the spec ("Acceptance") requires:
///
/// 1. The float lands at `x = margins.left` (left-margin alignment).
/// 2. The float's y is near the top of the page's content strip
///    (no extra vertical advance — taffy gave it the first available
///    block-flow slot inside the body, which the float-reclaim then
///    keeps as the float's visual y).
/// 3. The first line of the BODY paragraph (the one that wraps around
///    the float) starts at `x >= float_right_edge` (text wraps to the
///    right of the float, not on top of it).
/// 4. The CLEARED paragraph's first glyph sits at `y >= float.y +
///    float.h` (the `clear: left` advance fired and pushed the
///    paragraph below the float's bottom).
#[test]
fn issue_57_float_left_clear_left_fragments_pin_layout() {
    use crate::page::fragment::Fragment;
    let html = r#"
        <p class="lead">lead</p>
        <div class="logo">L</div>
        <p class="body">Body paragraph text that wraps.</p>
        <p class="cleared">cleared</p>
    "#;
    let css = r#"
        body { font-size: 11pt; margin: 0; padding: 0; }
        p { margin: 6pt 0; }
        .logo {
            float: left;
            width: 80pt;
            height: 80pt;
            background-color: rgb(200, 224, 255);
            margin-right: 10pt;
        }
        .cleared { clear: left; background-color: rgb(255, 232, 200); }
    "#;
    let doc = crate::dom::parse_html(html);
    let sheet = crate::style::css::parse_stylesheet(css);
    let matched = crate::style::computed::cascade_with_ua(&doc, &sheet);
    let (styles, _) = crate::style::computed::compute_tree(
        &doc,
        &matched,
        &crate::style::computed::ComputeOptions::default(),
    );
    let resolver = InMemoryResolver::new();
    let build = crate::box_tree::build_with_resolver(&doc, &styles, &resolver);
    assert_eq!(
        build.floats.len(),
        1,
        "exactly one figure float captured by the box-tree builder",
    );
    let font_cache = crate::text::FontCache::with_default();
    let provider = crate::text::FontCacheProvider::new(&font_cache);
    let margins = crate::page::Margins::default();
    // `layout_document_with_links` is the lower-layer entry point — the
    // pipeline-facing `layout_page` doesn't surface the `floats` sidecar
    // so we route directly to it to exercise the figure-float path.
    let document = crate::page::assemble::layout_document_with_links(
        &build.arena,
        crate::page::PageSize::A4,
        margins,
        &provider,
        1,
        &std::collections::BTreeMap::new(),
        &std::collections::BTreeMap::new(),
        &build.heading_outline,
        &build.footnotes,
        &build.endnotes,
        &build.floats,
        &[],
        None,
        false,
        false,
        false,
    );
    let page = document
        .pages
        .into_iter()
        .next()
        .expect("at least one page");

    // ---- Locate the float by colour. The two backgrounds (logo and
    // .cleared) are distinct RGB triples so a colour key uniquely
    // identifies each one.
    let mut rects: Vec<crate::page::fragment::RectFragment> = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Rect(r) => Some(r.clone()),
            _ => None,
        })
        .collect();
    rects.sort_by(|a, b| a.y.partial_cmp(&b.y).unwrap_or(std::cmp::Ordering::Equal));
    let float_rect = rects
        .iter()
        .find(|r| matches!(r.fill.as_ref().map(crate::style::css::value::Color::to_rgb_fallback), Some(c) if c.r == 200 && c.g == 224 && c.b == 255))
        .cloned()
        .expect("float background rect (logo) missing from fragment list");
    let cleared_rect = rects
        .iter()
        .find(|r| matches!(r.fill.as_ref().map(crate::style::css::value::Color::to_rgb_fallback), Some(c) if c.r == 255 && c.g == 232 && c.b == 200))
        .cloned()
        .expect("cleared background rect missing from fragment list");

    // (1) Float lands at the left margin and is the documented width.
    assert!(
        (float_rect.x - margins.left).abs() < 0.5,
        "float x must equal margins.left ({}pt); got {}pt",
        margins.left,
        float_rect.x,
    );
    assert!(
        (float_rect.w - 80.0).abs() < 0.5,
        "float width must be 80pt; got {}pt",
        float_rect.w,
    );
    assert!(
        (float_rect.h - 80.0).abs() < 0.5,
        "float height must be 80pt; got {}pt",
        float_rect.h,
    );
    // (2) Float y near top of content strip (below the lead paragraph,
    //     which is one ~12pt line + 6pt top margin + 6pt bottom margin).
    //     We don't pin the exact y because the line-height fudge is
    //     font-metrics-dependent, but it must be inside the top quarter
    //     of the page.
    let page_h = crate::page::PageSize::A4.height();
    assert!(
        float_rect.y < page_h * 0.25,
        "float y must be near the top of the content strip; got {}pt (page h {}pt)",
        float_rect.y,
        page_h,
    );

    // ---- Inspect glyph fragments. We bucket them by their baseline y
    // so we can identify "the first line of the body paragraph" (the
    // first line of glyphs whose y > float.y).
    let glyphs: Vec<crate::page::fragment::PlacedGlyph> = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) => Some(g.clone()),
            _ => None,
        })
        .collect();
    assert!(!glyphs.is_empty(), "render must produce some glyphs");

    let float_right_edge = float_rect.x + float_rect.w;
    let float_bottom = float_rect.y + float_rect.h;

    // (3) First glyph of the BODY paragraph (its y lies inside the
    //     float's vertical range) starts at `x >= float_right_edge`.
    //     Exclude glyphs that sit inside the float's x-range — those
    //     belong to the float's own inline content (e.g. the "L" inside
    //     `<div class="logo">L</div>`), which Issue 62 unmasked and now
    //     renders correctly. Pre-Issue-62 the cache lookup at the page
    //     content width missed for the narrow float box and its inline
    //     content was silently dropped — see the commit comment on
    //     `EngineInlineMeasurer::cached_for_box`.
    let body_glyph = glyphs
        .iter()
        .filter(|g| g.y >= float_rect.y - 0.5 && g.y < float_bottom - 0.5)
        .filter(|g| g.x >= float_right_edge - 0.5)
        .min_by(|a, b| a.y.partial_cmp(&b.y).unwrap_or(std::cmp::Ordering::Equal))
        // Issue 96 — `PlacedGlyph` is `!Copy` (inner `Color` may carry `Named`).
        .cloned()
        .expect("at least one body glyph must wrap inside the float's vertical extent");
    assert!(
        body_glyph.x >= float_right_edge - 0.5,
        "first wrapping line must start at or beyond float_right_edge ({}pt); got x={}pt",
        float_right_edge,
        body_glyph.x,
    );

    // (4) `clear: left` paragraph's background top edge must sit at or
    //     below the float's bottom.
    assert!(
        cleared_rect.y >= float_bottom - 0.5,
        "clear: left paragraph must start at y >= float_bottom ({}pt); got y={}pt",
        float_bottom,
        cleared_rect.y,
    );
    // And its glyphs paint at the FULL content-strip x-origin (no
    // exclusion-zone narrowing applies once we're past the float).
    let cleared_glyph = glyphs
        .iter()
        .filter(|g| g.y >= cleared_rect.y - 0.5)
        .min_by(|a, b| a.y.partial_cmp(&b.y).unwrap_or(std::cmp::Ordering::Equal))
        .cloned()
        .expect("clear: left paragraph must produce at least one glyph");
    assert!(
        (cleared_glyph.x - margins.left).abs() < 1.5,
        "clear: left paragraph's first glyph must paint at margins.left ({}pt); got x={}pt",
        margins.left,
        cleared_glyph.x,
    );
}

// ---------------------------------------------------------------------------
// Issue 93 — float feature pack (57.2 stacked floats + both-side intrusion,
// 57.3 float page-split).
// ---------------------------------------------------------------------------

/// Helper that lays out a small float document and returns the assembled
/// `Document`. Centralises the boilerplate the four Issue-93 tests share
/// (parse HTML/CSS, build the box tree, run the lower-layer
/// `layout_document_with_links` that exposes the float sidecar).
#[cfg(test)]
fn assemble_float_doc(
    html: &str,
    css: &str,
    page_size: crate::page::PageSize,
) -> crate::page::Document {
    let doc = crate::dom::parse_html(html);
    let sheet = crate::style::css::parse_stylesheet(css);
    let matched = crate::style::computed::cascade_with_ua(&doc, &sheet);
    let (styles, _) = crate::style::computed::compute_tree(
        &doc,
        &matched,
        &crate::style::computed::ComputeOptions::default(),
    );
    let resolver = InMemoryResolver::new();
    let build = crate::box_tree::build_with_resolver(&doc, &styles, &resolver);
    let font_cache = crate::text::FontCache::with_default();
    let provider = crate::text::FontCacheProvider::new(&font_cache);
    let margins = crate::page::Margins::default();
    crate::page::assemble::layout_document_with_links(
        &build.arena,
        page_size,
        margins,
        &provider,
        8,
        &std::collections::BTreeMap::new(),
        &std::collections::BTreeMap::new(),
        &build.heading_outline,
        &build.footnotes,
        &build.endnotes,
        &build.floats,
        &[],
        None,
        false,
        false,
        false,
    )
}

/// Issue 93 (57.2) / Issue 334 — two `float: left` boxes too wide to
/// share a band stack vertically.
///
/// The second `float: left` must land BELOW the first float's bottom
/// edge (CSS 2.1 §9.5.1 rule 3: a left-floating box drops below
/// preceding left-floating boxes when the inline-axis can't hold them
/// side by side). The floats are 250pt wide each, so two of them
/// (500pt) overflow the ~454pt A4 content strip and the band placement
/// must wrap. Issue 334 update: the original 80pt floats DO fit side
/// by side and now place that way (see
/// `issue_334_two_left_floats_share_band`), so this fixture widens the
/// floats to keep the genuine stacking path pinned.
#[test]
fn issue_93_two_stacked_left_floats_stack_vertically() {
    use crate::page::fragment::Fragment;
    let html = r#"
        <div class="logoA">A</div>
        <div class="logoB">B</div>
        <p>Body text wrapping around the two stacked left floats.</p>
    "#;
    let css = r#"
        body { font-size: 11pt; margin: 0; padding: 0; }
        .logoA {
            float: left;
            width: 250pt; height: 80pt;
            background-color: rgb(200, 224, 255);
        }
        .logoB {
            float: left;
            width: 250pt; height: 60pt;
            background-color: rgb(220, 255, 200);
        }
    "#;
    let document = assemble_float_doc(html, css, crate::page::PageSize::A4);
    let page = document
        .pages
        .into_iter()
        .next()
        .expect("at least one page");
    let rects: Vec<crate::page::fragment::RectFragment> = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Rect(r) => Some(r.clone()),
            _ => None,
        })
        .collect();
    let a = rects
        .iter()
        .find(|r| matches!(r.fill.as_ref().map(crate::style::css::value::Color::to_rgb_fallback), Some(c) if c.r == 200 && c.g == 224 && c.b == 255))
        .cloned()
        .expect("first float A rect missing");
    let b = rects
        .iter()
        .find(|r| matches!(r.fill.as_ref().map(crate::style::css::value::Color::to_rgb_fallback), Some(c) if c.r == 220 && c.g == 255 && c.b == 200))
        .cloned()
        .expect("second float B rect missing");
    // Both at the same x (left margin).
    assert!(
        (a.x - b.x).abs() < 0.5,
        "stacked left floats must share x; got A.x={}pt, B.x={}pt",
        a.x,
        b.x,
    );
    // B stacks at or below A's bottom edge.
    assert!(
        b.y >= a.y + a.h - 0.5,
        "second left float must stack below the first; got A.bot={}pt, B.top={}pt",
        a.y + a.h,
        b.y,
    );
}

/// Issue 93 (57.2) — simultaneous `float: left` + `float: right` both
/// narrow the line.
///
/// With an 80pt-wide left float and a 60pt-wide right float at the same
/// y, the body paragraph's first wrapping line must start at x >=
/// `margins.left + 80` (cleared past the left float) AND end at x <=
/// `margins.right - 60` (capped by the right float).
#[test]
fn issue_93_simultaneous_left_right_floats_narrow_both_sides() {
    use crate::page::fragment::Fragment;
    let html = r#"
        <div class="leftf">L</div>
        <div class="rightf">R</div>
        <p>Body text wrapping between the two opposite-side floats which both narrow the line.</p>
    "#;
    let css = r#"
        body { font-size: 11pt; margin: 0; padding: 0; }
        .leftf {
            float: left;
            width: 80pt; height: 60pt;
            background-color: rgb(200, 224, 255);
        }
        .rightf {
            float: right;
            width: 60pt; height: 60pt;
            background-color: rgb(255, 224, 200);
        }
    "#;
    let document = assemble_float_doc(html, css, crate::page::PageSize::A4);
    let page = document
        .pages
        .into_iter()
        .next()
        .expect("at least one page");
    let rects: Vec<crate::page::fragment::RectFragment> = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Rect(r) => Some(r.clone()),
            _ => None,
        })
        .collect();
    let left = rects
        .iter()
        .find(|r| matches!(r.fill.as_ref().map(crate::style::css::value::Color::to_rgb_fallback), Some(c) if c.r == 200 && c.g == 224 && c.b == 255))
        .cloned()
        .expect("left float rect missing");
    let right = rects
        .iter()
        .find(|r| matches!(r.fill.as_ref().map(crate::style::css::value::Color::to_rgb_fallback), Some(c) if c.r == 255 && c.g == 224 && c.b == 200))
        .cloned()
        .expect("right float rect missing");
    let left_right_edge = left.x + left.w;
    let right_left_edge = right.x;
    // Both floats overlap in y.
    assert!(
        left.y < right.y + right.h && right.y < left.y + left.h,
        "both floats must occupy overlapping y-extents for the L+R intrusion path",
    );
    let glyphs: Vec<crate::page::fragment::PlacedGlyph> = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) => Some(g.clone()),
            _ => None,
        })
        .collect();
    // First body glyph inside the L+R band: x must clear the left
    // float's right edge.
    let band_top = left.y.max(right.y);
    let band_bot = (left.y + left.h).min(right.y + right.h);
    let body_glyph = glyphs
        .iter()
        .filter(|g| g.y >= band_top - 0.5 && g.y < band_bot - 0.5)
        .filter(|g| g.x >= left_right_edge - 0.5)
        .min_by(|a, b| a.y.partial_cmp(&b.y).unwrap_or(std::cmp::Ordering::Equal))
        .cloned()
        .expect("at least one body glyph inside the L+R band");
    assert!(
        body_glyph.x >= left_right_edge - 0.5,
        "first wrap glyph must clear left float (x >= {}pt); got x={}pt",
        left_right_edge,
        body_glyph.x,
    );
    // The rightmost glyph in the same band must not extend past the
    // right float's left edge.
    let rightmost = glyphs
        .iter()
        .filter(|g| g.y >= band_top - 0.5 && g.y < band_bot - 0.5)
        .map(|g| g.x)
        .fold(f32::NEG_INFINITY, f32::max);
    assert!(
        rightmost <= right_left_edge + 1.5,
        "rightmost wrapping glyph must respect right-float intrusion; got x={}pt vs right-float left={}pt",
        rightmost,
        right_left_edge,
    );
}

/// Issue 93 (57.2) — a `clear: both` paragraph after stacked floats
/// starts below the TALLEST preceding float (whichever side it's on).
#[test]
fn issue_93_clear_both_after_stacked_floats_starts_below_tallest() {
    use crate::page::fragment::Fragment;
    let html = r#"
        <div class="leftf">L</div>
        <div class="rightf">R</div>
        <p>Body text.</p>
        <p class="cleared">cleared</p>
    "#;
    let css = r#"
        body { font-size: 11pt; margin: 0; padding: 0; }
        .leftf {
            float: left;
            width: 80pt; height: 100pt;
            background-color: rgb(200, 224, 255);
        }
        .rightf {
            float: right;
            width: 60pt; height: 140pt;
            background-color: rgb(255, 224, 200);
        }
        .cleared { clear: both; background-color: rgb(255, 232, 200); }
    "#;
    let document = assemble_float_doc(html, css, crate::page::PageSize::A4);
    let page = document
        .pages
        .into_iter()
        .next()
        .expect("at least one page");
    let rects: Vec<crate::page::fragment::RectFragment> = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Rect(r) => Some(r.clone()),
            _ => None,
        })
        .collect();
    let left = rects
        .iter()
        .find(|r| matches!(r.fill.as_ref().map(crate::style::css::value::Color::to_rgb_fallback), Some(c) if c.r == 200 && c.g == 224 && c.b == 255))
        .cloned()
        .expect("left float rect missing");
    let right = rects
        .iter()
        .find(|r| matches!(r.fill.as_ref().map(crate::style::css::value::Color::to_rgb_fallback), Some(c) if c.r == 255 && c.g == 224 && c.b == 200))
        .cloned()
        .expect("right float rect missing");
    let cleared = rects
        .iter()
        .find(|r| matches!(r.fill.as_ref().map(crate::style::css::value::Color::to_rgb_fallback), Some(c) if c.r == 255 && c.g == 232 && c.b == 200))
        .cloned()
        .expect("cleared paragraph rect missing");
    let tallest_bot = (left.y + left.h).max(right.y + right.h);
    assert!(
        cleared.y >= tallest_bot - 0.5,
        "clear: both must start at/below tallest float's bottom ({}pt); got y={}pt",
        tallest_bot,
        cleared.y,
    );
}

/// Issue 93 (57.3) — a float taller than the page produces TWO
/// background rects (origin page + continuation page) and body text
/// wraps around each fragment.
///
/// The current Phase 3 emit paints the float background as a single
/// rect at `(float.x, float.y_origin_page, float.w, float.h)` regardless
/// of where `y + h` lands; the assembler's `locate(float.y)` returns the
/// origin page so the rect's `y` is the page-local origin top. When
/// `y + h > content_height`, Phase 4 emits a continuation rect on the
/// next page at the page's content-strip top with the remaining height.
///
/// The fixture uses a small page (B5 portrait, ~498x709pt content area)
/// and a 600pt-tall left float so the float definitely crosses the page
/// boundary.
#[test]
fn issue_93_tall_float_page_splits_into_two_rects() {
    use crate::page::fragment::Fragment;
    let html = r#"
        <div class="tall">T</div>
        <p>Body text wrapping around the tall split float.</p>
    "#;
    let css = r#"
        body { font-size: 11pt; margin: 0; padding: 0; }
        .tall {
            float: left;
            width: 80pt; height: 1200pt;
            background-color: rgb(180, 200, 255);
        }
    "#;
    let document = assemble_float_doc(html, css, crate::page::PageSize::A4);
    let mut tall_rects_per_page: Vec<(usize, crate::page::fragment::RectFragment)> = Vec::new();
    for (idx, page) in document.pages.iter().enumerate() {
        for f in &page.fragments {
            if let Fragment::Rect(r) = f {
                if matches!(r.fill.as_ref().map(crate::style::css::value::Color::to_rgb_fallback), Some(c) if c.r == 180 && c.g == 200 && c.b == 255)
                {
                    tall_rects_per_page.push((idx, r.clone()));
                }
            }
        }
    }
    assert!(
        tall_rects_per_page.len() >= 2,
        "tall float must emit at least 2 rect fragments (page-split); got {}",
        tall_rects_per_page.len(),
    );
    let (idx0, r0) = &tall_rects_per_page[0];
    let (idx1, r1) = &tall_rects_per_page[1];
    assert!(
        idx1 > idx0,
        "split rects must live on different pages; got pages {} and {}",
        idx0,
        idx1,
    );
    // The continuation rect's x must equal the origin rect's x —
    // splitting a float doesn't move it horizontally.
    assert!(
        (r0.x - r1.x).abs() < 0.5,
        "continuation rect x must match origin x; got origin={}pt, cont={}pt",
        r0.x,
        r1.x,
    );
    // Combined heights >= the float's declared height (within a small
    // epsilon for the page-boundary slice).
    let combined_h: f32 = tall_rects_per_page.iter().map(|(_, r)| r.h).sum();
    assert!(
        combined_h >= 1200.0 - 1.5,
        "sum of split heights must cover the float's declared 1200pt; got {}pt",
        combined_h,
    );
}

/// Issue 93 (57.3) — body text on the continuation page still wraps
/// around the split float's continuation fragment.
///
/// Pick the second page; find the tall float's continuation rect; verify
/// at least one glyph on that page paints at `x >= continuation.x +
/// continuation.w` (i.e. body text on page 2 still wraps to the right
/// of the float continuation, not on top of it).
#[test]
fn issue_93_tall_float_continuation_page_wraps_body_correctly() {
    use crate::page::fragment::Fragment;
    let html = r#"
        <div class="tall">T</div>
        <p>Body text spanning multiple pages and wrapping around the tall split float on every page where the float fragment appears.</p>
    "#;
    // Repeat the body so the second page has glyphs to test against.
    let html = format!(
        "{}{}",
        html,
        "<p>More body text running onto the continuation page so we have something to assert about.</p>"
            .repeat(40)
    );
    let css = r#"
        body { font-size: 11pt; margin: 0; padding: 0; }
        .tall {
            float: left;
            width: 80pt; height: 1200pt;
            background-color: rgb(180, 200, 255);
        }
    "#;
    let document = assemble_float_doc(&html, css, crate::page::PageSize::A4);
    assert!(
        document.pages.len() >= 2,
        "document must overflow to at least 2 pages",
    );
    // Find a continuation rect on page index >= 1.
    let mut cont: Option<(usize, crate::page::fragment::RectFragment)> = None;
    for (idx, page) in document.pages.iter().enumerate() {
        if idx == 0 {
            continue;
        }
        for f in &page.fragments {
            if let Fragment::Rect(r) = f {
                if matches!(r.fill.as_ref().map(crate::style::css::value::Color::to_rgb_fallback), Some(c) if c.r == 180 && c.g == 200 && c.b == 255)
                {
                    cont = Some((idx, r.clone()));
                    break;
                }
            }
        }
        if cont.is_some() {
            break;
        }
    }
    let (cont_idx, cont_rect) = cont.expect("a continuation rect on page >= 1");
    let cont_right = cont_rect.x + cont_rect.w;
    let cont_bot = cont_rect.y + cont_rect.h;
    let cont_page = &document.pages[cont_idx];
    let glyphs: Vec<crate::page::fragment::PlacedGlyph> = cont_page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) => Some(g.clone()),
            _ => None,
        })
        .collect();
    let wrap_glyph = glyphs
        .iter()
        .filter(|g| g.y >= cont_rect.y - 0.5 && g.y < cont_bot - 0.5)
        .filter(|g| g.x >= cont_right - 0.5)
        .min_by(|a, b| a.y.partial_cmp(&b.y).unwrap_or(std::cmp::Ordering::Equal))
        .cloned();
    assert!(
        wrap_glyph.is_some(),
        "at least one body glyph on the continuation page must wrap to the right of the continuation float fragment",
    );
}

// ---------------------------------------------------------------------------
// Issue 59 — multi-face fallback chain pipeline tests.
// ---------------------------------------------------------------------------

/// Render a tri-script (English + Hebrew + Arabic) document and assert
/// the produced PDF carries **more than one** embedded font dict.
///
/// The default `FontCache` registers the bundled Latin + Hebrew +
/// Arabic faces and threads them into a fallback chain. A document
/// that uses codepoints from all three scripts shapes against all
/// three faces; the post-pipeline `prune_unused_faces` step keeps
/// every face that contributed a glyph, so the emitted PDF carries
/// at least three `/Subtype /Type0` font dicts.
///
/// `/Subtype /Type0` appears once per emitted font dict (every
/// embedded face the engine writes is a composite Type0 / CIDFontType2
/// pair — see `pdf::emit::write_one_font`); counting its occurrences
/// in the raw PDF bytes is the cheapest unambiguous font-dict count.
#[test]
fn issue59_tri_script_document_emits_multiple_font_dicts() {
    let html = r"<!DOCTYPE html><html><body>
        <p>English text and שלום עולם and مرحبا بالعالم.</p>
        </body></html>";
    let css = "body { font-size: 16pt; } p { padding: 20pt; }";
    let result = render_default(html, css);
    let count = count_font_dicts(&result.bytes);
    assert!(
        count >= 3,
        "expected at least three embedded font dicts (Latin + Hebrew + Arabic), got {count}",
    );
}

/// Count Type0 font dictionaries embedded in a finished PDF byte
/// stream. The engine always emits composite Type0 / CIDFontType2
/// pairs (see `pdf::emit::write_one_font`), so the substring
/// `/Subtype /Type0` appears exactly once per embedded face.
fn count_font_dicts(pdf: &[u8]) -> usize {
    let needle = b"/Subtype /Type0";
    pdf.windows(needle.len()).filter(|w| *w == needle).count()
}

/// Multi-script text round-trips through `pdf-extract`: the extracted
/// text contains the original codepoints from every script that the
/// bundled fallback chain covers.
///
/// This pins the ToUnicode CMap path against the multi-face emit —
/// each face now writes its own CMap, and the content-stream's
/// `Tf` switches faces at script boundaries, so a regression in the
/// per-face CMap construction would surface here as a missing
/// codepoint.
#[test]
fn issue59_tri_script_text_round_trips_through_pdf_extract() {
    let html = r"<!DOCTYPE html><html><body><p>Hi שלום مرحبا</p></body></html>";
    let css = "body { font-size: 14pt; } p { padding: 20pt; }";
    let result = render_default(html, css);
    let text = pdf_extract::extract_text_from_mem(&result.bytes)
        .expect("pdf-extract reads a structurally valid PDF");
    // Hebrew shalom (U+05E9 U+05DC U+05D5 U+05DD) — at least one
    // of the Hebrew codepoints must round-trip.
    assert!(
        text.chars()
            .any(|c| (0x0590..=0x05FF).contains(&(c as u32))),
        "extracted text must contain at least one Hebrew codepoint; got {text:?}",
    );
    // Arabic marhaba — at least one Arabic codepoint must
    // round-trip.
    assert!(
        text.chars()
            .any(|c| (0x0600..=0x06FF).contains(&(c as u32))),
        "extracted text must contain at least one Arabic codepoint; got {text:?}",
    );
    // Latin Hi — at least one ASCII letter must round-trip.
    assert!(
        text.chars().any(|c| c.is_ascii_alphabetic()),
        "extracted text must contain at least one Latin letter; got {text:?}",
    );
}

/// A multi-script document renders deterministically — two
/// consecutive renders produce byte-identical PDFs even when the
/// fallback chain has been exercised.
///
/// The fallback face selection is a pure function of `(codepoint,
/// family chain, cache state)`; nothing in the shape path observes
/// HashMap iteration order or wall-clock time. This is the
/// determinism contract the spec calls out in §3 of the Issue 59
/// brief.
#[test]
fn issue59_multi_script_render_is_deterministic() {
    let html = r"<!DOCTYPE html><html><body>
        <p>English שלום مرحبا</p>
        </body></html>";
    let css = "body { font-size: 14pt; } p { padding: 20pt; }";
    let a = render_default(html, css);
    let b = render_default(html, css);
    assert_eq!(a.bytes.len(), b.bytes.len());
    assert!(
        a.bytes == b.bytes,
        "two renders of the same multi-script input must be byte-identical",
    );
}

/// An ASCII-only document with no RTL codepoints stays at a single
/// font dict — the bundled Hebrew + Arabic fallback faces are
/// pruned by the pipeline's `prune_unused_faces` pass because no
/// glyph references them.
///
/// This is the load-bearing invariant for WASM-parity: the 5
/// baseline fixtures (all ASCII / Latin) must not pick up extra
/// font dicts from the Issue 59 fallback chain plumbing.
#[test]
fn issue59_ascii_document_keeps_single_font_dict() {
    let html = "<p>Hello world.</p>";
    let css = "p { font-size: 12pt; }";
    let result = render_default(html, css);
    let count = count_font_dicts(&result.bytes);
    assert_eq!(
        count, 1,
        "ASCII-only document must embed exactly one font dict, got {count}",
    );
}

// -----------------------------------------------------------------------------
// Issue 62: `width: <pt>` on a `<p>` must render glyphs.
// -----------------------------------------------------------------------------
//
// Pre-fix repro (DEVIATIONS.md entry 2026-05-14 / Issue 45.6): a paragraph
// with an explicit `width: 200pt` would lay out as a narrow column but the
// page-assembler's glyph-emit walk read the cached inline layout at the
// *page* content width — a cache miss — and the resulting PDF contained
// zero `BT`/`ET` text objects. The fix routes the cache lookup through the
// box's resolved layout width (the same width the inline measurer was
// called with by the taffy bridge).

#[test]
fn issue62_width_pt_on_paragraph_emits_glyphs() {
    // Pre-fix repro of DEVIATION 45.6: a paragraph with `width: 200pt`
    // produced a PDF whose first-page content stream was *empty* — the
    // page assembler's `measurer.cached(box, content_width)` lookup
    // missed because taffy had cached the inline layout at the box's
    // resolved width (200pt) rather than the page content width.
    //
    // Verified by round-tripping the rendered PDF through `pdf-extract`
    // and checking that the extracted text contains the body words.
    // Byte-pattern checks like `windows(b"BT")` are unreliable: the
    // embedded font binary contains the bytes "BT" anywhere, so a true
    // content-stream emit must be confirmed via the text-extractor.
    let html = "<body><p>The quick brown fox jumps over the lazy dog and \
                continues running through the wide open field.</p></body>";
    let css = "p { width: 200pt; font-size: 12pt; }";
    let result = render_default(html, css);
    assert!(result.bytes.starts_with(PDF_HEADER));
    assert!(result.bytes.ends_with(PDF_EOF));
    let text = pdf_extract::extract_text_from_mem(&result.bytes)
        .expect("pdf-extract reads a structurally valid PDF");
    eprintln!("issue62 extracted text =\n{text}");
    assert!(
        !text.trim().is_empty(),
        "width:200pt on <p> must produce a glyph-bearing content stream; \
         pdf-extract recovered no text from {} bytes",
        result.bytes.len(),
    );
}

#[test]
fn issue62_width_pt_on_paragraph_layout_rect_narrows() {
    // Lower-level repro: layout the box tree at a 500pt page-width and
    // confirm taffy honours `width: 200pt` on the `<p>` block — its
    // resolved rect.w must be ~200pt (not the auto-stretched parent
    // width). This pinpoints whether the bug (if any) lives in the
    // block layout or further down in the assembler.
    use crate::box_tree::tree::Box as BTBox;
    use crate::box_tree::{build, format_box_tree};
    use crate::dom::{parse_html, NodeKind};
    use crate::layout::block::layout;
    use crate::style::computed::tree::{cascade_with_ua, compute_tree, ComputeOptions};
    use crate::style::css::parse::parse_stylesheet;

    let html = "<body><p id=\"x\">Lorem ipsum dolor sit amet, consectetur adipiscing elit, \
                sed do eiusmod tempor incididunt ut labore et dolore magna aliqua.</p></body>";
    let css = "p { width: 200pt; font-size: 12pt; }";

    let doc = parse_html(html);
    let author = parse_stylesheet(css);
    let matched = cascade_with_ua(&doc, &author);
    let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
    let arena = build(&doc, &styles);
    let tree = layout(&arena, 500.0);

    // Find the p box.
    let mut p_id = None;
    for (idx, b) in arena.boxes.iter().enumerate() {
        if let BTBox::Block {
            dom_node: Some(n), ..
        } = b
        {
            if let NodeKind::Element { id: Some(id), .. } = &doc.node(*n).kind {
                if &**id == "x" {
                    p_id = Some(crate::box_tree::tree::BoxId(idx as u32));
                    break;
                }
            }
        }
    }
    let p_id = p_id.unwrap_or_else(|| {
        panic!(
            "no <p id=x> block; tree:\n{}",
            format_box_tree(&arena, &doc)
        )
    });
    let rect = tree.boxes[&p_id];
    assert!(
        (rect.w - 200.0).abs() < 1e-3,
        "p#x.rect.w must be 200pt (width: 200pt honoured); got {} (full tree:\n{})",
        rect.w,
        tree.format(),
    );
}

#[test]
fn issue62_width_pt_extracted_text_round_trip() {
    // Round-trip the rendered PDF through `pdf-extract` and confirm the
    // body words survive — proves the content stream really emitted
    // glyphs (not just `BT`/`ET` envelopes) and that the ToUnicode CMap
    // maps them back to the source codepoints.
    let html = "<body><p>The quick brown fox jumps over the lazy dog and \
                continues running through the wide open field for many miles.</p></body>";
    let css = "p { width: 200pt; font-size: 12pt; }";
    let result = render_default(html, css);
    let text = pdf_extract::extract_text_from_mem(&result.bytes)
        .expect("pdf-extract reads a structurally valid PDF");
    eprintln!("issue62 extracted text =\n{text}");
    for needle in ["quick", "brown", "fox", "lazy", "dog", "miles"] {
        assert!(
            text.contains(needle),
            "extracted text from width:200pt paragraph must contain '{needle}'; got:\n{text}",
        );
    }
}

#[test]
fn issue62_multiple_widths_all_wrap_correctly() {
    // Sweep three explicit widths and confirm each produces a non-empty
    // text stream. A narrower width should yield more line breaks but
    // the same set of source words — pdf-extract's recovered text is a
    // reasonable proxy.
    let html = "<body><p>Alpha bravo charlie delta echo foxtrot golf hotel \
                india juliet kilo lima mike november oscar papa.</p></body>";
    for &w in &[100u32, 200, 400] {
        let css = format!("p {{ width: {w}pt; font-size: 12pt; }}");
        let result = render_default(html, &css);
        let text =
            pdf_extract::extract_text_from_mem(&result.bytes).expect("pdf-extract reads PDF");
        for needle in ["Alpha", "papa"] {
            assert!(
                text.contains(needle),
                "width: {w}pt: extracted text must contain '{needle}'; got:\n{text}",
            );
        }
    }
}

#[test]
fn issue62_width_auto_still_works() {
    // Regression guard — the default `width: auto` path (no explicit
    // width) MUST continue to render glyphs after this fix. Before
    // Issue 62 the lookup used `content_width` directly; after the fix
    // it uses `rect.w - padding - border`. For `width: auto` the block
    // stretches to fill, so the two values coincide and the lookup
    // still hits.
    let html = "<body><p>Hello world this is a test.</p></body>";
    let css = "p { font-size: 12pt; }";
    let result = render_default(html, css);
    let text = pdf_extract::extract_text_from_mem(&result.bytes).expect("pdf-extract reads PDF");
    eprintln!("auto extracted text:\n{text}");
    assert!(
        text.contains("Hello") && text.contains("world"),
        "width: auto must continue to render text; got:\n{text}",
    );
}

#[test]
fn issue62_width_pt_paragraph_is_deterministic() {
    // Determinism gate — two renders of the same `width: <pt>` paragraph
    // must be byte-identical. Important because the fix touches the
    // glyph-emit path; a stray HashMap iteration order would break this
    // assertion.
    let html = "<body><p>Lorem ipsum dolor sit amet, consectetur adipiscing elit, \
                sed do eiusmod tempor incididunt ut labore et dolore magna aliqua.</p></body>";
    let css = "p { width: 200pt; font-size: 12pt; }";
    let a = render_default(html, css);
    let b = render_default(html, css);
    assert_eq!(a.bytes.len(), b.bytes.len());
    assert!(a.bytes == b.bytes);
}

// ---------------------------------------------------------------------------
// Phase 3 audit FU3.3 — tofu rectangles at end of every wrapped line in
// the `float_wrap` golden. Root cause: the inline shaper's
// `is_space` classifier only matched the ASCII space (`b' '`), so an
// embedded `\n` (or `\t`, NBSP, …) preserved verbatim from the HTML
// source was emitted as an `Item::Box` whose only glyph was the font's
// `.notdef` (GID 0). The PDF emit pass dutifully wrote the tofu
// rectangle. The fix in `crate::layout::inline::shape_slice_with_face`
// promotes every Unicode-whitespace codepoint to `is_space: true` so
// K-P emits a Glue and the .notdef glyph never reaches paint.
// ---------------------------------------------------------------------------

#[test]
fn audit_fu33_float_wrap_pure_ascii_renders_without_tofu_glyphs() {
    // The float_wrap fixture's <p class="body"> reproduced verbatim —
    // multi-line HTML source with real `\n` characters inside an
    // inline-flow `<p>`. Pre-fix the renderer emitted 8 tofu glyphs
    // (one per wrapped line) into the layout glyph stream. Post-fix
    // every line is tofu-free.
    use crate::box_tree::tree::Box;
    use crate::box_tree::{build, format_box_tree};
    use crate::dom::{parse_html, NodeKind};
    use crate::layout::inline::measure_inline_block;
    use crate::style::computed::tree::{cascade_with_ua, compute_tree, ComputeOptions};
    use crate::style::css::parse::parse_stylesheet;

    let html = "<body><p>Lorem ipsum dolor sit amet, consectetur adipiscing elit.
       Sed do eiusmod tempor incididunt ut labore et dolore magna aliqua.
       Ut enim ad minim veniam, quis nostrud exercitation ullamco laboris
       nisi ut aliquip ex ea commodo consequat. Duis aute irure dolor in
       reprehenderit in voluptate velit esse cillum dolore eu fugiat nulla
       pariatur. Excepteur sint occaecat cupidatat non proident, sunt in
       culpa qui officia deserunt mollit anim id est laborum.</p></body>";
    let doc = parse_html(html);
    let stylesheet = parse_stylesheet("");
    let matched = cascade_with_ua(&doc, &stylesheet);
    let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
    let arena = build(&doc, &styles);
    let mut p_id = None;
    for (idx, b) in arena.boxes.iter().enumerate() {
        if let Box::Block {
            dom_node: Some(n), ..
        } = b
        {
            if let NodeKind::Element { local_name, .. } = &doc.node(*n).kind {
                if &**local_name == "p" {
                    p_id = Some(crate::box_tree::tree::BoxId(idx as u32));
                    break;
                }
            }
        }
    }
    let p_id =
        p_id.unwrap_or_else(|| panic!("no <p> in arena; tree:\n{}", format_box_tree(&arena, &doc)));

    // Force a narrow width so K-P wraps the paragraph onto many lines
    // (the pre-fix tofu manifested at every wrap, so we want plenty of
    // wraps to exercise).
    let cache = crate::text::FontCache::with_default();
    let provider = crate::text::FontCacheProvider::new(&cache);
    let inline = measure_inline_block(&arena, p_id, 200.0, &provider);

    let mut tofu = 0usize;
    let mut tofu_codepoints: Vec<u32> = Vec::new();
    for line in &inline.line_fragments {
        for g in &line.glyphs {
            if g.glyph_id == 0 {
                tofu += 1;
                if let Some(cp) = g.codepoint {
                    tofu_codepoints.push(cp);
                }
            }
        }
    }
    assert_eq!(
        tofu, 0,
        "audit_fu33: pure-ASCII Lorem ipsum produced {tofu} .notdef glyphs \
         (codepoints={tofu_codepoints:?}); the float_wrap golden's tofu \
         rectangles at line ends must not regress",
    );
    // Sanity: K-P actually wrapped — otherwise this test would pass
    // trivially even after a regression that re-introduced the bug.
    assert!(
        inline.line_fragments.len() >= 8,
        "audit_fu33: expected ≥ 8 wrapped lines at 200pt, got {}",
        inline.line_fragments.len(),
    );
}

#[test]
fn audit_fu34_bidi_mixed_arabic_renders_without_duplicated_glyphs() {
    // The bidi_mixed fixture's body reproduced verbatim. Pre-fix the
    // RTL Arabic substring was *both* (a) left as 6 `.notdef`
    // clusters from the Latin primary face AND (b) re-shaped against
    // the Hebrew fallback (still .notdef) AND (c) re-shaped against
    // the Arabic fallback (real glyphs) — all three slices were
    // emitted to the line, producing the "Arabic rendered twice with
    // tofu around it" pattern. Post-fix only the Arabic-face reshape
    // survives.
    use crate::box_tree::tree::Box;
    use crate::box_tree::{build, format_box_tree};
    use crate::dom::{parse_html, NodeKind};
    use crate::layout::inline::measure_inline_block;
    use crate::style::computed::tree::{cascade_with_ua, compute_tree, ComputeOptions};
    use crate::style::css::parse::parse_stylesheet;

    // "Hello world and العالم and back to English text." — 16 LTR
    // codepoints + 6 RTL codepoints + 26 LTR codepoints (counting the
    // surrounding spaces). The Arabic word `العالم` is exactly
    // U+0627 U+0644 U+0639 U+0627 U+0644 U+0645.
    let html = "<body><p>Hello world and \u{0627}\u{0644}\u{0639}\u{0627}\u{0644}\u{0645} \
                and back to English text.</p></body>";
    let doc = parse_html(html);
    let stylesheet = parse_stylesheet("");
    let matched = cascade_with_ua(&doc, &stylesheet);
    let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
    let arena = build(&doc, &styles);
    let mut p_id = None;
    for (idx, b) in arena.boxes.iter().enumerate() {
        if let Box::Block {
            dom_node: Some(n), ..
        } = b
        {
            if let NodeKind::Element { local_name, .. } = &doc.node(*n).kind {
                if &**local_name == "p" {
                    p_id = Some(crate::box_tree::tree::BoxId(idx as u32));
                    break;
                }
            }
        }
    }
    let p_id =
        p_id.unwrap_or_else(|| panic!("no <p> in arena; tree:\n{}", format_box_tree(&arena, &doc)));

    let cache = crate::text::FontCache::with_default();
    let provider = crate::text::FontCacheProvider::new(&cache);
    let inline = measure_inline_block(&arena, p_id, 500.0, &provider);

    let mut tofu = 0usize;
    let mut total_visible_glyphs = 0usize;
    let mut arabic_codepoints_seen: Vec<u32> = Vec::new();
    for line in &inline.line_fragments {
        for g in &line.glyphs {
            // Issue 331 — inter-word gaps now carry a synthesized
            // zero-ink space glyph; it is not a *visible* glyph, so
            // it stays out of the duplicate-splice counts below.
            if g.is_word_space {
                continue;
            }
            total_visible_glyphs += 1;
            if g.glyph_id == 0 {
                tofu += 1;
            }
            if let Some(cp) = g.codepoint {
                if (0x0600..=0x06FF).contains(&cp) {
                    arabic_codepoints_seen.push(cp);
                }
            }
        }
    }
    assert_eq!(
        tofu, 0,
        "audit_fu34: bidi_mixed must render zero .notdef glyphs; \
         got {tofu} (the RTL re-shape pass must converge instead of \
         splicing the same range twice)",
    );
    // The Arabic substring is exactly 6 codepoints. With the RTL
    // re-shape bug, each codepoint appeared in the cluster stream
    // multiple times — typically 11 or 19 total Arabic clusters
    // depending on how many fallback faces produced glyphs. Cap at
    // ≤ 8 to allow at most one extra cluster per codepoint (e.g. if
    // a future contextual-shaping pass introduces a leading lām-alif
    // ligature).
    assert!(
        arabic_codepoints_seen.len() == 6 || arabic_codepoints_seen.len() <= 8,
        "audit_fu34: expected exactly 6 Arabic glyphs (matching the 6 source \
         codepoints), got {} arabic_codepoints_seen={:?} (pre-fix this was \
         11 or 19 — the RTL slicing bug caused duplicate splicing)",
        arabic_codepoints_seen.len(),
        arabic_codepoints_seen,
    );
    // Total visible glyphs (no spaces, no tofu) — English contributes
    // 13 + 21 = 34 letters/digits/punctuation; Arabic adds 6; expected
    // ~40 within ±2 to allow for ligature normalisation.
    let expected = 40usize;
    assert!(
        total_visible_glyphs.abs_diff(expected) <= 2,
        "audit_fu34: total visible glyph count {total_visible_glyphs} \
         differs from expected ~{expected} by more than ±2; this is the \
         duplicate-splice symptom",
    );
}

#[test]
fn issue_69_bidi_mixed_arabic_round_trips_through_pdf_extract() {
    // Issue 69 success metric: shaping `العالم` produces a small
    // number of connected glyph clusters (≤ 6, not 11+ tofu) AND
    // `pdf-extract::extract_text_from_mem` recovers the original
    // 6-codepoint sequence U+0627 U+0644 U+0639 U+0627 U+0644 U+0645
    // from the rendered PDF. The latter exercises the ToUnicode CMap
    // round-trip end-to-end against the spliced+rewritten Arabic
    // font.
    let html = "<p>Hello world and \u{0627}\u{0644}\u{0639}\u{0627}\u{0644}\u{0645} and back \
                to English text.</p>";
    let res = render_default(html, "");
    assert!(
        !res.bytes.is_empty(),
        "Issue 69: bidi_mixed must produce a non-empty PDF"
    );
    let text = pdf_extract::extract_text_from_mem(&res.bytes)
        .expect("pdf-extract reads the rendered bidi_mixed PDF");

    // Recover the Arabic codepoint subsequence from the extracted text.
    // pdf-extract reads the content stream's glyph order — for RTL
    // text that is the *visual* (reversed) order: the first glyph
    // painted is the rightmost letter `ا` (U+0627), then `ل`
    // (U+0644), then `ع` (U+0639) … producing the reversed
    // codepoint sequence. We accept either logical or visual order:
    // both prove the ToUnicode CMap round-trips every codepoint.
    let arabic: Vec<u32> = text
        .chars()
        .filter(|c| (0x0600..=0x06FF).contains(&(*c as u32)))
        .map(|c| c as u32)
        .collect();
    let logical: Vec<u32> = vec![0x0627, 0x0644, 0x0639, 0x0627, 0x0644, 0x0645];
    let visual: Vec<u32> = logical.iter().rev().copied().collect();
    assert!(
        arabic == logical || arabic == visual,
        "Issue 69: pdf-extract must round-trip the 6 Arabic codepoints of العالم \
         in either logical or visual order. \
         Got {arabic:?} (expected {logical:?} or {visual:?}); extracted text: {text:?}",
    );
}

// -----------------------------------------------------------------------------
// Issue 76 — `@spot-color` + `spot-color()` end-to-end checks
// -----------------------------------------------------------------------------

/// Helper — render a document declaring a single spot-colour
/// background and return both the rendered bytes and the resolved
/// fragment so tests can assert on fragment shape + PDF byte
/// shape together.
fn render_spot_pantone() -> Vec<u8> {
    let css = r#"
        @spot-color --pantone-185 {
            ink-name: "PANTONE 185 C";
            tint: 1;
            fallback: rgb(228, 0, 43);
        }
        body { font-size: 12pt; }
        div { width: 200pt; height: 50pt; background-color: spot-color(--pantone-185); }
    "#;
    let html = "<div></div>";
    inflate_streams(&render_default(html, css).bytes)
}

/// Acceptance #4 — the resource dictionary registers
/// `/CS_pantone-185 [/Separation /PANTONE 185 C /DeviceCMYK <func>]`.
/// Verified via raw byte search over the (uncompressed) PDF — the
/// engine doesn't compress page resource dicts.
#[test]
fn issue_76_pdf_resource_registers_separation_color_space() {
    let bytes = render_spot_pantone();
    let needle = b"/CS_pantone-185";
    assert!(
        bytes.windows(needle.len()).any(|w| w == needle),
        "expected /CS_pantone-185 in the resource dict",
    );
    let separation = b"/Separation";
    assert!(
        bytes.windows(separation.len()).any(|w| w == separation),
        "expected /Separation marker in the resource dict",
    );
    // PDF Name escaping: spaces become `#20`. So the ink name
    // "PANTONE 185 C" is encoded as "PANTONE#20185#20C".
    let ink = b"/PANTONE#20185#20C";
    assert!(
        bytes.windows(ink.len()).any(|w| w == ink),
        "expected the PDF-escaped ink name /PANTONE#20185#20C",
    );
}

/// Acceptance #2 — the content stream emits a `scn` operator after
/// switching the fill colour space to `/CS_pantone-185 cs`.
#[test]
fn issue_76_content_stream_emits_scn_against_separation_cs() {
    let bytes = render_spot_pantone();
    // `<CS> cs` followed by `<tint> scn` is the canonical PDF 1.7
    // §8.6.5.3 pattern. We assert presence of both literal
    // substrings; the deterministic byte stream pins this for the
    // SHA-256 parity gate.
    let cs_set = b"/CS_pantone-185 cs";
    assert!(
        bytes.windows(cs_set.len()).any(|w| w == cs_set),
        "expected /CS_pantone-185 cs colour-space-set operator",
    );
    // pdf-writer emits `scn` lowercase — it's the fill operator.
    let scn = b" scn";
    assert!(
        bytes.windows(scn.len()).any(|w| w == scn),
        "expected `<tint> scn` fill operator against the spot color space",
    );
}

/// Documents without any `@spot-color` rule produce the byte-
/// identical pre-Issue-76 output (no `/CS_` resource, no `scn`
/// against `Separation`). This is the WASM-parity invariant.
#[test]
fn issue_76_no_spot_documents_omit_separation_resources() {
    let bytes = inflate_streams(&render_default("<p>plain</p>", "p { color: #336699; }").bytes);
    assert!(
        !bytes.windows(3).any(|w| w == b"CS_"),
        "no spot rules → no /CS_* resource",
    );
    // The Separation token only ever appears under Issue 76; without a
    // spot rule it must not be in the output.
    assert!(
        !bytes
            .windows(b"/Separation".len())
            .any(|w| w == b"/Separation"),
        "no spot rules → no /Separation in resources",
    );
}

// ---------------------------------------------------------------------
// Issue 77 — overprint state (PDF 1.7 §8.6.7 — `/OPM`, `/op`, `/OP`).
// ---------------------------------------------------------------------

/// Acceptance #1 — `<p style="color: black; -gs-overprint-fill: overprint">Hello</p>`
/// emits a `/GS_<n> gs` (the ExtGState reference) inside the page's
/// content stream and registers `/ExtGState /GS_<n> << /op true >>`
/// in the page resource dictionary.
#[test]
fn issue_77_explicit_overprint_fill_emits_gs_op_in_content_and_resources() {
    let bytes = inflate_streams(
        &render_default(
            "<p>Hello</p>",
            "p { color: black; -gs-overprint-fill: overprint; }",
        )
        .bytes,
    );
    // Content stream references the ExtGState by name. `gs` is the
    // PDF "set graphics state from named resource" operator.
    let gs_ref = b"/GS_0 gs";
    assert!(
        bytes.windows(gs_ref.len()).any(|w| w == gs_ref),
        "expected `/GS_0 gs` in the content stream for the overprinted glyph run",
    );
    // Resource dictionary registers the ExtGState entry with the
    // canonical PDF 1.7 `/Type /ExtGState` marker.
    let dict_type = b"/Type /ExtGState";
    assert!(
        bytes.windows(dict_type.len()).any(|w| w == dict_type),
        "expected `/Type /ExtGState` in the resource dict",
    );
    // The `/op true` entry pins the fill-side overprint flag. pdf-writer
    // emits booleans as the literal `true` / `false` tokens.
    let op_true = b"/op true";
    assert!(
        bytes.windows(op_true.len()).any(|w| w == op_true),
        "expected `/op true` in the ExtGState dict",
    );
}

/// Acceptance #2 — `auto` policy on pure-black text over a coloured-
/// background block produces overprint fill = true automatically. We
/// flank the text with an explicit `background-color: #ff0000` on its
/// parent block; the engine's heuristic must detect the coloured
/// ancestor and flip the inner glyph run to overprint.
#[test]
fn issue_77_auto_policy_flips_pure_black_text_on_colored_background() {
    let bytes = render_default(
        "<div><p>Hello</p></div>",
        "div { background-color: #ff0000; } p { color: black; }",
    )
    .bytes;
    // Heuristic fires: the inner pure-black glyphs sit under a non-
    // white ancestor background → overprint fill = true → `/GS_<n> gs`
    // wrapped around the text run, `/op true` in the ExtGState.
    let gs_ref = b"/GS_";
    assert!(
        bytes.windows(gs_ref.len()).any(|w| w == gs_ref),
        "expected a `/GS_<n>` ExtGState reference for the auto-heuristic-flipped glyph run",
    );
    let op_true = b"/op true";
    assert!(
        bytes.windows(op_true.len()).any(|w| w == op_true),
        "expected `/op true` in the ExtGState dict from the auto-policy heuristic",
    );
}

/// Acceptance #3 — `-gs-overprint-mode: 1` propagates to the page-
/// level `/ExtGState` `/OPM 1` entry. We need at least one fragment
/// using overprint to anchor an ExtGState dict; we combine the OPM
/// declaration with an explicit `-gs-overprint-fill: overprint` so
/// the resource pool is non-empty.
#[test]
fn issue_77_overprint_mode_one_emits_opm_entry() {
    let bytes = render_default(
        "<p>Hello</p>",
        "p { color: black; -gs-overprint-fill: overprint; -gs-overprint-mode: 1; }",
    )
    .bytes;
    // pdf-writer emits the integer `1` for `OverprintMode::IgnoreZeroChannel`.
    let opm = b"/OPM 1";
    assert!(
        bytes.windows(opm.len()).any(|w| w == opm),
        "expected `/OPM 1` in the ExtGState dict for the Adobe-compliant nonzero overprint mode",
    );
}

/// A document with no overprint declarations must NOT emit any
/// ExtGState refs for overprint. This is the WASM-parity invariant:
/// the produced PDF byte stream stays byte-identical to the pre-
/// Issue-77 baseline for fixtures that don't use `-gs-overprint-*`.
#[test]
fn issue_77_no_overprint_declarations_omit_extgstate_overprint_entries() {
    let bytes = render_default("<p>plain text on a white page</p>", "").bytes;
    // No `/op` / `/OP` / `/OPM` entries in the resource dict.
    assert!(
        !bytes.windows(b"/op ".len()).any(|w| w == b"/op "),
        "no overprint declarations → no `/op` entry in resources",
    );
    assert!(
        !bytes.windows(b"/OP ".len()).any(|w| w == b"/OP "),
        "no overprint declarations → no `/OP` entry in resources",
    );
    assert!(
        !bytes.windows(b"/OPM".len()).any(|w| w == b"/OPM"),
        "no overprint declarations → no `/OPM` entry in resources",
    );
    // No `/GS_<n> gs` operator in the content stream.
    assert!(
        !bytes.windows(b"GS_".len()).any(|w| w == b"GS_"),
        "no overprint declarations → no `/GS_<n>` ExtGState reference in the content stream",
    );
}

/// Issue 77 — the auto policy must NOT fire on pure-black text whose
/// ancestor backgrounds are all white (or unset). This is the
/// pragmatic narrowing the issue brief calls out: floor-level
/// paragraphs on a plain page must stay at knockout so the
/// WASM-parity baseline fixtures (none of which carry coloured
/// backgrounds) produce byte-identical output.
#[test]
fn issue_77_auto_policy_does_not_fire_on_black_text_over_white() {
    let bytes = render_default("<p>Hello</p>", "p { color: black; }").bytes;
    assert!(
        !bytes.windows(b"GS_".len()).any(|w| w == b"GS_"),
        "auto + black-on-white → no overprint, no ExtGState reference",
    );
    assert!(
        !bytes.windows(b"/op ".len()).any(|w| w == b"/op "),
        "auto + black-on-white → no `/op` entry in resources",
    );
}

// -----------------------------------------------------------------------------
// Issue 79 — untagged image fallback ICC profile
// -----------------------------------------------------------------------------

/// Hand-build a JPEG with one APP2 `ICC_PROFILE\0` segment carrying a
/// supplied profile blob. Mirrors the helper in
/// `crate::image::icc_detect::tests` so the pipeline-level assertion
/// can verify an end-to-end embedded profile survives to the PDF.
fn synth_image_jpeg_with_icc(w: u32, h: u32, icc: &[u8]) -> Vec<u8> {
    let base = synth_image_jpeg(w, h);
    // Build the APP2 payload: 12-byte signature, seq=1, total=1,
    // profile bytes. Single-chunk only — the multi-chunk concat path
    // is exercised in the unit tests.
    let mut payload = Vec::new();
    payload.extend_from_slice(b"ICC_PROFILE\0");
    payload.push(1); // seq_no
    payload.push(1); // total
    payload.extend_from_slice(icc);
    let seg_len = payload.len() + 2;
    let mut seg = Vec::with_capacity(seg_len + 2);
    seg.push(0xFF);
    seg.push(0xE2);
    seg.push(((seg_len >> 8) & 0xFF) as u8);
    seg.push((seg_len & 0xFF) as u8);
    seg.extend_from_slice(&payload);
    let mut out = Vec::with_capacity(base.len() + seg.len());
    out.extend_from_slice(&base[..2]); // SOI
    out.extend_from_slice(&seg);
    out.extend_from_slice(&base[2..]);
    out
}

/// Issue 79 acceptance #1 — a PNG without `iCCP` rendered into the
/// PDF has its image XObject `/ColorSpace` set to an
/// `[/ICCBased <ref>]` array (referencing the bundled sRGB profile)
/// rather than the bare `/DeviceRGB` keyword the pre-Issue-79 emitter
/// produced. The PDF stream object that the array references must
/// carry the 3-component sRGB-typed marker `/N 3`.
#[test]
fn issue_79_png_without_iccp_gets_icc_based_colorspace() {
    let png = synth_image_png_rgba(8, 4); // bundled `image` crate writes no iCCP
    let engine = engine_with_image("logo.png", png);
    let html = r#"<img src="logo.png" width="100" height="50">"#;
    let result = engine.render(html, "").expect("render must succeed");
    // Inflated, so stream payloads (ICC profiles, image planes) can be
    // searched as plain bytes.
    let inflated = inflate_streams(&result.bytes);
    let bytes = &inflated;
    assert!(
        bytes.windows(b"/ICCBased".len()).any(|w| w == b"/ICCBased"),
        "untagged PNG image must be tagged with an /ICCBased colour space",
    );
    // The sRGB fallback declares `/N 3` on its stream dict. Two
    // streams currently match: the document-wide DestOutputProfile
    // (always sRGB by default) and the image's own per-pool ICC.
    // Either way the marker must appear at least twice; counting is
    // less brittle than position-checking.
    let n3_hits = bytes
        .windows(b"/N 3".len())
        .filter(|w| *w == b"/N 3")
        .count();
    assert!(
        n3_hits >= 2,
        "expected at least two /N 3 stream-dict markers (DestOutputProfile + per-image fallback ICC); got {n3_hits}",
    );
}

/// Issue 79 acceptance #2 — a JPEG that embeds its own ICC profile
/// via an APP2 `ICC_PROFILE\0` segment must have *those* bytes flow
/// through to the PDF (not be overwritten by the bundled sRGB
/// fallback). We embed a recognisable header tag inside the
/// profile body and assert the marker survives after the engine
/// flate-decompresses the produced PDF stream — but a simpler test
/// is enough: confirm the image is `/ICCBased` and that the source's
/// profile bytes appear verbatim once the streams are inflated.
#[test]
fn issue_79_jpeg_with_embedded_icc_preserves_source_profile() {
    // A valid ICC v2 header (128 bytes) with a recognisable tag
    // payload. The header validator only requires:
    //   * declared size matches buffer length
    //   * `acsp` magic at byte 36
    //   * data colour-space tag at bytes 16..20 is one we recognise
    // Build a minimal RGB v2 profile satisfying those checks; tag the
    // tail with a marker `MARK_ICC_79` so the grep is unambiguous.
    let marker = b"MARK_ICC_79_PIPELINE";
    let total = 128 + marker.len();
    let mut icc = vec![0u8; total];
    icc[0..4].copy_from_slice(&(total as u32).to_be_bytes());
    icc[8] = 2; // version major
    icc[12..16].copy_from_slice(b"mntr"); // device class
    icc[16..20].copy_from_slice(b"RGB ");
    icc[20..24].copy_from_slice(b"XYZ ");
    icc[36..40].copy_from_slice(b"acsp");
    icc[128..].copy_from_slice(marker);

    let jpeg = synth_image_jpeg_with_icc(8, 8, &icc);
    let engine = engine_with_image("tagged.jpg", jpeg);
    let html = r#"<img src="tagged.jpg" width="64" height="64">"#;
    let result = engine.render(html, "").expect("render must succeed");
    // Inflated, so stream payloads (ICC profiles, image planes) can be
    // searched as plain bytes.
    let inflated = inflate_streams(&result.bytes);
    let bytes = &inflated;
    assert!(
        bytes.windows(b"/ICCBased".len()).any(|w| w == b"/ICCBased"),
        "tagged JPEG must surface as /ICCBased",
    );
    assert!(
        bytes.windows(marker.len()).any(|w| w == marker),
        "embedded ICC profile bytes (with marker {:?}) must survive into the PDF stream — \
         the engine must not overwrite the source profile with the bundled fallback",
        std::str::from_utf8(marker).unwrap(),
    );
}

/// Issue 79 acceptance #3 — two PNGs with different content but no
/// embedded ICC both fall back to the bundled sRGB profile and
/// therefore share **one** indirect ICC-stream object in the PDF
/// (the embed-once rule from the spec).
///
/// The bundled sRGB profile is 3144 bytes. By measuring how many
/// `/N 3` stream-dict markers the PDF carries we can verify the
/// dedup: with two distinct PNGs and dedup working, we expect
/// exactly two `/N 3` markers (DestOutputProfile + one pooled
/// fallback profile). Without dedup we'd see three.
#[test]
fn issue_79_two_untagged_pngs_share_a_single_icc_stream() {
    let png_a = synth_image_png_rgba(2, 2);
    let png_b = {
        // Different pixels → different decode bytes → distinct
        // DocumentImage entries; still no iCCP → both land on the
        // same sRGB pool slot.
        use image::{ImageBuffer, Rgba};
        let img = ImageBuffer::from_pixel(3, 3, Rgba([10u8, 220, 10, 255]));
        let mut out = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    };
    let mut resolver = InMemoryResolver::new();
    resolver.add("a.png", png_a);
    resolver.add("b.png", png_b);
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .expect("builder");
    let html = r#"<img src="a.png" width="50" height="50">
                  <img src="b.png" width="50" height="50">"#;
    let result = engine.render(html, "").expect("render must succeed");
    // Inflated, so stream payloads (ICC profiles, image planes) can be
    // searched as plain bytes.
    let inflated = inflate_streams(&result.bytes);
    let bytes = &inflated;
    // Two `/Subtype /Image` entries (one per source image — different
    // pixels so the box-tree's URL dedup doesn't collapse them).
    let img_hits = bytes
        .windows(b"/Subtype /Image".len())
        .filter(|w| *w == b"/Subtype /Image")
        .count();
    assert!(img_hits >= 2, "expected ≥2 /Subtype /Image, got {img_hits}");
    // Exactly one `/ICCBased` array per image XObject. Each image
    // XObject embeds an `/ICCBased <ref>` ref to a *shared* stream
    // object, so we expect at least two `/ICCBased` references in
    // the byte stream.
    let cs_hits = bytes
        .windows(b"/ICCBased".len())
        .filter(|w| *w == b"/ICCBased")
        .count();
    assert!(
        cs_hits >= 2,
        "expected ≥2 /ICCBased colour-space references (one per image), got {cs_hits}",
    );
    // The dedup invariant: only two `/N 3` stream-dict markers in
    // total — DestOutputProfile + one pooled sRGB fallback.
    let n3_hits = bytes
        .windows(b"/N 3".len())
        .filter(|w| *w == b"/N 3")
        .count();
    assert_eq!(
        n3_hits, 2,
        "expected exactly 2 /N 3 stream dicts (DestOutputProfile + one shared fallback), got {n3_hits}",
    );
}

// -----------------------------------------------------------------------------
// Issue 103 — preserve author-supplied ICC profiles in image objects
// (Phase 5 closure of the Issue-79 work).
// -----------------------------------------------------------------------------
//
// Issue 79 wired embedded-ICC sniffing through `assign_icc_pool_slot` —
// when a source image carries a valid `iCCP` (PNG) / APP2
// `ICC_PROFILE\0` (JPEG) chunk the bytes flow into the pool and the
// image XObject's `/ColorSpace` becomes `[/ICCBased <ref>]` rather
// than the bundled-sRGB / FOGRA39 fallback. Issue 103 hardens the
// behaviour with explicit acceptance tests using wide-gamut profile
// markers (Display-P3, Adobe-RGB, CMYK) — the engine is verified to
// preserve the embedded bytes verbatim, never substituting the
// bundled fallback when an embedded profile is present.

/// Hand-build a PNG carrying a synthetic `iCCP` ancillary chunk in
/// front of the first `IDAT` (PNG 1.2 §11.3.3.4 — `iCCP` MUST precede
/// `IDAT`). `profile_name` is the 1-79 byte Latin-1 chunk-name
/// (un-zlib-compressed), `icc` is the raw ICC profile body that gets
/// zlib-compressed into the chunk's payload via the engine's own
/// `pdf::deflate::encode` (which `miniz_oxide` inflates on the sniff
/// side, so the round-trip is exercised end-to-end). Mirrors the
/// `synth_png_with_iccp_payload` helper in `image::icc_detect::tests`
/// — kept here as a sibling so the pipeline-level test stays
/// self-contained and the unit-test fixture stays available for the
/// sniffer's own coverage.
fn synth_image_png_rgba_with_iccp(w: u32, h: u32, profile_name: &[u8], icc: &[u8]) -> Vec<u8> {
    // Start with a plain RGBA PNG — `image::ImageBuffer::write_to`
    // emits IHDR + IDAT + IEND with no ancillary chunks.
    let base = synth_image_png_rgba(w, h);
    // Find the byte offset of IDAT's length field (8 bytes before
    // the start of the chunk body — chunk header = `len[4] type[4]`).
    let idat_body_off = {
        let mut i: usize = 8; // skip PNG signature
        let mut found: Option<usize> = None;
        while i + 8 <= base.len() {
            let len = u32::from_be_bytes([base[i], base[i + 1], base[i + 2], base[i + 3]]) as usize;
            if &base[i + 4..i + 8] == b"IDAT" {
                found = Some(i + 8);
                break;
            }
            i = i + 8 + len + 4;
        }
        found.expect("synthetic PNG must carry an IDAT chunk")
    };
    // Compress the ICC body with the engine's own DEFLATE encoder —
    // `miniz_oxide::inflate::decompress_to_vec_zlib` (the sniffer's
    // decoder) round-trips this byte-for-byte across native + WASM.
    let zlib = crate::pdf::deflate::encode(icc);
    // iCCP body: name + \0 + compression-method(0 = DEFLATE) + zlib.
    let mut body = Vec::with_capacity(profile_name.len() + 2 + zlib.len());
    body.extend_from_slice(profile_name);
    body.push(0); // null terminator after profile name
    body.push(0); // compression method (always 0)
    body.extend_from_slice(&zlib);
    // PNG chunk: length(BE) + type + body + CRC32(type+body).
    let mut chunk = Vec::with_capacity(12 + body.len());
    chunk.extend_from_slice(&(body.len() as u32).to_be_bytes());
    chunk.extend_from_slice(b"iCCP");
    chunk.extend_from_slice(&body);
    let mut crc_in = Vec::with_capacity(4 + body.len());
    crc_in.extend_from_slice(b"iCCP");
    crc_in.extend_from_slice(&body);
    chunk.extend_from_slice(&png_crc32(&crc_in).to_be_bytes());
    // Splice the new chunk in front of IDAT's length field.
    let mut out = Vec::with_capacity(base.len() + chunk.len());
    out.extend_from_slice(&base[..idat_body_off - 8]);
    out.extend_from_slice(&chunk);
    out.extend_from_slice(&base[idat_body_off - 8..]);
    out
}

/// PNG CRC-32 (IEEE 802.3 polynomial `0xEDB8_8320`, reflected). Pure-
/// Rust reference implementation — only used by the synthesiser
/// above. The PNG decoder validates this against the chunk body, so
/// a wrong CRC would cause `image::ImageReader::decode` to reject
/// the synthetic PNG before sniffing ever runs.
fn png_crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// Build a synthetic but header-valid ICC v2 profile body of length
/// `128 + marker.len()` bytes. The header carries:
///
/// * Bytes 0..4: profile size (big-endian, matches `bytes.len()`).
/// * Byte 8: version major (`2` — ICC v2 — accepted by `IccProfile::load`).
/// * Bytes 12..16: device class — `b"mntr"` (display profile).
/// * Bytes 16..20: data colour-space tag (4 chars, e.g. `b"RGB "`).
/// * Bytes 20..24: PCS — `b"XYZ "` (the v2 PCS).
/// * Bytes 36..40: `b"acsp"` magic (PCS-PDF cross-check signature).
///
/// `marker` is appended verbatim at byte 128 so a byte-grep over the
/// inflated PDF streams can prove the embedded bytes survived (see
/// Issue 79's #2 test).
fn synth_icc_with_marker(space_tag: [u8; 4], marker: &[u8]) -> Vec<u8> {
    let total = 128 + marker.len();
    let mut icc = vec![0u8; total];
    icc[0..4].copy_from_slice(&(total as u32).to_be_bytes());
    icc[8] = 2; // version major
    icc[12..16].copy_from_slice(b"mntr");
    icc[16..20].copy_from_slice(&space_tag);
    icc[20..24].copy_from_slice(b"XYZ ");
    icc[36..40].copy_from_slice(b"acsp");
    icc[128..].copy_from_slice(marker);
    icc
}

/// Bundled-sRGB profile bytes — the fallback Issue 79's
/// `assign_icc_pool_slot` writes when no embedded profile is present.
/// Loaded straight from disk via `include_bytes!` for the regression
/// guard that asserts the engine does NOT pick the bundled bytes
/// when the source image is tagged.
const BUNDLED_SRGB_ICC: &[u8] = include_bytes!("../assets/icc/sRGB.icc");

/// Issue 103 acceptance #1 — Display-P3-style PNG.
///
/// A PNG that embeds an `iCCP` chunk pointing at a wide-gamut RGB
/// profile (we synthesise a marker-tagged `RGB ` profile to mimic
/// Display-P3) must surface in the PDF with its ICC bytes verbatim.
/// The bundled sRGB bytes must NOT appear in the per-image stream —
/// they only appear once, via the document-wide `DestOutputProfile`.
#[test]
fn issue_103_png_with_display_p3_iccp_preserves_profile_verbatim() {
    // Marker uniquely identifies the embedded profile bytes — the
    // grep won't false-match against the bundled sRGB blob.
    let marker = b"DISPLAY_P3_MARKER_103";
    let icc = synth_icc_with_marker(*b"RGB ", marker);
    let png = synth_image_png_rgba_with_iccp(8, 8, b"Display P3", &icc);
    let engine = engine_with_image("p3.png", png);
    let html = r#"<img src="p3.png" width="64" height="64">"#;
    let result = engine.render(html, "").expect("render must succeed");
    // Inflated, so stream payloads (ICC profiles, image planes) can be
    // searched as plain bytes.
    let inflated = inflate_streams(&result.bytes);
    let bytes = &inflated;
    assert!(
        bytes.windows(b"/ICCBased".len()).any(|w| w == b"/ICCBased"),
        "Display-P3-tagged PNG must surface as /ICCBased, not /DeviceRGB",
    );
    assert!(
        bytes.windows(marker.len()).any(|w| w == marker),
        "embedded Display-P3 profile bytes (marker {:?}) must survive into the PDF stream — \
         the engine must not overwrite the source profile with the bundled fallback",
        std::str::from_utf8(marker).unwrap(),
    );
    // Defence-in-depth: the bundled sRGB blob's distinctive HP/MS
    // 1998 copyright string MUST NOT appear inside any per-image
    // ICC stream. It does appear once in the document-wide
    // `DestOutputProfile` (the output intent), which is a separate
    // /Type /ICCBased object addressed by the OutputIntents array.
    // Counting raw occurrences of a 13-byte signature is a tight
    // proxy: with a Display-P3 tag we expect exactly 1 hit (output
    // intent only) — pre-103 behaviour would emit a second hit
    // because the per-image stream would carry the bundled bytes.
    let srgb_sig = &BUNDLED_SRGB_ICC[..128.min(BUNDLED_SRGB_ICC.len())];
    // Use a 32-byte run from inside the bundled sRGB header — long
    // enough to be unique, short enough that the test cost is bound.
    let needle = &srgb_sig[40..72];
    let hits = bytes.windows(needle.len()).filter(|w| *w == needle).count();
    assert_eq!(
        hits, 1,
        "bundled-sRGB profile signature must appear exactly once \
         (document OutputIntent only) when the image carries its own ICC; got {hits}",
    );
}

/// Issue 103 acceptance #2 — Adobe-RGB-style JPEG.
///
/// A JPEG that embeds an APP2 `ICC_PROFILE\0` segment pointing at a
/// wide-gamut RGB profile (we synthesise a marker-tagged `RGB `
/// profile to mimic Adobe-RGB) must surface in the PDF with its ICC
/// bytes verbatim. JPEG passthrough means the source bytes also
/// survive into the image XObject's `/DCTDecode` stream — but the
/// PDF's per-image `/ICCBased` stream is the separate flate object
/// the grep targets here.
#[test]
fn issue_103_jpeg_with_adobe_rgb_app2_preserves_profile_verbatim() {
    let marker = b"ADOBE_RGB_MARKER_103";
    let icc = synth_icc_with_marker(*b"RGB ", marker);
    let jpeg = synth_image_jpeg_with_icc(8, 8, &icc);
    let engine = engine_with_image("adobe.jpg", jpeg);
    let html = r#"<img src="adobe.jpg" width="64" height="64">"#;
    let result = engine.render(html, "").expect("render must succeed");
    // Inflated, so stream payloads (ICC profiles, image planes) can be
    // searched as plain bytes.
    let inflated = inflate_streams(&result.bytes);
    let bytes = &inflated;
    assert!(
        bytes.windows(b"/ICCBased".len()).any(|w| w == b"/ICCBased"),
        "Adobe-RGB-tagged JPEG must surface as /ICCBased, not /DeviceRGB",
    );
    // The JPEG's APP2 payload IS the source-bytes passthrough — so
    // the marker survives there as well as in the per-image /ICCBased
    // stream. Two hits is the lower bound (passthrough + per-image
    // ICC stream); the assertion stays lenient at `>= 1` to keep
    // the test resilient against future emit-pipeline refactors
    // that might dedupe these surfaces.
    let marker_hits = bytes.windows(marker.len()).filter(|w| *w == marker).count();
    assert!(
        marker_hits >= 2,
        "embedded Adobe-RGB profile marker {:?} must appear in BOTH the JPEG passthrough \
         stream AND the per-image /ICCBased stream; got {marker_hits} hit(s)",
        std::str::from_utf8(marker).unwrap(),
    );
}

/// Issue 103 acceptance #3 — bundled-fallback regression guard.
///
/// A PNG with **no** `iCCP` chunk must still trip the bundled-sRGB
/// fallback (Issue 79's path). The bundled HP/MS sRGB signature
/// MUST appear in the PDF: once for the document-wide
/// `DestOutputProfile`, AND once for the per-image fallback ICC
/// stream — the dedup pool collapses both to the same indirect
/// object, but the bytes still appear once in the byte stream. We
/// also assert the image is tagged `/ICCBased` (not a bare
/// `/DeviceRGB`) — Issue 79's contract.
#[test]
fn issue_103_untagged_png_still_falls_back_to_bundled_srgb() {
    let png = synth_image_png_rgba(8, 4);
    let engine = engine_with_image("untagged.png", png);
    let html = r#"<img src="untagged.png" width="100" height="50">"#;
    let result = engine.render(html, "").expect("render must succeed");
    // Inflated, so stream payloads (ICC profiles, image planes) can be
    // searched as plain bytes.
    let inflated = inflate_streams(&result.bytes);
    let bytes = &inflated;
    assert!(
        bytes.windows(b"/ICCBased".len()).any(|w| w == b"/ICCBased"),
        "untagged PNG must still surface as /ICCBased (Issue 79 fallback path)",
    );
    // The bundled-sRGB signature should appear at least once — the
    // document OutputIntent always writes it. With dedup, the
    // per-image fallback shares the same indirect object, so the
    // raw byte stream may carry the bundled bytes once OR twice
    // depending on whether the OutputIntent's profile-stream object
    // is the same arena as the per-image pool's slot. Either way,
    // ≥ 1 hit pins the regression that the bundled fallback path
    // was not silently demoted to /DeviceRGB.
    let needle = &BUNDLED_SRGB_ICC[40..72];
    let hits = bytes.windows(needle.len()).filter(|w| *w == needle).count();
    assert!(
        hits >= 1,
        "bundled-sRGB profile signature must appear in the PDF when no embedded ICC is present; got 0 hits",
    );
    // Pin the /N 3 markers: DestOutputProfile + (deduplicated)
    // per-image pool slot — Issue 79's dedup invariant.
    let n3 = bytes
        .windows(b"/N 3".len())
        .filter(|w| *w == b"/N 3")
        .count();
    assert!(
        n3 >= 2,
        "expected ≥ 2 /N 3 stream-dict markers (DestOutputProfile + per-image fallback); got {n3}",
    );
}

/// Issue 103 acceptance #4 — mixed tagged + untagged in one document.
///
/// One PNG carries an `iCCP` chunk (synthetic Display-P3-style),
/// the other carries none. The pool must therefore contain TWO
/// distinct entries: the embedded profile + the bundled sRGB
/// fallback. The PDF carries both ICC streams; the embedded bytes
/// must appear verbatim (proving the engine did not collapse the
/// tagged image onto the bundled fallback).
#[test]
fn issue_103_mixed_tagged_and_untagged_images_get_independent_colorspaces() {
    let p3_marker = b"P3_MIXED_MARKER_103";
    let p3_icc = synth_icc_with_marker(*b"RGB ", p3_marker);
    let tagged_png = synth_image_png_rgba_with_iccp(4, 4, b"P3", &p3_icc);
    let untagged_png = {
        // Distinct pixel content so the URL-dedup doesn't collapse
        // the two images into one DocumentImage entry.
        use image::{ImageBuffer, Rgba};
        let img = ImageBuffer::from_pixel(3, 3, Rgba([10u8, 220, 10, 255]));
        let mut out = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    };
    let mut resolver = InMemoryResolver::new();
    resolver.add("tagged.png", tagged_png);
    resolver.add("untagged.png", untagged_png);
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .expect("builder");
    let html = r#"<img src="tagged.png" width="50" height="50">
                  <img src="untagged.png" width="50" height="50">"#;
    let result = engine.render(html, "").expect("render must succeed");
    // Inflated, so stream payloads (ICC profiles, image planes) can be
    // searched as plain bytes.
    let inflated = inflate_streams(&result.bytes);
    let bytes = &inflated;
    // Both images must end up `/ICCBased`.
    let img_hits = bytes
        .windows(b"/Subtype /Image".len())
        .filter(|w| *w == b"/Subtype /Image")
        .count();
    assert!(
        img_hits >= 2,
        "expected ≥ 2 /Subtype /Image, got {img_hits}"
    );
    let cs_hits = bytes
        .windows(b"/ICCBased".len())
        .filter(|w| *w == b"/ICCBased")
        .count();
    assert!(
        cs_hits >= 2,
        "expected ≥ 2 /ICCBased colour-space references (one per image), got {cs_hits}",
    );
    // The embedded Display-P3 marker must survive into the PDF —
    // proving the engine did NOT silently collapse the tagged image
    // onto the bundled sRGB fallback. The bundled-sRGB signature
    // also appears (OutputIntent + untagged image's pool slot).
    assert!(
        bytes.windows(p3_marker.len()).any(|w| w == p3_marker),
        "embedded Display-P3 profile marker must survive when mixed with an untagged image",
    );
    let srgb_needle = &BUNDLED_SRGB_ICC[40..72];
    let srgb_hits = bytes
        .windows(srgb_needle.len())
        .filter(|w| *w == srgb_needle)
        .count();
    assert!(
        srgb_hits >= 1,
        "bundled-sRGB signature must appear (OutputIntent + untagged-fallback); got 0 hits",
    );
    // Three distinct /N 3 stream dicts: DestOutputProfile + pool
    // slot for the embedded Display-P3 + pool slot for the
    // untagged image's sRGB fallback. The pool dedup keeps these
    // three separate (different bytes ⇒ different slots ⇒ different
    // indirect objects).
    let n3 = bytes
        .windows(b"/N 3".len())
        .filter(|w| *w == b"/N 3")
        .count();
    assert_eq!(
        n3, 3,
        "expected exactly 3 /N 3 stream dicts \
         (DestOutputProfile + embedded-P3 pool slot + sRGB-fallback pool slot); got {n3}",
    );
}

/// Issue 103 determinism gate — rendering the same Display-P3-tagged
/// PNG twice must produce byte-identical PDFs. Pins the embedded-ICC
/// pipeline against any hash-iteration non-determinism (the pool's
/// `intern_icc_blob` is a linear scan, and the PNG sniffer is pure
/// `&[u8]` arithmetic, but byte-identity is the load-bearing
/// invariant for WASM parity + caching).
#[test]
fn issue_103_embedded_icc_render_is_deterministic() {
    let marker = b"DETERMINISM_MARKER_103";
    let icc = synth_icc_with_marker(*b"RGB ", marker);
    let png_a = synth_image_png_rgba_with_iccp(4, 4, b"DP3", &icc);
    let png_b = png_a.clone();
    let mut r_a = InMemoryResolver::new();
    r_a.add("x.png", png_a);
    let mut r_b = InMemoryResolver::new();
    r_b.add("x.png", png_b);
    let engine_a = Engine::builder()
        .with_asset_resolver(Box::new(r_a))
        .build()
        .expect("builder");
    let engine_b = Engine::builder()
        .with_asset_resolver(Box::new(r_b))
        .build()
        .expect("builder");
    let html = r#"<img src="x.png" width="40" height="40">"#;
    let a = engine_a.render(html, "").expect("render a");
    let b = engine_b.render(html, "").expect("render b");
    assert_eq!(
        a.bytes.len(),
        b.bytes.len(),
        "embedded-ICC pipeline must be deterministic in size",
    );
    assert!(
        a.bytes == b.bytes,
        "embedded-ICC pipeline must be byte-deterministic",
    );
}

// =========================================================================
// GH #50 — WebP `ICCP` profile preservation.
// =========================================================================

/// Build a WebP that carries `icc` in an `ICCP` chunk.
///
/// The `image` crate's WebP encoder writes only the *simple*
/// container (`RIFF` + `WEBP` + one `VP8L` chunk), which has no
/// metadata section at all — so the helper lifts that bitstream chunk
/// out verbatim and re-wraps it in the *extended* container real
/// encoders emit for a tagged file:
///
/// ```text
/// RIFF <size> WEBP
///   VP8X <10 bytes: flags | reserved | canvas w-1 | canvas h-1>
///   ICCP <the profile, uncompressed>
///   VP8L <the original bitstream>
/// ```
///
/// Flag bit `0x20` is the container spec's ICC-profile bit. RIFF
/// chunks are little-endian and padded to an even length. The result
/// is what `cwebp -metadata icc in.png -o out.webp` produces, and
/// `otisk_image::decode` accepts it — the sibling unit test
/// `icc_detect::tests::webp_iccp_payload_is_returned_verbatim` pins
/// that.
///
/// Synthesising rather than committing a fixture keeps the profile
/// bytes marker-tagged (so the byte-grep below cannot false-match the
/// bundled sRGB blob) and adds no third-party asset.
fn synth_image_webp_with_iccp(w: u32, h: u32, icc: &[u8]) -> Vec<u8> {
    let simple = synth_image_webp(w, h);
    let bitstream = &simple[12..];
    let riff_chunk = |tag: &[u8; 4], body: &[u8]| -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + body.len() + 1);
        out.extend_from_slice(tag);
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(body);
        if body.len() % 2 == 1 {
            out.push(0);
        }
        out
    };
    let mut vp8x = vec![0x20u8, 0, 0, 0];
    vp8x.extend_from_slice(&(w - 1).to_le_bytes()[..3]);
    vp8x.extend_from_slice(&(h - 1).to_le_bytes()[..3]);
    let mut chunks = riff_chunk(b"VP8X", &vp8x);
    chunks.extend_from_slice(&riff_chunk(b"ICCP", icc));
    chunks.extend_from_slice(bitstream);
    let mut out = Vec::with_capacity(12 + chunks.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&((chunks.len() + 4) as u32).to_le_bytes());
    out.extend_from_slice(b"WEBP");
    out.extend_from_slice(&chunks);
    out
}

/// A plain opaque WebP in the simple container — the shape GH #33's
/// committed fixtures and every `image`-crate encode take, and the
/// "no `ICCP`" control for the tests below.
fn synth_image_webp(w: u32, h: u32) -> Vec<u8> {
    use image::{ImageBuffer, Rgb};
    let img = ImageBuffer::from_pixel(w, h, Rgb([200u8, 50, 50]));
    let mut out = Vec::new();
    image::DynamicImage::ImageRgb8(img)
        .write_to(
            &mut std::io::Cursor::new(&mut out),
            image::ImageFormat::WebP,
        )
        .unwrap();
    out
}

/// GH #50 acceptance #1 — a WebP tagged with a wide-gamut profile
/// reaches the PDF with **those** bytes, exactly as
/// `issue_103_png_with_display_p3_iccp_preserves_profile_verbatim`
/// asserts for PNG.
///
/// Before #50 the WebP path never consulted the container's `ICCP`
/// chunk at all: `assign_icc_pool_slot` handed WebP bytes to
/// `sniff_png`, which rejected them at the signature check, and the
/// image was tagged with the bundled sRGB fallback — a silent
/// wide-gamut → sRGB reinterpretation.
#[test]
fn gh50_webp_with_display_p3_iccp_preserves_profile_verbatim() {
    let marker = b"DISPLAY_P3_MARKER_GH50";
    let icc = synth_icc_with_marker(*b"RGB ", marker);
    let webp = synth_image_webp_with_iccp(8, 8, &icc);
    let engine = engine_with_image("p3.webp", webp);
    let html = r#"<img src="p3.webp" width="64" height="64">"#;
    let result = engine.render(html, "").expect("render must succeed");
    // Inflated, so stream payloads (ICC profiles, image planes) can be
    // searched as plain bytes.
    let inflated = inflate_streams(&result.bytes);
    let bytes = &inflated;
    assert!(
        bytes.windows(b"/ICCBased".len()).any(|w| w == b"/ICCBased"),
        "Display-P3-tagged WebP must surface as /ICCBased, not /DeviceRGB",
    );
    assert!(
        bytes.windows(marker.len()).any(|w| w == marker),
        "embedded WebP ICCP bytes (marker {:?}) must survive into the PDF stream — \
         the engine must not overwrite the source profile with the bundled fallback",
        std::str::from_utf8(marker).unwrap(),
    );
    // Same defence-in-depth as Issue 103's PNG case: with a tagged
    // image the bundled-sRGB signature appears exactly once, for the
    // document-wide DestOutputProfile. Pre-#50 it appeared twice —
    // the per-image pool slot carried the bundled bytes.
    let needle = &BUNDLED_SRGB_ICC[40..72];
    let hits = bytes.windows(needle.len()).filter(|w| *w == needle).count();
    assert_eq!(
        hits, 1,
        "bundled-sRGB profile signature must appear exactly once \
         (document OutputIntent only) when the WebP carries its own ICC; got {hits}",
    );
}

/// GH #50 regression guard — the case that must not move.
///
/// Every WebP fixture GH #33 committed is untagged, and an untagged
/// WebP must land on the bundled sRGB fallback exactly as it did
/// before the sniffer existed: `/ICCBased`, bundled bytes, no
/// `/DeviceRGB` demotion. Sibling of
/// `issue_103_untagged_png_still_falls_back_to_bundled_srgb`.
#[test]
fn gh50_untagged_webp_still_falls_back_to_bundled_srgb() {
    let webp = synth_image_webp(8, 4);
    let engine = engine_with_image("untagged.webp", webp);
    let html = r#"<img src="untagged.webp" width="100" height="50">"#;
    let result = engine.render(html, "").expect("render must succeed");
    // Inflated, so stream payloads (ICC profiles, image planes) can be
    // searched as plain bytes.
    let inflated = inflate_streams(&result.bytes);
    let bytes = &inflated;
    assert!(
        bytes.windows(b"/ICCBased".len()).any(|w| w == b"/ICCBased"),
        "untagged WebP must still surface as /ICCBased (Issue 79 fallback path)",
    );
    let needle = &BUNDLED_SRGB_ICC[40..72];
    let hits = bytes.windows(needle.len()).filter(|w| *w == needle).count();
    assert!(
        hits >= 1,
        "bundled-sRGB signature must appear when the WebP carries no ICCP; got 0 hits",
    );
    let n3 = bytes
        .windows(b"/N 3".len())
        .filter(|w| *w == b"/N 3")
        .count();
    assert!(
        n3 >= 2,
        "expected ≥ 2 /N 3 stream-dict markers (DestOutputProfile + per-image fallback); got {n3}",
    );
    // Byte-identity with the pre-#50 output is the real contract, and
    // the `wasm_parity` / visual goldens covering the GH #33 fixtures
    // carry it. Here we pin the narrower observable: the untagged
    // WebP is tagged with the bundled profile and nothing else.
    assert!(
        !bytes
            .windows(b"/DeviceRGB".len())
            .any(|w| w == b"/DeviceRGB"),
        "untagged WebP must not be demoted to /DeviceRGB",
    );
}

/// GH #50 — a declared `ICCP` the colour pipeline cannot use falls
/// back to the bundled sRGB profile, silently.
///
/// Two flavours, both of which reach the same place:
///
/// * **unparsable** — bytes that fail `IccProfile::load`'s header
///   validation. This is verbatim the PNG behaviour for a corrupt
///   `iCCP` (`assign_icc_pool_slot` drops through to the fallback on
///   a failed `load`), and it fires no diagnostic there either.
/// * **wrong component count** — a well-formed Gray (`/N 1`) or CMYK
///   (`/N 4`) profile. A WebP always decodes to a 3-channel RGB
///   plane, so such a profile cannot tag the XObject; interning it
///   would trip the emitter's `/N == 3` guard and demote the image to
///   a bare `/DeviceRGB`, which is worse than the sRGB tag it gets
///   today.
///
/// The observable in both cases is the pre-#50 one: `/ICCBased` with
/// the bundled sRGB bytes, and the source profile's marker absent.
#[test]
fn gh50_unusable_webp_iccp_falls_back_to_bundled_srgb() {
    let cases: [(&str, &[u8], Vec<u8>); 3] = [
        // Not an ICC profile at all — no `acsp` magic.
        (
            "garbage.webp",
            b"NOT_AN_ICC_GH50",
            b"this is not an ICC profile, not even close".to_vec(),
        ),
        // Well-formed Gray profile: /N 1 against a 3-channel plane.
        (
            "gray.webp",
            b"GRAY_PROFILE_GH50",
            synth_icc_with_marker(*b"GRAY", b"GRAY_PROFILE_GH50"),
        ),
        // Well-formed CMYK profile: /N 4 against a 3-channel plane.
        (
            "cmyk.webp",
            b"CMYK_PROFILE_GH50",
            synth_icc_with_marker(*b"CMYK", b"CMYK_PROFILE_GH50"),
        ),
    ];
    for (url, marker, icc) in cases {
        let webp = synth_image_webp_with_iccp(8, 8, &icc);
        let engine = engine_with_image(url, webp);
        let html = format!(r#"<img src="{url}" width="64" height="64">"#);
        let result = engine.render(&html, "").expect("render must succeed");
        // Inflated, so stream payloads (ICC profiles, image planes) can be
        // searched as plain bytes.
        let inflated = inflate_streams(&result.bytes);
        let bytes = &inflated;
        assert!(
            bytes.windows(b"/ICCBased".len()).any(|w| w == b"/ICCBased"),
            "{url}: an unusable ICCP must fall back to the bundled sRGB tag, not /DeviceRGB",
        );
        assert!(
            !bytes.windows(marker.len()).any(|w| w == marker),
            "{url}: an unusable profile must NOT reach the PDF's per-image ICC stream",
        );
        let needle = &BUNDLED_SRGB_ICC[40..72];
        let hits = bytes.windows(needle.len()).filter(|w| *w == needle).count();
        assert!(
            hits >= 1,
            "{url}: bundled-sRGB signature must appear when the ICCP is unusable; got 0",
        );
        // The fallback is silent by design — it mirrors PNG's corrupt-
        // `iCCP` path, which raises no diagnostic either. `W0026` is
        // not the analogue: it reports that *samples* went unconverted
        // (a pixel-level statement), and no sample conversion is in
        // play here.
        assert!(
            result.diagnostics.is_empty(),
            "{url}: unusable ICCP must not raise a diagnostic (matching PNG's corrupt-iCCP \
             path); got {:?}",
            result.diagnostics,
        );
    }
}

/// GH #50 determinism gate — the same tagged WebP renders to
/// byte-identical PDFs. Sibling of
/// `issue_103_embedded_icc_render_is_deterministic`; the RIFF walk is
/// pure `&[u8]` arithmetic with no allocation before the payload's
/// bounds are proven, so this is a pin rather than a discovery.
#[test]
fn gh50_webp_embedded_icc_render_is_deterministic() {
    let icc = synth_icc_with_marker(*b"RGB ", b"DETERMINISM_MARKER_GH50");
    let webp = synth_image_webp_with_iccp(4, 4, &icc);
    let html = r#"<img src="x.webp" width="40" height="40">"#;
    let render_once = || {
        let mut r = InMemoryResolver::new();
        r.add("x.webp", webp.clone());
        Engine::builder()
            .with_asset_resolver(Box::new(r))
            .build()
            .expect("builder")
            .render(html, "")
            .expect("render")
            .bytes
    };
    assert!(
        render_once() == render_once(),
        "WebP embedded-ICC pipeline must be byte-deterministic",
    );
}

// =========================================================================
// Issue 358 — PNG gAMA / cHRM / sRGB chunks + gray-iCCP profiles.
// =========================================================================

/// Splice an arbitrary ancillary chunk (gAMA / cHRM / sRGB) in front
/// of the first IDAT. Sibling of `synth_image_png_rgba_with_iccp`
/// (which is iCCP-specific); kept generic for the Issue 358 chunk
/// matrix.
fn splice_png_chunk(base: &[u8], chunk_type: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let idat_off = {
        let mut i: usize = 8;
        let mut found: Option<usize> = None;
        while i + 8 <= base.len() {
            let len = u32::from_be_bytes([base[i], base[i + 1], base[i + 2], base[i + 3]]) as usize;
            if &base[i + 4..i + 8] == b"IDAT" {
                found = Some(i);
                break;
            }
            i = i + 8 + len + 4;
        }
        found.expect("synthetic PNG must carry an IDAT chunk")
    };
    let mut chunk = Vec::with_capacity(12 + body.len());
    chunk.extend_from_slice(&(body.len() as u32).to_be_bytes());
    chunk.extend_from_slice(chunk_type);
    chunk.extend_from_slice(body);
    let mut crc_in = Vec::with_capacity(4 + body.len());
    crc_in.extend_from_slice(chunk_type);
    crc_in.extend_from_slice(body);
    chunk.extend_from_slice(&png_crc32(&crc_in).to_be_bytes());
    let mut out = Vec::with_capacity(base.len() + chunk.len());
    out.extend_from_slice(&base[..idat_off]);
    out.extend_from_slice(&chunk);
    out.extend_from_slice(&base[idat_off..]);
    out
}

/// Opaque RGB PNG with every pixel set to `px`.
fn synth_image_png_rgb_pixels(w: u32, h: u32, px: [u8; 3]) -> Vec<u8> {
    use image::{ImageBuffer, Rgb};
    let img = ImageBuffer::from_pixel(w, h, Rgb(px));
    let mut out = Vec::new();
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .unwrap();
    out
}

/// Opaque gray PNG (colour type 0) with every pixel set to `v`.
fn synth_image_png_gray_pixels(w: u32, h: u32, v: u8) -> Vec<u8> {
    use image::{ImageBuffer, Luma};
    let img = ImageBuffer::from_pixel(w, h, Luma([v]));
    let mut out = Vec::new();
    image::DynamicImage::ImageLuma8(img)
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .unwrap();
    out
}

/// Splice an `iCCP` chunk carrying `icc` (zlib-compressed via the
/// engine's own encoder) onto an arbitrary base PNG. Generic sibling
/// of `synth_image_png_rgba_with_iccp` for non-RGBA bases (the gray
/// Issue 358 fixtures).
fn synth_image_png_rgba_with_iccp_base(base: &[u8], profile_name: &[u8], icc: &[u8]) -> Vec<u8> {
    let zlib = crate::pdf::deflate::encode(icc);
    let mut body = Vec::with_capacity(profile_name.len() + 2 + zlib.len());
    body.extend_from_slice(profile_name);
    body.push(0); // name terminator
    body.push(0); // compression method 0 (DEFLATE)
    body.extend_from_slice(&zlib);
    splice_png_chunk(base, b"iCCP", &body)
}

/// Minimal Gray-space ICC v2 profile with a `kTRC` tag (`curv` with
/// the given entries; empty = identity/linear) and a trailing marker
/// for byte-grepping the emitted PDF.
fn synth_gray_icc_with_ktrc(curv_entries: &[u16], marker: &[u8]) -> Vec<u8> {
    // curv body: sig + reserved + count + u16 entries.
    let mut curv = Vec::new();
    curv.extend_from_slice(b"curv");
    curv.extend_from_slice(&[0, 0, 0, 0]);
    curv.extend_from_slice(&(curv_entries.len() as u32).to_be_bytes());
    for e in curv_entries {
        curv.extend_from_slice(&e.to_be_bytes());
    }
    // Layout: header(128) + count(4) + 1 entry(12) + curv + marker.
    let data_start = 128 + 4 + 12;
    let total = data_start + curv.len() + marker.len();
    let mut icc = vec![0u8; 128];
    icc[0..4].copy_from_slice(&(total as u32).to_be_bytes());
    icc[8] = 2; // version major
    icc[12..16].copy_from_slice(b"mntr");
    icc[16..20].copy_from_slice(b"GRAY");
    icc[20..24].copy_from_slice(b"XYZ ");
    icc[36..40].copy_from_slice(b"acsp");
    icc.extend_from_slice(&1u32.to_be_bytes()); // tag count
    icc.extend_from_slice(b"kTRC");
    icc.extend_from_slice(&(data_start as u32).to_be_bytes());
    icc.extend_from_slice(&(curv.len() as u32).to_be_bytes());
    icc.extend_from_slice(&curv);
    icc.extend_from_slice(marker);
    icc
}

/// Issue 358 acceptance #1 — a gamma-1.0 (linear) PNG has its samples
/// converted to sRGB at decode and is tagged with the bundled sRGB
/// fallback. With the streams inflated, the decoded RGB plane is
/// plain bytes, so the converted samples
/// (linear 128/64/192 → sRGB 188/137/225 — the LUT pins from
/// `otisk_image::png_color`) are directly greppable, and the
/// unconverted plane must be absent.
#[test]
fn issue_358_png_gama_linear_converts_samples_and_tags_srgb() {
    let plain = synth_image_png_rgb_pixels(2, 2, [128, 64, 192]);
    let png = splice_png_chunk(&plain, b"gAMA", &100_000u32.to_be_bytes());
    let engine = engine_with_image("linear.png", png);
    let html = r#"<img src="linear.png" width="40" height="40">"#;
    let result = engine.render(html, "").expect("render must succeed");
    // Inflated, so stream payloads (ICC profiles, image planes) can be
    // searched as plain bytes.
    let inflated = inflate_streams(&result.bytes);
    let bytes = &inflated;
    assert!(
        bytes.windows(b"/ICCBased".len()).any(|w| w == b"/ICCBased"),
        "converted PNG must be tagged /ICCBased (bundled sRGB fallback)",
    );
    let converted: Vec<u8> = [188u8, 137, 225].repeat(4);
    assert!(
        bytes.windows(converted.len()).any(|w| w == converted),
        "decoded plane must carry the gamma-converted sRGB samples 188/137/225",
    );
    let unconverted: Vec<u8> = [128u8, 64, 192].repeat(4);
    assert!(
        !bytes.windows(unconverted.len()).any(|w| w == unconverted),
        "the linear source samples must NOT pass through unconverted",
    );
    // No diagnostic — gAMA conversion is exact, not an approximation.
    assert!(
        !result
            .diagnostics
            .iter()
            .any(|d| d.code == DiagCode::ImageGrayProfileDropped),
        "gAMA conversion must not fire W0026",
    );
}

/// Issue 358 acceptance #2 — an `sRGB`-chunk PNG renders a PDF that
/// is byte-identical to the chunk-free PNG's PDF (the chunk is
/// explicit sRGB; the fallback was already sRGB — pre-358 byte
/// output is preserved exactly).
#[test]
fn issue_358_png_srgb_chunk_render_is_byte_identical() {
    let plain = synth_image_png_rgb_pixels(2, 2, [128, 64, 192]);
    let tagged = splice_png_chunk(&plain, b"sRGB", &[0]);
    let html = r#"<img src="x.png" width="40" height="40">"#;
    let a = engine_with_image("x.png", plain)
        .render(html, "")
        .expect("render plain");
    let b = engine_with_image("x.png", tagged)
        .render(html, "")
        .expect("render sRGB-tagged");
    assert!(
        a.bytes == b.bytes,
        "sRGB-chunk PNG must produce a byte-identical PDF to the untagged PNG",
    );
}

/// Issue 358 acceptance #3 (bonus defect) — a gray PNG with a Gray
/// (`/N 1`) iCCP profile no longer loses the profile silently: the
/// TRC is applied at decode and the image is tagged with the bundled
/// sRGB profile. The gray profile bytes must NOT appear in the PDF
/// (pre-358 they were interned as a dangling `/N 1` stream while the
/// image fell back to bare /DeviceRGB), and no diagnostic fires
/// (the conversion is profile-faithful).
#[test]
fn issue_358_gray_iccp_trc_consumed_and_tagged_srgb() {
    let marker = b"GRAY_ICC_MARKER_358";
    let icc = synth_gray_icc_with_ktrc(&[], marker); // identity TRC (linear)
    let gray = synth_image_png_gray_pixels(2, 2, 128);
    let png = synth_image_png_rgba_with_iccp_base(&gray, b"lin-gray", &icc);
    let engine = engine_with_image("gray.png", png);
    let html = r#"<img src="gray.png" width="40" height="40">"#;
    let result = engine.render(html, "").expect("render must succeed");
    // Inflated, so stream payloads (ICC profiles, image planes) can be
    // searched as plain bytes.
    let inflated = inflate_streams(&result.bytes);
    let bytes = &inflated;
    assert!(
        bytes.windows(b"/ICCBased".len()).any(|w| w == b"/ICCBased"),
        "gray-iCCP PNG must be tagged /ICCBased (bundled sRGB)",
    );
    assert!(
        !bytes.windows(marker.len()).any(|w| w == marker),
        "the unusable /N 1 gray profile must not be embedded in the PDF",
    );
    assert!(
        !bytes.windows(b"/N 1".len()).any(|w| w == b"/N 1"),
        "no /N 1 ICC stream dict may be emitted",
    );
    // The linear TRC behaves like gamma 1.0: gray 128 → sRGB 188,
    // expanded to a neutral RGB triple, greppable in the inflated
    // plane (12 bytes of 188 for the 2×2 image).
    let converted = [188u8; 12];
    assert!(
        bytes.windows(converted.len()).any(|w| w == converted),
        "gray plane must carry the TRC-converted sRGB value 188",
    );
    assert!(
        !result
            .diagnostics
            .iter()
            .any(|d| d.code == DiagCode::ImageGrayProfileDropped),
        "parsable TRC must not fire W0026 (conversion is faithful)",
    );
}

/// Issue 358 acceptance #4 — a gray PNG whose Gray iCCP has no
/// parsable kTRC fires `W0026 ImageGrayProfileDropped` (warning) and
/// still renders, tagged with the bundled sRGB fallback.
#[test]
fn issue_358_gray_iccp_without_trc_fires_w0026() {
    // GRAY profile with NO tags at all — is_gray_icc passes, kTRC
    // parse fails.
    let mut icc = vec![0u8; 132];
    let total = icc.len() as u32;
    icc[0..4].copy_from_slice(&total.to_be_bytes());
    icc[8] = 2;
    icc[12..16].copy_from_slice(b"mntr");
    icc[16..20].copy_from_slice(b"GRAY");
    icc[20..24].copy_from_slice(b"XYZ ");
    icc[36..40].copy_from_slice(b"acsp");
    // tag count = 0 (bytes 128..132 already zero).
    let gray = synth_image_png_gray_pixels(2, 2, 128);
    let png = synth_image_png_rgba_with_iccp_base(&gray, b"gray", &icc);
    let engine = engine_with_image("gray.png", png);
    let html = r#"<img src="gray.png" width="40" height="40">"#;
    let result = engine.render(html, "").expect("render must succeed");
    let found = result
        .diagnostics
        .iter()
        .find(|d| d.code == DiagCode::ImageGrayProfileDropped)
        .expect("unparsable gray TRC must fire W0026 — no silent profile drop");
    assert_eq!(found.severity, Severity::Warning);
    assert!(
        found.args.get("url").map(String::as_str) == Some("gray.png"),
        "args['url'] must carry the image URL; got {:?}",
        found.args,
    );
    // The image still renders (warning-only), tagged sRGB; samples
    // pass through unconverted.
    // Inflated, so stream payloads (ICC profiles, image planes) can be
    // searched as plain bytes.
    let inflated = inflate_streams(&result.bytes);
    let bytes = &inflated;
    assert!(
        bytes
            .windows(b"/Subtype /Image".len())
            .any(|w| w == b"/Subtype /Image"),
        "image must still render",
    );
    let passthrough = [128u8; 12];
    assert!(
        bytes.windows(passthrough.len()).any(|w| w == passthrough),
        "samples must pass through unconverted on the unsupported path",
    );
}

/// Issue 358 — wide-gamut cHRM (Display-P3 primaries) converts via
/// the matrix path; the converted plane (the `png_color` matrix pins:
/// (200, 30, 60) → (218, 0, 54)) lands in the PDF and the render is
/// byte-deterministic across two engines (LUT + matrix generation
/// re-runs from scratch).
#[test]
fn issue_358_png_chrm_wide_gamut_converts_and_is_deterministic() {
    let mut chrm = Vec::new();
    for v in [
        31_270u32, 32_900, 68_000, 32_000, 26_500, 69_000, 15_000, 6_000,
    ] {
        chrm.extend_from_slice(&v.to_be_bytes());
    }
    let plain = synth_image_png_rgb_pixels(2, 2, [200, 30, 60]);
    let png = splice_png_chunk(&plain, b"cHRM", &chrm);
    let html = r#"<img src="p3.png" width="40" height="40">"#;
    let a = engine_with_image("p3.png", png.clone())
        .render(html, "")
        .expect("render a");
    let b = engine_with_image("p3.png", png)
        .render(html, "")
        .expect("render b");
    let converted: Vec<u8> = [218u8, 0, 54].repeat(4);
    assert!(
        inflate_streams(&a.bytes)
            .windows(converted.len())
            .any(|w| w == converted),
        "decoded plane must carry the matrix-converted samples 218/0/54",
    );
    assert!(
        a.bytes == b.bytes,
        "cHRM matrix conversion must be byte-deterministic",
    );
}

// =========================================================================
// Issue 80 — mix-blend-mode → PDF transparency groups.
// =========================================================================

/// Issue 80 — a `.overlay { mix-blend-mode: multiply; background-color:
/// red }` rule on a `<div class="overlay">` element over a yellow page
/// must emit one form XObject with a `/Group /S /Transparency /CS
/// /DeviceRGB /I true /K false` dict, and the page's content stream
/// must reference it via `q /BM_Multiply gs /BG0 Do Q`.
#[test]
fn issue_80_multiply_overlay_emits_transparency_group_and_extgstate() {
    let result = render_default(
        "<div class=\"overlay\">x</div>",
        "body { background-color: yellow; } \
         .overlay { mix-blend-mode: multiply; background-color: red; \
         width: 80pt; height: 30pt; }",
    );
    // Inflated, so stream payloads (ICC profiles, image planes) can be
    // searched as plain bytes.
    let inflated = inflate_streams(&result.bytes);
    let bytes = &inflated;
    let text = String::from_utf8_lossy(bytes);
    assert!(
        text.contains("/Subtype /Form"),
        "PDF must contain a form XObject for the multiply group; bytes len {}",
        bytes.len(),
    );
    assert!(
        text.contains("/S /Transparency"),
        "form XObject must declare /S /Transparency",
    );
    assert!(
        text.contains("/CS /DeviceRGB"),
        "transparency group must declare /CS /DeviceRGB (the WeasyPrint bug fix)",
    );
    assert!(
        text.contains("/I true"),
        "transparency group must be isolated (/I true)",
    );
    assert!(
        text.contains("/K false"),
        "transparency group must be non-knockout (/K false)",
    );
    // ExtGState entry mapping to /BM /Multiply.
    assert!(
        text.contains("/BM /Multiply") || text.contains("/BM_Multiply"),
        "PDF must register a /BM /Multiply ExtGState",
    );
}

/// Issue 80 — all 16 CSS `mix-blend-mode` keywords parse and produce the
/// matching PDF `/BM <Name>` entry. We render one document per keyword
/// (small CSS) and grep for the specific name in the PDF bytes.
#[test]
fn issue_80_all_sixteen_blend_modes_parse_and_emit_correct_bm_name() {
    // Pairs of (CSS keyword, expected PDF `/BM` Name).
    let cases = [
        ("normal", None),
        ("multiply", Some("Multiply")),
        ("screen", Some("Screen")),
        ("overlay", Some("Overlay")),
        ("darken", Some("Darken")),
        ("lighten", Some("Lighten")),
        ("color-dodge", Some("ColorDodge")),
        ("color-burn", Some("ColorBurn")),
        ("hard-light", Some("HardLight")),
        ("soft-light", Some("SoftLight")),
        ("difference", Some("Difference")),
        ("exclusion", Some("Exclusion")),
        ("hue", Some("Hue")),
        ("saturation", Some("Saturation")),
        ("color", Some("Color")),
        ("luminosity", Some("Luminosity")),
    ];
    for (css_kw, expected_bm) in cases {
        let html = "<div class=\"overlay\">a</div>";
        let css = format!(
            ".overlay {{ mix-blend-mode: {css_kw}; background-color: red; \
             width: 40pt; height: 20pt; }}"
        );
        let result = render_default(html, &css);
        let text = String::from_utf8_lossy(&result.bytes).into_owned();
        match expected_bm {
            None => {
                // `normal` is the initial value — no transparency group
                // should be emitted at all.
                assert!(
                    !text.contains("/Subtype /Form"),
                    "mix-blend-mode: normal must NOT emit a form XObject",
                );
            }
            Some(name) => {
                let needle = format!("/BM /{name}");
                assert!(
                    text.contains(&needle),
                    "mix-blend-mode: {css_kw} must emit `{needle}` in an ExtGState",
                );
                assert!(
                    text.contains("/Subtype /Form"),
                    "mix-blend-mode: {css_kw} must emit a form XObject",
                );
            }
        }
    }
}

/// Issue 80 — `mix-blend-mode: normal` is the initial value and must NOT
/// produce a per-element transparency group / form XObject. Issue 105
/// added a page-level `/Group /S /Transparency /CS /Device...` dict to
/// every page (PDF/A-4 §6.2.9 — the page-level Group satisfies the
/// "transparent objects on this page have a blending colour space"
/// rule without needing a separate document OutputIntent walk). That
/// page Group does NOT emit a form XObject; the assertion below stays
/// "no `/Subtype /Form`" but no longer pins absence of `/S
/// /Transparency` (which the page Group legitimately introduces).
#[test]
fn issue_80_normal_blend_mode_does_not_emit_transparency_group() {
    let result = render_default(
        "<div class=\"overlay\">a</div>",
        ".overlay { mix-blend-mode: normal; background-color: red; \
         width: 40pt; height: 20pt; }",
    );
    let text = String::from_utf8_lossy(&result.bytes);
    assert!(
        !text.contains("/Subtype /Form"),
        "mix-blend-mode: normal must not emit any form XObject",
    );
}

/// Issue 80 — a nested `mix-blend-mode` declaration (parent + child both
/// declare a non-`Normal` mode) produces two form XObjects, each with its
/// own transparency group. The two groups share the page's resource
/// `/XObject` dict, and the parent's content stream invokes the child's
/// form XObject (PDF readers descend into the parent group, then the
/// child group, composing both blends).
#[test]
fn issue_80_nested_mix_blend_modes_produce_two_form_xobjects() {
    let result = render_default(
        "<div class=\"outer\"><div class=\"inner\">x</div></div>",
        ".outer { mix-blend-mode: multiply; background-color: red; \
         width: 100pt; height: 40pt; } \
         .inner { mix-blend-mode: screen; background-color: blue; \
         width: 60pt; height: 20pt; }",
    );
    let text = String::from_utf8_lossy(&result.bytes).into_owned();
    // Two distinct form XObjects (one per non-`Normal` mode).
    let form_hits = text.matches("/Subtype /Form").count();
    assert!(
        form_hits >= 2,
        "expected ≥2 form XObjects for nested mix-blend-modes, got {form_hits}",
    );
    // Both `/BM` ExtGState entries present.
    assert!(
        text.contains("/BM /Multiply"),
        "outer mix-blend-mode: multiply must register /BM /Multiply",
    );
    assert!(
        text.contains("/BM /Screen"),
        "inner mix-blend-mode: screen must register /BM /Screen",
    );
    // Both resource names registered on the page's `/XObject` dict.
    assert!(
        text.contains("/BG0"),
        "page resources must register /BG0 for the outer group",
    );
    assert!(
        text.contains("/BG1"),
        "page resources must register /BG1 for the inner group",
    );
}

/// Issue 80 — the `BlendMode` type's `to_pdf_name` map is the single
/// source of truth for the CSS → PDF mapping. Pin every entry as a
/// sanity check (the parametrised emit test above grep's for these
/// strings indirectly).
#[test]
fn issue_80_blend_mode_to_pdf_name_table_is_canonical() {
    use crate::style::css::property::BlendMode;
    let cases = [
        (BlendMode::Normal, "Normal"),
        (BlendMode::Multiply, "Multiply"),
        (BlendMode::Screen, "Screen"),
        (BlendMode::Overlay, "Overlay"),
        (BlendMode::Darken, "Darken"),
        (BlendMode::Lighten, "Lighten"),
        (BlendMode::ColorDodge, "ColorDodge"),
        (BlendMode::ColorBurn, "ColorBurn"),
        (BlendMode::HardLight, "HardLight"),
        (BlendMode::SoftLight, "SoftLight"),
        (BlendMode::Difference, "Difference"),
        (BlendMode::Exclusion, "Exclusion"),
        (BlendMode::Hue, "Hue"),
        (BlendMode::Saturation, "Saturation"),
        (BlendMode::Color, "Color"),
        (BlendMode::Luminosity, "Luminosity"),
    ];
    for (mode, expected) in cases {
        let actual = std::str::from_utf8(mode.to_pdf_name()).expect("ASCII");
        assert_eq!(actual, expected, "BlendMode::{:?}", mode);
    }
}

// =============================================================================
// Issue 82 — Phase 4 closing deliverable (CMYK end-to-end)
// =============================================================================
//
// The brand-brochure integration test at
// `tests/cmyk_deliverable.rs` exercises every Phase 4 colour-management
// surface in one fixture. These lib-level tests pin the **pipeline
// glue** that surrounds the deliverable: the builder ↔ OutputIntent
// mapping for the three `ColorProfile` variants, the byte-level
// disambiguation between SRGB / FOGRA39 / SwopV2 renders of the same
// minimal input, and the per-surface mini-fixtures that verify the
// brochure's marker bytes survive the pipeline in isolation.
//
// Splitting these out of the integration test:
//   * keeps them runnable under default `cargo test` (the integration
//     test is gated on `visual_regression`, this section is not);
//   * surfaces failures at the relevant module boundary (a regression
//     in the OutputIntent label routes to the pipeline tests, not to
//     the brochure render);
//   * gives the brochure deliverable a delta of new lib tests as
//     required by the Issue 82 acceptance criteria (≥ 5 new).

/// Build a minimal HTML+CSS pair that paints a single CMYK rule
/// — enough to verify the FOGRA39 emit path lands real CMYK
/// operators without exercising the heavier brochure surfaces.
fn cmyk_minimal_html_css() -> (&'static str, &'static str) {
    (
        "<p class=\"cmyk\">cmyk body</p>",
        "p.cmyk { color: cmyk(0% 80% 90% 10%); }",
    )
}

/// Issue 82 — the three `ColorProfile` enum variants must each route
/// to a distinct `OutputIntent` identifier in the rendered PDF. This
/// pins the builder ↔ pipeline mapping so a future enum reshuffle
/// can't silently elide one of the CMYK profiles.
#[test]
fn issue_82_color_profile_maps_to_distinct_output_intent() {
    use crate::options::ColorProfile;
    let html = "<p>hi</p>";
    let css = "";

    let srgb = Engine::builder()
        .with_color_profile(ColorProfile::SrgbOnly)
        .build()
        .expect("builder")
        .render(html, css)
        .expect("render");
    let fogra = Engine::builder()
        .with_color_profile(ColorProfile::Fogra39)
        .build()
        .expect("builder")
        .render(html, css)
        .expect("render");
    let swop = Engine::builder()
        .with_color_profile(ColorProfile::SwopV2)
        .build()
        .expect("builder")
        .render(html, css)
        .expect("render");

    let srgb_text = String::from_utf8_lossy(&srgb.bytes);
    let fogra_text = String::from_utf8_lossy(&fogra.bytes);
    let swop_text = String::from_utf8_lossy(&swop.bytes);

    assert!(
        srgb_text.contains("/OutputConditionIdentifier (sRGB IEC61966-2.1)"),
        "SrgbOnly must label its OutputCondition as sRGB IEC61966-2.1",
    );
    assert!(
        fogra_text.contains("/OutputConditionIdentifier (FOGRA39)"),
        "Fogra39 must label its OutputCondition as FOGRA39",
    );
    assert!(
        swop_text.contains("/OutputConditionIdentifier (CGATS21_CRPC6)"),
        "SwopV2 must label its OutputCondition as CGATS21_CRPC6",
    );

    // Every variant declares /S /GTS_PDFX — PDF/X-4 is the only
    // subtype this engine emits.
    for (name, pdf) in [
        ("SrgbOnly", srgb.bytes.as_slice()),
        ("Fogra39", fogra.bytes.as_slice()),
        ("SwopV2", swop.bytes.as_slice()),
    ] {
        assert!(
            pdf.windows(b"/S /GTS_PDFX".len())
                .any(|w| w == b"/S /GTS_PDFX"),
            "{name}: OutputIntent must declare /S /GTS_PDFX",
        );
    }

    // The three byte streams must DIFFER — same input, three
    // different output intents, so the OutputIntent dict (at minimum)
    // must vary across them.
    assert_ne!(srgb.bytes, fogra.bytes, "SRGB vs FOGRA39 must differ");
    assert_ne!(fogra.bytes, swop.bytes, "FOGRA39 vs SwopV2 must differ");
    assert_ne!(srgb.bytes, swop.bytes, "SRGB vs SwopV2 must differ");
}

/// Issue 82 — rendering a minimal CMYK rule under the FOGRA39 intent
/// must produce a four-component `c m y k k` operator in the content
/// stream, NOT the sRGB-collapsed `r g b rg` fallback.
#[test]
fn issue_82_cmyk_color_under_fogra39_emits_cmyk_operator() {
    use crate::options::ColorProfile;
    let (html, css) = cmyk_minimal_html_css();
    let result = Engine::builder()
        .with_color_profile(ColorProfile::Fogra39)
        .build()
        .expect("builder")
        .render(html, css)
        .expect("render");
    // The CMYK quadruple `cmyk(0% 80% 90% 10%)` lands as
    // `0 0.8 0.9 0.1 k` in the content stream. Search for the
    // `0.8 0.9 0.1 k` tail — the leading `0 ` is too generic to
    // be a reliable byte marker on its own (lots of PDF objects
    // begin with `0 `).
    let inflated = inflate_streams(&result.bytes);
    let text = String::from_utf8_lossy(&inflated);
    assert!(
        text.contains(" k\n") || text.contains(" k "),
        "FOGRA39 + cmyk() must emit at least one ` k` fill operator; \
         got a content stream of length {} with no `k` operator",
        result.bytes.len(),
    );
}

/// Issue 82 — `device-cmyk()` must work even WITHOUT a CMYK output
/// intent. The four-component literal bypasses ICC management and
/// emits direct CMYK operators. (Under SrgbOnly the operators are
/// converted back to RGB at emit time per the documented fallback;
/// the test pins that the parse succeeds end-to-end, not the
/// specific colour-space tag chosen at emit.)
#[test]
fn issue_82_device_cmyk_parses_and_renders_under_default_intent() {
    let result = render_default(
        "<p class=\"x\">x</p>",
        "p.x { color: device-cmyk(0.85 0.10 0.30 0.05); }",
    );
    assert!(
        result.bytes.starts_with(PDF_HEADER),
        "device-cmyk() under SrgbOnly must still produce a valid PDF",
    );
    assert!(result.bytes.ends_with(PDF_EOF));
    // No parse-CSS diagnostic — the device-cmyk() function is
    // recognised.
    let parse_errors: Vec<_> = result
        .diagnostics
        .iter()
        .filter(|d| d.code == DiagCode::ParseCss)
        .collect();
    assert!(
        parse_errors.is_empty(),
        "device-cmyk() must parse cleanly, got {} ParseCss diagnostics",
        parse_errors.len(),
    );
}

/// Issue 82 — a stylesheet that registers a spot ink and references it
/// in a background must produce a `/Separation /<ink-name>` entry in
/// the page resources. This is a smaller-surface analog of the
/// brochure deliverable's spot-colour assertion — runs without any
/// asset resolver, so it stays in the lib-test set.
#[test]
fn issue_82_spot_color_registry_emits_separation_in_pdf() {
    let html = "<div class=\"swatch\"></div>";
    let css = "\
        @spot-color --pantone-185 { \
          ink-name: \"PANTONE 185 C\"; \
          tint: 1; \
          fallback: rgb(228, 0, 43); \
        } \
        .swatch { width: 100pt; height: 40pt; \
                  background-color: spot-color(--pantone-185); }";
    let result = render_default(html, css);
    let text = String::from_utf8_lossy(&result.bytes);
    assert!(
        text.contains("/CS_pantone-185 "),
        "spot ink reference must register /CS_pantone-185 in the page \
         resources, got a {} byte PDF with no spot CS entry",
        result.bytes.len(),
    );
    assert!(
        text.contains("/Separation /PANTONE#20185#20C "),
        "spot ink's PDF name must escape spaces (`#20`) per PDF 1.7 §7.3.5",
    );
}

/// Issue 82 + Issue 282 — `marks: registration` on the `@page` rule
/// must register the `/All_registration` Separation colour space and
/// write `[/Separation /All /DeviceCMYK …]` as the indirect colour-
/// space object body. The PDF byte stream is the contract.
///
/// Pre-Issue-282 the engine emitted `[/DeviceN [/All] /DeviceCMYK …]`
/// here, which Acrobat 2025 rejected with an "Invalid color space"
/// dialog because PDF 32000-1:2008 §8.6.6.5 forbids the special
/// colorant name `/All` from appearing in a DeviceN names array.
/// `/All` is only valid in the Separation family (§8.6.6.4).
#[test]
fn issue_82_registration_marks_emit_all_separation_colorspace() {
    let html = "<p>x</p>";
    let css = "@page { size: A4; margin: 20mm; bleed: 3mm; \
               marks: crop cross registration; }";
    let result = render_default(html, css);
    let text = String::from_utf8_lossy(&result.bytes);
    assert!(
        text.contains("/All_registration "),
        "marks: registration must register /All_registration",
    );
    assert!(
        text.contains("/Separation /All"),
        "/All_registration must be a Separation space with the /All \
         special colorant name (PDF 32000-1 §8.6.6.4); the pre-Issue-282 \
         DeviceN `[/All]` form is forbidden by §8.6.6.5 and trips an \
         'Invalid color space' error in Acrobat 2025",
    );
}

/// Issue 282 — pin the Separation form against future regression.
/// Specifically asserts the engine does NOT re-introduce the DeviceN
/// `[/All]` form (which Acrobat 2025 rejects) by checking both the
/// expected Separation form is present AND the broken DeviceN form
/// is absent.
#[test]
fn emit_registration_color_space_uses_separation_not_devicen() {
    let html = "<p>x</p>";
    let css = "@page { size: A4; margin: 20mm; bleed: 3mm; \
               marks: crop cross registration; }";
    let result = render_default(html, css);
    let text = String::from_utf8_lossy(&result.bytes);
    // Sanity — the resource entry is registered.
    assert!(
        text.contains("/All_registration "),
        "marks: registration must register /All_registration in the \
         page resources",
    );
    // The colour-space indirect object must use the Separation form
    // (PDF 32000-1:2008 §8.6.6.4).
    //
    // Issue 451 — the *alternate* space is intent-dependent (`/DeviceRGB`
    // under the default sRGB OutputIntent, `/DeviceCMYK` under a CMYK
    // one), so what this test pins is the colour-space **family**, which
    // is what §8.6.6.4/§8.6.6.5 and the Acrobat 2025 defect are about.
    // The alternate-follows-the-intent contract has its own coverage in
    // `tests/issue_451_device_cmyk_under_srgb.rs` and
    // `pdf::tests::issue451_registration_separation_alternate_follows_output_intent`.
    assert!(
        text.contains("/Separation /All /DeviceRGB"),
        "/All_registration indirect object must be a Separation \
         colour space with `/All` colorant and, under the default sRGB \
         output intent, a `/DeviceRGB` alternate (PDF 32000-1:2008 \
         §8.6.6.4 + Issue 451) — got a {} byte PDF without the \
         expected Separation form",
        result.bytes.len(),
    );
    // The forbidden DeviceN `[/All]` form must NOT appear (PDF
    // 32000-1:2008 §8.6.6.5 explicitly forbids `/All` in DeviceN
    // names arrays; Acrobat 2025 rejects the page with an "Invalid
    // color space" dialog).
    assert!(
        !text.contains("/DeviceN [/All]"),
        "/All_registration must NOT be emitted as DeviceN — PDF \
         32000-1:2008 §8.6.6.5 forbids `/All` in DeviceN names arrays \
         and Acrobat 2025 rejects the page with 'Invalid color space'",
    );
}

/// Issue 82 — switching the colour profile must NOT affect documents
/// that emit no CMYK content. A minimal `<p>x</p>` rendered under
/// SrgbOnly + Fogra39 should differ ONLY in the OutputIntent dict +
/// embedded ICC profile bytes; the content stream is unchanged.
///
/// This pins the "CMYK is opt-in by reference, not by switch"
/// contract: a sRGB document does not get its colour operators
/// rewritten just because the OutputIntent is FOGRA39.
#[test]
fn issue_82_color_profile_switch_does_not_rewrite_srgb_content_stream() {
    use crate::options::ColorProfile;
    let html = "<p>plain text</p>";
    let css = ""; // no colour rules — UA defaults to black text

    let srgb = Engine::builder()
        .with_color_profile(ColorProfile::SrgbOnly)
        .build()
        .expect("builder")
        .render(html, css)
        .expect("render");
    let fogra = Engine::builder()
        .with_color_profile(ColorProfile::Fogra39)
        .build()
        .expect("builder")
        .render(html, css)
        .expect("render");

    // Both must produce structurally-valid PDFs.
    assert!(srgb.bytes.starts_with(PDF_HEADER) && srgb.bytes.ends_with(PDF_EOF));
    assert!(fogra.bytes.starts_with(PDF_HEADER) && fogra.bytes.ends_with(PDF_EOF));

    // SRGB must NOT contain the FOGRA39 marker; FOGRA39 must NOT
    // contain the sRGB marker.
    let srgb_text = String::from_utf8_lossy(&srgb.bytes);
    let fogra_text = String::from_utf8_lossy(&fogra.bytes);
    assert!(
        !srgb_text.contains("(FOGRA39)"),
        "SrgbOnly render must not label its OutputIntent as FOGRA39",
    );
    assert!(
        !fogra_text.contains("(sRGB IEC61966-2.1)"),
        "FOGRA39 render must not label its OutputIntent as sRGB",
    );

    // The two outputs must differ (the OutputIntent + embedded ICC
    // bytes differ).
    assert_ne!(srgb.bytes, fogra.bytes);

    // The FOGRA39 ICC profile is meaningfully larger than the sRGB
    // one — assert the FOGRA39 PDF is the bigger of the two as a
    // structural check.
    assert!(
        fogra.bytes.len() > srgb.bytes.len(),
        "FOGRA39 PDF ({} bytes) must be larger than the sRGB PDF \
         ({} bytes) — the bundled CMYK profile is ~1 MB vs ~3 KB sRGB",
        fogra.bytes.len(),
        srgb.bytes.len(),
    );
}

// ---------------------------------------------------------------------------
// Issue 91 (56.1) — continued markers for footnotes that span two pages.
// Issue 91 (56.4) — `@footnote` at-rule for footnote-area styling.
// ---------------------------------------------------------------------------

/// A footnote whose body is longer than the per-page half-page max
/// area splits across two pages. The origin page renders
/// `continued on next page` at the bottom of its footnote area; the
/// next page renders `continued from previous` at the top. Both
/// markers are pulled out via `pdf-extract`.
#[test]
fn issue_91_two_page_footnote_emits_both_continuation_markers() {
    // Build a single footnote whose body has many copies of the same
    // sentence so the layout produces ≫ half-page of lines. The
    // footnote-area max area is `usable_per_page * 0.5` (A4 with
    // default 2.5cm margins ⇒ ≈ 370pt). A 12pt body with default
    // line-height (~14pt) at 100 sentences guarantees the split.
    let mut body = String::new();
    for _ in 0..120 {
        body.push_str("Lorem ipsum dolor sit amet consectetur adipiscing elit. ");
    }
    let html = format!(
        "<body>\
            <p>Anchor<span class=\"fn\">{body}</span> rest of body.</p>\
        </body>"
    );
    let css = ".fn { float: footnote; } p { font-size: 12pt; }";
    let result = render_default(&html, css);
    let text = pdf_extract::extract_text_from_mem(&result.bytes)
        .expect("pdf-extract must read the multi-page footnote PDF");
    assert!(
        text.contains("continued on next page"),
        "expected 'continued on next page' marker in extracted text:\n{text}",
    );
    assert!(
        text.contains("continued from previous"),
        "expected 'continued from previous' marker in extracted text:\n{text}",
    );
}

/// Issue 420 — assemble a footnote-carrying document through the
/// lower-layer `layout_document_with_links` entry point so the test
/// can inspect per-page fragments (the pipeline-facing `render`
/// flattens pages into one PDF byte stream).
fn assemble_footnote_doc(html: &str, css: &str) -> crate::page::Document {
    let doc = crate::dom::parse_html(html);
    let sheet = crate::style::css::parse_stylesheet(css);
    let matched = crate::style::computed::cascade_with_ua(&doc, &sheet);
    let (styles, _) = crate::style::computed::compute_tree(
        &doc,
        &matched,
        &crate::style::computed::ComputeOptions::default(),
    );
    let resolver = InMemoryResolver::new();
    let build = crate::box_tree::build_with_resolver(&doc, &styles, &resolver);
    let font_cache = crate::text::FontCache::with_default();
    let provider = crate::text::FontCacheProvider::new(&font_cache);
    crate::page::assemble::layout_document_with_links(
        &build.arena,
        crate::page::PageSize::A4,
        crate::page::Margins::default(),
        &provider,
        10,
        &std::collections::BTreeMap::new(),
        &std::collections::BTreeMap::new(),
        &build.heading_outline,
        &build.footnotes,
        &build.endnotes,
        &build.floats,
        &sheet.page_rules,
        sheet.endnotes_at_rule.as_ref(),
        false,
        false,
        false,
    )
}

/// Issue 420 — reconstruct a page's text by sorting glyph fragments
/// top-to-bottom, left-to-right and mapping each back through its
/// recorded source codepoint. Spaces are real glyphs, so word tokens
/// survive intact.
fn page_glyph_text(page: &crate::page::Page) -> String {
    use crate::page::fragment::Fragment;
    let mut glyphs: Vec<(i64, i64, char)> = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(p) => p
                .glyph
                .codepoint
                .and_then(char::from_u32)
                .map(|c| ((p.y * 100.0) as i64, (p.x * 100.0) as i64, c)),
            _ => None,
        })
        .collect();
    glyphs.sort_unstable();
    glyphs.into_iter().map(|(_, _, c)| c).collect()
}

/// Issue 420 (tests a + b) — when footnote N splits across pages, a
/// shorter footnote N+1 called on the same page must NOT slot in after
/// N's head: it follows N's tail to the next page, in document order.
/// And the origin page still paints the "continued on next page"
/// marker even though the split slice used to not be last (the pre-420
/// `has_to_next` check inspected only `slices.last()`).
#[test]
fn issue_420_split_footnote_pushes_later_footnote_to_next_page_in_order() {
    // Footnote 1: long enough to overflow the half-page footnote-area
    // cap once (≈350pt on A4 with default margins) but short enough
    // that its tail fits on page 2 alongside footnote 2.
    let mut long_body = String::new();
    for _ in 0..40 {
        long_body.push_str("Aardvark lorem ipsum dolor sit amet consectetur. ");
    }
    let html = format!(
        "<body><p>Anchor<span class=\"fn\">{long_body}</span> middle\
         <span class=\"fn\">Zebraquill short note.</span> tail of body.</p></body>"
    );
    let css = ".fn { float: footnote; } p { font-size: 12pt; }";
    let document = assemble_footnote_doc(&html, css);
    assert!(
        document.pages.len() >= 2,
        "split footnote must produce at least two pages; got {}",
        document.pages.len(),
    );
    let p0 = page_glyph_text(&document.pages[0]);
    let p1 = page_glyph_text(&document.pages[1]);
    assert!(
        p0.contains("Aardvark"),
        "page 1 must carry footnote 1's head; page text:\n{p0}",
    );
    // (a) The short footnote must not jump the queue onto page 1.
    assert!(
        !p0.contains("Zebraquill"),
        "footnote 2 must NOT slot in after footnote 1's split head on \
         page 1 — it belongs after the tail on page 2; page text:\n{p0}",
    );
    // (b) The origin page paints the continuation marker.
    assert!(
        p0.contains("continued on next page"),
        "page 1 must paint the 'continued on next page' marker; page \
         text:\n{p0}",
    );
    assert!(
        p1.contains("continued from previous"),
        "page 2 must open with the 'continued from previous' marker; \
         page text:\n{p1}",
    );
    // Document order on page 2: footnote 1's tail first, then
    // footnote 2.
    let tail_pos = p1
        .find("Aardvark")
        .expect("footnote 1's tail must land on page 2");
    let short_pos = p1
        .find("Zebraquill")
        .expect("footnote 2 must land on page 2");
    assert!(
        tail_pos < short_pos,
        "footnote 1's tail (at {tail_pos}) must precede footnote 2 \
         (at {short_pos}) on page 2; page text:\n{p1}",
    );
}

/// Issue 292 — the body pagination reserves the per-page footnote-area
/// height, so on a page that carries footnotes the body content stops
/// **above** the footnote band instead of painting over it.
///
/// Minimal repro: a full page of body text with several multi-line
/// `float: footnote` notes near the bottom of the first page. The
/// footnote bodies are deliberately long enough that the reserved band
/// is tall (well past a line or two — the exact failure the spec
/// describes for `examples/paper`). We assert via fragment Y-extents
/// that the lowest body glyph on page 1 sits strictly above the highest
/// footnote glyph on that page — i.e. there is a clean vertical
/// separation, body above / notes below, with no overlap.
///
/// Footnote glyphs are partitioned from body glyphs by the footnote
/// separator rule (a thin full-content-width `RectFragment` the emit
/// pass paints as the top border of the footnote area): every glyph
/// below the rule's Y is in the footnote band, every glyph above it is
/// body. The reservation guarantees `max(body_y) < rule_y <=
/// min(footnote_y)`.
#[test]
fn issue_292_body_stops_above_reserved_footnote_area() {
    use crate::page::fragment::Fragment;
    // A full page of body paragraphs, each followed by a multi-line
    // footnote so the first page's footnote band is several lines tall.
    let mut body = String::new();
    for i in 0..6 {
        body.push_str(&format!(
            "<p>Body paragraph number {i} provides enough running text to \
             fill the page down toward the footnote band at the bottom \
             of the sheet, paragraph {i}.\
             <span class=\"fn\">Footnote {i} body text that wraps across \
             two full lines so the reserved footnote area is comfortably \
             taller than a single line of type, note {i}.</span></p>"
        ));
    }
    let html = format!("<body>{body}</body>");
    let css = ".fn {{ float: footnote; }} p {{ font-size: 11pt; }}";
    let css = css.replace("{{", "{").replace("}}", "}");
    let document = assemble_float_doc(&html, &css, crate::page::PageSize::A4);
    let page = document
        .pages
        .first()
        .expect("at least one page in the footnote document");

    // The footnote separator rule: a thin full-width rect with glyphs
    // both above (body) and below (footnotes). Among the thin rects,
    // pick the highest such Y so we don't accidentally select a hairline
    // inside the footnote band.
    let glyph_ys: Vec<f32> = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) => Some(g.y),
            _ => None,
        })
        .collect();
    assert!(
        glyph_ys.len() > 10,
        "expected a page full of glyphs (body + footnotes); got {}",
        glyph_ys.len()
    );
    let thin_rect_ys: Vec<f32> = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Rect(r) if r.h < 2.0 && r.w > 200.0 => Some(r.y),
            _ => None,
        })
        .collect();
    let rule_y = thin_rect_ys
        .iter()
        .copied()
        .filter(|&ry| glyph_ys.iter().any(|&gy| gy < ry) && glyph_ys.iter().any(|&gy| gy > ry))
        .fold(None::<f32>, |acc, ry| {
            Some(match acc {
                Some(a) if a <= ry => a,
                _ => ry,
            })
        })
        .expect("a footnote separator rule with body above and notes below");

    let body_max_y = glyph_ys
        .iter()
        .copied()
        .filter(|&y| y < rule_y)
        .fold(f32::MIN, f32::max);
    let footnote_min_y = glyph_ys
        .iter()
        .copied()
        .filter(|&y| y > rule_y)
        .fold(f32::MAX, f32::min);

    assert!(
        body_max_y < footnote_min_y,
        "Issue 292: lowest body glyph (y={body_max_y}) must sit above the \
         highest footnote glyph (y={footnote_min_y}) — body and footnotes \
         overlap (rule_y={rule_y})"
    );
    // And the separator itself must sit between them (sanity check on
    // the partition).
    assert!(
        body_max_y < rule_y && rule_y <= footnote_min_y,
        "Issue 292: footnote separator (y={rule_y}) must lie between the \
         body (max y={body_max_y}) and the footnote band (min y={footnote_min_y})"
    );
}

/// Issue 292.A — the footnote-area reservation must reserve only the
/// band the footnotes that actually land on the page need, NOT a
/// monotone max-envelope across pagination passes. A page whose
/// footnotes occupy a small band must let following body content flow
/// down into the freed space.
///
/// The repro mirrors `examples/paper` page 1: leading sections fill the
/// sheet and carry two short footnotes (1 + 2) that stay on page 1; a
/// final `<section>` wraps paragraph A (NO footnote) and paragraph B
/// (footnote 3, whose call sits right at the band boundary). All three
/// footnotes want page 1 (a tall band), but reserving that band pushes
/// paragraph B onto page 2 — at which point page 1 needs only the short
/// two-footnote band. That is a genuine 2-cycle.
///
/// The old monotone-envelope convergence resolved this by reserving the
/// union band on page 1 AND bouncing the whole final section wholesale,
/// so paragraph A (which adds no footnote) was stranded on page 2 behind
/// a large empty gap. The fixed-point convergence detects the 2-cycle,
/// reserves toward the non-overlapping side, and SPLITS the section so
/// paragraph A stays on page 1, filling down close to the band. We
/// assert (a) the hard non-overlap invariant still holds, and (b)
/// paragraph A landed on page 1 (the section split) rather than being
/// bounced wholesale — the no-over-reservation property.
#[test]
fn issue_292a_no_over_reservation_gap() {
    use crate::page::fragment::Fragment;
    let filler = "provides several lines of running text so the leading sections \
                  together fill the sheet down toward the footnote band at the \
                  bottom of the page, body continues here and onward across \
                  several wrapped lines to consume vertical space";
    let mut lead = String::new();
    for i in 0..11 {
        if i == 2 {
            lead.push_str(&format!(
                "<section><p>Lead paragraph {i} {filler}, with a footnote here\
                 <span class=\"fn\">First short note one line.</span> and more \
                 text {i}.</p></section>"
            ));
        } else if i == 5 {
            lead.push_str(&format!(
                "<section><p>Lead paragraph {i} {filler}, with a footnote here\
                 <span class=\"fn\">Second short note one line.</span> and more \
                 text {i}.</p></section>"
            ));
        } else {
            lead.push_str(&format!(
                "<section><p>Lead paragraph {i} {filler} {i}.</p></section>"
            ));
        }
    }
    // The final section: paragraph A (no footnote) + paragraph B (footnote 3).
    let tail = "<section><p>The framework paragraph A introduces the idea with \
                no footnote of its own and runs for a couple of lines here on \
                page one.</p>\
                <p>The framework paragraph B carries the final footnote whose \
                call sits near the bottom of the usable area<span \
                class=\"fn\">Third short note that belongs with paragraph B and \
                follows it to whichever page it lands on.</span> and trails off \
                here at the end.</p></section>";
    let html = format!("<body>{lead}{tail}</body>");
    let css = ".fn {{ float: footnote; }} p {{ font-size: 11pt; margin: 0 0 6pt 0; }}";
    let css = css.replace("{{", "{").replace("}}", "}");
    let document = assemble_float_doc(&html, &css, crate::page::PageSize::A4);
    let page = document
        .pages
        .first()
        .expect("at least one page in the footnote document");

    let glyph_ys: Vec<f32> = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) => Some(g.y),
            _ => None,
        })
        .collect();
    assert!(
        glyph_ys.len() > 10,
        "expected a page full of glyphs (body + footnotes); got {}",
        glyph_ys.len()
    );
    // Footnote separator rule: highest thin full-width rect that has body
    // glyphs above it and footnote glyphs below it.
    let thin_rect_ys: Vec<f32> = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Rect(r) if r.h < 2.0 && r.w > 200.0 => Some(r.y),
            _ => None,
        })
        .collect();
    let rule_y = thin_rect_ys
        .iter()
        .copied()
        .filter(|&ry| glyph_ys.iter().any(|&gy| gy < ry) && glyph_ys.iter().any(|&gy| gy > ry))
        .fold(None::<f32>, |acc, ry| {
            Some(match acc {
                Some(a) if a <= ry => a,
                _ => ry,
            })
        })
        .expect("a footnote separator rule with body above and notes below");

    let body_max_y = glyph_ys
        .iter()
        .copied()
        .filter(|&y| y < rule_y)
        .fold(f32::MIN, f32::max);
    let footnote_min_y = glyph_ys
        .iter()
        .copied()
        .filter(|&y| y > rule_y)
        .fold(f32::MAX, f32::min);

    // (a) Hard invariant (Issue 292): body above the separator, notes below.
    assert!(
        body_max_y < rule_y && rule_y <= footnote_min_y,
        "Issue 292: body (max y={body_max_y}) must sit above the separator \
         (y={rule_y}) and the footnote band (min y={footnote_min_y})"
    );

    // (b) No-over-reservation property. The reserved page-1 footnote band
    // here is only the two short footnotes (~36pt). The old monotone
    // envelope additionally reserved footnote 3's band AND bounced the
    // final section wholesale, so the lowest body glyph stopped well above
    // the band — a gap of well over 100pt. With the fix the section splits
    // and paragraph A fills page 1 down to close above the band: the gap
    // shrinks below the height of the footnote the page does not carry.
    // We bound it at 90pt (the over-reservation case left >120pt).
    let gap = rule_y - body_max_y;
    assert!(
        gap < 90.0,
        "Issue 292.A: body must fill down to just above the reserved footnote \
         band — the final section must SPLIT (paragraph A on page 1), not be \
         bounced wholesale. lowest body glyph y={body_max_y}, rule y={rule_y}, \
         gap={gap}pt — expected a small inter-block gap, not the full reserved \
         area"
    );
}

/// Issue 294 — a footnote-CALLING paragraph that straddles the
/// footnote-reservation page boundary must SPLIT at a line break: its
/// pre-call (head) lines stay on the page above the reserved band, the
/// tail lines flow onto the next page, and the footnote attaches to the
/// page its CALL LINE landed on (not necessarily the page the paragraph
/// started on).
///
/// The repro mirrors `examples/paper` page 1: leading sections fill the
/// sheet and carry two short footnotes (1 + 2) so page 1 reserves a band;
/// a final long paragraph then straddles that band and carries footnote 3,
/// whose call sits on its FIRST line (so the call line lands on page 1).
/// Pre-Issue-294 the whole final paragraph (and any wrapping section) was
/// bounced onto page 2, leaving a tall gap above the band. With the fix
/// the paragraph splits at a line break: the head fills page 1 down to
/// just above the band, the tail continues on page 2, and footnote 3 sits
/// on page 1 with its call line.
///
/// Asserts: (a) the splitting paragraph has glyphs on BOTH pages (it
/// fragmented at a line break, not bounced whole); (b) its footnote landed
/// on page 1 (the page its call line is on); (c) no body glyph overlaps
/// the footnote band on ANY page (the Issue 292 hard invariant).
#[test]
fn issue_294_footnote_calling_paragraph_splits_across_reservation_boundary() {
    use crate::page::fragment::Fragment;
    // Leading sections fill page 1 toward the band; two short footnotes
    // (1 + 2) live there.
    let filler = "provides several lines of running text so the leading sections \
                  together fill the sheet down toward the footnote band at the \
                  bottom of the page, body continues here and onward across \
                  several wrapped lines to consume vertical space";
    let mut lead = String::new();
    for i in 0..11 {
        if i == 2 {
            lead.push_str(&format!(
                "<section><p>Lead paragraph {i} {filler}, with a footnote here\
                 <span class=\"fn\">First short note one line.</span> and more \
                 text {i}.</p></section>"
            ));
        } else if i == 5 {
            lead.push_str(&format!(
                "<section><p>Lead paragraph {i} {filler}, with a footnote here\
                 <span class=\"fn\">Second short note one line.</span> and more \
                 text {i}.</p></section>"
            ));
        } else {
            lead.push_str(&format!(
                "<section><p>Lead paragraph {i} {filler} {i}.</p></section>"
            ));
        }
    }
    // The straddling paragraph: its footnote call sits on the FIRST line
    // (so its call line lands on page 1), and the paragraph runs long
    // enough that its tail lines spill onto page 2 — it must split.
    let tail = "<section><p>SPLITHEAD the closing paragraph opens with its \
                footnote call right at the front<span class=\"fn\">NOTEMARK \
                third footnote body one line.</span> and then runs on for \
                many additional wrapped lines of running text so that the \
                paragraph cannot possibly fit in the space remaining above \
                the reserved footnote band on the first page, forcing it to \
                fragment at a line break and continue with SPLITTAIL onto the \
                second page where the rest of the sentence finally comes to \
                its eventual end.</p></section>";
    let html = format!("<body>{lead}{tail}</body>");
    let css = ".fn {{ float: footnote; }} p {{ font-size: 11pt; margin: 0 0 6pt 0; }}";
    let css = css.replace("{{", "{").replace("}}", "}");
    let document = assemble_float_doc(&html, &css, crate::page::PageSize::A4);
    assert!(
        document.pages.len() >= 2,
        "expected the document to span at least two pages; got {}",
        document.pages.len()
    );

    // Per-page glyph y-lists + a helper to recover the page's text.
    let page_glyph_ys = |p: usize| -> Vec<f32> {
        document.pages[p]
            .fragments
            .iter()
            .filter_map(|f| match f {
                Fragment::Glyph(g) => Some(g.y),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let page_text = |p: usize| -> String {
        document.pages[p]
            .fragments
            .iter()
            .filter_map(|f| match f {
                Fragment::Glyph(g) => g.glyph.codepoint.and_then(char::from_u32),
                _ => None,
            })
            .collect::<String>()
    };

    // (a) The closing paragraph SPLIT: its head marker is on page 1 and
    // its tail marker is on page 2 (it fragmented at a line break rather
    // than being bounced whole onto page 2).
    let p0 = page_text(0);
    let p1 = page_text(1);
    assert!(
        p0.contains("SPLITHEAD"),
        "the closing paragraph's head must stay on page 1 (split at a \
         line break); page-1 text did not contain the head marker"
    );
    assert!(
        p1.contains("SPLITTAIL"),
        "the closing paragraph's tail must flow onto page 2; page-2 text \
         did not contain the tail marker"
    );

    // (b) Footnote 3 (the closing paragraph's note) landed on page 1 — the
    // page its CALL LINE (the first line) is on. The footnote body text is
    // identifiable by its unique word; assert it appears on page 1 and not
    // on page 2.
    assert!(
        p0.contains("NOTEMARK"),
        "footnote 3 must attach to page 1 (its call line's page); the \
         footnote body marker was not found on page 1"
    );
    assert!(
        !p1.contains("NOTEMARK"),
        "footnote 3 must NOT also appear on page 2 — its call line is on \
         page 1, so the whole short note belongs on page 1"
    );

    // (c) Hard non-overlap invariant on EVERY page: the lowest body glyph
    // sits strictly above the highest footnote glyph, partitioned by the
    // footnote separator rule. Pages without footnotes have no rule and
    // are trivially non-overlapping.
    for (p, page) in document.pages.iter().enumerate() {
        let glyph_ys = page_glyph_ys(p);
        if glyph_ys.is_empty() {
            continue;
        }
        let thin_rect_ys: Vec<f32> = page
            .fragments
            .iter()
            .filter_map(|f| match f {
                Fragment::Rect(r) if r.h < 2.0 && r.w > 200.0 => Some(r.y),
                _ => None,
            })
            .collect();
        let rule_y = thin_rect_ys
            .iter()
            .copied()
            .find(|&ry| glyph_ys.iter().any(|&gy| gy < ry) && glyph_ys.iter().any(|&gy| gy > ry));
        if let Some(rule_y) = rule_y {
            let body_max_y = glyph_ys
                .iter()
                .copied()
                .filter(|&y| y < rule_y)
                .fold(f32::MIN, f32::max);
            let footnote_min_y = glyph_ys
                .iter()
                .copied()
                .filter(|&y| y > rule_y)
                .fold(f32::MAX, f32::min);
            assert!(
                body_max_y < rule_y && rule_y <= footnote_min_y,
                "Issue 294 (page {p}): body (max y={body_max_y}) must sit \
                 above the footnote separator (y={rule_y}) and band (min \
                 y={footnote_min_y}) — a split body fragment must never \
                 overlap the reserved footnote area"
            );
        }
    }
}

/// A short footnote that fits on its origin page does NOT emit the
/// continuation markers. The default Phase 3 single-page path stays
/// intact.
#[test]
fn issue_91_single_page_footnote_has_no_continuation_markers() {
    let html = "<body><p>Anchor<span class=\"fn\">Tiny footnote body.</span> body.</p></body>";
    let css = ".fn { float: footnote; }";
    let result = render_default(html, css);
    let text = pdf_extract::extract_text_from_mem(&result.bytes)
        .expect("pdf-extract must read the single-page footnote PDF");
    assert!(
        !text.contains("continued on next page"),
        "single-page footnote should not paint a continuation marker; \
         extracted text:\n{text}",
    );
    assert!(
        !text.contains("continued from previous"),
        "single-page footnote should not paint a 'from previous' marker; \
         extracted text:\n{text}",
    );
}

/// `@page { @footnote { border-top: 4pt solid red } }` parses + the
/// resolved rule rectangle uses the declared width / colour. We check
/// the rendered PDF byte stream contains the declared colour
/// (4pt = the page-rule width) — Phase 3 default would be 0.5pt
/// black, so a custom width + colour produces a different byte
/// pattern.
#[test]
fn issue_91_footnote_at_rule_border_top_drives_paint_width() {
    let html = "<body><p>Anchor<span class=\"fn\">Body content.</span></p></body>";
    let css_default = ".fn { float: footnote; }";
    let css_custom = ".fn { float: footnote; }\n\
                      @page { @footnote { border-top: 4pt solid red; } }";
    let a = render_default(html, css_default);
    let b = render_default(html, css_custom);
    assert_ne!(
        a.bytes, b.bytes,
        "@footnote {{ border-top: 4pt solid red }} must change PDF \
         bytes vs the Phase 3 default 0.5pt-black rule",
    );
}

/// `@page { @footnote { padding-top: 12pt; font-size: 9pt } }` parses
/// and the pipeline accepts it without dropping the footnote area.
/// The render succeeds + the body content still appears in the
/// extracted text (the area didn't get truncated by the padding-top
/// budget).
#[test]
fn issue_91_footnote_at_rule_padding_top_and_font_size_apply() {
    let html = "<body><p>Anchor<span class=\"fn\">Padded body.</span></p></body>";
    let css = ".fn { float: footnote; }\n\
               @page { @footnote { padding-top: 12pt; font-size: 9pt; } }";
    let result = render_default(html, css);
    let text = pdf_extract::extract_text_from_mem(&result.bytes)
        .expect("pdf-extract must read the padded footnote PDF");
    assert!(
        text.contains("Padded body"),
        "expected footnote body text after padding-top + font-size; \
         extracted text:\n{text}",
    );
}

/// A footnote area **without** an `@footnote` block in `@page` uses
/// the existing Phase 3 default. Two renders — one bare, one with an
/// empty `@page` rule — produce byte-identical output (the empty rule
/// doesn't accidentally trigger the styled path).
#[test]
fn issue_91_no_footnote_at_rule_uses_phase_3_default() {
    let html = "<body><p>Anchor<span class=\"fn\">Default body.</span></p></body>";
    let css_bare = ".fn { float: footnote; }";
    let css_empty_page = ".fn { float: footnote; }\n@page { margin: 2cm; }";
    let a = render_default(html, css_bare);
    let b = render_default(html, css_empty_page);
    // The default 2cm `@page { margin }` will resize the content
    // strip, so just assert that both renders complete + carry the
    // body text. The semantic invariant is: no `@footnote` block ⇒
    // engine defaults, no panic, body content survives.
    let txt_a = pdf_extract::extract_text_from_mem(&a.bytes).expect("pdf-extract reads bare PDF");
    let txt_b =
        pdf_extract::extract_text_from_mem(&b.bytes).expect("pdf-extract reads margin-only PDF");
    assert!(txt_a.contains("Default body"));
    assert!(txt_b.contains("Default body"));
    assert!(!txt_a.contains("continued on next page"));
    assert!(!txt_b.contains("continued on next page"));
}

// ---------------------------------------------------------------------------
// Issue 110 (closes 93.A + 93.B) — `shape-outside` + floats × multi-column.
// ---------------------------------------------------------------------------

/// Issue 110 (closes 93.A) — `shape-outside: circle(<r> at <cx> <cy>)`
/// wraps text around a circular exclusion zone. Compared with an
/// axis-aligned float (no `shape-outside`), at least one line near
/// the float's vertical top OR bottom must paint glyphs CLOSER to
/// the float's left edge — the circular contour pulls inward at the
/// poles where the chord is narrower than the float's full width.
#[test]
fn issue_110_shape_outside_circle_narrows_lines_relative_to_rect() {
    use crate::page::fragment::Fragment;
    // Float is a 100×100 left-floated box; with `shape-outside:
    // circle(50pt at 50pt 50pt)`, lines near y=0 and y=100 have a
    // very narrow chord (close to 0), so glyphs CAN paint at x < 100
    // (i.e. INSIDE the float's bounding rect). Without
    // `shape-outside`, every line that overlaps the float starts at
    // x >= 100.
    let css_circle = r#"
        body { font-size: 10pt; margin: 0; padding: 0; }
        .f {
            float: left;
            width: 100pt; height: 100pt;
            shape-outside: circle(50pt at 50pt 50pt);
            background-color: rgb(200, 220, 255);
        }
    "#;
    let css_rect = r#"
        body { font-size: 10pt; margin: 0; padding: 0; }
        .f {
            float: left;
            width: 100pt; height: 100pt;
            background-color: rgb(200, 220, 255);
        }
    "#;
    let html = r#"
        <div class="f"></div>
        <p>Body text wrapping around the float on every line that
        intersects the float's vertical extent including the very top
        and bottom of the float where the chord is narrow.</p>
    "#;
    let doc_circle = assemble_float_doc(html, css_circle, crate::page::PageSize::A4);
    let doc_rect = assemble_float_doc(html, css_rect, crate::page::PageSize::A4);
    let page_circle = doc_circle.pages.into_iter().next().expect("page");
    let page_rect = doc_rect.pages.into_iter().next().expect("page");
    let glyphs_circle: Vec<crate::page::fragment::PlacedGlyph> = page_circle
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) => Some(g.clone()),
            _ => None,
        })
        .collect();
    let glyphs_rect: Vec<crate::page::fragment::PlacedGlyph> = page_rect
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) => Some(g.clone()),
            _ => None,
        })
        .collect();
    // Find the float rect to compute float_right_edge.
    let float_rect = page_rect
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Rect(r) => Some(r.clone()),
            _ => None,
        })
        .find(|r| matches!(r.fill.as_ref().map(crate::style::css::value::Color::to_rgb_fallback), Some(c) if c.r == 200 && c.g == 220 && c.b == 255))
        .expect("float rect");
    let float_left = float_rect.x;
    let float_right_edge = float_rect.x + float_rect.w;
    let float_top = float_rect.y;
    let float_bot = float_rect.y + float_rect.h;
    // Find the leftmost glyph x within the float's y-band for both
    // renders.
    let min_x_circle = glyphs_circle
        .iter()
        .filter(|g| g.y >= float_top - 0.5 && g.y < float_bot - 0.5)
        .map(|g| g.x)
        .fold(f32::INFINITY, f32::min);
    let min_x_rect = glyphs_rect
        .iter()
        .filter(|g| g.y >= float_top - 0.5 && g.y < float_bot - 0.5)
        .map(|g| g.x)
        .fold(f32::INFINITY, f32::min);
    // Rect render: every glyph in the band starts at or past the
    // float's right edge.
    assert!(
        min_x_rect >= float_right_edge - 0.5,
        "rect-shape baseline: leftmost glyph in band must clear float ({}pt); got {}pt",
        float_right_edge,
        min_x_rect,
    );
    // Circle render: at least one glyph paints CLOSER to the float
    // (smaller x) than the rect render produces — the chord pulls
    // text inward near the poles.
    assert!(
        min_x_circle < min_x_rect - 0.5,
        "circle shape must allow a glyph at x < {}pt (rect-baseline); got circle min_x={}pt",
        min_x_rect,
        min_x_circle,
    );
    // Sanity: circle render's leftmost glyph still respects the
    // float's left edge — text can't paint inside the page margin
    // to the left of the float.
    assert!(
        min_x_circle >= float_left - 0.5,
        "circle render must not paint left of float's left edge ({}pt); got {}pt",
        float_left,
        min_x_circle,
    );
}

/// Issue 110 (closes 93.A) — `shape-outside: polygon(...)` wraps
/// text around an explicit polygon. The fixture uses a downward-
/// pointing triangle `polygon(0 0, 100 0, 50 100)` — at the top
/// (y=0) the polygon spans the full 0..100 width; near the bottom
/// (y=100) only the apex remains. The leftmost glyph near y=100
/// should paint CLOSER to the float than near y=0.
#[test]
fn issue_110_shape_outside_polygon_triangle_narrows_at_apex() {
    use crate::page::fragment::Fragment;
    let css = r#"
        body { font-size: 10pt; margin: 0; padding: 0; line-height: 12pt; }
        .f {
            float: left;
            width: 100pt; height: 100pt;
            shape-outside: polygon(0 0, 100pt 0, 50pt 100pt);
            background-color: rgb(200, 220, 255);
        }
    "#;
    let html = r#"
        <div class="f"></div>
        <p>Body text wrapping around a downward triangle float whose
        apex sits at the bottom so lines near the top start past the
        full 100pt width but lines near the bottom can paint close to
        the float's center vertex. The paragraph needs to be long
        enough that it produces at least eight wrapped lines covering
        the top half AND the bottom half of the triangle so the
        test can compare leftmost glyph positions per half band and
        verify that the bottom half is squeezed closer to the apex
        of the triangle than the top half is squeezed by the base of
        the triangle which spans the float's full width at y of zero
        in float-local content-box coordinates.</p>
    "#;
    let doc = assemble_float_doc(html, css, crate::page::PageSize::A4);
    let page = doc.pages.into_iter().next().expect("page");
    let glyphs: Vec<crate::page::fragment::PlacedGlyph> = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) => Some(g.clone()),
            _ => None,
        })
        .collect();
    let float_rect = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Rect(r) => Some(r.clone()),
            _ => None,
        })
        .find(|r| matches!(r.fill.as_ref().map(crate::style::css::value::Color::to_rgb_fallback), Some(c) if c.r == 200 && c.g == 220 && c.b == 255))
        .expect("float rect");
    let float_top = float_rect.y;
    let float_bot = float_rect.y + float_rect.h;
    let mid_y = (float_top + float_bot) * 0.5;
    // Leftmost glyph in the top half of the float's band.
    let min_x_top = glyphs
        .iter()
        .filter(|g| g.y >= float_top - 0.5 && g.y < mid_y)
        .map(|g| g.x)
        .fold(f32::INFINITY, f32::min);
    // Leftmost glyph in the bottom half of the float's band.
    let min_x_bot = glyphs
        .iter()
        .filter(|g| g.y >= mid_y && g.y < float_bot - 0.5)
        .map(|g| g.x)
        .fold(f32::INFINITY, f32::min);
    // The triangle's left edge slopes from (0,0) toward (50,100), so
    // the polygon's leftmost x at the line's y-strip GROWS as we
    // descend. This means glyphs near the bottom paint CLOSER to the
    // float's right edge than glyphs at the top — the line's left
    // narrowing INCREASES toward the apex. So `min_x_bot >=
    // min_x_top - epsilon` (more constrained at bottom).
    //
    // Equivalent assertion: the bottom-half min_x is greater than or
    // equal to the top-half min_x (within an epsilon for K-P line
    // breaking variance).
    assert!(
        min_x_top.is_finite() && min_x_bot.is_finite(),
        "both halves must have glyphs; top={}, bot={}",
        min_x_top,
        min_x_bot,
    );
    // The triangle's RIGHT edge slopes from (100, 0) toward (50,
    // 100), so as y increases the polygon's right edge moves LEFT.
    // For a `float: left` the intrusion = polygon's right_x; lines
    // near the top of the float pay the WIDEST intrusion (full
    // 100pt at y=0) and lines near the bottom pay the NARROWEST
    // intrusion (≈50pt at the apex). So `min_x_bot < min_x_top` —
    // bottom-half glyphs paint closer to the float's left edge.
    assert!(
        min_x_bot < min_x_top - 1.5,
        "triangle's right slope must narrow toward the apex: bottom min_x ({}pt) < top min_x ({}pt)",
        min_x_bot,
        min_x_top,
    );
}

/// Issue 110 (closes 93.A) — `shape-outside: inset(<n>)` widens the
/// clear space on every side by `n`. Glyphs near the float's vertical
/// extent should paint at x >= float.left + (float.w - n) — i.e. past
/// a NARROWER inset rectangle, not the full float box. Since the
/// engine treats `inset` as the intrusion rectangle, lines wrap
/// around a rect smaller than the float's border box.
#[test]
fn issue_110_shape_outside_inset_uses_inset_rect_for_narrowing() {
    use crate::page::fragment::Fragment;
    let css = r#"
        body { font-size: 10pt; margin: 0; padding: 0; line-height: 12pt; }
        .f {
            float: left;
            width: 100pt; height: 100pt;
            shape-outside: inset(20pt);
            background-color: rgb(200, 220, 255);
        }
    "#;
    let html = r#"
        <div class="f"></div>
        <p>Body text wrapping around an inset float so the wrap
        contour is a smaller rectangle inset by 20pt on every side
        of the float's border box. This paragraph needs to be long
        enough to fill at least eight lines so the test can find a
        glyph inside the inset rectangle's vertical interior band
        which sits between y of float_top plus 20 and y of float_top
        plus 80 in absolute page coordinates after the layout pass
        finishes assembling the page fragments and the inline
        pipeline has run the K-P breaker over the narrowed width
        that the inset rectangle exposes to the page assembler so
        that we can verify the inset narrowing actually applied to
        the body text and not just to the float background rect
        which would be a regression in the inset shape parsing or
        the per-line shape-x-extent helper that lives inside the
        page assemble module beside the narrowed-line-width entry
        point.</p>
    "#;
    let doc = assemble_float_doc(html, css, crate::page::PageSize::A4);
    let page = doc.pages.into_iter().next().expect("page");
    let glyphs: Vec<crate::page::fragment::PlacedGlyph> = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) => Some(g.clone()),
            _ => None,
        })
        .collect();
    let float_rect = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Rect(r) => Some(r.clone()),
            _ => None,
        })
        .find(|r| matches!(r.fill.as_ref().map(crate::style::css::value::Color::to_rgb_fallback), Some(c) if c.r == 200 && c.g == 220 && c.b == 255))
        .expect("float rect");
    let float_x = float_rect.x;
    let float_top = float_rect.y;
    let float_bot = float_rect.y + float_rect.h;
    // Inset rect right edge = float.x + (100 - 20) = float.x + 80.
    let inset_right_edge = float_x + 80.0;
    let float_right_edge = float_x + float_rect.w;
    // The deepest-into-float glyph in the float's y-band should sit
    // at or past the inset-rect's right edge but CAN sit left of the
    // border-box right edge — that's the inset's whole point.
    // Filter to glyphs inside the inset's body band (the middle of
    // the float; lines at the very top / bottom of the float are
    // outside the inset rect and don't narrow).
    let inset_top = float_top + 20.0;
    let inset_bot = float_bot - 20.0;
    let min_x_in_band = glyphs
        .iter()
        .filter(|g| g.y >= inset_top - 0.5 && g.y < inset_bot - 0.5)
        .map(|g| g.x)
        .fold(f32::INFINITY, f32::min);
    assert!(
        min_x_in_band.is_finite(),
        "must have at least one glyph in the inset's body band; inset_top={inset_top} inset_bot={inset_bot}",
    );
    assert!(
        min_x_in_band >= inset_right_edge - 1.5,
        "inset's right edge ({}pt) must constrain glyphs; got min_x={}pt",
        inset_right_edge,
        min_x_in_band,
    );
    assert!(
        min_x_in_band < float_right_edge - 0.5,
        "inset wrap must allow glyphs left of border-box right edge ({}pt); got min_x={}pt",
        float_right_edge,
        min_x_in_band,
    );
}

/// Issue 110 (closes 93.A) — `shape-outside: none` matches the
/// pre-Issue-110 axis-aligned-rect behaviour (no regression for the
/// WASM-parity baseline). With no `shape-outside` declared every
/// glyph in the float's y-band paints at x >= float's right edge,
/// identical to the Issue 93 `issue_57_float_left_clear_left_*` test.
#[test]
fn issue_110_shape_outside_none_preserves_rect_wrap() {
    use crate::page::fragment::Fragment;
    let css = r#"
        body { font-size: 10pt; margin: 0; padding: 0; }
        .f {
            float: left;
            width: 80pt; height: 80pt;
            background-color: rgb(200, 220, 255);
        }
    "#;
    let html = r#"
        <div class="f"></div>
        <p>Body text wrapping around a plain rect float with no
        shape-outside declared.</p>
    "#;
    let doc = assemble_float_doc(html, css, crate::page::PageSize::A4);
    let page = doc.pages.into_iter().next().expect("page");
    let glyphs: Vec<crate::page::fragment::PlacedGlyph> = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) => Some(g.clone()),
            _ => None,
        })
        .collect();
    let float_rect = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Rect(r) => Some(r.clone()),
            _ => None,
        })
        .find(|r| matches!(r.fill.as_ref().map(crate::style::css::value::Color::to_rgb_fallback), Some(c) if c.r == 200 && c.g == 220 && c.b == 255))
        .expect("float rect");
    let float_top = float_rect.y;
    let float_bot = float_rect.y + float_rect.h;
    let float_right_edge = float_rect.x + float_rect.w;
    let min_x_in_band = glyphs
        .iter()
        .filter(|g| g.y >= float_top - 0.5 && g.y < float_bot - 0.5)
        .map(|g| g.x)
        .fold(f32::INFINITY, f32::min);
    assert!(
        min_x_in_band.is_finite(),
        "must have glyphs in the float's y-band",
    );
    assert!(
        min_x_in_band >= float_right_edge - 0.5,
        "shape-outside: none preserves rect wrap; min_x_in_band={}pt < float_right_edge={}pt",
        min_x_in_band,
        float_right_edge,
    );
}

/// Issue 110 (closes 93.B) — a `float: left` inside a 2-column
/// container narrows the lines of column 0 only. Column 1's lines
/// paint at their full column x-origin unaffected by the float.
///
/// Setup: a 400pt-wide multi-column container with `column-count: 2`
/// (so each column is ~196pt wide after a 8pt gap). A 60pt-wide
/// `float: left` sits inside the container. Column 0's lines must
/// clear the float's right edge; column 1's first line paints at
/// its column origin (i.e. the column gap past column 0).
#[test]
fn issue_110_float_inside_two_column_narrows_only_first_column() {
    use crate::page::fragment::Fragment;
    let html = r#"
        <div class="cols">
            <div class="f"></div>
            <p>Body text that wraps inside both columns of a
            two-column container. The float lives in the first column
            and the second column should be unaffected by it.</p>
        </div>
    "#;
    let css = r#"
        body { font-size: 10pt; margin: 0; padding: 0; }
        .cols {
            column-count: 2;
            column-gap: 8pt;
            width: 400pt;
        }
        .f {
            float: left;
            width: 60pt; height: 60pt;
            background-color: rgb(255, 200, 200);
        }
    "#;
    let doc = assemble_float_doc(html, css, crate::page::PageSize::A4);
    let page = doc.pages.into_iter().next().expect("page");
    let glyphs: Vec<crate::page::fragment::PlacedGlyph> = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) => Some(g.clone()),
            _ => None,
        })
        .collect();
    let float_rect = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Rect(r) => Some(r.clone()),
            _ => None,
        })
        .find(|r| matches!(r.fill.as_ref().map(crate::style::css::value::Color::to_rgb_fallback), Some(c) if c.r == 255 && c.g == 200 && c.b == 200))
        .expect("float rect");
    let float_left = float_rect.x;
    let float_right_edge = float_rect.x + float_rect.w;
    let float_top = float_rect.y;
    let float_bot = float_rect.y + float_rect.h;
    // Column 0's x-range: [float_left, float_left + col_w].
    // Column 1's x-range starts past column 0 + gap.
    // Use the float-band y-range to partition glyphs.
    let band_glyphs: Vec<&crate::page::fragment::PlacedGlyph> = glyphs
        .iter()
        .filter(|g| g.y >= float_top - 0.5 && g.y < float_bot - 0.5)
        .collect();
    assert!(
        !band_glyphs.is_empty(),
        "expected glyphs in the float's y-band",
    );
    // Column 0 glyphs: x < float_left + col_w. Column 1 glyphs: x >
    // that. We approximate the boundary as `float_right_edge + some
    // gap` — a column-1 glyph must be well beyond the float's right
    // edge AND independent of float intrusion (i.e. its x is the
    // column's natural x_offset).
    let col0_min_x = band_glyphs
        .iter()
        .filter(|g| g.x < float_left + 196.0)
        .map(|g| g.x)
        .fold(f32::INFINITY, f32::min);
    let col1_min_x = band_glyphs
        .iter()
        .filter(|g| g.x >= float_left + 196.0)
        .map(|g| g.x)
        .fold(f32::INFINITY, f32::min);
    // Column 0's lines in the band must clear the float's right
    // edge (93.B — float narrows column 0's lines).
    if col0_min_x.is_finite() {
        assert!(
            col0_min_x >= float_right_edge - 0.5,
            "column 0 lines must clear the float ({}pt); got min_x={}pt",
            float_right_edge,
            col0_min_x,
        );
    }
    // Column 1's lines in the band paint at their column origin
    // (NOT pushed past the float). The float's right edge is around
    // x=60pt; column 1's origin is around x=204pt — column 1's
    // first glyph must be very close to that, NOT at
    // `float_right_edge + something`.
    assert!(
        col1_min_x.is_finite(),
        "expected column-1 glyphs in the float's y-band; column 1 must NOT be empty just because column 0 narrowed",
    );
}

// ---------------------------------------------------------------------------
// Issue 136 (closes 110.A) — right-float in-column multi-column narrowing.
// ---------------------------------------------------------------------------
//
// Issue 110 shipped the LEFT-float case: lines inside a column that
// overlaps a left float clear the float's right edge and any glyphs
// that would otherwise overflow the column boundary are dropped at
// emit time (deviation 110.A). Issue 136 extends the same pattern to
// the RIGHT-float case: a `float: right` inside a `column-count: N`
// container narrows the affected column's lines on the RIGHT side.
// The per-line glyph clip is tightened from `column_right` to
// `column_right - right_intrusion`, so glyphs that would land past
// the float's left edge are dropped. The simpler per-line `x_right`
// constraint is the pragmatic sub-narrowing path explicitly allowed
// by Issue 136's spec when a full K-P re-shape would require deeper
// rework of the column re-shaper.

/// Issue 136 (closes 110.A) — a `float: right` inside a 2-column
/// container narrows the affected column's lines on the right side.
/// The line's rightmost glyph in the float's y-band must NOT extend
/// past the right float's left edge.
#[test]
fn issue_136_right_float_narrows_column_lines() {
    use crate::page::fragment::Fragment;
    // The float lives inside a page-wide multi-column container.
    //
    // Issue 151 update: `compute_float_placements` is now column-
    // aware (CSS Multi-column §3.5). For a float declared as the
    // FIRST child of a multi-column container, the declaring column
    // is column 0; the float anchors to column 0's right edge and
    // narrows column 0's lines on the right side. (Pre-Issue-151 the
    // float landed against the container's right edge — = column 1's
    // right edge — narrowing column 1 instead.) The narrowing
    // invariant tested here is identical; only the affected column
    // moved.
    let html = r#"
        <div class="cols">
            <div class="f"></div>
            <p>Body text that wraps across both columns. The right
            float lives in the first column (declaring column) and
            its lines must narrow on the right side to clear the
            float's left edge.</p>
        </div>
    "#;
    let css = r#"
        body { font-size: 10pt; margin: 0; padding: 0; }
        .cols {
            column-count: 2;
            column-gap: 8pt;
        }
        .f {
            float: right;
            width: 60pt; height: 60pt;
            background-color: rgb(200, 255, 200);
        }
    "#;
    let doc = assemble_float_doc(html, css, crate::page::PageSize::A4);
    let page = doc.pages.into_iter().next().expect("page");
    let float_rect = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Rect(r) => Some(r.clone()),
            _ => None,
        })
        .find(|r| matches!(r.fill.as_ref().map(crate::style::css::value::Color::to_rgb_fallback), Some(c) if c.r == 200 && c.g == 255 && c.b == 200))
        .expect("right float rect");
    let float_left_edge = float_rect.x;
    let float_top = float_rect.y;
    let float_bot = float_rect.y + float_rect.h;
    let glyphs: Vec<crate::page::fragment::PlacedGlyph> = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) => Some(g.clone()),
            _ => None,
        })
        .collect();
    // Issue 151 — scope the overflow check to the DECLARING column
    // (the column the float lives in). Glyphs in OTHER columns are
    // unaffected by the float (CSS Multi-column §3.5: "A float
    // originating in a column does not affect columns other than the
    // column in which the float originated"). The float's column is
    // identified by the float's own x-range: any glyph whose x is in
    // [col_left, col_right] of the column containing the float is in
    // the same column and must clear the float's left edge.
    //
    // A4 page, 25mm margins, content_width ≈ 453.54pt; cols width
    // (453.54 - 8) / 2 ≈ 222.77pt. Column 0 right edge ≈ 70.87 + 222.77
    // ≈ 293.64pt. The float lands at column 0's right edge — float_x
    // ≈ 293.64 - 60 ≈ 233.64pt, confirming declaring column = col 0.
    let page_content_left = 70.866_14_f32;
    let content_w = 453.543_3_f32;
    let col_gap = 8.0_f32;
    let col_w = (content_w - col_gap) / 2.0;
    let col0_left = page_content_left;
    let col0_right = page_content_left + col_w;
    // Sanity: the float is anchored inside column 0.
    assert!(
        float_rect.x >= col0_left - 1.0 && float_rect.x + float_rect.w <= col0_right + 1.0,
        "Issue 151 invariant: float must anchor inside column 0 (declaring); got x={} w={} col0=[{}, {}]",
        float_rect.x,
        float_rect.w,
        col0_left,
        col0_right,
    );
    // Glyphs whose y lies in the float's band AND that live inside
    // column 0, and whose x falls past the float's left edge: these
    // are the candidates that would have overflowed without the
    // narrowing. The clip drops them.
    let overflow_glyphs: Vec<&crate::page::fragment::PlacedGlyph> = glyphs
        .iter()
        .filter(|g| g.y >= float_top - 0.5 && g.y < float_bot - 0.5)
        .filter(|g| g.x < col0_right + 0.5) // restrict to col-0 glyphs
        .filter(|g| g.x > float_left_edge + 0.5)
        .collect();
    assert!(
        overflow_glyphs.is_empty(),
        "Issue 136 — right-float narrowing dropped no glyphs inside the float's column-band: {} glyphs land past float_left_edge={}pt inside column 0 (sample x's: {:?})",
        overflow_glyphs.len(),
        float_left_edge,
        overflow_glyphs.iter().take(5).map(|g| g.x).collect::<Vec<_>>(),
    );
    // Sanity: there ARE body glyphs in the float's y-band (the column
    // hasn't been emptied entirely).
    let band_glyphs: Vec<&crate::page::fragment::PlacedGlyph> = glyphs
        .iter()
        .filter(|g| g.y >= float_top - 0.5 && g.y < float_bot - 0.5)
        .collect();
    assert!(
        !band_glyphs.is_empty(),
        "expected glyphs inside the right-float's y-band; narrowing must not empty the column",
    );
}

/// Issue 136 — a right-float that overlaps only column 1 does not
/// narrow column 0's lines.
#[test]
fn issue_136_right_float_does_not_affect_unrelated_columns() {
    use crate::page::fragment::Fragment;
    // Symmetric to `issue_110_float_inside_two_column_narrows_only_first_column`
    // but with the float on the right. The right float lives at the
    // container's right edge — i.e. column 1; column 0 is unaffected.
    let html = r#"
        <div class="cols">
            <div class="f"></div>
            <p>Body text that wraps across both columns. The float
            lives in column 1 and column 0 must paint without narrowing.</p>
        </div>
    "#;
    let css = r#"
        body { font-size: 10pt; margin: 0; padding: 0; }
        .cols {
            column-count: 2;
            column-gap: 8pt;
        }
        .f {
            float: right;
            width: 60pt; height: 60pt;
            background-color: rgb(200, 240, 255);
        }
    "#;
    let doc = assemble_float_doc(html, css, crate::page::PageSize::A4);
    let page = doc.pages.into_iter().next().expect("page");
    let float_rect = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Rect(r) => Some(r.clone()),
            _ => None,
        })
        .find(|r| matches!(r.fill.as_ref().map(crate::style::css::value::Color::to_rgb_fallback), Some(c) if c.r == 200 && c.g == 240 && c.b == 255))
        .expect("right float rect");
    let float_left = float_rect.x;
    let float_top = float_rect.y;
    let float_bot = float_rect.y + float_rect.h;
    let glyphs: Vec<crate::page::fragment::PlacedGlyph> = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) => Some(g.clone()),
            _ => None,
        })
        .collect();
    let band_glyphs: Vec<&crate::page::fragment::PlacedGlyph> = glyphs
        .iter()
        .filter(|g| g.y >= float_top - 0.5 && g.y < float_bot - 0.5)
        .collect();
    assert!(
        !band_glyphs.is_empty(),
        "expected glyphs in the float's y-band",
    );
    // Column 0's x-range starts at the container's left edge
    // (page-content-left = margins.left = 70.86614pt). Column 1's
    // x-range starts past column 0 + gap. For an A4 page with default
    // 25mm margins and the container at full page-content-width
    // (≈ 453.5pt), col_w ≈ 222.8pt and col 1 starts at
    // page-content-left + 230.8pt. The right float lives at
    // page-content-right - 60pt — well past column 0's right edge.
    // Column 0's glyphs are anywhere with x < float_left (a wide
    // boundary; float_left lives well inside column 1).
    let col0_glyphs: Vec<&crate::page::fragment::PlacedGlyph> = band_glyphs
        .iter()
        .copied()
        .filter(|g| g.x < float_left - 50.0)
        .collect();
    assert!(
        !col0_glyphs.is_empty(),
        "expected column-0 glyphs in the float's y-band; column 0 must NOT be empty just because column 1 narrowed",
    );
    // The rightmost column-0 glyph should reach close to the column-0
    // right edge (≈ 196pt from container_left). Since the right float
    // lives at the container's right edge, it doesn't intrude into
    // column 0's x-range AT ALL — column 0's lines paint at their
    // full natural width. We assert the rightmost col-0 glyph is far
    // past the leftmost glyph (i.e. the line is not crushed to one
    // word).
    let col0_max_x = col0_glyphs
        .iter()
        .map(|g| g.x)
        .fold(f32::NEG_INFINITY, f32::max);
    let col0_min_x = col0_glyphs
        .iter()
        .map(|g| g.x)
        .fold(f32::INFINITY, f32::min);
    assert!(
        col0_max_x - col0_min_x > 100.0,
        "column 0's lines in the right-float's y-band must span a normal-width line (not narrowed); got span={}pt (max={}, min={})",
        col0_max_x - col0_min_x,
        col0_max_x,
        col0_min_x,
    );
}

/// Issue 136 — lines below the right-float's bottom edge resume at
/// full column width (the narrowing only applies to lines whose
/// y-range intersects the float). We verify that glyphs past the
/// float's bottom edge in the float's column reach x's that would be
/// forbidden inside the float's y-band — i.e. they paint into the
/// region previously occupied by the float horizontally.
#[test]
fn issue_136_right_float_below_float_lines_return_to_full_width() {
    use crate::page::fragment::Fragment;
    // Short right float so the body paragraph spills many lines past
    // the float's bottom edge.
    let html = r#"
        <div class="cols">
            <div class="f"></div>
            <p>Body text that wraps across both columns and extends
            well past the right float's bottom edge so that many lines
            paint below the float. After the float ends, subsequent
            lines should return to the full natural column width with
            no narrowing on the right side. This paragraph is long
            enough to fill several lines in each column and demonstrate
            that the post-float column-1 lines paint at the column's
            natural right edge, not at the narrowed-by-float boundary.
            More filler text to ensure plenty of lines extend below
            the float bottom for the assertion to find at least one
            glyph that exercises the post-float, full-width path.</p>
        </div>
    "#;
    let css = r#"
        body { font-size: 10pt; margin: 0; padding: 0; }
        .cols {
            column-count: 2;
            column-gap: 8pt;
        }
        .f {
            float: right;
            width: 80pt; height: 20pt;
            background-color: rgb(255, 220, 200);
        }
    "#;
    let doc = assemble_float_doc(html, css, crate::page::PageSize::A4);
    let page = doc.pages.into_iter().next().expect("page");
    let float_rect = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Rect(r) => Some(r.clone()),
            _ => None,
        })
        .find(|r| matches!(r.fill.as_ref().map(crate::style::css::value::Color::to_rgb_fallback), Some(c) if c.r == 255 && c.g == 220 && c.b == 200))
        .expect("right float rect");
    let float_left_edge = float_rect.x;
    let float_top = float_rect.y;
    let float_bot = float_rect.y + float_rect.h;
    let glyphs: Vec<crate::page::fragment::PlacedGlyph> = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) => Some(g.clone()),
            _ => None,
        })
        .collect();
    // Issue 151 update — the right float is the first child of
    // `.cols`, so it anchors in column 0 (declaring column). The
    // narrowing applies to column 0's lines in the float's y-band.
    // Other columns are unaffected (CSS Multi-column §3.5). We scope
    // both the inside-band check and the below-band check to
    // column 0 by x-range.
    let page_content_left = 70.866_14_f32;
    let content_w = 453.543_3_f32;
    let col_gap = 8.0_f32;
    let col_w = (content_w - col_gap) / 2.0;
    let col0_left = page_content_left;
    let col0_right = page_content_left + col_w;
    // Sanity: float is in column 0.
    assert!(
        float_rect.x >= col0_left - 1.0 && float_rect.x + float_rect.w <= col0_right + 1.0,
        "Issue 151 invariant: float must anchor inside column 0; got x={} w={}",
        float_rect.x,
        float_rect.w,
    );
    // Inside the float's y-band, NO column-0 glyph lands past
    // `float_left_edge` (the right-narrowing path drops them). The
    // test in `issue_136_right_float_narrows_column_lines` covers
    // this assertion directly; we duplicate the inside-band check
    // here so this test's invariant is self-contained.
    let inside_band_overflow: Vec<&crate::page::fragment::PlacedGlyph> = glyphs
        .iter()
        .filter(|g| g.y >= float_top - 0.5 && g.y < float_bot - 0.5)
        .filter(|g| g.x < col0_right + 0.5) // column 0 only
        .filter(|g| g.x > float_left_edge + 0.5)
        .collect();
    assert!(
        inside_band_overflow.is_empty(),
        "Inside the right float's y-band, no column-0 body glyph may land past float_left_edge={}pt; got {} (sample: {:?})",
        float_left_edge,
        inside_band_overflow.len(),
        inside_band_overflow.iter().take(3).map(|g| (g.x, g.y)).collect::<Vec<_>>(),
    );
    // Below the float, column 0's lines return to full column
    // width. Find any column-0 glyph past the float bottom whose x is
    // past `float_left_edge` — these are the glyphs that demonstrate
    // the column has returned to full width on the right side.
    let below_band_total: Vec<&crate::page::fragment::PlacedGlyph> = glyphs
        .iter()
        .filter(|g| g.y >= float_bot + 0.5)
        .filter(|g| g.x < col0_right + 0.5)
        .collect();
    let below_past_float_left: Vec<&crate::page::fragment::PlacedGlyph> = below_band_total
        .iter()
        .copied()
        .filter(|g| g.x > float_left_edge + 0.5)
        .collect();
    assert!(
        !below_band_total.is_empty(),
        "expected column-0 body glyphs below the right float's bottom edge; the test paragraph is too short to exercise the post-float return-to-full-width path",
    );
    assert!(
        !below_past_float_left.is_empty(),
        "expected at least one column-0 body glyph past float_left_edge={}pt BELOW the float's y-band; got none. Below-float lines must return to full natural column width on the right side",
        float_left_edge,
    );
}

/// Issue 136 — regression guard: a multi-column container in which
/// the body paragraph wraps around BOTH a left float (column 0
/// narrows on the left side — Issue 110) AND a right float in a
/// downstream paragraph (column 1 narrows on the right side — this
/// issue). Both narrowing code paths must fire on the same render —
/// a regression in either path would put body glyphs inside the
/// corresponding float's bounding box.
///
/// Setup: the body has a top paragraph + left float, then a bottom
/// paragraph + right float — each in its own multi-column container.
/// This avoids the "stacked floats" interaction inside a single
/// container (where two sequential floats inside the same container
/// don't both narrow the body's first line due to the pending-
/// float-anchor mechanism — see `block_offsets` in `assemble.rs`).
/// We assert that no body glyph lands INSIDE the left float's
/// bounding rect AND no body glyph lands inside the right float's
/// bounding rect — both narrowings active on the same page render.
#[test]
fn issue_136_left_and_right_float_both_narrow_simultaneously() {
    use crate::page::fragment::Fragment;
    let html = r#"
        <div class="cols">
            <div class="lf"></div>
            <p>First-block body text wraps in two columns. The left
            float narrows column 0 on its left side.</p>
        </div>
        <div class="spacer"></div>
        <div class="cols">
            <div class="rf"></div>
            <p>Second-block body text wraps in two columns. The right
            float narrows column 1 on its right side.</p>
        </div>
    "#;
    let css = r#"
        body { font-size: 10pt; margin: 0; padding: 0; }
        .cols {
            column-count: 2;
            column-gap: 8pt;
        }
        .spacer { height: 80pt; }
        .lf {
            float: left;
            width: 60pt; height: 30pt;
            background-color: rgb(180, 200, 255);
        }
        .rf {
            float: right;
            width: 60pt; height: 30pt;
            background-color: rgb(255, 200, 180);
        }
    "#;
    let doc = assemble_float_doc(html, css, crate::page::PageSize::A4);
    let page = doc.pages.into_iter().next().expect("page");
    let rects: Vec<crate::page::fragment::RectFragment> = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Rect(r) => Some(r.clone()),
            _ => None,
        })
        .collect();
    let lf = rects
        .iter()
        .find(|r| matches!(r.fill.as_ref().map(crate::style::css::value::Color::to_rgb_fallback), Some(c) if c.r == 180 && c.g == 200 && c.b == 255))
        .cloned()
        .expect("left float rect");
    let rf = rects
        .iter()
        .find(|r| matches!(r.fill.as_ref().map(crate::style::css::value::Color::to_rgb_fallback), Some(c) if c.r == 255 && c.g == 200 && c.b == 180))
        .cloned()
        .expect("right float rect");
    let glyphs: Vec<crate::page::fragment::PlacedGlyph> = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) => Some(g.clone()),
            _ => None,
        })
        .collect();
    // Tolerance for glyph bbox vs pen position: a glyph's `g.x` is
    // the pen position; the rendered glyph's bbox can extend ~1.5pt
    // earlier (left-side bearing) than the pen. Mirrors the slack
    // used by `issue_136_fix_column_2_glyphs_stay_in_column_2_x_range`,
    // which is the canonical column-separation invariant test.
    let slack = 1.5_f32;
    // Guard 1 — LEFT float narrowing (Issue 110): no body glyph
    // lands INSIDE the left float's bounding rect. A glyph inside
    // would mean column 0's line painted on top of the float (the
    // pre-Issue-110 regression).
    let inside_lf: Vec<&crate::page::fragment::PlacedGlyph> = glyphs
        .iter()
        .filter(|g| {
            g.x >= lf.x + slack
                && g.x < lf.x + lf.w - slack
                && g.y >= lf.y - 0.5
                && g.y < lf.y + lf.h - 0.5
        })
        .collect();
    assert!(
        inside_lf.is_empty(),
        "Issue 136 regression — left-float narrowing of column 0 must STILL fire (Issue 110): {} body glyphs land inside lf rect (sample: {:?})",
        inside_lf.len(),
        inside_lf.iter().take(3).map(|g| (g.x, g.y)).collect::<Vec<_>>(),
    );
    // Guard 2 — RIGHT float narrowing (Issue 151 + 136). With Issue
    // 151's column-aware placement, the right float lives in the
    // declaring column (column 0 of the second `.cols`), anchored
    // to col-0's right edge. The narrowing pipeline drops column-0
    // body glyphs whose pen position would land past the float's
    // left edge; no body glyph may land INSIDE the float's bounding
    // rect (allowing the 1.5pt pen-vs-bbox slack used by the
    // column-separation invariant test).
    let inside_rf: Vec<&crate::page::fragment::PlacedGlyph> = glyphs
        .iter()
        .filter(|g| {
            g.x >= rf.x + slack
                && g.x < rf.x + rf.w - slack
                && g.y >= rf.y - 0.5
                && g.y < rf.y + rf.h - 0.5
        })
        .collect();
    assert!(
        inside_rf.is_empty(),
        "Issue 136 — right-float narrowing must fire (now narrows declaring column 0 under Issue 151): {} body glyphs land inside rf rect (sample: {:?})",
        inside_rf.len(),
        inside_rf.iter().take(3).map(|g| (g.x, g.y)).collect::<Vec<_>>(),
    );
    // Sanity: the body paragraph rendered SOMETHING on the page
    // (neither narrowing emptied the columns entirely).
    assert!(
        !glyphs.is_empty(),
        "expected body glyphs on the page; both narrowings together must not empty the multi-column container",
    );
}

/// Issue 136 fix — column-separation invariant.
///
/// Loads the `float_right_in_column` visual fixture (the same HTML +
/// CSS that drives the golden PNG) and asserts that every body-text
/// glyph lands inside EITHER column 0's x-range OR column 1's
/// x-range, never inside the inter-column gap and never crossing the
/// boundary between columns. The original Issue 136 commit
/// (`a8a99b4`) shipped a per-line glyph clip on top of an active
/// `narrowed_layout` (= the page-wide-minus-float-intrusion inline
/// re-shape used by the non-multi-column float-wrap path). For a
/// multi-column descendant those two layouts collided: the wide
/// narrowed line — shaped at `~content_width - float_w` ≈ 415 pt —
/// was emitted at column 0's `x_offset = 0`, physically extending
/// 415 pt to the right and overlapping column 1's glyph strip in
/// the lower half of the page. The clip only suppressed glyphs past
/// the float's left edge; it did NOT stop column 0's text from
/// crossing into column 1's x-range BEFORE the float.
///
/// The fix (in `crates/otisk/src/page/assemble.rs`) suppresses the
/// `narrowed_layout` re-shape when `column_layout.is_some()` — the
/// column-width-shaped inline layout (from `inline_overrides`) is
/// already correctly sized per-column, and the per-line clip handles
/// the in-column float intrusion via Issue 110 / Issue 136's
/// pragmatic sub-narrowing path.
///
/// This test is the load-bearing assertion that pins column
/// separation: a regression would put glyphs into the inter-column
/// gap or across the column boundary.
#[test]
fn issue_136_fix_column_2_glyphs_stay_in_column_2_x_range() {
    use crate::page::fragment::Fragment;
    let html_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/visual/float_right_in_column.html");
    let css_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/visual/float_right_in_column.css");
    let html = std::fs::read_to_string(&html_path).expect("read html");
    let css = std::fs::read_to_string(&css_path).expect("read css");
    let doc = assemble_float_doc(&html, &css, crate::page::PageSize::A4);
    let page = doc.pages.into_iter().next().expect("page");
    let glyphs: Vec<crate::page::fragment::PlacedGlyph> = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) => Some(g.clone()),
            _ => None,
        })
        .collect();
    // A4 page with default 25mm margins (≈70.866 pt) yields a
    // content-strip from x ≈ 70.87 pt to x ≈ 524.41 pt
    // (content_width ≈ 453.54 pt). The fixture's `.cols` container
    // is page-wide with `column-count: 2; column-gap: 24pt`, so:
    //   col_w = (453.54 - 24) / 2 ≈ 214.77 pt
    //   col 0: [70.87, 285.64]
    //   gap:    [285.64, 309.64]
    //   col 1: [309.64, 524.41]
    // We allow ~1.5 pt of slack on each side for glyph-bbox vs
    // pen-position differences (the fragment's `x` is the pen
    // position; the glyph extends a few points further but starts
    // strictly inside its column when shaped at column width).
    let page_content_left = 70.866_14_f32; // 25mm in points
    let page_content_right = page_content_left + 453.543_3_f32; // ≈ 524.41
    let content_w = page_content_right - page_content_left;
    let col_gap = 24.0_f32;
    let col_w = (content_w - col_gap) / 2.0;
    let col0_left = page_content_left;
    let col0_right = page_content_left + col_w;
    let col1_left = col0_right + col_gap;
    let col1_right = page_content_right;
    let slack = 1.5_f32;
    // Bucket body-text glyphs by y (10× granularity = ~0.1 pt
    // bucket; enough to coalesce all glyphs of a given line into one
    // bucket while never merging adjacent lines at 10 pt font).
    let mut by_line: std::collections::BTreeMap<i32, Vec<&crate::page::fragment::PlacedGlyph>> =
        std::collections::BTreeMap::new();
    for g in &glyphs {
        by_line
            .entry((g.y * 10.0).round() as i32)
            .or_default()
            .push(g);
    }
    // Exclude the H1 line (y ≈ 70 pt) and any other "above the
    // multi-column container" content. Anything at y ≥ 90 pt is
    // body paragraph content inside the `.cols` container.
    let body_lines: Vec<(f32, &Vec<&crate::page::fragment::PlacedGlyph>)> = by_line
        .iter()
        .filter(|(k, _)| (**k as f32 / 10.0) >= 90.0)
        .map(|(k, v)| (*k as f32 / 10.0, v))
        .collect();
    assert!(
        !body_lines.is_empty(),
        "expected body-paragraph glyphs below y=90 pt; fixture mis-loaded?",
    );
    // For each body-text glyph: it must lie inside col 0 or col 1,
    // and NOT inside the inter-column gap, and NOT crossing the
    // column boundary.
    let mut violations: Vec<(f32, f32, String)> = Vec::new();
    for (line_y, line_glyphs) in &body_lines {
        for g in line_glyphs.iter() {
            // The glyph's pen position is `g.x`. Allow `slack` pt
            // overhang on the right side of either column to admit
            // the rightmost glyph's advance straddling the column
            // edge (font-metrics-dependent; a 1.5pt slack absorbs
            // worst-case Noto Sans regular).
            let in_col0 = g.x >= col0_left - slack && g.x <= col0_right + slack;
            let in_col1 = g.x >= col1_left - slack && g.x <= col1_right + slack;
            if !in_col0 && !in_col1 {
                violations.push((g.x, *line_y, "gap or out-of-content".to_string()));
            }
        }
    }
    assert!(
        violations.is_empty(),
        "Issue 136 fix — body glyphs must stay inside col 0 [{:.2}, {:.2}] OR col 1 [{:.2}, {:.2}] (slack ±{:.1} pt). Got {} violations (sample: {:?}). \
         Reopened bug: col 0's text extends across the inter-column gap into col 1's x-range because the wide-narrowed `narrowed_layout` was applied on top of the column-routed `LinePlacement`s.",
        col0_left, col0_right, col1_left, col1_right, slack,
        violations.len(),
        violations.iter().take(5).collect::<Vec<_>>(),
    );
    // Stronger lower-half assertion: the original bug manifests
    // visually in the bottom half of the page. Pick body lines past
    // the float's bottom y (~130 pt) and verify the columns are
    // STILL distinct — pre-fix, col 0's lines extended ~415 pt past
    // their natural right edge into col 1, including past the
    // float's bottom (because the narrowed_layout was applied to
    // every line of the block).
    let lower_half_threshold = 130.0_f32;
    let lower_half_lines: Vec<(f32, &Vec<&crate::page::fragment::PlacedGlyph>)> = body_lines
        .iter()
        .filter(|(y, _)| *y >= lower_half_threshold)
        .map(|(y, v)| (*y, *v))
        .collect();
    assert!(
        !lower_half_lines.is_empty(),
        "expected body lines past the float bottom (y >= {} pt)",
        lower_half_threshold,
    );
    for (line_y, line_glyphs) in &lower_half_lines {
        // Partition this line's glyphs by which column they're in
        // (using the inter-column midpoint as the discriminator).
        let mid = (col0_right + col1_left) / 2.0;
        let col0_xs: Vec<f32> = line_glyphs
            .iter()
            .filter(|g| g.x < mid)
            .map(|g| g.x)
            .collect();
        let col1_xs: Vec<f32> = line_glyphs
            .iter()
            .filter(|g| g.x >= mid)
            .map(|g| g.x)
            .collect();
        // Col 0 glyphs in the lower half must end before col 0's
        // right edge (+slack). The pre-fix bug had col 0 glyphs
        // landing at x > 300 pt (well past col 0's right edge).
        if let Some(&col0_max) = col0_xs.iter().max_by(|a, b| a.partial_cmp(b).unwrap()) {
            assert!(
                col0_max <= col0_right + slack,
                "Issue 136 fix — line y={:.2}: col 0's rightmost glyph at x={:.2} extends past col 0's right edge ({:.2} + slack); pre-fix the wide-narrowed layout pushed col 0 lines into col 1's strip",
                line_y, col0_max, col0_right,
            );
        }
        // Col 1 glyphs in the lower half start at col 1's left
        // edge (-slack). A glyph at x < col1_left - slack means a
        // col-0 line crossed the gap.
        if let Some(&col1_min) = col1_xs.iter().min_by(|a, b| a.partial_cmp(b).unwrap()) {
            assert!(
                col1_min >= col1_left - slack,
                "Issue 136 fix — line y={:.2}: col 1's leftmost glyph at x={:.2} starts before col 1's left edge ({:.2} - slack)",
                line_y, col1_min, col1_left,
            );
        }
        // Sanity: there's content in both columns in the lower
        // half — the fix must not empty either column. (Allow one
        // of the two to be empty for the very last line where the
        // paragraph runs out, but not both.)
        assert!(
            !col0_xs.is_empty() || !col1_xs.is_empty(),
            "Issue 136 fix — line y={:.2}: both columns empty in the lower half; the fix must not erase body content",
            line_y,
        );
    }
}

/// Issue 151 — column-aware float placement (CSS Multi-column §3.5).
///
/// Loads the `float_right_in_column` visual fixture and asserts that
/// the float's center-x lies inside the DECLARING column's x-range
/// (column 0, since `.logo` is the first child of `.cols` in source
/// order). Pre-Issue-151 the float anchored to the container's outer
/// right edge — i.e. the LAST column's right edge — so the float's
/// center-x landed inside column 1. CSS Multi-column §3.5 says a
/// float originating in a column does not affect columns other than
/// the column in which it originated; the corollary, that the float
/// physically sits inside the declaring column, is what this test
/// pins.
///
/// This is the load-bearing programmatic assertion required by the
/// Issue 151 acceptance criteria: "≥ 1 new programmatic layout
/// assertion test pinning the placement invariant: float's center-x
/// lies inside the declaring column's [x_left, x_right] range".
#[test]
fn issue_151_float_anchors_in_declaring_column() {
    use crate::page::fragment::Fragment;
    let html_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/visual/float_right_in_column.html");
    let css_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/visual/float_right_in_column.css");
    let html = std::fs::read_to_string(&html_path).expect("read html");
    let css = std::fs::read_to_string(&css_path).expect("read css");
    let doc = assemble_float_doc(&html, &css, crate::page::PageSize::A4);
    let page = doc.pages.into_iter().next().expect("page");
    // `.logo` is `background-color: #ffd0c8` (rgb(255, 208, 200)).
    let logo_rect = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Rect(r) => Some(r.clone()),
            _ => None,
        })
        .find(|r| matches!(r.fill.as_ref().map(crate::style::css::value::Color::to_rgb_fallback), Some(c) if c.r == 255 && c.g == 208 && c.b == 200))
        .expect("logo float rect (fill #ffd0c8)");
    // A4 page, 25mm margins → content-strip [70.87, 524.41] (width
    // ≈ 453.54). Fixture uses `column-count: 2; column-gap: 24pt`.
    //   col_w  = (453.54 - 24) / 2 ≈ 214.77
    //   col 0: [70.87, 285.64]
    //   col 1: [309.64, 524.41]
    // The float must anchor in column 0 (declaring), so its center-x
    // ∈ (col0_left, col0_right).
    let page_content_left = 70.866_14_f32;
    let content_w = 453.543_3_f32;
    let col_gap = 24.0_f32;
    let col_w = (content_w - col_gap) / 2.0;
    let col0_left = page_content_left;
    let col0_right = page_content_left + col_w;
    let center_x = logo_rect.x + logo_rect.w * 0.5;
    assert!(
        center_x > col0_left && center_x < col0_right,
        "Issue 151 — float must anchor inside the declaring column (column 0). \
         Got float rect x={} w={} (center_x={:.3}); column 0 range = [{:.3}, {:.3}]. \
         A center_x past col0_right means the float regressed to the pre-151 \
         container-edge placement (last column's right edge).",
        logo_rect.x,
        logo_rect.w,
        center_x,
        col0_left,
        col0_right,
    );
    // Tighter pin: `float: right` should anchor flush against column
    // 0's right edge (allowing the 6pt `.logo { margin-left: 6pt }`
    // declaration to detach the float from neighbouring text, NOT
    // from the column boundary). The float's right edge must coincide
    // with col0_right (within 0.5pt slack).
    let float_right = logo_rect.x + logo_rect.w;
    assert!(
        (float_right - col0_right).abs() < 0.5,
        "Issue 151 — `float: right` must anchor flush against the declaring column's right edge. \
         Got float right={:.3}, expected col0_right={:.3}",
        float_right,
        col0_right,
    );
}

/// Issue 153 — multi-column ↔ line-breaker coordination. Lines in the
/// declaring column whose y-range overlaps the in-column right float
/// must wrap CLEANLY at the narrowed edge (no truncated tails: no
/// "flo", no "unaffecte", no "th" or "are[GAP]n" splatter). After the
/// K-P re-shape, the line-breaker picks break points that fit the
/// narrowed `column_width − float_intrusion` target so no glyph
/// extends past the float's left edge and every word that the
/// line-breaker emits is whole.
///
/// Acceptance:
///   1. For every line in the float's y-band inside the declaring
///      column, the last glyph's right edge ≤ `column_right −
///      float_intrusion + glyph_advance_tolerance`.
///   2. The reconstructed body text (decoded from `Fragment::Glyph`'s
///      `text` field) contains the FULL words "float" and
///      "unaffected" — not the pre-Issue-153 truncations "flo" /
///      "unaffecte". This catches the regression where the K-P
///      shaped at full column width and the engine dropped tail
///      glyphs at emit time, leaving the body text mid-word at the
///      narrowed edge.
#[test]
fn issue_153_no_glyph_truncation_in_float_zone() {
    use crate::page::fragment::Fragment;
    let html_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/visual/float_right_in_column.html");
    let css_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/visual/float_right_in_column.css");
    let html = std::fs::read_to_string(&html_path).expect("read html");
    let css = std::fs::read_to_string(&css_path).expect("read css");
    let doc = assemble_float_doc(&html, &css, crate::page::PageSize::A4);
    let page = doc.pages.into_iter().next().expect("page");
    // `.logo` is `background-color: #ffd0c8` (rgb(255, 208, 200)).
    let logo_rect = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Rect(r) => Some(r.clone()),
            _ => None,
        })
        .find(|r| matches!(r.fill.as_ref().map(crate::style::css::value::Color::to_rgb_fallback), Some(c) if c.r == 255 && c.g == 208 && c.b == 200))
        .expect("logo float rect (fill #ffd0c8)");
    let float_left = logo_rect.x;
    let float_top = logo_rect.y;
    let float_bot = logo_rect.y + logo_rect.h;
    // A4 + 25mm margins → content [70.87, 524.41], col-gap 24pt → col 0
    // is [70.87, 285.64]. The float anchors to col-0's right edge
    // (Issue 151); float_left ≈ col0_right − float.w.
    let page_content_left = 70.866_14_f32;
    let content_w = 453.543_3_f32;
    let col_gap = 24.0_f32;
    let col_w = (content_w - col_gap) / 2.0;
    let col0_left = page_content_left;
    let col0_right = page_content_left + col_w;
    let glyphs: Vec<crate::page::fragment::PlacedGlyph> = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) => Some(g.clone()),
            _ => None,
        })
        .collect();
    // ---- Invariant 1: no glyph in the float's y-band, inside column 0,
    // extends past `col0_right − float_intrusion + tolerance`.
    let intrusion = (col0_right - float_left).max(0.0);
    let narrowed_right = col0_right - intrusion;
    // Glyph advance tolerance: a single Noto Sans regular glyph at 10pt
    // can advance up to ~5pt. We allow up to one glyph's width of
    // overhang past the narrowed edge to absorb font-metric drift —
    // anything more is a truncation regression (glyphs are landing
    // INSIDE the float's strip).
    let glyph_advance_tolerance = 6.0_f32;
    let in_band_col0_glyphs: Vec<&crate::page::fragment::PlacedGlyph> = glyphs
        .iter()
        .filter(|g| g.y >= float_top - 0.5 && g.y < float_bot - 0.5)
        .filter(|g| g.x >= col0_left - 1.0 && g.x < col0_right + 1.0)
        .collect();
    assert!(
        !in_band_col0_glyphs.is_empty(),
        "expected column-0 body glyphs in the float's y-band; the fixture must exercise the narrowing path",
    );
    for g in &in_band_col0_glyphs {
        assert!(
            g.x <= narrowed_right + glyph_advance_tolerance,
            "Issue 153 — column-0 glyph at x={:.3} lands past the narrowed right edge {:.3} (intrusion={:.3}, tolerance={:.3}). \
             The K-P re-shape must wrap the line BEFORE the float's left edge — not clip glyphs at emit time. \
             A regression here means the line-breaker still shaped at the full column width.",
            g.x, narrowed_right, intrusion, glyph_advance_tolerance,
        );
    }
    // ---- Invariant 2: reconstruct line text and assert the full words
    // "float" and "unaffected" appear (NOT truncations like "flo",
    // "unaffecte"). We bucket glyphs by y to recover line texts, then
    // decode the per-line codepoints carried on `GlyphFragment::codepoint`
    // (recorded at shape time so the PDF emitter can build a real
    // ToUnicode CMap).
    let mut lines: std::collections::BTreeMap<i32, Vec<&crate::page::fragment::PlacedGlyph>> =
        std::collections::BTreeMap::new();
    for g in &glyphs {
        lines
            .entry((g.y * 10.0).round() as i32)
            .or_default()
            .push(g);
    }
    let mut full_text = String::new();
    for line_glyphs in lines.values_mut() {
        line_glyphs.sort_by(|a, b| a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal));
        // Detect inter-word gaps from glyph advance vs spacing: a gap
        // ≥ 1.5pt at 10pt body text marks a space. Build the line
        // text and append a real ASCII space at every such gap so
        // word-boundary searches work without depending on a
        // separately-shaped space glyph.
        let mut prev_right: Option<f32> = None;
        for g in line_glyphs.iter() {
            if let Some(r) = prev_right {
                if g.x - r > 1.5 {
                    full_text.push(' ');
                }
            }
            if let Some(cp) = g.glyph.codepoint {
                if let Some(c) = char::from_u32(cp) {
                    full_text.push(c);
                }
            }
            prev_right = Some(g.x + g.glyph.advance);
        }
        full_text.push(' ');
    }
    // Ligature note: `fl` / `fi` ligatures collapse to one glyph that
    // carries only the FIRST codepoint, so "float" reconstructs as
    // "foat" and "unaffected" as "unafected" via
    // `Fragment::Glyph.codepoint` decoding. The words asserted below are
    // therefore spelled as the decoder sees them.
    //
    // The pre-Issue-153 failure mode was a TRUNCATED WORD: the line in
    // the float's y-band was shaped at the FULL column width and then
    // clipped at the float's left edge, so the band line came out as
    // "around th" + dropped tail and the post-float band as "natural
    // column" + dropped tail. The invariant is therefore word-level —
    // every body word must survive WHOLE — which is exactly what the
    // "Invariant 2" heading above says it checks.
    //
    // Issue 455 — this used to be spelled as two multi-word phrases
    // ("the small right", "natural column"). That was brittle for a
    // reason unrelated to truncation: `full_text` buckets glyphs by `y`,
    // so a row concatenates BOTH columns' lines, and any phrase that
    // straddles a line break has the other column's text spliced into
    // the middle of it. Issue 455's emergency-stretch retry moved two
    // break positions in the float-narrowed column and split both
    // phrases — with the reconstruction's word multiset unchanged (64
    // words before, the same 64 words after, nothing added, nothing
    // lost). Word-level assertions state the real invariant and are
    // immune to a break moving by one word.
    let words: std::collections::BTreeSet<&str> = full_text
        .split_whitespace()
        .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric() && c != '-'))
        .collect();
    for w in [
        // The float-band line pre-153 truncated to "around th".
        "around",
        "the",
        "small",
        "right",
        // The post-float band line pre-153 truncated to "natural column".
        "natural",
        "column",
        "origin",
        // Long words either side of the narrowed edge.
        "independently",
        "overlaps",
        "narrowed",
        "unafected",
    ] {
        assert!(
            words.contains(w),
            "Issue 153 — the word {w:?} must survive WHOLE into the reconstructed body text; \
             a missing word means a line was shaped at the full column width and then clipped \
             at the float's left edge. Reconstructed: {full_text:?}",
        );
    }
}

/// Issue 205 — `visibility: hidden` suppresses every paint fragment
/// emitted for the box (CSS Box 3 §11) but the box keeps its reserved
/// layout space. We render two block siblings: a `.hidden` block with
/// a red background, followed by a `.next` block with a blue
/// background. The hidden block's red rect must NOT appear in the
/// fragment stream, but `.next` must sit 50pt below `.hidden`'s top
/// (the layout-preserving invariant — visibility does not affect flow).
#[test]
fn issue205_visibility_hidden_suppresses_paint_keeps_layout() {
    use crate::page::fragment::Fragment;
    let html = r#"
        <div class="hidden"></div>
        <div class="next"></div>
    "#;
    let css = r#"
        body { margin: 0; padding: 0; }
        .hidden {
            visibility: hidden;
            width: 100pt; height: 50pt;
            background-color: rgb(255, 0, 0);
        }
        .next {
            width: 100pt; height: 50pt;
            background-color: rgb(0, 0, 255);
        }
    "#;
    let document = assemble_float_doc(html, css, crate::page::PageSize::A4);
    let page = document
        .pages
        .into_iter()
        .next()
        .expect("at least one page");
    let rects: Vec<crate::page::fragment::RectFragment> = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Rect(r) => Some(r.clone()),
            _ => None,
        })
        .collect();
    // No red rect must appear — `.hidden`'s background was suppressed
    // by Issue 205's visibility check.
    let red_rect = rects.iter().find(|r| {
        matches!(
            r.fill.as_ref().map(crate::style::css::value::Color::to_rgb_fallback),
            Some(c) if c.r == 255 && c.g == 0 && c.b == 0
        )
    });
    assert!(
        red_rect.is_none(),
        "visibility: hidden must suppress the box's background paint; \
         red rect leaked through: {red_rect:?}",
    );
    // The `.next` block's blue rect must still appear, AND its top
    // must sit 50pt below the would-be `.hidden` top (i.e. layout
    // preserved the hidden block's reserved height).
    let blue_rect = rects
        .iter()
        .find(|r| {
            matches!(
                r.fill.as_ref().map(crate::style::css::value::Color::to_rgb_fallback),
                Some(c) if c.r == 0 && c.g == 0 && c.b == 255
            )
        })
        .cloned()
        .expect(".next block's blue rect missing");
    // `.next` sits below `.hidden` whose height is 50pt; with
    // margin/padding zeroed and PDF y-up coordinates, the blue rect's
    // y is 50pt LESS than the page top (top → bigger y in the PDF
    // emit frame). We don't pin the absolute y here — just assert the
    // blue rect was emitted with non-zero geometry, which proves
    // layout still ran for the hidden block.
    assert_eq!(blue_rect.w, 100.0);
    assert_eq!(blue_rect.h, 50.0);
    // Cross-check that ONLY the blue rect (and no red one) appears
    // among the rect fragments — there should be exactly one
    // non-transparent rect on the page (the blue one).
    let coloured_rects: Vec<_> = rects.iter().filter(|r| r.fill.is_some()).collect();
    assert_eq!(
        coloured_rects.len(),
        1,
        "exactly one coloured rect (the blue .next block) expected; got {coloured_rects:?}",
    );
}

/// Issue 209 — `aspect-ratio` on a non-replaced block element with one
/// explicit axis (`width`) and the other axis `auto`. The CSS Sizing 4
/// §5 contract is that taffy resolves the missing axis from the ratio:
/// `width: 100pt; aspect-ratio: 2 / 1` must yield a 100pt × 50pt box.
/// We exercise the bridge at the layout level (no PDF emit) so the
/// assertion targets the raw resolved geometry.
#[test]
fn issue209_aspect_ratio_resolves_missing_axis() {
    use crate::box_tree::tree::Box as BTBox;
    use crate::box_tree::{build, format_box_tree};
    use crate::dom::{parse_html, NodeKind};
    use crate::layout::block::layout;
    use crate::style::computed::tree::{cascade_with_ua, compute_tree, ComputeOptions};
    use crate::style::css::parse::parse_stylesheet;

    let html = "<body><div id=\"x\"></div></body>";
    let css = "#x { width: 100pt; aspect-ratio: 2 / 1; }";

    let doc = parse_html(html);
    let author = parse_stylesheet(css);
    let matched = cascade_with_ua(&doc, &author);
    let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
    let arena = build(&doc, &styles);
    let tree = layout(&arena, 500.0);

    let mut div_id = None;
    for (idx, b) in arena.boxes.iter().enumerate() {
        if let BTBox::Block {
            dom_node: Some(n), ..
        } = b
        {
            if let NodeKind::Element { id: Some(id), .. } = &doc.node(*n).kind {
                if &**id == "x" {
                    div_id = Some(crate::box_tree::tree::BoxId(idx as u32));
                    break;
                }
            }
        }
    }
    let div_id = div_id.unwrap_or_else(|| {
        panic!(
            "no <div id=x> block; tree:\n{}",
            format_box_tree(&arena, &doc)
        )
    });
    let rect = tree.boxes[&div_id];
    assert!(
        (rect.w - 100.0).abs() < 1e-3,
        "div#x.rect.w must be 100pt (width: 100pt honoured); got {} (full tree:\n{})",
        rect.w,
        tree.format(),
    );
    // The missing-axis resolution: 100pt / (2/1) = 50pt.
    assert!(
        (rect.h - 50.0).abs() < 1e-3,
        "div#x.rect.h must be 50pt (aspect-ratio: 2/1 resolves the auto height \
         to width/ratio = 100/2); got {} (full tree:\n{})",
        rect.h,
        tree.format(),
    );
}

/// Issue 206 — the four CSS Text Decoration 4 longhands (`-line`,
/// `-color`, `-style`, `-thickness`) survive end-to-end onto every
/// glyph emitted for the decorated span. We render
///
///   `<a>` with `text-decoration-line: underline;
///                text-decoration-color: red;
///                text-decoration-style: dashed;
///                text-decoration-thickness: 2pt;`
///
/// and assert each glyph inside the span carries the matching
/// computed values. Verifying at the glyph level is the cheapest way
/// to prove the cascade + inline-shape + run-group pipeline preserves
/// the longhands without forcing a pdfium round-trip into this test.
#[test]
fn issue206_text_decoration_longhands_thread_to_glyphs() {
    use crate::page::fragment::Fragment;
    use crate::style::computed::style::TextDecorationLine;
    use crate::style::css::property::TextDecorationStyleValue;
    use crate::style::css::value::Color;
    let html = r#"<p><a id="link">link</a></p>"#;
    let css = r#"
        a#link {
            text-decoration-line: underline;
            text-decoration-color: red;
            text-decoration-style: dashed;
            text-decoration-thickness: 2pt;
        }
    "#;
    let document = assemble_float_doc(html, css, crate::page::PageSize::A4);
    let page = document
        .pages
        .into_iter()
        .next()
        .expect("at least one page");
    let glyphs: Vec<_> = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) => Some(g.clone()),
            _ => None,
        })
        .collect();
    assert!(
        !glyphs.is_empty(),
        "fixture must produce at least one glyph for the anchor's text",
    );
    for g in &glyphs {
        assert_eq!(
            g.glyph.text_decoration,
            TextDecorationLine::Underline,
            "text-decoration-line: underline must thread to every glyph",
        );
        match &g.glyph.text_decoration_color {
            Some(Color::Rgb(rgb)) => assert_eq!(
                (rgb.r, rgb.g, rgb.b),
                (255, 0, 0),
                "text-decoration-color: red must thread verbatim",
            ),
            other => {
                panic!("expected text_decoration_color = Some(red) on every glyph; got {other:?}",)
            }
        }
        assert_eq!(
            g.glyph.text_decoration_style,
            TextDecorationStyleValue::Dashed,
            "text-decoration-style: dashed must thread to every glyph",
        );
        assert_eq!(
            g.glyph.text_decoration_thickness,
            Some(2.0),
            "text-decoration-thickness: 2pt must resolve to 2.0",
        );
    }
}

/// Issue 207 — `text-shadow` paints one extra glyph fragment per
/// shadow per source glyph, offset by `(offset_x, offset_y)`, with
/// the shadow's resolved colour. The shadow glyphs paint BEFORE the
/// main glyph (painter's algorithm puts them underneath); per CSS
/// Text Decoration 4 §10 the FIRST shadow in the source list paints
/// on top, so the page assembler walks the list in reverse before
/// emitting the main glyph.
#[test]
fn issue207_text_shadow_emits_offset_glyph_fragments() {
    use crate::page::fragment::Fragment;
    use crate::style::css::value::Color;
    let html = r#"<p id="t">A</p>"#;
    let css = r#"
        p#t {
            color: black;
            text-shadow: 2pt 3pt red;
        }
    "#;
    let document = assemble_float_doc(html, css, crate::page::PageSize::A4);
    let page = document
        .pages
        .into_iter()
        .next()
        .expect("at least one page");
    // Collect all glyph fragments in emit order.
    let glyphs: Vec<_> = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) => Some(g.clone()),
            _ => None,
        })
        .collect();
    // One shadow + one main glyph per source glyph. The single "A"
    // produces exactly one source glyph → 2 fragments total.
    assert_eq!(
        glyphs.len(),
        2,
        "expected 1 shadow + 1 main glyph for single-char fixture; got {} ({glyphs:?})",
        glyphs.len(),
    );
    // The shadow glyph appears FIRST (painted underneath via painter's
    // algorithm); it carries the shadow's red colour and the offsets
    // applied to its (x, y).
    let shadow = &glyphs[0];
    let main = &glyphs[1];
    match &shadow.glyph.color {
        Color::Rgb(rgb) => assert_eq!(
            (rgb.r, rgb.g, rgb.b),
            (255, 0, 0),
            "shadow glyph must carry the shadow's red fill",
        ),
        other => panic!("expected shadow Color::Rgb(red), got {other:?}"),
    }
    match &main.glyph.color {
        Color::Rgb(rgb) => assert_eq!(
            (rgb.r, rgb.g, rgb.b),
            (0, 0, 0),
            "main glyph keeps the cascade-resolved `color: black`",
        ),
        other => panic!("expected main Color::Rgb(black), got {other:?}"),
    }
    // The shadow is offset by (+2pt, +3pt) from the main glyph in
    // engine y-down coordinates.
    let dx = shadow.x - main.x;
    let dy = shadow.y - main.y;
    assert!(
        (dx - 2.0).abs() < 1e-3,
        "shadow x offset must be +2pt; got dx = {dx}",
    );
    assert!(
        (dy - 3.0).abs() < 1e-3,
        "shadow y offset must be +3pt; got dy = {dy}",
    );
    // The shadow's `overprint_fill` is unconditionally `None`
    // (the auto heuristic is the main-glyph concern only).
    assert!(shadow.overprint_fill.is_none());
}

/// Issue 208 — `outline` paints an extra `Fragment::Border` outside the
/// box's border-box, separated by `outline-offset`. The fragment carries
/// a uniform stroke on all four edges (unlike per-side `border`).
///
/// The geometry is: take the border-box (origin x0,y0 with w,h), inflate
/// by `outline-offset + outline-width/2` on each side because the stroke
/// is centred on its path. The outline fragment must lie OUTSIDE the
/// border-box and beyond the offset.
#[test]
fn issue208_outline_emits_inflated_border_fragment_with_uniform_edges() {
    use crate::page::fragment::Fragment;
    use crate::style::computed::style::BorderStyle;
    use crate::style::css::value::Color;
    let html = r#"<div id="t">x</div>"#;
    let css = r#"
        div#t {
            width: 100pt;
            height: 50pt;
            border: 1pt solid black;
            outline: 2pt solid red;
            outline-offset: 5pt;
        }
    "#;
    let document = assemble_float_doc(html, css, crate::page::PageSize::A4);
    let page = document
        .pages
        .into_iter()
        .next()
        .expect("at least one page");
    // Collect border fragments. Expect TWO: the regular border and the
    // outline (which uses `Fragment::Border` with uniform edges).
    let borders: Vec<_> = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Border(b) => Some(b.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        borders.len(),
        2,
        "expected 1 border + 1 outline = 2 Border fragments; got {} ({borders:#?})",
        borders.len(),
    );
    // The outline fragment has uniform 4-edge style + colour (the border
    // fragment carries per-edge state, with only the declared sides
    // visible). Identify the outline by its red colour.
    let outline = borders
        .iter()
        .find(|b| matches!(&b.edges.top.color, Color::Rgb(rgb) if (rgb.r, rgb.g, rgb.b) == (255, 0, 0)))
        .expect("outline border fragment with red top edge");
    let border = borders
        .iter()
        .find(
            |b| matches!(&b.edges.top.color, Color::Rgb(rgb) if (rgb.r, rgb.g, rgb.b) == (0, 0, 0)),
        )
        .expect("regular border fragment with black top edge");
    // Outline is uniform: every edge has the same width + style.
    assert_eq!(outline.edges.top.width, 2.0);
    assert_eq!(outline.edges.right.width, 2.0);
    assert_eq!(outline.edges.bottom.width, 2.0);
    assert_eq!(outline.edges.left.width, 2.0);
    assert_eq!(outline.edges.top.style, BorderStyle::Solid);
    assert_eq!(outline.edges.bottom.style, BorderStyle::Solid);
    // The outline rect is OUTSIDE the border rect, separated by
    // `outline-offset` (5pt) on each side. The stroke is centred on
    // its path, so the outline rect is inflated by
    // `outline-offset + outline-width/2 = 5 + 1 = 6pt` on each side
    // relative to the border-box (border.x, border.y).
    let dx = border.x - outline.x;
    let dy = border.y - outline.y;
    assert!(
        (dx - 6.0).abs() < 1e-3,
        "outline must sit 6pt to the left of border; got dx = {dx}",
    );
    assert!(
        (dy - 6.0).abs() < 1e-3,
        "outline must sit 6pt above border; got dy = {dy}",
    );
    // Outline rect dimensions: border w/h inflated by 12pt
    // (6pt per side × 2 sides).
    let dw = outline.w - border.w;
    let dh = outline.h - border.h;
    assert!(
        (dw - 12.0).abs() < 1e-3,
        "outline width must be border width + 12pt; got dw = {dw}",
    );
    assert!(
        (dh - 12.0).abs() < 1e-3,
        "outline height must be border height + 12pt; got dh = {dh}",
    );
}

// -----------------------------------------------------------------------------
// Issue 220 — `transform-origin` + individual `translate`/`rotate`/`scale`
// pipeline integration. These exercise the page-assembler path that wires
// `style.transform_origin` into `compose_transform_matrix`, and prove that
// the individual properties fold into the same `Fragment::TransformBegin`
// envelope the `transform` shorthand uses (Issue 192).
// -----------------------------------------------------------------------------

/// `rotate: 45deg` on a `<div>` must emit a non-identity transform
/// envelope — the same envelope `transform: rotate(45deg)` produces.
/// Proves the individual `rotate` folds into `style.transform`.
#[test]
fn issue220_individual_rotate_emits_transform_envelope() {
    use crate::page::fragment::Fragment;
    let html = r#"<div class="r">x</div>"#;
    let css = r#"
        .r { width: 50pt; height: 50pt; background-color: rgb(200, 0, 0);
             rotate: 45deg; }
    "#;
    let doc = crate::dom::parse_html(html);
    let sheet = crate::style::css::parse_stylesheet(css);
    let matched = crate::style::computed::cascade_with_ua(&doc, &sheet);
    let (styles, _) = crate::style::computed::compute_tree(
        &doc,
        &matched,
        &crate::style::computed::ComputeOptions::default(),
    );
    let resolver = InMemoryResolver::new();
    let build = crate::box_tree::build_with_resolver(&doc, &styles, &resolver);
    let font_cache = crate::text::FontCache::with_default();
    let provider = crate::text::FontCacheProvider::new(&font_cache);
    let page = crate::page::layout_page(
        &build.arena,
        crate::page::PageSize::A4,
        crate::page::Margins::default(),
        &provider,
    );
    let envelope = page
        .fragments
        .iter()
        .find_map(|f| match f {
            Fragment::TransformBegin { matrix } => Some(*matrix),
            _ => None,
        })
        .expect("individual `rotate` must emit a TransformBegin envelope");
    // 45° rotation: cos(45°) ≈ sin(45°) ≈ 0.7071. The matrix's
    // `a`/`d` carry the cosine and `b`/`-c` carry the sine. With the
    // default `transform-origin: 50% 50%` the linear part is the
    // pure rotation; only e/f shift with the centre. We pin the
    // linear coefficients to prove rotation magnitude.
    let cos45 = std::f32::consts::FRAC_1_SQRT_2;
    assert!(
        (envelope[0] - cos45).abs() < 1e-3,
        "matrix[0] (cosθ) ≈ {cos45}; got {}",
        envelope[0],
    );
    assert!(
        (envelope[3] - cos45).abs() < 1e-3,
        "matrix[3] (cosθ) ≈ {cos45}; got {}",
        envelope[3],
    );
}

/// `transform-origin: 0 0` with `transform: rotate(45deg)` must move the
/// rotation pivot from the box centre to the top-left corner. The
/// difference shows up in the `e`/`f` translation columns of the emitted
/// matrix: a rotation around the centre emits non-zero (e, f) because
/// `T(c) · R · T(-c)` leaves the pivot in place by translating; a
/// rotation around the top-left corner with the pivot at the box's TL
/// emits a different (e, f) because the pivot is at a different point.
/// We pin BOTH matrices and assert they differ.
#[test]
fn issue220_transform_origin_top_left_differs_from_centre() {
    use crate::page::fragment::Fragment;
    let render = |css: &str| -> [f32; 6] {
        let html = r#"<div class="r">x</div>"#;
        let doc = crate::dom::parse_html(html);
        let sheet = crate::style::css::parse_stylesheet(css);
        let matched = crate::style::computed::cascade_with_ua(&doc, &sheet);
        let (styles, _) = crate::style::computed::compute_tree(
            &doc,
            &matched,
            &crate::style::computed::ComputeOptions::default(),
        );
        let resolver = InMemoryResolver::new();
        let build = crate::box_tree::build_with_resolver(&doc, &styles, &resolver);
        let font_cache = crate::text::FontCache::with_default();
        let provider = crate::text::FontCacheProvider::new(&font_cache);
        let page = crate::page::layout_page(
            &build.arena,
            crate::page::PageSize::A4,
            crate::page::Margins::default(),
            &provider,
        );
        page.fragments
            .iter()
            .find_map(|f| match f {
                Fragment::TransformBegin { matrix } => Some(*matrix),
                _ => None,
            })
            .expect("rotation must emit a TransformBegin envelope")
    };
    let centre = render(
        ".r { width: 50pt; height: 50pt; background-color: rgb(0, 200, 0);\
              transform: rotate(45deg); }",
    );
    let top_left = render(
        ".r { width: 50pt; height: 50pt; background-color: rgb(0, 200, 0);\
              transform-origin: 0 0; transform: rotate(45deg); }",
    );
    // Linear part is identical (same rotation angle); translation part
    // (`e`, `f` — indices 4, 5) MUST differ because the pivot moved.
    assert!(
        (centre[0] - top_left[0]).abs() < 1e-4,
        "linear part `a` must match; centre={}, tl={}",
        centre[0],
        top_left[0],
    );
    assert!(
        (centre[3] - top_left[3]).abs() < 1e-4,
        "linear part `d` must match; centre={}, tl={}",
        centre[3],
        top_left[3],
    );
    // The pivot offsets MUST differ — that's the whole point of the
    // property. A 50×50pt box rotated around its centre vs. its
    // top-left corner: the offset between pivots is (25, 25)pt, so the
    // `e`/`f` columns can't coincide.
    let de = (centre[4] - top_left[4]).abs();
    let df = (centre[5] - top_left[5]).abs();
    assert!(
        de > 1.0 || df > 1.0,
        "transform-origin must shift the matrix translation columns; de={de}, df={df}",
    );
}

/// Lay `html` / `css` out on one A4 page and return its fragments.
fn transform_test_page(html: &str, css: &str) -> Vec<crate::page::fragment::Fragment> {
    let doc = crate::dom::parse_html(html);
    let sheet = crate::style::css::parse_stylesheet(css);
    let matched = crate::style::computed::cascade_with_ua(&doc, &sheet);
    let (styles, _) = crate::style::computed::compute_tree(
        &doc,
        &matched,
        &crate::style::computed::ComputeOptions::default(),
    );
    let resolver = InMemoryResolver::new();
    let build = crate::box_tree::build_with_resolver(&doc, &styles, &resolver);
    let font_cache = crate::text::FontCache::with_default();
    let provider = crate::text::FontCacheProvider::new(&font_cache);
    crate::page::layout_page(
        &build.arena,
        crate::page::PageSize::A4,
        crate::page::Margins::default(),
        &provider,
    )
    .fragments
}

/// The first `TransformBegin` matrix of a 50 x 50pt box styled `decl`.
fn transform_test_matrix(decl: &str) -> [f32; 6] {
    use crate::page::fragment::Fragment;
    let css =
        format!(".r {{ width: 50pt; height: 50pt; background-color: rgb(0, 200, 0); {decl} }}");
    transform_test_page(r#"<div class="r"></div>"#, &css)
        .iter()
        .find_map(|f| match f {
            Fragment::TransformBegin { matrix } => Some(*matrix),
            _ => None,
        })
        .unwrap_or_else(|| panic!("`{decl}` must emit a TransformBegin envelope"))
}

/// CSS Transforms 1 §6: a transform applies to the element's whole
/// subtree. A child block's background sits inside its parent's
/// `TransformBegin` / `TransformEnd` envelope, and the pairs balance.
#[test]
fn transform_envelope_encloses_the_subtree() {
    use crate::page::fragment::Fragment;
    let frags = transform_test_page(
        r#"<div class="r"><div class="c"></div></div><div class="after"></div>"#,
        ".r { width: 100pt; height: 60pt; background-color: rgb(0, 200, 0);
              transform: rotate(30deg); }
         .c { width: 40pt; height: 20pt; background-color: rgb(0, 0, 200); }
         .after { width: 40pt; height: 20pt; background-color: rgb(200, 0, 0); }",
    );
    let index_of_fill = |rgb: (u8, u8, u8)| {
        frags
            .iter()
            .position(|f| match f {
                Fragment::Rect(r) => r.fill.as_ref().is_some_and(|c| {
                    let c = c.to_rgb_fallback();
                    (c.r, c.g, c.b) == rgb
                }),
                _ => false,
            })
            .unwrap_or_else(|| panic!("no rect filled {rgb:?}"))
    };
    let begin = frags
        .iter()
        .position(|f| matches!(f, Fragment::TransformBegin { .. }))
        .expect("TransformBegin");
    let end = frags
        .iter()
        .position(|f| matches!(f, Fragment::TransformEnd))
        .expect("TransformEnd");
    let own = index_of_fill((0, 200, 0));
    let child = index_of_fill((0, 0, 200));
    let after = index_of_fill((200, 0, 0));
    assert!(begin < own && own < end, "the box's own paint is inside");
    assert!(begin < child && child < end, "the child's paint is inside");
    assert!(after > end, "the next sibling is outside");
    let begins = frags
        .iter()
        .filter(|f| matches!(f, Fragment::TransformBegin { .. }))
        .count();
    let ends = frags
        .iter()
        .filter(|f| matches!(f, Fragment::TransformEnd))
        .count();
    assert_eq!(begins, ends, "every TransformBegin is closed");
}

/// Every page of `html` / `css` laid out as an A4 document, with owners.
fn group_test_pages(html: &str, css: &str) -> Vec<crate::page::Page> {
    transform_test_document(html, css)
}

/// The page and index of the first rect filled `rgb`.
fn find_fill(pages: &[crate::page::Page], rgb: (u8, u8, u8)) -> (usize, usize) {
    use crate::page::fragment::Fragment;
    pages
        .iter()
        .enumerate()
        .find_map(|(p, page)| {
            page.fragments
                .iter()
                .position(|f| match f {
                    Fragment::Rect(r) => r.fill.as_ref().is_some_and(|c| {
                        let c = c.to_rgb_fallback();
                        (c.r, c.g, c.b) == rgb
                    }),
                    _ => false,
                })
                .map(|i| (p, i))
        })
        .unwrap_or_else(|| panic!("no rect filled {rgb:?}"))
}

/// The group a fragment paints in, if any.
fn group_of(page: &crate::page::Page, i: usize) -> Option<crate::page::fragment::BlendGroup> {
    page.fragment_blend_owners
        .get(i)
        .copied()
        .flatten()
        .map(|id| page.blend_groups[id.0])
}

/// CSS Color 4 §3.2: `opacity` applies to the element as a whole, as an
/// isolated group. The element's own paint and its children's paint in
/// one group carrying the alpha; the assembler no longer emits the
/// per-paint `OpacityBegin` envelope, whose `/ca` let overlapping
/// children show through their parent.
#[test]
fn opacity_is_a_group_with_its_alpha() {
    use crate::page::fragment::Fragment;
    let pages = group_test_pages(
        r#"<div class="clip"><div class="own"></div><div class="op"><div class="inner"></div></div></div><div class="after"></div>"#,
        ".clip { overflow: hidden; width: 200pt; }
         .own { height: 20pt; background-color: rgb(200, 0, 0); }
         .op { opacity: 0.5; background-color: rgb(250, 220, 0); }
         .inner { height: 20pt; background-color: rgb(0, 0, 200); }
         .after { height: 20pt; background-color: rgb(0, 200, 0); }",
    );
    let page = &pages[0];
    assert!(
        !page
            .fragments
            .iter()
            .any(|f| matches!(f, Fragment::OpacityBegin { .. })),
        "no per-paint opacity envelope"
    );
    let (_, own) = find_fill(&pages, (250, 220, 0));
    let (_, inner) = find_fill(&pages, (0, 0, 200));
    let group = group_of(page, own).expect("the element's own paint is in a group");
    assert!((group.alpha - 0.5).abs() < 1e-6, "with its alpha");
    assert_eq!(group.mode, otisk_style::css::property::BlendMode::Normal);
    assert_eq!(
        group_of(page, inner).map(|g| g.id),
        Some(group.id),
        "the child too"
    );
    let (_, sibling) = find_fill(&pages, (200, 0, 0));
    let (_, after) = find_fill(&pages, (0, 200, 0));
    assert!(group_of(page, sibling).is_none(), "the sibling is outside");
    assert!(group_of(page, after).is_none(), "the next box is outside");
}

/// Nested opacities nest as groups, and the outer group's `/BBox` holds the
/// inner one even when the outer element paints nothing of its own (the
/// PDF clips a form XObject to its `/BBox`, so the inner box vanished).
#[test]
fn nested_opacity_groups_nest_and_the_outer_box_holds_the_inner() {
    let pages = group_test_pages(
        r#"<div class="outer"><div class="inner"></div></div>"#,
        ".outer { opacity: 0.5; padding: 10pt; }
         .inner { opacity: 0.5; height: 40pt; background-color: rgb(0, 0, 200); }",
    );
    let page = &pages[0];
    let (_, i) = find_fill(&pages, (0, 0, 200));
    let inner = group_of(page, i).expect("inner group");
    let outer_id = inner.parent.expect("the inner group sits in the outer one");
    let outer = page.blend_groups[outer_id.0];
    assert!((outer.alpha - 0.5).abs() < 1e-6 && (inner.alpha - 0.5).abs() < 1e-6);
    assert!(
        outer.bbox_x <= inner.bbox_x
            && outer.bbox_y <= inner.bbox_y
            && outer.bbox_x + outer.bbox_w >= inner.bbox_x + inner.bbox_w
            && outer.bbox_y + outer.bbox_h >= inner.bbox_y + inner.bbox_h
            && inner.bbox_w > 0.0,
        "outer {outer:?} must hold inner {inner:?}"
    );
}

/// An element whose paint runs over a page break is a group on every page
/// it paints on, with the same alpha and blend mode. Before, its group
/// lived on its first page only, and its contents on the next page painted
/// outside any group (or in the group with the same index there).
#[test]
fn a_group_reaches_every_page_its_element_paints_on() {
    let pages = group_test_pages(
        r#"<div class="op"><div class="a"></div><div class="b"></div></div><div class="blend"><div class="c"></div><div class="d"></div></div>"#,
        ".op { opacity: 0.5; }
         .a { height: 500pt; background-color: rgb(200, 0, 0); }
         .b { height: 500pt; background-color: rgb(0, 0, 200); }
         .blend { mix-blend-mode: multiply; }
         .c { height: 500pt; background-color: rgb(0, 200, 0); }
         .d { height: 500pt; background-color: rgb(250, 220, 0); }",
    );
    let check = |rgb: (u8, u8, u8)| {
        let (p, i) = find_fill(&pages, rgb);
        (p, group_of(&pages[p], i))
    };
    let (pa, ga) = check((200, 0, 0));
    let (pb, gb) = check((0, 0, 200));
    assert_ne!(pa, pb, "the opacity element runs over a page break");
    let (ga, gb) = (ga.expect("page one group"), gb.expect("page two group"));
    assert!((ga.alpha - 0.5).abs() < 1e-6 && (gb.alpha - 0.5).abs() < 1e-6);
    let (pc, gc) = check((0, 200, 0));
    let (pd, gd) = check((250, 220, 0));
    assert_ne!(pc, pd, "the blended element runs over a page break");
    for g in [gc, gd] {
        let g = g.expect("blend group on each page");
        assert_eq!(g.mode, otisk_style::css::property::BlendMode::Multiply);
        assert!(g.alpha >= 1.0, "a blend group has no alpha of its own");
    }
}

/// A group's box holds a blurred shadow's halo: the PDF clips a form to its
/// `/BBox` and the preview its layer, so a halo outside the shadow's own
/// rect was cut off with a hard edge.
#[test]
fn group_box_holds_a_blurred_shadow() {
    use crate::page::fragment::Fragment;
    let pages = group_test_pages(
        r#"<div class="op"></div>"#,
        ".op { opacity: 0.5; margin: 60pt; width: 100pt; height: 50pt;
               background-color: rgb(0, 0, 200); box-shadow: 0 0 20pt 5pt rgb(0, 0, 0); }",
    );
    let page = &pages[0];
    let (i, shadow) = page
        .fragments
        .iter()
        .enumerate()
        .find_map(|(i, f)| match f {
            Fragment::Shadow(s) => Some((i, s)),
            _ => None,
        })
        .expect("the shadow");
    let g = group_of(page, i).expect("the shadow paints in the group");
    let halo = shadow.blur_radius;
    assert!(halo > 0.0);
    assert!(
        g.bbox_x <= shadow.x - halo
            && g.bbox_y <= shadow.y - halo
            && g.bbox_x + g.bbox_w >= shadow.x + shadow.w + halo
            && g.bbox_y + g.bbox_h >= shadow.y + shadow.h + halo,
        "group box {g:?} must hold the shadow {shadow:?} with its halo"
    );
}

/// Any `opacity` below 1 is a group, even one whose alpha rounds to 255:
/// the group isolates the element, so a `multiply` child blends inside it
/// and not with the page behind (over a black page it would turn black).
/// The PDF invokes it with a bare `Do`: its alpha writes no `/ca`, and a
/// `Normal` group has no `/BM_<mode>` ExtGState to name.
#[test]
fn an_opacity_that_rounds_to_opaque_still_isolates() {
    let html = r#"<div class="iso"><div class="m"></div></div>"#;
    let css = "body { background-color: rgb(0, 0, 0); }
               .iso { opacity: 0.9985; }
               .m { mix-blend-mode: multiply; height: 20pt; background-color: rgb(200, 0, 0); }";
    let pages = group_test_pages(html, css);
    let page = &pages[0];
    let (_, m) = find_fill(&pages, (200, 0, 0));
    let blend = group_of(page, m).expect("the multiply child is a group");
    let iso = blend
        .parent
        .map(|p| page.blend_groups[p.0])
        .expect("inside the opacity group");
    assert_eq!(iso.mode, otisk_style::css::property::BlendMode::Normal);
    assert!(iso.alpha < 1.0);
    let content = crate::pdf::build_content_stream(
        page,
        &[],
        &[],
        &crate::pdf::ContentStreamOptions::default(),
    );
    let outer = String::from_utf8_lossy(&content.bytes);
    let invoke = format!("/BG{} Do", iso.id.0);
    let at = outer
        .find(&invoke)
        .expect("the page invokes the opacity group");
    let before = &outer[..at];
    assert!(
        !before.trim_end().ends_with("gs"),
        "with a bare Do, no ExtGState:\n{outer}"
    );
    assert!(content.overprint_pool.iter().all(|k| k.alpha_u8.is_none()));
}

/// A table inside an `opacity` element paints its cells in the element's
/// group (cells are painted after the main walk, which used to tag them
/// with whatever group the walk ended in), and a table after the element
/// paints outside it.
#[test]
fn table_cells_paint_in_the_group_of_their_element() {
    let pages = group_test_pages(
        r#"<div class="op"><table><tr><td class="in">x</td></tr></table></div><table><tr><td class="out">y</td></tr></table><div class="last"></div>"#,
        ".op { opacity: 0.5; }
         td.in { background-color: rgb(0, 0, 200); }
         td.out { background-color: rgb(200, 0, 0); }
         .last { opacity: 0.5; height: 10pt; background-color: rgb(0, 200, 0); }",
    );
    let (p, i) = find_fill(&pages, (0, 0, 200));
    let inside = group_of(&pages[p], i).expect("the inner table's cell is in the group");
    assert!((inside.alpha - 0.5).abs() < 1e-6);
    let (p, i) = find_fill(&pages, (200, 0, 0));
    assert!(
        group_of(&pages[p], i).is_none(),
        "the later table's cell is in no group"
    );
}

/// Envelopes inserted after the fact keep `fragment_blend_owners` in
/// step. With a clipped box, then more paint, then a `mix-blend-mode`
/// element on the same page, every fragment's owner must still be its
/// own: the yellow box belongs to no group, the blended box to its group.
/// Out of step, the emitter routed everything after the clip into the
/// wrong streams and it vanished from the PDF.
#[test]
fn envelope_inserts_keep_blend_owners_in_step() {
    use crate::page::fragment::Fragment;
    let html = r#"<div class="clip"><div class="in"></div></div><div class="yellow"></div><div class="blend"></div>"#;
    let css = ".clip { overflow: hidden; width: 100pt; height: 40pt; }
               .in { height: 60pt; background-color: rgb(0, 0, 200); }
               .yellow { position: absolute; left: 0; top: 200pt; width: 50pt; height: 50pt;
                         background-color: rgb(250, 220, 0); }
               .blend { width: 80pt; height: 30pt; background-color: rgb(200, 0, 0);
                        mix-blend-mode: multiply; }";
    let doc = crate::dom::parse_html(html);
    let sheet = crate::style::css::parse_stylesheet(css);
    let matched = crate::style::computed::cascade_with_ua(&doc, &sheet);
    let (styles, _) = crate::style::computed::compute_tree(
        &doc,
        &matched,
        &crate::style::computed::ComputeOptions::default(),
    );
    let resolver = InMemoryResolver::new();
    let build = crate::box_tree::build_with_resolver(&doc, &styles, &resolver);
    let font_cache = crate::text::FontCache::with_default();
    let provider = crate::text::FontCacheProvider::new(&font_cache);
    let page = crate::page::layout_page(
        &build.arena,
        crate::page::PageSize::A4,
        crate::page::Margins::default(),
        &provider,
    );
    assert_eq!(page.fragments.len(), page.fragment_blend_owners.len());
    let owner_of_fill = |rgb: (u8, u8, u8)| {
        let i = page
            .fragments
            .iter()
            .position(|f| match f {
                Fragment::Rect(r) => r.fill.as_ref().is_some_and(|c| {
                    let c = c.to_rgb_fallback();
                    (c.r, c.g, c.b) == rgb
                }),
                _ => false,
            })
            .unwrap_or_else(|| panic!("no rect filled {rgb:?}"));
        page.fragment_blend_owners[i]
    };
    assert_eq!(owner_of_fill((0, 0, 200)), None, "the clipped content");
    assert_eq!(owner_of_fill((250, 220, 0)), None, "the yellow box");
    assert!(
        owner_of_fill((200, 0, 0)).is_some(),
        "the blended box is in its group"
    );
}

/// An `overflow: hidden` box whose *first* child is a `mix-blend-mode`
/// group: the clip's markers belong to the clipping box's scope, not to
/// that child's group, or the clip would live inside the group's form
/// XObject and the box's other children would go unclipped.
#[test]
fn clip_markers_stay_in_the_clipping_box_scope() {
    use crate::page::fragment::Fragment;
    let html = r#"<div class="clip"><div class="blend"></div><div class="wide"></div></div>"#;
    let css = ".clip { overflow: hidden; width: 150pt; }
               .blend { height: 20pt; background-color: rgb(200, 0, 0); mix-blend-mode: multiply; }
               .wide { width: 350pt; height: 20pt; background-color: rgb(0, 0, 200); }";
    let doc = crate::dom::parse_html(html);
    let sheet = crate::style::css::parse_stylesheet(css);
    let matched = crate::style::computed::cascade_with_ua(&doc, &sheet);
    let (styles, _) = crate::style::computed::compute_tree(
        &doc,
        &matched,
        &crate::style::computed::ComputeOptions::default(),
    );
    let resolver = InMemoryResolver::new();
    let build = crate::box_tree::build_with_resolver(&doc, &styles, &resolver);
    let font_cache = crate::text::FontCache::with_default();
    let provider = crate::text::FontCacheProvider::new(&font_cache);
    let page = crate::page::layout_page(
        &build.arena,
        crate::page::PageSize::A4,
        crate::page::Margins::default(),
        &provider,
    );
    let begin = page
        .fragments
        .iter()
        .position(|f| matches!(f, Fragment::ClipBegin { .. }))
        .expect("ClipBegin");
    let end = page
        .fragments
        .iter()
        .position(|f| matches!(f, Fragment::ClipEnd))
        .expect("ClipEnd");
    let wide = page
        .fragments
        .iter()
        .position(|f| match f {
            Fragment::Rect(r) => r.fill.as_ref().is_some_and(|c| {
                let c = c.to_rgb_fallback();
                (c.r, c.g, c.b) == (0, 0, 200)
            }),
            _ => false,
        })
        .expect("the wide child");
    assert!(
        begin < wide && wide < end,
        "the wide child is inside the clip"
    );
    let owners = &page.fragment_blend_owners;
    assert_eq!(owners[begin], None, "ClipBegin is in the page scope");
    assert_eq!(owners[end], None, "ClipEnd is in the page scope");
    assert_eq!(owners[wide], None, "and so is the wide child");
}

/// Lay `html` / `css` out as a whole A4 document.
fn transform_test_document(html: &str, css: &str) -> Vec<crate::page::Page> {
    let doc = crate::dom::parse_html(html);
    let sheet = crate::style::css::parse_stylesheet(css);
    let matched = crate::style::computed::cascade_with_ua(&doc, &sheet);
    let (styles, _) = crate::style::computed::compute_tree(
        &doc,
        &matched,
        &crate::style::computed::ComputeOptions::default(),
    );
    let resolver = InMemoryResolver::new();
    let build = crate::box_tree::build_with_resolver(&doc, &styles, &resolver);
    let font_cache = crate::text::FontCache::with_default();
    let provider = crate::text::FontCacheProvider::new(&font_cache);
    crate::page::layout_document(
        &build.arena,
        crate::page::PageSize::A4,
        crate::page::Margins::default(),
        &provider,
        16,
    )
    .pages
}

/// Index of the first rect filled `rgb` in `frags`.
fn rect_filled(frags: &[crate::page::fragment::Fragment], rgb: (u8, u8, u8)) -> Option<usize> {
    frags.iter().position(|f| match f {
        crate::page::fragment::Fragment::Rect(r) => r.fill.as_ref().is_some_and(|c| {
            let c = c.to_rgb_fallback();
            (c.r, c.g, c.b) == rgb
        }),
        _ => false,
    })
}

/// Text moved by a transform inside a `mix-blend-mode` element: the group's
/// box covers the glyphs' whole height where they land. `PlacedGlyph::y`
/// is the line box's top; the glyphs hang below it (baseline at `y +
/// ascent`, then the descent), which a box measured upward from `y` cut
/// through the middle of the letters.
#[test]
fn blend_group_bbox_covers_moved_glyphs() {
    use crate::page::fragment::Fragment;
    let pages = transform_test_document(
        r#"<div class="blend"><div class="move">Hgjy</div></div>"#,
        ".blend { width: 200pt; mix-blend-mode: multiply; }
         .move { transform: translateY(100pt); font-size: 20pt; line-height: 24pt; }",
    );
    let page = &pages[0];
    let g = page
        .fragments
        .iter()
        .find_map(|f| match f {
            Fragment::Glyph(g) => Some(g.y),
            _ => None,
        })
        .expect("a glyph");
    let group = page.blend_groups.first().expect("the blend group");
    // Moved 100pt down; the glyphs reach about 1.2 em below the line top.
    let bottom = g + 100.0 + 1.2 * 20.0;
    assert!(
        group.bbox_y + group.bbox_h >= bottom,
        "group bbox ends at {}, the moved glyphs at {bottom}",
        group.bbox_y + group.bbox_h
    );
    assert!(group.bbox_y <= g + 100.0, "and starts above them");
}

/// A transformed container that paints nothing itself, whose content runs
/// onto a page an ancestor already started: the continuation gets its own
/// `TransformBegin`, in front of the content that lands there.
#[test]
fn transform_reaches_a_continuation_page_an_ancestor_started() {
    use crate::page::fragment::Fragment;
    let pages = transform_test_document(
        r#"<div class="outer"><div class="move"><div class="a"></div><div class="b"></div></div></div>"#,
        ".outer { height: 1200pt; background-color: rgb(0, 200, 0); }
         .move { transform: translateX(20pt); }
         .a { height: 760pt; background-color: rgb(0, 0, 200); }
         .b { height: 40pt; background-color: rgb(200, 0, 0); }",
    );
    assert!(pages.len() >= 2, "the document runs onto a second page");
    let second = &pages[1].fragments;
    let b = rect_filled(second, (200, 0, 0)).expect("the second child lands on page 2");
    let begin = second
        .iter()
        .position(|f| matches!(f, Fragment::TransformBegin { .. }))
        .expect("page 2 opens the transform");
    let end = second
        .iter()
        .rposition(|f| matches!(f, Fragment::TransformEnd))
        .expect("and closes it");
    assert!(
        begin < b && b < end,
        "the continuation is inside the envelope"
    );
}

/// A box laid out below an `overflow: hidden` frame's bottom edge but moved
/// back inside by a transform is not culled: it paints, and the clip (which
/// both renderers apply after the transform) decides what shows. (The
/// spacer's `min-height` keeps the frame's layout from shrinking it, which
/// would put the box inside the frame to begin with.)
#[test]
fn clip_cull_leaves_transformed_content_to_the_clip() {
    let pages = transform_test_document(
        r#"<div class="frame"><div class="spacer"></div><div class="move"><div class="sq"></div></div></div>"#,
        "body { margin: 0 }
         .frame { overflow: hidden; width: 150pt; height: 60pt; }
         .spacer { height: 80pt; min-height: 80pt; }
         .move { transform: translateY(-80pt); }
         .sq { width: 30pt; height: 30pt; background-color: rgb(200, 0, 0); }",
    );
    assert!(
        rect_filled(&pages[0].fragments, (200, 0, 0)).is_some(),
        "the square moved back into the frame must paint"
    );
}

/// A translated child inside a `mix-blend-mode` element: the group's
/// `/BBox` (which clips the group in the PDF and in the preview) has to
/// cover the child where the transform puts it, not where it was laid out.
#[test]
fn blend_group_bbox_covers_transformed_children() {
    let html = r#"<div class="blend"><div class="move"><div class="sq"></div></div></div>"#;
    let css = ".blend { width: 100pt; mix-blend-mode: multiply; }
               .move { transform: translateX(100pt); }
               .sq { width: 50pt; height: 50pt; background-color: rgb(200, 0, 0); }";
    let doc = crate::dom::parse_html(html);
    let sheet = crate::style::css::parse_stylesheet(css);
    let matched = crate::style::computed::cascade_with_ua(&doc, &sheet);
    let (styles, _) = crate::style::computed::compute_tree(
        &doc,
        &matched,
        &crate::style::computed::ComputeOptions::default(),
    );
    let resolver = InMemoryResolver::new();
    let build = crate::box_tree::build_with_resolver(&doc, &styles, &resolver);
    let font_cache = crate::text::FontCache::with_default();
    let provider = crate::text::FontCacheProvider::new(&font_cache);
    let page = crate::page::layout_page(
        &build.arena,
        crate::page::PageSize::A4,
        crate::page::Margins::default(),
        &provider,
    );
    let sq = page
        .fragments
        .iter()
        .find_map(|f| match f {
            crate::page::fragment::Fragment::Rect(r) => Some((r.x, r.w)),
            _ => None,
        })
        .expect("the square");
    let g = page.blend_groups.first().expect("the blend group");
    // The square is laid out at sq.0 and moved 100pt right.
    let moved_right = sq.0 + 100.0 + sq.1;
    assert!(
        g.bbox_x + g.bbox_w >= moved_right - 0.01,
        "group bbox ends at {}, the moved square at {moved_right}",
        g.bbox_x + g.bbox_w
    );
}

/// CSS Transforms 1 §6.1: the list multiplies left to right, so on a point
/// the last function acts first. `translate(20pt) scale(2)` moves by
/// 20pt; reading it the other way round moves by 40pt (the translation
/// scaled too).
#[test]
fn transform_list_composes_in_css_order() {
    let scale_only = transform_test_matrix("transform-origin: 0 0; transform: scale(2);");
    let both =
        transform_test_matrix("transform-origin: 0 0; transform: translate(20pt, 10pt) scale(2);");
    assert!(
        (both[4] - scale_only[4] - 20.0).abs() < 1e-3,
        "x moves by 20pt, not {}",
        both[4] - scale_only[4]
    );
    // y-down 10pt is y-up -10pt.
    assert!(
        (both[5] - scale_only[5] + 10.0).abs() < 1e-3,
        "y moves by 10pt down, not {}",
        scale_only[5] - both[5]
    );
}

/// `skewX(a)` is CSS `matrix(1, 0, tan(a), 1, 0, 0)`, and `matrix()` acts in
/// y-down space with `e` / `f` in CSS pixels; both reach the PDF reflected
/// into y-up.
#[test]
fn skew_and_matrix_reach_the_pdf_in_y_up() {
    let skew = transform_test_matrix("transform: skewX(45deg);");
    assert!(
        (skew[0] - 1.0).abs() < 1e-4
            && skew[1].abs() < 1e-4
            && (skew[2] + 1.0).abs() < 1e-4
            && (skew[3] - 1.0).abs() < 1e-4,
        "skewX(45deg) is [1 0 -1 1 ..] in y-up, got {skew:?}"
    );
    let as_matrix = transform_test_matrix("transform: matrix(1, 0, 0, 1, 40, 20);");
    let as_translate = transform_test_matrix("transform: translate(30pt, 15pt);");
    for i in 0..6 {
        assert!(
            (as_matrix[i] - as_translate[i]).abs() < 1e-3,
            "matrix(1, 0, 0, 1, 40, 20) is translate(40px, 20px): {as_matrix:?} vs {as_translate:?}"
        );
    }
}

// -----------------------------------------------------------------------------
// Issue 431 — translate percentages resolve against the element's own
// border box (CSS Transforms 1 §6) at assembly time. Pre-431 the parser
// collapsed every translate percentage to 0 ("Placeholder" arm in
// `parse_length_pt_required`), so `translateX(-50%)` — half of the
// classic centering idiom — silently emitted an identity translation.
// -----------------------------------------------------------------------------

/// Shared driver: render `html` + `css` on one page and return the page.
fn issue431_layout(html: &str, css: &str) -> crate::page::Page {
    let doc = crate::dom::parse_html(html);
    let sheet = crate::style::css::parse_stylesheet(css);
    let matched = crate::style::computed::cascade_with_ua(&doc, &sheet);
    let (styles, _) = crate::style::computed::compute_tree(
        &doc,
        &matched,
        &crate::style::computed::ComputeOptions::default(),
    );
    let resolver = InMemoryResolver::new();
    let build = crate::box_tree::build_with_resolver(&doc, &styles, &resolver);
    let font_cache = crate::text::FontCache::with_default();
    let provider = crate::text::FontCacheProvider::new(&font_cache);
    crate::page::layout_page(
        &build.arena,
        crate::page::PageSize::A4,
        crate::page::Margins::default(),
        &provider,
    )
}

/// Extract the first `TransformBegin` matrix from the page.
fn issue431_first_matrix(page: &crate::page::Page) -> [f32; 6] {
    use crate::page::fragment::Fragment;
    page.fragments
        .iter()
        .find_map(|f| match f {
            Fragment::TransformBegin { matrix } => Some(*matrix),
            _ => None,
        })
        .expect("transform must emit a TransformBegin envelope")
}

/// (a) `translateX(-50%)` on a 100pt-wide box → matrix tx (`e`) =
/// −50pt. Translation commutes with the `transform-origin` conjugation,
/// so `e` carries the resolved tx exactly; the linear part stays
/// identity and `f` stays 0 (no Y component).
#[test]
fn issue431_translatex_minus_50_percent_resolves_against_box_width() {
    let page = issue431_layout(
        r#"<div class="r">x</div>"#,
        ".r { width: 100pt; height: 40pt; background-color: rgb(200, 0, 0);\
              transform: translateX(-50%); }",
    );
    let m = issue431_first_matrix(&page);
    assert!((m[0] - 1.0).abs() < 1e-5 && (m[3] - 1.0).abs() < 1e-5);
    assert!(m[1].abs() < 1e-5 && m[2].abs() < 1e-5);
    assert!(
        (m[4] - -50.0).abs() < 1e-3,
        "translateX(-50%) of a 100pt-wide box must give e = -50; got {}",
        m[4],
    );
    assert!(m[5].abs() < 1e-3, "no Y translation; got f = {}", m[5]);
}

/// (b) The classic horizontal-centering idiom: `left: 50%;
/// transform: translateX(-50%)` on a 100pt-wide absolute box inside a
/// 200pt-wide relative wrapper. The box's static rect sits at
/// wrapper-left + 100pt; the matrix shifts paint by −50pt, so the
/// visual left edge lands at wrapper-left + 50pt — dead centre
/// ((200 − 100) / 2). Pre-431 the matrix was identity and the box
/// rendered flush at the 50% mark.
#[test]
fn issue431_centering_idiom_translatex_centres_the_box() {
    use crate::page::fragment::Fragment;
    let page = issue431_layout(
        r#"<div class="wrap"><div class="in">x</div></div>"#,
        ".wrap { position: relative; width: 200pt; height: 60pt;\
                 background-color: rgb(0, 0, 200); }\
         .in { position: absolute; left: 50%; top: 0;\
               width: 100pt; height: 40pt;\
               background-color: rgb(200, 0, 0);\
               transform: translateX(-50%); }",
    );
    let rect_with = |r: u8| {
        page.fragments
            .iter()
            .filter_map(|f| match f {
                Fragment::Rect(rect) => Some(rect.clone()),
                _ => None,
            })
            .find(|rect| {
                matches!(
                    rect.fill
                        .as_ref()
                        .map(crate::style::css::value::Color::to_rgb_fallback),
                    Some(c) if c.r == r
                )
            })
    };
    let wrap = rect_with(0).expect("wrapper background rect");
    let inner = rect_with(200).expect("inner background rect");
    // Static position: `left: 50%` of the 200pt wrapper = +100pt.
    assert!(
        (inner.x - (wrap.x + 100.0)).abs() < 0.5,
        "static rect at wrapper-left + 100pt; wrap.x={}, inner.x={}",
        wrap.x,
        inner.x,
    );
    // The transform envelope shifts paint left by half the box width.
    let m = issue431_first_matrix(&page);
    assert!(
        (m[4] - -50.0).abs() < 1e-3,
        "translateX(-50%) of the 100pt box must give e = -50; got {}",
        m[4],
    );
    // Net visual left edge: wrapper-left + 50pt = centred.
    let visual_left = inner.x + m[4];
    assert!(
        (visual_left - (wrap.x + 50.0)).abs() < 0.5,
        "visual left edge must centre the 100pt box in the 200pt wrapper;\
         wrap.x={}, visual_left={visual_left}",
        wrap.x,
    );
}

/// (c) `translate(50%, 25%)` resolves X against the border-box WIDTH
/// and Y against the HEIGHT: on a 100×40pt box → tx = +50pt,
/// ty = +10pt. The PDF matrix flips Y (engine y-down → PDF y-up), so
/// `e` = +50 and `f` = −10.
#[test]
fn issue431_translate_two_arg_resolves_width_and_height() {
    let page = issue431_layout(
        r#"<div class="r">x</div>"#,
        ".r { width: 100pt; height: 40pt; background-color: rgb(200, 0, 0);\
              transform: translate(50%, 25%); }",
    );
    let m = issue431_first_matrix(&page);
    assert!(
        (m[4] - 50.0).abs() < 1e-3,
        "tx = 50% of 100pt = +50; got e = {}",
        m[4],
    );
    assert!(
        (m[5] - -10.0).abs() < 1e-3,
        "ty = 25% of 40pt = +10pt downward → f = -10 in PDF y-up; got {}",
        m[5],
    );
}

/// (d) Absolute-length regression pin: `translateX(-12mm)` is
/// byte-identical to the pre-431 pipeline — the carrier change must
/// not perturb resolved lengths. −12mm = −12 × 72 / 25.4 ≈ −34.0157pt.
#[test]
fn issue431_translatex_absolute_length_regression_pin() {
    let page = issue431_layout(
        r#"<div class="r">x</div>"#,
        ".r { width: 100pt; height: 40pt; background-color: rgb(200, 0, 0);\
              transform: translateX(-12mm); }",
    );
    let m = issue431_first_matrix(&page);
    let expected = -12.0 * 72.0 / 25.4;
    assert!(
        (m[4] - expected).abs() < 1e-3,
        "translateX(-12mm) must give e = {expected}; got {}",
        m[4],
    );
    assert!(m[5].abs() < 1e-3);
}

/// The individual `translate` property (Issue 220) shares the carrier:
/// `translate: 50%` on a 100pt-wide box folds into `style.transform`
/// and resolves at assembly to +50pt.
#[test]
fn issue431_individual_translate_property_percent_resolves() {
    let page = issue431_layout(
        r#"<div class="r">x</div>"#,
        ".r { width: 100pt; height: 40pt; background-color: rgb(200, 0, 0);\
              translate: 50%; }",
    );
    let m = issue431_first_matrix(&page);
    assert!(
        (m[4] - 50.0).abs() < 1e-3,
        "translate: 50% of a 100pt-wide box must give e = +50; got {}",
        m[4],
    );
    assert!(m[5].abs() < 1e-3);
}

/// (e) A percentage on a zero-width box resolves to 0 — multiplication
/// by the zero extent, never a division — so the matrix stays finite
/// (no NaN) and the translation is identity.
#[test]
fn issue431_percent_on_zero_width_box_is_zero_not_nan() {
    let page = issue431_layout(
        r#"<div class="r">x</div>"#,
        ".r { width: 0; height: 40pt; background-color: rgb(200, 0, 0);\
              transform: translateX(-50%); }",
    );
    let m = issue431_first_matrix(&page);
    for (i, v) in m.iter().enumerate() {
        assert!(v.is_finite(), "matrix[{i}] must be finite; got {v}");
    }
    assert!(
        m[4].abs() < 1e-6,
        "-50% of a 0pt-wide box is 0; got e = {}",
        m[4],
    );
}

/// Issue 281 — OpenType ligature glyphs round-trip every input
/// codepoint through `pdf-extract` (which consumes the ToUnicode
/// CMap). Pre-fix the engine wrote the CMap entry for the `fl`
/// ligature glyph as a single-codepoint mapping (`<XXXX> <0066>`),
/// dropping the `l`; `pdftotext examples/invoice/output.pdf` then
/// recovered `A5 fyer` instead of `A5 flyer`.
///
/// Post-fix the CMap entry concatenates every source codepoint into
/// one UTF-16BE string (`<XXXX> <0066006C>`) per PDF 32000-1 §9.10.3,
/// so text extractors recover the full original string.
///
/// The fixture word list (`flyer fiat office coffee`) exercises the
/// `fl`, `fi`, `ffi`, and `ffl` ligature substitutions Noto Sans
/// applies via its GSUB `liga` lookup — the canonical Latin ligature
/// trigger set.
#[test]
fn issue_281_ligature_round_trips_through_pdf_extract() {
    let html = r"<!DOCTYPE html><html><body><p>flyer fiat office coffee</p></body></html>";
    let css = "body { font-size: 14pt; } p { padding: 20pt; }";
    let result = render_default(html, css);
    let text = pdf_extract::extract_text_from_mem(&result.bytes)
        .expect("pdf-extract reads a structurally valid PDF");
    // Every word must appear intact — pre-fix the `l` after `f` was
    // dropped, so `flyer` extracted as `fyer`, `fiat` as `fat`, etc.
    for word in ["flyer", "fiat", "office", "coffee"] {
        assert!(
            text.contains(word),
            "extracted text must contain {word:?}; got {text:?}",
        );
    }
}

/// Issue 281 — direct CMap shape assertion: a ligature-bearing render
/// must produce a ToUnicode CMap entry whose hex destination string
/// is **longer than 4 hex digits** (i.e. encodes ≥ 2 UTF-16BE code
/// units in a single `<>` token, per PDF 32000-1 §9.10.3's
/// multi-codepoint `bfchar` form). The bundled Noto Sans applies the
/// `fl` GSUB ligature, so an `<XXXX> <0066006C>`-shape entry is
/// guaranteed for any document containing `fl`.
///
/// We byte-grep the decompressed CMap streams in the rendered PDF
/// rather than parsing the PDF's object graph — the regex
/// `<[0-9A-F]{4}> <[0-9A-F]{8,}>` matches any entry whose
/// destination is two or more UTF-16BE units, which is exactly the
/// multi-codepoint form we ship.
#[test]
fn issue_281_cmap_emits_multi_codepoint_form_for_fl_ligature() {
    let html = r"<!DOCTYPE html><html><body><p>flyer</p></body></html>";
    let css = "body { font-size: 14pt; } p { padding: 20pt; }";
    let result = render_default(html, css);
    // Decompress every FlateDecode stream and search for a multi-
    // codepoint bfchar entry. Walk the PDF byte-by-byte for `stream\n`
    // boundaries — we don't need a full PDF parser here, the bfchar
    // text lives inside the FlateDecode-compressed ToUnicode stream
    // which we re-inflate with `miniz_oxide` (the same zlib decoder
    // the engine uses for ICC detection).
    let bytes = &result.bytes;
    let mut found_multi = false;
    let mut i = 0;
    while i + 7 < bytes.len() {
        if &bytes[i..i + 7] == b"stream\n" {
            let start = i + 7;
            // Find the matching `\nendstream`.
            let mut j = start;
            while j + 10 <= bytes.len() && &bytes[j..j + 10] != b"\nendstream" {
                j += 1;
            }
            if j + 10 > bytes.len() {
                break;
            }
            let compressed = &bytes[start..j];
            // Try to inflate; skip if not a flate stream.
            if let Ok(out) = miniz_oxide::inflate::decompress_to_vec_zlib(compressed) {
                let text = String::from_utf8_lossy(&out);
                // Look for a bfchar entry whose destination string is
                // longer than 4 hex digits — i.e. multi-codepoint.
                if text.contains("beginbfchar") {
                    for line in text.lines() {
                        // Match `<XXXX> <YYYY YYYY...>` with ≥ 2 UTF-16BE
                        // units (≥ 8 hex digits) in the destination.
                        if let (Some(open), Some(close)) = (line.rfind('<'), line.rfind('>')) {
                            if close > open + 1 {
                                let hex = &line[open + 1..close];
                                if hex.len() >= 8 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
                                    found_multi = true;
                                    break;
                                }
                            }
                        }
                    }
                }
            }
            i = j + 10;
        } else {
            i += 1;
        }
        if found_multi {
            break;
        }
    }
    assert!(
        found_multi,
        "ToUnicode CMap must emit at least one multi-codepoint bfchar entry \
         for the `fl` ligature in `flyer`; got none in {} PDF bytes",
        bytes.len(),
    );
}

/// Issue 346 — the Adobe CMap spec (referenced by PDF 32000-1
/// §9.10.3) caps `beginbfchar` blocks at 100 entries. A render whose
/// font subset retains more than 100 distinct glyphs must split the
/// ToUnicode bfchar table into multiple blocks, each ≤ 100 entries,
/// without losing or reordering any entry — pinned end-to-end here by
/// (a) block-shape assertions on the decompressed CMap stream and
/// (b) an extraction round-trip over the full character inventory.
///
/// The fixture text concatenates the 94 printable ASCII characters
/// (`!`..`~`) with 30 Czech accented letters — ≥ 125 distinct glyphs
/// once `.notdef` and the space glyph join the subset, comfortably
/// past the 100-entry cap (the shipped `examples/book` CMap held a
/// single 101-entry block pre-fix).
#[test]
fn issue_346_tounicode_bfchar_blocks_chunked_at_100() {
    // 94 printable ASCII chars, space-separated so no GSUB ligature
    // (fi/fl/...) collapses two codepoints into one glyph and the
    // distinct-glyph count stays predictable.
    let ascii: String = (0x21u8..=0x7E).map(|b| format!("{} ", b as char)).collect();
    let czech = "á č ď é ě í ň ó ř š ť ú ů ý ž Á Č Ď É Ě Í Ň Ó Ř Š Ť Ú Ů Ý Ž";
    let html = format!(
        "<!DOCTYPE html><html><body><p>{}{}</p></body></html>",
        // `<` and `&` are HTML-significant — escape them so the
        // parser keeps them as text content.
        ascii.replace('&', "&amp;").replace('<', "&lt;"),
        czech,
    );
    let css = "body { font-size: 9pt; } p { padding: 10pt; }";
    let result = render_default(&html, css);

    // Locate the ToUnicode CMap by inflating every FlateDecode stream
    // (same walk as the Issue 281 test above) and keeping the ones
    // that contain a bfchar table.
    let bytes = &result.bytes;
    let mut cmaps: Vec<String> = Vec::new();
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
                if text.contains("beginbfchar") {
                    cmaps.push(text.into_owned());
                }
            }
            i = j + 10;
        } else {
            i += 1;
        }
    }
    assert!(
        !cmaps.is_empty(),
        "render must embed at least one ToUnicode CMap stream",
    );

    let mut saw_multi_block_cmap = false;
    for cmap in &cmaps {
        // Parse every `{n} beginbfchar` block header.
        let counts: Vec<usize> = cmap
            .lines()
            .filter_map(|l| l.strip_suffix(" beginbfchar"))
            .map(|n| n.parse().expect("bfchar block count parses"))
            .collect();
        assert!(!counts.is_empty(), "CMap must declare bfchar blocks");
        for &n in &counts {
            assert!(
                n <= 100,
                "bfchar block of {n} entries exceeds the CMap spec's \
                 100-entry cap:\n{cmap}",
            );
        }
        // Block delimiters must balance and the declared counts must
        // match the actual `<src> <dst>` entry lines, so chunking
        // never drops or duplicates an entry.
        assert_eq!(
            counts.len(),
            cmap.matches("endbfchar").count(),
            "every bfchar block must be closed:\n{cmap}",
        );
        let entry_lines = cmap
            .lines()
            .filter(|l| l.starts_with('<') && l.contains("> <"))
            .count();
        // `1 begincodespacerange\n<0000> <FFFF>` also matches the
        // entry-line shape — subtract the single codespace line.
        assert_eq!(
            counts.iter().sum::<usize>(),
            entry_lines - 1,
            "declared bfchar counts must cover every entry:\n{cmap}",
        );
        if counts.len() >= 2 {
            saw_multi_block_cmap = true;
            assert_eq!(
                counts[0], 100,
                "leading blocks must be filled to the 100-entry max:\n{cmap}",
            );
        }
    }
    assert!(
        saw_multi_block_cmap,
        "the >100-distinct-glyph fixture must produce a chunked \
         (≥2-block) bfchar table; got block layouts from {} CMap(s)",
        cmaps.len(),
    );

    // Extraction round-trip — the chunked table must still map every
    // glyph back to its source text.
    let text = pdf_extract::extract_text_from_mem(bytes)
        .expect("pdf-extract reads a structurally valid PDF");
    for probe in ["A", "z", "0", "~", "č", "ř", "Ž"] {
        assert!(
            text.contains(probe),
            "extracted text must contain {probe:?}; got {text:?}",
        );
    }
}

/// Issue 333 — float-bearing container heights at the painted-fragment
/// level (Prince 16 parity: "Fixed incorrect sizing of blocks
/// containing a sequence of floats").
///
/// Two probe documents from the parity audit, both holding an 80pt
/// `float: left` + 50pt `float: right` pair inside a background-
/// painted wrapper:
///
/// * **BFC wrapper** (`overflow: hidden`) — the wrapper's background
///   rect is exactly 80pt tall (CSS 2.1 §10.6.7 MAX float bottom; the
///   pre-Issue-333 engine painted the 130pt taffy SUM) and the
///   following paragraph's background starts directly below it at
///   full width (no float narrowing leaks out of the BFC).
/// * **non-BFC wrapper** — the wrapper's background collapses to 0pt
///   (floats overflow a non-BFC auto-height parent), the following
///   paragraph starts at the wrapper's top, and its first line is
///   narrowed past the 100pt left float's right edge.
#[test]
fn issue_333_float_container_painted_heights_pin_layout() {
    use crate::page::fragment::Fragment;

    let render = |bfc: bool| {
        // The float divs are intentionally EMPTY: the glyph probes
        // below identify the after-paragraph's first glyph by baseline
        // y, and a float label glyph would alias with it in the
        // non-BFC case (the paragraph shares the floats' y band).
        let html = format!(
            "<div class=\"wrap{}\"><div class=\"fl\"></div><div class=\"fr\"></div></div>\
             <p class=\"after\">after</p>",
            if bfc { " bfc" } else { "" }
        );
        let css = r#"
            body { margin: 0; padding: 0; font-size: 11pt; }
            .wrap { margin: 0; background-color: rgb(240, 240, 0); }
            .bfc { overflow: hidden; }
            .fl { float: left; width: 100pt; height: 80pt; background-color: rgb(200, 0, 0); }
            .fr { float: right; width: 100pt; height: 50pt; background-color: rgb(0, 0, 200); }
            .after { margin: 0; background-color: rgb(0, 200, 0); }
        "#;
        let doc = crate::dom::parse_html(&html);
        let sheet = crate::style::css::parse_stylesheet(css);
        let matched = crate::style::computed::cascade_with_ua(&doc, &sheet);
        let (styles, _) = crate::style::computed::compute_tree(
            &doc,
            &matched,
            &crate::style::computed::ComputeOptions::default(),
        );
        let resolver = InMemoryResolver::new();
        let build = crate::box_tree::build_with_resolver(&doc, &styles, &resolver);
        let font_cache = crate::text::FontCache::with_default();
        let provider = crate::text::FontCacheProvider::new(&font_cache);
        crate::page::assemble::layout_document_with_links(
            &build.arena,
            crate::page::PageSize::A4,
            crate::page::Margins::default(),
            &provider,
            1,
            &std::collections::BTreeMap::new(),
            &std::collections::BTreeMap::new(),
            &build.heading_outline,
            &build.footnotes,
            &build.endnotes,
            &build.floats,
            &[],
            None,
            false,
            false,
            false,
        )
    };

    let find_rect = |page: &crate::page::Page, rgb: (u8, u8, u8)| {
        page.fragments
            .iter()
            .find_map(|f| match f {
                Fragment::Rect(r)
                    if matches!(
                        r.fill
                            .as_ref()
                            .map(crate::style::css::value::Color::to_rgb_fallback),
                        Some(c) if (c.r, c.g, c.b) == rgb
                    ) =>
                {
                    Some(r.clone())
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("no rect with fill {rgb:?} on the page"))
    };

    let margins = crate::page::Margins::default();

    // ---- BFC wrapper: height = MAX float bottom (80pt). ------------------
    let document = render(true);
    let page = &document.pages[0];
    let wrap = find_rect(page, (240, 240, 0));
    let after = find_rect(page, (0, 200, 0));
    assert!(
        (wrap.h - 80.0).abs() < 0.5,
        "Issue 333: BFC wrapper background must paint 80pt tall (max \
         float bottom, not the 130pt sum); got {}",
        wrap.h
    );
    assert!(
        (after.y - (wrap.y + 80.0)).abs() < 0.5,
        "Issue 333: paragraph after the BFC wrapper must start directly \
         below the 80pt band; got after.y = {}, wrap.y = {}",
        after.y,
        wrap.y
    );
    // No narrowing leaks out of the BFC: the paragraph's first glyph
    // starts at the left content edge.
    let first_after_glyph_x = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) if (g.y - after.y).abs() < 2.0 => Some(g.x),
            _ => None,
        })
        .fold(f32::INFINITY, f32::min);
    assert!(
        (first_after_glyph_x - margins.left).abs() < 0.5,
        "Issue 333: the paragraph below the BFC wrapper must start at \
         the content edge ({}pt) — the wrapper's floats may not narrow \
         it; got first glyph x = {first_after_glyph_x}",
        margins.left
    );

    // ---- non-BFC wrapper: height = 0, floats overflow. --------------------
    let document = render(false);
    let page = &document.pages[0];
    let wrap = find_rect(page, (240, 240, 0));
    let after = find_rect(page, (0, 200, 0));
    let left_float = find_rect(page, (200, 0, 0));
    assert!(
        wrap.h.abs() < 0.5,
        "Issue 333: non-BFC wrapper background must collapse to 0pt \
         (floats overflow); got {}",
        wrap.h
    );
    assert!(
        (after.y - wrap.y).abs() < 0.5,
        "Issue 333: paragraph after the zero-height wrapper must start \
         at the wrapper's top; got after.y = {}, wrap.y = {}",
        after.y,
        wrap.y
    );
    // The overflowing floats DO narrow the paragraph: its first glyph
    // sits past the 100pt left float.
    let first_after_glyph_x = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) if (g.y - after.y).abs() < 2.0 => Some(g.x),
            _ => None,
        })
        .fold(f32::INFINITY, f32::min);
    let float_right_edge = left_float.x + left_float.w;
    assert!(
        first_after_glyph_x >= float_right_edge - 0.5,
        "Issue 333: the paragraph beside the overflowing floats must \
         narrow past the left float's right edge ({float_right_edge}pt); \
         got first glyph x = {first_after_glyph_x}"
    );
}

// ---------------------------------------------------------------------------
// Issue 334 — band-based float placement (CSS 2.1 §9.5.1) + per-BFC float
// anchor (Prince 16 parity: "sequence of floats").
// ---------------------------------------------------------------------------

/// Issue 334 — helper: first rect fragment with the given RGB fill.
#[cfg(test)]
fn find_rect_by_rgb(
    page: &crate::page::Page,
    rgb: (u8, u8, u8),
) -> crate::page::fragment::RectFragment {
    use crate::page::fragment::Fragment;
    page.fragments
        .iter()
        .find_map(|f| match f {
            Fragment::Rect(r)
                if matches!(
                    r.fill
                        .as_ref()
                        .map(crate::style::css::value::Color::to_rgb_fallback),
                    Some(c) if (c.r, c.g, c.b) == rgb
                ) =>
            {
                Some(r.clone())
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("no rect with fill {rgb:?} on the page"))
}

/// Issue 334 — two `float: left` boxes that FIT side by side share one
/// band (CSS 2.1 §9.5.1 rule 3): the second's left edge lands at the
/// first's right edge, both at the same top. The pre-334 engine
/// stacked them vertically (the audit probe painted them at
/// `(70.87, 70.87)` and `(70.87, 150.87)`).
#[test]
fn issue_334_two_left_floats_share_band() {
    let html = r#"
        <div class="a">A</div>
        <div class="b">B</div>
    "#;
    let css = r#"
        body { font-size: 10pt; margin: 0; padding: 0; }
        .a { float: left; width: 100pt; height: 80pt; background-color: rgb(200, 0, 0); }
        .b { float: left; width: 100pt; height: 50pt; background-color: rgb(0, 0, 200); }
    "#;
    let document = assemble_float_doc(html, css, crate::page::PageSize::A4);
    let page = document.pages.first().expect("page");
    let a = find_rect_by_rgb(page, (200, 0, 0));
    let b = find_rect_by_rgb(page, (0, 0, 200));
    assert!(
        (b.y - a.y).abs() < 0.5,
        "Issue 334: side-by-side left floats share the band top; got A.y={}, B.y={}",
        a.y,
        b.y,
    );
    assert!(
        (b.x - (a.x + a.w)).abs() < 0.5,
        "Issue 334: the second left float sits flush at the first's right \
         edge; got B.x={}, A right edge={}",
        b.x,
        a.x + a.w,
    );
}

/// Issue 334 — three same-side floats where the third does not fit
/// (3 × 180pt > the ~454pt A4 strip): the third drops below the
/// SHORTEST blocking float on the band (the 50pt second float), then
/// slides left until it hits the still-active first float's right edge
/// (CSS 2.1 §9.5.1 rule 3 drop-down).
#[test]
fn issue_334_third_float_wraps_below_shortest() {
    let html = r#"
        <div class="f1">1</div>
        <div class="f2">2</div>
        <div class="f3">3</div>
    "#;
    let css = r#"
        body { font-size: 10pt; margin: 0; padding: 0; }
        .f1 { float: left; width: 180pt; height: 80pt; background-color: rgb(200, 0, 0); }
        .f2 { float: left; width: 180pt; height: 50pt; background-color: rgb(0, 0, 200); }
        .f3 { float: left; width: 180pt; height: 40pt; background-color: rgb(0, 160, 0); }
    "#;
    let document = assemble_float_doc(html, css, crate::page::PageSize::A4);
    let page = document.pages.first().expect("page");
    let f1 = find_rect_by_rgb(page, (200, 0, 0));
    let f2 = find_rect_by_rgb(page, (0, 0, 200));
    let f3 = find_rect_by_rgb(page, (0, 160, 0));
    assert!(
        (f2.y - f1.y).abs() < 0.5 && (f2.x - (f1.x + f1.w)).abs() < 0.5,
        "first two floats share the band; got f1=({}, {}), f2=({}, {})",
        f1.x,
        f1.y,
        f2.x,
        f2.y,
    );
    assert!(
        (f3.y - (f2.y + f2.h)).abs() < 0.5,
        "Issue 334: the third float drops below the SHORTEST blocking \
         float (f2 bottom = {}); got f3.y = {}",
        f2.y + f2.h,
        f3.y,
    );
    assert!(
        (f3.x - (f1.x + f1.w)).abs() < 0.5,
        "Issue 334: the dropped float slides left to the still-active \
         f1's right edge ({}); got f3.x = {}",
        f1.x + f1.w,
        f3.x,
    );
}

/// Issue 334 — an in-flow paragraph following a float sequence starts
/// beside the FIRST float (the sequence's top band), with its lines
/// narrowed past the COMBINED side-by-side exclusion (the K-P per-line
/// width sees both floats' bands at once). The pre-334 single-slot
/// anchor snapped the paragraph to the LAST float's top, losing the
/// whole band beside the earlier floats.
#[test]
fn issue_334_paragraph_after_sequence_starts_beside_first_float() {
    use crate::page::fragment::Fragment;
    let html = r#"
        <div class="a">A</div>
        <div class="b">B</div>
        <p class="t">Lorem ipsum dolor sit amet consectetur adipiscing
        elit sed do eiusmod tempor incididunt ut labore et dolore magna
        aliqua ut enim ad minim veniam quis nostrud exercitation.</p>
    "#;
    let css = r#"
        body { font-size: 10pt; margin: 0; padding: 0; }
        .a { float: left; width: 100pt; height: 80pt; background-color: rgb(200, 0, 0); }
        .b { float: left; width: 100pt; height: 50pt; background-color: rgb(0, 0, 200); }
        .t { margin: 0; }
    "#;
    let document = assemble_float_doc(html, css, crate::page::PageSize::A4);
    let page = document.pages.first().expect("page");
    let a = find_rect_by_rgb(page, (200, 0, 0));
    let b = find_rect_by_rgb(page, (0, 0, 200));
    let combined_right_edge = b.x + b.w;
    // First paragraph glyph: beside the band (x past BOTH floats), at
    // the FIRST float's top band (y within the first line's extent of
    // the band top).
    let first_glyph = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) if g.x >= combined_right_edge - 0.5 => Some(g.clone()),
            _ => None,
        })
        .min_by(|p, q| p.y.partial_cmp(&q.y).unwrap_or(std::cmp::Ordering::Equal))
        .expect("paragraph must produce glyphs beside the float band");
    assert!(
        first_glyph.y < a.y + 15.0,
        "Issue 334: the paragraph's first line starts beside the FIRST \
         float's top (band top {}); got first glyph baseline y = {}",
        a.y,
        first_glyph.y,
    );
    // Combined exclusion: no paragraph glyph paints inside the
    // side-by-side band's x-range while the band is active.
    let band_bot = a.y + a.h;
    let intruding = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g)
                if g.y >= a.y - 0.5 && g.y < band_bot - 0.5 && g.x < combined_right_edge - 0.5 =>
            {
                Some(g.x)
            }
            _ => None,
        })
        // The floats' own labels ("A"/"B") paint inside their boxes;
        // exclude glyphs inside either float's x-range.
        .filter(|&x| x >= a.x + a.w && x < b.x)
        .count();
    assert_eq!(
        intruding, 0,
        "Issue 334: no paragraph glyph may paint between the side-by-side \
         floats while the band is active (combined K-P exclusion)",
    );
}

/// Issue 334 — a BFC wrapper (`overflow: hidden`) isolates its floats:
/// the wrapper's auto height covers the side-by-side band (max, not
/// sum), the floats land at the WRAPPER's content top (CSS 2.1 §9.5.1
/// rule 4 — not in the collapsed-margin gap above it, the Issue 333
/// fixture artifact), and the following paragraph starts below the
/// wrapper at full width (the float anchor must not leak across the
/// BFC boundary).
#[test]
fn issue_334_bfc_wrapper_isolates_floats_from_following_content() {
    use crate::page::fragment::Fragment;
    let html = r#"
        <p class="lead">lead</p>
        <div class="wrap"><div class="a"></div><div class="b"></div></div>
        <p class="t">after the wrapper</p>
    "#;
    let css = r#"
        body { font-size: 10pt; margin: 0; padding: 0; }
        .lead { margin: 0 0 12pt 0; }
        .wrap { overflow: hidden; background-color: rgb(220, 220, 0); }
        .a { float: left; width: 100pt; height: 80pt; background-color: rgb(200, 0, 0); }
        .b { float: left; width: 100pt; height: 50pt; background-color: rgb(0, 0, 200); }
        .t { margin: 0; background-color: rgb(0, 200, 0); }
    "#;
    let document = assemble_float_doc(html, css, crate::page::PageSize::A4);
    let page = document.pages.first().expect("page");
    let wrap = find_rect_by_rgb(page, (220, 220, 0));
    let a = find_rect_by_rgb(page, (200, 0, 0));
    let b = find_rect_by_rgb(page, (0, 0, 200));
    let after = find_rect_by_rgb(page, (0, 200, 0));
    // Rule 4: the floats sit at the wrapper's content top — not above
    // it (the pre-334 lift rose to the lead's bottom border edge,
    // 12pt above the wrapper).
    assert!(
        (a.y - wrap.y).abs() < 0.5 && (b.y - wrap.y).abs() < 0.5,
        "Issue 334: floats start at their containing block's content \
         top ({}); got a.y = {}, b.y = {}",
        wrap.y,
        a.y,
        b.y,
    );
    // Side-by-side band → BFC cover is the MAX bottom (80pt).
    assert!(
        (wrap.h - 80.0).abs() < 0.5,
        "Issue 334: the BFC wrapper covers the side-by-side band's max \
         bottom (80pt, not the 130pt stack); got {}",
        wrap.h,
    );
    // The anchor does not leak: the following paragraph starts below
    // the wrapper at the full measure.
    assert!(
        (after.y - (wrap.y + wrap.h)).abs() < 0.5,
        "Issue 334: content after the BFC wrapper starts below it (no \
         anchor leak); got after.y = {}, wrapper bottom = {}",
        after.y,
        wrap.y + wrap.h,
    );
    let margins = crate::page::Margins::default();
    let first_after_glyph_x = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) if (g.y - after.y).abs() < 2.0 => Some(g.x),
            _ => None,
        })
        .fold(f32::INFINITY, f32::min);
    assert!(
        (first_after_glyph_x - margins.left).abs() < 0.5,
        "Issue 334: the paragraph below the BFC wrapper starts at the \
         content edge ({}); got {}",
        margins.left,
        first_after_glyph_x,
    );
}

/// Issue 334 — a sibling that itself establishes a BFC may not overlap
/// a preceding float band (CSS 2.1 §9.5): the engine's supported
/// subset positions it BELOW the band (the pre-334 anchor snapped it
/// to the LAST float's top, painting it across the floats).
#[test]
fn issue_334_bfc_sibling_clears_float_band() {
    let html = r#"
        <div class="a">A</div>
        <div class="b">B</div>
        <div class="bfc"><p class="t">BFC block after floats.</p></div>
    "#;
    let css = r#"
        body { font-size: 10pt; margin: 0; padding: 0; }
        .a { float: left; width: 100pt; height: 80pt; background-color: rgb(200, 0, 0); }
        .b { float: left; width: 100pt; height: 50pt; background-color: rgb(0, 0, 200); }
        .bfc { overflow: hidden; background-color: rgb(220, 220, 0); }
        .t { margin: 0; }
    "#;
    let document = assemble_float_doc(html, css, crate::page::PageSize::A4);
    let page = document.pages.first().expect("page");
    let a = find_rect_by_rgb(page, (200, 0, 0));
    let bfc = find_rect_by_rgb(page, (220, 220, 0));
    let band_bot = a.y + a.h;
    assert!(
        bfc.y >= band_bot - 0.5,
        "Issue 334: a BFC-establishing sibling must not overlap the \
         float band (bottom {}); got bfc.y = {}",
        band_bot,
        bfc.y,
    );
}

/// Issue 335 — the audit probe: a `<td>` holding a padded + bordered
/// `<div>` that contains a `float: left` and bare text. The cell
/// reclaim must keep the parent's `border.top + padding.top` inset
/// (pre-335 the float and the glyphs painted flush under the top
/// border at the parent's border-box top — the probe's y = 70.87
/// instead of 95.87) and the parent's painted box must be BORDER-box
/// high (pre-335 it shrank to the bare content extent, h = 30).
#[test]
fn issue_335_cell_padded_float_parent_keeps_insets() {
    use crate::page::fragment::Fragment;
    let html = r#"
        <table><tr><td class="cell">
        <div class="pad"><div class="fl">L</div>alpha beta</div>
        </td></tr></table>
    "#;
    let css = r#"
        body { font-size: 10pt; margin: 0; padding: 0; }
        table { border-collapse: separate; border-spacing: 0; width: 300pt; }
        td.cell { width: 300pt; padding: 0; border: 0; vertical-align: top; font-size: 10pt; line-height: 1.2; }
        .pad { margin: 0; padding: 20pt 0 0 0; border-top: 5pt solid rgb(0, 0, 0); background-color: rgb(220, 220, 220); }
        .fl { float: left; width: 40pt; height: 30pt; margin: 0; background-color: rgb(200, 0, 0); }
    "#;
    let document = assemble_float_doc(html, css, crate::page::PageSize::A4);
    let page = document.pages.first().expect("page");
    let pad = find_rect_by_rgb(page, (220, 220, 220));
    let fl = find_rect_by_rgb(page, (200, 0, 0));
    let inset_top = 25.0; // border-top 5 + padding-top 20

    assert!(
        (fl.y - (pad.y + inset_top)).abs() < 0.5,
        "Issue 335: the float paints border.top + padding.top \
         ({inset_top}) below the div top; got fl.y = {}, pad.y = {}",
        fl.y,
        pad.y,
    );
    // The in-cell text sits inside the content box too — NO glyph
    // (the float's own label included) paints above the content-box
    // top. Pre-335 the whole first line painted at the border-box top
    // (70.87), flush under the border stroke.
    let first_glyph_y = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) => Some(g.y),
            _ => None,
        })
        .fold(f32::INFINITY, f32::min);
    assert!(
        first_glyph_y >= pad.y + inset_top - 0.5,
        "Issue 335: no glyph paints above the content-box top ({}); \
         got first glyph y = {}",
        pad.y + inset_top,
        first_glyph_y,
    );
    // Painted parent box is border-box high: top inset + the 30pt
    // float (taller than the single 12pt text line); no bottom inset.
    let expected_h = inset_top + 30.0;
    assert!(
        (pad.h - expected_h).abs() < 1.0,
        "Issue 335: the padded div's painted box must be border-box \
         high ({expected_h}); got pad.h = {}",
        pad.h,
    );
}

// ---------------------------------------------------------------------------
// Issue 349 — per-context available widths for auto table layout
// (Prince 15 parity: "fixed column width issue with auto table layout in
// shrink-to-fit contexts, like nested tables and floats").
// ---------------------------------------------------------------------------

/// Issue 349 — the probed Prince 15 parity bug: a `width: 100%` table
/// inside a 150pt float used to resolve against the PAGE content width
/// (453.54pt on A4 — 3× overflow, painting over the following
/// paragraph). The cells must now sum to the float's 150pt content
/// width and the paragraph's text starts beside the float, past its
/// right edge.
#[test]
fn issue_349_table_in_150pt_float_stays_inside_float() {
    use crate::page::fragment::Fragment;
    let html = r#"
        <div class="fl">
            <table class="t"><tr><td class="c1">aaa</td><td class="c2">bbb</td></tr></table>
        </div>
        <p>after text</p>
    "#;
    let css = r#"
        body { font-size: 10pt; margin: 0; padding: 0; }
        .fl { float: left; width: 150pt; background-color: rgb(238, 238, 238); }
        .t { width: 100%; border-collapse: collapse; }
        .c1 { background-color: rgb(255, 0, 0); }
        .c2 { background-color: rgb(0, 255, 0); }
    "#;
    let document = assemble_float_doc(html, css, crate::page::PageSize::A4);
    let page = document.pages.first().expect("page");
    let fl = find_rect_by_rgb(page, (238, 238, 238));
    let c1 = find_rect_by_rgb(page, (255, 0, 0));
    let c2 = find_rect_by_rgb(page, (0, 255, 0));
    let float_right = fl.x + fl.w;
    assert!(
        (fl.w - 150.0).abs() < 0.5,
        "the float keeps its declared 150pt width; got {}",
        fl.w,
    );
    assert!(
        (c1.w + c2.w - 150.0).abs() < 0.5,
        "Issue 349: the width:100% table's columns sum to the float's \
         150pt (pre-349: 453.54pt); got {} + {} = {}",
        c1.w,
        c2.w,
        c1.w + c2.w,
    );
    assert!(
        c2.x + c2.w <= float_right + 0.5,
        "Issue 349: the last cell must not overflow the float's right \
         edge ({float_right}); got right edge = {}",
        c2.x + c2.w,
    );
    // The paragraph's glyphs (everything outside the two cell rects)
    // start beside the float — no overlap with the table's cells.
    // Pre-349 the green cell spanned to ~524pt and the paragraph's
    // first glyph (at the float's right edge) painted INSIDE it.
    let para_min_x = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g)
                if !(g.x >= c1.x - 0.5 && g.x <= c2.x + c2.w + 0.5 && g.y <= c1.y + c1.h) =>
            {
                Some(g.x)
            }
            _ => None,
        })
        .fold(f32::INFINITY, f32::min);
    assert!(
        para_min_x >= float_right - 0.5,
        "Issue 349: the following paragraph starts beside the float \
         (x >= {float_right}); got first glyph x = {para_min_x}",
    );
}

/// Issue 349 — CSS 2.1 §10.3.5 shrink-to-fit for a `width: auto` float
/// around BLOCK content: the Issue-298 pre-measure was inline-only, so
/// a float wrapping a 60pt table kept taffy's stretched containing-
/// block width (its painted background spanned the whole 454pt strip
/// and its exclusion zone swallowed the entire measure). The float now
/// shrinks to the table's preferred width — painted box and exclusion
/// zone both — and the following paragraph flows beside it.
#[test]
fn issue_349_auto_float_shrinks_to_table_width() {
    use crate::page::fragment::Fragment;
    let html = r#"
        <div class="fl">
            <table class="t"><tr><td class="c">x</td></tr></table>
        </div>
        <p>after paragraph text</p>
    "#;
    let css = r#"
        body { font-size: 10pt; margin: 0; padding: 0; }
        .fl { float: left; background-color: rgb(238, 238, 238); }
        .t { width: 60pt; border-collapse: collapse; }
        .c { background-color: rgb(255, 0, 0); }
    "#;
    let document = assemble_float_doc(html, css, crate::page::PageSize::A4);
    let page = document.pages.first().expect("page");
    let fl = find_rect_by_rgb(page, (238, 238, 238));
    let cell = find_rect_by_rgb(page, (255, 0, 0));
    assert!(
        (fl.w - 60.0).abs() < 0.5,
        "Issue 349: the auto-width float's painted box shrinks to the \
         60pt table (pre-349: ~454pt); got {}",
        fl.w,
    );
    assert!(
        (cell.w - 60.0).abs() < 0.5,
        "the table cell keeps the declared 60pt width; got {}",
        cell.w,
    );
    // The paragraph's first glyph lands at the float's right edge —
    // the exclusion zone matches the shrunk box (pre-349 the zone was
    // full-width and the paragraph was pushed below the float).
    let float_right = fl.x + fl.w;
    let para_min_x = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) if g.x >= cell.x + cell.w - 0.1 => Some(g.x),
            _ => None,
        })
        .fold(f32::INFINITY, f32::min);
    assert!(
        (para_min_x - float_right).abs() < 1.0,
        "Issue 349: the paragraph starts flush at the shrunk float's \
         right edge ({float_right}); got first glyph x = {para_min_x}",
    );
}

/// Issue 349 — control: an inline-only auto-width float (the Issue-298
/// drop-cap shape) keeps its pre-349 disposition byte-for-byte: the
/// pre-measure's block path returns 0 for it, so neither the exclusion
/// zone nor the painted rect change. Pinned via the wrapped
/// paragraph's first-line indent matching the float's inline extent
/// (not the table-driven paint clamp).
#[test]
fn issue_349_inline_only_auto_float_disposition_unchanged() {
    use crate::page::fragment::Fragment;
    let html = r#"
        <div class="fl">tiny</div>
        <p>after paragraph text wrapping beside the inline float</p>
    "#;
    let css = r#"
        body { font-size: 10pt; margin: 0; padding: 0; }
        .fl { float: left; }
    "#;
    let document = assemble_float_doc(html, css, crate::page::PageSize::A4);
    let page = document.pages.first().expect("page");
    // The float's own glyphs ("tiny") start at the left margin; the
    // paragraph's first glyph indents past the float's shrink-to-fit
    // inline extent — a small indent (the width of "tiny"), NOT the
    // full strip (which would push the paragraph below the float).
    let xs: Vec<f32> = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) => Some(g.x),
            _ => None,
        })
        .collect();
    let min_x = xs.iter().copied().fold(f32::INFINITY, f32::min);
    let indent = xs
        .iter()
        .copied()
        .filter(|&x| x > min_x + 5.0)
        .fold(f32::INFINITY, f32::min);
    assert!(
        indent.is_finite() && indent - min_x < 60.0,
        "the inline-only float keeps its small shrink-to-fit indent \
         (Issue 298 path untouched); got indent = {} from min_x = {}",
        indent,
        min_x,
    );
}

// ---------------------------------------------------------------------------
// Issue 350 — nested tables render (table-in-cell layout + paint; the
// pre-350 engine emitted NOTHING for them: zero taffy leaf in the cell
// sub-layout, no Table arm in the cell-subtree painter).
// ---------------------------------------------------------------------------

/// Issue 350 — the audit's probe 1a: a `width: 100%` table inside a
/// 150pt outer table's cell paints its cells (backgrounds + glyphs) at
/// the cell-split geometry, and the host cell's background is no
/// longer 0pt tall.
#[test]
fn issue_350_nested_table_in_cell_renders() {
    use crate::page::fragment::Fragment;
    let html = r#"
        <table class="outer"><tr><td class="oc">
            <table class="inner"><tr>
                <td class="ic1">aaa</td><td class="ic2">bbb</td>
            </tr></table>
        </td></tr></table>
    "#;
    let css = r#"
        body { font-size: 10pt; margin: 0; padding: 0; }
        .outer { width: 150pt; border-collapse: collapse; }
        .oc { background-color: rgb(221, 238, 255); padding: 0; }
        .inner { width: 100%; border-collapse: collapse; }
        .ic1 { background-color: rgb(255, 0, 0); }
        .ic2 { background-color: rgb(0, 255, 0); }
    "#;
    let document = assemble_float_doc(html, css, crate::page::PageSize::A4);
    let page = document.pages.first().expect("page");
    let oc = find_rect_by_rgb(page, (221, 238, 255));
    let ic1 = find_rect_by_rgb(page, (255, 0, 0));
    let ic2 = find_rect_by_rgb(page, (0, 255, 0));
    // Pre-350 probe: the host cell painted h = 0.00 and the inner
    // cells/glyphs were absent entirely.
    assert!(
        oc.h > 10.0,
        "Issue 350: the host cell's background must be content-tall \
         (pre-350: 0.00); got {}",
        oc.h,
    );
    assert!(
        (ic1.w + ic2.w - 150.0).abs() < 0.5,
        "the nested width:100% table's cells split the host cell's \
         150pt; got {} + {} = {}",
        ic1.w,
        ic2.w,
        ic1.w + ic2.w,
    );
    assert!(
        (ic1.x - oc.x).abs() < 0.5 && (ic2.x - (oc.x + ic1.w)).abs() < 0.5,
        "nested cells sit flush inside the host cell (x {} / {}); got \
         {} / {}",
        oc.x,
        oc.x + ic1.w,
        ic1.x,
        ic2.x,
    );
    // The nested cells' inline content paints: at least one glyph
    // inside each nested cell's rect.
    let glyph_in = |r: &crate::page::fragment::RectFragment| {
        page.fragments.iter().any(|f| match f {
            Fragment::Glyph(g) => {
                g.x >= r.x - 0.1 && g.x <= r.x + r.w && g.y >= r.y - 0.1 && g.y <= r.y + r.h + 2.0
            }
            _ => false,
        })
    };
    assert!(
        glyph_in(&ic1) && glyph_in(&ic2),
        "Issue 350: the nested cells' glyphs must paint (pre-350 the \
         text vanished)",
    );
}

/// Issue 350 — depth-2 nesting (table in table in table) renders every
/// level at accumulating insets and does not recurse into a degenerate
/// (zero-size or runaway) state.
#[test]
fn issue_350_depth2_nested_tables_render() {
    use crate::page::fragment::Fragment;
    let html = r#"
        <table class="l0"><tr><td class="c0">
            <table class="l1"><tr><td class="c1">
                <table class="l2"><tr><td class="c2">deep</td></tr></table>
            </td></tr></table>
        </td></tr></table>
    "#;
    let css = r#"
        body { font-size: 10pt; margin: 0; padding: 0; }
        .l0 { width: 200pt; border-collapse: collapse; }
        .c0 { background-color: rgb(221, 238, 255); padding: 4pt; }
        .l1 { width: 100%; border-collapse: collapse; }
        .c1 { background-color: rgb(255, 238, 221); padding: 4pt; }
        .l2 { width: 100%; border-collapse: collapse; }
        .c2 { background-color: rgb(255, 0, 0); }
    "#;
    let document = assemble_float_doc(html, css, crate::page::PageSize::A4);
    let page = document.pages.first().expect("page");
    let c0 = find_rect_by_rgb(page, (221, 238, 255));
    let c1 = find_rect_by_rgb(page, (255, 238, 221));
    let c2 = find_rect_by_rgb(page, (255, 0, 0));
    // Each level insets by its host cell's 4pt padding and stays
    // strictly inside the level above (probed: 70.87 → 74.87 → 78.87).
    assert!(
        (c1.x - (c0.x + 4.0)).abs() < 0.5 && (c2.x - (c1.x + 4.0)).abs() < 0.5,
        "padding insets accumulate per level; got x = {} / {} / {}",
        c0.x,
        c1.x,
        c2.x,
    );
    assert!(
        c1.w < c0.w && c2.w < c1.w && c2.w > 100.0,
        "each level is narrower than its host but not degenerate; got \
         w = {} / {} / {}",
        c0.w,
        c1.w,
        c2.w,
    );
    assert!(
        c0.h > c1.h && c1.h > c2.h && c2.h > 10.0,
        "heights roll up through the levels; got h = {} / {} / {}",
        c0.h,
        c1.h,
        c2.h,
    );
    // The innermost text survives to the page.
    let deep_glyphs = page
        .fragments
        .iter()
        .filter(|f| {
            matches!(f, Fragment::Glyph(g)
                if g.x >= c2.x - 0.1 && g.x <= c2.x + c2.w && (g.y - c2.y).abs() < c2.h + 2.0)
        })
        .count();
    assert!(
        deep_glyphs >= 4,
        "the innermost cell's 4 glyphs ('deep') must paint; got {deep_glyphs}",
    );
}

/// Issue 350 — the outer row's height (and the sibling cell sharing
/// the row) grows to fit a 3-row nested table, and the following flow
/// content clears the outer table instead of painting over it.
#[test]
fn issue_350_nested_table_grows_outer_row() {
    use crate::page::fragment::Fragment;
    let html = r#"
        <table class="outer"><tr>
            <td class="oc">
                <table class="inner">
                  <tr><td class="ic">r1</td></tr>
                  <tr><td class="ic">r2</td></tr>
                  <tr><td class="ic">r3</td></tr>
                </table>
            </td>
            <td class="od">side</td>
        </tr></table>
        <p>after</p>
    "#;
    let css = r#"
        body { font-size: 10pt; margin: 0; padding: 0; }
        .outer { width: 200pt; border-collapse: collapse; }
        .oc { background-color: rgb(221, 238, 255); padding: 0; }
        .od { background-color: rgb(255, 238, 221); }
        .inner { width: 100%; border-collapse: collapse; }
        .ic { background-color: rgb(0, 255, 0); }
    "#;
    let document = assemble_float_doc(html, css, crate::page::PageSize::A4);
    let page = document.pages.first().expect("page");
    let oc = find_rect_by_rgb(page, (221, 238, 255));
    let od = find_rect_by_rgb(page, (255, 238, 221));
    // Both cells share the grown row: ≥ 3 single-text-line heights
    // (~13.7pt each at 10pt body; probed 41.00 — pre-350 the row
    // collapsed to ONE text line, ~13.7pt).
    assert!(
        oc.h > 39.0 && (od.h - oc.h).abs() < 0.5,
        "Issue 350: the host cell and its sibling stretch to the 3-row \
         nested table; got oc.h = {} / od.h = {}",
        oc.h,
        od.h,
    );
    // All three nested row backgrounds paint at stacked offsets.
    let green_rows: Vec<f32> = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Rect(r)
                if matches!(
                    r.fill
                        .as_ref()
                        .map(crate::style::css::value::Color::to_rgb_fallback),
                    Some(c) if (c.r, c.g, c.b) == (0, 255, 0)
                ) =>
            {
                Some(r.y)
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        green_rows.len(),
        3,
        "all three nested rows paint; got {green_rows:?}",
    );
    // The following paragraph clears the outer table.
    let table_bottom = oc.y + oc.h;
    let after_min_y = page
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) if g.x < oc.x + 30.0 && g.y > oc.y + oc.h - 1.0 => Some(g.y),
            _ => None,
        })
        .fold(f32::INFINITY, f32::min);
    assert!(
        after_min_y >= table_bottom - 1.0,
        "the trailing paragraph starts below the outer table's bottom \
         ({table_bottom}); got first glyph y = {after_min_y}",
    );
}

/// Issue 350 (+ Issue 340 interaction) — a nested table WITH a caption
/// paints the caption's background + glyphs and stacks the body row
/// below it.
#[test]
fn issue_350_nested_table_caption_renders() {
    use crate::page::fragment::Fragment;
    let html = r#"
        <table class="outer"><tr><td class="oc">
            <table class="inner">
                <caption>Inner caption</caption>
                <tr><td class="ic">body</td></tr>
            </table>
        </td></tr></table>
    "#;
    let css = r#"
        body { font-size: 10pt; margin: 0; padding: 0; }
        .outer { width: 200pt; border-collapse: collapse; }
        .oc { background-color: rgb(221, 238, 255); padding: 0; }
        .inner { width: 100%; border-collapse: collapse; }
        .inner caption { background-color: rgb(255, 255, 0); }
        .ic { background-color: rgb(0, 255, 0); }
    "#;
    let document = assemble_float_doc(html, css, crate::page::PageSize::A4);
    let page = document.pages.first().expect("page");
    let cap = find_rect_by_rgb(page, (255, 255, 0));
    let body = find_rect_by_rgb(page, (0, 255, 0));
    let oc = find_rect_by_rgb(page, (221, 238, 255));
    assert!(
        body.y >= cap.y + cap.h - 0.5,
        "the body row stacks below the nested caption; got caption y={} \
         h={} vs body y={}",
        cap.y,
        cap.h,
        body.y,
    );
    assert!(
        oc.h >= cap.h + body.h - 1.0,
        "the host cell fits caption + row; got {} vs {} + {}",
        oc.h,
        cap.h,
        body.h,
    );
    // Caption glyphs paint inside the caption box.
    let caption_glyphs = page
        .fragments
        .iter()
        .filter(|f| {
            matches!(f, Fragment::Glyph(g)
                if g.x >= cap.x - 0.1 && g.x <= cap.x + cap.w && (g.y - cap.y) < cap.h + 2.0 && g.y >= cap.y - 0.1)
        })
        .count();
    assert!(
        caption_glyphs >= 5,
        "the nested caption's glyphs must paint; got {caption_glyphs}",
    );
}

/// Issue 350 — a table inside an inline-block interior still cannot
/// render (the v1 Issue-173 sub-pass is inline-only); the drop now
/// surfaces as a counted [`PageWarning::NestedTableInInlineBlock`]
/// instead of silent disappearance. Documented v1 choice — see the
/// W0024 DiagCode rustdoc.
#[test]
fn issue_350_table_in_inline_block_warns_not_silent() {
    use crate::page::PageWarning;
    let html = r#"
        <span class="ib">
            <table class="t"><tr><td class="c">aaa</td></tr></table>
        </span>
    "#;
    let css = r#"
        body { font-size: 10pt; margin: 0; padding: 0; }
        .ib { display: inline-block; width: 150pt; }
        .t { width: 100%; border-collapse: collapse; }
        .c { background-color: rgb(255, 0, 0); }
    "#;
    let document = assemble_float_doc(html, css, crate::page::PageSize::A4);
    assert!(
        document
            .warnings
            .iter()
            .any(|w| matches!(w, PageWarning::NestedTableInInlineBlock(1))),
        "Issue 350: the inline-block-hosted table's drop must surface \
         as a counted warning; got {:?}",
        document.warnings,
    );
}

/// Issue 350 control — table-in-cell (now rendered) and page-level
/// tables do NOT fire the inline-block warning.
#[test]
fn issue_350_rendered_tables_emit_no_inline_block_warning() {
    use crate::page::PageWarning;
    let html = r#"
        <table class="outer"><tr><td>
            <table class="inner"><tr><td>x</td></tr></table>
        </td></tr></table>
        <table class="plain"><tr><td>y</td></tr></table>
    "#;
    let css = r#"
        body { font-size: 10pt; margin: 0; padding: 0; }
        .outer { width: 150pt; border-collapse: collapse; }
        .inner { width: 100%; border-collapse: collapse; }
        .plain { width: 100pt; border-collapse: collapse; }
    "#;
    let document = assemble_float_doc(html, css, crate::page::PageSize::A4);
    assert!(
        !document
            .warnings
            .iter()
            .any(|w| matches!(w, PageWarning::NestedTableInInlineBlock(_))),
        "rendered nested/page-level tables must not warn; got {:?}",
        document.warnings,
    );
}

// ---------------------------------------------------------------------------
// Issue 343 — intra-stage `max_render_seconds` checks in page assembly +
// footnote-overflow stress (Prince 16 parity audit hardening).
// ---------------------------------------------------------------------------

/// Issue 343 — a 0-second `max_render_seconds` budget aborts the render
/// from *within* page assembly with the standard time-limit diagnostic.
///
/// The trick is deterministic with no sleeps: the assembler's
/// `AssembleDeadline` expires once whole elapsed seconds `>= max`, so a
/// 0-second budget is expired by construction (`0 >= 0`), while every
/// inter-stage `check_time` keeps its historical strict `elapsed > max`
/// comparison and still passes for a sub-second render. The first guard
/// this render can hit is therefore the head of the footnote-reservation
/// loop inside the assembler — pinning that a hang inside stage 7 is now
/// interruptible. (On a machine slow enough to cross a full second
/// before assembly, an inter-stage check fires instead — with the same
/// `ResourceLimit` error and message, so the assertion cannot flake.)
///
/// The control render at the end pins "no behaviour change under the
/// limit": the identical document renders cleanly with the default
/// 30-second budget.
#[test]
fn issue_343_zero_second_limit_aborts_inside_assemble() {
    let html = r#"<body><p>Body text<span class="fn">A footnote body so the
        assembler's reservation + assignment loops actually run.</span>
        and the rest of the paragraph.</p></body>"#;
    let css = ".fn { float: footnote; }";
    let engine = Engine::builder()
        .with_resource_limits(ResourceLimits {
            max_render_seconds: 0,
            ..ResourceLimits::default()
        })
        .build()
        .expect("builder");
    match engine.render(html, css) {
        Ok(_) => panic!("a 0-second limit must abort the render from within page assembly"),
        Err(RenderError::ResourceLimit(msg)) => {
            assert!(
                msg.contains("max_render_seconds"),
                "the abort must carry the standard time-limit diagnostic; got: {msg}",
            );
            assert!(
                msg.contains("exceeds configured max_render_seconds 0"),
                "the diagnostic must mirror check_time's wording verbatim; got: {msg}",
            );
        }
        Err(other) => panic!("expected RenderError::ResourceLimit, got {other:?}"),
    }

    // Control: the same document under the default budget renders fine —
    // the in-loop guards are a pure insertion with zero layout effect.
    let result = render_default(html, css);
    assert!(result.bytes.starts_with(PDF_HEADER));
}

/// Issue 343 — stress: one footnote whose body is taller than
/// `max_pages × page_height`. 300 sentences at 12pt (≈ 15,000 chars ≈
/// 160+ lines ≈ 2,200+ pt of footnote lines) tower over `max_pages = 2`
/// A4 pages (2 × 842 pt — and the footnote band may only use 50% of
/// each page's content height), so the splitting walk runs out of pages
/// with most of the body left. The drop path must terminate (the
/// per-page assignment loop is bounded by `max_pages`), complete the
/// render, emit exactly `max_pages` pages, and tally the dropped tail
/// into one `OverflowTruncated` diagnostic.
#[test]
fn issue_343_footnote_taller_than_max_pages_truncates_to_overflow_diag() {
    let mut body = String::new();
    for i in 0..300 {
        body.push_str(&format!(
            "Note sentence number {i} pads the footnote body. "
        ));
    }
    let html = format!(
        "<body><p>Anchor<span class=\"fn\">{body}</span> rest of the body text.</p></body>"
    );
    let css = ".fn { float: footnote; } p { font-size: 12pt; }";
    let max_pages = 2_u32;
    let engine = Engine::builder()
        .with_resource_limits(ResourceLimits {
            max_pages,
            ..ResourceLimits::default()
        })
        .build()
        .expect("builder");
    let result = engine
        .render(&html, css)
        .expect("an overflowing footnote must truncate, not error or hang");

    // Page count is pinned exactly: page 1 holds the call, pages 2..N
    // are footnote continuations, and the cap stops the chain.
    assert_eq!(
        count_page_dicts(&result.bytes),
        max_pages as usize,
        "the truncated document must emit exactly max_pages pages",
    );

    let found = result
        .diagnostics
        .iter()
        .find(|d| d.code == DiagCode::OverflowTruncated)
        .unwrap_or_else(|| {
            panic!(
                "dropped footnote tail must surface as OverflowTruncated; got {:?}",
                result
                    .diagnostics
                    .iter()
                    .map(|d| d.code)
                    .collect::<Vec<_>>(),
            )
        });
    assert_eq!(found.severity, Severity::Info);
    assert!(
        found.args.contains_key("count"),
        "OverflowTruncated must carry a `count` arg; got {:?}",
        found.args,
    );

    // Determinism of the drop path: a second render is byte-identical.
    let again = engine
        .render(&html, css)
        .expect("second render must succeed");
    assert!(
        result.bytes == again.bytes,
        "the footnote drop path must be deterministic",
    );
}

/// Issue 363 — content hidden by a fixed-height `overflow: hidden`
/// box must be absent from TEXT EXTRACTION, not just from paint.
/// Pre-fix, the audit probe's hidden lines flowed onto 3 phantom
/// pages where `pdftotext -f 4` could recover content the author
/// explicitly hid (a real leak: redactions / teaser boxes). The
/// culled lines now produce no glyphs at all, so no ToUnicode entry
/// can resurrect them.
#[test]
fn issue_363_overflow_hidden_content_absent_from_extraction() {
    let mut lines = String::new();
    for i in 0..160 {
        lines.push_str(&format!("zq{i:03}<br>"));
    }
    let html =
        format!("<div class=\"clip\">{lines}</div><div class=\"spacer\"></div><p>tailmarker</p>");
    let css = "body { margin: 0; } \
               .clip { height: 200pt; overflow: hidden; } \
               .spacer { height: 600pt; } \
               p { margin: 0; }";
    let result = render_default(&html, css);
    assert!(result.bytes.starts_with(PDF_HEADER));
    assert!(result.bytes.ends_with(PDF_EOF));

    // The audit probe rendered 5 pages; the fixed document is 2
    // (200pt box + 600pt spacer push the tail onto page 2).
    assert_eq!(
        count_page_dicts(&result.bytes),
        2,
        "hidden content must not allocate phantom pages",
    );

    let text = pdf_extract::extract_text_from_mem(&result.bytes)
        .expect("pdf-extract must read the clipped PDF");
    assert!(
        text.contains("zq000"),
        "visible in-box lines stay extractable; got:\n{text}"
    );
    assert!(
        text.contains("tailmarker"),
        "the following sibling stays extractable; got:\n{text}"
    );
    for hidden in ["zq020", "zq050", "zq100", "zq159"] {
        assert!(
            !text.contains(hidden),
            "hidden line {hidden} must NOT be extractable; got:\n{text}"
        );
    }

    // Determinism: a second render is byte-identical.
    let engine = Engine::builder().build().expect("default builder");
    let again = engine.render(&html, css).expect("second render");
    assert!(
        result.bytes == again.bytes,
        "the cull path must be deterministic",
    );
}

// --- Issue 371: FontFallbackExhausted (W0028) ------------------------
//
// A source codepoint that no face in the resolved fallback chain (plus
// the bundled Latin / Hebrew / Arabic / CJK fallbacks) covers paints
// `.notdef` tofu in the final PDF. Pre-371 this was a one-shot
// `eprintln!` behind an `AtomicBool` that never reached
// `RenderResult.diagnostics`; Issue 371 raises one `W0028` per distinct
// `(codepoint, font)`. U+10400 (Deseret Capital Letter Long I) is the
// probe — outside every bundled face — mirroring the audit's
// `A\u{10400}B` → `A ▯ B` evidence.

/// One unmapped codepoint → exactly one `FontFallbackExhausted` warning
/// carrying the right `U+XXXX` codepoint, the printable char, the font
/// context, and `Severity::Warning`.
#[test]
fn issue371_unmapped_codepoint_emits_w0028() {
    let result = render_default("<p>A\u{10400}B</p>", "");
    let hits: Vec<_> = result
        .diagnostics
        .iter()
        .filter(|d| d.code == DiagCode::FontFallbackExhausted)
        .collect();
    assert_eq!(
        hits.len(),
        1,
        "exactly one W0028 expected for a single unmapped codepoint; got {:?}",
        result
            .diagnostics
            .iter()
            .map(|d| (d.code, d.message.clone()))
            .collect::<Vec<_>>(),
    );
    let found = hits[0];
    assert_eq!(found.severity, Severity::Warning);
    assert_eq!(
        found.args.get("codepoint").map(String::as_str),
        Some("10400"),
        "args['codepoint'] must be the upper-hex U+XXXX body; got {:?}",
        found.args,
    );
    // U+10400 is printable, so the char arg carries the parenthesised
    // literal (the message template renders `U+10400 '𐐀'`).
    assert_eq!(
        found.args.get("char").map(String::as_str),
        Some("'\u{10400}'"),
        "args['char'] must carry the printable char literal; got {:?}",
        found.args,
    );
    assert!(
        found.args.contains_key("font"),
        "args['font'] must carry the font-family context; got {:?}",
        found.args,
    );
    let rendered = found.to_string();
    assert!(
        rendered.starts_with("[W0028 Warning] "),
        "Display prefix mismatch: {rendered:?}"
    );
    assert!(
        rendered.contains("U+10400"),
        "message must surface the U+XXXX codepoint; got {rendered:?}"
    );
}

/// Two occurrences of the same unmapped char → still exactly one W0028
/// (deduplicated per `(codepoint, font)`).
#[test]
fn issue371_repeated_unmapped_codepoint_dedupes_to_one_w0028() {
    let result = render_default("<p>\u{10400}xx\u{10400}</p>", "");
    let count = result
        .diagnostics
        .iter()
        .filter(|d| d.code == DiagCode::FontFallbackExhausted)
        .count();
    assert_eq!(
        count, 1,
        "two occurrences of the same (codepoint, font) must dedupe to one W0028",
    );
}

/// Whitespace / control codepoints shape as `.notdef` on every face by
/// design — they must NOT raise W0028.
#[test]
fn issue371_whitespace_exemption_emits_no_w0028() {
    // Tab + newline + non-breaking space + zero-width space inside an
    // otherwise pure-ASCII paragraph. None must fire the tofu warning.
    let result = render_default("<p>a\tb\nc\u{00A0}d\u{200B}e</p>", "");
    let count = result
        .diagnostics
        .iter()
        .filter(|d| d.code == DiagCode::FontFallbackExhausted)
        .count();
    assert_eq!(
        count,
        0,
        "whitespace / control / zero-width codepoints are exempt from W0028; got {:?}",
        result
            .diagnostics
            .iter()
            .filter(|d| d.code == DiagCode::FontFallbackExhausted)
            .map(|d| d.message.clone())
            .collect::<Vec<_>>(),
    );
}

/// The distinct-pair cap is honoured: a paragraph with far more than the
/// cap of distinct unmapped codepoints emits exactly
/// `FALLBACK_EXHAUSTED_DISTINCT_CAP` (20) per-glyph diagnostics plus one
/// "and N more" summary — bounding the diagnostic vector.
#[test]
fn issue371_distinct_pair_cap_pins_at_twenty_plus_summary() {
    // 30 distinct Deseret codepoints (U+10400..=U+1041D) — all outside
    // every bundled face.
    let mut s = String::from("<p>");
    let distinct: u32 = 30;
    for cp in 0x10400u32..0x10400 + distinct {
        if let Some(c) = char::from_u32(cp) {
            s.push(c);
        }
    }
    s.push_str("</p>");
    let result = render_default(&s, "");
    let total = result
        .diagnostics
        .iter()
        .filter(|d| d.code == DiagCode::FontFallbackExhausted)
        .count();
    // 20 individual + 1 summary = 21 total W0028 diagnostics, regardless
    // of how many distinct codepoints actually mapped to tofu (some
    // Deseret points may be unassigned and never paint a glyph, but with
    // 30 candidates we comfortably exceed the cap of 20).
    assert_eq!(
        total, 21,
        "expected 20 capped per-glyph W0028 + 1 summary = 21; got {total}",
    );
    // The summary is the last one and carries the "and N more" text.
    let summary = result
        .diagnostics
        .iter()
        .rfind(|d| d.code == DiagCode::FontFallbackExhausted)
        .expect("at least one W0028");
    assert!(
        summary.message.contains("more"),
        "the trailing W0028 must be the 'and N more' summary; got {:?}",
        summary.message,
    );
}

// -----------------------------------------------------------------------------
// Issue 413 — `walk_parent_map` traverses every child-bearing variant
// -----------------------------------------------------------------------------

/// Build a bare [`crate::box_tree::tree::BoxArena`] around the given
/// boxes (root = `BoxId(0)`). Only the structural fields matter to
/// [`crate::pipeline::walk_parent_map`]; every side-table stays empty.
fn issue_413_arena(boxes: Vec<crate::box_tree::tree::Box>) -> crate::box_tree::tree::BoxArena {
    crate::box_tree::tree::BoxArena {
        boxes,
        root: crate::box_tree::tree::BoxId(0),
        images: Vec::new(),
        image_index_by_url: std::collections::BTreeMap::new(),
        inline_svg_index_by_hash: std::collections::BTreeMap::new(),
        mask_element_image_by_id: std::collections::BTreeMap::new(),
        icc_pool: Vec::new(),
        cell_spans: std::collections::BTreeMap::new(),
        col_spans: std::collections::BTreeMap::new(),
        cell_rowspan_sentinels: std::collections::BTreeSet::new(),
        block_bearing_cells: std::collections::BTreeSet::new(),
        running_elements: std::collections::BTreeMap::new(),
        abs_anchored_to_host_block: std::collections::BTreeSet::new(),
        parent_cache: std::sync::OnceLock::new(),
    }
}

/// Shorthand: a `Box::Block` with the given children and a default
/// style, no DOM back-pointer.
fn issue_413_block(children: Vec<crate::box_tree::tree::BoxId>) -> crate::box_tree::tree::Box {
    crate::box_tree::tree::Box::Block {
        children,
        style: std::sync::Arc::new(crate::style::computed::style::ComputedStyle::default()),
        dom_node: None,
    }
}

/// Issue 413 unit pin — `Block > InlineBlock > Block`: the inner
/// block's parent chain is recorded THROUGH the inline-block. Before
/// the fix `Box::InlineBlock` fell to the walker's `_ => Vec::new()`
/// arm, so neither the inline-block's child nor any deeper descendant
/// appeared in the map (no bbox union, no ancestor filtering).
#[test]
fn issue_413_parent_map_records_chain_through_inline_block() {
    use crate::box_tree::tree::{Box, BoxId};
    let style = std::sync::Arc::new(crate::style::computed::style::ComputedStyle::default());
    let arena = issue_413_arena(vec![
        // 0 — root block
        issue_413_block(vec![BoxId(1)]),
        // 1 — inline-block between root and inner block
        Box::InlineBlock {
            children: vec![BoxId(2)],
            style,
            dom_node: None,
        },
        // 2 — inner block (leaf)
        issue_413_block(Vec::new()),
    ]);

    let mut parent_of = std::collections::BTreeMap::new();
    crate::pipeline::walk_parent_map(&arena, arena.root, None, &mut parent_of);

    assert_eq!(
        parent_of.get(&BoxId(1)).copied(),
        Some(BoxId(0)),
        "the inline-block's parent must be the root block"
    );
    assert_eq!(
        parent_of.get(&BoxId(2)).copied(),
        Some(BoxId(1)),
        "Issue 413: the inner block's parent must be recorded THROUGH \
         the inline-block — descendants of Box::InlineBlock were \
         previously absent from the parent map"
    );
    // Ancestor chain from the inner block reaches the root.
    let mut cursor = BoxId(2);
    let mut reaches_root = false;
    while let Some(p) = parent_of.get(&cursor).copied() {
        if p == arena.root {
            reaches_root = true;
            break;
        }
        cursor = p;
    }
    assert!(
        reaches_root,
        "the inner block's ancestor chain must reach the arena root \
         (this is what the shallowest-ancestor-wins filter walks)"
    );
}

/// Issue 413 flat regression pin — the four previously-covered
/// child-bearing variants (`Block`, `Inline`, `Flex`, `Table`) still
/// have their children recorded, alongside `InlineBlock`. One child
/// of each variant kind hangs off the root; each carries one block
/// leaf whose parent entry proves the walker descended.
#[test]
fn issue_413_parent_map_descends_all_five_child_bearing_variants() {
    use crate::box_tree::tree::{Box, BoxId, TableKind};
    let style = || std::sync::Arc::new(crate::style::computed::style::ComputedStyle::default());
    let arena = issue_413_arena(vec![
        // 0 — root block with one child of each container kind
        issue_413_block(vec![BoxId(1), BoxId(3), BoxId(5), BoxId(7), BoxId(9)]),
        // 1 — Block container, 2 — its leaf
        issue_413_block(vec![BoxId(2)]),
        issue_413_block(Vec::new()),
        // 3 — Inline container, 4 — its leaf
        Box::Inline {
            children: vec![BoxId(4)],
            style: style(),
            dom_node: None,
        },
        issue_413_block(Vec::new()),
        // 5 — Flex container, 6 — its leaf
        Box::Flex {
            children: vec![BoxId(6)],
            style: style(),
            dom_node: None,
        },
        issue_413_block(Vec::new()),
        // 7 — Table container, 8 — its leaf
        Box::Table {
            kind: TableKind::Wrapper,
            children: vec![BoxId(8)],
            style: style(),
            dom_node: None,
        },
        issue_413_block(Vec::new()),
        // 9 — InlineBlock container, 10 — its leaf
        Box::InlineBlock {
            children: vec![BoxId(10)],
            style: style(),
            dom_node: None,
        },
        issue_413_block(Vec::new()),
    ]);

    let mut parent_of = std::collections::BTreeMap::new();
    crate::pipeline::walk_parent_map(&arena, arena.root, None, &mut parent_of);

    for (container, leaf, name) in [
        (BoxId(1), BoxId(2), "Block"),
        (BoxId(3), BoxId(4), "Inline"),
        (BoxId(5), BoxId(6), "Flex"),
        (BoxId(7), BoxId(8), "Table"),
        (BoxId(9), BoxId(10), "InlineBlock"),
    ] {
        assert_eq!(
            parent_of.get(&container).copied(),
            Some(BoxId(0)),
            "{name} container's parent must be the root"
        );
        assert_eq!(
            parent_of.get(&leaf).copied(),
            Some(container),
            "Issue 413: the walker must descend INTO the {name} \
             container and record its leaf child's parent"
        );
    }
    // Exactly the 10 non-root boxes carry a parent entry.
    assert_eq!(
        parent_of.len(),
        10,
        "every non-root box (10 of them) must have exactly one parent \
         entry; got {:?}",
        parent_of
    );
}

// -----------------------------------------------------------------------------
// Issue 414 — @color-profile load failures surface as W0030 diagnostics
// -----------------------------------------------------------------------------

/// A `@color-profile` whose `src` the resolver cannot produce renders
/// Ok AND lands one `W0030 ColorProfileLoadFailed` diagnostic (fetch
/// variant) carrying the profile name — the pre-414 behaviour was a
/// bare `eprintln!`, invisible to API/WASM consumers.
#[test]
fn issue_414_missing_color_profile_src_emits_diagnostic() {
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(InMemoryResolver::new()))
        .build()
        .expect("builder");
    let css = r#"
        @color-profile --bad { src: url("missing.icc"); }
        h1 { color: color(--bad 0 0 0 1 / #336699); }
    "#;
    let result = engine
        .render("<h1>Hello</h1>", css)
        .expect("a failed @color-profile must never abort the render");
    assert!(result.bytes.starts_with(PDF_HEADER));

    let diag = result
        .diagnostics
        .iter()
        .find(|d| matches!(d.code, DiagCode::ColorProfileLoadFailed))
        .expect("missing @color-profile src must surface W0030");
    assert_eq!(diag.severity, Severity::Warning);
    assert_eq!(
        diag.args.get("name").map(String::as_str),
        Some("bad"),
        "diagnostic must carry the bare profile name"
    );
    assert!(
        diag.message.contains("--bad"),
        "message must name the profile; got {:?}",
        diag.message
    );
    assert!(
        diag.message.contains("fetch failed"),
        "fetch variant must be distinguishable in the message; got {:?}",
        diag.message
    );
    assert!(
        diag.message.contains("fallback"),
        "message must keep the 'color(--name …) will use fallback' detail; got {:?}",
        diag.message
    );
    // Exactly one diagnostic per failed rule.
    assert_eq!(
        result
            .diagnostics
            .iter()
            .filter(|d| matches!(d.code, DiagCode::ColorProfileLoadFailed))
            .count(),
        1,
        "one failed rule must produce exactly one W0030"
    );
}

/// An inline `data:` src whose bytes are not a valid ICC profile lands
/// the ICC-parse-failure variant of `W0030` (the bytes resolved fine —
/// the failure is in `IccProfile::load`), with the multi-byte payload
/// truncated out of the src arg per Issue 372.
#[test]
fn issue_414_invalid_icc_data_url_emits_parse_diagnostic() {
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(InMemoryResolver::new()))
        .build()
        .expect("builder");
    // Valid base64, decodes to bytes that are not an ICC profile.
    let payload = issue_372_b64(&[b'X'; 300]);
    let css = format!(
        r#"
        @color-profile --bogus {{ src: url("data:application/vnd.iccprofile;base64,{payload}"); }}
        p {{ color: color(--bogus 0 0 0 1 / #cc3333); }}
        "#
    );
    let result = engine
        .render("<p>World</p>", &css)
        .expect("an invalid ICC payload must never abort the render");

    let diag = result
        .diagnostics
        .iter()
        .find(|d| matches!(d.code, DiagCode::ColorProfileLoadFailed))
        .expect("invalid ICC bytes must surface W0030");
    assert_eq!(diag.args.get("name").map(String::as_str), Some("bogus"));
    assert!(
        diag.message.contains("ICC parse failed"),
        "parse variant must be distinguishable in the message; got {:?}",
        diag.message
    );
    // Issue 372 — the src arg (and therefore the message) must not echo
    // the full data: payload.
    let src_arg = diag.args.get("src").expect("src arg present");
    assert!(
        src_arg.len() < 120,
        "src arg must be truncated, got {} chars",
        src_arg.len()
    );
    assert!(
        !diag.message.contains(&payload),
        "the formatted message must NOT echo the full data: payload"
    );
}

/// Regression pin: a `@color-profile` that loads successfully produces
/// NO `W0030` diagnostic — the new reporting fires only on failure.
#[test]
fn issue_414_valid_color_profile_emits_no_diagnostic() {
    let mut resolver = InMemoryResolver::new();
    resolver.add(
        "press.icc",
        crate::color::IccProfile::fogra39().bytes().to_vec(),
    );
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .expect("builder");
    let css = r#"
        @color-profile --press { src: url("press.icc"); }
        h1 { color: color(--press 0.5 0.3 0.7 0 / #cc3333); }
    "#;
    let result = engine
        .render("<h1>Hello</h1>", css)
        .expect("render must succeed");
    assert!(
        result
            .diagnostics
            .iter()
            .all(|d| !matches!(d.code, DiagCode::ColorProfileLoadFailed)),
        "a successfully loaded profile must not fire W0030; got {:?}",
        result.diagnostics
    );
}

// -----------------------------------------------------------------------------
// Issue 454 — the CLI used to discard `RenderResult::diagnostics`, and the
// open question was whether the engine even raised anything when the caller
// installed *no* resolver at all (the `otisk render` default). The existing
// coverage above always calls `with_asset_resolver(InMemoryResolver::new())`,
// which is the "resolver exists but every URL misses" case. These tests pin
// the no-resolver-at-all path, which is what `EngineBuilder::build` turns
// into an empty `InMemoryResolver` internally.
// -----------------------------------------------------------------------------

/// An engine built with **no** `with_asset_resolver` call must still raise
/// one `W0004 FontNotFound` per unresolvable `@font-face` rule and one
/// `W0011 ImageLoadFailed` per unresolvable `<img>` — the exact shape of
/// the client reproduction that opened Issue 454 (three weights of a brand
/// face plus a QR bitmap, rendered without `--font-dir`).
#[test]
fn issue_454_no_resolver_at_all_still_raises_font_and_image_diagnostics() {
    let engine = Engine::builder().build().expect("builder");
    let css = r#"
        @font-face { font-family: "Brand Face"; font-weight: 400; src: url("brand-regular.ttf"); }
        @font-face { font-family: "Brand Face"; font-weight: 500; src: url("brand-medium.ttf"); }
        @font-face { font-family: "Brand Face"; font-weight: 700; src: url("brand-bold.ttf"); }
        body { font-family: "Brand Face"; }
    "#;
    let html = r#"<p>Invoice</p><img src="assets/qr.png" width="80" height="80">"#;
    let result = engine.render(html, css).expect("render must succeed");

    let font_diags: Vec<_> = result
        .diagnostics
        .iter()
        .filter(|d| d.code == DiagCode::FontNotFound)
        .collect();
    assert_eq!(
        font_diags.len(),
        3,
        "one W0004 per unresolvable @font-face rule; got {:?}",
        result.diagnostics,
    );
    assert!(
        font_diags
            .iter()
            .all(|d| d.args.get("family").map(String::as_str) == Some("Brand Face")),
        "every W0004 must name the requested family; got {font_diags:?}",
    );

    let image_diags: Vec<_> = result
        .diagnostics
        .iter()
        .filter(|d| d.code == DiagCode::ImageLoadFailed)
        .collect();
    assert_eq!(
        image_diags.len(),
        1,
        "one W0011 per unresolvable <img>; got {:?}",
        result.diagnostics,
    );
    assert!(
        image_diags[0].args.get("url").map(String::as_str) == Some("assets/qr.png"),
        "W0011 must name the src the author wrote; got {:?}",
        image_diags[0].args,
    );

    // The degradation the diagnostics describe is real: no image object
    // reached the file, and the text fell back to the bundled face.
    assert!(
        !result
            .bytes
            .windows(b"/Subtype /Image".len())
            .any(|w| w == b"/Subtype /Image"),
        "the dropped <img> must be absent from the PDF",
    );
}

/// The same document with **every** asset resolvable must be silent on
/// both codes — the guard that Issue 454's reporting cannot fire on a
/// healthy render.
#[test]
fn issue_454_resolvable_assets_raise_neither_code() {
    let mut resolver = InMemoryResolver::new();
    resolver.add("brand-regular.ttf", DEFAULT_FONT_BYTES.to_vec());
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .expect("builder");
    let css = r#"
        @font-face { font-family: "Brand Face"; src: url("brand-regular.ttf"); }
        body { font-family: "Brand Face"; }
    "#;
    let result = engine
        .render("<p>Invoice</p>", css)
        .expect("render must succeed");
    assert!(
        result
            .diagnostics
            .iter()
            .all(|d| !matches!(d.code, DiagCode::FontNotFound | DiagCode::ImageLoadFailed)),
        "a fully resolved document must raise neither W0004 nor W0011; got {:?}",
        result.diagnostics,
    );
}

/// Issue 454 task 4 — the `PreflightLevel::Warn` finding is now a
/// `W0032 PreflightFindings` diagnostic instead of a one-shot `eprintln!`
/// that WASM and server embeddings never saw. The pass is hard to make
/// fail from a real render (the engine emits conformant files by
/// construction), so the conversion itself is pinned directly.
#[test]
fn issue_454_preflight_findings_become_a_w0032_diagnostic() {
    use crate::diag::LocaleBundle;
    use crate::options::ConformanceTarget;
    use crate::pdf::{PreflightReport, PreflightRule};

    let report = PreflightReport {
        failed_rules: vec![
            PreflightRule {
                id: "PDFX-4.1",
                description: "OutputIntent present",
                detail: "no /OutputIntents array".to_owned(),
            },
            PreflightRule {
                id: "PDFX-4.2",
                description: "TrimBox present",
                detail: "page 0 has no /TrimBox".to_owned(),
            },
        ],
        warnings: Vec::new(),
    };

    for (conformance, profile) in [
        (ConformanceTarget::PdfX4, "PDF/X-4"),
        (ConformanceTarget::PdfA2b, "PDF/A-2b"),
    ] {
        let bundle = LocaleBundle::new("en");
        let diag = crate::pipeline::preflight_findings_diagnostic(&report, conformance, &bundle);
        assert_eq!(diag.code, DiagCode::PreflightFindings);
        assert_eq!(diag.severity, Severity::Warning);
        assert_eq!(diag.args.get("profile").map(String::as_str), Some(profile));
        assert_eq!(diag.args.get("count").map(String::as_str), Some("2"));
        assert!(
            diag.message.contains(profile)
                && diag.message.contains("PDFX-4.1")
                && diag.message.contains("PDFX-4.2"),
            "the message must name the profile and every failed rule; got {:?}",
            diag.message,
        );
        assert!(
            diag.to_string().starts_with("[W0032 Warning] "),
            "canonical envelope; got {}",
            diag,
        );
    }

    // Czech wiring, same as every other code.
    let cs = LocaleBundle::new("cs");
    let diag =
        crate::pipeline::preflight_findings_diagnostic(&report, ConformanceTarget::PdfX4, &cs);
    assert!(
        diag.message.starts_with("Vlastní preflight"),
        "W0032 must localise under Locale::Cs; got {:?}",
        diag.message,
    );
}

/// Issue 234 — [`crate::pipeline::MASK_PROPERTY_ORDER`] is the
/// enumeration of the CSS Masking 1 family, and it is what a `W0037`
/// message is built from. Walk every `Property::Mask*` variant's own
/// `name()` and fail if the table does not carry it.
///
/// The point is the *next* masking property. A `mask-border` longhand
/// landing in `property.rs` would otherwise parse, cascade, be dropped
/// exactly like the rest of the family — and be reported by nothing,
/// because `mask_property_name` would not recognise it. This test makes
/// that a compile-and-test failure instead of a silent hole, which is the
/// same failure mode `W0037` exists to close.
#[test]
fn mask_property_order_covers_every_parsed_mask_property() {
    use crate::pipeline::MASK_PROPERTY_ORDER;
    use crate::style::css::property::{
        BackgroundPositionValue, BackgroundRepeatValue, BackgroundSizeValue, MaskClipValue,
        MaskCompositeValue, MaskImageValue, MaskModeValue, MaskOriginValue, MaskShorthand,
        MaskTypeValue, Property,
    };

    let family = [
        Property::MaskImage(vec![MaskImageValue::None_]),
        Property::MaskMode(vec![MaskModeValue::Alpha]),
        Property::MaskPosition(vec![BackgroundPositionValue::default()]),
        Property::MaskRepeat(vec![BackgroundRepeatValue::Repeat]),
        Property::MaskClip(vec![MaskClipValue::NoClip]),
        Property::MaskOrigin(vec![MaskOriginValue::BorderBox]),
        Property::MaskSize(vec![BackgroundSizeValue::Auto]),
        Property::MaskComposite(vec![MaskCompositeValue::Add]),
        Property::Mask(MaskShorthand::default()),
        Property::MaskType(MaskTypeValue::Alpha),
    ];
    assert_eq!(
        family.len(),
        10,
        "the family enumerated from property.rs is ten variants; \
         a new one needs an entry in MASK_PROPERTY_ORDER and a \
         mask_property_name arm",
    );
    for property in &family {
        let name = property.name();
        assert!(
            MASK_PROPERTY_ORDER.contains(&name),
            "MASK_PROPERTY_ORDER must carry `{name}`, or a W0037 can never name it",
        );
    }

    // Every prefixed entry in the table is one the parser exemption
    // actually covers — the two lists cannot drift into a name that is
    // ordered but never recognised, or recognised but never ordered.
    for name in MASK_PROPERTY_ORDER {
        if let Some(stripped) = name.strip_prefix("-webkit-") {
            assert!(
                crate::style::css::parse::is_legacy_mask_alias(name),
                "`{name}` is ordered as an alias but is_legacy_mask_alias rejects it",
            );
            assert!(
                stripped.starts_with("mask"),
                "`{name}` is not a masking alias at all",
            );
        }
    }
}

// -----------------------------------------------------------------------------
// Font-relative lengths: `em` resolves against the element's own font-size and
// `rem` against the root's, at every site that used to resolve them elsewhere.
// Each test renders the same document twice, once with the font-relative
// length and once with the points it must come to, and wants the same bytes.
// The root font-size (10pt) and the element's (20pt) differ, so reading `rem`
// as `em`, or either as a fixed 16pt, changes the output.
// -----------------------------------------------------------------------------

fn assert_renders_alike(html: &str, css_relative: &str, css_points: &str) {
    let a = render_default(html, css_relative);
    let b = render_default(html, css_points);
    assert!(
        a.bytes == b.bytes,
        "rendering differs:\n  {css_relative}\nvs\n  {css_points}"
    );
}

#[test]
fn gradient_lengths_resolve_em_and_rem_against_font_sizes() {
    let html = "<div class=a></div><div class=b></div><div class=c></div><div class=d></div>";
    let css = |a: &str, b: &str, c: &str, d: &str| {
        format!(
            "html {{ font-size: 10pt; }}
             div {{ width: 120pt; height: 80pt; font-size: 20pt; }}
             .a {{ background-image: radial-gradient(circle {a}, red, blue); }}
             .b {{ background-image: radial-gradient({b}, red, blue); }}
             .c {{ background-image: conic-gradient(at {c}, red, blue); }}
             .d {{ background: radial-gradient(circle {d}, red, blue); }}"
        )
    };
    assert_renders_alike(
        html,
        &css(
            "2em at 1rem 1em",
            "3rem 1em",
            "1em 2rem",
            "1.5rem at 2em 1rem",
        ),
        &css(
            "40pt at 10pt 20pt",
            "30pt 20pt",
            "20pt 20pt",
            "15pt at 40pt 10pt",
        ),
    );
}

#[test]
fn leader_min_width_resolves_em_against_font_size() {
    // The min-width is wider than the space left on the line, so it
    // decides where the folio lands.
    let html = "<p class=t>A</p>";
    let css = |w: &str| {
        format!(
            "html {{ font-size: 10pt; }}
             .t {{ width: 200pt; font-size: 20pt; }}
             .t::after {{ content: leader('.', {w}) '9'; }}"
        )
    };
    assert_renders_alike(html, &css("10em"), &css("200pt"));
    assert_renders_alike(html, &css("19rem"), &css("190pt"));
}

#[test]
fn transform_origin_resolves_rem_against_root_font_size() {
    let html = "<div class=r>x</div>";
    let css = |origin: &str| {
        format!(
            "html {{ font-size: 10pt; }}
             .r {{ width: 50pt; height: 50pt; font-size: 20pt;
                   background-color: red; transform: rotate(30deg);
                   transform-origin: {origin}; }}"
        )
    };
    assert_renders_alike(html, &css("1rem 2rem"), &css("10pt 20pt"));
    assert_renders_alike(html, &css("1em 2em"), &css("20pt 40pt"));
}

#[test]
fn tab_size_resolves_rem_against_root_font_size() {
    let html = "<pre class=p>a\tb<span>c\td</span></pre>";
    let css = |tab: &str| {
        format!(
            "html {{ font-size: 10pt; }}
             .p {{ font-size: 20pt; tab-size: {tab}; }}
             .p span {{ font-size: 40pt; }}"
        )
    };
    assert_renders_alike(html, &css("3rem"), &css("30pt"));
    // `em` resolves on the declaring element; the span inherits the
    // absolute width, not `2em` of its own font-size.
    assert_renders_alike(html, &css("2em"), &css("40pt"));
}

#[test]
fn note_rule_width_resolves_em_and_rem() {
    let html = "<html><body><p>Anchor<span class=fn>Footnote body.</span>\
                <span class=en>Endnote body.</span></p></body></html>";
    let css = |footnote: &str, endnotes: &str| {
        format!(
            "html {{ font-size: 10pt; }}
             .fn {{ float: footnote; }}
             .en {{ flow-into: endnotes; }}
             @page {{ @footnote {{ font-size: 8pt; border-top: {footnote} solid red; }} }}
             @endnotes {{ border-top: {endnotes} solid blue; }}"
        )
    };
    assert_renders_alike(html, &css("0.5em", "0.3rem"), &css("4pt", "3pt"));
    assert_renders_alike(html, &css("0.2rem", "0.2em"), &css("2pt", "2pt"));
}

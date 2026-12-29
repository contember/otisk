//! Integration tests that re-run every significant code sample from
//! `docs/tutorial.md` as a self-contained test case.
//!
//! Phase 6 Issue 160 (carve-out from Issue 144) shipped
//! [`docs/tutorial.md`](../../../docs/tutorial.md) — a 10-section
//! walkthrough from `git clone` to "I can render my own PDF/X-4". The
//! tutorial's acceptance criterion is that every code sample compiles
//! and renders against the **current** API surface; this integration
//! test is the load-bearing gate that enforces it.
//!
//! ## Mapping back to the tutorial
//!
//! Each `#[test]` here mirrors a numbered tutorial section. When the
//! tutorial moves a snippet, this test moves with it; when the API
//! gains a field or a method, the relevant snippet here gets the same
//! update. Drift between the two is caught the moment CI runs.
//!
//! ## Assertion philosophy
//!
//! Per the Issue 160 brief, these are **smoke tests**, not visual or
//! byte-level snapshots. Each test:
//!
//! 1. Constructs a minimal `RenderOptions` matching the tutorial
//!    snippet (via the same builder chain).
//! 2. Renders via the engine's public surface.
//! 3. Asserts the PDF emerges with the `%PDF` header. That's it.
//!
//! Deeper coverage (CMYK content stream byte-grep, preflight rule
//! matrices, ToUnicode round-trip) lives in the per-feature
//! integration tests (`cmyk_text.rs`, `hello_world.rs`,
//! `pdfx4_strict_conformance.rs`, …). The tutorial-examples gate is
//! the place that proves the **walkthrough still walks**.

use otisk::{
    ColorProfile, DiagCode, Engine, FetchError, FilesystemResolver, InMemoryResolver, Locale,
    Margins, Orientation, PageSize, PreflightLevel, RenderError, ResourceLimits, Severity,
};

/// Common PDF-header prefix every test asserts on. `pdf-writer` emits a
/// 1.7 header regardless of the configured profile / preflight level,
/// so a single constant works for every sample.
const PDF_HEADER: &[u8] = b"%PDF-";

// ---------------------------------------------------------------------
// Section 2 — minimal example
// ---------------------------------------------------------------------

/// Tutorial section 2 — the five-line minimal example. The canonical
/// shape every other snippet builds on.
#[test]
fn section_2_minimal_example_renders() {
    let engine = Engine::builder().build().expect("default builder");
    let result = engine
        .render(
            "<h1>Hello, PDF/X-4</h1><p>Body text.</p>",
            "h1 { font-size: 24pt; } p { font-size: 12pt; }",
        )
        .expect("minimal example must render");
    assert!(result.bytes.starts_with(PDF_HEADER));
}

/// Tutorial section 2 — the determinism sidebar. Two renders of the
/// same `(html, css)` pair must produce byte-identical output. This is
/// the same contract `pipeline_tests::output_is_deterministic_across_runs`
/// pins at the lib boundary; here it's pinned through the tutorial's
/// own code shape.
#[test]
fn section_2_determinism_sidebar_holds() {
    let engine = Engine::builder().build().expect("builder");
    let a = engine.render("<p>hi</p>", "").expect("render a");
    let b = engine.render("<p>hi</p>", "").expect("render b");
    assert_eq!(
        a.bytes, b.bytes,
        "tutorial section 2 determinism sidebar: identical input must \
         produce byte-identical bytes",
    );
}

// ---------------------------------------------------------------------
// Section 3 — RenderOptions field by field
// ---------------------------------------------------------------------

/// Tutorial section 3 — Letter, landscape, non-uniform margins via the
/// typed `Margins::new(top, right, bottom, left)`.
#[test]
fn section_3_page_geometry_letter_landscape() {
    let engine = Engine::builder()
        .with_page_size(PageSize::Letter)
        .with_page_orientation(Orientation::Landscape)
        .with_margins(Margins::new(36.0, 36.0, 54.0, 36.0))
        .build()
        .expect("builder");
    let result = engine
        .render("<p>letter, landscape</p>", "")
        .expect("render");
    assert!(result.bytes.starts_with(PDF_HEADER));
}

/// Tutorial section 3 — millimetre shortcut for uniform margins. The
/// snippet in the tutorial passes `18.0`; we render the same thing
/// here.
#[test]
fn section_3_margins_mm_shortcut() {
    let engine = Engine::builder()
        .with_margins_mm(18.0)
        .build()
        .expect("builder");
    let result = engine.render("<p>18 mm margins</p>", "").expect("render");
    assert!(result.bytes.starts_with(PDF_HEADER));
}

/// Tutorial section 3 — typed locale via `with_locale_typed(Locale::Cs)`.
/// Doesn't change shaping; just diagnostic-message language.
#[test]
fn section_3_locale_typed_cs() {
    let engine = Engine::builder()
        .with_locale_typed(Locale::Cs)
        .build()
        .expect("builder");
    let result = engine
        .render("<p>ahoj</p>", "p { font-size: 12pt; }")
        .expect("render");
    assert!(result.bytes.starts_with(PDF_HEADER));
}

/// Tutorial section 3 — `ResourceLimits` construction. Mirrors the
/// snippet exactly: 10 pages, 5 s, 8 MiB per `data:` URL.
#[test]
fn section_3_resource_limits_struct() {
    let limits = ResourceLimits {
        max_pages: 10,
        max_render_seconds: 5,
        // Cap on a single decoded `data:` URL payload (inline base64 /
        // percent-encoded image, font, ICC profile, …).
        max_data_url_bytes: 8 * 1024 * 1024,
        ..Default::default()
    };
    let engine = Engine::builder()
        .with_resource_limits(limits)
        .build()
        .expect("builder");
    let result = engine.render("<p>bounded</p>", "").expect("render");
    assert!(result.bytes.starts_with(PDF_HEADER));
}

// ---------------------------------------------------------------------
// Section 4 — Asset resolution
// ---------------------------------------------------------------------

/// Tutorial section 4 — `InMemoryResolver` usage. We register a
/// fake-keyed entry (one byte) since the tutorial's `include_bytes!`
/// path doesn't exist in the test crate's filesystem. The render
/// itself never references this URL, so the resolver is wired but
/// inert — exactly the shape a designer would have at the moment of
/// writing the call but before the document references the asset.
#[test]
fn section_4_in_memory_resolver_construction() {
    let mut resolver = InMemoryResolver::new();
    resolver.add("logo.png", vec![0u8; 1]); // placeholder; not fetched
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .expect("builder");
    let result = engine
        .render("<p>resolver wired</p>", "p { font-size: 12pt; }")
        .expect("render");
    assert!(result.bytes.starts_with(PDF_HEADER));
}

/// Tutorial section 4 — `FilesystemResolver` rooted at a temp dir.
/// The tutorial roots at `./assets/`; we root at a temporary directory
/// we know exists (and contains no `Inter.ttf`, so the `@font-face`
/// quietly falls back to the bundled face — and an `E0004 FontNotFound`
/// diagnostic surfaces).
#[test]
fn section_4_filesystem_resolver_construction() {
    let tmp = std::env::temp_dir();
    let resolver = FilesystemResolver::new(&tmp);
    // Sanity check: the configured root is preserved verbatim and
    // exists (we pulled it from `std::env::temp_dir`, which the OS
    // guarantees).
    assert_eq!(resolver.root(), tmp.as_path());
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .expect("builder");
    let result = engine
        .render(
            "<p>hello</p>",
            r#"@font-face { font-family: 'Inter'; src: url('Inter.ttf'); }
               body { font-family: 'Inter'; font-size: 12pt; }"#,
        )
        .expect("render");
    assert!(result.bytes.starts_with(PDF_HEADER));
}

/// Tutorial section 4 — `AssetCache` opt-in via the builder. Wraps an
/// empty `InMemoryResolver`; render is byte-transparent vs. the
/// cache-off path — only the upstream `fetch` count differs (and we
/// don't render anything that fetches here).
#[test]
fn section_4_asset_cache_opt_in() {
    let resolver = InMemoryResolver::new();
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .with_asset_cache(true)
        .build()
        .expect("builder");
    let result = engine.render("<p>cached</p>", "").expect("render");
    assert!(result.bytes.starts_with(PDF_HEADER));
}

/// Tutorial section 4 — the custom-resolver sketch. Re-implements the
/// `TenantResolver` from the tutorial verbatim and renders through it.
#[test]
fn section_4_custom_resolver_implementation() {
    use std::collections::HashMap;

    struct TenantResolver {
        #[allow(dead_code)] // mirrors the tutorial's struct shape
        tenant_id: String,
        base: HashMap<String, Vec<u8>>,
    }
    impl otisk::AssetResolver for TenantResolver {
        fn fetch(&self, url: &str) -> Result<Vec<u8>, FetchError> {
            let scoped = format!("{}/{url}", self.tenant_id);
            self.base.get(&scoped).cloned().ok_or(FetchError::NotFound)
        }
    }

    let resolver = TenantResolver {
        tenant_id: "acme".into(),
        base: HashMap::new(),
    };
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .expect("builder");
    let result = engine
        .render("<p>multi-tenant</p>", "p { font-size: 12pt; }")
        .expect("render");
    assert!(result.bytes.starts_with(PDF_HEADER));
}

// ---------------------------------------------------------------------
// Section 5 — CMYK output + output intent
// ---------------------------------------------------------------------

/// Tutorial section 5 — FOGRA39 selection. Matches the tutorial's
/// `color: cmyk(...)` example.
#[test]
fn section_5_color_profile_fogra39() {
    let engine = Engine::builder()
        .with_color_profile(ColorProfile::Fogra39)
        .build()
        .expect("builder");
    let result = engine
        .render(
            r#"<p style="color: cmyk(0.2, 0.4, 0.6, 0.0)">cmyk text</p>"#,
            "",
        )
        .expect("render");
    assert!(result.bytes.starts_with(PDF_HEADER));
}

/// Tutorial section 5 — SWOP v2 selection. Same shape as FOGRA39; the
/// bundled CGATS001 / SWOP v2 ICC is embedded as `DestOutputProfile`.
#[test]
fn section_5_color_profile_swop_v2() {
    let engine = Engine::builder()
        .with_color_profile(ColorProfile::SwopV2)
        .build()
        .expect("builder");
    let result = engine.render("<p>swop press</p>", "").expect("render");
    assert!(result.bytes.starts_with(PDF_HEADER));
}

// ---------------------------------------------------------------------
// Section 6 — Preflight
// ---------------------------------------------------------------------

/// Tutorial section 6 — `PreflightLevel::Warn` flips the pass on. The
/// engine logs findings to stderr; the render always succeeds.
#[test]
fn section_6_preflight_warn() {
    let engine = Engine::builder()
        .with_preflight(PreflightLevel::Warn)
        .build()
        .expect("builder");
    let result = engine.render("<p>auditable</p>", "").expect("render");
    assert!(result.bytes.starts_with(PDF_HEADER));
}

/// Tutorial section 6: reading preflight findings off the render. At
/// `Fail` a failed rule arrives as `RenderError::Preflight` carrying the
/// report as JSON, at `Warn` as one `W0032 PreflightFindings` diagnostic.
/// The default fixture is clean, so neither fires.
#[test]
fn section_6_preflight_findings_arrive_on_the_render() {
    let engine = Engine::builder()
        .with_preflight(PreflightLevel::Fail)
        .build()
        .expect("builder");
    match engine.render("<p>audited</p>", "") {
        Ok(result) => assert!(result.bytes.starts_with(PDF_HEADER)),
        Err(RenderError::Preflight(json)) => {
            panic!("a clean fixture must pass preflight, got {json}")
        }
        Err(other) => panic!("render failed: {other}"),
    }

    let warn = Engine::builder()
        .with_preflight(PreflightLevel::Warn)
        .build()
        .expect("builder")
        .render("<p>audited</p>", "")
        .expect("render");
    assert!(
        !warn
            .diagnostics
            .iter()
            .any(|d| d.code == DiagCode::PreflightFindings),
        "a clean fixture raises no W0032",
    );
}

// ---------------------------------------------------------------------
// Section 7 — Error handling
// ---------------------------------------------------------------------

/// Tutorial section 7 — `RenderError` exhaustive-style match. The
/// tutorial's match arms use `_` for forward-compat; we mirror that
/// here.
#[test]
fn section_7_render_error_match_shape() {
    let engine = Engine::builder().build().expect("builder");
    match engine.render("<p>ok</p>", "") {
        Ok(result) => {
            assert!(result.bytes.starts_with(PDF_HEADER));
        }
        Err(RenderError::Parse(_))
        | Err(RenderError::Layout(_))
        | Err(RenderError::Font(_))
        | Err(RenderError::Pdf(_))
        | Err(RenderError::ResourceLimit(_))
        | Err(RenderError::Preflight(_)) => {
            panic!("default builder + trivial input must render successfully");
        }
        Err(other) => {
            // `#[non_exhaustive]` defensive arm — must not fire on
            // today's surface.
            panic!("unexpected RenderError variant: {other:?}");
        }
    }
}

/// Tutorial section 7 — walking `result.diagnostics` and matching on
/// `DiagCode::UnknownProperty`. The tutorial uses
/// `totally-made-up-property: 1px` as the trigger.
#[test]
fn section_7_diagnostics_walk_unknown_property() {
    let engine = Engine::builder().build().expect("builder");
    let result = engine
        .render(
            "<p>unknown property</p>",
            "p { totally-made-up-property: 1px; font-size: 12pt; }",
        )
        .expect("render");
    assert!(result.bytes.starts_with(PDF_HEADER));
    assert!(
        result
            .diagnostics
            .iter()
            .any(|d| d.code == DiagCode::UnknownProperty && d.severity == Severity::Warning),
        "tutorial section 7: `totally-made-up-property` must surface \
         an E0003 UnknownProperty diagnostic at Warning severity",
    );
}

// ---------------------------------------------------------------------
// Section 8 — Multi-page layout + @page rules
// ---------------------------------------------------------------------

/// Tutorial section 8 — `@page` rule + three forced page breaks.
/// Three `page-break-before: always` declarations should produce at
/// least three pages; we don't inspect page count here (it's not in
/// the public surface), but the PDF must emerge with the standard
/// header and a non-trivial size.
#[test]
fn section_8_multipage_at_page_with_breaks() {
    let html = r#"
        <h1>Chapter 1</h1>
        <p>First page body.</p>
        <p style="page-break-before: always;">Second page body.</p>
        <p style="page-break-before: always;">Third page body.</p>
    "#;
    let css = r#"
        @page {
            size: A4 portrait;
            margin: 25mm 20mm;
        }
        h1 { font-size: 24pt; }
        p  { font-size: 12pt; }
    "#;
    let engine = Engine::builder().build().expect("builder");
    let result = engine.render(html, css).expect("render");
    assert!(result.bytes.starts_with(PDF_HEADER));
    // Three explicit breaks → the PDF must be larger than a trivial
    // single-page render (~ a few KB). 1 KB is a defensive floor.
    assert!(
        result.bytes.len() > 1_000,
        "tutorial section 8: multi-page output must be larger than 1 KB \
         (got {} bytes)",
        result.bytes.len(),
    );
}

// ---------------------------------------------------------------------
// Section 9 — Debugging with diagnostic codes
// ---------------------------------------------------------------------

/// Tutorial section 9 — severity filtering. The render uses a
/// missing-image URL to trigger `E0011 ImageLoadFailed` (Warning).
#[test]
fn section_9_severity_filtering() {
    let engine = Engine::builder().build().expect("builder");
    let result = engine
        .render(
            r#"<p>missing image: <img src="not-registered.png"></p>"#,
            "p { font-size: 12pt; }",
        )
        .expect("render");
    assert!(result.bytes.starts_with(PDF_HEADER));
    // Counts are exposed for inspection; we don't pin the exact
    // numbers (cascade can emit different counts as the engine
    // evolves), only that the filter operations type-check and run.
    let _errors = result
        .diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .count();
    let _warnings = result
        .diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Warning)
        .count();
    let _infos = result
        .diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Info)
        .count();
}

/// Tutorial section 9 — CLI-style numeric code formatting via
/// `DiagCode::code()` + `DiagCode::fluent_id()`. The trigger is an
/// unknown CSS property, which deterministically surfaces `E0003
/// UnknownProperty` (same shape as the
/// `section_7_diagnostics_walk_unknown_property` test, but here we
/// pin the **numeric / fluent accessor** path the tutorial walks
/// through.)
#[test]
fn section_9_cli_numeric_code_formatting() {
    let engine = Engine::builder().build().expect("builder");
    let result = engine
        .render(
            "<p>weird</p>",
            "p { totally-made-up-property: 1px; font-size: 12pt; }",
        )
        .expect("render");
    assert!(result.bytes.starts_with(PDF_HEADER));
    assert!(
        result
            .diagnostics
            .iter()
            .any(|d| d.code == DiagCode::UnknownProperty),
        "tutorial section 9: `totally-made-up-property` must surface E0003 UnknownProperty",
    );
    // The numeric + fluent forms must both be reachable through the
    // tutorial's chosen accessors.
    for diag in &result.diagnostics {
        let numeric: u32 = diag.code.code();
        let fluent: &'static str = diag.code.fluent_id();
        // Codes are 1-indexed positive integers; fluent ids are
        // kebab-case non-empty strings.
        assert!(numeric > 0);
        assert!(!fluent.is_empty() && !fluent.contains(' '));
    }
}

/// Tutorial section 9 — strict-mode wrapper. Verifies that the
/// `render_strict` shape in the tutorial behaves as documented: it
/// flags **any** Warning-or-Error diagnostic as a failure.
#[test]
fn section_9_strict_mode_wrapper() {
    fn render_strict(html: &str, css: &str) -> Result<Vec<u8>, String> {
        let engine = Engine::builder().build().map_err(|e| e.to_string())?;
        let result = engine.render(html, css).map_err(|e| e.to_string())?;
        if result
            .diagnostics
            .iter()
            .any(|d| matches!(d.severity, Severity::Error | Severity::Warning))
        {
            return Err(format!(
                "strict mode: {} non-info diagnostics",
                result.diagnostics.len(),
            ));
        }
        Ok(result.bytes)
    }
    // Clean input → bytes returned.
    let bytes = render_strict("<p>ok</p>", "p { font-size: 12pt; }").expect("clean");
    assert!(bytes.starts_with(PDF_HEADER));
    // Input with an unknown property → strict mode rejects it.
    let err = render_strict(
        "<p>warned</p>",
        "p { totally-made-up-property: 1px; font-size: 12pt; }",
    );
    assert!(
        err.is_err(),
        "strict mode must reject warning-emitting input"
    );
}

// ---------------------------------------------------------------------
// Section 10 — WASM bridge (Rust-side surface only)
// ---------------------------------------------------------------------

/// Tutorial section 10 — the JS-facing `render_pdf` signature is
/// exercised in `crates/otisk-wasm` + `tests/wasm_parity.rs`; here we
/// pin only the **shared Rust pipeline** the WASM bridge wraps. Both
/// the resolver-less default and the explicit `ColorProfile::Fogra39`
/// path produce bytes through the same `Engine::render` surface the
/// JS `render_pdf` ultimately calls.
#[test]
fn section_10_native_wasm_share_pipeline_default() {
    let engine = Engine::builder().build().expect("builder");
    let result = engine
        .render("<p>hello from the browser</p>", "p { font-size: 12pt; }")
        .expect("render");
    assert!(result.bytes.starts_with(PDF_HEADER));
}

/// Tutorial section 10 — same pipeline with the CMYK profile the JS
/// `render_pdf` call sketched in the tutorial passes as
/// `"fogra39"`.
#[test]
fn section_10_native_wasm_share_pipeline_fogra39() {
    let engine = Engine::builder()
        .with_color_profile(ColorProfile::Fogra39)
        .build()
        .expect("builder");
    let result = engine
        .render("<p>hello from the browser</p>", "p { font-size: 12pt; }")
        .expect("render");
    assert!(result.bytes.starts_with(PDF_HEADER));
}

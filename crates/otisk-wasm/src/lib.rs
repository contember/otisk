//! `wasm-bindgen` wrapper around the otisk rendering pipeline.
//!
//! This crate is the JS-facing surface of [`otisk::Engine`]: it exists so
//! browser hosts (and any other `wasm32-unknown-unknown` runtime that speaks
//! the `wasm-bindgen` ABI) can call into the same render pipeline native
//! callers reach through the `otisk` CLI. The crate itself adds no rendering
//! logic; it is a thin adaptor.
//!
//! ## The JS surface
//!
//! * `render_pdf(html, css, margin_mm, assets?, output_intent?,
//!   conformance?)`. `assets` is a JS object exposing
//!   `fetch(url: string) -> Uint8Array` (or a bare callable of that shape)
//!   that every engine-side fetch goes through; omitted, the engine gets an
//!   empty [`otisk::InMemoryResolver`]. `output_intent` names the
//!   [`otisk::ColorProfile`] (`"srgb"`, `"fogra39"`, `"swop_v2"`;
//!   case-insensitive, `"swop-v2"` / `"swopv2"` accepted) and
//!   `conformance` the [`otisk::ConformanceTarget`] (`"pdfx4"`,
//!   `"pdfa2b"`); the two are independent axes and default to sRGB and
//!   PDF/X-4.
//! * `render_document_pdf`: the same document as an sRGB, PDF/A-2b file;
//!   it takes no intent or conformance argument.
//! * `render_page_rgba` / `page_count` (feature `raster-preview`): the raster
//!   preview. A `RasterResult` carries the pixels and the render's
//!   non-fatal `diagnostics` (a missing `@font-face`, an
//!   undecodable image), so the preview can say what it failed to draw.
//!   `render_page_rgba` throws a plain string on failure;
//!   `render_page_rgba_bounded` adds pixel / page ceilings and throws a
//!   structured `RasterFailure` (`kind`, `message`, `diagnostics`, and
//!   the page count or refused dimensions) instead.
//! * [`OtiskEngine`]: a handle with the same renders as methods plus a font
//!   registry. [`OtiskEngine::register_font`] (`registerFont`) stores the
//!   bytes as given, like [`otisk::EngineBuilder::with_font`];
//!   [`OtiskEngine::try_register_font`] (`tryRegisterFont`) checks them
//!   first and throws if the engine cannot draw with them, like
//!   `try_with_font`. WOFF and WOFF2 are decompressed to sfnt either way. A
//!   font the engine cannot use is also reported on the render as `W0004
//!   FontNotFound`. `fontCount()` counts submissions.
//! * `engineVersion()` / `engineBuild()`: which engine is running
//!   (`docs/versioning.md` §1.4).
//!
//! `registerFont` and `render_page_rgba` keep the contract they shipped
//! with; the checked and structured variants are separate exports because
//! changing what a published export throws or returns breaks existing JS
//! callers (`docs/versioning.md` §2).
//!
//! The `parity_export` feature replaces all of this with raw C-ABI exports
//! (`render_pdf_raw`, `render_pdf_raw_with_assets`,
//! `render_pdf_raw_with_assets_and_profile`, `woff2_decode_raw`) and no
//! wasm-bindgen glue, so `crates/otisk/tests/wasm_parity.rs` can run them
//! under wasmtime and compare against the native output byte for byte.
//!
//! ## Two shipped surfaces
//!
//! The crate builds in two shapes, and the difference is which exports
//! reach JS:
//!
//! | build | `render_pdf` / `renderPdf` | `render_document_pdf` / `renderDocumentPdf` | `render_page_rgba` / `page_count` |
//! |---|---|---|---|
//! | default features | ✅ | ✅ | with `raster-preview` |
//! | `--no-default-features --features raster-preview,document-pdf` | ❌ | ✅ | ✅ |
//!
//! The second row is what CI publishes to npm as `@otisk/preview`. The
//! distinction it protects is about what kind of file a browser can
//! make, not about colour accuracy: the engine is the same pure-Rust
//! code on both targets and `wasm_parity` holds native and WASM PDFs
//! byte-identical. `render_pdf` takes any output intent and any
//! conformance target, so it makes PDF/X-4 print masters; the published
//! bundle carries only the document export, which is always sRGB and
//! always claims PDF/A-2b. Print masters come from `otisk-server` / the
//! `otisk` CLI. `crates/otisk/tests/issue_483_preview_bundle_surface.rs`
//! gates both halves.
//!
//! Nothing else changes shape: the preview build keeps the `OtiskEngine`
//! handle, its font registry, and the version probes.
//!
//! `@otisk/preview/slim` is the second row plus the `external-data` feature.
//! It leaves the large data files out ([`otisk::asset::data`]) and adds
//! `supplyData` and `dataFileNames`; a render that needs a file it was not
//! given throws a `MissingDataError` naming every one it knows of.
//!
//! ## Build
//!
//! See `crates/otisk-wasm/README.md` for the `wasm-pack` recipe and the
//! 5 MB compressed bundle budget (`SPECIFICATION.md` §4.2). The crate also
//! builds for the host triple as a plain `rlib` so `cargo doc` and
//! integration tests can link against it.
//!
//! ## `unsafe_code`
//!
//! The workspace default is `unsafe_code = "deny"`. This crate allows it at
//! the crate root, where the override is visible, for three reasons:
//! `wasm-bindgen`'s attribute macro expands to FFI thunks containing
//! `unsafe` blocks; the `parity_export` functions are `unsafe extern "C"`
//! over raw guest-memory pointers (each documents its `# Safety`
//! contract); and `JsAssetResolver` asserts `Send + Sync`, which holds
//! because a wasm32 module runs single-threaded.

#![allow(unsafe_code)]
#![doc(html_root_url = "https://docs.rs/otisk-wasm/0.0.0")]

// The published bundle is built with wasm SIMD, so the bundle the parity
// gate and the size budget measure must be too. `.cargo/config.toml` sets
// the flag for every wasm32 build; an env `RUSTFLAGS` replaces that list
// instead of extending it, and this turns that silent slowdown into an error.
#[cfg(all(target_arch = "wasm32", not(target_feature = "simd128")))]
compile_error!(
    "otisk-wasm needs wasm SIMD: build with `-C target-feature=+simd128` \
     (set by .cargo/config.toml, but an env RUSTFLAGS overrides it; add the flag there too)"
);

// `Engine` + `AssetResolver` are used by the shared
// `build_engine_with_resolver` helper that backs both production
// surfaces, so they import unconditionally. `FetchError` only matters
// when the wasm-bindgen `JsAssetResolver` is in scope; `InMemoryResolver`
// only matters when the parity-export wire format builds one from the
// asset bundle. Each of the latter two is therefore feature-gated to
// avoid `unused_imports` warnings on the half-built configurations.
#[cfg(any(feature = "bindgen", all(test, feature = "parity_export")))]
use otisk::FetchError;
#[cfg(feature = "parity_export")]
use otisk::InMemoryResolver;
use otisk::{AssetResolver, ColorProfile, ConformanceTarget, Engine};
// `wasm_bindgen` (and `JsValue`) live behind the `bindgen` feature so the
// `parity_export` build (Issue 31) can produce an artefact that omits
// the `wasm-bindgen` crate entirely. Linking the crate at all — even
// without `#[wasm_bindgen]` items active — pulls module-level
// `__wbindgen_describe*` extern imports into the WASM output, which
// then fail to resolve under `wasmtime`.
#[cfg(feature = "bindgen")]
use wasm_bindgen::prelude::*;

/// Build an [`otisk::Engine`] using `margin_mm`, an optional caller-
/// supplied resolver, and an optional output [`ColorProfile`]. Pulled
/// into a helper so the [`render_pdf`] bindgen export and the
/// [`render_pdf_raw`] / `render_pdf_raw_with_assets` /
/// `render_pdf_raw_with_assets_and_profile` parity exports share the
/// exact same builder configuration — any divergence would defeat the
/// wasm-bindgen ↔ parity-export parity story.
///
/// The default resolver is an empty [`InMemoryResolver`] (matches the
/// pre-Issue-115 baseline byte-for-byte). When `resolver` is `Some(...)`,
/// the caller has crossed an [`AssetResolver`] in from JS and the engine
/// uses it for every `@font-face`, `<img>`, `background-image`, and
/// `@color-profile` lookup.
///
/// The default colour profile is [`ColorProfile::default`] (sRGB-only —
/// matches the pre-Issue-116 baseline byte-for-byte). `Some(profile)`
/// flips the engine into the matching output intent (Issue 116).
///
/// The default conformance target is [`ConformanceTarget::default`]
/// (PDF/X-4 — matches the pre-Issue-447 baseline byte-for-byte).
/// `Some(target)` selects the ISO standard the file claims (Issue 447);
/// it is an axis independent of `color_profile`, so every combination is
/// valid. Issue 448 made `Some(ConformanceTarget::PdfA2b)` observable in
/// the emitted identity metadata; `None` and
/// `Some(ConformanceTarget::PdfX4)` remain byte-identical to each other
/// and to the pre-447 baseline, which is why the `wasm_parity` SHA-256
/// corpus is unaffected by this parameter existing.
fn build_engine_with_resolver(
    margin_mm: Option<f32>,
    resolver: Option<Box<dyn AssetResolver>>,
    color_profile: Option<ColorProfile>,
    conformance: Option<ConformanceTarget>,
) -> Result<Engine, otisk::RenderError> {
    build_engine_with_fonts(margin_mm, resolver, color_profile, conformance, &[])
}

/// Issue 464 — same as [`build_engine_with_resolver`] plus a caller-
/// registered font set. Passing an empty slice is byte-identical to the
/// pre-464 path, which is what every free-function export still does.
fn build_engine_with_fonts(
    margin_mm: Option<f32>,
    resolver: Option<Box<dyn AssetResolver>>,
    color_profile: Option<ColorProfile>,
    conformance: Option<ConformanceTarget>,
    fonts: &[otisk::options::RegisteredFont],
) -> Result<Engine, otisk::RenderError> {
    engine_builder_with_fonts(margin_mm, resolver, color_profile, conformance, fonts).build()
}

/// The builder behind [`build_engine_with_fonts`], for the handle, which
/// adds its raster backdrop before building.
fn engine_builder_with_fonts(
    margin_mm: Option<f32>,
    resolver: Option<Box<dyn AssetResolver>>,
    color_profile: Option<ColorProfile>,
    conformance: Option<ConformanceTarget>,
    fonts: &[otisk::options::RegisteredFont],
) -> otisk::EngineBuilder {
    // `None` leaves the margins to the document's `@page`, then the
    // engine default; a number overrides `@page`, as on the server and CLI.
    let mut builder = Engine::builder();
    if let Some(margin_mm) = margin_mm {
        builder = builder.with_margins_mm(margin_mm);
    }
    if !fonts.is_empty() {
        builder = builder.with_registered_fonts(fonts.iter().cloned());
    }
    if let Some(r) = resolver {
        builder = builder.with_asset_resolver(r);
    }
    if let Some(p) = color_profile {
        builder = builder.with_color_profile(p);
    }
    if let Some(c) = conformance {
        builder = builder.with_conformance(c);
    }
    builder
}

/// Issue 116 — parse a UTF-8 string into a [`ColorProfile`] /
/// output-intent variant. Pulled into a helper so the wasm-bindgen
/// [`render_pdf`] surface and the parity-export raw surface share the
/// exact same vocabulary; any drift between the two would be a parity
/// regression dressed up as a parser bug.
///
/// Accepted spellings are documented on [`ColorProfile::parse_lenient`];
/// matching is ASCII case-insensitive and tolerant of the `-` / `_`
/// separator drift `swop-v2` vs `swop_v2` vs `swopv2`. An unknown name
/// returns an `Err` with the message every surface reports: the
/// offending input and [`ColorProfile::NAMES`].
///
/// | input                    | maps to                          |
/// |--------------------------|----------------------------------|
/// | `"srgb"` (any case)      | [`ColorProfile::SrgbOnly`]       |
/// | `"fogra39"` (any case)   | [`ColorProfile::Fogra39`]        |
/// | `"swop_v2"` (any case)   | [`ColorProfile::SwopV2`]         |
/// | `"swop-v2"` (any case)   | [`ColorProfile::SwopV2`]         |
/// | `"swopv2"` (any case)    | [`ColorProfile::SwopV2`]         |
/// | anything else            | `Err(message)`                   |
///
/// The table itself is **not** hand-rolled here any more: it lives on
/// [`ColorProfile::parse_lenient`] in `otisk-options`, and the HTTP
/// server's `POST /render` surface calls the *same* method. That shared
/// method is what makes "preview and final render use one output-intent
/// vocabulary" true by construction rather than by two lookalike parsers
/// (review consolidation). This shim only adapts the shared method's
/// `Option` into the `Err(message)` the wasm-bindgen callers pass on.
///
/// The native `otisk::ColorProfile` enum is deliberately **exhaustive**
/// (no `#[non_exhaustive]` — see the enum's own docs in
/// `otisk-options/src/options.rs`): every variant must map to a concrete
/// PDF `/OutputIntent`, so a future spot-colour variant (Issue 76) *should*
/// force a compile error at each match site rather than fall through
/// silently. Adding one therefore means extending
/// [`ColorProfile::parse_lenient`]'s table once, in that one home crate —
/// which this shim then picks up for free.
// Available in two builds: the production wasm-bindgen surface
// (`bindgen` feature) calls into this parser from `render_pdf`; the
// `parity_export` test build exercises it directly through the
// `issue_116_*` unit tests below. Other build configurations never
// reach the parser, so cfg-gating it to those two prevents a
// `dead_code` warning when the bindgen surface is off.
#[cfg(any(feature = "bindgen", all(test, feature = "parity_export")))]
fn parse_color_profile(name: &str) -> Result<ColorProfile, String> {
    // Delegate the accepted-spellings table to the shared, home-crate
    // parser; map its `None` onto the message the JS caller sees.
    ColorProfile::parse_lenient(name).ok_or_else(|| {
        let names = quoted(ColorProfile::NAMES);
        format!("unknown output_intent {name:?}; accepted: {names}")
    })
}

/// `"a", "b", "c"`: the accepted names, quoted, for an error message.
#[cfg(any(feature = "bindgen", all(test, feature = "parity_export")))]
fn quoted(names: &[&str]) -> String {
    names
        .iter()
        .map(|n| format!("{n:?}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Issue 447 — parse a UTF-8 string into a [`ConformanceTarget`], the
/// ISO standard the emitted file claims. Exactly the same shim shape as
/// [`parse_color_profile`]: the accepted-spellings table lives on
/// [`ConformanceTarget::parse_lenient`] in `otisk-options` and the
/// `otisk --conformance` flag calls that *same* method, so the CLI and the
/// preview surface cannot drift apart on the vocabulary.
///
/// Matching is ASCII case-insensitive and `-` / `_` tolerant.
///
/// | input                      | maps to                          |
/// |----------------------------|----------------------------------|
/// | `"pdfx4"` (any case)       | [`ConformanceTarget::PdfX4`]     |
/// | `"pdf_x4"` / `"pdf-x4"`    | [`ConformanceTarget::PdfX4`]     |
/// | `"pdfa2b"` (any case)      | [`ConformanceTarget::PdfA2b`]    |
/// | `"pdf_a2b"` / `"pdf-a2b"`  | [`ConformanceTarget::PdfA2b`]    |
/// | anything else              | `Err(message)`                   |
///
/// The enum is deliberately exhaustive for the same reason
/// [`ColorProfile`] is — a future PDF/A-1b / PDF/A-4 / PDF/X-1a target
/// must force a compile error at every match site rather than fall
/// through silently.
// Issue 483 — the conformance target governs the emitted PDF's identity
// metadata, so `render_pdf` is its only production caller; the gate must
// track `pdf-export` or a preview-only build trips `dead_code`.
#[cfg(any(
    all(feature = "bindgen", feature = "pdf-export"),
    all(test, feature = "parity_export")
))]
fn parse_conformance(name: &str) -> Result<ConformanceTarget, String> {
    ConformanceTarget::parse_lenient(name).ok_or_else(|| {
        let names = quoted(ConformanceTarget::NAMES);
        format!("unknown conformance {name:?}; accepted: {names}")
    })
}

/// Render an `(html, css)` pair to a PDF/X-4 byte buffer.
///
/// Thin shim over [`otisk::Engine`]: builds an engine with `margin_mm`
/// applied uniformly to all four sides (see
/// [`otisk::EngineBuilder::with_margins_mm`]), then forwards to
/// [`otisk::Engine::render`] and returns [`otisk::RenderResult::bytes`].
///
/// ## Optional asset resolver (Issue 115)
///
/// The `assets` parameter is **optional**. wasm-bindgen surfaces it as
/// a fourth positional argument that the JS caller may omit (older
/// 3-arg call sites — `render_pdf(html, css, margin)` — keep working
/// unchanged) or pass as `null` / `undefined` for the same behaviour.
/// When `assets` is present it must be either:
///
/// - a bare callable: `function(url: string): Uint8Array`, or
/// - an object with the spec'd shape: `{ fetch(url: string): Uint8Array }`.
///
/// Every engine-side asset lookup (`@font-face`, `<img>`,
/// `background-image`, and — Phase 4 — `@color-profile`) is funneled
/// through that callable. If `assets.fetch` returns a non-`Uint8Array`
/// value, throws, or the method doesn't exist, the render fails with
/// [`otisk::FetchError`] surfaced through the usual
/// `JsValue`-stringified error channel.
///
/// ### Why synchronous
///
/// The native [`otisk::AssetResolver::fetch`] signature is synchronous
/// (`SPECIFICATION.md` §3.7); the engine never spins up an async
/// runtime to fetch an asset. Mirroring that on the JS side keeps the
/// byte-identity contract trivial — every fetch returns bytes
/// immediately, with the same byte-for-byte semantics on both sides.
/// A `Promise<Uint8Array>` arm would either (a) require an async
/// engine entry point — out of scope for this issue — or (b) demand
/// host-side blocking that the browser doesn't permit on the main
/// thread. The simpler synchronous arm is the load-bearing acceptance
/// criterion (byte-identical parity for `font_face_load`,
/// `image_embed`, `background_image`) and an async overload can ride
/// on top of it later.
///
/// ## Optional output intent (Issue 116)
///
/// The `output_intent` parameter is **optional**. wasm-bindgen surfaces it
/// as a fifth positional argument that the JS caller may omit (older
/// 3-arg / 4-arg call sites keep working unchanged) or pass as `null` /
/// `undefined` for the same default behaviour. When `output_intent` is
/// present it must be a UTF-8 string naming a known
/// [`otisk::ColorProfile`] variant — see [`parse_color_profile`] for the
/// accepted spellings (`"srgb"`, `"fogra39"`, `"swop_v2"`,
/// case-insensitive). An unknown string surfaces as the usual
/// `JsValue`-stringified error so the JS caller can react.
///
/// ## Diagnostics
///
/// Diagnostics from the render are intentionally dropped on this entry
/// point — the spec deliberately keeps the WASM surface minimal
/// (Issue 30 §"Out of scope"). A richer entry point returning
/// `{ bytes, diagnostics }` is deferred to a future issue once the
/// parity harness has a concrete need for it.
///
/// # Errors
///
/// On any failure inside the pipeline ([`otisk::RenderError`] — HTML/CSS
/// parse errors, layout failures, missing fonts, PDF emit errors, or
/// resource-limit breaches), any failure inside the JS-side
/// resolver, or an unrecognised `output_intent` string, the error is
/// stringified via its `Display` impl and returned as a
/// `JsValue::from_str`. JS sees a plain string error message; richer
/// error objects can land alongside the diagnostic surface later.
///
/// # Parameters
///
/// - `html`: the input HTML source as a UTF-8 string.
/// - `css`: a stylesheet applied after the document's `<style>` elements,
///   so it wins a tie. `<link rel="stylesheet">` is not loaded (`W0040`).
/// - `margin_mm`: uniform page margin applied to all four sides, overriding
///   `@page { margin }`. Unlike the `@otisk/preview` exports this one still
///   takes a plain number: it is a v1.0 anchor symbol and is not in the
///   published package.
/// - `assets` *(optional)*: a `{ fetch(url): Uint8Array }` object or a
///   bare `(url) -> Uint8Array` callable; pass `null` / `undefined` /
///   omit entirely for the empty-resolver baseline (byte-identical to
///   the pre-Issue-115 3-arg call).
/// - `output_intent` *(optional)*: a UTF-8 string naming a known
///   [`otisk::ColorProfile`] variant (`"srgb"`, `"fogra39"`,
///   `"swop_v2"`); pass `null` / `undefined` / omit entirely to keep
///   the engine's default profile ([`ColorProfile::default`] — sRGB).
/// - `conformance` *(optional, Issue 447)*: a UTF-8 string naming a
///   known [`otisk::ConformanceTarget`] variant (`"pdfx4"`, `"pdfa2b"`);
///   pass `null` / `undefined` / omit entirely to keep the engine's
///   default target ([`ConformanceTarget::default`] — PDF/X-4). This is
///   an axis independent of `output_intent`; both may be supplied.
///   Since Issue 448 `"pdfa2b"` is observable in the emitted bytes: the
///   XMP carries the PDF/A identification schema (`pdfaid:part` = 2,
///   `pdfaid:conformance` = B) instead of `pdfxid:GTS_PDFXVersion`, and
///   the OutputIntent subtype becomes `/GTS_PDFA1`.
// `render_pdf` is the production wasm-bindgen surface. Gated behind the
// `bindgen` feature (on by default) so Issue 31's `parity_export` build
// can drop the wasm-bindgen JS glue entirely — the macro expands to
// `extern "C"` thunks that import `__wbindgen_describe*` host symbols,
// which `wasmtime` (the runtime the parity harness uses) cannot resolve
// without the JS shim. The parity build keeps only the raw C-ABI
// `render_pdf_raw` further down.
//
// The 4th, 5th, and 6th arguments are declared as `Option<JsValue>`;
// wasm-bindgen lets the JS caller either omit any trailing argument
// entirely or pass `null` / `undefined`, all of which arrive here as
// `None`. That keeps every existing 3-arg JS call site (Issue 30), every
// existing 4-arg JS call site (Issue 115), and every existing 5-arg call
// site (Issue 116) working unchanged — the literal acceptance criterion
// of Issue 116, extended by Issue 447's 6th `conformance` argument.
//
// Issue 483 — additionally gated on `pdf-export` (a default feature, so
// every existing build keeps it). The published `@otisk/preview` bundle
// builds without it and therefore does NOT carry this export: it takes a
// CMYK output intent and PDF/X-4, i.e. it makes print masters, and those
// come from `otisk-server`. The bundle's PDF export is
// `render_document_pdf` (Issue 489). See the features' rationale in
// `Cargo.toml`.
#[cfg(all(feature = "bindgen", feature = "pdf-export"))]
#[wasm_bindgen]
pub fn render_pdf(
    html: &str,
    css: &str,
    margin_mm: f32,
    assets: Option<JsValue>,
    output_intent: Option<JsValue>,
    conformance: Option<JsValue>,
) -> Result<Vec<u8>, JsValue> {
    // Issue 115 — three `None`-equivalent inputs collapse to the
    // empty-resolver path: the argument was omitted (`None`), or the
    // caller explicitly passed `null` or `undefined`. Any other JS
    // value is treated as a resolver and parsed through `from_js`,
    // which validates the shape and surfaces a typed error.
    let resolver = js_resolver(assets)?;
    // Issue 116 — `output_intent` follows the same `None` / `null` /
    // `undefined` collapse the resolver arm uses. A non-null value
    // must stringify (`as_string`); anything else (a number, object,
    // boolean) is rejected with the usual stringified error.
    let color_profile: Option<ColorProfile> = match output_intent {
        None => None,
        Some(v) if v.is_null() || v.is_undefined() => None,
        Some(v) => {
            let name = v.as_string().ok_or_else(|| {
                JsValue::from_str("output_intent must be a string (e.g. \"srgb\", \"fogra39\")")
            })?;
            Some(parse_color_profile(&name).map_err(|e| JsValue::from_str(&e))?)
        }
    };
    // Issue 447 — same `None` / `null` / `undefined` collapse as the
    // two arms above. An independent axis from `output_intent`: the
    // caller may set either, both, or neither.
    let conformance: Option<ConformanceTarget> = match conformance {
        None => None,
        Some(v) if v.is_null() || v.is_undefined() => None,
        Some(v) => {
            let name = v.as_string().ok_or_else(|| {
                JsValue::from_str("conformance must be a string (e.g. \"pdfx4\", \"pdfa2b\")")
            })?;
            Some(parse_conformance(&name).map_err(|e| JsValue::from_str(&e))?)
        }
    };
    let engine = build_engine_with_resolver(Some(margin_mm), resolver, color_profile, conformance)
        .map_err(|e| JsValue::from_str(&format!("{e}")))?;
    with_data(|| {
        engine
            .render(html, css)
            .map(|r| r.bytes)
            .map_err(|e| JsValue::from_str(&format!("{e}")))
    })
}

// -----------------------------------------------------------------------------
// Issue 489: the free sRGB document PDF
// -----------------------------------------------------------------------------

/// Issue 489: the output intent every `document-pdf` export renders
/// with. Fixed, not a parameter: the whole point of the export is that
/// a browser caller cannot ask it for a CMYK file.
///
/// Under sRGB the engine converts `device-cmyk(...)`, `@color-profile`
/// colours and spot inks to RGB and emits no `/DeviceCMYK` anywhere
/// (Issues 451 / 452), so the file is a consistent RGB document rather
/// than a press file with the press removed.
#[cfg(feature = "document-pdf")]
const DOCUMENT_PDF_PROFILE: ColorProfile = ColorProfile::SrgbOnly;

/// Issue 489: the standard every `document-pdf` export claims.
///
/// PDF/A-2b rather than the engine's PDF/X-4 default, so the free file
/// says what it is. A print shop's preflight reads the `pdfaid:`
/// identification and the `/GTS_PDFA1` output-intent subtype and sees an
/// archival/screen document, not a print master; that is the confusion
/// Issue 483 removed `render_pdf` from the npm bundle to prevent. The
/// sRGB × PDF/A-2b combination is the one `verapdf_pdfa2b` and Issue 449
/// already hold compliant.
#[cfg(feature = "document-pdf")]
const DOCUMENT_PDF_CONFORMANCE: ConformanceTarget = ConformanceTarget::PdfA2b;

/// Render `html` + `css` to a PDF file: sRGB, PDF/A-2b, for screen, email and archive.
///
/// For CMYK PDF/X-4 print masters use `otisk-server` instead; this package does not
/// make them.
///
/// CSS: the document's `<style>` elements apply first, in document order,
/// then `css`, so `css` wins a tie. `<link rel="stylesheet">` is not
/// loaded; it raises the warning `W0040`.
///
/// @param html - The HTML document, or just a body fragment.
/// @param css - A stylesheet applied after the document's `<style>` elements. Pass `""` for none.
/// @param margin_mm - Page margin in millimetres on all four sides. A number overrides `@page { margin }` in the CSS. Pass `null` or `undefined` to let the document's `@page` rule decide (25 mm when it sets none).
/// @param assets - Where fonts and images come from: a function `(url) => Uint8Array` or an object with a `fetch(url)` method. It is called synchronously for every `@font-face` `src`, `<img src>`, `url()` and `@import`; return `undefined` for a miss. Pass `null` when the document needs no external files.
/// @returns The PDF bytes.
/// @throws A string describing why the render failed. Warnings are not returned here;
/// render a page with {@link render_page_rgba} to see them.
// Render an `(html, css)` pair to an **sRGB PDF/A-2b** document.
//
// This is the PDF export the published `@otisk/preview` bundle carries
// (Issue 489): a real, font-embedded, veraPDF-clean PDF for screen,
// email and archive. It is **not** a print master: the output intent
// is always sRGB and the file always claims PDF/A-2b, whatever the
// stylesheet asks for. CMYK output intents, spot separations and
// PDF/X-4 come from `otisk-server` / the `otisk` CLI.
//
// `assets` is the optional `{ fetch(url): Uint8Array }` resolver (or a
// bare `(url) -> Uint8Array` callable) every export here takes; omit
// it, or pass `null`, for the empty-resolver path.
//
// Diagnostics are not returned. The raster preview reports the same
// ones, off the same layout, so a missing font or an undecodable image
// shows up there before anyone exports.
//
// # Errors
//
// A stringified [`otisk::RenderError`], or a resolver that is not a
// callable / `{ fetch }` object, via `JsValue::from_str`.
#[cfg(all(feature = "bindgen", feature = "document-pdf"))]
#[wasm_bindgen]
pub fn render_document_pdf(
    html: &str,
    css: &str,
    margin_mm: Option<f32>,
    assets: Option<JsValue>,
) -> Result<Vec<u8>, JsValue> {
    let engine = build_engine_with_resolver(
        margin_mm,
        js_resolver(assets)?,
        Some(DOCUMENT_PDF_PROFILE),
        Some(DOCUMENT_PDF_CONFORMANCE),
    )
    .map_err(|e| JsValue::from_str(&format!("{e}")))?;
    with_data(|| {
        engine
            .render(html, css)
            .map(|r| r.bytes)
            .map_err(|e| JsValue::from_str(&format!("{e}")))
    })
}

// -----------------------------------------------------------------------------
// Data files the host supplies (`external-data`)
// -----------------------------------------------------------------------------

/// Run one render for a JS export. Every export that lays a document out goes
/// through here: in a build without its data files, a render that needed one
/// it does not have must throw, whatever it returned or failed with.
#[cfg(feature = "bindgen")]
fn with_data<T>(render: impl FnOnce() -> Result<T, JsValue>) -> Result<T, JsValue> {
    if !otisk::asset::data::LEFT_OUT {
        return render();
    }
    let (result, missing) = otisk::asset::data::watch(render);
    if missing.is_empty() {
        return result;
    }
    let error = js_sys::Error::new(&missing_data_message(&missing));
    error.set_name("MissingDataError");
    let names: js_sys::Array = missing
        .iter()
        .map(|item| JsValue::from_str(item.name()))
        .collect();
    // Setting a property on an `Error` made here cannot fail.
    let _ = js_sys::Reflect::set(&error, &JsValue::from_str("missing"), &names);
    Err(error.into())
}

/// What a render that lacks data files says.
#[cfg(any(feature = "bindgen", feature = "parity_export"))]
fn missing_data_message(missing: &[otisk::asset::data::DataItem]) -> String {
    let names: Vec<&str> = missing.iter().map(|item| item.name()).collect();
    format!(
        "this document needs data files that were not supplied: {}",
        names.join(", ")
    )
}

/// Hand the engine one of the data files this build leaves out.
///
/// The bytes are checked against the file this version was built with, and kept
/// until the page or worker ends. Supplying a file again does nothing.
///
/// @param name - The file's name, as in {@link dataFileNames} and in a `MissingDataError`'s `missing`.
/// @param bytes - The file's bytes, unchanged.
/// @throws A string when no file has that name, or when `bytes` are not that file: incomplete, damaged, or from another version of the package.
#[cfg(all(feature = "bindgen", feature = "external-data"))]
#[wasm_bindgen(js_name = supplyData)]
pub fn supply_data(name: &str, bytes: &[u8]) -> Result<(), JsValue> {
    otisk::asset::data::supply(name, bytes).map_err(|e| JsValue::from_str(&e.to_string()))
}

/// The names of all the data files this build leaves out.
#[cfg(all(feature = "bindgen", feature = "external-data"))]
#[wasm_bindgen(js_name = dataFileNames)]
#[must_use]
pub fn data_file_names() -> Vec<String> {
    otisk::asset::data::DataItem::ALL
        .iter()
        .map(|item| item.name().to_owned())
        .collect()
}

// -----------------------------------------------------------------------------
// GH #174: the layout report
// -----------------------------------------------------------------------------

/// Measure where the elements with the given `id`s land: their boxes on each page,
/// every line with its baseline, how far their content overflows, and whether any
/// of it is clipped.
///
/// The result is the same JSON `otisk-server` answers for `format: "layout"`
/// (schema `otisk.layout/1`; the package README lists its fields), so a browser
/// can check a layout without a server. It has no `inputSha256`: that pairs a
/// report with a server-rendered PDF.
///
/// CSS: the document's `<style>` elements apply first, in document order, then
/// `css`, so `css` wins a tie.
///
/// @param html - The HTML document, or just a body fragment.
/// @param css - A stylesheet applied after the document's `<style>` elements. Pass `""` for none.
/// @param ids - The `id` attributes of the elements to measure, at most 512 of them. The report lists them in this order.
/// @param margin_mm - Page margin in millimetres on all four sides. A number overrides `@page { margin }` in the CSS. Pass `null` or `undefined` to let the document's `@page` rule decide (25 mm when it sets none).
/// @param assets - Where fonts and images come from: a function `(url) => Uint8Array` or an object with a `fetch(url)` method. Pass `null` when the document needs no external files.
/// @returns The report as a JSON string; `JSON.parse` it.
/// @throws A string describing why the report could not be made: `ids` is not an array
/// of strings, too many ids or lines, or a render failure.
// GH #174 (WASM step): the layout report, as a JSON string. A thin
// adapter over [`ids_from_js`] and [`layout_report_json`].
#[cfg(feature = "bindgen")]
#[wasm_bindgen]
pub fn layout_report(
    html: &str,
    css: &str,
    #[wasm_bindgen(unchecked_param_type = "string[]")] ids: &JsValue,
    margin_mm: Option<f32>,
    assets: Option<JsValue>,
) -> Result<String, JsValue> {
    let ids = ids_from_js(ids).map_err(|e| JsValue::from_str(&e))?;
    let engine = build_engine_with_resolver(margin_mm, js_resolver(assets)?, None, None)
        .map_err(|e| JsValue::from_str(&format!("{e}")))?;
    with_data(|| layout_report_json(&engine, html, css, ids).map_err(|e| JsValue::from_str(&e)))
}

/// GH #174: the `ids` argument, read without trusting it.
///
/// It arrives as a plain `JsValue` rather than a `Vec<String>` on purpose.
/// wasm-bindgen converts a `Vec<String>` argument with `expect_throw`, after
/// the `OtiskEngine` shim has taken its `&self` borrow: one number in the
/// array threw a JS exception past the Rust drops and left the engine
/// borrowed for good (every later call failed with "recursive use of an
/// object"). It also copied the whole array before the engine's limit
/// applied. Here the length is bounded first and every element is checked,
/// and a bad argument is an ordinary error string. Every JS call here is
/// a binding that catches (`Array.isArray` throws on a revoked Proxy, and
/// the length and elements are read through `Reflect`, so a throwing getter
/// or Proxy trap is caught too): nothing can throw past the borrow.
#[cfg(feature = "bindgen")]
fn ids_from_js(ids: &JsValue) -> Result<Vec<String>, String> {
    let not_an_array = || "ids must be an array of strings".to_owned();
    if !is_array_caught(ids).unwrap_or(false) {
        return Err(not_an_array());
    }
    let len = js_sys::Reflect::get(ids, &JsValue::from_str("length"))
        .ok()
        .and_then(|l| l.as_f64())
        .ok_or_else(not_an_array)?;
    if !(0.0..=otisk::LayoutQuery::MAX_IDS as f64).contains(&len) {
        return Err(format!(
            "layout report too large: layout query names {len} ids, more than the {} allowed",
            otisk::LayoutQuery::MAX_IDS
        ));
    }
    // `len` is a whole number in 0..=512 here: an array's length is.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let len = len as u32;
    (0..len)
        .map(|i| {
            js_sys::Reflect::get_u32(ids, i)
                .ok()
                .and_then(|v| v.as_string())
                .ok_or_else(|| format!("ids[{i}] is not a string"))
        })
        .collect()
}

// GH #174: `Array.isArray` with `catch`. js-sys binds it without one, and
// it throws on a revoked Proxy; see `ids_from_js`.
#[cfg(feature = "bindgen")]
#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = Array, js_name = isArray, catch)]
    fn is_array_caught(value: &JsValue) -> Result<bool, JsValue>;
}

/// GH #174: the layout report for `ids` as the JSON `otisk-server` answers
/// with, or the message the exports throw. An empty list is an empty
/// report, as on the server; the engine bounds the rest (at most
/// [`otisk::LayoutQuery::MAX_IDS`] ids and
/// [`otisk::LayoutQuery::MAX_REPORTED_LINES`] lines).
#[cfg(feature = "bindgen")]
fn layout_report_json(
    engine: &Engine,
    html: &str,
    css: &str,
    ids: Vec<String>,
) -> Result<String, String> {
    engine
        .layout_report(html, css, &otisk::LayoutQuery::ids(ids))
        .map(|report| report.to_json())
        .map_err(|e| format!("{e}"))
}

// -----------------------------------------------------------------------------
// Issue 297: raster preview export
// -----------------------------------------------------------------------------

/// One warning or error a render raised: a missing font, an image it could not decode,
/// a CSS declaration it dropped. The page still renders.
// GH #35: one non-fatal diagnostic the render raised, handed to JS.
//
// The JS-facing projection of [`otisk::Diagnostic`]. The engine's own
// type carries `code`, `severity`, `span`, `message`, `args` and
// `help`; this carries the three fields a preview UI needs to say
// *what* was dropped, plus the source position when the diagnostic has
// one.
//
// `code` is the **stable slug**, `"W0011"`, `"W0004"`, rendered by
// [`otisk::DiagCode`]'s `Display`, the same string
// `docs/diagnostic-codes.md` tabulates and the same one `otisk-server`
// puts on the wire. It is deliberately the branch key: a host switches
// on `"W0011"` rather than matching prose, so a reworded (or
// re-localised) `message` never breaks it.
//
// `severity` is `"error"` / `"warning"` / `"info"`, lower-case, from
// [`otisk::Severity::as_str`], matching the server's JSON exactly so a
// host that already renders diagnostics from the print path can reuse
// the same code for the preview.
//
// `line` / `column` are 1-based and `undefined` when the diagnostic
// does not point at a source location (a font fetch failure references
// the resolver, not a stylesheet line), which is the common case.
#[cfg(all(feature = "bindgen", feature = "raster-preview"))]
#[wasm_bindgen]
#[derive(Clone)]
pub struct RasterDiagnostic {
    code: String,
    severity: String,
    message: String,
    line: Option<u32>,
    column: Option<u32>,
}

#[cfg(all(feature = "bindgen", feature = "raster-preview"))]
#[wasm_bindgen]
impl RasterDiagnostic {
    /// A stable code such as `"W0004"` (font not found) or `"W0011"` (image failed to load).
    /// Branch on this, not on the message.
    // Stable diagnostic slug (`"W0011"`, `"W0004"`, …). Branch on this.
    #[wasm_bindgen(getter)]
    #[must_use]
    pub fn code(&self) -> String {
        self.code.clone()
    }
    /// `"error"`, `"warning"` or `"info"`.
    // `"error"` | `"warning"` | `"info"`.
    #[wasm_bindgen(getter)]
    #[must_use]
    pub fn severity(&self) -> String {
        self.severity.clone()
    }
    /// A human-readable message in English.
    // Human-readable message, already formatted in the engine's active
    // locale. Display it; do not parse it.
    #[wasm_bindgen(getter)]
    #[must_use]
    pub fn message(&self) -> String {
        self.message.clone()
    }
    /// The 1-based line in the source the diagnostic points at, when it has one.
    // 1-based source line, or `undefined` when the diagnostic carries
    // no span.
    #[wasm_bindgen(getter)]
    #[must_use]
    pub fn line(&self) -> Option<u32> {
        self.line
    }
    /// The 1-based column in the source the diagnostic points at, when it has one.
    // 1-based source column (in bytes), or `undefined` when the
    // diagnostic carries no span.
    #[wasm_bindgen(getter)]
    #[must_use]
    pub fn column(&self) -> Option<u32> {
        self.column
    }
}

/// GH #35 — project the engine's diagnostics onto the JS-facing shape.
///
/// One place, so the free [`render_page_rgba`] and
/// [`OtiskEngine::render_page_rgba`] cannot drift in what they report.
#[cfg(all(feature = "bindgen", feature = "raster-preview"))]
fn js_diagnostics(diagnostics: &[otisk::Diagnostic]) -> Vec<RasterDiagnostic> {
    diagnostics
        .iter()
        .map(|d| RasterDiagnostic {
            // `Display` for `DiagCode` is the canonical `W0011` slug.
            code: d.code.to_string(),
            severity: d.severity.as_str().to_owned(),
            message: d.message.clone(),
            line: d.span.map(|s| s.line),
            column: d.span.map(|s| s.column),
        })
        .collect()
}

/// One rendered page: straight (not premultiplied) RGBA pixels, ready for `ImageData`.
// Issue 297: a rasterised page handed back to JS.
//
// `rgba` is straight (non-premultiplied) RGBA8, row-major, top-down:
// exactly the layout an HTML5 `ImageData` / `createImageBitmap`
// expects, so the browser can blit it to a `<canvas>` with no
// per-pixel rework. `width` / `height` are device pixels.
//
// GH #35: `diagnostics` carries the non-fatal diagnostics the render
// raised, so the one surface whose job is to show an author what the
// print artifact will look like can tell them what it failed to draw.
//
// GH #49: `pageCount` is the document's page count, off the **same**
// layout that produced this page. [`otisk::RasterPreview`] has carried
// it since Issue 297 and this struct dropped it, which left a caller
// two bad options: run [`page_count`] as a second full layout pass, or
// discover the count by asking for a page that does not exist and
// reading it off the failure. It is populated by every door, for the
// same reason `diagnostics` is, see [`render_page_rgba`].
#[cfg(all(feature = "bindgen", feature = "raster-preview"))]
#[wasm_bindgen]
pub struct RasterResult {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    diagnostics: Vec<RasterDiagnostic>,
    page_count: u32,
}

#[cfg(all(feature = "bindgen", feature = "raster-preview"))]
impl RasterResult {
    /// GH #49 — project one successful [`otisk::RasterPreview`] onto the
    /// JS-facing shape.
    ///
    /// Every entry point that answers a `RasterResult` builds it here, so
    /// the four doors (free / handle x plain / bounded) cannot drift in
    /// what they report about one render — the drift GH #35 was filed
    /// about, made structurally impossible rather than reviewed for.
    fn from_preview(preview: otisk::RasterPreview) -> Self {
        Self {
            width: preview.page.width_px,
            height: preview.page.height_px,
            rgba: preview.page.rgba,
            diagnostics: js_diagnostics(&preview.diagnostics),
            // A document with more than 4 billion pages is not one this
            // engine laid out; saturating keeps the JS number honest
            // without a fallible getter.
            page_count: u32::try_from(preview.page_count).unwrap_or(u32::MAX),
        }
    }
}

#[cfg(all(feature = "bindgen", feature = "raster-preview"))]
#[wasm_bindgen]
impl RasterResult {
    /// Page width in pixels.
    // Device width in pixels.
    #[wasm_bindgen(getter)]
    #[must_use]
    pub fn width(&self) -> u32 {
        self.width
    }
    /// Page height in pixels.
    // Device height in pixels.
    #[wasm_bindgen(getter)]
    #[must_use]
    pub fn height(&self) -> u32 {
        self.height
    }
    /// The pixels, 4 bytes per pixel, row by row: `new ImageData(new Uint8ClampedArray(rgba), width, height)`.
    // Straight RGBA8 samples (`4 * width * height` bytes). Consumes the
    // buffer into a JS `Uint8Array` (wasm-bindgen copies it across the
    // boundary).
    #[wasm_bindgen(getter)]
    #[must_use]
    pub fn rgba(&self) -> Vec<u8> {
        self.rgba.clone()
    }
    /// Warnings and errors the render raised. Empty when nothing went wrong.
    // GH #35: the non-fatal diagnostics this render raised, in
    // emission order. Empty is the ordinary answer for a clean
    // document; it is *not* the answer a caller used to get for a
    // dirty one.
    //
    // The codes are the same ones the print path reports for the same
    // document, the two share the layout front-end, so a host can
    // render one diagnostics list for both surfaces.
    #[wasm_bindgen(getter)]
    #[must_use]
    pub fn diagnostics(&self) -> Vec<RasterDiagnostic> {
        self.diagnostics.clone()
    }
    /// How many pages the whole document has.
    // GH #49: how many pages the document laid out, measured on the
    // **same** layout that produced this page. A preview building page
    // navigation reads it here instead of calling [`page_count`], which
    // would run the layout front-end a second time.
    #[wasm_bindgen(getter, js_name = pageCount)]
    #[must_use]
    pub fn page_count(&self) -> u32 {
        self.page_count
    }
}

/// The [`otisk::RenderError`] the plain raster exports throw, rebuilt from a
/// raster failure.
///
/// Those exports throw a plain string and have no budget, so a failure is
/// flattened the way the engine's unbudgeted raster path reports it: an
/// out-of-range page becomes [`otisk::RenderError::ResourceLimit`] carrying
/// [`otisk::RasterError`]'s own sentence, and every other failure is the
/// render error it wraps. `TooManyPixels` cannot occur at `u64::MAX` and is
/// flattened the same way. They go through the budgeted method, so a page
/// over the per-axis cap throws its `… exceed the per-axis cap` message
/// (since 3.2; `docs/migration.md` §11.2).
#[cfg(all(feature = "bindgen", feature = "raster-preview"))]
fn unbudgeted_raster_error(failure: otisk::FailedRaster) -> otisk::RenderError {
    match failure.error {
        otisk::RasterError::Render(error) => error,
        other => otisk::RenderError::ResourceLimit(other.to_string()),
    }
}

/// Render one page of `html` + `css` to RGBA pixels, for a `<canvas>` preview.
///
/// CSS: the document's `<style>` elements apply first, in document order,
/// then `css`, so `css` wins a tie. `<link rel="stylesheet">` is not
/// loaded; it raises the warning `W0040`.
///
/// @param html - The HTML document, or just a body fragment.
/// @param css - A stylesheet applied after the document's `<style>` elements. Pass `""` for none.
/// @param margin_mm - Page margin in millimetres on all four sides. A number overrides `@page { margin }` in the CSS. Pass `null` or `undefined` to let the document's `@page` rule decide (25 mm when it sets none).
/// @param assets - Where fonts and images come from: a function `(url) => Uint8Array` or an object with a `fetch(url)` method. It is called synchronously for every `@font-face` `src`, `<img src>`, `url()` and `@import`; return `undefined` for a miss. Pass `null` when the document needs no external files.
/// @param output_intent - The colour profile CMYK colours are previewed through: `"srgb"` (default), `"fogra39"` or `"swop_v2"`. Pass `null` for the default.
/// @param page_index - The page to render, counting from 0.
/// @param scale - Pixels per point: `1` is 72 dpi, `2` is 144 dpi, `dpi / 72` in general.
/// @returns A {@link RasterResult}: `width`, `height`, `rgba`, `pageCount` and the
/// render's `diagnostics`.
/// @throws A string describing why the render failed (for example `page_index` past the
/// last page). Use {@link render_page_rgba_bounded} for a structured error.
// Issue 297: render one page of an `(html, css)` pair to an RGBA8
// bitmap for an HTML5-canvas print preview.
//
// Takes `html`, `css`, `margin_mm`, an optional `assets` resolver and
// an optional `output_intent`, plus `page_index` (0-based) and `scale`
// (pixels-per-point, `scale = dpi / 72`). The
// returned [`RasterResult`] carries the device dimensions, the RGBA
// buffer, and (GH #35) the render's `diagnostics`.
//
// Because the preview reuses the **same** layout the PDF path produces,
// it is guaranteed to match print geometry; only the rasteriser differs
// (tiny-skia here, the press RIP there).
//
// ## GH #35: this free function reports diagnostics too
//
// The issue asked whether this older free export should grow the field
// alongside [`OtiskEngine::render_page_rgba`], or be left as it was.
// It grows it, because the two share **one** [`RasterResult`] type: a
// per-entry-point difference in whether `diagnostics` is populated
// would be indistinguishable, at the call site, from a document that
// genuinely raised nothing, which is a quieter version of the exact
// bug being fixed. Leaving it behind would also make the free function
// the trap for anyone reaching for the simpler-looking export.
//
// The change is additive: the argument list is unchanged, the pixels
// are unchanged, and `width` / `height` / `rgba` read exactly as
// before. A host that never
// touches `.diagnostics` cannot tell the difference.
//
// # Errors
//
// A stringified [`otisk::RenderError`] via `JsValue::from_str`, plus
// an out-of-range `page_index` or degenerate device dimensions.
//
// The **failure** arm of *this* export still carries no diagnostics,
// and still deliberately: the only way to hand a JS caller a list
// alongside a failure is to throw a structured object instead of the
// string this export has always thrown, which breaks every existing
// `catch` in a published npm package. GH #49 supplies them through
// [`render_page_rgba_bounded`] instead, a new door, throwing a
// [`RasterFailure`] that carries `diagnostics`, the page count and the
// refused dimensions. Nothing here changed; a caller opts in by calling
// the other function.
#[cfg(all(feature = "bindgen", feature = "raster-preview"))]
#[wasm_bindgen]
pub fn render_page_rgba(
    html: &str,
    css: &str,
    margin_mm: Option<f32>,
    assets: Option<JsValue>,
    output_intent: Option<JsValue>,
    page_index: usize,
    scale: f32,
) -> Result<RasterResult, JsValue> {
    let resolver = js_resolver(assets)?;
    let color_profile: Option<ColorProfile> = match output_intent {
        None => None,
        Some(v) if v.is_null() || v.is_undefined() => None,
        Some(v) => {
            let name = v.as_string().ok_or_else(|| {
                JsValue::from_str("output_intent must be a string (e.g. \"srgb\", \"fogra39\")")
            })?;
            Some(parse_color_profile(&name).map_err(|e| JsValue::from_str(&e))?)
        }
    };
    // Issue 447 — `None`: the conformance target only governs the PDF's
    // identification metadata, which a raster preview does not carry.
    let engine = build_engine_with_resolver(margin_mm, resolver, color_profile, None)
        .map_err(|e| JsValue::from_str(&format!("{e}")))?;
    // The engine's one raster entry point, with no area budget. The
    // failure is flattened to the string this export throws;
    // see `unbudgeted_raster_error`.
    let preview = with_data(|| {
        engine
            .render_page_rgba_bounded_with_failure_diagnostics(
                html,
                css,
                page_index,
                scale,
                u64::MAX,
            )
            .map_err(unbudgeted_raster_error)
            .map_err(|e| JsValue::from_str(&format!("{e}")))
    })?;
    Ok(RasterResult::from_preview(preview))
}

// -----------------------------------------------------------------------------
// GH #49 — the bounded raster export, whose failures carry diagnostics
// -----------------------------------------------------------------------------

/// What {@link render_page_rgba_bounded} throws when it cannot return a page.
// GH #49: a **failed** bounded raster render, handed to JS.
//
// The JS-facing projection of [`otisk::FailedRaster`], and the error-arm
// counterpart of [`RasterResult`]: `diagnostics` is what the render had
// already raised when it died, the same list [`RasterResult`] would
// have carried had it finished, and the other fields describe the
// failure itself.
//
// ```js
// try {
//   const r = render_page_rgba_bounded(html, css, 20, null, null, 5, 2, 40e6);
// } catch (e) {
//   e.kind;        // "page_out_of_range"
//   e.pageCount;   // 3: the document has three pages, so 5 was never there
//   e.diagnostics; // W0004: the @font-face that never resolved
// }
// ```
//
// ## Only the new door throws this
//
// [`render_page_rgba`] and [`OtiskEngine::render_page_rgba`] throw the
// bare string they have always thrown. A structured throw from an entry
// point that used to throw a string is a JS-visible break for every
// existing `catch` in the published `@otisk/preview` package, which is
// precisely why GH #35 declined to route the failure arm and left this
// as an additive follow-up. Existing callers are untouched; a host that
// wants the list calls the other function.
//
// Argument mistakes are still strings even here: a malformed `assets`
// object, an unknown `output_intent`, a `max_pixels` that is not a
// positive finite number. Those fail before any render starts, so there
// are provably no diagnostics to carry, and a structured object with
// three empty fields would say less than the message does.
//
// ## What it is, in JS terms
//
// A JS `throw` accepts any value, so this is an ordinary object and not
// an `Error`: no `.stack`, and `e instanceof Error` is `false`. It is a
// wasm-bindgen handle like [`RasterResult`], so a host that keeps one
// past the `catch` block frees it the same way.
#[cfg(all(feature = "bindgen", feature = "raster-preview"))]
#[wasm_bindgen]
pub struct RasterFailure {
    kind: &'static str,
    message: String,
    diagnostics: Vec<RasterDiagnostic>,
    page_count: Option<u32>,
    width_px: Option<u32>,
    height_px: Option<u32>,
    max_pixels: Option<f64>,
}

#[cfg(all(feature = "bindgen", feature = "raster-preview"))]
#[wasm_bindgen]
impl RasterFailure {
    /// `"engine_error"`, `"page_out_of_range"` or `"raster_too_large"`.
    // Which of the three failures this is, `"page_out_of_range"`,
    // `"raster_too_large"`, or `"engine_error"`. **Branch on this**,
    // never on the message.
    //
    // The vocabulary is `otisk-server`'s: these are the exact `code`
    // strings its JSON error body carries for the same three answers
    // (`ApiError::code`), for the same reason [`RasterDiagnostic`]
    // reuses its severity spelling, a host that already handles
    // print-path failures handles these with the same code.
    //
    // The distinction is the whole point of [`otisk::RasterError`]: an
    // out-of-range index is the caller's mistake (fix the index), an
    // over-budget raster is a limit (lower the scale), and everything
    // else is a render failure. The plain exports collapse the first two
    // into one prose string a host cannot branch on.
    #[wasm_bindgen(getter)]
    #[must_use]
    pub fn kind(&self) -> String {
        self.kind.to_owned()
    }
    /// A human-readable message in English.
    // The failure's own text, exactly what [`otisk::RasterError`]'s
    // `Display` writes. Display it; branch on [`Self::kind`].
    //
    // It is the same sentence [`render_page_rgba`] throws for the same
    // input, minus one prefix: the plain door has to flatten an
    // out-of-range page into a `RenderError::ResourceLimit`, so its
    // string reads `resource limit exceeded: page_index 5 out of range
    // (document has 3 page(s))`. Here the failure is typed, and an
    // index that does not exist is not a resource limit, so the
    // misleading half is gone. Pinned by
    // `the_message_is_the_sentence_the_string_throw_carries`.
    #[wasm_bindgen(getter)]
    #[must_use]
    pub fn message(&self) -> String {
        self.message.clone()
    }
    /// Warnings the render raised before it failed.
    // The non-fatal diagnostics the render raised **before** it failed,
    // in emission order, the field this whole export exists for.
    //
    // Empty is an ordinary answer: a document that dies before the
    // cascade has genuinely raised nothing yet. It is not the answer a
    // caller used to get for a document that raised plenty.
    #[wasm_bindgen(getter)]
    #[must_use]
    pub fn diagnostics(&self) -> Vec<RasterDiagnostic> {
        self.diagnostics.clone()
    }
    /// How many pages the document has, when layout got that far.
    // How many pages the document actually laid out, present only when
    // [`Self::kind`] is `"page_out_of_range"`, `undefined` otherwise.
    //
    // This is knowable only *after* layout ran, which is why the engine
    // carries it on [`otisk::RasterError::PageOutOfRange`]; a caller who
    // asked for page 5 of a 3-page document could not learn `3` from the
    // old string throw without parsing prose. The index that was refused
    // is not repeated back, the caller passed it.
    #[wasm_bindgen(getter, js_name = pageCount)]
    #[must_use]
    pub fn page_count(&self) -> Option<u32> {
        self.page_count
    }
    /// For `"raster_too_large"`: the width that was refused.
    // Device width the refused request would have produced, in pixels,
    // present only when [`Self::kind`] is `"raster_too_large"`.
    //
    // Reported **before** the pixmap is allocated, so it is a
    // description of what was refused, not of what was spent. With
    // [`Self::max_pixels`] it is what a host needs to retry: the scale
    // that fits is `scale * sqrt(maxPixels / (widthPx * heightPx))`.
    #[wasm_bindgen(getter, js_name = widthPx)]
    #[must_use]
    pub fn width_px(&self) -> Option<u32> {
        self.width_px
    }
    /// For `"raster_too_large"`: the height that was refused.
    // Device height the refused request would have produced, see
    // [`Self::width_px`].
    #[wasm_bindgen(getter, js_name = heightPx)]
    #[must_use]
    pub fn height_px(&self) -> Option<u32> {
        self.height_px
    }
    /// For `"raster_too_large"`: the budget it exceeded. Lower `scale` and retry.
    // The area budget that was exceeded, echoed back, present only when
    // [`Self::kind`] is `"raster_too_large"`.
    //
    // The caller passed it, but a preview typically passes it from
    // config several layers away from the `catch`, and a limit message
    // that names the limit is the difference between "too big" and "too
    // big for *this* budget".
    #[wasm_bindgen(getter, js_name = maxPixels)]
    #[must_use]
    pub fn max_pixels(&self) -> Option<f64> {
        self.max_pixels
    }
}

#[cfg(all(feature = "bindgen", feature = "raster-preview"))]
impl RasterFailure {
    /// GH #49 — project one [`otisk::FailedRaster`] onto the JS-facing
    /// shape, splitting the typed error into `kind` plus the fields that
    /// arm carries.
    ///
    /// Private, and free of [`JsValue`], on purpose: `JsValue::from_str`
    /// **aborts the process** outside wasm, so anything expressed in
    /// terms of a `JsValue` cannot be reached by `cargo test` — and this
    /// is the arm the issue is about. Everything that decides *what the
    /// failure says* therefore lives here, under the host suite, exactly
    /// as GH #29 did with `try_register_font_inner`; the exports are thin
    /// adapters whose only untested statement is the conversion itself.
    fn from_failure(failure: &otisk::FailedRaster) -> Self {
        let base = Self {
            // Overwritten by every arm below except `Render`, which is
            // the "everything else" arm and keeps this spelling.
            kind: "engine_error",
            // The error's own text, verbatim — a host that only logs it
            // reads what the string throw would have said.
            message: failure.error.to_string(),
            diagnostics: js_diagnostics(&failure.diagnostics),
            page_count: None,
            width_px: None,
            height_px: None,
            max_pixels: None,
        };
        match failure.error {
            otisk::RasterError::PageOutOfRange { pages, .. } => Self {
                kind: "page_out_of_range",
                page_count: Some(u32::try_from(pages).unwrap_or(u32::MAX)),
                ..base
            },
            otisk::RasterError::TooManyPixels {
                width_px,
                height_px,
                max_pixels,
            } => Self {
                kind: "raster_too_large",
                width_px: Some(width_px),
                height_px: Some(height_px),
                // The budget arrived as an f64 from JS, so this round
                // trip is exact for every value a caller can have passed.
                max_pixels: Some(max_pixels as f64),
                ..base
            },
            otisk::RasterError::Render(_) => base,
        }
    }
}

/// GH #49 — read the JS `max_pixels` argument as the engine's `u64`
/// budget.
///
/// `null` / `undefined` / omitted means **no area budget**: the engine's
/// `u64::MAX` opt-out, spelled the way JS spells an absent argument, so a
/// host that wants the typed failures without an area cap does not have
/// to invent a sentinel. The per-axis `MAX_RASTER_DIM` cap still applies
/// either way.
///
/// The parameter is `f64` rather than `u64` because wasm-bindgen maps
/// `u64` to `BigInt`: `renderPageRgbaBounded(..., 40e6)` would be a
/// `TypeError` and the caller would have to write `40000000n`. Every
/// budget a browser can afford is far inside `Number.MAX_SAFE_INTEGER`,
/// so nothing is lost.
///
/// # Errors
///
/// The message that becomes the thrown string, for a budget that is not a
/// finite number of at least one pixel. A budget below one pixel cannot
/// be satisfied by any render, so refusing it is a better answer than a
/// guaranteed `raster_too_large`.
#[cfg(all(feature = "bindgen", feature = "raster-preview"))]
fn parse_max_pixels(max_pixels: Option<f64>) -> Result<u64, String> {
    match max_pixels {
        None => Ok(u64::MAX),
        // `as` truncates toward zero and saturates at `u64::MAX`, so a
        // fractional budget floors and an enormous one clamps to the
        // opt-out rather than wrapping.
        Some(v) if v.is_finite() && v >= 1.0 => Ok(v as u64),
        Some(v) => Err(format!(
            "max_pixels must be a finite number of pixels >= 1, or null to opt out of the area budget; got {v}"
        )),
    }
}

/// GH #49 — the bounded render itself, expressed without a [`JsValue`].
///
/// Both bounded doors are adapters over this: they build an engine from
/// their own arguments and hand it here, so they cannot disagree about a
/// render the way the pre-GH-#35 doors disagreed about diagnostics. See
/// [`RasterFailure::from_failure`] for why the `JsValue` stays out.
#[cfg(all(feature = "bindgen", feature = "raster-preview"))]
fn render_page_rgba_bounded_inner(
    engine: &Engine,
    html: &str,
    css: &str,
    page_index: usize,
    scale: f32,
    max_pixels: u64,
) -> Result<RasterResult, RasterFailure> {
    engine
        .render_page_rgba_bounded_with_failure_diagnostics(html, css, page_index, scale, max_pixels)
        .map(RasterResult::from_preview)
        .map_err(|failure| RasterFailure::from_failure(&failure))
}

// GH #49: [`render_page_rgba`] with a pixel budget, and a failure that
// says what the render had already found.
//
// Same arguments as [`render_page_rgba`] plus a trailing `max_pixels`,
// and the same [`RasterResult`] on success. The difference is the
// failure arm: instead of a bare string it throws a [`RasterFailure`]
// carrying `diagnostics`, the `kind` that separates a bad page index
// from an over-budget raster, and whichever of `pageCount` /
// `widthPx` / `heightPx` / `maxPixels` that kind knows.
//
// This is the additive half of GH #49. The engine has answered
// `Result<RasterPreview, FailedRaster>` since Issue 480 and this binding
// called neither it nor the bounded wrapper, so a browser preview, the
// surface whose entire job is to tell an author what the print artifact
// will look like, could say what a *successful* render dropped (GH #35)
// and nothing at all about a failed one. Routing the existing export
// there instead would have meant throwing an object where a string has
// always been thrown, breaking every `catch` in the published
// `@otisk/preview` package. A new door costs those callers nothing.
//
// ## `max_pixels`
//
// Bounds `width x height` and is checked **before the pixmap is
// allocated**, so it is a real memory ceiling rather than a complaint
// about an allocation that already happened, 20 000 x 20 000 clears the
// engine's per-axis cap and is 1.6 GB of RGBA, which is why a host needs
// its own area budget. Pass `null` (or omit it) to opt out and keep only
// the per-axis cap.
//
// # Errors
//
// A [`RasterFailure`] for every failure of the render itself. A
// stringified message, as every other export throws, for the argument
// mistakes that happen first: a malformed `assets` object, an unknown
// `output_intent`, a `max_pixels` that is not a positive finite number,
// or an engine that cannot be built. Those precede the render, so there
// are no diagnostics in existence to carry.
#[cfg(all(feature = "bindgen", feature = "raster-preview"))]
#[wasm_bindgen]
// The argument list is [`render_page_rgba`]'s, verbatim, plus the budget
// this export exists to take — eight rather than seven. Collapsing them
// into an options object would make this the one raster export whose
// call shape does not match its siblings', which costs a reader more
// than the eighth positional argument does.
/// Like {@link render_page_rgba}, with a pixel budget and a structured error.
///
/// CSS: the document's `<style>` elements apply first, in document order,
/// then `css`, so `css` wins a tie. `<link rel="stylesheet">` is not
/// loaded; it raises the warning `W0040`.
///
/// @param html - The HTML document, or just a body fragment.
/// @param css - A stylesheet applied after the document's `<style>` elements. Pass `""` for none.
/// @param margin_mm - Page margin in millimetres on all four sides. A number overrides `@page { margin }` in the CSS. Pass `null` or `undefined` to let the document's `@page` rule decide (25 mm when it sets none).
/// @param assets - Where fonts and images come from: a function `(url) => Uint8Array` or an object with a `fetch(url)` method. It is called synchronously for every `@font-face` `src`, `<img src>`, `url()` and `@import`; return `undefined` for a miss. Pass `null` when the document needs no external files.
/// @param output_intent - The colour profile CMYK colours are previewed through: `"srgb"` (default), `"fogra39"` or `"swop_v2"`. Pass `null` for the default.
/// @param page_index - The page to render, counting from 0.
/// @param scale - Pixels per point: `1` is 72 dpi, `2` is 144 dpi, `dpi / 72` in general.
/// @param max_pixels - Refuse to render a page larger than this many pixels (`width * height`). `null` uses the engine's default budget.
/// @returns A {@link RasterResult}.
/// @throws A {@link RasterFailure} with `kind` (`"engine_error"`, `"page_out_of_range"`
/// or `"raster_too_large"`), a `message`, the `diagnostics` raised before the failure
/// and, where known, `pageCount` and the refused size.
#[allow(clippy::too_many_arguments)]
pub fn render_page_rgba_bounded(
    html: &str,
    css: &str,
    margin_mm: Option<f32>,
    assets: Option<JsValue>,
    output_intent: Option<JsValue>,
    page_index: usize,
    scale: f32,
    max_pixels: Option<f64>,
) -> Result<RasterResult, JsValue> {
    // The argument shape is read exactly as `render_page_rgba` reads it,
    // messages included — the two are the same call with a budget, and a
    // host that swaps one for the other must not have to relearn what a
    // bad `output_intent` says.
    let resolver = js_resolver(assets)?;
    let color_profile: Option<ColorProfile> = match output_intent {
        None => None,
        Some(v) if v.is_null() || v.is_undefined() => None,
        Some(v) => {
            let name = v.as_string().ok_or_else(|| {
                JsValue::from_str("output_intent must be a string (e.g. \"srgb\", \"fogra39\")")
            })?;
            Some(parse_color_profile(&name).map_err(|e| JsValue::from_str(&e))?)
        }
    };
    let max_pixels = parse_max_pixels(max_pixels).map_err(|e| JsValue::from_str(&e))?;
    // Issue 447 — `None`: the conformance target only governs the PDF's
    // identification metadata, which a raster preview does not carry.
    let engine = build_engine_with_resolver(margin_mm, resolver, color_profile, None)
        .map_err(|e| JsValue::from_str(&format!("{e}")))?;
    with_data(|| {
        render_page_rgba_bounded_inner(&engine, html, css, page_index, scale, max_pixels)
            .map_err(JsValue::from)
    })
}

/// Count the pages `html` + `css` lays out to.
///
/// CSS: the document's `<style>` elements apply first, in document order,
/// then `css`, so `css` wins a tie. `<link rel="stylesheet">` is not
/// loaded; it raises the warning `W0040`.
///
/// @param html - The HTML document, or just a body fragment.
/// @param css - A stylesheet applied after the document's `<style>` elements. Pass `""` for none.
/// @param margin_mm - Page margin in millimetres on all four sides. A number overrides `@page { margin }` in the CSS. Pass `null` or `undefined` to let the document's `@page` rule decide (25 mm when it sets none).
/// @param assets - Where fonts and images come from: a function `(url) => Uint8Array` or an object with a `fetch(url)` method. It is called synchronously for every `@font-face` `src`, `<img src>`, `url()` and `@import`; return `undefined` for a miss. Pass `null` when the document needs no external files.
/// @param output_intent - The colour profile CMYK colours are previewed through: `"srgb"` (default), `"fogra39"` or `"swop_v2"`. Pass `null` for the default.
/// @returns The number of pages.
/// @throws A string describing why layout failed.
// Issue 297: number of pages the `(html, css)` pair lays out. Useful
// for a preview's page navigation. Same argument shape as
// [`render_page_rgba`] minus `page_index` / `scale`.
//
// # Errors
//
// A stringified [`otisk::RenderError`] via `JsValue::from_str`.
#[cfg(all(feature = "bindgen", feature = "raster-preview"))]
#[wasm_bindgen]
pub fn page_count(
    html: &str,
    css: &str,
    margin_mm: Option<f32>,
    assets: Option<JsValue>,
    output_intent: Option<JsValue>,
) -> Result<usize, JsValue> {
    let resolver = js_resolver(assets)?;
    let color_profile: Option<ColorProfile> = match output_intent {
        None => None,
        Some(v) if v.is_null() || v.is_undefined() => None,
        Some(v) => {
            let name = v
                .as_string()
                .ok_or_else(|| JsValue::from_str("output_intent must be a string"))?;
            Some(parse_color_profile(&name).map_err(|e| JsValue::from_str(&e))?)
        }
    };
    // Issue 447 — `None`: page count is independent of the claimed
    // conformance target.
    let engine = build_engine_with_resolver(margin_mm, resolver, color_profile, None)
        .map_err(|e| JsValue::from_str(&format!("{e}")))?;
    with_data(|| {
        engine
            .page_count(html, css)
            .map_err(|e| JsValue::from_str(&format!("{e}")))
    })
}

// -----------------------------------------------------------------------------
// Issue 467 — engine version reporting
// -----------------------------------------------------------------------------

/// The otisk engine version this package was built from, e.g. `"3.0.0"`.
// The engine version this WASM bundle was built from.
//
// The counterpart to `otisk-server`'s `GET /healthz`, reading the **same**
// `otisk::ENGINE_VERSION` constant. A host that renders one document two
// ways, this bundle for the browser preview, the server for the print
// PDF, depends on native↔WASM byte parity to make the preview
// trustworthy, and the two are pinned independently (an npm version here,
// an image tag there). Nothing enforced that they match, so a skew voided
// the guarantee silently. Compare this against `/healthz`'s
// `engine_version` at boot and fail loudly instead.
//
// A release build reports the tag (`1.5.0`); a developer or CI build
// reports `<cargo-version>+dev`.
#[cfg(feature = "bindgen")]
#[wasm_bindgen(js_name = engineVersion)]
#[must_use]
pub fn engine_version() -> String {
    otisk::ENGINE_VERSION.to_owned()
}

/// The git commit this package was built from.
// Exact build identity (commit sha) when one was injected at build time,
// else `"unknown"`. Two builds of one tag share a version but not
// necessarily bytes, so this is the stronger parity check.
#[cfg(feature = "bindgen")]
#[wasm_bindgen(js_name = engineBuild)]
#[must_use]
pub fn engine_build() -> String {
    otisk::ENGINE_BUILD.to_owned()
}

// -----------------------------------------------------------------------------
// Issue 464 — persistent handle carrying a font registry
// -----------------------------------------------------------------------------

/// A reusable handle with a page margin and fonts you register once. Its methods take
/// the same arguments as the free functions, minus `margin_mm` (and `output_intent` on
/// the raster methods, which use the default).
// A reusable engine handle that owns its **font registry**.
//
// The free functions above take every input per call, which means a host
// must supply fonts to `render_page_rgba` *and* `page_count`
// independently. Miss one and the two disagree on metrics, pagination
// drifts and nothing fails. Registering on a handle removes the
// possibility: there is one place fonts live, and both methods read it.
//
// ```js
// const engine = new OtiskEngine(25);
// engine.registerFont("Brand", brandBytes);
// const pages = engine.pageCount(html, css, assets);
// const page0 = engine.renderPageRgba(html, css, assets, 0, 2);
// ```
//
// A handle with no registered font behaves exactly like the free
// functions, so the existing exports stay byte-compatible.
//
// GH #29 / GH #62: the accepted containers are `.ttf` / `.otf` /
// `.ttc`, `.woff` and `.woff2` (both WOFF containers are reconstructed
// to the sfnt inside them). Anything
// else is still *registered*: `registerFont` takes the bytes and
// returns, and the render says what it could not draw with through a
// `W0004` diagnostic. `tryRegisterFont` is the same registration with
// the check moved to the call, for a host that would rather fail its
// own provisioning than preview in the fallback. `fontCount()` counts
// submissions, through either door.
#[cfg(feature = "bindgen")]
#[wasm_bindgen]
pub struct OtiskEngine {
    margin_mm: Option<f32>,
    fonts: Vec<otisk::options::RegisteredFont>,
    /// Paint raster pages onto nothing instead of white paper
    /// ([`OtiskEngine::set_transparent_background`]).
    #[cfg_attr(not(feature = "raster-preview"), allow(dead_code))]
    transparent: bool,
}

#[cfg(feature = "bindgen")]
#[wasm_bindgen]
impl OtiskEngine {
    /// Create a handle.
    ///
    /// @param margin_mm - Page margin in millimetres on all four sides. A number overrides `@page { margin }` in the CSS. Pass `null` or `undefined` to let the document's `@page` rule decide (25 mm when it sets none).
    // Create a handle with the given page margin (mm).
    #[wasm_bindgen(constructor)]
    #[must_use]
    pub fn new(margin_mm: Option<f32>) -> Self {
        Self {
            margin_mm,
            fonts: Vec::new(),
            transparent: false,
        }
    }

    /// Paint raster pages onto a transparent canvas instead of white paper.
    ///
    /// Off by default. When on, `renderPageRgba` and `renderPageRgbaBounded` return
    /// pixels no element paints with alpha 0, and translucent paint keeps its alpha
    /// (straight, not premultiplied, RGBA), so one render can be composited over any
    /// background. Whatever the document paints itself, backgrounds included, still
    /// paints. PDF output is unaffected.
    ///
    /// @param transparent - `true` for a transparent canvas, `false` for white paper.
    // Without it a host recovers alpha from two renders, one on black
    // and one on white. The engine knows which pixels it painted, so it
    // can say so in one render.
    #[cfg(feature = "raster-preview")]
    #[wasm_bindgen(js_name = setTransparentBackground)]
    pub fn set_transparent_background(&mut self, transparent: bool) {
        self.transparent = transparent;
    }

    /// Register a font file under the CSS family `family`, so `font-family: family` works
    /// with no `@font-face` rule. Call once per face (regular, bold, italic, ...); weight
    /// and style come from the file. Accepts TTF, OTF, TTC, WOFF and WOFF2.
    ///
    /// Never throws. A file the engine cannot use is reported on every render as a `W0004`
    /// diagnostic. Use {@link OtiskEngine.tryRegisterFont} to find out at the call.
    // Register `bytes` under the CSS family `family`.
    //
    // The face is then usable from HTML text and SVG `<text>` with no
    // `@font-face` rule in the document, by **every** method on this
    // handle. Call once per face (regular, bold, …); weight and style
    // come from each face's own metadata.
    //
    // ## Accepted formats (GH #29)
    //
    // `.ttf` / `.otf` / `.ttc` (sfnt), and `.woff` / `.woff2` (both
    // WOFF containers, whose sfnt is reconstructed and used normally:
    // GH #29 and GH #62 respectively). A `.woff2` is what a font
    // service delivers, so it is usually the only artifact a web
    // project has; it needs no conversion. See [`otisk::text::woff`].
    //
    // ## What happens to bytes this engine cannot use
    //
    // They are **kept**, and every render raises a `W0004 FontNotFound`
    // diagnostic naming the family and the bundled face that took over.
    // Since GH #35 that diagnostic reaches a JS caller through
    // [`RasterResult::diagnostics`], so the failure is *reported*, not
    // merely visible in the output, which is the state GH #29 was filed
    // about, when a registration the engine could not read produced no
    // signal at all and a shipped banner renderer drew the bundled
    // Noto Sans.
    //
    // They are deliberately not silently **dropped**, either: dropping
    // bytes without a signal is the same silence with a smaller
    // footprint, and storing them is what gives the render something to
    // diagnose.
    //
    // ## This call does not throw, for any input
    //
    // That is the contract it shipped with, and the one
    // [`otisk::EngineBuilder::with_font`] keeps on the native side. Use
    // [`Self::try_register_font`] when you want the answer *at the
    // call*, it is the same registration with the check in front of
    // it, and it is an addition rather than a change to this method
    // because making a published export start throwing is a breaking
    // change on two of `docs/versioning.md` §2's triggers at once. See
    // the module docs.
    #[wasm_bindgen(js_name = registerFont)]
    pub fn register_font(&mut self, family: &str, bytes: Vec<u8>) {
        self.push_font(family, bytes);
    }

    /// Like {@link OtiskEngine.registerFont}, but throws a string when the bytes are not a
    /// font the engine can draw with, and registers nothing.
    // GH #29: [`Self::register_font`], but the bytes are **checked
    // here** and a face this engine cannot draw with is refused at the
    // call instead of diagnosed on the render.
    //
    // Same accepted containers (sfnt, `.ttf` / `.otf` / `.ttc`, plus
    // `.woff` and `.woff2`), same family precedence, same
    // weight/style derivation. The only difference is *when you find
    // out*: `registerFont` tells you on the render, through a `W0004`
    // in [`RasterResult::diagnostics`]; this tells you now, by
    // throwing.
    //
    // Reach for it whenever the answer changes what the host does, a
    // service provisioning a brand face wants to fail its own startup,
    // not serve a preview in the fallback. GH #29 was reported by
    // exactly such a host: it registered a WOFF, nothing objected, and
    // the wrong typeface was noticed by eye on the output. It is also
    // what makes [`Self::font_count`] worth asserting on, provision
    // every face through this door and the count is a count of faces
    // the render will use.
    //
    // On a refusal **nothing is stored**, so the handle is left exactly
    // as it was and earlier registrations are undisturbed. Validation
    // is the same set of gates the render applies
    // ([`otisk::text::FontFace::validate`]), so a face accepted here
    // cannot be rejected later, and it borrows the bytes rather than
    // retaining a parsed face, validating a font set does not grow the
    // module's heap by the font set.
    //
    // The native sibling is [`otisk::EngineBuilder::try_with_font`].
    //
    // # Errors
    //
    // Throws a stringified reason: a malformed WOFF / WOFF2
    // container, a malformed font, an `OS/2 fsType=2`
    // restricted-embedding face, or a face with no embeddable outline
    // table (`glyf` / `CFF `).
    #[wasm_bindgen(js_name = tryRegisterFont)]
    pub fn try_register_font(&mut self, family: &str, bytes: Vec<u8>) -> Result<(), JsValue> {
        self.try_register_font_inner(family, bytes)
            .map_err(|e| JsValue::from_str(&e))
    }

    /// How many fonts were submitted through `registerFont` / `tryRegisterFont`.
    // How many faces are registered on this handle, a count of
    // **submissions**, not a count of faces the render can draw with.
    //
    // GH #29: read that literally. [`Self::register_font`] stores
    // whatever bytes it is handed, so this number goes up for a
    // truncated `.woff2` exactly as it does for a `.ttf`, and a face it
    // counts may still
    // fall back at render time with a `W0004 FontNotFound` in
    // [`RasterResult::diagnostics`]. A host asserting *"my provisioning
    // ran"* is answered truthfully here; a host asserting *"my
    // provisioning will draw"* is not, and that gap is the whole of
    // what GH #29 reported, a banner renderer shipped on the strength
    // of this count and found the fallback typeface by eye, on the
    // output.
    //
    // Provision through [`Self::try_register_font`] to close it. That
    // door refuses bytes this engine cannot use and stores nothing on a
    // refusal, so if **every** face on a handle went in through it,
    // this is a count of faces the render will use and the stronger
    // assertion holds.
    #[wasm_bindgen(js_name = fontCount)]
    #[must_use]
    pub fn font_count(&self) -> usize {
        self.fonts.len()
    }

    /// Count the pages, like the free {@link page_count}, with this handle's margin and fonts.
    // Page count for `(html, css)`, see the free [`page_count`].
    //
    // # Errors
    //
    // A stringified [`otisk::RenderError`] via `JsValue::from_str`.
    #[cfg(feature = "raster-preview")]
    #[wasm_bindgen(js_name = pageCount)]
    pub fn page_count(
        &self,
        html: &str,
        css: &str,
        assets: Option<JsValue>,
    ) -> Result<usize, JsValue> {
        let engine = self.engine(assets)?;
        with_data(|| {
            engine
                .page_count(html, css)
                .map_err(|e| JsValue::from_str(&format!("{e}")))
        })
    }

    /// Render one page, like the free {@link render_page_rgba}, with this handle's margin and fonts.
    // Rasterise one page, see the free [`render_page_rgba`].
    //
    // GH #35: the returned [`RasterResult`] carries `diagnostics`;
    // GH #49: and `pageCount`.
    //
    // # Errors
    //
    // A stringified [`otisk::RenderError`] via `JsValue::from_str`,
    // plus an out-of-range `page_index`. The failure arm carries no
    // diagnostics, see the free function for why, and
    // [`Self::render_page_rgba_bounded`] for the door that does.
    #[cfg(feature = "raster-preview")]
    #[wasm_bindgen(js_name = renderPageRgba)]
    pub fn render_page_rgba(
        &self,
        html: &str,
        css: &str,
        assets: Option<JsValue>,
        page_index: usize,
        scale: f32,
    ) -> Result<RasterResult, JsValue> {
        let engine = self.engine(assets)?;
        // GH #35 — same routing as the free function, through the same
        // projection helper, so the handle and the free export cannot
        // report different things about the same document.
        let preview = with_data(|| {
            engine
                .render_page_rgba_bounded_with_failure_diagnostics(
                    html,
                    css,
                    page_index,
                    scale,
                    u64::MAX,
                )
                .map_err(unbudgeted_raster_error)
                .map_err(|e| JsValue::from_str(&format!("{e}")))
        })?;
        Ok(RasterResult::from_preview(preview))
    }

    /// Render one page with a pixel budget, like the free {@link render_page_rgba_bounded}, with this handle's margin and fonts.
    // GH #49: [`Self::render_page_rgba`] with a pixel budget, and a
    // failure that carries the diagnostics the render raised. See the
    // free [`render_page_rgba_bounded`] for the whole story.
    //
    // `max_pixels` is `null` / omitted for "no area budget". The
    // success arm is the same [`RasterResult`] every other door answers.
    //
    // # Errors
    //
    // A [`RasterFailure`] for a failure of the render; a stringified
    // message for the argument mistakes that precede it, exactly as
    // every other method on this handle throws.
    #[cfg(feature = "raster-preview")]
    #[wasm_bindgen(js_name = renderPageRgbaBounded)]
    pub fn render_page_rgba_bounded(
        &self,
        html: &str,
        css: &str,
        assets: Option<JsValue>,
        page_index: usize,
        scale: f32,
        max_pixels: Option<f64>,
    ) -> Result<RasterResult, JsValue> {
        let max_pixels = parse_max_pixels(max_pixels).map_err(|e| JsValue::from_str(&e))?;
        let engine = self.engine(assets)?;
        // The same inner call the free export makes, so the handle and
        // the free door cannot report different things about one render.
        with_data(|| {
            render_page_rgba_bounded_inner(&engine, html, css, page_index, scale, max_pixels)
                .map_err(JsValue::from)
        })
    }

    /// Render `(html, css)` to PDF bytes — see the free `render_pdf`.
    ///
    /// # Errors
    ///
    /// Same channel as every other method on this handle.
    ///
    /// Issue 483 — gated on `pdf-export` for the same reason the free
    /// function is: the published `@otisk/preview` bundle offers the
    /// preview surface only.
    #[cfg(feature = "pdf-export")]
    #[wasm_bindgen(js_name = renderPdf)]
    pub fn render_pdf(
        &self,
        html: &str,
        css: &str,
        assets: Option<JsValue>,
    ) -> Result<Vec<u8>, JsValue> {
        let engine = self.engine(assets)?;
        with_data(|| {
            engine
                .render(html, css)
                .map(|r| r.bytes)
                .map_err(|e| JsValue::from_str(&format!("{e}")))
        })
    }

    /// Render a PDF/A-2b document, like the free {@link render_document_pdf}, with this handle's margin and fonts.
    // Render `(html, css)` to an sRGB PDF/A-2b document with this
    // handle's registered fonts. See the free [`render_document_pdf`].
    //
    // # Errors
    //
    // Same channel as every other method on this handle.
    #[cfg(feature = "document-pdf")]
    #[wasm_bindgen(js_name = renderDocumentPdf)]
    pub fn render_document_pdf(
        &self,
        html: &str,
        css: &str,
        assets: Option<JsValue>,
    ) -> Result<Vec<u8>, JsValue> {
        let engine = self.engine_with(
            assets,
            Some(DOCUMENT_PDF_PROFILE),
            Some(DOCUMENT_PDF_CONFORMANCE),
        )?;
        with_data(|| {
            engine
                .render(html, css)
                .map(|r| r.bytes)
                .map_err(|e| JsValue::from_str(&format!("{e}")))
        })
    }

    /// {@link layout_report} with this engine's registered fonts and margin: where the
    /// elements with the given `id`s land, as the JSON `otisk-server` answers for
    /// `format: "layout"`.
    ///
    /// @param html - The HTML document, or just a body fragment.
    /// @param css - A stylesheet applied after the document's `<style>` elements. Pass `""` for none.
    /// @param ids - The `id` attributes of the elements to measure, at most 512 of them.
    /// @param assets - Where fonts and images come from, as for {@link layout_report}. Pass `null` for none.
    /// @returns The report as a JSON string; `JSON.parse` it.
    /// @throws A string describing why the report could not be made.
    // GH #174: the engine-held twin of the free `layout_report`, so the
    // report sees the same registered fonts as this engine's preview.
    // `ids` is a `JsValue` for the reason [`ids_from_js`] gives.
    #[wasm_bindgen(js_name = layoutReport)]
    pub fn layout_report(
        &self,
        html: &str,
        css: &str,
        #[wasm_bindgen(unchecked_param_type = "string[]")] ids: &JsValue,
        assets: Option<JsValue>,
    ) -> Result<String, JsValue> {
        let ids = ids_from_js(ids).map_err(|e| JsValue::from_str(&e))?;
        self.layout_report_ids(html, css, ids, assets)
    }

    /// Everything [`Self::layout_report`] does once `ids` is read, so a host
    /// test can drive the method itself.
    fn layout_report_ids(
        &self,
        html: &str,
        css: &str,
        ids: Vec<String>,
        assets: Option<JsValue>,
    ) -> Result<String, JsValue> {
        let engine = self.engine(assets)?;
        with_data(|| layout_report_json(&engine, html, css, ids).map_err(|e| JsValue::from_str(&e)))
    }

    /// GH #29 — all of [`Self::try_register_font`]'s behaviour,
    /// expressed without a [`JsValue`].
    ///
    /// The split is not decoration. `JsValue::from_str` **aborts the
    /// process** outside wasm (wasm-bindgen's host stubs are not
    /// callable), so a plain `cargo test` cannot reach the arm of
    /// `try_register_font` that throws — and that arm is the whole of
    /// the loud door. Keeping the decision, the message and the *refusal
    /// to push* on this side of the boundary puts them under the host
    /// test suite, and leaves `try_register_font` a two-line adapter
    /// whose only untested statement is the `JsValue` conversion itself.
    ///
    /// # Errors
    ///
    /// The message that becomes the thrown string, for bytes
    /// [`otisk::text::FontFace::validate`] rejects. On `Err` **nothing
    /// is stored**.
    fn try_register_font_inner(&mut self, family: &str, bytes: Vec<u8>) -> Result<(), String> {
        otisk::text::FontFace::validate(&bytes, 0)
            .map_err(|e| format!("tryRegisterFont(\"{family}\"): {e}"))?;
        self.push_font(family, bytes);
        Ok(())
    }

    /// The storage both registration doors share: `bytes` go onto this
    /// handle's registry under `family`, unvalidated.
    ///
    /// One place, so the two doors cannot drift in *what* they register.
    /// The only difference between them is the check in front of this
    /// call.
    fn push_font(&mut self, family: &str, bytes: Vec<u8>) {
        self.fonts.push(otisk::options::RegisteredFont {
            family: family.to_owned(),
            bytes: std::sync::Arc::new(bytes),
        });
    }

    /// Build a one-shot engine carrying this handle's font registry.
    fn engine(&self, assets: Option<JsValue>) -> Result<Engine, JsValue> {
        self.engine_with(assets, None, None)
    }

    /// [`Self::engine`] with an explicit output intent and conformance
    /// target (Issue 489's document export pins both).
    fn engine_with(
        &self,
        assets: Option<JsValue>,
        color_profile: Option<ColorProfile>,
        conformance: Option<ConformanceTarget>,
    ) -> Result<Engine, JsValue> {
        let builder = engine_builder_with_fonts(
            self.margin_mm,
            js_resolver(assets)?,
            color_profile,
            conformance,
            &self.fonts,
        );
        #[cfg(feature = "raster-preview")]
        let builder = if self.transparent {
            builder.with_raster_backdrop(otisk::page::raster::Backdrop::Transparent)
        } else {
            builder
        };
        builder
            .build()
            .map_err(|e| JsValue::from_str(&format!("{e}")))
    }
}

/// The optional JS resolver argument every export takes: omitted, `null`
/// and `undefined` all mean "no resolver"; anything else must be a
/// callable or a `{ fetch }` object.
#[cfg(feature = "bindgen")]
fn js_resolver(assets: Option<JsValue>) -> Result<Option<Box<dyn AssetResolver>>, JsValue> {
    match assets {
        None => Ok(None),
        Some(v) if v.is_null() || v.is_undefined() => Ok(None),
        Some(v) => Ok(Some(Box::new(JsAssetResolver::from_js(v)?))),
    }
}

// -----------------------------------------------------------------------------
// JS-side AssetResolver bridge
// -----------------------------------------------------------------------------

/// Bridge that adapts a JS-side `{ fetch(url): Uint8Array }` object to
/// the engine's [`otisk::AssetResolver`] trait.
///
/// Holds onto the JS object's `fetch` method as a [`js_sys::Function`]
/// and invokes it synchronously on every engine-side `fetch` call.
/// `Uint8Array` returns are copied into a `Vec<u8>` before crossing back
/// into Rust; anything else (a thrown exception, a non-`Uint8Array`
/// return value, `undefined`) is mapped to [`FetchError`].
///
/// ## `Send + Sync`
///
/// [`AssetResolver`] is `Send + Sync` so a multi-threaded host can share
/// an [`otisk::Engine`] across threads. WASM is single-threaded by the
/// `wasm32-unknown-unknown` target's spec, so a `JsValue` cannot be sent
/// across threads — but the engine inside a WASM module never *is*
/// shared across threads. Declaring `unsafe impl Send + Sync` here is
/// the established pattern for crossing JS values into a `Send + Sync`
/// trait inside a wasm-bindgen module: the unsafety is bounded by the
/// single-threaded execution model the runtime guarantees.
#[cfg(feature = "bindgen")]
struct JsAssetResolver {
    fetch: js_sys::Function,
}

#[cfg(feature = "bindgen")]
// SAFETY: WASM modules execute single-threaded under the
// `wasm32-unknown-unknown` ABI; the engine never actually moves
// `JsAssetResolver` between threads. Asserting `Send + Sync` here is
// the well-known wasm-bindgen workaround for plumbing a `JsValue` into
// a `Send + Sync` trait object.
unsafe impl Send for JsAssetResolver {}
#[cfg(feature = "bindgen")]
// SAFETY: see `Send` impl above.
unsafe impl Sync for JsAssetResolver {}

#[cfg(feature = "bindgen")]
impl JsAssetResolver {
    /// Extract the `fetch` function off the JS object. Accepts either a
    /// bare callable (`function fetch(url){...}`) or an object with a
    /// `fetch` method (the spec'd shape, matching
    /// `{ fetch(url): Uint8Array }`).
    fn from_js(assets: JsValue) -> Result<Self, JsValue> {
        // Bare callable arm: caller passed a `(url) -> Uint8Array`
        // function directly. Treat it as the fetch method.
        if assets.is_function() {
            return Ok(Self {
                fetch: assets.unchecked_into(),
            });
        }
        // Object-with-`fetch` arm: pull the method off. This is the
        // shape the issue spec calls out as the public contract —
        // `assets: { fetch(url): Uint8Array }`.
        let fetch_val = js_sys::Reflect::get(&assets, &JsValue::from_str("fetch"))
            .map_err(|_| JsValue::from_str("asset resolver: missing `fetch` property"))?;
        if !fetch_val.is_function() {
            return Err(JsValue::from_str(
                "asset resolver: `fetch` is not a function",
            ));
        }
        Ok(Self {
            fetch: fetch_val.unchecked_into(),
        })
    }
}

#[cfg(feature = "bindgen")]
impl AssetResolver for JsAssetResolver {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, FetchError> {
        let arg = JsValue::from_str(url);
        let returned = match self.fetch.call1(&JsValue::NULL, &arg) {
            Ok(v) => v,
            // A JS-side throw (e.g. `throw new Error("not found")`)
            // surfaces as `Err(JsValue)`. The engine's FetchError doesn't
            // carry a typed sub-error today, so we stringify into
            // `IoError` — keeping the message on the diagnostic path
            // without inventing a new variant.
            Err(e) => {
                let msg = e
                    .as_string()
                    .or_else(|| js_sys::JSON::stringify(&e).ok().and_then(|s| s.as_string()))
                    .unwrap_or_else(|| "<unstringifiable error>".to_owned());
                return Err(FetchError::IoError(msg));
            }
        };
        if returned.is_null() || returned.is_undefined() {
            return Err(FetchError::NotFound);
        }
        let array = returned.dyn_into::<js_sys::Uint8Array>().map_err(|_| {
            FetchError::IoError("resolver.fetch did not return a Uint8Array".to_owned())
        })?;
        // `to_vec` copies the bytes into a fresh `Vec<u8>` so no
        // reference to the JS heap escapes.
        Ok(array.to_vec())
    }
}

// -----------------------------------------------------------------------------
// Issue 31: parity export
// -----------------------------------------------------------------------------
//
// The `parity_export` feature emits a parallel **raw C-ABI** entry point —
// `render_pdf_raw` — that has no `wasm-bindgen` surface. The motivation is
// surgical: the integration test at
// `crates/otisk/tests/wasm_parity.rs` drives the WASM artefact from
// `wasmtime`, and `wasmtime` (used standalone, without the wasm-bindgen JS
// glue or `wasi`) does not satisfy the `__wbindgen_*` host imports that the
// `#[wasm_bindgen] render_pdf` thunk pulls in. Instead of linking the JS
// shim, we hand the guest a single export with a tight wire format:
//
//   render_pdf_raw(
//       html_ptr: i32, html_len: i32,
//       css_ptr:  i32, css_len:  i32,
//       margin_mm: f32,
//       out_ptr:   i32,   // where the host wants the result written
//       out_cap:   i32,   // upper bound on bytes we may write at out_ptr
//   ) -> i32              // bytes written; negative => error code
//
// The output layout at `out_ptr` is:
//
//   [0..4)              status: i32 little-endian (0 = ok, 1 = error)
//   [4..8)              payload length: u32 little-endian
//   [8..8+payload_len)  payload: PDF bytes on success, UTF-8 error text on failure
//
// Returns the *total* number of bytes written (8 + payload_len) on success,
// `-1` if the output buffer is too small (the host can grow guest memory
// and retry), or `-2` if the input pointers / lengths are obviously invalid.
//
// **Wire-format stability is not a public contract.** `parity_export` is an
// internal harness surface; the wasm-bindgen `render_pdf` above remains the
// only API browser hosts should rely on.
//
// Issue 115 adds a sibling export — `render_pdf_raw_with_assets` — that
// extends the wire format with a pre-serialised asset bundle so the
// wasm-parity harness can register fixture bytes on the WASM side without
// needing the wasm-bindgen JS glue. The original `render_pdf_raw` stays
// untouched (and continues to feed an empty resolver) so every existing
// fixture's SHA-256 baseline holds.
//
// Choice: the two raw exports stay as a **pair** rather than collapsing
// into a single 9-arg export. The raw surface is harness-internal (not
// part of the JS public contract Issue 115 binds), so its naming is
// flexible — but keeping the split preserves the 7-arg `render_pdf_raw`
// wire format unchanged, which means every no-asset fixture in the
// parity harness stays on its byte-identical Issue 31 baseline path with
// zero churn. A unified raw export would force the harness to pass
// `(assets_off=0, assets_len=0)` for every no-asset fixture and rely on
// `parse_asset_bundle`'s empty-slice arm — same observable behaviour,
// but a wider blast radius for one cosmetic win.

/// Raw C-ABI render export for the parity harness. See the module-level
/// `parity_export` block above for the wire format.
///
/// # Safety
///
/// The caller (a wasmtime host) must guarantee:
/// - `html_ptr` / `html_len` and `css_ptr` / `css_len` describe valid,
///   initialised, `'static`-lifetime byte slices inside the guest's linear
///   memory, **and** the bytes are valid UTF-8.
/// - `out_ptr` / `out_cap` describe a writable region inside the guest's
///   linear memory that does not overlap with the input slices.
///
/// Both invariants are trivially upheld by the harness because it allocates
/// the buffers above `__heap_base` itself. We re-state them here so a
/// future caller (e.g. a fuzzer that drives the same export) has a
/// canonical reference.
#[cfg(feature = "parity_export")]
#[no_mangle]
pub unsafe extern "C" fn render_pdf_raw(
    html_ptr: i32,
    html_len: i32,
    css_ptr: i32,
    css_len: i32,
    margin_mm: f32,
    out_ptr: i32,
    out_cap: i32,
) -> i32 {
    // Phase-1-style defensive bounds check: anything obviously wrong → -2.
    // We do not try to validate that the pointers fall inside guest memory
    // (the guest *is* the address space) — only that they are non-negative
    // and the lengths are non-negative.
    if html_ptr < 0 || html_len < 0 || css_ptr < 0 || css_len < 0 || out_ptr < 0 || out_cap < 8 {
        return -2;
    }

    // SAFETY: invariants documented on the function. We immediately copy
    // the bytes into owned `String`s so no reference outlives the call.
    let html_bytes =
        unsafe { core::slice::from_raw_parts(html_ptr as usize as *const u8, html_len as usize) };
    let css_bytes =
        unsafe { core::slice::from_raw_parts(css_ptr as usize as *const u8, css_len as usize) };
    let html = match core::str::from_utf8(html_bytes) {
        Ok(s) => s,
        Err(_) => return write_error(out_ptr, out_cap, "html is not valid UTF-8"),
    };
    let css = match core::str::from_utf8(css_bytes) {
        Ok(s) => s,
        Err(_) => return write_error(out_ptr, out_cap, "css is not valid UTF-8"),
    };

    render_and_pack(html, css, margin_mm, None, None, out_ptr, out_cap)
}

/// GH #62 — raw C-ABI WOFF2 → sfnt export, for the native↔WASM
/// determinism gate.
///
/// The WOFF2 decoder (`otisk_text::woff2`) is a new *format* decoder on
/// the engine's input path, and every codec here has to clear the same
/// bar: the same bytes in must give the same bytes out on
/// `wasm32-unknown-unknown` as on the host. `render_pdf_raw` cannot
/// carry that question — it takes no font — so the decoder gets its own
/// one-line export and `tests/wasm_parity.rs` runs the corpus through
/// both sides.
///
/// Wire format, deliberately the simplest thing that answers the
/// question: the container at `in_ptr` / `in_len` goes in, the
/// reconstructed sfnt is written at `out_ptr`, and the return value is
/// the number of bytes written. Negative means nothing was written:
///
/// | value | meaning |
/// |---|---|
/// | `-1` | the bytes are not a WOFF2 this decoder accepts |
/// | `-2` | a pointer or length argument was negative |
/// | `-3` | the reconstruction does not fit in `out_cap` |
///
/// # Safety
///
/// The caller must guarantee that `in_ptr` / `in_len` describe an
/// initialised byte range inside the guest's linear memory and that
/// `out_ptr` / `out_cap` describe a writable range that does not
/// overlap it. The harness upholds both by carving the regions above
/// `__heap_base` itself.
#[cfg(feature = "parity_export")]
#[no_mangle]
pub unsafe extern "C" fn woff2_decode_raw(
    in_ptr: i32,
    in_len: i32,
    out_ptr: i32,
    out_cap: i32,
) -> i32 {
    if in_ptr < 0 || in_len < 0 || out_ptr < 0 || out_cap < 0 {
        return -2;
    }
    // SAFETY: invariants documented on the function; the bytes are read
    // into an owned `Vec` before anything else happens, so no reference
    // outlives the call.
    let input =
        unsafe { core::slice::from_raw_parts(in_ptr as usize as *const u8, in_len as usize) };
    let Ok(sfnt) = otisk::text::woff2::decode_woff2(input) else {
        return -1;
    };
    if sfnt.len() > out_cap as usize {
        return -3;
    }
    // SAFETY: as above — `out_ptr .. out_ptr + sfnt.len()` is inside the
    // caller-provided output region, which does not overlap the input.
    let out = unsafe { core::slice::from_raw_parts_mut(out_ptr as usize as *mut u8, sfnt.len()) };
    out.copy_from_slice(&sfnt);
    sfnt.len() as i32
}

/// Issue 115 — raw C-ABI render export with a pre-serialised asset
/// bundle. Identical to [`render_pdf_raw`] except for two extra
/// parameters (`assets_ptr` / `assets_len`) pointing at the bundle and
/// an extended wire-format on the input side. Output wire-format is
/// unchanged.
///
/// ## Asset bundle wire format
///
/// The bundle is a flat little-endian byte stream:
///
///   [0..4)    u32 entry count (N)
///   then N repeated entries, each:
///       u32 url length
///       url bytes (UTF-8)
///       u32 payload length
///       payload bytes
///
/// On parse failure the function writes an error payload to the output
/// buffer (status = 1) and returns the total bytes written — the same
/// channel `render_pdf_raw` uses for engine errors.
///
/// # Safety
///
/// Same as [`render_pdf_raw`], plus: `assets_ptr` / `assets_len`
/// describe a readable, initialised byte slice inside guest memory
/// that does not overlap with the input strings or the output buffer.
#[cfg(feature = "parity_export")]
#[no_mangle]
pub unsafe extern "C" fn render_pdf_raw_with_assets(
    html_ptr: i32,
    html_len: i32,
    css_ptr: i32,
    css_len: i32,
    margin_mm: f32,
    assets_ptr: i32,
    assets_len: i32,
    out_ptr: i32,
    out_cap: i32,
) -> i32 {
    if html_ptr < 0
        || html_len < 0
        || css_ptr < 0
        || css_len < 0
        || assets_ptr < 0
        || assets_len < 0
        || out_ptr < 0
        || out_cap < 8
    {
        return -2;
    }
    // SAFETY: same invariants as `render_pdf_raw`; the host carves these
    // regions out of the guest's linear memory itself.
    let html_bytes =
        unsafe { core::slice::from_raw_parts(html_ptr as usize as *const u8, html_len as usize) };
    let css_bytes =
        unsafe { core::slice::from_raw_parts(css_ptr as usize as *const u8, css_len as usize) };
    let assets_bytes = unsafe {
        core::slice::from_raw_parts(assets_ptr as usize as *const u8, assets_len as usize)
    };
    let html = match core::str::from_utf8(html_bytes) {
        Ok(s) => s,
        Err(_) => return write_error(out_ptr, out_cap, "html is not valid UTF-8"),
    };
    let css = match core::str::from_utf8(css_bytes) {
        Ok(s) => s,
        Err(_) => return write_error(out_ptr, out_cap, "css is not valid UTF-8"),
    };

    let resolver = match parse_asset_bundle(assets_bytes) {
        Ok(r) => r,
        Err(msg) => return write_error(out_ptr, out_cap, &format!("asset bundle: {msg}")),
    };

    render_and_pack(
        html,
        css,
        margin_mm,
        Some(Box::new(resolver)),
        None,
        out_ptr,
        out_cap,
    )
}

/// Issue 116 — raw C-ABI render export with a pre-serialised asset
/// bundle AND a [`ColorProfile`] discriminator. Identical to
/// [`render_pdf_raw_with_assets`] except for one extra `u32`
/// (`profile_code`): `0` selects [`ColorProfile::SrgbOnly`] (the
/// default — byte-identical to `render_pdf_raw_with_assets` for any
/// input), `1` selects [`ColorProfile::Fogra39`], `2` selects
/// [`ColorProfile::SwopV2`]. Any other value is an error (status = 1).
///
/// ## Why a third raw export rather than widening the existing two
///
/// Same trade-off the Issue 115 doc-comment block calls out for the
/// asset bundle: the parity harness is internal so the wire format is
/// flexible, but keeping the existing exports' wire formats unchanged
/// means every no-profile fixture stays on its byte-identical
/// Issue-31 / Issue-115 baseline path with zero churn. A unified
/// "everything" export would force every no-asset / no-profile fixture
/// to pass `(assets_off=0, assets_len=0, profile_code=0)` and rely on
/// the helper's "all-defaults" arm — same observable behaviour, but a
/// wider blast radius for one cosmetic win.
///
/// ## Profile-code wire format
///
/// `profile_code` is a `u32` so the host can pass the bare integer
/// without a length prefix. We deliberately do NOT use a string here
/// (the wasm-bindgen `render_pdf` surface above uses a string because
/// JS callers are the public audience); the raw export is internal,
/// so the integer-discriminator form keeps the wire-format decoder
/// branch-free.
///
/// # Safety
///
/// Same as [`render_pdf_raw_with_assets`]; the host carves the input /
/// output regions out of the guest's linear memory itself.
#[cfg(feature = "parity_export")]
#[no_mangle]
pub unsafe extern "C" fn render_pdf_raw_with_assets_and_profile(
    html_ptr: i32,
    html_len: i32,
    css_ptr: i32,
    css_len: i32,
    margin_mm: f32,
    assets_ptr: i32,
    assets_len: i32,
    profile_code: u32,
    out_ptr: i32,
    out_cap: i32,
) -> i32 {
    if html_ptr < 0
        || html_len < 0
        || css_ptr < 0
        || css_len < 0
        || assets_ptr < 0
        || assets_len < 0
        || out_ptr < 0
        || out_cap < 8
    {
        return -2;
    }
    // SAFETY: same invariants as `render_pdf_raw`; the host carves these
    // regions out of the guest's linear memory itself.
    let html_bytes =
        unsafe { core::slice::from_raw_parts(html_ptr as usize as *const u8, html_len as usize) };
    let css_bytes =
        unsafe { core::slice::from_raw_parts(css_ptr as usize as *const u8, css_len as usize) };
    let assets_bytes = unsafe {
        core::slice::from_raw_parts(assets_ptr as usize as *const u8, assets_len as usize)
    };
    let html = match core::str::from_utf8(html_bytes) {
        Ok(s) => s,
        Err(_) => return write_error(out_ptr, out_cap, "html is not valid UTF-8"),
    };
    let css = match core::str::from_utf8(css_bytes) {
        Ok(s) => s,
        Err(_) => return write_error(out_ptr, out_cap, "css is not valid UTF-8"),
    };

    let resolver: Option<Box<dyn AssetResolver>> = if assets_bytes.is_empty() {
        // Empty bundle → no resolver. Keep the engine on the
        // default-resolver path; the `render_pdf_raw` path's
        // baseline does not engage the in-memory resolver either, so
        // an empty bundle here stays byte-equivalent to a render
        // with no resolver at all (the `with_assets` path passes a
        // non-`None` resolver even for an empty bundle, which IS
        // observably different — but `with_assets_and_profile` only
        // exists for fixtures that need at least one of the
        // crossings; the all-defaults arm is for the inert "both
        // crossings are no-ops" smoke-test case).
        None
    } else {
        match parse_asset_bundle(assets_bytes) {
            Ok(r) => Some(Box::new(r)),
            Err(msg) => return write_error(out_ptr, out_cap, &format!("asset bundle: {msg}")),
        }
    };

    let color_profile = match profile_code {
        0 => None, // sRGB default — byte-identical to no profile call.
        1 => Some(ColorProfile::Fogra39),
        2 => Some(ColorProfile::SwopV2),
        other => {
            return write_error(
                out_ptr,
                out_cap,
                &format!("unknown profile_code {other} (accepted: 0=srgb, 1=fogra39, 2=swop_v2)"),
            );
        }
    };

    render_and_pack(
        html,
        css,
        margin_mm,
        resolver,
        color_profile,
        out_ptr,
        out_cap,
    )
}

/// Shared render + pack-into-out-buffer body used by all three raw
/// exports. Pulled out so the surfaces stay byte-identical for any
/// input that does not differ on either crossing — the only difference
/// is whether `resolver` / `color_profile` is `Some` or `None`.
#[cfg(feature = "parity_export")]
fn render_and_pack(
    html: &str,
    css: &str,
    margin_mm: f32,
    resolver: Option<Box<dyn AssetResolver>>,
    color_profile: Option<ColorProfile>,
    out_ptr: i32,
    out_cap: i32,
) -> i32 {
    // Issue 447 — `None` keeps every raw parity export on the engine
    // default (`ConformanceTarget::PdfX4`). The three raw exports'
    // wire formats are unchanged, which is what pins the `wasm_parity`
    // SHA-256 corpus across this issue.
    let engine = match build_engine_with_resolver(Some(margin_mm), resolver, color_profile, None) {
        Ok(e) => e,
        Err(e) => return write_error(out_ptr, out_cap, &format!("{e}")),
    };
    let (result, missing) = otisk::asset::data::watch(|| engine.render(html, css));
    if !missing.is_empty() {
        return write_error(out_ptr, out_cap, &missing_data_message(&missing));
    }
    match result {
        Ok(r) => write_payload(out_ptr, out_cap, &r.bytes),
        Err(e) => write_error(out_ptr, out_cap, &format!("{e}")),
    }
}

/// Pack `[status=0][len][payload]` into the guest buffer at `out_ptr`.
/// Returns the total bytes written, or -1 if they do not fit.
#[cfg(feature = "parity_export")]
fn write_payload(out_ptr: i32, out_cap: i32, payload: &[u8]) -> i32 {
    let total = 8 + payload.len();
    if total > out_cap as usize {
        return -1;
    }
    // SAFETY: we just checked `total <= out_cap` and the caller asserted
    // `out_ptr` points to a writable `out_cap`-byte region.
    unsafe {
        let dst = out_ptr as usize as *mut u8;
        dst.copy_from(&0i32.to_le_bytes() as *const u8, 4);
        dst.add(4)
            .copy_from(&(payload.len() as u32).to_le_bytes() as *const u8, 4);
        dst.add(8).copy_from(payload.as_ptr(), payload.len());
    }
    total as i32
}

/// Raw C-ABI form of `supplyData`. The result is packed like a render's: an
/// empty payload, or the reason the file was refused.
///
/// # Safety
///
/// Same as [`render_pdf_raw`]: `name_ptr` / `name_len` and `data_ptr` /
/// `data_len` describe initialised, readable bytes, `out_ptr` / `out_cap` a
/// writable region that does not overlap them.
#[cfg(all(feature = "parity_export", feature = "external-data"))]
#[no_mangle]
pub unsafe extern "C" fn supply_data_raw(
    name_ptr: i32,
    name_len: i32,
    data_ptr: i32,
    data_len: i32,
    out_ptr: i32,
    out_cap: i32,
) -> i32 {
    if name_ptr < 0 || name_len < 0 || data_ptr < 0 || data_len < 0 || out_ptr < 0 || out_cap < 8 {
        return -2;
    }
    // SAFETY: invariants documented on the function.
    let (name, data) = unsafe {
        (
            core::slice::from_raw_parts(name_ptr as usize as *const u8, name_len as usize),
            core::slice::from_raw_parts(data_ptr as usize as *const u8, data_len as usize),
        )
    };
    match otisk::asset::data::supply(&String::from_utf8_lossy(name), data) {
        Ok(()) => write_payload(out_ptr, out_cap, &[]),
        Err(e) => write_error(out_ptr, out_cap, &e.to_string()),
    }
}

/// Raw C-ABI raster export: page `page_index` at `scale`, as RGBA bytes. The
/// document's own `@page` rule sets the margins.
///
/// # Safety
///
/// Same as [`render_pdf_raw_with_assets`].
#[cfg(feature = "parity_raster")]
#[no_mangle]
pub unsafe extern "C" fn render_page_rgba_raw(
    html_ptr: i32,
    html_len: i32,
    assets_ptr: i32,
    assets_len: i32,
    page_index: u32,
    scale: f32,
    out_ptr: i32,
    out_cap: i32,
) -> i32 {
    if html_ptr < 0
        || html_len < 0
        || assets_ptr < 0
        || assets_len < 0
        || out_ptr < 0
        || out_cap < 8
    {
        return -2;
    }
    // SAFETY: invariants documented on the function.
    let (html, assets) = unsafe {
        (
            core::slice::from_raw_parts(html_ptr as usize as *const u8, html_len as usize),
            core::slice::from_raw_parts(assets_ptr as usize as *const u8, assets_len as usize),
        )
    };
    let Ok(html) = core::str::from_utf8(html) else {
        return write_error(out_ptr, out_cap, "html is not valid UTF-8");
    };
    let resolver = match parse_asset_bundle(assets) {
        Ok(r) => r,
        Err(msg) => return write_error(out_ptr, out_cap, &format!("asset bundle: {msg}")),
    };
    let engine = match build_engine_with_resolver(None, Some(Box::new(resolver)), None, None) {
        Ok(e) => e,
        Err(e) => return write_error(out_ptr, out_cap, &format!("{e}")),
    };
    let (result, missing) = otisk::asset::data::watch(|| {
        engine
            .render_page_rgba_bounded_with_failure_diagnostics(
                html,
                "",
                page_index as usize,
                scale,
                u64::MAX,
            )
            .map_err(|failed| failed.error)
    });
    if !missing.is_empty() {
        return write_error(out_ptr, out_cap, &missing_data_message(&missing));
    }
    match result {
        Ok(preview) => write_payload(out_ptr, out_cap, &preview.page.rgba),
        Err(e) => write_error(out_ptr, out_cap, &format!("{e}")),
    }
}

/// Issue 115 — decode the asset bundle wire format into an
/// [`InMemoryResolver`]. Format documented on
/// [`render_pdf_raw_with_assets`].
///
/// Returns a static-string error rather than a [`String`] so the
/// happy path doesn't allocate on every call.
#[cfg(feature = "parity_export")]
fn parse_asset_bundle(mut bytes: &[u8]) -> Result<InMemoryResolver, &'static str> {
    let mut resolver = InMemoryResolver::new();
    if bytes.is_empty() {
        // An empty bundle is well-formed and useful — it means "render
        // with the resolver path engaged but no pre-registered assets",
        // which is *not* equivalent to `render_pdf_raw` (the resolver
        // is still an `InMemoryResolver`, but the engine still routes
        // through it). The fixture corpus never exercises this arm
        // directly; the test suite below pins it.
        return Ok(resolver);
    }
    let count = read_u32(&mut bytes)? as usize;
    for _ in 0..count {
        let url_len = read_u32(&mut bytes)? as usize;
        if bytes.len() < url_len {
            return Err("truncated url");
        }
        let url = core::str::from_utf8(&bytes[..url_len]).map_err(|_| "url is not valid UTF-8")?;
        let url = url.to_owned();
        bytes = &bytes[url_len..];
        let payload_len = read_u32(&mut bytes)? as usize;
        if bytes.len() < payload_len {
            return Err("truncated payload");
        }
        let payload = bytes[..payload_len].to_vec();
        bytes = &bytes[payload_len..];
        resolver.add(url, payload);
    }
    if !bytes.is_empty() {
        return Err("trailing bytes after declared entries");
    }
    Ok(resolver)
}

/// Read a little-endian u32 from `bytes` and advance the slice. Used by
/// [`parse_asset_bundle`]; kept inline-friendly with `#[inline]`.
#[cfg(feature = "parity_export")]
#[inline]
fn read_u32(bytes: &mut &[u8]) -> Result<u32, &'static str> {
    if bytes.len() < 4 {
        return Err("truncated u32 length prefix");
    }
    let n = u32::from_le_bytes(bytes[..4].try_into().unwrap());
    *bytes = &bytes[4..];
    Ok(n)
}

/// Helper: write a `[status=1][len][utf8 msg]` error payload into the
/// guest buffer at `out_ptr`, truncating the message if the buffer is
/// too small to fit it whole. Returns the total bytes written, or -1
/// if even the 8-byte header doesn't fit.
#[cfg(feature = "parity_export")]
fn write_error(out_ptr: i32, out_cap: i32, msg: &str) -> i32 {
    if out_cap < 8 {
        return -1;
    }
    let max_payload = (out_cap as usize).saturating_sub(8);
    let payload = truncate_str_to_cap(msg, max_payload).as_bytes();
    let total = 8 + payload.len();
    // SAFETY: bounded by `out_cap`; caller asserted the region is writable.
    unsafe {
        let dst = out_ptr as usize as *mut u8;
        dst.copy_from(&1i32.to_le_bytes() as *const u8, 4);
        dst.add(4)
            .copy_from(&(payload.len() as u32).to_le_bytes() as *const u8, 4);
        if !payload.is_empty() {
            dst.add(8).copy_from(payload.as_ptr(), payload.len());
        }
    }
    total as i32
}

/// Truncate `msg` to at most `cap` BYTES without splitting a multi-byte
/// UTF-8 character — the host decodes the error payload as UTF-8, so a
/// raw byte cut (e.g. through a Czech diacritic like `ř`) would hand it
/// an invalid string (Issue 430). Backs off to the last char boundary
/// at or below `cap`; the written length header then matches the
/// shortened payload.
#[cfg(feature = "parity_export")]
fn truncate_str_to_cap(msg: &str, cap: usize) -> &str {
    if msg.len() <= cap {
        return msg;
    }
    let mut n = cap;
    while !msg.is_char_boundary(n) {
        n -= 1;
    }
    &msg[..n]
}

// -----------------------------------------------------------------------------
// Host-side tests for the asset-bundle wire format + resolver helpers.
//
// These tests target the `parity_export` path only — the wasm-bindgen
// `render_pdf_with_assets` surface is exercised end-to-end by the WASM
// parity integration test in `crates/otisk/tests/wasm_parity.rs` (where
// the actual JS bridge would be a JS host, which the host test cannot
// emulate). The split keeps the on-host suite fast and toolchain-free
// (no wasm32 target needed) while still pinning the load-bearing
// pieces — wire-format codec + engine wiring — that the parity harness
// depends on.
// -----------------------------------------------------------------------------

#[cfg(all(test, feature = "parity_export"))]
mod tests {
    use super::*;

    /// Serialize an `&[(url, bytes)]` list into the wire format
    /// [`parse_asset_bundle`] consumes. Mirrors the encoder the WASM
    /// parity harness uses; we share it through the test module so a
    /// future change to the wire format trips both consumers in one
    /// place.
    fn encode_bundle(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        for (url, payload) in entries {
            out.extend_from_slice(&(url.len() as u32).to_le_bytes());
            out.extend_from_slice(url.as_bytes());
            out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            out.extend_from_slice(payload);
        }
        out
    }

    /// An empty bundle parses to an empty resolver — used by callers
    /// that want the resolver path engaged but supply no assets.
    #[test]
    fn issue_115_empty_bundle_parses_to_empty_resolver() {
        // Both forms of "empty" must work: a literally-zero-byte slice
        // (caller didn't write a count), and an explicit count == 0.
        let r = parse_asset_bundle(&[]).expect("empty slice parses");
        assert!(matches!(r.fetch("anything"), Err(FetchError::NotFound)));

        let bundle = encode_bundle(&[]);
        let r = parse_asset_bundle(&bundle).expect("zero-count bundle parses");
        assert!(matches!(r.fetch("anything"), Err(FetchError::NotFound)));
    }

    /// A round-trip through the encoder and `parse_asset_bundle`
    /// reproduces the exact bytes the caller supplied — the load-bearing
    /// invariant for the parity harness, which depends on byte-identical
    /// bytes flowing into the WASM-side resolver.
    #[test]
    fn issue_115_bundle_round_trip_preserves_bytes() {
        let png = b"\x89PNG\r\n\x1a\nfake-png-body".to_vec();
        let font = vec![0u8, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10];
        let bundle = encode_bundle(&[("assets/logo.png", &png), ("seed-font.ttf", &font)]);

        let resolver = parse_asset_bundle(&bundle).expect("well-formed bundle parses");
        assert_eq!(resolver.fetch("assets/logo.png").unwrap(), png);
        assert_eq!(resolver.fetch("seed-font.ttf").unwrap(), font);
        // Unknown URLs still map to NotFound — the resolver is closed
        // over exactly the entries we encoded.
        assert!(matches!(
            resolver.fetch("missing.icc"),
            Err(FetchError::NotFound),
        ));
    }

    /// A bundle truncated mid-entry surfaces as an `Err` rather than
    /// panicking. The WASM parity harness packs this error into the
    /// output buffer as a normal "guest error" — so the harness's
    /// existing diagnostic channel reports it.
    #[test]
    fn issue_115_bundle_rejects_truncated_input() {
        // Bundle claims one entry, then a 16-byte URL, but the slice
        // only carries 4 bytes after the URL length.
        let mut bad = Vec::new();
        bad.extend_from_slice(&1u32.to_le_bytes());
        bad.extend_from_slice(&16u32.to_le_bytes());
        bad.extend_from_slice(b"only4");
        assert!(parse_asset_bundle(&bad).is_err());

        // Trailing bytes after the declared entries also fail.
        let mut trail = encode_bundle(&[("a", b"x")]);
        trail.push(0);
        assert!(parse_asset_bundle(&trail).is_err());
    }

    /// End-to-end: build an engine through the same helper the raw
    /// exports use, fetch a registered URL, and confirm the engine
    /// would route the lookup through our resolver. This is the
    /// surface area the parity harness depends on; pinning it here
    /// surfaces a regression before the wasm-parity test (which is
    /// the slow gate) even runs.
    #[test]
    fn issue_115_build_engine_with_resolver_routes_fetch() {
        let mut resolver = InMemoryResolver::new();
        resolver.add("seed-font.ttf", b"OTTO-placeholder".to_vec());
        let resolver_boxed: Box<dyn AssetResolver> = Box::new(resolver);

        // We can't directly observe the engine's resolver after
        // build (it's private), so we verify by rendering an HTML
        // that doesn't trigger a fetch — proving the engine builder
        // accepts the resolver and produces a valid Engine.
        let engine = build_engine_with_resolver(Some(0.0), Some(resolver_boxed), None, None)
            .expect("builder accepts the JS-side resolver");
        let result = engine
            .render(
                "<!doctype html><html><body><p>hi</p></body></html>",
                "p { font-size: 12pt; }",
            )
            .expect("render with resolver succeeds");
        assert!(!result.bytes.is_empty(), "render produced no PDF bytes");
    }

    /// Issue 116 — `parse_color_profile` accepts the documented spellings
    /// (case-insensitive, `-` / `_` tolerant) and rejects everything
    /// else. This is the parser the wasm-bindgen `render_pdf` surface
    /// calls into; it is also the parser that pins the public
    /// `output_intent` vocabulary, so a regression here is observable
    /// to every JS caller.
    #[test]
    fn issue_116_parse_color_profile_accepts_known_spellings() {
        // Canonical lowercase forms.
        assert_eq!(parse_color_profile("srgb"), Ok(ColorProfile::SrgbOnly));
        assert_eq!(parse_color_profile("fogra39"), Ok(ColorProfile::Fogra39));
        assert_eq!(parse_color_profile("swop_v2"), Ok(ColorProfile::SwopV2));
        // `-` separator and the no-separator spelling both reach the
        // same SwopV2 variant.
        assert_eq!(parse_color_profile("swop-v2"), Ok(ColorProfile::SwopV2));
        assert_eq!(parse_color_profile("swopv2"), Ok(ColorProfile::SwopV2));
        // ASCII case folding.
        assert_eq!(parse_color_profile("SRGB"), Ok(ColorProfile::SrgbOnly));
        assert_eq!(parse_color_profile("Fogra39"), Ok(ColorProfile::Fogra39));
        assert_eq!(parse_color_profile("SWOP_V2"), Ok(ColorProfile::SwopV2));
        assert_eq!(parse_color_profile("Swop-V2"), Ok(ColorProfile::SwopV2));
    }

    /// Issue 116 — unknown / unsupported / over-long names are rejected
    /// rather than silently coerced. The error payload preserves the
    /// offending input verbatim so callers can surface a precise
    /// diagnostic instead of a generic "bad profile" string.
    #[test]
    fn issue_116_parse_color_profile_rejects_unknown_names() {
        assert!(parse_color_profile("").is_err());
        assert!(parse_color_profile("cmyk").is_err());
        assert!(parse_color_profile("fogra51").is_err());
        assert!(parse_color_profile("srgb-extra-suffix").is_err());
        // Names longer than the on-stack buffer must still reject
        // cleanly (no panic, no truncation).
        assert!(parse_color_profile(&"x".repeat(64)).is_err());
        // The message carries the unmodified input and the accepted names.
        assert_eq!(
            parse_color_profile("Bogus"),
            Err(r#"unknown output_intent "Bogus"; accepted: "srgb", "fogra39", "swop_v2""#.into())
        );
    }

    /// Issue 116 — the build-engine helper now threads the colour
    /// profile through `with_color_profile`. Verifying via a render
    /// (rather than introspecting the engine state, which is private)
    /// keeps the test honest end-to-end: every accepted profile must
    /// produce a structurally valid PDF.
    #[test]
    fn issue_116_build_engine_with_resolver_threads_color_profile() {
        for profile in [
            ColorProfile::SrgbOnly,
            ColorProfile::Fogra39,
            ColorProfile::SwopV2,
        ] {
            let engine = build_engine_with_resolver(Some(0.0), None, Some(profile), None)
                .expect("builder accepts every documented ColorProfile variant");
            let result = engine
                .render(
                    "<!doctype html><html><body><p>hi</p></body></html>",
                    "p { font-size: 12pt; }",
                )
                .unwrap_or_else(|e| panic!("render with profile {profile:?} failed: {e}"));
            assert!(
                !result.bytes.is_empty(),
                "render with profile {profile:?} produced no PDF bytes",
            );
        }
    }

    /// Issue 447 — `parse_conformance` accepts the documented spellings
    /// (case-insensitive, `-` / `_` tolerant). This is the parser behind
    /// the wasm-bindgen `render_pdf` `conformance` argument; the
    /// `otisk --conformance` flag calls the *same*
    /// [`ConformanceTarget::parse_lenient`] method, so this test also
    /// pins that the two surfaces cannot drift apart.
    #[test]
    fn issue_447_parse_conformance_accepts_known_spellings() {
        assert_eq!(parse_conformance("pdfx4"), Ok(ConformanceTarget::PdfX4));
        assert_eq!(parse_conformance("pdfa2b"), Ok(ConformanceTarget::PdfA2b));
        assert_eq!(parse_conformance("pdf_x4"), Ok(ConformanceTarget::PdfX4));
        assert_eq!(parse_conformance("pdf-a2b"), Ok(ConformanceTarget::PdfA2b));
        assert_eq!(parse_conformance("PDFX4"), Ok(ConformanceTarget::PdfX4));
        assert_eq!(parse_conformance("PDF-A2B"), Ok(ConformanceTarget::PdfA2b));
    }

    /// Issue 447 — unknown names, and in particular the adjacent ISO
    /// levels this lane deliberately does not implement (PDF/A-1b,
    /// PDF/A-3, PDF/A-4, PDF/X-1a), are rejected with the offending
    /// input preserved verbatim. Silently coercing them onto A-2b would
    /// make the emitted file claim a standard it does not meet.
    #[test]
    fn issue_447_parse_conformance_rejects_unknown_names() {
        assert!(parse_conformance("").is_err());
        assert!(parse_conformance("pdfa1b").is_err());
        assert!(parse_conformance("pdfa3b").is_err());
        assert!(parse_conformance("pdfa4").is_err());
        assert!(parse_conformance("pdfx1a").is_err());
        assert!(parse_conformance(&"x".repeat(64)).is_err());
        assert_eq!(
            parse_conformance("Bogus"),
            Err(r#"unknown conformance "Bogus"; accepted: "pdfx4", "pdfa2b""#.into())
        );
    }

    /// Issue 447/448 — the shared build helper threads the conformance
    /// target through `with_conformance`. `None` and `Some(PdfX4)` must
    /// stay byte-identical (that is what keeps the `wasm_parity` corpus
    /// pinned — every parity fixture calls the `None` path), while
    /// `Some(PdfA2b)` must claim PDF/A-2b in the emitted identity
    /// metadata.
    #[test]
    fn issue_447_build_engine_with_resolver_threads_conformance() {
        const HTML: &str = "<!doctype html><html><body><p>hi</p></body></html>";
        const CSS: &str = "p { font-size: 12pt; }";

        fn render_with(target: Option<ConformanceTarget>) -> Vec<u8> {
            build_engine_with_resolver(Some(0.0), None, None, target)
                .unwrap_or_else(|e| panic!("builder rejected {target:?}: {e}"))
                .render(HTML, CSS)
                .unwrap_or_else(|e| panic!("render with {target:?} failed: {e}"))
                .bytes
        }

        let baseline = render_with(None);
        assert!(!baseline.is_empty(), "baseline render produced no bytes");
        assert_eq!(
            baseline,
            render_with(Some(ConformanceTarget::PdfX4)),
            "an explicit PdfX4 must emit byte-identical output to the default",
        );

        let a2b = render_with(Some(ConformanceTarget::PdfA2b));
        assert_ne!(
            baseline, a2b,
            "Issue 448: PdfA2b must be observable in the emitted bytes",
        );
        let text = String::from_utf8_lossy(&a2b);
        assert!(
            text.contains("<pdfaid:part>2</pdfaid:part>")
                && text.contains("<pdfaid:conformance>B</pdfaid:conformance>")
                && text.contains("/S /GTS_PDFA1")
                && !text.contains("pdfxid"),
            "Issue 448: PdfA2b must claim PDF/A-2b and drop the PDF/X-4 claim",
        );
    }

    /// Issue 430 — `write_error`'s payload truncation must never split
    /// a multi-byte UTF-8 character. A Czech-diacritic message cut at
    /// an awkward byte cap backs off to the previous char boundary so
    /// the host always receives valid UTF-8.
    #[test]
    fn issue_430_error_truncation_respects_char_boundaries() {
        // "přečtení" — `ř` and `č` are 2-byte chars (U+0159, U+010D).
        let msg = "chyba přečtení";
        assert_eq!(msg.len(), 17, "fixture must contain multi-byte chars");
        // Byte 8 lands in the middle of `ř` (bytes 7..9) — must back
        // off to 7.
        let cut = truncate_str_to_cap(msg, 8);
        assert_eq!(cut, "chyba p");
        assert!(core::str::from_utf8(cut.as_bytes()).is_ok());
        // A cap exactly on a boundary keeps every byte up to it.
        assert_eq!(truncate_str_to_cap(msg, 9), "chyba př");
        // Cap >= len is identity; cap 0 yields the empty string.
        assert_eq!(truncate_str_to_cap(msg, msg.len()), msg);
        assert_eq!(truncate_str_to_cap(msg, 1000), msg);
        assert_eq!(truncate_str_to_cap(msg, 0), "");

        // `write_error` itself takes a wasm32 i32 pointer, so it can't
        // be driven directly from a 64-bit host test (the pointer
        // would truncate). Its length header is `payload.len()` of the
        // helper's output, so the boundary contract above is the full
        // truncation behaviour: a 16-byte buffer (8-byte header +
        // 8-byte payload budget) carries exactly `"chyba p"` (7 bytes)
        // with a matching length header.
        assert_eq!(truncate_str_to_cap(msg, 16 - 8).len(), 7);
    }
}

// -----------------------------------------------------------------------------
// GH #29 — the two font-registration doors
// -----------------------------------------------------------------------------

/// GH #29 — the registration doors, tested on the host.
///
/// These are unit tests rather than an integration test on purpose.
/// `tryRegisterFont`'s refusal arm builds a [`JsValue`], and
/// `JsValue::from_str` **aborts** outside wasm — so the failing path can
/// only be exercised through
/// [`OtiskEngine::try_register_font_inner`], which is private.
/// `try_register_font` is the two-line adapter over it.
///
/// What is pinned here is the whole of the bug *and* the shape it was
/// fixed in. `tryRegisterFont` refuses bytes this engine cannot draw
/// with, does not count them, and names the container so the caller
/// knows what to do about it. `registerFont` keeps the contract it
/// shipped with — it refuses nothing — so `fontCount()` counts
/// submissions through it, which is what its documentation now says.
/// The other half of `registerFont`'s contract, that an unusable face it
/// accepted is reported by the render's `W0004`, needs a render and so
/// lives in `tests/gh29_register_font_doors.rs`.
#[cfg(all(test, feature = "bindgen"))]
mod gh29_register_font_tests {
    use super::*;

    /// The crate's own bundled Hebrew face — a real sfnt, and a face
    /// visibly different from the Latin fallback, so a silent
    /// substitution downstream would be detectable.
    fn ttf() -> Vec<u8> {
        otisk::text::HEBREW_FONT_BYTES.to_vec()
    }

    /// A valid sfnt passes the checked door, and counts. The validation
    /// must not have closed the working path.
    #[test]
    fn a_valid_ttf_passes_the_checked_door() {
        let mut engine = OtiskEngine::new(Some(10.0));
        engine
            .try_register_font_inner("Brand", ttf())
            .expect("a plain TTF must register");
        assert_eq!(engine.font_count(), 1);
    }

    /// GH #29's headline: a WOFF is no longer accepted-and-ignored.
    /// It is *used* — the container is reconstructed to the sfnt inside
    /// it — so it registers, and the face that registers is the real
    /// one, not the bundled fallback.
    #[test]
    fn a_woff1_registers_and_is_the_face_that_was_handed_over() {
        let mut engine = OtiskEngine::new(Some(10.0));
        let woff = otisk::text::test_woff::encode_woff(&ttf());
        engine
            .try_register_font_inner("Brand", woff.clone())
            .expect("a WOFF1 must register — the engine decompresses it");
        assert_eq!(engine.font_count(), 1);

        // The stored bytes are still the WOFF; the reconstruction
        // happens at parse time. What matters is that the face the
        // engine ends up with is the registered one.
        let face = otisk::text::FontFace::parse(woff).expect("the registered WOFF must parse");
        let original = otisk::text::FontFace::parse(ttf()).expect("source face");
        assert_eq!(
            face.face.number_of_glyphs(),
            original.face.number_of_glyphs()
        );
    }

    /// GH #62 — a WOFF2 passes the checked door and the face that
    /// registers is the one that was handed over.
    ///
    /// This is the scenario the issue opens with: a font service
    /// delivers `.woff2` and nothing else, so it is the only artifact a
    /// web project has. Before GH #62 this call threw.
    #[test]
    fn a_woff2_registers_and_is_the_face_that_was_handed_over() {
        let mut engine = OtiskEngine::new(Some(10.0));
        let woff2 = otisk::text::test_woff2::encode_woff2(
            &ttf(),
            otisk::text::test_woff2::Woff2Options::fully_transformed(),
        );
        engine
            .try_register_font_inner("Brand", woff2.clone())
            .expect("a WOFF2 must register — the engine reconstructs it");
        assert_eq!(engine.font_count(), 1);

        // The stored bytes are still the container; the reconstruction
        // happens at parse time. What matters is that the face the
        // engine ends up with is the registered one, not the fallback.
        let face = otisk::text::FontFace::parse(woff2).expect("the registered WOFF2 must parse");
        let original = otisk::text::FontFace::parse(ttf()).expect("source face");
        assert_eq!(
            face.face.number_of_glyphs(),
            original.face.number_of_glyphs()
        );
        assert_eq!(
            *face.bytes,
            ttf(),
            "the reconstruction must be the original file, byte for byte",
        );
    }

    /// A *broken* WOFF2 is refused at the checked door, by name, and
    /// does **not** move `fontCount`.
    ///
    /// Supporting the format is not the same as accepting anything
    /// wearing its signature. This is the exact shape of the scenario
    /// in GH #29 — `registerFont` returned `undefined`, `fontCount()`
    /// read `1`, and the render used Noto Sans — for the input that
    /// still cannot be drawn with.
    #[test]
    fn a_broken_woff2_is_refused_and_never_counted() {
        let mut engine = OtiskEngine::new(Some(10.0));
        let err = engine
            .try_register_font_inner(
                "Brand",
                otisk::text::test_woff::malformed_woff2_bytes(&ttf()),
            )
            .expect_err("a broken WOFF2 must be refused, not stored");
        assert!(
            err.contains("tryRegisterFont(\"Brand\")") && err.contains("WOFF2"),
            "the refusal must name the call and the container; got {err}",
        );
        assert!(
            !err.contains("woff2_decompress"),
            "the engine reads WOFF2 now — the message must not tell a caller \
             to convert the file; got {err}",
        );
        assert_eq!(
            engine.font_count(),
            0,
            "a refusal must store nothing — that is what lets a host that \
             uses only this door read fontCount() as usable faces",
        );
    }

    /// Bytes that are not a font at all are refused too. GH #29 is
    /// about WOFF because that is what a web project has on hand, but
    /// the silence covered every unparseable input.
    #[test]
    fn non_font_bytes_are_refused_and_never_counted() {
        let mut engine = OtiskEngine::new(Some(10.0));
        for bytes in [b"<html>not a font</html>".to_vec(), Vec::new()] {
            engine
                .try_register_font_inner("Brand", bytes)
                .expect_err("unparseable bytes must be refused");
        }
        assert_eq!(engine.font_count(), 0);
    }

    /// A rejected registration leaves earlier ones alone: the handle is
    /// still usable, and the count still describes exactly the faces
    /// that will be drawn with.
    #[test]
    fn a_refusal_does_not_disturb_the_faces_already_registered() {
        let mut engine = OtiskEngine::new(Some(10.0));
        engine
            .try_register_font_inner("Good", ttf())
            .expect("valid");
        engine
            .try_register_font_inner("Bad", otisk::text::test_woff::malformed_woff2_bytes(&ttf()))
            .expect_err("a broken WOFF2 is refused");
        engine
            .try_register_font_inner("Good2", ttf())
            .expect("valid");
        assert_eq!(engine.font_count(), 2);
    }

    /// The open door takes bytes it cannot use **without throwing**,
    /// and keeps them.
    ///
    /// This is the signature GH #29 changed and this change puts back.
    /// `registerFont` returns `()`, for every input, exactly as it did
    /// when it shipped and exactly as
    /// [`otisk::EngineBuilder::with_font`] still does — the report moves
    /// to the render, it does not move to the caller. The bytes are
    /// *stored* rather than dropped on purpose: dropping them silently
    /// would leave the render nothing to diagnose, which is the silence
    /// the issue was about.
    ///
    /// That the render then raises `W0004` is pinned in
    /// `tests/gh29_register_font_doors.rs`; this half is the promise
    /// that the call itself is infallible.
    #[test]
    fn the_open_door_takes_bytes_it_cannot_use_and_keeps_them() {
        let mut engine = OtiskEngine::new(Some(10.0));
        // No `Result` to unwrap — that *is* the assertion. The `let ()`
        // pattern stops compiling if this method ever grows a return
        // value again, which is the regression this test exists to
        // catch.
        let () = engine.register_font(
            "Brand",
            otisk::text::test_woff::malformed_woff2_bytes(&ttf()),
        );
        assert_eq!(
            engine.font_count(),
            1,
            "the bytes must be kept — the render is what reports them",
        );
    }

    /// `fontCount()` behaves as its documentation now says, for both
    /// doors: submissions through `registerFont`, usable faces when a
    /// host provisions exclusively through `tryRegisterFont`.
    ///
    /// The GH #29 report was, in the end, about this one sentence being
    /// false. It is pinned rather than merely reworded.
    #[test]
    fn font_count_counts_submissions_on_one_door_and_usable_faces_on_the_other() {
        let broken = || otisk::text::test_woff::malformed_woff2_bytes(&ttf());
        let woff2 = || {
            otisk::text::test_woff2::encode_woff2(
                &ttf(),
                otisk::text::test_woff2::Woff2Options::fully_transformed(),
            )
        };

        // The open door: three submissions, three counted, whatever the
        // engine can actually do with them.
        let mut open = OtiskEngine::new(Some(10.0));
        open.register_font("Good", ttf());
        open.register_font("Web", woff2());
        open.register_font("Bad", broken());
        assert_eq!(
            open.font_count(),
            3,
            "registerFont counts submissions — its doc comment says so",
        );

        // The checked door: the same three calls, one refused, so the
        // count describes exactly the faces the render will use. GH #62
        // is what moved the WOFF2 from the refused column into the
        // counted one.
        let mut checked = OtiskEngine::new(Some(10.0));
        checked
            .try_register_font_inner("Good", ttf())
            .expect("valid");
        checked
            .try_register_font_inner("Web", woff2())
            .expect("a WOFF2 is a face the render will use");
        checked
            .try_register_font_inner("Bad", broken())
            .expect_err("a broken WOFF2 is refused");
        assert_eq!(
            checked.font_count(),
            2,
            "tryRegisterFont is what makes the stronger assertion hold",
        );
    }
}
/// GH #49 — the bounded raster door's **failure** arm, on the host.
///
/// Unit tests rather than an integration test, for the reason GH #29's
/// are: the arm under test ends in a `JsValue`, and `JsValue::from_str`
/// (like every other `JsValue` operation) **aborts the process** outside
/// wasm. The whole of the behaviour therefore lives in
/// `RasterFailure::from_failure` / `render_page_rgba_bounded_inner`,
/// which are private and `JsValue`-free, and the exports are adapters
/// whose only untested statement is `.map_err(JsValue::from)`.
///
/// What is pinned: each of the three failures reaches a JS caller with
/// the diagnostics the render had already raised, with a `kind` it can
/// branch on, and with the data that arm knows — the page count the
/// caller could not otherwise learn, and the dimensions that were
/// refused.
#[cfg(all(test, feature = "bindgen", feature = "raster-preview"))]
mod gh49_bounded_raster_tests {
    use super::*;

    /// The GH #35 fixture: an `@font-face` whose `src` never resolves
    /// (`W0004`) and an `<img>` whose bytes never arrive (`W0011`).
    /// Neither is fatal, so both are in the accumulator by the time any
    /// of the failures below is raised — which is exactly the list the
    /// old string throw dropped.
    const DIRTY_CSS: &str = r#"
        @font-face { font-family: "Brand Face"; font-weight: 400; src: url("brand-regular.ttf"); }
        body { font-family: "Brand Face"; }
    "#;
    const DIRTY_HTML: &str = r#"<p>Invoice</p><img src="assets/qr.png" width="80" height="80">"#;

    /// The engine the exports build for `assets: null` — so these tests
    /// exercise the configuration a browser host actually gets.
    fn engine() -> Engine {
        build_engine_with_resolver(Some(20.0), None, None, None).expect("engine builds")
    }

    /// [`RasterResult`] has no `Debug` (it holds a raw RGBA buffer), so
    /// `unwrap_err` is unavailable. Same helper the Issue 480 tests use.
    fn expect_failure(result: Result<RasterResult, RasterFailure>) -> RasterFailure {
        match result {
            Ok(_) => panic!("this fixture must fail, and it rendered instead"),
            Err(failure) => failure,
        }
    }

    fn codes(failure: &RasterFailure) -> Vec<String> {
        failure.diagnostics().iter().map(|d| d.code()).collect()
    }

    fn assert_raised_the_font_and_the_image(failure: &RasterFailure) {
        let codes = codes(failure);
        assert!(
            codes.iter().any(|c| c == "W0004"),
            "the unresolvable @font-face must survive the failure; got {codes:?}",
        );
        assert!(
            codes.iter().any(|c| c == "W0011"),
            "the undecodable <img> must survive the failure; got {codes:?}",
        );
    }

    /// Arm 1 — a page index past the last page. The caller learns how
    /// many pages there are, which is the thing the old throw could not
    /// tell them, plus everything the render had already found.
    #[test]
    fn page_out_of_range_carries_the_page_count_and_the_diagnostics() {
        let failure = expect_failure(render_page_rgba_bounded_inner(
            &engine(),
            DIRTY_HTML,
            DIRTY_CSS,
            5,
            1.0,
            u64::MAX,
        ));

        assert_eq!(failure.kind(), "page_out_of_range");
        assert_eq!(
            failure.page_count(),
            Some(1),
            "the document lays out one page, and that is the answer the caller needs",
        );
        assert_eq!(failure.width_px(), None, "no raster was ever measured");
        assert_eq!(failure.height_px(), None);
        assert_eq!(failure.max_pixels(), None);
        assert_raised_the_font_and_the_image(&failure);
    }

    /// The message is the failure's own text, and it is the sentence
    /// the string throw carries — minus the `resource limit exceeded:`
    /// prefix the plain door has to add, because that door can only
    /// report an out-of-range index by flattening it into a resource
    /// limit, which it is not. A host that shows `e.message` therefore
    /// shows what it always showed, only more accurately, and reads the
    /// new fields only if it wants them.
    #[test]
    fn the_message_is_the_sentence_the_string_throw_carries() {
        let failure = expect_failure(render_page_rgba_bounded_inner(
            &engine(),
            DIRTY_HTML,
            DIRTY_CSS,
            5,
            1.0,
            u64::MAX,
        ));
        // What the plain doors throw: the same render, flattened by the
        // helper they both call.
        let thrown_by_the_plain_door = unbudgeted_raster_error(
            engine()
                .render_page_rgba_bounded_with_failure_diagnostics(
                    DIRTY_HTML,
                    DIRTY_CSS,
                    5,
                    1.0,
                    u64::MAX,
                )
                .err()
                .expect("the plain door fails on the same input"),
        )
        .to_string();

        assert!(
            thrown_by_the_plain_door
                .starts_with("resource limit exceeded: page_index 5 out of range"),
            "the plain door keeps the string it has always thrown, got {thrown_by_the_plain_door}",
        );
        assert_eq!(
            thrown_by_the_plain_door,
            format!("resource limit exceeded: {}", failure.message()),
            "the typed arm must carry the same sentence, without the wrapper",
        );
    }

    /// Arm 2 — the raster is over the caller's area budget. The refusal
    /// names the dimensions it would have allocated and the budget they
    /// broke, so a host can compute the scale that would fit instead of
    /// bisecting.
    #[test]
    fn too_many_pixels_carries_the_dimensions_and_the_budget() {
        let failure = expect_failure(render_page_rgba_bounded_inner(
            &engine(),
            DIRTY_HTML,
            DIRTY_CSS,
            0,
            1.0,
            // One pixel: the smallest budget the argument parser accepts,
            // and one no real page can meet.
            1,
        ));

        assert_eq!(failure.kind(), "raster_too_large");
        assert!(
            failure.width_px().is_some_and(|w| w > 1),
            "the refused device width must be reported; got {:?}",
            failure.width_px(),
        );
        assert!(
            failure.height_px().is_some_and(|h| h > 1),
            "the refused device height must be reported; got {:?}",
            failure.height_px(),
        );
        assert_eq!(failure.max_pixels(), Some(1.0), "the budget is echoed back");
        assert_eq!(failure.page_count(), None, "not this arm's business");
        assert_raised_the_font_and_the_image(&failure);
    }

    /// Arm 3 — every other render failure. `max_pages = 0` cannot be
    /// satisfied by any document and is checked *after* the cascade, so
    /// the fixture depends on neither layout behaviour nor the clock —
    /// the same one Issue 480 uses on the native side.
    #[test]
    fn an_engine_error_still_reports_what_the_render_had_raised() {
        let engine = Engine::builder()
            .with_margins_mm(20.0)
            .with_resource_limits(otisk::ResourceLimits {
                max_pages: 0,
                ..otisk::ResourceLimits::default()
            })
            .build()
            .expect("engine builds");
        let failure = expect_failure(render_page_rgba_bounded_inner(
            &engine,
            DIRTY_HTML,
            "p { frobnicate: 3px; }",
            0,
            1.0,
            u64::MAX,
        ));

        assert_eq!(failure.kind(), "engine_error");
        assert_eq!(failure.page_count(), None);
        assert_eq!(failure.width_px(), None);
        assert!(!failure.message().is_empty());
        let codes = codes(&failure);
        assert!(
            codes.iter().any(|c| c == "W0003"),
            "the unknown property was raised before the page guard fired; got {codes:?}",
        );
    }

    /// A failure that genuinely raised nothing reports an empty list.
    /// The fix must not manufacture diagnostics, or a host that surfaces
    /// them gets a permanent false warning on every refusal.
    #[test]
    fn a_clean_document_fails_with_an_empty_list() {
        let failure = expect_failure(render_page_rgba_bounded_inner(
            &engine(),
            "<p>Hello</p>",
            "p { color: black; }",
            7,
            1.0,
            u64::MAX,
        ));

        assert_eq!(failure.kind(), "page_out_of_range");
        assert!(
            failure.diagnostics().is_empty(),
            "a clean document raises nothing, and that is an answer: {:?}",
            codes(&failure),
        );
    }

    /// The success arm is the same render the plain door performs — same
    /// pixels, same diagnostics — with a budget checked before the pixmap
    /// is allocated. A bounded call that fits must not be a different
    /// picture.
    #[test]
    fn a_budget_that_fits_returns_the_same_page_the_plain_door_returns() {
        let bounded = render_page_rgba_bounded_inner(
            &engine(),
            DIRTY_HTML,
            DIRTY_CSS,
            0,
            1.0,
            u64::from(u32::MAX),
        )
        .unwrap_or_else(|_| panic!("a page-sized raster is inside a 4-gigapixel budget"));
        let plain = render_page_rgba(DIRTY_HTML, DIRTY_CSS, Some(20.0), None, None, 0, 1.0)
            .unwrap_or_else(|_| panic!("the plain door renders this fixture"));

        assert_eq!(bounded.width(), plain.width());
        assert_eq!(bounded.height(), plain.height());
        assert_eq!(bounded.rgba(), plain.rgba(), "the budget must not repaint");
        assert_eq!(
            bounded
                .diagnostics()
                .iter()
                .map(RasterDiagnostic::code)
                .collect::<Vec<_>>(),
            plain
                .diagnostics()
                .iter()
                .map(RasterDiagnostic::code)
                .collect::<Vec<_>>(),
        );
        assert_eq!(bounded.page_count(), 1);
        assert_eq!(
            plain.page_count(),
            1,
            "GH #49's page count is populated by every door, like GH #35's list",
        );
    }

    /// `null` / omitted is the opt-out, spelled the way JS spells an
    /// absent argument; the engine's own opt-out is `u64::MAX`.
    #[test]
    fn an_absent_budget_is_the_engine_opt_out() {
        assert_eq!(parse_max_pixels(None), Ok(u64::MAX));
    }

    /// A number is a pixel count. Fractions floor rather than round up —
    /// a budget is a ceiling, so the conservative direction is down.
    #[test]
    fn a_number_is_a_pixel_budget() {
        assert_eq!(parse_max_pixels(Some(40e6)), Ok(40_000_000));
        assert_eq!(parse_max_pixels(Some(1.0)), Ok(1));
        assert_eq!(parse_max_pixels(Some(2.75)), Ok(2));
    }

    /// A budget no render can meet, or no number at all, is refused at
    /// the argument rather than turned into a guaranteed
    /// `raster_too_large`.
    #[test]
    fn a_budget_that_is_not_a_positive_finite_number_is_refused() {
        for bad in [0.0, 0.5, -1.0, f64::NAN, f64::INFINITY] {
            let err = parse_max_pixels(Some(bad)).expect_err("must be refused");
            assert!(
                err.contains("max_pixels"),
                "the refusal must name the argument; got {err}",
            );
        }
    }

    /// The free export's JS-facing signature, exactly as it shipped.
    ///
    /// `margin_mm` is `Option<f32>` (it shipped as `f32`): JS may
    /// pass `null` / `undefined` to leave the margins to `@page`. A call
    /// that passes a number is unchanged, so the published call shape
    /// still works; only the Rust-side type moved.
    type ShippedFreeRasterExport = fn(
        &str,
        &str,
        Option<f32>,
        Option<JsValue>,
        Option<JsValue>,
        usize,
        f32,
    ) -> Result<RasterResult, JsValue>;

    /// The handle method's, likewise.
    type ShippedRasterMethod =
        fn(&OtiskEngine, &str, &str, Option<JsValue>, usize, f32) -> Result<RasterResult, JsValue>;

    /// GH #49's load-bearing claim, at the type level: the two exports
    /// that shipped keep their exact argument shape and their exact
    /// error type. Adding the bounded door must not have edited the
    /// doors a published `catch` is already written against —
    /// `docs/versioning.md` §1.1 makes the JS-facing call signature part
    /// of the contract. The complementary check that what they throw is
    /// still a *string* is in `tests/gh49_bounded_raster.rs`, which can
    /// read the source the host cannot execute.
    #[test]
    fn the_pre_existing_raster_exports_keep_their_signatures() {
        // The coercions are the assertion — this fails to compile if
        // either signature moves.
        let free: ShippedFreeRasterExport = render_page_rgba;
        let handle: ShippedRasterMethod = OtiskEngine::render_page_rgba;
        assert!(std::ptr::fn_addr_eq(free, free));
        assert!(std::ptr::fn_addr_eq(handle, handle));
    }
}

/// GH #174: the layout report behind the `layout_report` exports.
///
/// The exports take `ids` as a `JsValue` (see [`ids_from_js`]), which a host
/// test cannot build (`JsValue` constructors abort outside wasm), so these
/// tests drive what sits behind them: [`layout_report_json`] with the engine
/// each export builds. The JS conversion itself is checked in Node against
/// a `wasm-pack` build (PR #202).
#[cfg(all(test, feature = "bindgen"))]
mod gh174_layout_report_tests {
    use super::*;

    const HTML: &str = r#"<html><body>
<h1 id="title">Výroční zpráva</h1>
<p id="lead">Lorem ipsum dolor sit amet, consectetur adipiscing elit, sed do eiusmod tempor
incididunt ut labore et dolore magna aliqua.</p>
<div id="box"><p>Boxed.</p></div>
</body></html>"#;

    const CSS: &str = "@page { size: 300pt 300pt; margin: 10pt } body { margin: 0 } \
                       #box { height: 20pt; overflow: hidden; border: 1pt solid black }";

    fn ids(names: &[&str]) -> Vec<String> {
        names.iter().map(|&n| n.to_owned()).collect()
    }

    /// The free export's engine: no margin override, no fonts.
    fn free_engine(margin_mm: Option<f32>) -> Engine {
        build_engine_with_resolver(margin_mm, None, None, None).unwrap()
    }

    /// The left edge of the first border box in a report.
    fn first_x(json: &str) -> f64 {
        let key = r#""borderBox":{"x":"#;
        let start = json.find(key).expect("a border box") + key.len();
        json[start..]
            .split([',', '}'])
            .next()
            .unwrap()
            .parse()
            .unwrap()
    }

    #[test]
    fn the_report_is_the_engines_json() {
        let names = ["title", "lead", "box", "missing"];
        let json = layout_report_json(&free_engine(None), HTML, CSS, ids(&names)).unwrap();
        let native = Engine::builder()
            .build()
            .unwrap()
            .layout_report(HTML, CSS, &otisk::LayoutQuery::ids(names))
            .unwrap()
            .to_json();
        assert_eq!(json, native);
        assert!(json.contains(r#""schema":"otisk.layout/1""#), "{json}");
        assert!(json.contains(r#""status":"not-found""#), "{json}");
        assert!(
            !json.contains("inputSha256"),
            "only the server pairs a report with a PDF"
        );
    }

    /// As on the server, an empty list is an empty report, not an error.
    #[test]
    fn no_ids_is_an_empty_report() {
        let json = layout_report_json(&free_engine(None), HTML, CSS, Vec::new()).unwrap();
        assert!(json.contains(r#""elements":[]"#), "{json}");
    }

    #[test]
    fn more_ids_than_the_engine_allows_is_refused() {
        let ids: Vec<String> = (0..=otisk::LayoutQuery::MAX_IDS)
            .map(|i| format!("e{i}"))
            .collect();
        let err = layout_report_json(&free_engine(None), HTML, CSS, ids).unwrap_err();
        assert!(err.contains("512"), "{err}");
    }

    /// A margin passed to the free export overrides `@page`.
    #[test]
    fn a_margin_overrides_the_page_rule() {
        let page_rule = layout_report_json(&free_engine(None), HTML, CSS, ids(&["lead"])).unwrap();
        let overridden =
            layout_report_json(&free_engine(Some(20.0)), HTML, CSS, ids(&["lead"])).unwrap();
        assert!((first_x(&page_rule) - 10.0).abs() < 0.01, "{page_rule}");
        assert!(
            (first_x(&overridden) - 20.0 * 72.0 / 25.4).abs() < 0.01,
            "{overridden}"
        );
    }

    /// `OtiskEngine#layoutReport` measures with the engine's own margin, as
    /// its preview renders.
    #[test]
    fn the_engine_method_uses_the_engines_margin() {
        let json = OtiskEngine::new(Some(20.0))
            .layout_report_ids(HTML, CSS, ids(&["lead"]), None)
            .unwrap();
        assert!((first_x(&json) - 20.0 * 72.0 / 25.4).abs() < 0.01, "{json}");
    }
}

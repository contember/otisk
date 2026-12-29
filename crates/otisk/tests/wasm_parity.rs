//! Native vs `wasm32-unknown-unknown` PDF byte parity.
//!
//! Every fixture below runs through the full pipeline (HTML, CSS,
//! cascade, layout, shaping, PDF emit) twice: natively, and inside a
//! wasmtime instance of `otisk-wasm` built for `wasm32-unknown-unknown`.
//! The two finished PDFs must be byte-identical (SHA-256 `==`). A second
//! test holds the WOFF2 decoder to the same bar.
//!
//! ## How to run
//!
//! Gated behind the `wasm_parity` Cargo feature so a default
//! `cargo test` does not need the `wasm32-unknown-unknown` target.
//!
//! ```text
//! rustup target add wasm32-unknown-unknown
//! cargo test -p otisk --features wasm_parity --locked \
//!     --test wasm_parity -- --nocapture
//! ```
//!
//! The test compiles `otisk-wasm` with its `parity_export` feature on, so
//! the artefact carries raw C-ABI exports the host can call without the
//! wasm-bindgen JS glue. That recursive build goes into its own
//! `target/otisk-wasm-parity/` so it does not contend with the outer
//! test's lock and stays warm between runs. CI runs this file on Linux x64
//! (`ubuntu-latest`) in the `wasm-parity-linux` job.
//!
//! ## Wire format
//!
//! `crates/otisk-wasm/src/lib.rs::render_pdf_raw` documents the call
//! convention: pass `(html_ptr, html_len, css_ptr, css_len, margin_mm,
//! out_ptr, out_cap)`; receive `(status, payload_len, payload)` packed
//! at `out_ptr` and the total byte count as the return value (negative
//! ⇒ error). The host locates `__heap_base`, grows guest memory above it
//! as needed, and uses the region for both the inputs and the output.
//!
//! ## Why byte parity and not just structural parity
//!
//! The PDF emitter does no f32 work by the time it writes the content
//! stream (positions are pre-rounded into `ContentStream` operators
//! upstream), and the document id and dates are fixed. So byte identity
//! is the simplest assertion that holds, and it is stricter than the
//! spec's sub-pt tolerances. If a change reintroduces f32-sensitive code
//! into the emit path, **this test should fail**: fix the determinism
//! violation rather than weaken the comparison.

// Linux is the CI gate; macOS is covered by developer runs. A platform
// joins this list once someone has actually run the harness there.
#![cfg(all(feature = "wasm_parity", any(target_os = "linux", target_os = "macos")))]

#[path = "support/fixture_assets.rs"]
mod fixture_assets;
#[path = "support/wasm_build.rs"]
mod wasm_build;

use std::path::{Path, PathBuf};

use otisk::Engine;
use sha2::{Digest, Sha256};
use wasmtime::{Engine as WasmEngine, Instance, Linker, Memory, Module, Store, TypedFunc};

// -----------------------------------------------------------------------------
// Fixtures
// -----------------------------------------------------------------------------

/// One fixture to run through both pipelines:
/// `<dir>/<name>.{html,css}`, `dir` relative to the crate root.
///
/// Built with [`Fixture::visual`] or [`Fixture::at`] and the chained
/// setters. An asset bundle switches both sides to the resolver-aware
/// path: the native engine gets an [`otisk::InMemoryResolver`] with the
/// bundle, the guest gets the same entries through
/// `render_pdf_raw_with_assets`. A colour profile switches both sides to
/// that output intent (natively through `with_color_profile`, in the
/// guest through `render_pdf_raw_with_assets_and_profile`).
struct Fixture {
    name: &'static str,
    dir: &'static str,
    asset_bundle: Option<fixture_assets::AssetBundleLoader>,
    color_profile: Option<otisk::ColorProfile>,
}

impl Fixture {
    /// A fixture whose sources live under `tests/fixtures/visual/`.
    const fn visual(name: &'static str) -> Self {
        Fixture::at("tests/fixtures/visual", name)
    }

    const fn at(dir: &'static str, name: &'static str) -> Self {
        Fixture {
            name,
            dir,
            asset_bundle: None,
            color_profile: None,
        }
    }

    const fn assets(self, loader: fixture_assets::AssetBundleLoader) -> Self {
        Fixture {
            asset_bundle: Some(loader),
            ..self
        }
    }

    const fn profile(self, profile: otisk::ColorProfile) -> Self {
        Fixture {
            color_profile: Some(profile),
            ..self
        }
    }

    /// The fixture's source with extension `ext`.
    fn source(&self, ext: &str) -> String {
        let mut p = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        p.push(format!("{}/{}.{ext}", self.dir, self.name));
        std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("read fixture {}: {e}", p.display()))
    }
}

const FIXTURES: &[Fixture] = &[
    // -------------------------------------------------------------------
    // Issue 31 — original baseline (5 fixtures).
    // -------------------------------------------------------------------
    Fixture::at("tests/fixtures", "hello"),
    Fixture::visual("text_only"),
    Fixture::visual("nested_blocks"),
    Fixture::visual("inline_runs"),
    Fixture::visual("mixed_content"),
    // -------------------------------------------------------------------
    // Everything else, alphabetical by fixture stem.
    // -------------------------------------------------------------------
    Fixture::visual("@page_size"),
    // Issue 159: AAT `morx` substitution pin. The synthetic
    // `Morx Test` font reaches both sides through `@font-face`, so the
    // morx substitution pass through rustybuzz must produce
    // byte-identical PDF output on both targets. The fixture
    // shapes `ABC ABC ABC` at 48pt and pins that the same glyph-stream
    // `[C, B, C, ..., C, B, C]` reaches the PDF content stream on both
    // sides — a divergence here would mean the AAT-morx state machine
    // is somehow producing different glyph IDs across native vs WASM
    // (load-bearing for the Issue 159 acceptance "no regression").
    Fixture::visual("aat_morx_substitutions").assets(fixture_assets::morx_test_font),
    // Issue 116 — `@color-profile --press { src: url("CoatedFOGRA39.icc") }`
    // registers the bundled FOGRA39 ICC profile under the resolver
    // URL `CoatedFOGRA39.icc`. The rendered colour is computed
    // against the registered profile + collapsed to sRGB for the
    // PDF output (the engine's default output intent is sRGB), so
    // the asset bundle is the only crossing this fixture needs.
    Fixture::visual("at_color_profile").assets(fixture_assets::fogra39_profile),
    Fixture::visual("at_page_pseudo"),
    // Issue 115 — first of three fixtures that need the resolver-aware
    // export. `background_image` references `assets/logo.png` from CSS;
    // both pipelines receive the same PNG bytes through their resolver.
    Fixture::visual("background_image").assets(fixture_assets::image_embed),
    // Issue 387 — extended `background-repeat` (`repeat no-repeat`,
    // `round`, `space`) + 3/4-value `background-position`. The tiling
    // geometry (rescaled `round` tiles, distributed `space` gaps,
    // edge-relative position) is pure deterministic f32 arithmetic, so
    // native ↔ WASM stay byte-identical.
    Fixture::visual("bg_repeat_axes").assets(fixture_assets::image_embed),
    // Issue 257 — `background-repeat: repeat / repeat-x / repeat-y`
    // with an SVG source (Issue 254 surface). Each repeating box gets
    // a PDF tiling pattern (`/PatternType 1`) whose content stream
    // references the Form XObject produced by the Issue 253 splice.
    // WASM parity proves the tiling-pattern dispatch path is
    // deterministic native ↔ WASM.
    Fixture::visual("bg_svg_repeated").assets(fixture_assets::svg_logo),
    // Issue 257 — `background-image: url(*.svg)` no-repeat surface
    // (Issue 254). The vector payload reaches the page as a Form
    // XObject *through* the same `Fragment::BackgroundImage` plumbing
    // raster carriers use — the dispatch is one `/Subtype` field on
    // the XObject dict.
    Fixture::visual("bg_svg_single").assets(fixture_assets::svg_logo),
    Fixture::visual("bidi_mixed"),
    Fixture::visual("bidi_mixed_paragraph"),
    Fixture::visual("bleed_crop"),
    Fixture::visual("bleed_per_side"),
    Fixture::visual("border_dashed"),
    // Issue 397 — `outset` / `groove` 3D-bevel borders. The per-edge
    // directional shade (top/left vs bottom/right darken/lighten) is a
    // pure integer transform on the resolved sRGB triple, identical on
    // both targets, so native↔WASM output stays byte-identical.
    Fixture::visual("border_groove_outset"),
    Fixture::visual("border_radius"),
    // Issue 398 — elliptical `border-radius` (`<rx> / <ry>`). The
    // per-axis Bézier (kx = k·rx, ky = k·ry) and the percent→pt fold are
    // pure f32 page arithmetic shared by both targets, so native↔WASM
    // output stays byte-identical.
    Fixture::visual("border_radius_elliptical"),
    // Issue 395 — per-side rounded border. A 2pt red ring with a 4pt
    // blue bottom edge + 8pt radius takes the per-side split path (each
    // side stroked independently, corners transitioning at the 45°
    // bisector). The split is pure f32 page arithmetic shared by both
    // targets, so native↔WASM output stays byte-identical.
    Fixture::visual("border_radius_per_side"),
    // Issue 394 — percentage `border-radius` resolved against the
    // border box at assembly time. The percent→pt fold is pure f32 page
    // arithmetic shared by both targets, so native↔WASM output stays
    // byte-identical.
    Fixture::visual("border_radius_percent"),
    // Issue 396 — `inset` / `ridge` 3D-bevel borders. The per-edge
    // directional shade (top/left vs bottom/right darken/lighten) is a
    // pure integer transform on the resolved sRGB triple, identical on
    // both targets, so native↔WASM output stays byte-identical.
    Fixture::visual("border_ridge_inset"),
    // Issue 332 — `box-decoration-break: slice` at fragmentation. A
    // 1000pt bordered + filled + rounded block crosses the A4 page
    // break; the page assembler's decoration slicers (per-page
    // background rect slices + per-page border fragments with
    // suppressed interior edges) and the PDF emitter's open-path
    // partial rounded-border trace must produce byte-identical
    // native↔WASM output (the slice walk is pure f32 page arithmetic
    // shared by both targets).
    Fixture::visual("box_decoration_slice"),
    Fixture::visual("box_shadow"),
    // Issue 116 — Phase 4 closing deliverable. Cover photo + ICC
    // profile + multiply-overlay under the FOGRA39 output intent.
    // This is the only fixture in the corpus that exercises BOTH
    // crossings simultaneously (asset bundle AND non-default
    // `ColorProfile`); routes through `render_pdf_raw_with_assets_and_profile`
    // on the WASM side.
    Fixture::visual("brand_brochure")
        .assets(fixture_assets::brand_brochure)
        .profile(otisk::ColorProfile::Fogra39),
    // Issue 335 — the table-cell float reclaim keeps the float
    // parent's border + padding insets (probe + zero-inset control
    // cells). The reclaim arithmetic is pure f32 layout shared by
    // both targets.
    Fixture::visual("cell_float_inset"),
    Fixture::visual("cmyk_background"),
    Fixture::visual("cmyk_border_shadow"),
    Fixture::visual("cmyk_text"),
    Fixture::visual("color_mix_cmyk"),
    // Issue 383 — multi-column container with an authored (definite)
    // `height`: deterministic geometry on the definite-height path
    // (border at the authored height, columns balanced within it). The
    // placement map is a pure function of the box tree, so native and
    // WASM produce byte-identical PDFs.
    Fixture::visual("columns_fixed_height"),
    // Issue 134 — `content: url(...)` on a `::before` pseudo-element
    // resolves through the asset resolver and emits an inline image
    // XObject. The fixture shares the bundled `assets/logo.png` with
    // the `image_embed` / `background_image` entries, so the resolver-
    // crossing wire format (Issue 115) handles all three asset-bearing
    // fixtures identically. WASM parity proves both native and the
    // WASM build allocate the same `ImageId` for the same URL and
    // produce byte-identical PDFs.
    Fixture::visual("content_url_inline_image").assets(fixture_assets::image_embed),
    // Issue 257 — `content: url(*.svg)` on a `::before` pseudo-element
    // (Issue 255). The SVG payload reaches the page as a Form XObject
    // through Issue 134's `try_pseudo_image_box` helper — same dispatch
    // path as the raster `content: url(*.png)` entry above, just with
    // `DocumentImage::Svg` instead of `DocumentImage::Raster` as the
    // carrier. WASM parity proves the pseudo-image-box plumbing is
    // deterministic native ↔ WASM.
    Fixture::visual("content_url_inline_svg").assets(fixture_assets::svg_logo),
    Fixture::visual("counters"),
    Fixture::visual("endnotes"),
    // Issue 135 — opportunistic endnote packing + `::endnote-call`
    // superscript glyph + `@endnotes { range: section }` per-section
    // grouping. Both pipelines (native + WASM) consume the same HTML
    // / CSS so the partition + packing decisions reproduce
    // identically; the synthetic call glyph is generated by the box-
    // tree builder and shapes through the same K-P pipeline both
    // pipelines share.
    Fixture::visual("endnotes_packed_sections"),
    // Issue 361 — first flex-wrap fixture: 3×6 card grid whose row 6
    // straddles the page-1 boundary and moves whole to page 2 (flex
    // line atomicity). The row-band derivation + bounce arithmetic is
    // pure f32 over taffy rects shared by both targets.
    // Issue 365 — replaced elements (`<img>`) in flex containers keep
    // their intrinsic aspect ratio under shrink / stretch. The fix
    // threads the aspect ratio + intrinsic size through the measure
    // closure (`block::layout_*`'s `compute_layout_with_measure`); WASM
    // parity proves the new measure path is byte-identical native ↔ WASM.
    Fixture::visual("flex_replaced_img").assets(fixture_assets::flex_replaced_img),
    Fixture::visual("flex_wrap"),
    Fixture::visual("flexbox_row"),
    // Issue 334 — band-based same-side float placement. Four left
    // tiles where three share a band and the fourth wraps below the
    // shortest; the body paragraph anchors beside the FIRST tile with
    // combined-band K-P narrowing. The band placement core
    // (`otisk_layout::float_band`) is pure f32 arithmetic shared by
    // both targets.
    Fixture::visual("float_gallery_row"),
    Fixture::visual("float_multicolumn"),
    Fixture::visual("float_page_split"),
    // Issue 333 — float-bearing container heights. Two-float BFC
    // wrapper (height = MAX float bottom), non-BFC wrapper (height 0,
    // floats overflow), and a BFC wrapper whose in-flow text runs
    // deeper than its float (text-driven height). The margin-collapse
    // float-containment fix-up is pure f32 layout arithmetic shared by
    // both targets.
    Fixture::visual("float_sequence_heights"),
    Fixture::visual("float_stacked"),
    Fixture::visual("float_wrap"),
    // Issue 115 — `@font-face { src: url("seed-font.ttf") }` exercises
    // the font-loader path through the resolver. The seed bytes are
    // identical to the bundled fallback font, so the visual output is
    // the same as a render without the rule; the parity bit is that
    // the *registration* path itself is byte-deterministic across
    // native and WASM.
    Fixture::visual("font_face_load").assets(fixture_assets::seed_font),
    // Issue 116 — Hebrew / Arabic fallback shaping (Issue 59). The
    // fixture has no asset bundle and no custom output intent; it
    // was deferred from the Issue 113 corpus conservatively because
    // the script-specific fallback chain crosses an extra seam in
    // the text pipeline. With Issue 116 we confirm the bytes are
    // identical native ↔ WASM — the fallback path is purely
    // engine-internal state.
    Fixture::visual("font_fallback"),
    Fixture::visual("footnotes"),
    Fixture::visual("footnotes_continued"),
    Fixture::visual("generated_content"),
    Fixture::visual("hyperlinks"),
    Fixture::visual("hyphenated_paragraph"),
    // Issue 115 — `<img src="assets/logo.png">` (PNG with alpha → SMask)
    // plus `<img src="assets/photo.jpg">` (JPEG /DCTDecode passthrough).
    // The PNG appears twice at different sizes to exercise the URL-keyed
    // XObject cache; the JPEG bytes flow through verbatim. Both sides
    // resolve from the same bundle.
    Fixture::visual("image_embed").assets(fixture_assets::image_embed),
    // Issue 257 — SVG payload with path + multiple rect fills (Issue
    // 253). Surfaces a non-trivial number of `re … f` operators inside
    // the Form XObject's content stream produced by svg2pdf.
    Fixture::visual("img_svg_chart").assets(fixture_assets::svg_chart),
    // Issue 257 — `<img src="*.svg">` payload converted to a PDF Form
    // XObject via svg2pdf (Issue 253). Two `<img>` elements reference
    // the same URL so the URL-keyed XObject dedup is exercised.
    Fixture::visual("img_svg_logo").assets(fixture_assets::svg_logo),
    // Issue 257 — `object-fit: contain` with a square SVG inside a
    // rectangular `<img>` box (Issue 253). Proves the layout-rect /
    // Form-XObject-content-rect separation works the same as it does
    // for raster `<img>`.
    Fixture::visual("img_svg_object_fit").assets(fixture_assets::svg_logo),
    // Issue 263 — `<img src="assets/text-svg.svg">` exercises svg2pdf's
    // `embed_text:true` codepath (SVG `<text>` elements → PDF text
    // operators backed by an embedded subsetted font). Originally
    // excluded from the wasm_parity corpus by Issue 257 because
    // svg2pdf's glyph + resource tables iterated `HashMap`s whose
    // hash-seed ordering differed across runtimes (DEVIATIONS 258.D).
    // Issue 263 lands a local patch against the vendored
    // `crates/svg2pdf/` (v0.14.0-vendored.1 — see
    // `crates/svg2pdf/CHANGELOG-LOCAL.md`) replacing the two
    // load-bearing `HashMap`s with `BTreeMap`s. With that patch in
    // place this fixture joins the sacred byte-identity corpus.
    Fixture::visual("img_svg_with_text").assets(fixture_assets::svg_with_text),
    // Issue 339 — explicit-width inline-block with padding + border +
    // background (border-box advance, interior inset, Rect/Border
    // decoration emit) + Issue 338 `vertical-align: middle`
    // composition + zero-inset control. Pure f32 layout arithmetic
    // and the same `BTreeMap`-ordered decoration walk on both
    // targets — deterministic by construction.
    Fixture::visual("inline_block_badge"),
    // Issue 382 — styled inline `<span>` background / border / padding
    // boxes painted per line fragment (CSS 2.1 §10.6.1). A highlighted
    // span, a bordered+padded badge, and a long span that WRAPS across
    // lines (exercising `box-decoration-break: slice` side-rail
    // suppression on interior fragments). Pure geometry + colour — no
    // resolver crossing, no float nondeterminism — so the native and
    // WASM PDF byte streams are identical by construction (the
    // decoration rects / borders are computed from deterministic glyph
    // pen positions + integer-exact font metrics, the same arithmetic
    // on both targets).
    Fixture::visual("inline_span_highlight"),
    // Per-line highlight strips: `box-decoration-break: clone` padding
    // reserved at every break inside the span (the breaker's per-break
    // widths), rounded corners per line, and the
    // `-gs-inline-decoration-layer: block` paint order. Every walk over
    // the spans runs over `Vec`s in document order, so both targets do
    // the same f32 arithmetic in the same order.
    Fixture::visual("inline_line_highlight"),
    // Issue 257 — inline `<svg>` element in HTML (Issue 256). The SVG
    // subtree is serialised from the html5ever DOM, parsed via usvg,
    // and emitted as a PDF Form XObject through the same splice path
    // as the `<img src="*.svg">` carrier. No resolver crossing — the
    // SVG bytes are inlined in the HTML.
    Fixture::visual("inline_svg_block"),
    // Issue 266 — inline `<svg>` canonical-content-hash dedup. The
    // SHA-256 hash + `BTreeMap` keyed dedup table is deterministic by
    // construction, so this fixture joins the wasm_parity sacred
    // corpus: native and WASM both walk the same hash → ImageId
    // mapping in the same order and emit byte-identical PDFs.
    Fixture::visual("inline_svg_dedup"),
    // Issue 265 — inline `<svg display: inline>` line-box participation.
    // Deterministic by construction; native and WASM both run the
    // same `collect_segments_with_links` walk and the same line-
    // breaker, emitting byte-identical PDFs.
    Fixture::visual("inline_svg_in_text_line"),
    // Issue 345 — letter-spacing × ligatures. Pins native↔WASM
    // byte-identity through the tracking-gated feature injection
    // (`liga=0 clig=0 dlig=0 hlig=0 calt=0` under non-zero tracking):
    // the resolved rustybuzz feature list is a pure function of the
    // cascaded style on both targets, and the de-ligated +
    // per-cluster-tracked glyph stream (plus the opt-in arm's
    // re-enabled ligature glyphs and their multi-codepoint ToUnicode
    // entries) must not drift across targets.
    Fixture::visual("letter_spacing"),
    Fixture::visual("margin_boxes"),
    // Issue 234 (M6) — the mask geometry boxes. `mask-clip: no-clip`
    // resolves its painting area against the *page*, so this fixture is
    // the one that would catch a page-size or rect-rounding difference
    // between the two targets in the mask path.
    Fixture::visual("mask_clip_boxes").assets(fixture_assets::mask_ramp),
    // Issue 234 (M7) — the multi-layer arm. Its PDF carries a *nested*
    // `/SMask` (the `intersect` and `subtract` panels), the shared
    // inverting `/TR` function object and two `/BM_<mode>` ExtGStates
    // inside a mask group's own `/Resources`, none of which the
    // single-layer fixtures reach — and every one of them is an object
    // bumped off `tail_alloc`, so a numbering drift between native and
    // WASM would land here first.
    Fixture::visual("mask_composite_stack").assets(fixture_assets::mask_composite_stack),
    // Issue 234 (M5) — a gradient mask's coverage plane is evaluated by
    // the page assembler (f32 stop interpolation, `atan2` for the conic)
    // rather than inflated from a source file, so it is a different
    // parity risk from the two raster mask fixtures: this is the corpus's
    // only mask whose bytes are *computed* on both sides rather than
    // decoded.
    Fixture::visual("mask_gradient"),
    // Issue 234 (M4) — the alpha-channel arm of the same coverage collapse.
    // `coverage_of` reads the alpha byte straight through where the
    // luminance arm runs three f32 multiplies, so the two arms are not the
    // same parity risk and the corpus carries both.
    Fixture::visual("mask_image_alpha").assets(fixture_assets::mask_image_alpha),
    // Issue 234 (M3) — the first fixture whose PDF carries an ExtGState
    // `/SMask`. Its coverage plane is built by `otisk_image::coverage_plane`
    // (pure integer / f32 arithmetic on inflated PNG samples), and the
    // group + plane refs are bumped off `tail_alloc`, so native and WASM
    // must agree bit for bit like every other image path.
    Fixture::visual("mask_image_png").assets(fixture_assets::mask_image_png),
    Fixture::visual("mix_blend_mode"),
    Fixture::visual("multi_column"),
    Fixture::visual("multi_page"),
    Fixture::visual("nested_list_counters"),
    Fixture::visual("outline"),
    Fixture::visual("page_counter"),
    Fixture::visual("running_header"),
    Fixture::visual("shape_outside_circle"),
    // Issue 116 — `@spot-color --pantone-185` ink registration
    // (Issue 76). Like `font_fallback`, this fixture was deferred
    // conservatively from the Issue 113 corpus: the `@spot-color`
    // at-rule registers state purely inside the engine (no
    // resolver, no custom output intent) and the `<tint> scn`
    // operator stream is deterministic native ↔ WASM.
    Fixture::visual("spot_color"),
    Fixture::visual("stylistic_sets"),
    // Issue 389 — inline `<svg>` linear gradient with
    // `stop-color="device-cmyk(...)"` stops. The engine approximates
    // each CMYK stop to its sRGB `#rrggbb` BEFORE usvg parses the bytes
    // (`approximate_gradient_stops`), so the gradient does not collapse
    // to black. The rewrite is a deterministic, source-order set of
    // value-range substitutions producing the same `#rrggbb` bytes on
    // native + WASM, so the resulting PDF is byte-identical across the
    // two runtimes — the wasm_parity invariant. (Pure-sRGB gradients
    // short-circuit with no rewrite and stay on the untouched path.)
    Fixture::visual("svg_gradient_cmyk"),
    Fixture::visual("table_basic"),
    // Issue 340 — `caption-side: bottom` (caption stacked AFTER the
    // grid). Pure f32 layout arithmetic on the same BTreeMap-ordered
    // emit walk as `table_basic` — deterministic by construction.
    Fixture::visual("table_caption_bottom"),
    // Issue 370 — CSS 2.1 §17.5.3 cell vertical-align (top / middle /
    // bottom / baseline). The per-cell `dy` is pure f32 arithmetic on
    // the same BTreeMap-ordered table layout + emit walk every other
    // table fixture shares — deterministic by construction.
    Fixture::visual("table_cell_valign"),
    Fixture::visual("table_colgroup"),
    Fixture::visual("table_collapse"),
    // Issue 350 — nested tables render (table-in-cell sub-layout +
    // paint, depth-2 nesting, nested caption, host-row growth). Pure
    // f32 layout arithmetic + the same BTreeMap/DFS-ordered emit walk
    // on both targets — deterministic by construction.
    Fixture::visual("table_nested"),
    // Issue 349 — per-context available widths for auto table layout
    // (table in a 150pt float, shrink-to-fit auto float around a
    // table, nested-table host column). Pure f32 width plumbing
    // through the same table pre-pass both targets share —
    // deterministic by construction.
    Fixture::visual("table_shrink_contexts"),
    Fixture::visual("table_spanning"),
    Fixture::visual("table_thead_tfoot"),
    // Issue 331 — justified narrow-measure text. Pins native↔WASM
    // byte-identity for the synthesized inter-word space-glyph emit
    // (the per-gap `Tj` + ToUnicode U+0020 entry must not drift
    // across targets: the space template is shaped through the same
    // rustybuzz path on both sides).
    Fixture::visual("text_align_justify"),
    // Issue 155 — variable-font instance resolution. Four
    // `<p>` paragraphs each render against a distinct (face, axis
    // tuple) instance of the bundled Noto Sans Variable face; the
    // engine emits one PDF font dict per (face, axes) pair via
    // [`otisk::pdf::subset::subset_with_axes`]. wasm_parity confirms
    // native↔WASM byte-identity through the new variable-font
    // codepath — both sides bake the same `glyf` interpolation via
    // skrifa under `subsetter::subset_with_variations`, so the dense
    // GID subsets + the FontFile2 bytes match bit-for-bit.
    Fixture::visual("variable_font_weight_stretch"),
    // GH #33 — WebP `<img>` embedding: lossy VP8, lossless VP8L with an
    // alpha plane, and an animated source (first frame). This fixture is
    // parity-only — it is not in the visual-regression corpus, because
    // what it is here to prove is a decoder property, not a layout one.
    //
    // `image-webp`'s decode path is integer arithmetic end to end (the
    // boolean coder, the VP8 IDCT + loop filter, the VP8L Huffman and
    // colour transforms, and a fixed-point port of libwebp's YUV->RGB),
    // so the decoded samples — and therefore the flate-compressed
    // `/DeviceRGB` plane and its `/SMask` — must be byte-identical on
    // native and on `wasm32-unknown-unknown`. A float arriving in that
    // path is what this catches, and it is the reason the codec could be
    // enabled at all: the repo's byte-identity requirement does not
    // survive a decoder that rounds differently per target.
    Fixture::at("tests/fixtures", "webp_photo").assets(fixture_assets::webp_photo),
    // Issue 129 — per-element / mid-document writing-mode rotation
    // (closes 111.B). Body inherits `horizontal-tb`; the middle
    // `<table>` overrides to `vertical-rl` and the PDF emit pass
    // partitions the page's fragments into "main" + per-subtree
    // buckets, wrapping the subtree's content in a local
    // `q <CTM> cm ... Q` rotation envelope. The wasm_parity gate
    // confirms native↔WASM byte-identity through the partition-
    // aware content-stream builder.
    Fixture::visual("writing_mode_nested_vertical_table"),
    // Issue 131 — CJK upright punctuation in vertical text (closes
    // 111.D). The `vertical-rl` body contains `「Hello」、World。`
    // — the corner brackets + ideographic comma/full-stop trigger the
    // per-glyph counter-rotation envelope emitted by
    // [`otisk::pdf::content::emit_glyph_run`]. The wasm_parity gate
    // confirms native↔WASM byte-identity through the new emit path
    // (the upright-test predicate is a pure `match` over a `const`
    // codepoint list, so cross-target determinism is guaranteed by
    // construction).
    Fixture::visual("writing_mode_vertical_cjk_punct"),
    Fixture::visual("writing_mode_vertical_rl"),
    // Issue 369 — CSS 2.1 §9.9 z-index stacking within the positioned
    // partition. The fixture mixes negative-z, positive-z, and a
    // positioned table whose cells splice to the wrapper's z slot — every
    // reorder is keyed on integer z-index + DOM index, so the resulting
    // fragment stream is a pure function of the box tree and identical on
    // native and WASM.
    Fixture::visual("z_index_layers"),
];

/// Margin used by both sides of the parity comparison. Matches the
/// default `Engine::builder()` margin (0 mm), so the native side runs
/// with the same configuration as a default `cargo run -p otisk-cli`
/// invocation. We pass it explicitly to the WASM side because
/// `render_pdf_raw` doesn't have a "use builder default" sentinel.
const MARGIN_MM: f32 = 0.0;

/// Serialize an `&[(url, bytes)]` list into the wire format
/// `render_pdf_raw_with_assets` consumes. Mirrors the encoder pinned by
/// `otisk-wasm`'s host-side unit tests; both must stay in lock-step
/// with `parse_asset_bundle` in `otisk-wasm/src/lib.rs`.
fn encode_asset_bundle(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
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

// -----------------------------------------------------------------------------
// Wire format constants (must match render_pdf_raw in otisk-wasm/src/lib.rs)
// -----------------------------------------------------------------------------

/// Layout of the host-visible output buffer:
///   [0..4)            i32 status (0 = ok, 1 = error)
///   [4..8)            u32 payload length
///   [8..8+len)        payload (PDF bytes on ok, UTF-8 message on error)
const HEADER_LEN: usize = 8;

/// Upper bound on a fixture PDF. Phase 1 deliverables sit around
/// ~10 KB after FU4; Issue 113's corpus extension pushed the largest
/// fixture (`footnotes_continued`) to ~310 KB; Issue 116 brought
/// `brand_brochure` into the corpus and its FOGRA39-output rendering
/// produces a ~2 MiB PDF (the ICC profile + the cover photo's PNG
/// alpha mask + the multiply transparency group account for most of
/// the growth). Pinning the cap at **4 MiB** absorbs that fixture
/// today and leaves headroom for any future heavy fixture without
/// re-introducing the "grow + retry" loop on the host side.
const OUTPUT_BUF_CAP: usize = 4 << 20;

// -----------------------------------------------------------------------------
// The one #[test] that drives the whole corpus
// -----------------------------------------------------------------------------

/// The single corpus driver. Builds `otisk-wasm` once with
/// `parity_export`, instantiates a fresh wasmtime store per fixture,
/// and SHA-256-compares the native PDF against the WASM PDF for every
/// entry in [`FIXTURES`].
#[test]
fn native_and_wasm_produce_byte_identical_pdfs() {
    // 1. Build the WASM artefact once for every fixture in the run.
    let wasm_path = build_wasm();
    eprintln!("built WASM artefact: {}", wasm_path.display());

    // 2. Prepare a single wasmtime engine + module. wasmtime is happy
    //    to instantiate one Module multiple times — we instantiate
    //    afresh per fixture so guest memory cannot leak state between
    //    fixtures (a finished PDF in [out_ptr..out_ptr+8KB) would
    //    otherwise sit in the next fixture's input slot and mask a
    //    real bug).
    let wasm_bytes = std::fs::read(&wasm_path).unwrap_or_else(|e| {
        panic!(
            "read wasm artefact {}: {e}. Did `cargo build -p otisk-wasm \
             --target wasm32-unknown-unknown --release` succeed?",
            wasm_path.display(),
        )
    });
    let wasm_engine = WasmEngine::default();
    let module = Module::from_binary(&wasm_engine, &wasm_bytes)
        .expect("wasmtime must accept otisk-wasm.wasm");

    // 3. Iterate the corpus. Aggregate failures so one mismatching
    //    fixture doesn't short-circuit the others — the test still
    //    panics at the end, but with the full picture in the log.
    let mut failures: Vec<String> = Vec::new();
    for fx in FIXTURES {
        match run_one(fx, &wasm_engine, &module) {
            Ok((native_sha, wasm_sha, len)) => {
                eprintln!(
                    "ok    {} ({len} bytes) sha256 = {}",
                    fx.name,
                    hex(&native_sha),
                );
                debug_assert_eq!(native_sha, wasm_sha, "run_one returned mismatch as Ok");
            }
            Err(reason) => {
                eprintln!("FAIL  {} — {reason}", fx.name);
                failures.push(format!("{}: {reason}", fx.name));
            }
        }
    }

    assert!(
        failures.is_empty(),
        "wasm parity: {} of {} fixtures diverged between native and WASM:\n  - {}",
        failures.len(),
        FIXTURES.len(),
        failures.join("\n  - "),
    );
}

/// Run a single fixture through both pipelines and compare. Returns
/// `Ok((sha, sha, native_len))` when the two SHA-256s match; otherwise
/// `Err` with a diagnostic message naming both hashes + both byte
/// lengths so the panic log is self-contained.
fn run_one(
    fx: &Fixture,
    wasm_engine: &WasmEngine,
    module: &Module,
) -> Result<([u8; 32], [u8; 32], usize), String> {
    let html = fx.source("html");
    let css = fx.source("css");

    // Issue 115 — load the asset bundle once and feed it to both sides.
    // Loading once (rather than per pipeline) guarantees both pipelines
    // see bit-identical bytes, which is the load-bearing parity
    // invariant.
    let assets = fx.asset_bundle.map(|loader| loader()).unwrap_or_default();

    // --- Native side ---
    let mut builder = Engine::builder().with_margins_mm(MARGIN_MM);
    if !assets.is_empty() {
        builder = builder.with_asset_resolver(Box::new(fixture_assets::resolver(&assets)));
    }
    // Issue 116 — thread the per-fixture output intent through both
    // pipelines. `None` keeps the engine's default `SrgbOnly`, which
    // is byte-identical to the pre-Issue-116 baseline; `Some(profile)`
    // routes through `with_color_profile` on the native side and the
    // `render_pdf_raw_with_assets_and_profile` raw export on the WASM
    // side.
    if let Some(profile) = fx.color_profile {
        builder = builder.with_color_profile(profile);
    }
    let engine = builder
        .build()
        .map_err(|e| format!("native builder: {e}"))?;
    let native_pdf = engine
        .render(&html, &css)
        .map_err(|e| format!("native render: {e:?}"))?
        .bytes;

    // --- WASM side ---
    let wasm_pdf = render_in_wasm(
        wasm_engine,
        module,
        &html,
        &css,
        MARGIN_MM,
        &assets,
        fx.color_profile,
    )
    .map_err(|e| format!("wasm render: {e}"))?;

    // --- Compare ---
    let native_sha = sha256(&native_pdf);
    let wasm_sha = sha256(&wasm_pdf);
    if native_sha == wasm_sha {
        debug_assert_eq!(native_pdf.len(), wasm_pdf.len());
        Ok((native_sha, wasm_sha, native_pdf.len()))
    } else {
        // Structured diff per the issue spec: both SHA-256s + both
        // byte lengths so the log line tells you everything you need
        // to start debugging.
        let prefix = first_divergent_byte(&native_pdf, &wasm_pdf);
        Err(format!(
            "byte mismatch: native_len={} wasm_len={} \
             native_sha256={} wasm_sha256={} first_divergent_byte_offset={:?}",
            native_pdf.len(),
            wasm_pdf.len(),
            hex(&native_sha),
            hex(&wasm_sha),
            prefix,
        ))
    }
}

/// Type alias for the seven-argument signed-arg shape `render_pdf_raw`
/// exposes. Hoisted to a `type` so clippy stays happy with the
/// `TypedFunc<…>` lookup below.
type RenderPdfRawFn = TypedFunc<(i32, i32, i32, i32, f32, i32, i32), i32>;

/// Issue 115 — nine-argument shape for the asset-aware export. Two extra
/// `i32`s carry the asset bundle's offset + length inside guest memory.
type RenderPdfRawWithAssetsFn = TypedFunc<(i32, i32, i32, i32, f32, i32, i32, i32, i32), i32>;

/// Issue 116 — ten-argument shape for the asset + colour-profile aware
/// export. The asset offset + length pair carries over from
/// [`RenderPdfRawWithAssetsFn`]; the new `u32` (mapped to `i32` here
/// because wasmtime's `TypedFunc` only accepts the signed integer
/// types) is the profile discriminator: 0 = SrgbOnly, 1 = Fogra39,
/// 2 = SwopV2. Negative values are rejected guest-side.
type RenderPdfRawWithAssetsAndProfileFn =
    TypedFunc<(i32, i32, i32, i32, f32, i32, i32, i32, i32, i32), i32>;

/// Map a [`otisk::ColorProfile`] variant to the `u32` discriminator
/// `render_pdf_raw_with_assets_and_profile` consumes. Pulled into a
/// helper so the harness's encoder + the export's decoder share an
/// obvious source of truth — drift would land as a fixture diverging
/// on a fresh-eye PR rather than silently picking the wrong profile.
fn color_profile_code(profile: otisk::ColorProfile) -> u32 {
    match profile {
        otisk::ColorProfile::SrgbOnly => 0,
        otisk::ColorProfile::Fogra39 => 1,
        otisk::ColorProfile::SwopV2 => 2,
        // `ColorProfile` is exhaustive (no `#[non_exhaustive]`), so adding a
        // variant makes this match fail to compile until the harness gains
        // its code — keeping it in lock-step with `otisk::options`.
    }
}

/// Drive one of the three raw render exports once and return the
/// decoded PDF byte payload (or a diagnostic string on guest-side
/// error). The export selected is the narrowest one that carries the
/// crossings the fixture asks for:
///
/// | assets    | color_profile | export                                       |
/// |-----------|---------------|----------------------------------------------|
/// | empty     | `None`        | `render_pdf_raw`                             |
/// | non-empty | `None`        | `render_pdf_raw_with_assets`                 |
/// | any       | `Some`        | `render_pdf_raw_with_assets_and_profile`     |
///
/// The bookkeeping (placing the bundle in guest memory, encoding the
/// profile discriminator) is local to this function; callers just pass
/// the fixture's optional crossings.
fn render_in_wasm(
    wasm_engine: &WasmEngine,
    module: &Module,
    html: &str,
    css: &str,
    margin_mm: f32,
    assets: &[(&str, Vec<u8>)],
    color_profile: Option<otisk::ColorProfile>,
) -> Result<Vec<u8>, String> {
    let mut store: Store<()> = Store::new(wasm_engine, ());
    let linker: Linker<()> = Linker::new(wasm_engine);
    let instance: Instance = linker
        .instantiate(&mut store, module)
        .map_err(|e| format!("instantiate: {e}"))?;

    let memory: Memory = instance
        .get_memory(&mut store, "memory")
        .ok_or_else(|| "wasm has no `memory` export".to_owned())?;

    // Issue 115 — serialise the bundle on the host side; the WASM guest
    // owns only the decode half.
    let bundle_bytes: Vec<u8> = if assets.is_empty() {
        Vec::new()
    } else {
        encode_asset_bundle(assets)
    };

    // Pull `__heap_base` to find a region above static data. Same pattern
    // as `spike-determinism/tests/parity.rs::run_in_wasm`.
    let heap_base = instance
        .get_global(&mut store, "__heap_base")
        .and_then(|g| g.get(&mut store).i32())
        .map(|v| v as usize)
        .unwrap_or_else(|| memory.data_size(&store));

    // Carve up: input HTML, input CSS, optional asset bundle, output
    // buffer. Pad each region to a 16-byte boundary so a future "use
    // this slot as a struct" change doesn't need to revisit the
    // layout.
    let html_off = align16(heap_base);
    let css_off = align16(html_off + html.len());
    let assets_off = align16(css_off + css.len());
    let out_off = align16(assets_off + bundle_bytes.len());
    let needed_end = out_off + OUTPUT_BUF_CAP;

    let cur_end = memory.data_size(&store);
    if needed_end > cur_end {
        let extra = needed_end - cur_end;
        let pages = extra.div_ceil(65_536);
        memory
            .grow(&mut store, pages as u64)
            .map_err(|e| format!("grow guest memory by {pages} pages: {e}"))?;
    }

    memory
        .write(&mut store, html_off, html.as_bytes())
        .map_err(|e| format!("write html input: {e}"))?;
    memory
        .write(&mut store, css_off, css.as_bytes())
        .map_err(|e| format!("write css input: {e}"))?;
    if !bundle_bytes.is_empty() {
        memory
            .write(&mut store, assets_off, &bundle_bytes)
            .map_err(|e| format!("write asset bundle: {e}"))?;
    }

    let written: i32 = if let Some(profile) = color_profile {
        // Issue 116 — fixture asks for an explicit output intent. Route
        // through the 10-arg export that carries the profile
        // discriminator. The asset bundle may be empty (no resolver
        // needed); the guest treats that arm as "no in-memory resolver"
        // so the SHA-256 still matches the native side.
        let render: RenderPdfRawWithAssetsAndProfileFn = instance
            .get_typed_func(&mut store, "render_pdf_raw_with_assets_and_profile")
            .map_err(|e| {
                format!(
                    "wasm exports no `render_pdf_raw_with_assets_and_profile`: {e}. \
                     Was `otisk-wasm` rebuilt after Issue 116?",
                )
            })?;
        let code = color_profile_code(profile);
        // wasmtime's `TypedFunc` only accepts the signed integer
        // arguments, so we cast through `i32` here (the export
        // reinterprets the bits as `u32`).
        let code_i32 = i32::try_from(code).map_err(|_| {
            format!("color_profile_code returned {code}, which does not fit in i32")
        })?;
        render
            .call(
                &mut store,
                (
                    to_i32(html_off, "html_off")?,
                    to_i32(html.len(), "html_len")?,
                    to_i32(css_off, "css_off")?,
                    to_i32(css.len(), "css_len")?,
                    margin_mm,
                    to_i32(assets_off, "assets_off")?,
                    to_i32(bundle_bytes.len(), "assets_len")?,
                    code_i32,
                    to_i32(out_off, "out_off")?,
                    to_i32(OUTPUT_BUF_CAP, "out_cap")?,
                ),
            )
            .map_err(|e| format!("render_pdf_raw_with_assets_and_profile call: {e}"))?
    } else if assets.is_empty() {
        let render: RenderPdfRawFn = instance
            .get_typed_func(&mut store, "render_pdf_raw")
            .map_err(|e| {
                format!(
                    "wasm exports no `render_pdf_raw`: {e}. \
                     Was `otisk-wasm` built with `--features parity_export`?",
                )
            })?;
        render
            .call(
                &mut store,
                (
                    to_i32(html_off, "html_off")?,
                    to_i32(html.len(), "html_len")?,
                    to_i32(css_off, "css_off")?,
                    to_i32(css.len(), "css_len")?,
                    margin_mm,
                    to_i32(out_off, "out_off")?,
                    to_i32(OUTPUT_BUF_CAP, "out_cap")?,
                ),
            )
            .map_err(|e| format!("render_pdf_raw call: {e}"))?
    } else {
        let render: RenderPdfRawWithAssetsFn = instance
            .get_typed_func(&mut store, "render_pdf_raw_with_assets")
            .map_err(|e| {
                format!(
                    "wasm exports no `render_pdf_raw_with_assets`: {e}. \
                     Was `otisk-wasm` rebuilt after Issue 115?",
                )
            })?;
        render
            .call(
                &mut store,
                (
                    to_i32(html_off, "html_off")?,
                    to_i32(html.len(), "html_len")?,
                    to_i32(css_off, "css_off")?,
                    to_i32(css.len(), "css_len")?,
                    margin_mm,
                    to_i32(assets_off, "assets_off")?,
                    to_i32(bundle_bytes.len(), "assets_len")?,
                    to_i32(out_off, "out_off")?,
                    to_i32(OUTPUT_BUF_CAP, "out_cap")?,
                ),
            )
            .map_err(|e| format!("render_pdf_raw_with_assets call: {e}"))?
    };

    if written < 0 {
        return Err(format!(
            "render_pdf_raw returned negative status {written} (-1 = buffer too small, -2 = invalid args)",
        ));
    }
    let n = written as usize;
    if n < HEADER_LEN {
        return Err(format!("payload too short: {n} bytes"));
    }

    // Decode [status][len][payload].
    let mut header = [0u8; HEADER_LEN];
    memory
        .read(&store, out_off, &mut header)
        .map_err(|e| format!("read result header: {e}"))?;
    let status = i32::from_le_bytes(header[..4].try_into().unwrap());
    let payload_len = u32::from_le_bytes(header[4..].try_into().unwrap()) as usize;
    if HEADER_LEN + payload_len != n {
        return Err(format!(
            "wire-format length mismatch: header says {payload_len} payload bytes, return says {n} total",
        ));
    }
    let mut payload = vec![0u8; payload_len];
    if payload_len > 0 {
        memory
            .read(&store, out_off + HEADER_LEN, &mut payload)
            .map_err(|e| format!("read result payload: {e}"))?;
    }
    if status == 0 {
        Ok(payload)
    } else {
        let msg = String::from_utf8_lossy(&payload).to_string();
        Err(format!("guest error: {msg}"))
    }
}

// -----------------------------------------------------------------------------
// WASM build (recursive `cargo build`)
// -----------------------------------------------------------------------------

fn build_wasm() -> PathBuf {
    wasm_build::build_parity_wasm(&workspace_root())
}

/// Walk up from `CARGO_MANIFEST_DIR` (here `crates/otisk`) to the
/// workspace root. Same trick as in `spike-determinism/tests/parity.rs`.
fn workspace_root() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .expect("CARGO_MANIFEST_DIR has no grandparent — unexpected layout")
}

// -----------------------------------------------------------------------------
// Misc helpers
// -----------------------------------------------------------------------------

fn sha256(bytes: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize().into()
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02x}");
    }
    s
}

fn first_divergent_byte(a: &[u8], b: &[u8]) -> Option<usize> {
    a.iter().zip(b.iter()).position(|(x, y)| x != y).or({
        if a.len() != b.len() {
            Some(a.len().min(b.len()))
        } else {
            None
        }
    })
}

fn align16(n: usize) -> usize {
    (n + 15) & !15
}

fn to_i32(n: usize, name: &'static str) -> Result<i32, String> {
    i32::try_from(n).map_err(|_| format!("{name} = {n} does not fit in i32"))
}

// -----------------------------------------------------------------------------
// CI wiring
// -----------------------------------------------------------------------------

/// Issue 117 — pin the **`wasm-parity-linux` CI job** so a silent
/// deletion of the Linux platform claim is impossible.
///
/// The Issue 117 deliverable is fundamentally a CI-shape change: the
/// pre-existing `wasm-parity` job (Issue 31) already ran the harness
/// on `ubuntu-latest`, but the platform claim was implicit. Issue 117
/// makes it explicit by renaming that job to `wasm-parity-linux` and
/// by documenting the Linux scope in this file's rustdoc. If a future
/// cleanup deletes either the named job or the rustdoc claim without
/// updating the other, the documentation drifts out of sync with
/// reality — exactly the silent failure mode the Phase 7 multi-host
/// work needs guard rails against.
///
/// This test asserts three load-bearing invariants by string-searching
/// the committed `.github/workflows/ci.yml`:
///
/// 1. The `wasm-parity-linux:` job header is present.
/// 2. The job runs on `ubuntu-latest` (a Windows or macOS variant would
///    not satisfy Issue 117's Linux acceptance criterion).
/// 3. The job's command line contains the exact incantation the spec
///    pins — `cargo test -p otisk --features wasm_parity --locked
///    --test wasm_parity`.
///
/// String search rather than YAML parsing is deliberate: the test
/// already runs inside a `cargo test` invocation, so pulling in a
/// `serde_yaml` dependency just to assert the presence of three
/// substrings would be a net negative. If the YAML structure drifts
/// (e.g. the job moves into a `strategy.matrix.os` matrix), this
/// test fails loudly with a literal-substring miss and a maintainer
/// updates the assertion. That is the right friction: the platform
/// claim should not move silently.
#[test]
fn issue_117_ci_yaml_pins_linux_wasm_parity_job() {
    // Walk up from `crates/otisk/` to the workspace root, then read
    // the committed CI workflow. Same trick as `workspace_root()`
    // above — duplicated locally so the test is self-contained.
    let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let ci_yaml_path = manifest_dir
        .parent()
        .and_then(std::path::Path::parent)
        .expect("CARGO_MANIFEST_DIR has no grandparent")
        .join(".github")
        .join("workflows")
        .join("ci.yml");
    let ci_yaml = std::fs::read_to_string(&ci_yaml_path).unwrap_or_else(|e| {
        panic!(
            "Issue 117: failed to read {}: {e} — the CI workflow file \
             must exist at the repo root for the parity Linux gate to \
             land.",
            ci_yaml_path.display(),
        )
    });

    // (1) Job header. `\n  wasm-parity-linux:` is the YAML shape the
    // sibling jobs in this file use — two-space indent under `jobs:`.
    assert!(
        ci_yaml.contains("\n  wasm-parity-linux:\n"),
        "Issue 117: ci.yml is missing the `wasm-parity-linux:` job \
         header. The Linux platform claim in this file's rustdoc is \
         now a lie — restore the job or update the rustdoc.",
    );

    // (2) The job runs on Linux x64: the literal
    // `runs-on: ubuntu-latest` just under the job header.
    //
    // To make sure we're checking the right job (every job carries
    // the same `runs-on` line), we slice the YAML from the
    // `wasm-parity-linux:` header up to the first line indented by
    // exactly two spaces: the next sibling job, or the comment block
    // above it. Everything inside the job is indented further.
    let job_start = ci_yaml
        .find("\n  wasm-parity-linux:\n")
        .expect("job header presence already asserted above");
    let body = &ci_yaml[job_start + 1..];
    let job_end = body
        .match_indices("\n  ")
        .map(|(i, _)| i)
        .find(|&i| !body[i + 3..].starts_with(' '))
        .unwrap_or(body.len());
    let job_window = &body[..job_end];
    assert!(
        job_window.contains("runs-on: ubuntu-latest\n"),
        "Issue 117: `wasm-parity-linux` job does not declare \
         `runs-on: ubuntu-latest`. Issue 117 acceptance pins Linux \
         specifically: moving \
         the job to another runner would silently degrade the \
         platform-coverage claim.",
    );

    // (3) The job's command line. Pinning the exact incantation
    // means a refactor that, e.g., drops `--locked` or swaps the
    // crate name surfaces here rather than as a CI green-on-the-
    // wrong-thing.
    assert!(
        job_window.contains("cargo test -p otisk --features wasm_parity --locked"),
        "Issue 117: `wasm-parity-linux` job does not run the pinned \
         command `cargo test -p otisk --features wasm_parity --locked`. \
         The Issue 117 spec pins this exact incantation; a drift here \
         likely means the parity gate is silently not running.",
    );
    assert!(
        job_window.contains("--test wasm_parity"),
        "Issue 117: `wasm-parity-linux` job does not target the \
         `wasm_parity` integration test. The job is now exercising \
         the wrong test surface — restore `--test wasm_parity`.",
    );
}

// -----------------------------------------------------------------------------
// GH #62 — WOFF2 decoder parity
// -----------------------------------------------------------------------------

/// The `woff2_decode_raw` export's signature: `(in_ptr, in_len,
/// out_ptr, out_cap) -> bytes written` (negative on error).
type Woff2DecodeRawFn = TypedFunc<(i32, i32, i32, i32), i32>;

/// GH #62 GATE 3 — the WOFF2 → sfnt reconstruction must be
/// **byte-identical** on `wasm32-unknown-unknown` and on the host.
///
/// Every codec on this engine's input path clears this bar, and a font
/// decoder has a sharper reason than most to: the `@otisk/preview`
/// bundle and `otisk-server` are supposed to be showing the same
/// artifact, and `otisk-pdf`'s subset tag is a digest over the whole
/// face byte-string, so a single byte of divergence in the
/// reconstruction is a *different font* in one of the two outputs.
///
/// The decoder is integer-only — no floats anywhere in the transform —
/// but `usize` is 32-bit in the guest and 64-bit on the host, and every
/// offset, stream length and padding decision is computed in it. That
/// is the difference this test is looking for.
#[test]
fn gh62_woff2_reconstruction_is_identical_native_and_in_wasm() {
    let wasm_path = build_wasm();
    let wasm_bytes = std::fs::read(&wasm_path)
        .unwrap_or_else(|e| panic!("read wasm artefact {}: {e}", wasm_path.display()));
    let wasm_engine = WasmEngine::default();
    let module = Module::from_binary(&wasm_engine, &wasm_bytes)
        .expect("wasmtime must accept otisk-wasm.wasm");

    let assets = workspace_root()
        .join("crates")
        .join("otisk-text")
        .join("assets");
    let corpus = [
        "font.ttf",
        "font-bold.ttf",
        "NotoSans-VariableFont_wdth_wght.ttf",
        "NotoSansCJKjp-Regular-subset.ttf",
        "NotoSansArabic-Regular.ttf",
        "NotoSansHebrew-Regular.ttf",
        "CFFTest-Regular.otf",
        "MorxTest-Regular.ttf",
    ];
    let variants = [
        (
            "null transform",
            otisk::text::test_woff2::Woff2Options::null(),
        ),
        (
            "glyf transform",
            otisk::text::test_woff2::Woff2Options::transformed(),
        ),
        (
            "glyf + hmtx transform",
            otisk::text::test_woff2::Woff2Options::fully_transformed(),
        ),
    ];

    let mut failures: Vec<String> = Vec::new();
    let mut compared = 0usize;
    for face in corpus {
        let ttf = std::fs::read(assets.join(face))
            .unwrap_or_else(|e| panic!("read corpus face {face}: {e}"));
        for (label, options) in variants {
            let container = otisk::text::test_woff2::encode_woff2(&ttf, options);
            let native = otisk::text::woff2::decode_woff2(&container)
                .unwrap_or_else(|e| panic!("{face} / {label}: native decode failed: {e}"));
            match decode_woff2_in_wasm(&wasm_engine, &module, &container) {
                Ok(guest) => {
                    if guest == native {
                        compared += 1;
                    } else {
                        failures.push(format!(
                            "{face} / {label}: native {} bytes sha256 {} vs guest {} bytes \
                             sha256 {}{}",
                            native.len(),
                            hex(&sha256(&native)),
                            guest.len(),
                            hex(&sha256(&guest)),
                            first_divergent_byte(&native, &guest)
                                .map(|i| format!(", first divergent byte at {i}"))
                                .unwrap_or_default(),
                        ));
                    }
                }
                Err(e) => failures.push(format!("{face} / {label}: {e}")),
            }
        }
    }
    assert!(
        failures.is_empty(),
        "GH #62 wasm parity: {} of {} reconstructions diverged:\n  - {}",
        failures.len(),
        corpus.len() * variants.len(),
        failures.join("\n  - "),
    );
    eprintln!("GH #62 wasm parity: {compared} reconstructions byte-identical native ↔ wasm");
}

/// Drive `woff2_decode_raw` in the guest, using the same
/// carve-above-`__heap_base` pattern as [`render_in_wasm`].
fn decode_woff2_in_wasm(
    wasm_engine: &WasmEngine,
    module: &Module,
    container: &[u8],
) -> Result<Vec<u8>, String> {
    let mut store: Store<()> = Store::new(wasm_engine, ());
    let linker: Linker<()> = Linker::new(wasm_engine);
    let instance: Instance = linker
        .instantiate(&mut store, module)
        .map_err(|e| format!("instantiate: {e}"))?;
    let memory: Memory = instance
        .get_memory(&mut store, "memory")
        .ok_or_else(|| "wasm has no `memory` export".to_owned())?;

    let heap_base = instance
        .get_global(&mut store, "__heap_base")
        .and_then(|g| g.get(&mut store).i32())
        .map(|v| v as usize)
        .unwrap_or_else(|| memory.data_size(&store));

    // The reconstruction is always larger than the container it came
    // out of; four times the input plus a megabyte is slack enough that
    // a `-3` return would mean a real bug rather than a tight buffer.
    let out_cap = container.len() * 4 + (1 << 20);
    let in_off = align16(heap_base);
    let out_off = align16(in_off + container.len());
    let needed_end = out_off + out_cap;
    let cur_end = memory.data_size(&store);
    if needed_end > cur_end {
        let pages = (needed_end - cur_end).div_ceil(65_536);
        memory
            .grow(&mut store, pages as u64)
            .map_err(|e| format!("grow guest memory by {pages} pages: {e}"))?;
    }
    memory
        .write(&mut store, in_off, container)
        .map_err(|e| format!("write container: {e}"))?;

    let decode: Woff2DecodeRawFn = instance
        .get_typed_func(&mut store, "woff2_decode_raw")
        .map_err(|e| {
            format!(
                "wasm exports no `woff2_decode_raw`: {e}. Was `otisk-wasm` rebuilt after \
                 GH #62?",
            )
        })?;
    let written = decode
        .call(
            &mut store,
            (
                to_i32(in_off, "in_off")?,
                to_i32(container.len(), "in_len")?,
                to_i32(out_off, "out_off")?,
                to_i32(out_cap, "out_cap")?,
            ),
        )
        .map_err(|e| format!("call woff2_decode_raw: {e}"))?;
    match written {
        n if n >= 0 => {
            let mut out = vec![0u8; n as usize];
            memory
                .read(&store, out_off, &mut out)
                .map_err(|e| format!("read reconstruction: {e}"))?;
            Ok(out)
        }
        -1 => Err("the guest refused the container as malformed".to_owned()),
        -2 => Err("the guest rejected the pointer arguments".to_owned()),
        -3 => Err(format!("the reconstruction did not fit in {out_cap} bytes")),
        other => Err(format!("woff2_decode_raw returned {other}")),
    }
}

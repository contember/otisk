//! Issue 297 — raster preview backend integration tests.
//!
//! Gated behind the `raster-preview` Cargo feature (the WASM
//! `render_page_rgba` export turns the same feature on). Run with:
//!
//! ```sh
//! cargo test -p otisk --features raster-preview --test raster_preview
//! ```
//!
//! The loose-fidelity comparison against the pdfium golden additionally
//! needs the `visual_regression` feature (which links pdfium):
//!
//! ```sh
//! DYLD_LIBRARY_PATH=/path/to/pdfium/lib \
//!   cargo test -p otisk --features raster-preview,visual_regression \
//!   --test raster_preview
//! ```
//!
//! When pdfium is unavailable the fidelity test degrades to a smoke
//! assertion (dimensions + non-blank), matching the `visual_regression`
//! harness's degradation policy.

#![cfg(feature = "raster-preview")]

use std::path::PathBuf;

use otisk::{DiagCode, Engine, FilesystemResolver};

fn fixture(name: &str, ext: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(format!("{name}{ext}"))
}

fn read(name: &str, ext: &str) -> String {
    let p = fixture(name, ext);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()))
}

/// Fraction of pixels that are not paper-white (`[255,255,255,255]`).
fn ink_fraction(rgba: &[u8]) -> f32 {
    let total = rgba.len() / 4;
    if total == 0 {
        return 0.0;
    }
    let inked = rgba
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|p| !(p[0] == 255 && p[1] == 255 && p[2] == 255))
        .count();
    inked as f32 / total as f32
}

#[test]
fn renders_hello_to_correct_dimensions() {
    let engine = Engine::builder().build().expect("engine builds");
    let html = read("hello", ".html");
    let css = read("hello", ".css");
    // A4 portrait @ 72 dpi (scale 1.0) → 595×842 px (rounded).
    let page = engine
        .render_page_rgba_bounded_with_failure_diagnostics(&html, &css, 0, 1.0, u64::MAX)
        .map(|preview| preview.page)
        .expect("hello renders to RGBA");
    assert_eq!(page.width_px, 595, "A4 width @ 72dpi");
    assert_eq!(page.height_px, 842, "A4 height @ 72dpi");
    assert_eq!(
        page.rgba.len(),
        (page.width_px * page.height_px * 4) as usize,
        "buffer is width*height*4 RGBA bytes",
    );
}

#[test]
fn scale_multiplies_dimensions() {
    let engine = Engine::builder().build().expect("engine builds");
    let html = read("hello", ".html");
    let css = read("hello", ".css");
    let page = engine
        .render_page_rgba_bounded_with_failure_diagnostics(&html, &css, 0, 2.0, u64::MAX)
        .map(|preview| preview.page)
        .expect("renders at 2x");
    // 144 dpi → 2× the 72-dpi device size.
    assert_eq!(page.width_px, 1191); // round(595.2756 * 2)
    assert_eq!(page.height_px, 1684); // round(841.8898 * 2)
}

#[test]
fn output_is_not_blank() {
    let engine = Engine::builder().build().expect("engine builds");
    let html = read("hello", ".html");
    let css = read("hello", ".css");
    let page = engine
        .render_page_rgba_bounded_with_failure_diagnostics(&html, &css, 0, 2.0, u64::MAX)
        .map(|preview| preview.page)
        .expect("renders");
    let ink = ink_fraction(&page.rgba);
    assert!(
        ink > 0.0005,
        "rendered page must carry visible ink (got {ink} non-white fraction)",
    );
    // Sanity: a text page is mostly paper, not a solid fill.
    assert!(ink < 0.5, "a text page should be mostly white (got {ink})");
}

#[test]
fn page_index_out_of_range_errors() {
    let engine = Engine::builder().build().expect("engine builds");
    let html = read("hello", ".html");
    let css = read("hello", ".css");
    let err = engine
        .render_page_rgba_bounded_with_failure_diagnostics(&html, &css, 999, 1.0, u64::MAX)
        .map(|preview| preview.page)
        .expect_err("out-of-range page index must error");
    let msg = format!("{err}");
    assert!(msg.contains("out of range"), "got: {msg}");
}

#[test]
fn page_count_matches_render() {
    let engine = Engine::builder().build().expect("engine builds");
    let html = read("hello", ".html");
    let css = read("hello", ".css");
    let n = engine.page_count(&html, &css).expect("page_count");
    assert!(n >= 1, "hello lays out at least one page");
    // Every reported page must rasterise.
    for i in 0..n {
        let p = engine
            .render_page_rgba_bounded_with_failure_diagnostics(&html, &css, i, 1.0, u64::MAX)
            .map(|preview| preview.page)
            .unwrap_or_else(|e| panic!("page {i} of {n} failed: {e}"));
        assert!(p.width_px > 0 && p.height_px > 0);
    }
}

/// Loose geometric fidelity: the raster backend and pdfium should agree
/// on *where the ink lands* even though the two rasterisers are not
/// pixel-identical. We compare the per-row ink profile (the share of
/// inked pixels in each horizontal band) at a coarse granularity and
/// require a generous correlation — "same page, same layout", not
/// pixel-exact parity. Skips with a warning when pdfium is unavailable.
#[cfg(feature = "visual_regression")]
#[test]
fn loose_geometric_agreement_with_pdfium() {
    use pdfium_render::prelude::*;

    let engine = Engine::builder().build().expect("engine builds");
    let html = read("hello", ".html");
    let css = read("hello", ".css");

    let dpi = 96.0_f32;
    let scale = dpi / 72.0;
    let ours = engine
        .render_page_rgba_bounded_with_failure_diagnostics(&html, &css, 0, scale, u64::MAX)
        .map(|preview| preview.page)
        .expect("raster render");

    let pdf = engine.render(&html, &css).expect("pdf render").bytes;

    let pdfium = match Pdfium::bind_to_library(Pdfium::pdfium_platform_library_name_at_path("./"))
        .or_else(|_| Pdfium::bind_to_system_library())
        .map(Pdfium::new)
    {
        Ok(p) => p,
        Err(e) => {
            eprintln!("pdfium unavailable ({e:?}) — degrading to smoke assertion");
            assert!(ink_fraction(&ours.rgba) > 0.0005, "raster page is blank");
            return;
        }
    };
    let doc = pdfium
        .load_pdf_from_byte_slice(&pdf, None)
        .expect("pdfium loads our PDF");
    let cfg = PdfRenderConfig::new().scale_page_by_factor(scale);
    let page = doc.pages().get(0).expect("page 0");
    let bitmap = page
        .render_with_config(&cfg)
        .expect("pdfium renders page 0");
    let golden = bitmap
        .as_image()
        .expect("pdfium bitmap → image")
        .into_rgba8();

    // Coarse 32-band horizontal ink profile for each image, then compare
    // band-by-band. Resample both to the same band count so differing
    // pixel dimensions don't bias the comparison.
    let bands = 32;
    let ours_prof = ink_profile(&ours.rgba, ours.width_px, ours.height_px, bands);
    let golden_prof = ink_profile(golden.as_raw(), golden.width(), golden.height(), bands);

    // Both must carry ink.
    assert!(ours_prof.iter().sum::<f32>() > 0.0, "raster page blank");
    assert!(golden_prof.iter().sum::<f32>() > 0.0, "pdfium page blank");

    // Pearson correlation of the two band profiles. The two rasterisers
    // hint / antialias differently so we only require a *loose* positive
    // correlation — the bar is "ink lands in the same rows".
    let corr = pearson(&ours_prof, &golden_prof);
    assert!(
        corr > 0.6,
        "raster and pdfium ink profiles disagree on layout (corr={corr:.3}); \
         ours={ours_prof:?} golden={golden_prof:?}",
    );
}

/// Per-band inked-pixel fraction (horizontal bands top→bottom).
#[cfg(feature = "visual_regression")]
fn ink_profile(rgba: &[u8], w: u32, h: u32, bands: usize) -> Vec<f32> {
    let mut prof = vec![0.0f32; bands];
    let mut counts = vec![0u32; bands];
    for y in 0..h {
        let band = ((y as usize) * bands / (h as usize)).min(bands - 1);
        for x in 0..w {
            let i = ((y * w + x) * 4) as usize;
            let inked = !(rgba[i] > 240 && rgba[i + 1] > 240 && rgba[i + 2] > 240);
            if inked {
                prof[band] += 1.0;
            }
            counts[band] += 1;
        }
    }
    for b in 0..bands {
        if counts[b] > 0 {
            prof[b] /= counts[b] as f32;
        }
    }
    prof
}

#[cfg(feature = "visual_regression")]
fn pearson(a: &[f32], b: &[f32]) -> f32 {
    let n = a.len() as f32;
    let ma = a.iter().sum::<f32>() / n;
    let mb = b.iter().sum::<f32>() / n;
    let mut cov = 0.0;
    let mut va = 0.0;
    let mut vb = 0.0;
    for i in 0..a.len() {
        let da = a[i] - ma;
        let db = b[i] - mb;
        cov += da * db;
        va += da * da;
        vb += db * db;
    }
    if va == 0.0 || vb == 0.0 {
        return 0.0;
    }
    cov / (va.sqrt() * vb.sqrt())
}

/// Issue 297 (diagnostics-drift fix) — a document whose `@font-face`
/// cannot be resolved raises an `E0004 FontNotFound` diagnostic on BOTH
/// the PDF render path and the raster preview path. Pre-fix the preview
/// path dropped the stage-3 `font_errors` (and the shared front-end's
/// vec) unread, so the same document reported the diagnostic from
/// `Engine::render` but nothing from the raster path.
///
/// The whole point is diagnostic-code parity: the two paths run the same
/// front-end, so a given document must yield the same set of codes.
#[test]
fn raster_and_render_agree_on_font_load_diagnostic() {
    // Root the resolver at a temp dir that does NOT contain `Inter.ttf`,
    // so the `@font-face` fetch fails and the bundled fallback takes over
    // (a non-fatal `E0004 FontNotFound`). Mirrors tutorial section 4.
    let tmp = std::env::temp_dir();
    let build = || {
        Engine::builder()
            .with_asset_resolver(Box::new(FilesystemResolver::new(&tmp)))
            .build()
            .expect("engine builds")
    };
    let html = "<p>hello</p>";
    let css = r#"@font-face { font-family: 'Inter'; src: url('Inter.ttf'); }
                 body { font-family: 'Inter'; font-size: 12pt; }"#;

    // Print path.
    let render_diags = build().render(html, css).expect("pdf render").diagnostics;
    assert!(
        render_diags
            .iter()
            .any(|d| d.code == DiagCode::FontNotFound),
        "render path must surface E0004 FontNotFound; got {:?}",
        render_diags.iter().map(|d| d.code).collect::<Vec<_>>(),
    );

    // Raster preview path.
    let preview = build()
        .render_page_rgba_bounded_with_failure_diagnostics(html, css, 0, 1.0, u64::MAX)
        .expect("raster render");
    assert!(
        preview
            .diagnostics
            .iter()
            .any(|d| d.code == DiagCode::FontNotFound),
        "raster path must surface the SAME E0004 FontNotFound; got {:?}",
        preview
            .diagnostics
            .iter()
            .map(|d| d.code)
            .collect::<Vec<_>>(),
    );

    // Full parity: the set of codes is identical between the two paths.
    // `DiagCode` is not `Ord`, so key the set on its stable numeric code.
    let code_set = |diags: &[otisk::Diagnostic]| {
        diags
            .iter()
            .map(|d| d.code.code())
            .collect::<std::collections::BTreeSet<u32>>()
    };
    assert_eq!(
        code_set(&render_diags),
        code_set(&preview.diagnostics),
        "render and raster front-end diagnostic codes must match",
    );
}

/// Issue 297 (diagnostics-drift fix) — a fatal front-end failure (here a
/// DOM nested past the `MAX_DOM_DEPTH` guard) aborts identically on both
/// paths: the shared front-end runs the same `check_dom_limits` guard, so
/// both surfaces return the same `RenderError` variant. Locks the
/// "fatal-on-print ⇒ fatal-on-preview" half of the contract.
#[test]
fn raster_and_render_agree_on_fatal_dom_limit() {
    let engine = Engine::builder().build().expect("engine builds");
    // 2000 nested <div>s — comfortably past the 1024 MAX_DOM_DEPTH cap.
    let html = format!("{}<p>x</p>{}", "<div>".repeat(2000), "</div>".repeat(2000));
    let css = "p { font-size: 12pt; }";

    // `RenderResult` is not `Debug`, so unwrap the print-path error arm
    // via `.err()` rather than `expect_err`.
    let render_err = engine
        .render(&html, css)
        .err()
        .expect("deep DOM must abort the print path");
    let raster_err = engine
        .render_page_rgba_bounded_with_failure_diagnostics(&html, css, 0, 1.0, u64::MAX)
        .err()
        .expect("deep DOM must abort the raster path identically")
        .error;

    // Same variant (ResourceLimit) and same "nesting depth" message on
    // both paths — the guard is shared, not duplicated.
    assert!(
        matches!(render_err, otisk::RenderError::ResourceLimit(_)),
        "print path: {render_err:?}",
    );
    assert!(
        matches!(
            raster_err,
            otisk::RasterError::Render(otisk::RenderError::ResourceLimit(_))
        ),
        "raster path: {raster_err:?}",
    );
    assert_eq!(format!("{render_err}"), format!("{raster_err}"));
}

/// Issue 297 — native cold/warm timing for `render_page_rgba`, printed
/// so the orchestrator can capture a deterministic native floor
/// alongside the browser harness's wall-clock numbers. Not an assertion
/// gate (timing is machine-dependent); the `assert` only guards against
/// a pathological regression (a "preview" that takes seconds).
#[test]
fn timing_cold_and_warm_paper_page() {
    use std::time::Instant;

    let engine = Engine::builder().build().expect("engine builds");
    // Use the in-repo text_only fixture: a realistic typical page with no
    // external assets, so the timing is reproducible from a clean checkout.
    let html = read("visual/text_only", ".html");
    let css = read("visual/text_only", ".css");

    let dpi = 96.0_f32;
    let scale = dpi / 72.0;

    let t0 = Instant::now();
    let _cold = engine
        .render_page_rgba_bounded_with_failure_diagnostics(&html, &css, 0, scale, u64::MAX)
        .map(|preview| preview.page)
        .expect("cold render");
    let cold_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let iters = 20;
    let mut samples = Vec::with_capacity(iters);
    for _ in 0..iters {
        let t = Instant::now();
        let _ = engine
            .render_page_rgba_bounded_with_failure_diagnostics(&html, &css, 0, scale, u64::MAX)
            .map(|preview| preview.page)
            .expect("warm render");
        samples.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    samples.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let warm_median = samples[samples.len() / 2];

    println!(
        "[issue-297 native timing] text_only @ {dpi}dpi: cold={cold_ms:.2}ms warm-median={warm_median:.2}ms (n={iters})",
    );
    // Generous guard: a preview that takes >2s/page is broken, not slow.
    assert!(
        warm_median < 2000.0,
        "warm render unexpectedly slow: {warm_median:.2}ms",
    );
}

/// Count pixels matching a predicate over `[r, g, b, a]`.
fn count_pixels(rgba: &[u8], pred: impl Fn(&[u8]) -> bool) -> usize {
    rgba.as_chunks::<4>()
        .0
        .iter()
        .filter(|p| pred(p.as_slice()))
        .count()
}

/// GH issue #16 — an SVG `data:` URI in `<img src>` paints in the raster
/// preview. Previously every SVG carrier was a documented no-op, so the
/// reporter's logos came out blank. This is the issue's minimal repro
/// (url-encoded `<circle fill="#FF0000">` data URI).
#[test]
fn gh16_svg_data_uri_img_paints() {
    let engine = Engine::builder().build().expect("engine builds");
    let html = r##"<!doctype html><html><body>
      <div style="position:absolute;left:0;top:0;width:100px;height:100px">
        <img style="width:100px;height:100px" src="data:image/svg+xml,%3Csvg%20xmlns%3D%22http%3A%2F%2Fwww.w3.org%2F2000%2Fsvg%22%20viewBox%3D%220%200%20100%20100%22%3E%3Ccircle%20cx%3D%2250%22%20cy%3D%2250%22%20r%3D%2245%22%20fill%3D%22%23FF0000%22%2F%3E%3C%2Fsvg%3E">
      </div>
    </body></html>"##;
    let page = engine
        .render_page_rgba_bounded_with_failure_diagnostics(html, "", 0, 1.0, u64::MAX)
        .map(|preview| preview.page)
        .expect("renders");
    let red = count_pixels(&page.rgba, |p| p[0] > 200 && p[1] < 60 && p[2] < 60);
    // CSS px = 0.75pt, so at scale 1 the r=45px circle covers
    // pi * (45 * 0.75)^2 ≈ 3578 device px; demand a meaningful chunk.
    assert!(
        red > 2500,
        "svg data-uri circle must paint red ink (got {red} red px)",
    );
}

/// GH issue #16 — SVG via `background-image: url(data:image/svg+xml,…)`
/// paints in the raster preview.
#[test]
fn gh16_svg_data_uri_background_image_paints() {
    let engine = Engine::builder().build().expect("engine builds");
    let html = r##"<!doctype html><html><body>
      <div style="position:absolute;left:0;top:0;width:100px;height:100px;background-image:url('data:image/svg+xml,%3Csvg%20xmlns%3D%22http%3A%2F%2Fwww.w3.org%2F2000%2Fsvg%22%20viewBox%3D%220%200%2010%2010%22%3E%3Crect%20width%3D%2210%22%20height%3D%2210%22%20fill%3D%22%230000FF%22%2F%3E%3C%2Fsvg%3E');background-size:100px 100px"></div>
    </body></html>"##;
    let page = engine
        .render_page_rgba_bounded_with_failure_diagnostics(html, "", 0, 1.0, u64::MAX)
        .map(|preview| preview.page)
        .expect("renders");
    let blue = count_pixels(&page.rgba, |p| p[2] > 200 && p[0] < 60 && p[1] < 60);
    // 100×100 CSS px box = 75×75 device px = 5625.
    assert!(
        blue > 4000,
        "svg data-uri background must paint blue ink (got {blue} blue px)",
    );
}

/// GH issue #16 — a well-formed inline `<svg>` paints AND its following
/// sibling still paints (the reporter saw siblings vanish; with closed
/// tags the html5ever foreign-content parse keeps them out of the svg
/// subtree, and the svg itself now rasterises).
#[test]
fn gh16_inline_svg_paints_and_preserves_siblings() {
    let engine = Engine::builder().build().expect("engine builds");
    let html = r##"<!doctype html><html><body>
      <div style="position:absolute;left:0;top:0;width:100px;height:100px">
        <svg width="100" height="100" viewBox="0 0 100 100" xmlns="http://www.w3.org/2000/svg"><circle cx="50" cy="50" r="45" fill="#FF0000"/></svg>
      </div>
      <div style="position:absolute;left:0;top:120px;width:100px;height:50px;background:#0000FF"></div>
    </body></html>"##;
    let page = engine
        .render_page_rgba_bounded_with_failure_diagnostics(html, "", 0, 1.0, u64::MAX)
        .map(|preview| preview.page)
        .expect("renders");
    let red = count_pixels(&page.rgba, |p| p[0] > 200 && p[1] < 60 && p[2] < 60);
    let blue = count_pixels(&page.rgba, |p| p[2] > 200 && p[0] < 60 && p[1] < 60);
    assert!(red > 2500, "inline svg circle paints (got {red} red px)");
    // 100×50 CSS px sibling = 75×37.5 device px ≈ 2812.
    assert!(
        blue > 2000,
        "sibling after inline svg still paints (got {blue} blue px)",
    );
}

/// GH issue #16 (companion layout fix) — a `height:100%`/`width:100%`
/// child of an absolutely positioned parent with explicit dimensions
/// paints its background across the full parent area (previously it
/// collapsed to zero height and the reporter had to move fills onto the
/// explicitly-sized box).
#[test]
fn gh16_percent_size_child_of_abs_parent_paints() {
    let engine = Engine::builder().build().expect("engine builds");
    let html = r##"<!doctype html><html><body>
      <div style="position:absolute;left:0;top:0;width:200px;height:120px">
        <div style="width:100%;height:100%;background:#123a2e"></div>
      </div>
    </body></html>"##;
    let page = engine
        .render_page_rgba_bounded_with_failure_diagnostics(html, "", 0, 1.0, u64::MAX)
        .map(|preview| preview.page)
        .expect("renders");
    // 200×120 CSS px = 150×90 device px = 13500; the fill must cover it.
    let inked = count_pixels(&page.rgba, |p| {
        p[0] < 60 && p[1] > 30 && p[1] < 100 && p[2] < 80
    });
    assert!(
        inked > 12000,
        "100%x100% child of a 200x120px abs parent paints its fill (got {inked} px)",
    );
}

// ---------------------------------------------------------------------------
// Issue 469 — the bounded raster entry point
// ---------------------------------------------------------------------------

/// The plain entry points fold "that page does not exist" and "that buffer is
/// too big" into one `ResourceLimit` carrying prose. A host has to answer
/// those differently — one is the caller's index, the other the caller's
/// resolution — so the bounded entry point keeps them apart as data.
#[test]
fn issue469_bounded_raster_separates_the_two_refusals() {
    use otisk::RasterError;

    let engine = Engine::builder().build().expect("engine builds");
    let html = read("hello", ".html");
    let css = read("hello", ".css");

    let pages = engine.page_count(&html, &css).expect("page_count");
    match engine
        .render_page_rgba_bounded_with_failure_diagnostics(&html, &css, 999, 1.0, u64::MAX)
        .map_err(|failure| failure.error)
    {
        Err(RasterError::PageOutOfRange {
            requested,
            pages: n,
        }) => {
            assert_eq!(requested, 999);
            assert_eq!(n, pages, "the refusal must carry the real page count");
        }
        other => panic!(
            "expected PageOutOfRange, got {other:?}",
            other = other.err()
        ),
    }

    // A one-pixel budget cannot fit any real page.
    match engine
        .render_page_rgba_bounded_with_failure_diagnostics(&html, &css, 0, 1.0, 1)
        .map_err(|failure| failure.error)
    {
        Err(RasterError::TooManyPixels {
            width_px,
            height_px,
            max_pixels,
        }) => {
            assert_eq!(max_pixels, 1);
            assert!(
                u64::from(width_px) * u64::from(height_px) > 1,
                "the refusal must report the dimensions it would have allocated",
            );
        }
        other => panic!("expected TooManyPixels, got {other:?}", other = other.err()),
    }
}

/// The budget is a bound, not a ban: a page that fits renders, and its bytes
/// are identical to what the unbounded entry point produces. The bound must
/// not be a second, subtly different rendering path.
#[test]
fn issue469_a_fitting_raster_is_identical_to_the_unbounded_render() {
    let engine = Engine::builder().build().expect("engine builds");
    let html = read("hello", ".html");
    let css = read("hello", ".css");

    let plain = engine
        .render_page_rgba_bounded_with_failure_diagnostics(&html, &css, 0, 1.0, u64::MAX)
        .map(|preview| preview.page)
        .expect("unbounded render");
    let fitting_budget = u64::from(plain.width_px) * u64::from(plain.height_px);
    let bounded = engine
        .render_page_rgba_bounded_with_failure_diagnostics(&html, &css, 0, 1.0, fitting_budget)
        .expect("bounded render");

    assert_eq!(bounded.page.width_px, plain.width_px);
    assert_eq!(bounded.page.height_px, plain.height_px);
    assert_eq!(bounded.page.rgba, plain.rgba, "same pixels, same path");
    assert_eq!(
        bounded.page_count,
        engine.page_count(&html, &css).expect("page_count"),
        "the page count comes off the SAME layout, so it must agree with the \
         one a second layout pass reports",
    );
}

/// The budget is checked at exactly the dimensions the rasteriser allocates —
/// a page whose area equals the budget must pass, and one pixel less must
/// fail. An off-by-one here means the ceiling an operator configures is not
/// the ceiling they get.
#[test]
fn issue469_the_pixel_budget_is_checked_at_the_allocated_extent() {
    let engine = Engine::builder().build().expect("engine builds");
    let html = read("hello", ".html");
    let css = read("hello", ".css");

    let page = engine
        .render_page_rgba_bounded_with_failure_diagnostics(&html, &css, 0, 1.0, u64::MAX)
        .map(|preview| preview.page)
        .expect("renders");
    let exact = u64::from(page.width_px) * u64::from(page.height_px);

    assert!(
        engine
            .render_page_rgba_bounded_with_failure_diagnostics(&html, &css, 0, 1.0, exact)
            .is_ok(),
        "a budget equal to the extent must admit it",
    );
    assert!(
        engine
            .render_page_rgba_bounded_with_failure_diagnostics(&html, &css, 0, 1.0, exact - 1)
            .is_err(),
        "one pixel under must refuse it",
    );
}

/// Issue 234 (M6) — the `mask-clip` painting area in the raster preview,
/// including `no-clip`.
///
/// A 100 pt host with a 200 pt-wide child, masked by a 1×1 white PNG
/// stretched to `mask-size: 200% 200%`. Coverage is 1 under the whole
/// tile, so what survives is exactly *painting area ∩ tile*: under any
/// box keyword the child is cut at the host's box, under `no-clip` the
/// whole child survives. Probing a point on each side of the border-box
/// edge is what makes this a painting-area test rather than an "is
/// anything masked" test.
fn issue234_m6_clip_case(clip: &str) -> (String, &'static str) {
    // 1×1 opaque-white RGB PNG — luminance 255, so the mask contributes
    // geometry and nothing else.
    const WHITE_PNG: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB\
CAIAAACQd1PeAAAADElEQVR42mP4//8/AAX+Av4zEpUUAAAAAElFTkSuQmCC";
    const HTML: &str = "<!doctype html><html><body><div class=\"host\">\
                        <div class=\"kid\"></div></div></body></html>";
    let css = format!(
        "@page {{ size: 200pt 120pt; margin: 0 }} body {{ margin: 0 }} \
         .host {{ width: 100pt; height: 40pt; \
           mask-image: url('{WHITE_PNG}'); mask-mode: luminance; \
           mask-repeat: no-repeat; mask-size: 200% 200%; mask-clip: {clip}; }} \
         .kid {{ width: 200pt; height: 20pt; background: #0000ff; }}"
    );
    (css, HTML)
}

#[test]
fn issue234_m6_no_clip_reveals_paint_outside_the_border_box() {
    let engine = Engine::builder().build().expect("engine builds");
    // (50, 10) is inside the host's border box; (150, 10) is on the part
    // of the child that overhangs it. Both are on the child's fill.
    let probe = |clip: &str| {
        let (css, html) = issue234_m6_clip_case(clip);
        let page = engine
            .render_page_rgba_bounded_with_failure_diagnostics(html, &css, 0, 1.0, u64::MAX)
            .map(|preview| preview.page)
            .expect("preview renders");
        let px = |x: usize, y: usize| {
            let i = (y * page.width_px as usize + x) * 4;
            [page.rgba[i], page.rgba[i + 1], page.rgba[i + 2]]
        };
        (px(50, 10), px(150, 10))
    };
    const BLUE: [u8; 3] = [0, 0, 255];
    const PAPER: [u8; 3] = [255, 255, 255];

    // Every box keyword bounds the mask at the host's own box, so the
    // overhang is masked out. `margin-box` too: the margins are zero
    // here, so it coincides with the border box.
    for clip in ["border-box", "padding-box", "content-box", "margin-box"] {
        let (inside, outside) = probe(clip);
        assert_eq!(inside, BLUE, "`{clip}` must keep the paint inside its box");
        assert_eq!(
            outside, PAPER,
            "`{clip}` must mask out the paint outside its box",
        );
    }
    // `no-clip` is the whole point: the same tile, no bound, so the
    // overhang paints.
    let (inside, outside) = probe("no-clip");
    assert_eq!(inside, BLUE);
    assert_eq!(
        outside, BLUE,
        "`no-clip` must let the mask paint past the border box",
    );
}

/// Issue 234 (M6) — the backend pair, on the same document.
///
/// The masking lane's standing hazard is print and preview drifting on
/// geometry that only one of them is gated on. Both bound the mask with
/// the *same* `SoftMask::clip_*` rect — `no-clip` resolves to the page in
/// the assembler rather than to a `None` each backend interprets — and
/// this is that claim measured: pdfium's raster of the emitted PDF and
/// the preview's own raster, probed at the same two points, for every
/// `mask-clip` value.
///
/// Skips with a warning when pdfium is unavailable, matching the
/// `visual_regression` harness's degradation policy.
#[cfg(feature = "visual_regression")]
#[test]
fn issue234_m6_the_preview_and_the_pdf_agree_on_every_mask_clip_value() {
    use pdfium_render::prelude::*;

    let engine = Engine::builder().build().expect("engine builds");
    let pdfium = match Pdfium::bind_to_library(Pdfium::pdfium_platform_library_name_at_path("./"))
        .or_else(|_| Pdfium::bind_to_system_library())
        .map(Pdfium::new)
    {
        Ok(p) => p,
        Err(e) => {
            eprintln!("pdfium unavailable ({e:?}) — degrading to smoke assertion");
            let (css, html) = issue234_m6_clip_case("no-clip");
            let page = engine
                .render_page_rgba_bounded_with_failure_diagnostics(html, &css, 0, 1.0, u64::MAX)
                .map(|preview| preview.page)
                .expect("preview renders");
            assert!(ink_fraction(&page.rgba) > 0.0005, "preview page is blank");
            return;
        }
    };

    for clip in [
        "border-box",
        "padding-box",
        "content-box",
        "margin-box",
        "no-clip",
    ] {
        let (css, html) = issue234_m6_clip_case(clip);
        let preview = engine
            .render_page_rgba_bounded_with_failure_diagnostics(html, &css, 0, 1.0, u64::MAX)
            .map(|preview| preview.page)
            .expect("preview renders");
        let pdf = engine.render(html, &css).expect("pdf renders").bytes;
        let doc = pdfium
            .load_pdf_from_byte_slice(&pdf, None)
            .expect("pdfium loads our PDF");
        let bitmap = doc
            .pages()
            .get(0)
            .expect("page 0")
            .render_with_config(&PdfRenderConfig::new().scale_page_by_factor(1.0))
            .expect("pdfium renders page 0")
            .as_image()
            .expect("pdfium bitmap → image")
            .into_rgba8();
        assert_eq!(
            (preview.width_px, preview.height_px),
            (bitmap.width(), bitmap.height()),
            "the two rasters must be the same page for `{clip}`",
        );
        for (x, y) in [(50_u32, 10_u32), (150, 10)] {
            let i = ((y * preview.width_px + x) * 4) as usize;
            let ours = [preview.rgba[i], preview.rgba[i + 1], preview.rgba[i + 2]];
            let theirs = bitmap.get_pixel(x, y).0;
            assert_eq!(
                ours,
                [theirs[0], theirs[1], theirs[2]],
                "`mask-clip: {clip}` at ({x}, {y}): the preview and the PDF \
                 must agree about the painting area",
            );
        }
    }
}

/// Issue 234 (M3) — a CSS luminance mask paints in the raster preview.
///
/// The mask source is a 2×1 PNG, black on the left and white on the
/// right, stretched over the box: the element must fade in from left to
/// right, ending fully opaque. Asserting *both* ends is what makes this a
/// mask test rather than an "is anything painted" test — a preview that
/// ignored `mask-image` would paint the left end solid, and one that read
/// the coverage as an alpha mask (the source is fully opaque) would too.
///
/// The coverage bytes come from `otisk_image::coverage_plane`, the same
/// function the PDF emitter hands to its `/DeviceGray` plane; this test
/// and `issue_234_m3_mask_paint.rs`'s byte assertions are the two ends of
/// that shared call.
#[test]
fn issue234_m3_luminance_mask_fades_the_element_in_the_preview() {
    // 2x1 RGB PNG: pixel 0 black (coverage 0), pixel 1 white (coverage
    // 255). Inline so the test needs no fixture asset.
    const MASK_PNG: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAIAAAABCAIAAAB7QOjdAAAAD0lEQVR42mNgYGD4//8/AAYBAv67yYXpAAAAAElFTkSuQmCC";
    let engine = Engine::builder().build().expect("engine builds");
    let html = format!(
        r#"<!doctype html><html><body>
      <div style="width:200pt;height:100pt;
                  background-color:#0000ff;
                  mask-image:url('{MASK_PNG}');
                  mask-mode:luminance;
                  mask-repeat:no-repeat;
                  mask-size:100% 100%"></div>
    </body></html>"#
    );
    let page = engine
        .render_page_rgba_bounded_with_failure_diagnostics(&html, "", 0, 1.0, u64::MAX)
        .map(|preview| preview.page)
        .expect("renders");
    let w = page.width_px as usize;
    // The box starts at the A4 content-box origin (25 mm ≈ 70.9 pt) and
    // runs 200 pt wide, 100 pt tall, at scale 1 = 1 px/pt.
    let (x0, y0) = (71_usize, 71_usize);
    // Mean blue channel over a 6x6 patch, and mean "how far from paper".
    let patch = |cx: usize, cy: usize| -> (f32, f32) {
        let mut blue = 0.0;
        let mut ink = 0.0;
        for dy in 0..6 {
            for dx in 0..6 {
                let i = ((cy + dy) * w + cx + dx) * 4;
                let p = &page.rgba[i..i + 4];
                blue += f32::from(p[2]);
                ink += 255.0 - f32::from(p[0]);
            }
        }
        (blue / 36.0, ink / 36.0)
    };
    let (_, left_ink) = patch(x0 + 3, y0 + 45);
    let (right_blue, right_ink) = patch(x0 + 190, y0 + 45);
    // Coverage ≈ 0.02 at the left edge: what survives must be within a
    // couple of levels of paper white.
    assert!(
        left_ink < 12.0,
        "the mask's black end must leave the fill effectively invisible \
         (ink {left_ink:.1}/255)",
    );
    // Coverage ≈ 0.98 at the right edge: nearly the raw fill.
    assert!(
        right_ink > 230.0 && right_blue > 230.0,
        "the mask's white end must keep the fill \
         (ink {right_ink:.1}/255, blue {right_blue:.1}/255)",
    );
}

/// Issue 234 (M5) — the preview and the print path agree, per source
/// kind, on the coverage they paint.
///
/// The three source kinds M5 adds — a CSS gradient, an SVG used as an
/// image, and a same-document `url(#m)` SVG `<mask>` element — all have
/// something in common that a raster `url(m.png)` does not: **their
/// coverage does not exist until something computes it.** A gradient has
/// to be evaluated; an SVG has to be rendered. Doing either once per
/// backend is precisely the two-implementations hazard the masking plan's
/// §A1.4 / §A5 exists to close (there, the reading of a partially
/// transparent layer differs between pdfium and the RIPs by up to
/// 192/255). So the page assembler computes each of them **once**,
/// through `otisk_image::coverage_of`, and both backends read the same
/// bytes.
///
/// This test is the observable end of that claim. For each kind it
/// renders the same document twice — once to PDF, once to the preview —
/// pulls the `/DeviceGray` plane out of the PDF, and checks the preview's
/// own coverage against it at the same three places across the box. A
/// black box on white paper makes the preview's coverage directly
/// readable as `1 − red/255`.
///
/// The tolerance is 12/255 and it is not slack for a formula difference:
/// the two backends place the *same* plane with different resamplers
/// (tiny-skia's bilinear blit here, pdfium's reconstruction there) and
/// the preview composites in 8-bit sRGB. A backend that had computed its
/// own coverage would miss by far more than this — reading luminance
/// where the other read alpha is 127/255 on the SVG row alone.
#[test]
fn issue234_m5_preview_and_print_agree_on_each_new_source_kind() {
    const SVG_DATA_URL: &str = "data:image/svg+xml;base64,PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHdpZHRoPSI0IiBoZWlnaHQ9IjEiIHZpZXdCb3g9IjAgMCA0IDEiPjxyZWN0IHg9IjAiIHk9IjAiIHdpZHRoPSIyIiBoZWlnaHQ9IjEiIGZpbGw9IiM4MDgwODAiLz48L3N2Zz4=";
    const CSS_BASE: &str = "@page { size: 200pt 120pt; margin: 0 } body { margin: 0 } \
                            div.b { width: 100pt; height: 60pt; background: #000 }";

    let carrier = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"0\" height=\"0\" \
                   viewBox=\"0 0 4 1\"><mask id=\"m\">\
                   <rect x=\"0\" y=\"0\" width=\"2\" height=\"1\" fill=\"#808080\"/>\
                   </mask></svg>";
    let cases: [(&str, String, String); 3] = [
        (
            "a linear gradient",
            "<!doctype html><html><body><div class=\"b\"></div></body></html>".to_owned(),
            "mask-image: linear-gradient(to right, #000, #fff); mask-mode: luminance;".to_owned(),
        ),
        (
            "an SVG used as an image",
            "<!doctype html><html><body><div class=\"b\"></div></body></html>".to_owned(),
            format!(
                "mask-image: url('{SVG_DATA_URL}'); mask-size: 100% 100%; mask-repeat: no-repeat;"
            ),
        ),
        (
            "a url(#m) SVG mask element",
            format!("<!doctype html><html><body>{carrier}<div class=\"b\"></div></body></html>"),
            "mask-image: url(#m);".to_owned(),
        ),
    ];

    for (what, html, declaration) in cases {
        let css = format!("{CSS_BASE} div.b {{ {declaration} }}");
        let engine = Engine::builder().build().expect("engine builds");
        let pdf = engine.render(&html, &css).expect("renders").bytes;
        let plane = device_gray_plane(&pdf)
            .unwrap_or_else(|| panic!("{what} must emit a /DeviceGray coverage plane"));
        let page = engine
            .render_page_rgba_bounded_with_failure_diagnostics(&html, &css, 0, 1.0, u64::MAX)
            .map(|preview| preview.page)
            .expect("preview renders");
        // The `url(#m)` carrier is an inline `<svg>` in the flow, so the
        // masked block does not start at the page origin; find its top
        // by scanning for the first row that has any ink in the left
        // half of the box.
        let stride = page.width_px as usize;
        let top = (0..page.height_px as usize)
            .find(|y| {
                (2..99).any(|x| {
                    let i = (y * stride + x) * 4;
                    page.rgba[i + 3] > 0 && page.rgba[i] < 250
                })
            })
            .unwrap_or_else(|| panic!("{what}: the masked block must paint somewhere"));
        // Deliberately off the SVG rows' hard edge at 0.5: sampling a
        // discontinuity compares two resamplers' idea of where a step
        // lands, which is not what this test is about.
        for fx in [0.15_f32, 0.35, 0.85] {
            let (pw, ph, bytes) = &plane;
            let px = ((*pw as f32 - 1.0) * fx).round() as u32;
            let expected = bytes[((ph / 2) * pw + px) as usize];
            // 1 px/pt at scale 1, and the block is 100 pt wide.
            let x = (100.0 * fx).round() as usize;
            let i = ((top + 30) * stride + x.min(stride - 1)) * 4;
            let observed = 255 - page.rgba[i];
            assert!(
                i32::from(observed).abs_diff(i32::from(expected)) <= 12,
                "{what}: preview and print must paint the same coverage at {fx} \
                 across the box; PDF plane says {expected}, preview shows {observed}",
            );
        }
    }
}

/// The `(width, height, samples)` of the first `/DeviceGray` image
/// XObject in a PDF — the CSS mask's coverage plane in every document
/// this file renders.
fn device_gray_plane(pdf: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let find = |hay: &[u8], needle: &str| {
        hay.windows(needle.len())
            .position(|w| w == needle.as_bytes())
    };
    let at = find(pdf, "/ColorSpace /DeviceGray")?;
    let head = String::from_utf8_lossy(&pdf[at.saturating_sub(120)..at]).into_owned();
    let number = |key: &str| -> Option<u32> {
        let k = head.rfind(key)?;
        head[k + key.len()..]
            .split_whitespace()
            .next()?
            .parse()
            .ok()
    };
    let start = at + find(&pdf[at..], "stream\n")? + 7;
    let end = start + find(&pdf[start..], "\nendstream")?;
    let bytes = miniz_oxide::inflate::decompress_to_vec_zlib(&pdf[start..end]).ok()?;
    Some((number("/Width ")?, number("/Height ")?, bytes))
}

/// The raster methods deprecated in 3.2 are thin forwarders to
/// `render_page_rgba_bounded_with_failure_diagnostics`: the same pixels and
/// diagnostics on success, and on failure the same flattened
/// `RenderError` (an out-of-range page as `ResourceLimit` carrying the
/// sentence `RasterError` writes) or the same `RasterError`.
#[test]
#[allow(deprecated)]
fn deprecated_raster_methods_forward_to_the_canonical_one() {
    let engine = Engine::builder().build().expect("engine builds");
    let html = read("hello", ".html");
    let css = read("hello", ".css");

    let canonical = engine
        .render_page_rgba_bounded_with_failure_diagnostics(&html, &css, 0, 1.0, u64::MAX)
        .expect("canonical render");

    let page = engine
        .render_page_rgba(&html, &css, 0, 1.0)
        .expect("render_page_rgba");
    assert_eq!(page.width_px, canonical.page.width_px);
    assert_eq!(page.height_px, canonical.page.height_px);
    assert_eq!(page.rgba, canonical.page.rgba);

    let preview = engine
        .render_page_rgba_with_diagnostics(&html, &css, 0, 1.0)
        .expect("render_page_rgba_with_diagnostics");
    assert_eq!(preview.page.rgba, canonical.page.rgba);
    assert_eq!(preview.diagnostics, canonical.diagnostics);
    assert_eq!(preview.page_count, canonical.page_count);

    let bounded = engine
        .render_page_rgba_bounded(&html, &css, 0, 1.0, u64::MAX)
        .expect("render_page_rgba_bounded");
    assert_eq!(bounded.page.rgba, canonical.page.rgba);
    assert_eq!(bounded.diagnostics, canonical.diagnostics);

    let pages = canonical.page_count;
    let expected = format!(
        "resource limit exceeded: page_index 999 out of range (document has {pages} page(s))"
    );
    for (name, err) in [
        (
            "render_page_rgba",
            engine
                .render_page_rgba(&html, &css, 999, 1.0)
                .map(|_| ())
                .expect_err("out of range"),
        ),
        (
            "render_page_rgba_with_diagnostics",
            engine
                .render_page_rgba_with_diagnostics(&html, &css, 999, 1.0)
                .map(|_| ())
                .expect_err("out of range"),
        ),
    ] {
        assert!(
            matches!(err, otisk::RenderError::ResourceLimit(_)),
            "{name}: {err:?}"
        );
        assert_eq!(err.to_string(), expected, "{name}");
    }

    match engine.render_page_rgba_bounded(&html, &css, 0, 1.0, 1) {
        Err(otisk::RasterError::TooManyPixels { max_pixels: 1, .. }) => {}
        other => panic!("expected TooManyPixels, got {:?}", other.err()),
    }

    // A scale that puts the page past the 20 000 px per-axis cap. The
    // budgeted methods refuse it before rendering, the unbudgeted ones in
    // the rasteriser, and each keeps the message it has always reported.
    let over_cap = 1000.0;
    let unbudgeted =
        "resource limit exceeded: raster page dimensions are degenerate or exceed the cap";
    let budgeted =
        "resource limit exceeded: raster page dimensions are degenerate or exceed the per-axis cap";
    let err = engine
        .render_page_rgba(&html, &css, 0, over_cap)
        .map(|_| ())
        .expect_err("over the per-axis cap");
    assert_eq!(err.to_string(), unbudgeted, "render_page_rgba");
    let err = engine
        .render_page_rgba_with_diagnostics(&html, &css, 0, over_cap)
        .map(|_| ())
        .expect_err("over the per-axis cap");
    assert_eq!(
        err.to_string(),
        unbudgeted,
        "render_page_rgba_with_diagnostics"
    );
    let err = engine
        .render_page_rgba_bounded(&html, &css, 0, over_cap, u64::MAX)
        .map(|_| ())
        .expect_err("over the per-axis cap");
    assert_eq!(err.to_string(), budgeted, "render_page_rgba_bounded");
    let err = engine
        .render_page_rgba_bounded_with_failure_diagnostics(&html, &css, 0, over_cap, u64::MAX)
        .map(|_| ())
        .expect_err("over the per-axis cap")
        .error;
    assert_eq!(
        err.to_string(),
        budgeted,
        "render_page_rgba_bounded_with_failure_diagnostics"
    );
}

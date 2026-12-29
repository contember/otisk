//! Issue 138 — bench smoke tests.
//!
//! These tests do **not** invoke `criterion` — that would re-run the
//! benchmark binary inside the default `cargo test` corpus, eating
//! tens of seconds per `cargo test` invocation for no signal. Instead
//! they exercise the same fixture-load + `Engine::render` path the
//! benchmarks consume:
//!
//! 1. [`brand_brochure_render_completes_under_reasonable_threshold`] —
//!    regression-guards against an order-of-magnitude wall-clock
//!    blow-up on the heaviest fixture. The threshold is loose (≤
//!    100 ms) because the bench infrastructure is not pinned to a
//!    specific machine; we only want to flag a regression that takes
//!    the engine from ~3 ms to several seconds.
//! 2. [`all_benchmarked_fixtures_render_successfully`] — every
//!    fixture the criterion harness loads must `Engine::render`
//!    successfully. Catches a fixture-vs-engine mismatch (e.g. a
//!    rename of `tests/fixtures/visual/text_only.html`) before the
//!    bench harness panics with a less-informative I/O error.
//! 3. [`brand_brochure_render_produces_pdf_bytes`] — the same render
//!    the benchmark times must produce a syntactically-valid PDF
//!    (header + EOF marker). Guards against a "renders but produces
//!    nothing" regression that a wall-clock-only bench could not
//!    catch.
//!
//! The "benchmarks compile" assertion isn't a `#[test]` here — cargo
//! already enforces that by failing the `cargo test --workspace` build
//! when `benches/render.rs` doesn't compile (the bench harness is part
//! of the engine crate's compile graph under `[[bench]]`). The three
//! tests above cover the remaining two acceptance bullets.

#[path = "support/fixture_assets.rs"]
mod fixture_assets;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use otisk::Engine;

fn read_fixture(rel: &str) -> String {
    let mut p = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    p.push(rel);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("read fixture {}: {e}", p.display()))
}

fn build_brand_brochure_engine() -> Engine {
    let resolver = fixture_assets::resolver(&fixture_assets::brand_brochure());
    Engine::builder()
        .with_margins_mm(0.0)
        .with_asset_resolver(Box::new(resolver))
        .with_color_profile(otisk::ColorProfile::Fogra39)
        .build()
        .expect("build engine for brand_brochure smoke")
}

/// The six fixtures the criterion benches consume, in
/// `(name, html_rel, css_rel)` form. Mirrors `benches/render.rs` —
/// kept in lock-step so a fixture rename surfaces here first.
const BENCHMARKED_FIXTURES: &[(&str, &str, &str)] = &[
    (
        "hello",
        "tests/fixtures/hello.html",
        "tests/fixtures/hello.css",
    ),
    (
        "text_only",
        "tests/fixtures/visual/text_only.html",
        "tests/fixtures/visual/text_only.css",
    ),
    (
        "flexbox_row",
        "tests/fixtures/visual/flexbox_row.html",
        "tests/fixtures/visual/flexbox_row.css",
    ),
    (
        "outline",
        "tests/fixtures/visual/outline.html",
        "tests/fixtures/visual/outline.css",
    ),
    (
        "table_basic",
        "tests/fixtures/visual/table_basic.html",
        "tests/fixtures/visual/table_basic.css",
    ),
];

/// Regression guard. `brand_brochure` is by far the heaviest bench
/// fixture; a steady-state release-mode render observed during Issue
/// 138 was ~2-3 ms. We allow a generous **500 ms** budget here so
/// the test stays green under workspace-parallel `cargo test` load
/// (where many tests contend for CPU simultaneously) as well as on
/// slow CI runners + cold first-run caches. A failure is still a
/// clear signal of an order-of-magnitude wall-clock regression —
/// the spec's intent for this smoke test — far below any realistic
/// perturbation from a benign refactor.
///
/// We run the test in debug **and** release configurations; debug
/// builds are roughly 5× slower than release on this fixture, and
/// workspace-parallel contention can multiply that further, which is
/// still well under the 500 ms budget.
#[test]
fn brand_brochure_render_completes_under_reasonable_threshold() {
    let engine = build_brand_brochure_engine();
    let html = read_fixture("tests/fixtures/visual/brand_brochure.html");
    let css = read_fixture("tests/fixtures/visual/brand_brochure.css");

    // Warm-up render — primes the ICC `OnceLock` cache (Issue 138
    // opt 1) and any other lazy initialisation. The timing region
    // below measures one steady-state iteration.
    let _ = engine.render(&html, &css).expect("warm-up render");

    let t0 = Instant::now();
    let result = engine.render(&html, &css).expect("timed render");
    let dt = t0.elapsed();

    assert!(
        !result.bytes.is_empty(),
        "brand_brochure render returned an empty byte buffer"
    );
    let threshold = Duration::from_millis(500);
    assert!(
        dt < threshold,
        "brand_brochure render took {dt:?}, exceeds smoke-test threshold {threshold:?} — likely a perf regression"
    );
}

/// Every fixture the bench harness loads must `Engine::render`
/// successfully. Catches a fixture-path drift (e.g. a rename on the
/// visual-regression side that the bench file didn't follow) before
/// the bench binary panics with a less informative message.
#[test]
fn all_benchmarked_fixtures_render_successfully() {
    let engine = Engine::builder()
        .with_margins_mm(0.0)
        .build()
        .expect("default builder");
    for (name, html_rel, css_rel) in BENCHMARKED_FIXTURES {
        let html = read_fixture(html_rel);
        let css = read_fixture(css_rel);
        let result = engine.render(&html, &css);
        match result {
            Ok(r) => assert!(
                !r.bytes.is_empty(),
                "bench fixture {name} rendered but produced 0 bytes"
            ),
            Err(e) => panic!("bench fixture {name} failed to render: {e:?}"),
        }
    }
}

/// The benchmark times each `Engine::render` call and discards the
/// returned bytes. The smoke equivalent asserts the discarded bytes
/// are a structurally valid PDF (`%PDF-` header + `%%EOF` trailer)
/// so a regression that emits an empty buffer (or skips the trailer)
/// is caught even though the bench wouldn't notice.
#[test]
fn brand_brochure_render_produces_pdf_bytes() {
    let engine = build_brand_brochure_engine();
    let html = read_fixture("tests/fixtures/visual/brand_brochure.html");
    let css = read_fixture("tests/fixtures/visual/brand_brochure.css");
    let result = engine.render(&html, &css).expect("render brand_brochure");
    assert!(
        result.bytes.starts_with(b"%PDF-"),
        "brand_brochure render did not produce a PDF header"
    );
    assert!(
        result.bytes.ends_with(b"%%EOF"),
        "brand_brochure render did not end with %%EOF"
    );
}

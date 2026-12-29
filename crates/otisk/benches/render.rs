//! Issue 138 — criterion micro-benchmarks for the end-to-end render
//! pipeline.
//!
//! The benchmarks measure wall-clock cost of [`otisk::Engine::render`]
//! against the same `tests/fixtures/visual/` corpus the WASM-parity and
//! visual-regression harnesses consume. Each benchmark loads its fixture
//! files once (outside the timing region), constructs a default
//! `Engine`, and measures one render call per iteration.
//!
//! The headline benchmark is `brand_brochure`: that fixture exercises
//! @color-profile (FOGRA39 CMYK), a bundled cover photo, and a multi-
//! page layout — by far the heaviest fixture in the corpus. The
//! remaining five (`hello`, `text_only`, `flexbox_row`, `outline`,
//! `table_basic`) cover the spectrum of feature combinations that
//! dominate a real document.
//!
//! Run with:
//!
//! ```sh
//! cargo bench -p otisk
//! ```
//!
//! Criterion writes the baselines under `target/criterion/`. Compare
//! two runs with `cargo bench -p otisk -- --save-baseline <name>` and
//! later `cargo bench -p otisk -- --baseline <name>`.

use std::path::{Path, PathBuf};

use criterion::{black_box, criterion_group, criterion_main, Criterion, Throughput};
use otisk::{Engine, InMemoryResolver};

/// Walk up from `CARGO_MANIFEST_DIR` (= `crates/otisk`) to the
/// workspace root. Mirrors `tests/wasm_parity.rs::workspace_root`.
fn workspace_root() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .expect("CARGO_MANIFEST_DIR has no grandparent")
}

fn read_fixture(rel: &str) -> String {
    let mut p = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    p.push(rel);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("read fixture {}: {e}", p.display()))
}

/// Asset bundle for `brand_brochure`. Mirrors
/// `tests/support/fixture_assets.rs::brand_brochure` so the bench
/// observes the same bytes the parity harness does.
fn load_brand_brochure_assets() -> Vec<(&'static str, Vec<u8>)> {
    let png_path = workspace_root().join("crates/otisk/tests/fixtures/visual/assets/logo.png");
    let png = std::fs::read(&png_path)
        .unwrap_or_else(|e| panic!("read fixture asset {}: {e}", png_path.display()));
    vec![
        (
            "CoatedFOGRA39.icc",
            otisk::color::IccProfile::fogra39().bytes().to_vec(),
        ),
        ("assets/logo.png", png),
    ]
}

/// Build a configured `Engine` for a fixture, applying any asset bundle
/// and color profile overrides up-front so the timing region only covers
/// the `render` call.
fn build_engine(assets: &[(&str, Vec<u8>)], color_profile: Option<otisk::ColorProfile>) -> Engine {
    let mut builder = Engine::builder().with_margins_mm(0.0);
    if !assets.is_empty() {
        let mut resolver = InMemoryResolver::new();
        for (url, bytes) in assets {
            resolver.add(*url, bytes.clone());
        }
        builder = builder.with_asset_resolver(Box::new(resolver));
    }
    if let Some(p) = color_profile {
        builder = builder.with_color_profile(p);
    }
    builder.build().expect("build engine for bench")
}

/// One benchmark function per fixture. The helper centralises the
/// "load fixture files + build engine + register a `BenchmarkGroup`
/// with a single timed iteration" boilerplate.
fn bench_fixture(
    c: &mut Criterion,
    name: &str,
    html_rel: &str,
    css_rel: &str,
    assets: &[(&'static str, Vec<u8>)],
    color_profile: Option<otisk::ColorProfile>,
) {
    let html = read_fixture(html_rel);
    let css = read_fixture(css_rel);
    let engine = build_engine(assets, color_profile);

    // Compute the output size once so we can report bytes-per-render
    // throughput. Useful for spotting an emit-side blow-up that doesn't
    // change wall-clock.
    let pdf_bytes = engine
        .render(&html, &css)
        .expect("warm-up render must succeed")
        .bytes;
    let pdf_len = pdf_bytes.len() as u64;

    let mut group = c.benchmark_group("render");
    group.throughput(Throughput::Bytes(pdf_len));
    group.bench_function(name, |b| {
        b.iter(|| {
            let r = engine
                .render(black_box(&html), black_box(&css))
                .expect("render");
            black_box(r.bytes)
        });
    });
    group.finish();
}

fn bench_brand_brochure(c: &mut Criterion) {
    bench_fixture(
        c,
        "brand_brochure",
        "tests/fixtures/visual/brand_brochure.html",
        "tests/fixtures/visual/brand_brochure.css",
        &load_brand_brochure_assets(),
        Some(otisk::ColorProfile::Fogra39),
    );
}

fn bench_hello(c: &mut Criterion) {
    bench_fixture(
        c,
        "hello",
        "tests/fixtures/hello.html",
        "tests/fixtures/hello.css",
        &[],
        None,
    );
}

fn bench_text_only(c: &mut Criterion) {
    bench_fixture(
        c,
        "text_only",
        "tests/fixtures/visual/text_only.html",
        "tests/fixtures/visual/text_only.css",
        &[],
        None,
    );
}

fn bench_flexbox_row(c: &mut Criterion) {
    bench_fixture(
        c,
        "flexbox_row",
        "tests/fixtures/visual/flexbox_row.html",
        "tests/fixtures/visual/flexbox_row.css",
        &[],
        None,
    );
}

fn bench_outline(c: &mut Criterion) {
    bench_fixture(
        c,
        "outline",
        "tests/fixtures/visual/outline.html",
        "tests/fixtures/visual/outline.css",
        &[],
        None,
    );
}

fn bench_table_basic(c: &mut Criterion) {
    bench_fixture(
        c,
        "table_basic",
        "tests/fixtures/visual/table_basic.html",
        "tests/fixtures/visual/table_basic.css",
        &[],
        None,
    );
}

criterion_group!(
    benches,
    bench_brand_brochure,
    bench_hello,
    bench_text_only,
    bench_flexbox_row,
    bench_outline,
    bench_table_basic,
);
criterion_main!(benches);

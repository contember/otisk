//! Issue 139 — WASM perf measurement (wasmtime baseline + browser-harness
//! hand-off).
//!
//! Phase 5 closed without browser-side wall-clock numbers; Issue 138
//! shipped the native criterion baseline. This test runs the WASM
//! artefact (`otisk-wasm` with the Issue 31 `parity_export` raw
//! C-ABI) under `wasmtime` against the same six fixtures the criterion
//! benches (`crates/otisk/benches/render.rs`) consume, captures
//! per-fixture wall-clock medians, and emits a `schema_version: 1`
//! JSON document compatible with the browser harness under
//! `crates/otisk-wasm/perf-harness/`.
//!
//! ## Why wasmtime, not Chrome / Firefox / Safari?
//!
//! The agent loop runs in a CI-like environment without browser
//! access — capturing live browser numbers requires a human at a
//! desktop. The wasmtime measurement is the **CI-runnable** half of
//! Issue 139: it gives a real WASM-runtime baseline on the same
//! physical hardware as the native criterion run, so the
//! `wasmtime / native` ratio is at least a defensible upper bound on
//! the "WASM cost" the spec asked us to confirm.
//!
//! The other half — running the browser harness in each of Chrome /
//! Firefox / Safari, exporting the JSON, and appending the per-browser
//! medians to `docs/phase6-performance-report.md` §2 — is documented
//! as a manual-capture follow-up in the report and in
//! `crates/otisk-wasm/perf-harness/README.md`. The two surfaces emit
//! the same JSON schema (`schema_version: 1`) so the report can sit on
//! top of a single parser.
//!
//! ## How to run
//!
//! Gated behind the same `wasm_parity` Cargo feature as the byte-parity
//! harness so a default `cargo test` does not require
//! `wasm32-unknown-unknown` installed:
//!
//! ```text
//! rustup target add wasm32-unknown-unknown
//!
//! # Schema-validating run (fast, dev profile). This is what the
//! # workspace `cargo test --workspace --all-features --locked` gate
//! # executes; the harness reports numbers but they reflect the
//! # **dev profile** of the host code (the wasmtime VM is unoptimized).
//! cargo test -p otisk --features wasm_parity --locked \
//!     --test issue_139_wasm_perf -- --nocapture
//!
//! # Canonical baseline run (release profile). Use this when capturing
//! # numbers for the Phase 6 §2 report — the wasmtime VM is optimized
//! # so the medians are 10-15× lower and the ratio vs native
//! # release-mode lands at the 2.0-2.5× the spec's pre-Phase-5
//! # estimate predicted.
//! cargo test --release -p otisk --features wasm_parity --locked \
//!     --test issue_139_wasm_perf -- --nocapture
//! ```
//!
//! Output:
//! * `target/issue_139_wasm_perf/results.json` — the schema-1 JSON document.
//! * `target/issue_139_wasm_perf/fixtures/CoatedFOGRA39.icc` — the
//!   FOGRA39 ICC profile bytes, written so the browser harness under
//!   `crates/otisk-wasm/perf-harness/` can pick them up without
//!   pulling another copy of the engine source tree.
//!
//! ## What is NOT measured here
//!
//! * Browser-specific JIT behaviour (V8 / SpiderMonkey / JavaScriptCore).
//! * `wasm-bindgen` glue overhead (the parity artefact uses the raw
//!   C-ABI, not the JS shim).
//! * Cross-platform WASM perf (Issue 117 covers byte-parity on Linux
//!   but not perf).
//! * Memory consumption (`performance.memory` is browser-only).

// Linux-only: like `wasm_parity.rs`, this shells out to a full
// `cargo build --target wasm32-unknown-unknown` release compile, which is
// slow and redundant on the macOS/Windows `test` matrix entries. wasm
// perf parity is exercised on the Linux entry only. See ci.yml.
#![cfg(all(feature = "wasm_parity", target_os = "linux"))]

#[path = "support/wasm_build.rs"]
mod wasm_build;

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use otisk::{Engine, InMemoryResolver};
use wasmtime::{Engine as WasmEngine, Instance, Linker, Memory, Module, Store, TypedFunc};

// -----------------------------------------------------------------------------
// Fixture set — mirrors crates/otisk/benches/render.rs verbatim
// -----------------------------------------------------------------------------

/// Asset-bundle loader signature. Factored out so clippy's
/// `type_complexity` lint stays happy with the `Option<...>` field
/// below.
type AssetBundleLoader = fn() -> Vec<(&'static str, Vec<u8>)>;

/// One bench fixture. The shape mirrors `wasm_parity::Fixture` so the
/// resolver / colour-profile crossings can ride the same render-in-wasm
/// path; the only divergence is that we own a `Vec<u8>` per asset rather
/// than borrowing — borrowing would let one fixture's loader leak into
/// another via static state, which is fine for the parity harness (it
/// reloads per fixture) but invites mistakes here.
struct PerfFixture {
    name: &'static str,
    html_rel: &'static str,
    css_rel: &'static str,
    /// `None` ⇒ no resolver crossing needed; `Some(loader)` ⇒ a
    /// resolver pre-populated with the loader's URL / bytes pairs.
    asset_bundle: Option<AssetBundleLoader>,
    color_profile: Option<otisk::ColorProfile>,
}

/// Mirrors `BENCHMARKED_FIXTURES` in `tests/bench_smoke.rs` and the six
/// `bench_*` functions in `benches/render.rs`. Keeping the three lists
/// in lock-step is a manual chore today; if it drifts the criterion
/// vs wasmtime comparison stops being meaningful, but the test still
/// passes (it just measures a subset).
const PERF_FIXTURES: &[PerfFixture] = &[
    PerfFixture {
        name: "hello",
        html_rel: "tests/fixtures/hello.html",
        css_rel: "tests/fixtures/hello.css",
        asset_bundle: None,
        color_profile: None,
    },
    PerfFixture {
        name: "text_only",
        html_rel: "tests/fixtures/visual/text_only.html",
        css_rel: "tests/fixtures/visual/text_only.css",
        asset_bundle: None,
        color_profile: None,
    },
    PerfFixture {
        name: "flexbox_row",
        html_rel: "tests/fixtures/visual/flexbox_row.html",
        css_rel: "tests/fixtures/visual/flexbox_row.css",
        asset_bundle: None,
        color_profile: None,
    },
    PerfFixture {
        name: "outline",
        html_rel: "tests/fixtures/visual/outline.html",
        css_rel: "tests/fixtures/visual/outline.css",
        asset_bundle: None,
        color_profile: None,
    },
    PerfFixture {
        name: "table_basic",
        html_rel: "tests/fixtures/visual/table_basic.html",
        css_rel: "tests/fixtures/visual/table_basic.css",
        asset_bundle: None,
        color_profile: None,
    },
    PerfFixture {
        name: "brand_brochure",
        html_rel: "tests/fixtures/visual/brand_brochure.html",
        css_rel: "tests/fixtures/visual/brand_brochure.css",
        asset_bundle: Some(load_brand_brochure_assets),
        color_profile: Some(otisk::ColorProfile::Fogra39),
    },
];

const MARGIN_MM: f32 = 0.0;

/// Header byte count for the `render_pdf_raw*` exports — `[status: i32]
/// [payload_len: u32]`. Must match the constants in
/// `crates/otisk-wasm/src/lib.rs`.
const HEADER_LEN: usize = 8;

/// Upper bound on a single rendered PDF. Matches the cap pinned by
/// `tests/wasm_parity.rs::OUTPUT_BUF_CAP` — Issue 116's
/// `brand_brochure` is the heaviest fixture (~2 MiB).
const OUTPUT_BUF_CAP: usize = 4 << 20;

/// Iterations per fixture for the wasmtime baseline. Twelve is the
/// smallest count that still gives a stable median on a quiet laptop;
/// the criterion native run (Issue 138) uses 100, but wasmtime is
/// ~3× slower per iteration so a budget-conscious 12 here keeps the
/// test under a couple of minutes total. The samples vector goes into
/// the JSON output so a downstream consumer can re-derive any
/// percentile.
const WASMTIME_ITERATIONS: usize = 12;

/// Iterations per fixture for the paired native run inside this same
/// test process. **This is a `test`-profile (dev) measurement** — the
/// host code is unoptimized, so the raw `native_*_ms` numbers under-
/// state release-mode native performance. The number is still useful
/// as a sanity check (a 100× regression would still show up here)
/// and lets the JSON document carry a self-contained ratio. The
/// canonical native baseline lives in
/// `docs/phase6-performance-report.md` §1 — captured under `cargo
/// bench` (release profile via the `bench` profile inheriting from
/// `release`). The report's §2 table joins **wasmtime_median_ms**
/// from this document against **release_native_median_ms** from §1.
const NATIVE_ITERATIONS: usize = 24;

// -----------------------------------------------------------------------------
// Asset bundles
// -----------------------------------------------------------------------------

/// Mirrors `tests/support/fixture_assets.rs::brand_brochure` and
/// `benches/render.rs::load_brand_brochure_assets`. Bundling the FOGRA39
/// profile bytes + the cover-photo PNG is the only thing the
/// `brand_brochure` fixture needs to render to byte-identical output on
/// both native and WASM sides.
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

// -----------------------------------------------------------------------------
// Harness types
// -----------------------------------------------------------------------------

/// Per-fixture timings, ready for JSON emit. Plain old data so the
/// emit-side formatting is mechanical.
struct FixtureRow {
    name: &'static str,
    bytes: usize,
    wasmtime_samples_ms: Vec<f64>,
    native_samples_ms: Vec<f64>,
    color_profile: Option<otisk::ColorProfile>,
}

/// The cached harness result — `OnceLock`-d so the two `#[test]`
/// functions don't re-run the (slow) wasmtime build + measurement.
/// Cargo runs tests in parallel; `OnceLock::get_or_init` is
/// thread-safe (the first test to enter does the work, the other
/// waits).
struct HarnessOutput {
    json: String,
    fixture_names: Vec<&'static str>,
    fixture_count: usize,
}

fn harness_results() -> &'static HarnessOutput {
    static CACHE: OnceLock<HarnessOutput> = OnceLock::new();
    CACHE.get_or_init(run_harness)
}

// -----------------------------------------------------------------------------
// Top-level test cases
// -----------------------------------------------------------------------------

/// Acceptance bullet — first of the two harness tests. The harness must
/// emit a JSON document that:
///   1. Round-trips through a minimal hand-rolled validator (balanced
///      braces / brackets, balanced double-quote strings).
///   2. Carries the schema discriminators every downstream consumer
///      relies on: `schema_version`, `kind`, `runtime`, `issue`,
///      `fixtures`.
///   3. Pins `schema_version: 1` and `kind: "wasmtime"` so a future
///      schema bump shows up as a deliberate test edit, not a silent
///      drift.
#[test]
fn issue_139_perf_harness_emits_valid_json() {
    let results = harness_results();
    let json = &results.json;

    // (1) Structural validity — a hand-rolled scanner over the bytes.
    // We deliberately avoid `serde_json` to keep the engine crate's
    // dev-dep tree unchanged (the Issue 139 narrowing forbids dep
    // bumps); the scanner is enough to flag a missed `}` from a
    // formatting bug.
    assert_json_well_formed(json);

    // (2) Schema discriminators. Substring-match on the canonical
    // key:value spellings emitted by `format_results_as_json`.
    let required = [
        "\"schema_version\": 1",
        "\"issue\": \"139\"",
        "\"kind\": \"wasmtime\"",
        "\"runtime\": \"wasmtime\"",
        "\"fixtures\":",
        "\"native_median_ms\":",
        "\"ratio_vs_native\":",
        "\"samples_ms\":",
    ];
    for needle in required {
        assert!(
            json.contains(needle),
            "issue 139 JSON missing required key/value spelling {needle:?}.\n\
             Full document:\n{json}"
        );
    }
}

/// Acceptance bullet — second of the two harness tests. The harness
/// must report timings for at least 5 fixtures (the Issue 139 spec's
/// "5-10 fixtures" floor) AND must include the five non-`brand_brochure`
/// fixtures the native criterion bench (`benches/render.rs`) covers, so
/// the wasmtime-vs-native ratio is computable for every entry in the
/// native baseline table.
#[test]
fn issue_139_perf_harness_covers_all_5_fixtures() {
    let results = harness_results();
    assert!(
        results.fixture_count >= 5,
        "issue 139 harness reported {} fixture(s); spec requires ≥ 5",
        results.fixture_count
    );
    let expected: &[&str] = &[
        "hello",
        "text_only",
        "flexbox_row",
        "outline",
        "table_basic",
    ];
    for name in expected {
        assert!(
            results.fixture_names.contains(name),
            "issue 139 harness did not report fixture {name:?}; reported: {:?}",
            results.fixture_names
        );
    }
}

// -----------------------------------------------------------------------------
// Harness — build the WASM artefact, run each fixture native + wasmtime
// -----------------------------------------------------------------------------

fn run_harness() -> HarnessOutput {
    eprintln!("issue 139: building WASM artefact …");
    let wasm_path = build_wasm();
    eprintln!("issue 139: built {}", wasm_path.display());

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

    let mut rows: Vec<FixtureRow> = Vec::new();
    for fx in PERF_FIXTURES {
        let row = measure_fixture(fx, &wasm_engine, &module)
            .unwrap_or_else(|e| panic!("issue 139: fixture {} failed: {e}", fx.name));
        eprintln!(
            "issue 139: {} — wasmtime median {:.3} ms, native median {:.3} ms (n_wasm={}, n_native={}, bytes={})",
            row.name,
            median(&row.wasmtime_samples_ms),
            median(&row.native_samples_ms),
            row.wasmtime_samples_ms.len(),
            row.native_samples_ms.len(),
            row.bytes,
        );
        rows.push(row);
    }

    let json = format_results_as_json(&rows);
    let out_dir = workspace_root().join("target").join("issue_139_wasm_perf");
    std::fs::create_dir_all(&out_dir).expect("create issue_139_wasm_perf out dir");
    let out_path = out_dir.join("results.json");
    std::fs::write(&out_path, &json).expect("write results.json");
    eprintln!("issue 139: wrote {}", out_path.display());

    // Also drop the FOGRA39 ICC profile bytes next to the JSON so the
    // browser harness under `crates/otisk-wasm/perf-harness/` can
    // pull a copy without re-encoding the engine internals. The path
    // is referenced from `perf-harness/README.md` §Setup.
    let fixtures_out = out_dir.join("fixtures");
    std::fs::create_dir_all(&fixtures_out).expect("create issue_139_wasm_perf fixtures dir");
    std::fs::write(
        fixtures_out.join("CoatedFOGRA39.icc"),
        otisk::color::IccProfile::fogra39().bytes(),
    )
    .expect("write FOGRA39 ICC profile");

    let fixture_names: Vec<&'static str> = rows.iter().map(|r| r.name).collect();
    let fixture_count = rows.len();
    HarnessOutput {
        json,
        fixture_names,
        fixture_count,
    }
}

fn measure_fixture(
    fx: &PerfFixture,
    wasm_engine: &WasmEngine,
    module: &Module,
) -> Result<FixtureRow, String> {
    let html = read_fixture(fx.html_rel);
    let css = read_fixture(fx.css_rel);
    let assets: Vec<(&'static str, Vec<u8>)> =
        fx.asset_bundle.map(|loader| loader()).unwrap_or_default();

    // --- Native side: build engine + run NATIVE_ITERATIONS samples.
    let mut builder = Engine::builder().with_margins_mm(MARGIN_MM);
    if !assets.is_empty() {
        let mut resolver = InMemoryResolver::new();
        for (url, bytes) in &assets {
            resolver.add(*url, bytes.clone());
        }
        builder = builder.with_asset_resolver(Box::new(resolver));
    }
    if let Some(profile) = fx.color_profile {
        builder = builder.with_color_profile(profile);
    }
    let native_engine = builder
        .build()
        .map_err(|e| format!("native builder: {e}"))?;

    // One warm-up to prime the Issue 138 ICC `OnceLock`.
    let warm = native_engine
        .render(&html, &css)
        .map_err(|e| format!("native warm-up: {e:?}"))?
        .bytes;
    let bytes = warm.len();

    let mut native_samples_ms = Vec::with_capacity(NATIVE_ITERATIONS);
    for _ in 0..NATIVE_ITERATIONS {
        let t0 = Instant::now();
        let _ = native_engine
            .render(&html, &css)
            .map_err(|e| format!("native render: {e:?}"))?
            .bytes;
        native_samples_ms.push(elapsed_ms(t0.elapsed()));
    }

    // --- WASM side: WASMTIME_ITERATIONS samples through a fresh wasmtime
    //     store per iteration so guest memory cannot leak state between
    //     samples (matches the parity harness's per-fixture instantiate
    //     pattern).
    // One warm-up.
    let _ = render_in_wasm(
        wasm_engine,
        module,
        &html,
        &css,
        MARGIN_MM,
        &assets,
        fx.color_profile,
    )
    .map_err(|e| format!("wasm warm-up: {e}"))?;

    let mut wasmtime_samples_ms = Vec::with_capacity(WASMTIME_ITERATIONS);
    for _ in 0..WASMTIME_ITERATIONS {
        let t0 = Instant::now();
        let _ = render_in_wasm(
            wasm_engine,
            module,
            &html,
            &css,
            MARGIN_MM,
            &assets,
            fx.color_profile,
        )
        .map_err(|e| format!("wasm render: {e}"))?;
        wasmtime_samples_ms.push(elapsed_ms(t0.elapsed()));
    }

    Ok(FixtureRow {
        name: fx.name,
        bytes,
        wasmtime_samples_ms,
        native_samples_ms,
        color_profile: fx.color_profile,
    })
}

// -----------------------------------------------------------------------------
// WASM driver — mirrors crates/otisk/tests/wasm_parity.rs::render_in_wasm
// -----------------------------------------------------------------------------

type RenderPdfRawFn = TypedFunc<(i32, i32, i32, i32, f32, i32, i32), i32>;
type RenderPdfRawWithAssetsFn = TypedFunc<(i32, i32, i32, i32, f32, i32, i32, i32, i32), i32>;
type RenderPdfRawWithAssetsAndProfileFn =
    TypedFunc<(i32, i32, i32, i32, f32, i32, i32, i32, i32, i32), i32>;

fn color_profile_code(profile: otisk::ColorProfile) -> u32 {
    match profile {
        otisk::ColorProfile::SrgbOnly => 0,
        otisk::ColorProfile::Fogra39 => 1,
        otisk::ColorProfile::SwopV2 => 2,
    }
}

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

    let bundle_bytes: Vec<u8> = if assets.is_empty() {
        Vec::new()
    } else {
        encode_asset_bundle(assets)
    };

    let heap_base = instance
        .get_global(&mut store, "__heap_base")
        .and_then(|g| g.get(&mut store).i32())
        .map(|v| v as usize)
        .unwrap_or_else(|| memory.data_size(&store));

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
        let render: RenderPdfRawWithAssetsAndProfileFn = instance
            .get_typed_func(&mut store, "render_pdf_raw_with_assets_and_profile")
            .map_err(|e| {
                format!(
                    "wasm exports no `render_pdf_raw_with_assets_and_profile`: {e}. \
                     Was `otisk-wasm` rebuilt after Issue 116?"
                )
            })?;
        let code = color_profile_code(profile);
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
                     Was `otisk-wasm` built with `--features parity_export`?"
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
                     Was `otisk-wasm` rebuilt after Issue 115?"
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
            "render_pdf_raw returned negative status {written} (-1 = buffer too small, -2 = invalid args)"
        ));
    }
    let n = written as usize;
    if n < HEADER_LEN {
        return Err(format!("payload too short: {n} bytes"));
    }

    let mut header = [0u8; HEADER_LEN];
    memory
        .read(&store, out_off, &mut header)
        .map_err(|e| format!("read result header: {e}"))?;
    let status = i32::from_le_bytes(header[..4].try_into().unwrap());
    let payload_len = u32::from_le_bytes(header[4..].try_into().unwrap()) as usize;
    if HEADER_LEN + payload_len != n {
        return Err(format!(
            "wire-format length mismatch: header says {payload_len} payload bytes, return says {n} total"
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
// WASM build (recursive `cargo build`): shared with wasm_parity, see support/wasm_build.rs
// -----------------------------------------------------------------------------

fn build_wasm() -> PathBuf {
    wasm_build::build_parity_wasm(&workspace_root())
}

fn workspace_root() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .expect("CARGO_MANIFEST_DIR has no grandparent — unexpected layout")
}

fn read_fixture(rel: &str) -> String {
    let mut p = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    p.push(rel);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("read fixture {}: {e}", p.display()))
}

// -----------------------------------------------------------------------------
// Misc helpers
// -----------------------------------------------------------------------------

fn align16(n: usize) -> usize {
    (n + 15) & !15
}

fn to_i32(n: usize, name: &'static str) -> Result<i32, String> {
    i32::try_from(n).map_err(|_| format!("{name} = {n} does not fit in i32"))
}

fn elapsed_ms(d: Duration) -> f64 {
    // Sub-microsecond resolution: criterion uses the same nanosecond
    // unit; sticking with `as_nanos -> /1e6` keeps the two readouts
    // directly comparable when an operator eyeballs them.
    (d.as_nanos() as f64) / 1_000_000.0
}

fn median(samples: &[f64]) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    let mut sorted: Vec<f64> = samples.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        sorted[mid]
    } else {
        (sorted[mid - 1] + sorted[mid]) / 2.0
    }
}

fn min_f64(samples: &[f64]) -> f64 {
    samples
        .iter()
        .copied()
        .fold(f64::INFINITY, |a, b| if a < b { a } else { b })
}

fn max_f64(samples: &[f64]) -> f64 {
    samples
        .iter()
        .copied()
        .fold(f64::NEG_INFINITY, |a, b| if a > b { a } else { b })
}

fn color_profile_name(p: Option<otisk::ColorProfile>) -> &'static str {
    match p {
        None => "null",
        Some(otisk::ColorProfile::SrgbOnly) => "\"srgb\"",
        Some(otisk::ColorProfile::Fogra39) => "\"fogra39\"",
        Some(otisk::ColorProfile::SwopV2) => "\"swop_v2\"",
    }
}

// -----------------------------------------------------------------------------
// JSON emit — schema_version: 1, shared with the browser harness
// -----------------------------------------------------------------------------

fn format_results_as_json(rows: &[FixtureRow]) -> String {
    // We hand-format the JSON rather than pulling `serde_json` into the
    // dev-dep tree (Issue 139 narrowing forbids dep bumps). The shape
    // mirrors `crates/otisk-wasm/perf-harness/harness.js`'s emit so a
    // downstream parser doesn't care which surface produced the bytes.
    let mut s = String::new();
    s.push_str("{\n");
    s.push_str("  \"schema_version\": 1,\n");
    s.push_str("  \"issue\": \"139\",\n");
    s.push_str("  \"kind\": \"wasmtime\",\n");
    s.push_str("  \"runtime\": \"wasmtime\",\n");
    s.push_str(&format!(
        "  \"host\": {{ \"os\": \"{}\", \"arch\": \"{}\" }},\n",
        std::env::consts::OS,
        std::env::consts::ARCH,
    ));
    s.push_str(&format!(
        "  \"wasmtime_iterations\": {WASMTIME_ITERATIONS},\n"
    ));
    s.push_str(&format!("  \"native_iterations\": {NATIVE_ITERATIONS},\n"));
    s.push_str("  \"fixtures\": [\n");
    let last = rows.len().saturating_sub(1);
    for (i, row) in rows.iter().enumerate() {
        let wasm_median = median(&row.wasmtime_samples_ms);
        let native_median = median(&row.native_samples_ms);
        let ratio = if native_median > 0.0 {
            wasm_median / native_median
        } else {
            f64::NAN
        };
        s.push_str("    {\n");
        s.push_str(&format!("      \"name\": \"{}\",\n", row.name));
        s.push_str(&format!("      \"bytes\": {},\n", row.bytes));
        s.push_str(&format!(
            "      \"color_profile\": {},\n",
            color_profile_name(row.color_profile)
        ));
        s.push_str(&format!(
            "      \"iterations\": {},\n",
            row.wasmtime_samples_ms.len()
        ));
        s.push_str(&format!("      \"median_ms\": {:.6},\n", wasm_median));
        s.push_str(&format!(
            "      \"min_ms\": {:.6},\n",
            min_f64(&row.wasmtime_samples_ms)
        ));
        s.push_str(&format!(
            "      \"max_ms\": {:.6},\n",
            max_f64(&row.wasmtime_samples_ms)
        ));
        s.push_str(&format!(
            "      \"samples_ms\": {},\n",
            format_f64_array(&row.wasmtime_samples_ms)
        ));
        s.push_str(&format!(
            "      \"native_median_ms\": {:.6},\n",
            native_median
        ));
        s.push_str(&format!(
            "      \"native_min_ms\": {:.6},\n",
            min_f64(&row.native_samples_ms)
        ));
        s.push_str(&format!(
            "      \"native_max_ms\": {:.6},\n",
            max_f64(&row.native_samples_ms)
        ));
        s.push_str(&format!(
            "      \"native_samples_ms\": {},\n",
            format_f64_array(&row.native_samples_ms)
        ));
        // `ratio_vs_native` is the load-bearing "is WASM really 2-3×
        // native?" number the spec asks for. NaN serialises as the
        // string `"NaN"` to keep the document JSON-valid; downstream
        // consumers should treat NaN as "missing native sample".
        if ratio.is_finite() {
            s.push_str(&format!("      \"ratio_vs_native\": {ratio:.4}\n"));
        } else {
            s.push_str("      \"ratio_vs_native\": null\n");
        }
        s.push_str(if i == last { "    }\n" } else { "    },\n" });
    }
    s.push_str("  ]\n");
    s.push_str("}\n");
    s
}

fn format_f64_array(xs: &[f64]) -> String {
    let mut s = String::from("[");
    for (i, x) in xs.iter().enumerate() {
        if i > 0 {
            s.push_str(", ");
        }
        s.push_str(&format!("{x:.6}"));
    }
    s.push(']');
    s
}

// -----------------------------------------------------------------------------
// Minimal JSON well-formedness scanner for the schema test
// -----------------------------------------------------------------------------

/// Single-pass scanner that asserts:
///   1. The document starts with `{` and ends with `}` (trimming trailing whitespace).
///   2. Braces, brackets, and double-quoted strings are balanced.
///   3. A backslash inside a string escapes the next character.
///
/// Sufficient for catching a formatting bug (missed `}` / unbalanced
/// `[`) without pulling `serde_json` into the dev-dep tree.
fn assert_json_well_formed(json: &str) {
    let trimmed = json.trim();
    assert!(
        trimmed.starts_with('{'),
        "JSON does not start with `{{`: first 60 chars = {:?}",
        trimmed.chars().take(60).collect::<String>(),
    );
    assert!(
        trimmed.ends_with('}'),
        "JSON does not end with `}}`: last 60 chars = {:?}",
        trimmed
            .chars()
            .rev()
            .take(60)
            .collect::<String>()
            .chars()
            .rev()
            .collect::<String>(),
    );

    let mut brace = 0i32;
    let mut bracket = 0i32;
    let mut in_str = false;
    let mut escape = false;
    for ch in trimmed.chars() {
        if in_str {
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        match ch {
            '"' => in_str = true,
            '{' => brace += 1,
            '}' => brace -= 1,
            '[' => bracket += 1,
            ']' => bracket -= 1,
            _ => {}
        }
        assert!(brace >= 0, "JSON: unbalanced `}}` (negative depth)");
        assert!(bracket >= 0, "JSON: unbalanced `]` (negative depth)");
    }
    assert_eq!(brace, 0, "JSON: unbalanced braces (final depth = {brace})");
    assert_eq!(
        bracket, 0,
        "JSON: unbalanced brackets (final depth = {bracket})"
    );
    assert!(!in_str, "JSON: ended inside a string literal");
}

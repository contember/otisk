# `otisk-wasm/perf-harness` — Issue 139 browser-side perf harness

Tiny static-site harness that loads the `otisk-wasm` bundle into a real
browser, runs the same six fixtures the criterion native benches
(`crates/otisk/benches/render.rs`) consume, and emits a JSON document
with per-fixture wall-clock + (when available) `performance.memory`
snapshots.

The harness is framework-free and toolchain-free: an `index.html`, an
ES-module `harness.js`, a fixture manifest, and the per-fixture
HTML / CSS / asset payloads copied from `crates/otisk/tests/fixtures/`.
No bundler, no build step beyond `wasm-pack`.

## Wasmtime baseline vs browser numbers

Issue 139 ships **two** WASM measurement surfaces:

1. **Wasmtime baseline** (CI-runnable). The Rust test
   `crates/otisk/tests/issue_139_wasm_perf.rs` builds the WASM
   artefact, runs the six fixtures under `wasmtime`, and emits the same
   JSON schema this browser harness emits. This is what the orchestrator
   captures on every commit. **It is not a substitute for browser
   numbers** — wasmtime is a server-grade interpreter with different
   JIT / GC behaviour from Chrome's V8, Firefox's SpiderMonkey, and
   Safari's JavaScriptCore — but it gives a real WASM-runtime baseline
   on the same physical machine as the native criterion run.
2. **Browser harness** (this directory). A developer with browser
   access runs the harness in each of Chrome / Firefox / Safari (and
   ideally on at least one cold-cache reload per browser), exports the
   per-browser JSON.

The two outputs share the same JSON schema (`schema_version: 1`) so
the report can sit on top of a single parser. See §JSON schema below.

## Setup

### 1. Build the wasm-pack bundle

The harness expects a `--target web` wasm-pack build at `./pkg/`:

```sh
# From the repo root.
wasm-pack build crates/otisk-wasm \
    --target web \
    --out-dir perf-harness/pkg \
    --release
```

(The `pkg/` directory is git-ignored by the same `.gitignore` rule
that covers `examples/web-ui/pkg/`. Re-run the command after every
`engine` or `otisk-wasm` source change.)

### 2. Populate the fixture corpus

The fixture manifest at `fixtures/manifest.json` references HTML /
CSS / asset payloads by name. Copy (or symlink, for live editing) the
six fixtures from the canonical corpus:

```sh
# From this directory (crates/otisk-wasm/perf-harness/).
FIX=../../engine/tests/fixtures
cp "$FIX/hello.html"               fixtures/hello.html
cp "$FIX/hello.css"                fixtures/hello.css
cp "$FIX/visual/text_only.html"    fixtures/text_only.html
cp "$FIX/visual/text_only.css"     fixtures/text_only.css
cp "$FIX/visual/flexbox_row.html"  fixtures/flexbox_row.html
cp "$FIX/visual/flexbox_row.css"   fixtures/flexbox_row.css
cp "$FIX/visual/outline.html"      fixtures/outline.html
cp "$FIX/visual/outline.css"       fixtures/outline.css
cp "$FIX/visual/table_basic.html"  fixtures/table_basic.html
cp "$FIX/visual/table_basic.css"   fixtures/table_basic.css

# brand_brochure is the heavy fixture and depends on two assets:
cp "$FIX/visual/brand_brochure.html"  fixtures/brand_brochure.html
cp "$FIX/visual/brand_brochure.css"   fixtures/brand_brochure.css
mkdir -p fixtures/assets
cp "$FIX/visual/assets/logo.png"      fixtures/assets/logo.png

# The FOGRA39 ICC profile is bundled inside the engine — extract it
# once via a tiny Rust helper, OR re-use the copy already on disk under
# the same engine fixture tree (the visual-regression harness expects
# the same bytes):
# (Easiest path: run the wasmtime-baseline test once; it copies the
# profile bytes into target/issue_139_wasm_perf/fixtures/.)
cp ../../../target/issue_139_wasm_perf/fixtures/CoatedFOGRA39.icc \
    fixtures/CoatedFOGRA39.icc
```

### 3. Serve the harness

The browser refuses to `import("./pkg/otisk_wasm.js")` from a
`file://` origin, so the harness needs a static server:

```sh
# From this directory.
python3 -m http.server 4173
# …then open http://localhost:4173 in the target browser.
```

Any static server works — `npx serve .`, `caddy file-server`,
`miniserve`, etc. The harness does not require HTTPS.

### 4. Run

1. Open the harness URL in the browser.
2. The page status line should report
   `Ready. N fixture(s) loaded.` — if it fails, devtools console
   has the error.
3. Set the *Iterations / fixture* field (default 20; raise for tight
   confidence intervals, lower for a quick smoke).
4. Click *Run benchmark*. Each fixture is rendered (`N + 1`) times —
   one warm-up + N timed iterations.
5. When the run completes, the *Download JSON* button is enabled.

## JSON schema

Both the wasmtime baseline (Rust test) and this browser harness emit
the same `schema_version: 1` document. Top-level keys:

```jsonc
{
  "schema_version": 1,
  "issue": "139",
  "kind": "browser" | "wasmtime",
  "runtime": "browser-wasm" | "wasmtime",
  "generated_at": "2026-05-19T12:34:56.000Z",   // ISO 8601 UTC
  "started_at": "2026-05-19T12:34:50.000Z",     // browser run only
  "iterations": 20,
  "navigator": { ... },                          // browser only
  "memory_at_start": { ... } | null,             // browser only
  "memory_at_end": { ... } | null,               // browser only
  "host": { "os": "...", "arch": "..." },        // wasmtime only
  "fixtures": [
    {
      "name": "hello",
      "iterations": 20,
      "bytes": 8126,
      "median_ms": 1.23,
      "min_ms": 1.10,
      "max_ms": 1.78,
      "samples_ms": [1.23, 1.11, ...],          // length == iterations
      "color_profile": null | "fogra39" | "srgb" | "swop_v2",
      "native_median_ms": 1.04,                  // wasmtime only — paired native run
      "ratio_vs_native": 1.18                    // wasmtime only — median / native_median
    }
  ]
}
```

`samples_ms` is the raw timing vector — a downstream consumer can
re-derive any percentile / IQR statistic without re-running the
harness.

Browser numbers do not include `native_median_ms` / `ratio_vs_native`
because the browser cannot run the native pipeline; that join is
done downstream by the human appending to the report (or by a future
post-processor that pairs `browser.fixtures[i]` with the matching
criterion baseline).

## Reproducing the wasmtime baseline

The wasmtime baseline lives in the `engine` test crate and is gated
behind the `wasm_parity` feature (same gate as the byte-parity test):

```sh
cargo test -p otisk --features wasm_parity --locked \
    --test issue_139_wasm_perf -- --nocapture
```

Test output is written to:

* `target/issue_139_wasm_perf/results.json` — the schema-1 document.
* `target/issue_139_wasm_perf/fixtures/CoatedFOGRA39.icc` — the
  FOGRA39 ICC profile, written out so this browser harness can pick
  it up (see Setup §2).

## Browser support notes

* **Chrome / Edge / Chromium** — `performance.memory` is exposed; the
  JSON report carries the heap-size snapshots in `memory_at_start` /
  `memory_at_end`. JIT warm-up takes 2-3 iterations; pick
  `iterations ≥ 20` for a stable median.
* **Firefox** — no `performance.memory`; `memory_at_*` arrive as
  `null`. Wall-clock is comparable to Chrome on most fixtures, with a
  ~10-15% spread on text-shaping-heavy fixtures (rustybuzz interpreted
  via SpiderMonkey-WASM).
* **Safari** — no `performance.memory` either. Safari WASM occasionally
  trips up on the wasm-bindgen glue's `passStringToWasm0`
  fast-path; if a fixture errors with "expected a `JsString`", reload
  the page (it is a known JIT warm-up race in older WebKits).

## What "real-browser numbers are captured manually" means

CI has no browser, so it captures the wasmtime baseline only. For the
browser numbers:

1. Build the wasm-pack bundle (Setup §1).
2. Copy the fixtures (Setup §2).
3. Serve and run the harness in each of Chrome / Firefox / Safari
   (Setup §3 / §4).
4. Download the JSON output.

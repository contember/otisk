// Issue 139 — browser-side perf harness for the otisk WASM bundle.
//
// The harness is intentionally framework-free: it loads the wasm-pack
// `--target web` artefact (`./pkg/otisk_wasm.js`), reads the fixture
// manifest from `./fixtures/manifest.json`, fetches the per-fixture
// HTML / CSS / asset bytes, and runs `render_pdf` N times per fixture
// while capturing `performance.now()` wall-clock and (when available)
// `performance.memory` snapshots.
//
// The emitted JSON document mirrors the wasmtime-baseline schema
// produced by `crates/otisk/tests/issue_139_wasm_perf.rs` so the two
// data sources can be appended side-by-side in
// `docs/phase6-performance-report.md` §2 without a schema-mapping
// step. See `README.md` for the schema definition and the
// reproduction recipe.

const $ = (id) => document.getElementById(id);

const statusEl = $("status");
const runBtn = $("run");
const downloadBtn = $("download");
const iterationsInput = $("iterations");
const resultsTextarea = $("results");
const summaryBody = document.querySelector("#summary tbody");

const state = {
  wasm: null,
  manifest: null,
  lastReport: null,
};

function setStatus(msg) {
  // Always log to the console as well so a developer can scrape the
  // run from devtools after the page has scrolled.
  // eslint-disable-next-line no-console
  console.log("[perf-harness]", msg);
  statusEl.textContent = msg;
}

async function init() {
  try {
    setStatus("Loading WASM bundle from ./pkg/otisk_wasm.js …");
    const wasm = await import("./pkg/otisk_wasm.js");
    if (typeof wasm.default === "function") {
      await wasm.default();
    }
    if (typeof wasm.render_pdf !== "function") {
      throw new Error("`render_pdf` not exported by ./pkg/otisk_wasm.js");
    }
    state.wasm = wasm;
    setStatus("Loading fixture manifest from ./fixtures/manifest.json …");
    const manifest = await fetch("./fixtures/manifest.json", { cache: "no-store" });
    if (!manifest.ok) {
      throw new Error(`fetch manifest: HTTP ${manifest.status}`);
    }
    state.manifest = await manifest.json();
    setStatus(`Ready. ${state.manifest.fixtures.length} fixture(s) loaded.`);
    runBtn.disabled = false;
  } catch (err) {
    setStatus(`Init failed: ${err}`);
  }
}

/**
 * Fetch one fixture's HTML / CSS (and any declared asset bytes) and
 * return a `{ html, css, assets, color_profile }` bundle ready for
 * `render_pdf`. `assets` matches the shape `render_pdf` expects:
 *   - `null` when no assets are declared
 *   - an object exposing a synchronous `fetch(url): Uint8Array`
 */
async function loadFixture(fx) {
  const fetchBytes = async (rel) => {
    const r = await fetch(`./fixtures/${rel}`, { cache: "no-store" });
    if (!r.ok) throw new Error(`fetch ${rel}: HTTP ${r.status}`);
    return new Uint8Array(await r.arrayBuffer());
  };
  const fetchText = async (rel) => {
    const r = await fetch(`./fixtures/${rel}`, { cache: "no-store" });
    if (!r.ok) throw new Error(`fetch ${rel}: HTTP ${r.status}`);
    return await r.text();
  };

  const html = await fetchText(fx.html);
  const css = await fetchText(fx.css);

  let assets = null;
  if (fx.assets && fx.assets.length > 0) {
    const map = new Map();
    for (const entry of fx.assets) {
      map.set(entry.url, await fetchBytes(entry.payload));
    }
    assets = {
      fetch(url) {
        const bytes = map.get(url);
        if (!bytes) {
          throw new Error(`asset ${url} not registered for fixture ${fx.name}`);
        }
        return bytes;
      },
    };
  }
  return { html, css, assets, color_profile: fx.color_profile ?? null };
}

function median(samples) {
  if (samples.length === 0) return 0;
  const sorted = [...samples].sort((a, b) => a - b);
  const mid = sorted.length >> 1;
  return sorted.length % 2 === 1
    ? sorted[mid]
    : (sorted[mid - 1] + sorted[mid]) / 2;
}

function summarise(samples) {
  return {
    median_ms: median(samples),
    min_ms: Math.min(...samples),
    max_ms: Math.max(...samples),
    samples_ms: samples,
  };
}

function snapshotMemory() {
  // `performance.memory` is a non-standard Chrome-only extension; we
  // capture it when present so the JSON document has the data on the
  // browsers where it exists, and report `null` everywhere else.
  const mem = performance.memory;
  if (!mem) return null;
  return {
    jsHeapSizeLimit: mem.jsHeapSizeLimit,
    totalJSHeapSize: mem.totalJSHeapSize,
    usedJSHeapSize: mem.usedJSHeapSize,
  };
}

async function runFixture(fx, iterations) {
  setStatus(`Loading fixture ${fx.name} …`);
  const bundle = await loadFixture(fx);

  setStatus(`Warming up ${fx.name} …`);
  // One untimed warm-up: primes the `OnceLock` ICC compression cache
  // (Issue 138 opt 1) so the per-iteration median reflects steady
  // state rather than a cold first-iteration penalty.
  const warm = state.wasm.render_pdf(
    bundle.html,
    bundle.css,
    0.0,
    bundle.assets,
    bundle.color_profile,
  );
  const bytes = warm.length;

  const samples = [];
  for (let i = 0; i < iterations; i += 1) {
    setStatus(`Running ${fx.name} (iter ${i + 1} / ${iterations}) …`);
    const t0 = performance.now();
    state.wasm.render_pdf(
      bundle.html,
      bundle.css,
      0.0,
      bundle.assets,
      bundle.color_profile,
    );
    const t1 = performance.now();
    samples.push(t1 - t0);
    // Yield to the event loop so the UI can repaint between iterations
    // and the browser can do its own GC bookkeeping (otherwise the
    // last iterations skew high under memory pressure).
    // eslint-disable-next-line no-await-in-loop
    await new Promise((r) => setTimeout(r, 0));
  }

  return {
    name: fx.name,
    bytes,
    iterations,
    ...summarise(samples),
    color_profile: bundle.color_profile,
  };
}

function navigatorSnapshot() {
  return {
    userAgent: navigator.userAgent,
    platform: navigator.platform ?? null,
    hardwareConcurrency: navigator.hardwareConcurrency ?? null,
  };
}

async function runAll() {
  runBtn.disabled = true;
  downloadBtn.disabled = true;
  summaryBody.innerHTML = "";

  const iterations = Math.max(1, Number(iterationsInput.value) || 20);
  const startedAt = new Date().toISOString();
  const fixtures = state.manifest.fixtures;
  const fixtureResults = [];

  try {
    for (const fx of fixtures) {
      // eslint-disable-next-line no-await-in-loop
      const row = await runFixture(fx, iterations);
      fixtureResults.push(row);
      appendSummaryRow(row);
    }
    const finishedAt = new Date().toISOString();
    const report = {
      schema_version: 1,
      issue: "139",
      kind: "browser",
      runtime: "browser-wasm",
      generated_at: finishedAt,
      started_at: startedAt,
      iterations,
      navigator: navigatorSnapshot(),
      memory_at_start: snapshotMemory(),
      memory_at_end: snapshotMemory(),
      fixtures: fixtureResults,
    };
    state.lastReport = report;
    resultsTextarea.value = JSON.stringify(report, null, 2);
    setStatus(
      `Done. Ran ${fixtureResults.length} fixture(s) × ${iterations} iterations.`,
    );
    downloadBtn.disabled = false;
  } catch (err) {
    setStatus(`Run failed: ${err}`);
  } finally {
    runBtn.disabled = false;
  }
}

function appendSummaryRow(row) {
  const tr = document.createElement("tr");
  const fmt = (n) => n.toFixed(3);
  tr.innerHTML = `
    <td>${row.name}</td>
    <td>${row.iterations}</td>
    <td>${fmt(row.median_ms)}</td>
    <td>${fmt(row.min_ms)}</td>
    <td>${fmt(row.max_ms)}</td>
    <td>${row.bytes}</td>
  `;
  summaryBody.appendChild(tr);
}

function downloadReport() {
  if (!state.lastReport) return;
  const blob = new Blob([JSON.stringify(state.lastReport, null, 2)], {
    type: "application/json",
  });
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = `issue-139-browser-perf-${new Date()
    .toISOString()
    .replace(/[:.]/g, "-")}.json`;
  document.body.appendChild(a);
  a.click();
  document.body.removeChild(a);
  URL.revokeObjectURL(url);
}

runBtn.addEventListener("click", runAll);
downloadBtn.addEventListener("click", downloadReport);

init();

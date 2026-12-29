// Issue 297 — browser-side raster preview harness for otisk.
//
// Framework-free: loads the wasm-pack `--target web` artefact
// (`./pkg/otisk_wasm.js`), reads `./fixtures/manifest.json`, fetches a
// fixture's HTML / CSS / assets, calls `render_page_rgba`, paints the
// result on a <canvas> via ImageData, and reports cold + warm
// wall-clock ms/page (the deliverable that closes the "ms or s?"
// question with real data).

const $ = (id) => document.getElementById(id);

const statusEl = $("status");
const runBtn = $("run");
const fixtureSel = $("fixture");
const pageInput = $("page");
const dpiInput = $("dpi");
const itersInput = $("iters");
const canvas = $("canvas");
const timingBody = document.querySelector("#timing tbody");

const state = { wasm: null, manifest: null };

function setStatus(msg) {
  // eslint-disable-next-line no-console
  console.log("[raster-harness]", msg);
  statusEl.textContent = msg;
}

async function init() {
  try {
    setStatus("Loading WASM bundle from ./pkg/otisk_wasm.js …");
    const wasm = await import("./pkg/otisk_wasm.js");
    if (typeof wasm.default === "function") {
      await wasm.default();
    }
    if (typeof wasm.render_page_rgba !== "function") {
      throw new Error(
        "`render_page_rgba` not exported — build with `--features raster-preview`",
      );
    }
    state.wasm = wasm;
    setStatus("Loading fixture manifest from ./fixtures/manifest.json …");
    const r = await fetch("./fixtures/manifest.json", { cache: "no-store" });
    if (!r.ok) throw new Error(`fetch manifest: HTTP ${r.status}`);
    state.manifest = await r.json();
    for (const fx of state.manifest.fixtures) {
      const opt = document.createElement("option");
      opt.value = fx.name;
      opt.textContent = fx.name;
      fixtureSel.appendChild(opt);
    }
    setStatus(`Ready. ${state.manifest.fixtures.length} fixture(s) loaded.`);
    runBtn.disabled = false;
  } catch (err) {
    setStatus(`Init failed: ${err}`);
  }
}

async function loadFixture(fx) {
  const fetchText = async (rel) => {
    const r = await fetch(`./fixtures/${rel}`, { cache: "no-store" });
    if (!r.ok) throw new Error(`fetch ${rel}: HTTP ${r.status}`);
    return await r.text();
  };
  const fetchBytes = async (rel) => {
    const r = await fetch(`./fixtures/${rel}`, { cache: "no-store" });
    if (!r.ok) throw new Error(`fetch ${rel}: HTTP ${r.status}`);
    return new Uint8Array(await r.arrayBuffer());
  };
  const html = await fetchText(fx.html);
  const css = await fetchText(fx.css);
  let assets = null;
  if (fx.assets && fx.assets.length > 0) {
    const map = new Map();
    for (const e of fx.assets) {
      map.set(e.url, await fetchBytes(e.payload));
    }
    assets = {
      fetch(url) {
        const b = map.get(url);
        if (!b) throw new Error(`asset ${url} not registered`);
        return b;
      },
    };
  }
  return { html, css, assets, color_profile: fx.color_profile ?? null };
}

function median(samples) {
  const s = [...samples].sort((a, b) => a - b);
  const m = s.length >> 1;
  return s.length % 2 === 1 ? s[m] : (s[m - 1] + s[m]) / 2;
}

function paint(result) {
  const w = result.width;
  const h = result.height;
  const rgba = result.rgba; // Uint8Array (copied across the boundary)
  canvas.width = w;
  canvas.height = h;
  const ctx = canvas.getContext("2d");
  const img = new ImageData(new Uint8ClampedArray(rgba), w, h);
  ctx.putImageData(img, 0, 0);
}

async function run() {
  runBtn.disabled = true;
  timingBody.innerHTML = "";
  try {
    const fx = state.manifest.fixtures.find((f) => f.name === fixtureSel.value);
    const bundle = await loadFixture(fx);
    const pageIndex = Math.max(0, Number(pageInput.value) || 0);
    const dpi = Math.max(24, Number(dpiInput.value) || 96);
    const scale = dpi / 72;
    const iters = Math.max(1, Number(itersInput.value) || 20);

    const call = () =>
      state.wasm.render_page_rgba(
        bundle.html,
        bundle.css,
        0.0,
        bundle.assets,
        bundle.color_profile,
        pageIndex,
        scale,
      );

    setStatus(`Cold render of ${fx.name} page ${pageIndex} @ ${dpi} dpi …`);
    const c0 = performance.now();
    const first = call();
    const c1 = performance.now();
    const coldMs = c1 - c0;
    paint(first);

    setStatus(`Warm-up done. Timing ${iters} warm iterations …`);
    const samples = [];
    for (let i = 0; i < iters; i += 1) {
      const t0 = performance.now();
      const r = call();
      const t1 = performance.now();
      samples.push(t1 - t0);
      // keep the last paint so the canvas reflects the final render
      if (i === iters - 1) paint(r);
      // eslint-disable-next-line no-await-in-loop
      await new Promise((res) => setTimeout(res, 0));
    }
    const warmMs = median(samples);
    const minMs = Math.min(...samples);
    const maxMs = Math.max(...samples);

    const rows = [
      ["cold (1st render, incl. warm-up)", coldMs],
      ["warm median", warmMs],
      ["warm min", minMs],
      ["warm max", maxMs],
      ["page dimensions", `${first.width}×${first.height} px`],
    ];
    for (const [k, v] of rows) {
      const tr = document.createElement("tr");
      const val = typeof v === "number" ? v.toFixed(2) : v;
      tr.innerHTML = `<td>${k}</td><td>${val}</td>`;
      timingBody.appendChild(tr);
    }
    setStatus(
      `Done. cold=${coldMs.toFixed(2)}ms warm-median=${warmMs.toFixed(2)}ms ` +
        `(${first.width}×${first.height}px @ ${dpi}dpi).`,
    );
  } catch (err) {
    setStatus(`Run failed: ${err}`);
  } finally {
    runBtn.disabled = false;
  }
}

runBtn.addEventListener("click", run);
init();

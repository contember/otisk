const samples = {
  poster: {
    fields: {
      kicker: "Limited print run",
      title: "Night train to Brno",
      subtitle: "A railway poster layout with editable copy, artwork, caption, accent color, and print-safe margins.",
      imageUrl: "data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 1200 820'%3E%3Crect width='1200' height='820' fill='%23174c8f'/%3E%3Cpath d='M0 630 C260 520 420 580 610 470 C790 365 995 300 1200 330 L1200 820 L0 820 Z' fill='%23f5f2ec'/%3E%3Ccircle cx='930' cy='175' r='92' fill='%23fffdf7'/%3E%3Cpath d='M155 560 L1040 560' stroke='%2324211d' stroke-width='30' stroke-linecap='round'/%3E%3Cpath d='M260 508 L755 508 C835 508 892 536 930 560 L210 560 C222 530 236 508 260 508 Z' fill='%2324211d'/%3E%3Crect x='305' y='468' width='94' height='54' rx='8' fill='%23fffdf7'/%3E%3Crect x='430' y='468' width='94' height='54' rx='8' fill='%23fffdf7'/%3E%3Crect x='555' y='468' width='94' height='54' rx='8' fill='%23fffdf7'/%3E%3Cpath d='M190 630 L1030 630' stroke='%23a33a32' stroke-width='14' stroke-linecap='round'/%3E%3C/svg%3E",
      caption: "Offset proof / A4 portrait / sRGB preview",
      cta: "Departures every Friday",
      accent: "#174c8f"
    },
    css: `body {
  font-size: 12pt;
  color: #24211d;
  background-color: #fffdf7;
}
.poster-kicker {
  color: var(--accent);
  font-size: 10pt;
}
.poster-title {
  color: #24211d;
  font-size: 34pt;
}
.poster-subtitle {
  color: #60584f;
  font-size: 14pt;
}
.poster-art {
  background-color: #f0eadf;
}
.poster-caption {
  color: #766e63;
  font-size: 9pt;
}
.poster-cta {
  color: #fffdf7;
  background-color: var(--accent);
  font-size: 12pt;
}`
  },
  "production-sheet": {
    fields: {
      kicker: "JOB GS-0427 / PDF-X4",
      title: "Folded mailer proof",
      subtitle: "A compact production sheet with boxed copy, inline emphasis, and predictable A4 margins.",
      imageUrl: "",
      caption: "Trim 210 x 297 mm / Bleed 3 mm / PDF 1.7",
      cta: "Ready for preflight",
      accent: "#174c8f"
    },
    html: `<!doctype html>
<html>
  <body>
    <section class="job">
      <p class="job-code">JOB GS-0427 / PDF-X4</p>
      <h1>Folded mailer proof</h1>
      <p class="lead">A compact production sheet with boxed copy, inline emphasis, and predictable A4 margins.</p>
      <div class="spec-grid">
        <div><b>Trim</b><span>210 x 297 mm</span></div>
        <div><b>Bleed</b><span>3 mm</span></div>
        <div><b>Profile</b><span>sRGB preview</span></div>
        <div><b>Output</b><span>PDF 1.7</span></div>
      </div>
      <div class="note">
        <p>Inline text can mix <span class="mark">brand color</span>, muted annotations, and block backgrounds.</p>
      </div>
    </section>
  </body>
</html>`,
    css: `body {
  font-size: 12pt;
  color: #29241f;
  background-color: #fffdf7;
}
.job-code {
  color: #174c8f;
  font-size: 9pt;
}
h1 {
  color: #24211d;
  font-size: 28pt;
}
.lead {
  color: #60584f;
  font-size: 14pt;
}
.spec-grid {
  background-color: #f0eadf;
}
.note {
  background-color: #e7efe9;
}
.mark {
  color: #a33a32;
}`
  },
  "brand-card": {
    fields: {
      kicker: "Acme Press",
      title: "Browser proof, server export, one rendering core.",
      subtitle: "Designers can test copy and layout in the browser while the server keeps the same Rust pipeline for final output.",
      imageUrl: "",
      caption: "No JavaScript document state",
      cta: "Rust engine parity",
      accent: "#28735c"
    },
    html: `<!doctype html>
<html>
  <body>
    <article class="card">
      <p class="kicker">Acme Press</p>
      <h1>Browser proof, server export, one rendering core.</h1>
      <p>Designers can test copy and layout in the browser while the server keeps the same Rust pipeline for final output.</p>
      <p class="small">The engine deliberately ignores JavaScript and browser state so the document stays print-shaped.</p>
    </article>
  </body>
</html>`,
    css: `body { font-size: 12pt; color: #1f2426; }
.card { background-color: #eef3f0; }
.kicker { color: #28735c; font-size: 10pt; }
h1 { color: #174c8f; font-size: 24pt; }
.small { color: #6d746e; font-size: 10pt; }`
  },
  diagnostics: {
    fields: {
      kicker: "Phase 1 diagnostics",
      title: "Diagnostics sample",
      subtitle: "This document intentionally uses one unsupported property so the report surface has something to show.",
      imageUrl: "",
      caption: "Unknown CSS property expected",
      cta: "Check report",
      accent: "#a33a32"
    },
    html: `<!doctype html>
<html>
  <body>
    <h1>Diagnostics sample</h1>
    <p>This document intentionally uses one unsupported property so the report surface has something to show.</p>
  </body>
</html>`,
    css: `body { font-size: 12pt; color: #2b2722; }
h1 { font-size: 24pt; color: #174c8f; }
p { text-wrap: balance; color: #60584f; }`
  }
};

const state = {
  wasmReady: false,
  wasmModule: null,
  lastBrowserBytes: null,
  lastBrowserHash: null,
  activeTemplate: "poster",
  // Presets already fetched, by slug. The list comes from
  // presets/manifest.json at boot; each is a simplified version of the
  // document in examples/<slug>/.
  presets: {},
  presetManifest: null
};

const $ = (selector) => document.querySelector(selector);
const htmlEditor = $("#html-editor");
const cssEditor = $("#css-editor");
const previewFrame = $("#preview-frame");
const diagnosticList = $("#diagnostic-list");

async function boot() {
  bindControls();
  await loadBrowserEngine();
  await loadPresetManifest();
  loadSample("poster");
  renderBrowser();
}

// Issue 160 Phase C — fetch the preset manifest and inject the
// `<optgroup id="preset-optgroup">` entries. The manifest is the
// source of truth for the available presets; this function silently
// no-ops on network failure (the existing console demos still work).
async function loadPresetManifest() {
  try {
    const response = await fetch("./presets/manifest.json");
    if (!response.ok) {
      throw new Error(`HTTP ${response.status}`);
    }
    const manifest = await response.json();
    state.presetManifest = manifest;
    const optgroup = document.getElementById("preset-optgroup");
    if (!optgroup) return;
    for (const preset of manifest.presets ?? []) {
      const option = document.createElement("option");
      option.value = `preset:${preset.slug}`;
      option.textContent = preset.label;
      if (preset.description) {
        option.title = preset.description;
      }
      optgroup.append(option);
    }
  } catch (error) {
    // Manifest is optional; the console still works with its
    // built-in samples. Log to console for the curious dev.
    console.warn("preset manifest unavailable:", error.message);
  }
}

function bindControls() {
  $("#sample-select").addEventListener("change", (event) => loadSample(event.target.value));
  $("#render-browser").addEventListener("click", renderBrowser);
  $("#render-server").addEventListener("click", compareServer);
  $("#margin-control").addEventListener("input", (event) => {
    $("#margin-output").textContent = `${event.target.value} mm`;
    renderPreviewOnly();
  });
  $("#template-form").addEventListener("input", () => {
    syncTemplateToHtml();
    renderBrowser();
  });
  $("#template-form").addEventListener("change", () => {
    syncTemplateToHtml();
    renderBrowser();
  });
  $("#template-form").addEventListener("submit", (event) => event.preventDefault());

  for (const button of document.querySelectorAll("[data-editor-tab]")) {
    button.addEventListener("click", () => {
      document.querySelectorAll("[data-editor-tab]").forEach((tab) => tab.classList.remove("is-active"));
      button.classList.add("is-active");
      htmlEditor.classList.toggle("is-hidden", button.dataset.editorTab !== "html");
      cssEditor.classList.toggle("is-hidden", button.dataset.editorTab !== "css");
    });
  }
}

async function loadBrowserEngine() {
  const engineState = $("#engine-state");
  try {
    const wasm = await import("./pkg/otisk_wasm.js");
    if (typeof wasm.default === "function") {
      await wasm.default();
    }
    state.wasmModule = wasm;
    state.wasmReady = typeof wasm.render_pdf === "function";
    engineState.classList.toggle("is-ready", state.wasmReady);
    $("#engine-state-label").textContent = state.wasmReady ? "Browser WASM engine ready" : "WASM package loaded without render_pdf";
  } catch {
    engineState.classList.add("is-demo");
    $("#engine-state-label").textContent = "Preview adapter mode";
  }
}

function loadSample(name) {
  // Issue 160 Phase C — `preset:<slug>` values come from the
  // dynamically-injected gallery optgroup and load HTML / CSS from
  // examples/web-ui/presets/<slug>.{html,css} via fetch().
  if (name.startsWith("preset:")) {
    const slug = name.slice("preset:".length);
    loadPreset(slug);
    return;
  }
  state.activeTemplate = name;
  // Issue 160 Phase C — re-show the template form when returning to
  // a built-in console demo from a gallery preset (loadPreset hides
  // it).
  const templateForm = document.getElementById("template-form");
  if (templateForm) {
    templateForm.classList.remove("is-hidden");
  }
  fillTemplateForm(samples[name].fields);
  htmlEditor.value = samples[name].html ?? buildPosterHtml(samples[name].fields);
  cssEditor.value = samples[name].css;
  renderBrowser();
}

// Fetch and load a gallery preset by slug: plain HTML / CSS without the
// field form, from examples/web-ui/presets/<slug>.{html,css}. These are
// simplified versions of examples/<slug>/<slug>.{html,css}, not copies.
async function loadPreset(slug) {
  state.activeTemplate = `preset:${slug}`;
  // Hide the template form — presets are not field-bound documents.
  const templateForm = document.getElementById("template-form");
  if (templateForm) {
    templateForm.classList.add("is-hidden");
  }
  // Cache hit: avoid re-fetching the same preset twice.
  if (state.presets[slug]) {
    htmlEditor.value = state.presets[slug].html;
    cssEditor.value = state.presets[slug].css;
    renderBrowser();
    return;
  }
  try {
    const [htmlResponse, cssResponse] = await Promise.all([
      fetch(`./presets/${slug}.html`),
      fetch(`./presets/${slug}.css`)
    ]);
    if (!htmlResponse.ok || !cssResponse.ok) {
      throw new Error(`HTTP ${htmlResponse.status} / ${cssResponse.status}`);
    }
    const html = await htmlResponse.text();
    const css = await cssResponse.text();
    state.presets[slug] = { html, css };
    htmlEditor.value = html;
    cssEditor.value = css;
    renderBrowser();
  } catch (error) {
    const diagnostics = [{
      level: "error",
      message: `Failed to load preset "${slug}": ${error.message}`
    }];
    renderDiagnostics(diagnostics);
  }
}

function fillTemplateForm(fields) {
  for (const input of document.querySelectorAll("[data-template-field]")) {
    input.value = fields?.[input.dataset.templateField] ?? "";
  }
}

function readTemplateForm() {
  const fields = {};
  for (const input of document.querySelectorAll("[data-template-field]")) {
    fields[input.dataset.templateField] = input.value;
  }
  return fields;
}

function syncTemplateToHtml() {
  // Issue 160 Phase C — when a gallery preset is active the template
  // form is hidden and presets carry their own static HTML; do not
  // overwrite the editor with the field-built poster shell.
  if (state.activeTemplate.startsWith("preset:")) {
    return;
  }
  samples[state.activeTemplate].fields = readTemplateForm();
  htmlEditor.value = buildPosterHtml(samples[state.activeTemplate].fields);
}

function buildPosterHtml(fields) {
  const image = fields.imageUrl
    ? `<figure class="poster-art">
        <img src="${escapeAttribute(fields.imageUrl)}" alt="">
        <figcaption class="poster-caption">${escapeHtml(fields.caption)}</figcaption>
      </figure>`
    : `<div class="poster-art">
        <p class="poster-caption">${escapeHtml(fields.caption)}</p>
      </div>`;
  return `<!doctype html>
<html>
  <body>
    <article class="poster" style="--accent: ${escapeAttribute(fields.accent)}">
      <p class="poster-kicker">${escapeHtml(fields.kicker)}</p>
      <h1 class="poster-title">${escapeHtml(fields.title)}</h1>
      <p class="poster-subtitle">${escapeHtml(fields.subtitle)}</p>
      ${image}
      <p class="poster-cta">${escapeHtml(fields.cta)}</p>
    </article>
  </body>
</html>`;
}

async function renderBrowser() {
  const started = performance.now();
  const html = htmlEditor.value;
  const css = cssEditor.value;
  const margin = Number($("#margin-control").value);
  renderPreview(html, css, margin);

  const diagnostics = collectDemoDiagnostics(css);
  let bytes = null;
  let hashSource = `${html}\n/* margin:${margin} */\n${css}`;

  if (state.wasmReady) {
    try {
      // Issue 115 — `render_pdf` now accepts an optional 4th argument:
      // a `{ fetch(url): Uint8Array }` object (or a bare callable of
      // the same shape) that resolves `<img>` / `@font-face` /
      // `background-image` references the user typed into the editor.
      // The resolver here is a tiny synchronous shim over the demo's
      // pre-fetched asset map; richer hosts can swap in a more
      // sophisticated `fetch(url) -> Uint8Array` of their own.
      const result = state.wasmModule.render_pdf(
        html,
        css,
        margin,
        makeBrowserAssetResolver(),
      );
      bytes = result instanceof Uint8Array ? result : result?.bytes;
      hashSource = bytes ?? hashSource;
      enablePdfArtifact(bytes);
    } catch (error) {
      // The engine throws a plain string.
      diagnostics.push({ level: "error", message: `Browser render failed: ${error?.message ?? error}` });
      disablePdfArtifact();
    }
  }

  const hash = await digest(hashSource);
  state.lastBrowserBytes = bytes;
  state.lastBrowserHash = hash;
  $("#browser-status").textContent = `${Math.round(performance.now() - started)} ms`;
  $("#server-status").textContent = "Not run";
  $("#browser-hash").textContent = shortHash(hash);
  renderDiagnostics(diagnostics);
  updateHtmlArtifact(html, css, margin);
  $("#delta-status").textContent = "Ready to compare";
}

function renderPreviewOnly() {
  renderPreview(htmlEditor.value, cssEditor.value, Number($("#margin-control").value));
}

function renderPreview(html, css, marginMm) {
  const safeCss = css.replace(/<\/style/gi, "<\\/style");
  const source = `<!doctype html>
<html>
  <head>
    <meta charset="utf-8">
    <style>
      @page { size: A4; margin: ${marginMm}mm; }
      html, body { margin: 0; min-height: 100%; background: white; }
      body { padding: ${marginMm}mm; font-family: system-ui, sans-serif; }
      .poster { display: grid; gap: 6mm; }
      .poster-title { margin: 0; line-height: 0.95; }
      .poster-kicker, .poster-subtitle, .poster-caption, .poster-cta { margin: 0; }
      .poster-art { display: grid; gap: 3mm; padding: 5mm; }
      .poster-art img { display: block; width: 100%; max-height: 116mm; object-fit: cover; }
      .poster-cta { display: inline-block; width: fit-content; padding: 3mm 5mm; }
      .spec-grid { display: grid; grid-template-columns: repeat(2, 1fr); gap: 10mm; padding: 8mm; }
      .spec-grid div { display: grid; gap: 2mm; }
      .spec-grid span { color: #60584f; }
      .note, .card { padding: 9mm; }
      ${safeCss}
    </style>
  </head>
  ${html.replace(/<!doctype html>/i, "").replace(/<html>|<\/html>/gi, "")}
</html>`;
  previewFrame.srcdoc = source;
}

function collectDemoDiagnostics(css) {
  const diagnostics = [];
  const supported = new Set([
    "background-color",
    "color",
    "font-size"
  ]);
  const declarations = css.replace(/\/\*[\s\S]*?\*\//g, "").matchAll(/([a-z-]+)\s*:/gi);
  for (const match of declarations) {
    const property = match[1].toLowerCase();
    if (!supported.has(property) && !property.startsWith("--")) {
      diagnostics.push({ level: "warn", message: `Unknown CSS property in Phase 1 surface: ${property}` });
    }
  }
  if (diagnostics.length === 0) {
    diagnostics.push({ level: "info", message: "No diagnostics for this document." });
  }
  if (!state.wasmReady) {
    diagnostics.push({ level: "warn", message: "WASM render adapter is not built yet; preview uses browser layout." });
  }
  return diagnostics;
}

function renderDiagnostics(diagnostics) {
  diagnosticList.replaceChildren();
  for (const diagnostic of diagnostics) {
    const item = document.createElement("li");
    item.className = diagnostic.level === "error" ? "is-error" : diagnostic.level === "warn" ? "is-warn" : "";
    item.textContent = diagnostic.message;
    diagnosticList.append(item);
  }
}

async function compareServer() {
  $("#server-status").textContent = "Rendering";
  $("#delta-status").textContent = "Waiting";
  try {
    const response = await fetch("/render", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({
        html: htmlEditor.value,
        css: cssEditor.value,
        margin_mm: Number($("#margin-control").value)
      })
    });
    if (!response.ok) {
      throw new Error(`HTTP ${response.status}`);
    }
    const bytes = new Uint8Array(await response.arrayBuffer());
    const serverHash = await digest(bytes);
    $("#server-status").textContent = shortHash(serverHash);
    $("#delta-status").textContent = state.lastBrowserHash === serverHash ? "byte-identical" : "hash differs";
  } catch {
    $("#server-status").textContent = "Adapter missing";
    $("#delta-status").textContent = "Expose POST /render";
  }
}

function updateHtmlArtifact(html, css, margin) {
  const artifact = `<!doctype html><html><head><meta charset="utf-8"><style>@page{size:A4;margin:${margin}mm}body{padding:${margin}mm}${css}</style></head>${html}</html>`;
  $("#html-artifact").href = URL.createObjectURL(new Blob([artifact], { type: "text/html" }));
}

function enablePdfArtifact(bytes) {
  if (!bytes) return;
  const link = $("#pdf-artifact");
  link.href = URL.createObjectURL(new Blob([bytes], { type: "application/pdf" }));
  link.setAttribute("aria-disabled", "false");
}

function disablePdfArtifact() {
  const link = $("#pdf-artifact");
  link.href = "#";
  link.setAttribute("aria-disabled", "true");
}

async function digest(source) {
  const bytes = source instanceof Uint8Array ? source : new TextEncoder().encode(String(source));
  const buffer = await crypto.subtle.digest("SHA-256", bytes);
  return [...new Uint8Array(buffer)].map((byte) => byte.toString(16).padStart(2, "0")).join("");
}

function shortHash(hash) {
  return hash.slice(0, 10);
}

function escapeHtml(value) {
  return String(value ?? "")
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;");
}

function escapeAttribute(value) {
  return escapeHtml(value).replaceAll("'", "&#39;");
}

// Issue 115 — minimal browser-side AssetResolver. The widened
// `render_pdf(html, css, margin, assets)` surface accepts either a
// bare `function(url)` or an object with a synchronous `fetch(url)`
// method that returns a `Uint8Array`. We expose the object shape
// because it mirrors the spec (`{ fetch(url): Uint8Array }`) and
// leaves room for future fields (timeouts, MIME hints, etc.) without
// breaking the JS call sites.
//
// The demo's resolver is intentionally tiny: it serves the prefetched
// asset map at `state.assets` (populated by `loadSample`) and falls
// back to a synchronous XHR for URLs not in the map. Real applications
// would replace this with a stricter resolver (e.g. whitelist-only,
// CSP-aware), but the contract is the same: bytes in, bytes out, no
// Promise.
function makeBrowserAssetResolver() {
  const prefetched = state.assets ?? {};
  return {
    fetch(url) {
      // Cache hit: the demo pre-loaded this URL into `state.assets`.
      const cached = prefetched[url];
      if (cached instanceof Uint8Array) return cached;
      // Cache miss: synchronous XHR so the JS-side resolver remains
      // synchronous (the engine's native AssetResolver::fetch is
      // synchronous too). Throwing on
      // non-2xx surfaces inside the WASM module as a FetchError.
      // A document may not set `responseType` on a synchronous request, so
      // the bytes come as text: this charset keeps each byte in the low
      // eight bits of one character.
      const xhr = new XMLHttpRequest();
      xhr.open("GET", url, false);
      xhr.overrideMimeType("text/plain; charset=x-user-defined");
      xhr.send();
      if (xhr.status < 200 || xhr.status >= 300) {
        throw new Error(`asset fetch failed for ${url}: HTTP ${xhr.status}`);
      }
      return Uint8Array.from(xhr.responseText, (char) => char.charCodeAt(0) & 0xff);
    },
  };
}

boot();

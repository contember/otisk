// Render an invoice to a PDF and a PNG-free preview check, in Node 18+.
//
//   node node_modules/@otisk/preview/examples/node.mjs
//
// Writes invoice.pdf to the current directory and prints the page count
// and any diagnostics.

import { readFileSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import init, {
  engineVersion,
  page_count,
  render_document_pdf,
  render_page_rgba,
} from "@otisk/preview";

// Node cannot fetch the .wasm by URL, so hand the bytes to init().
const wasm = createRequire(import.meta.url).resolve("@otisk/preview/otisk_wasm_bg.wasm");
await init({ module_or_path: readFileSync(wasm) });

// The document carries its own CSS in <style>; `css` adds a theme on top.
const html = `<!doctype html>
<html>
<head>
<style>
  @page { size: A4; margin: 15mm }
  @media print { body { margin: 0 } }
  .page { display: flex; flex-direction: column; min-height: calc(297mm - 2 * 15mm) }
  .spacer { flex: 1 }
  .foot { border-top: 0.5pt solid #999; padding-top: 3mm; font-size: 8pt }
</style>
</head>
<body>
  <div class="page">
    <h1>Invoice 2026-09-04</h1>
    <p>Printing of 500 posters: 120.00 EUR</p>
    <div class="spacer"></div>
    <p class="foot">The footer sits at the bottom of the page.</p>
  </div>
</body>
</html>`;
const css = `h1 { font-size: 22pt; color: #16181d }`;

// null: let the document's @page margin (15mm) decide.
const margin = null;

console.log(`otisk ${engineVersion()}`);
console.log(`${page_count(html, css, margin, null, null)} page(s)`);

const preview = render_page_rgba(html, css, margin, null, null, 0, 1);
for (const d of preview.diagnostics) console.log(`${d.code} ${d.severity}: ${d.message}`);

writeFileSync("invoice.pdf", render_document_pdf(html, css, margin, null));
console.log("wrote invoice.pdf");

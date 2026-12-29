// The slim build in Node 18+: read only the data files the document needs.
//
//   node node_modules/@otisk/preview/examples/slim.mjs
//
// Writes slim.pdf to the current directory and prints what was read.

import { writeFileSync } from "node:fs";
import { readFile } from "node:fs/promises";
import { createRequire } from "node:module";
import init, { render_document_pdf, withData } from "@otisk/preview/slim";

const { resolve } = createRequire(import.meta.url);
await init({ module_or_path: await readFile(resolve("@otisk/preview/slim/otisk_wasm_bg.wasm")) });

const load = (name) => {
  console.log(`reading ${name}`);
  return readFile(resolve(`@otisk/preview/data/${name}`));
};

const html = `<h1>Dobrý den</h1>
<p lang="cs" style="hyphens: auto; width: 30mm">Nejneobhospodařovávatelnější pozemek</p>`;
const css = `@page { size: A5; margin: 20mm }`;

writeFileSync(
  "slim.pdf",
  await withData(load, () => render_document_pdf(html, css, null, null)),
);
console.log("wrote slim.pdf");

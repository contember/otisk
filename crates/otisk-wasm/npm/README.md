# @otisk/preview

Typeset HTML and CSS into pages in the browser or in Node: a pixel-exact
preview of each page for a `<canvas>`, a page count, and a PDF document
(sRGB, PDF/A-2b). It is the otisk engine compiled to WebAssembly, so a
preview here and a PDF from `otisk-server` come out of the same layout.

This package makes screen and archive documents. CMYK PDF/X-4 print
masters come from `otisk-server`.

## Install

```sh
npm install @otisk/preview
```

The package is an ES module. Call its default export once to load the
WebAssembly before anything else.

## A page preview in the browser

```js
import init, { render_page_rgba } from "@otisk/preview";

await init(); // fetches otisk_wasm_bg.wasm next to the module

const html = `<h1>Invoice 2026-09-04</h1><p>Thank you for your order.</p>`;
const css = `@page { size: A4; margin: 15mm } h1 { font-size: 24pt }`;

const page = render_page_rgba(html, css, null, null, null, 0, 2); // page 1 at 144 dpi
const canvas = document.querySelector("canvas");
canvas.width = page.width;
canvas.height = page.height;
canvas
  .getContext("2d")
  .putImageData(new ImageData(new Uint8ClampedArray(page.rgba), page.width, page.height), 0, 0);

console.log(`${page.pageCount} pages`, page.diagnostics.map((d) => `${d.code} ${d.message}`));
```

Pages are painted on white paper. For a page with real alpha (to show it
over a checkerboard or composite it onto something else), use a handle and
turn the paper off: pixels nothing paints come back with alpha 0, in one
render.

```js
const engine = new OtiskEngine(null);
engine.setTransparentBackground(true);
const page = engine.renderPageRgba(html, css, null, 0, 2);
```

## A PDF in Node

`examples/node.mjs` in this package is the runnable version:

```js
import { readFileSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import init, { render_document_pdf, page_count } from "@otisk/preview";

const wasm = createRequire(import.meta.url).resolve("@otisk/preview/otisk_wasm_bg.wasm");
await init({ module_or_path: readFileSync(wasm) }); // Node has no fetch for file URLs

const html = `<h1>Hello</h1>`;
const css = `@page { size: A5; margin: 20mm }`;
console.log(page_count(html, css, null, null, null), "page(s)");
writeFileSync("hello.pdf", render_document_pdf(html, css, null, null));
```

## Where elements land

`layout_report` measures the elements you name by `id`: their boxes on each
page, every line with its baseline, how far their content overflows and
whether any of it is clipped. It returns the same JSON `otisk-server` answers
for `format: "layout"` (schema `otisk.layout/1`), so a page can check that a
title fits before anyone renders a PDF.

```js
import { layout_report } from "@otisk/preview";

const report = JSON.parse(layout_report(html, css, ["title"], null, null));
const title = report.elements[0];
const fits = title.status === "complete" && !title.clipped && title.lines.length <= 2;
```

`engine.layoutReport(html, css, ids, assets)` does the same with an
`OtiskEngine`'s registered fonts and margin. Lengths are in points (`units`
is `"pt"`), from the page's top-left corner with y growing downwards
(`origin` is `"page-top-left"`); `page` counts from 0. A box is
`{ x, y, width, height }`.

| field | what it holds |
|---|---|
| `schema` | `"otisk.layout/1"`. A new major means a changed or removed field. |
| `engine` | The engine's `version` and `build`. |
| `pages[]` | Each page's `width` and `height`. |
| `elements[]` | One per id, in the order you asked; `id` repeats it. |
| `elements[].status` | `complete`, `partial` or `unsupported` (with `reasons`), `not-found` or `not-rendered`. `parent` names the nearest requested ancestor. |
| `elements[].fragments[]` | The element's box on each page it spans: `page`, `borderBox`, and `contentBox`, which is `null` on a page only its padding or border reaches. |
| `elements[].lines[]` | Every line set inside it: `page`, `box`, `baseline`. |
| `elements[].overflow` | How far its content reaches past its content box, at the `bottom` and the `right`; 0 when it fits. |
| `elements[].clipped` | Some of its content is not visible: cut by `overflow: hidden`, the page edge or the end of the document. |
| `elements[].truncated` | The engine shortened the text. Always `false` today. |
| `diagnostics[]` | The warnings the layout raised: `code`, `severity`, `message`. |

At most 512 ids; more, or an `ids` that is not an array of strings, throws.

## HTML and CSS

Every call takes the document as `html` and a stylesheet as `css`:

- **`<style>` elements in the document apply**, in document order, as in a
  browser. A `<style media="screen">` block is skipped (this is a print
  engine); `<style media="print">` applies. One difference from a
  browser: a `<style>` inside inline `<svg>` styles only that SVG.
- **`css` applies after them**, so on equal specificity `css` wins. Use it
  for a theme or overrides you keep outside the document. Pass `""` when the
  document carries all its CSS.
- **`<link rel="stylesheet">` is not loaded.** It raises the notice
  `W0040` instead (an info-level diagnostic, never an error). Inline the
  file in a `<style>` element or pass its text as `css`. If you link a file
  for a browser preview *and* pass the same text as `css`, that is fine;
  the notice just confirms the link was not fetched.
- **`@import` works**, inside `<style>` and in `css`, through the `assets`
  resolver below.
- **`style="…"` attributes apply**, above every rule, as in a browser.

`html` can be a whole document or just a body fragment.

## Page size and margins

Page size comes from `@page { size: … }` (A4 portrait when the CSS sets
none). Margins come from **one** of two places:

| `margin_mm` | Margins used |
|---|---|
| `null` or `undefined` | the document's `@page { margin: … }`, or 25 mm on every side if it sets none |
| a number | that many millimetres on all four sides, **overriding `@page`** |

So if your CSS sets the margins, pass `null`. A number wins over the CSS,
which is what you want when one template should render with different
margins, and a surprise when your layout was computed for the `@page`
margins: a page that sizes itself as `calc(297mm - 2 * 15mm)` overflows if
you pass `25`. `OtiskEngine` takes the same value in its constructor.

## Fonts and images

The engine bundles Noto Sans (Latin, Greek and Cyrillic, plus Hebrew and
Arabic) and uses it for any family it cannot find. Chinese, Japanese and
Korean need a font you supply. Everything else comes through
the `assets` argument: a function `(url) => Uint8Array`, or an object with a
`fetch(url)` method.

```js
const files = {
  "fonts/Inter-Regular.woff2": interRegularBytes,
  "img/logo.svg": logoBytes,
};
const assets = (url) => files[url]; // return undefined for anything you don't have

render_page_rgba(html, css, null, assets, null, 0, 1);
```

- It is called **synchronously** for every `@font-face` `src`, `<img src>`,
  `url()` in CSS and `@import`, with the URL exactly as written. Load the
  bytes before you render (it cannot return a Promise).
- `data:` URLs never reach it; they are decoded inline.
- Fonts: TTF, OTF, TTC, WOFF, WOFF2. Images: PNG, JPEG, WebP, SVG.
- A miss is not an error: the render goes on and reports it (`W0004` for a
  font, `W0011` for an image).

To use a font in many renders without `@font-face`, register it on a
handle:

```js
import { OtiskEngine } from "@otisk/preview";

const engine = new OtiskEngine(null);
engine.tryRegisterFont("Inter", interRegularBytes); // throws if the bytes are not a usable font
const page = engine.renderPageRgba(html, css, null, 0, 2); // font-family: Inter just works
```

## A smaller download: `@otisk/preview/slim`

`@otisk/preview` is one 4.1 MB file (gzip), and a good part of it is fonts,
hyphenation patterns and a colour profile that most documents do not need.
`@otisk/preview/slim` is the same engine with those left out: 2.4 MB, plus
the files a document turns out to use. The output is the same, byte for
byte.

It makes no request of its own. You write a loader that returns the bytes of
a named file, and `withData` calls it for what is missing. The files are in
the package's `data` folder.

With a bundler (Vite here), import the address of each file you want to
offer:

```js
import init, { render_page_rgba, withData } from "@otisk/preview/slim";
import regular from "@otisk/preview/data/noto-sans-regular.ttf?url";
import bold from "@otisk/preview/data/noto-sans-bold.ttf?url";

const urls = { "noto-sans-regular.ttf": regular, "noto-sans-bold.ttf": bold };

async function load(name) {
  if (!urls[name]) throw new Error(`${name} is not part of this app`);
  const response = await fetch(urls[name]);
  if (!response.ok) throw new Error(`${name}: HTTP ${response.status}`);
  return response.arrayBuffer();
}

await init();
const page = await withData(load, () => render_page_rgba(html, css, null, null, null, 0, 2));
```

Hosting the package yourself, copy it to your server and use the folder:

```js
import init, { render_page_rgba, withData } from "/otisk/slim.js";

async function load(name) {
  const response = await fetch(`/otisk/data/${name}`);
  if (!response.ok) throw new Error(`${name}: HTTP ${response.status}`);
  return response.arrayBuffer();
}
```

`examples/slim.mjs` does the same in Node. Serve `.wasm`, `.ttf`, `.bincode`
and `.icc` files compressed; many servers compress only text by default.

| file | gzip | a document needs it for |
|---|---|---|
| `noto-sans-regular.ttf` | 284 KB | text in no font of yours |
| `noto-sans-bold.ttf` | 179 KB | the same, from weight 600 up |
| `noto-sans-hebrew.ttf` | 14 KB | Hebrew your fonts do not cover |
| `noto-sans-arabic.ttf` | 98 KB | Arabic your fonts do not cover |
| `noto-sans-variable.ttf` | 71 KB | `font-family: "Noto Sans Variable"` |
| `hyphenation-cs.bincode` | 29 KB | `hyphens: auto` in Czech |
| `hyphenation-de.bincode` | 128 KB | in German |
| `hyphenation-en-gb.bincode` | 31 KB | in British English |
| `hyphenation-en-us.bincode` | 32 KB | in US English |
| `hyphenation-fr.bincode` | 5 KB | in French |
| `fogra39.icc` | 779 KB | a PDF with a CMYK image that has no profile of its own |

- **A render that lacks a file fails, and never draws something else.** It
  throws an `Error` whose `name` is `"MissingDataError"` and whose `missing`
  lists every file it could tell it needs, now and then one it could have
  done without. `withData` loads them and renders again, so a document that
  needs something new is laid out twice, and later ones once.
- **`supplyData(name, bytes)`** hands a file over directly, for one you know
  you will need: `supplyData("noto-sans-regular.ttf", bytes)` before the
  first render saves the second one. `dataFileNames()` lists the names.
- **The files belong to one version of the package.** A file that is
  incomplete, damaged or from another version is refused, so give their
  addresses a version or a hash if you cache them for long.
- **The list of files can change in any release**, a patch release included: a
  file can be added, renamed or dropped, and a document can need another one
  than before. If your loader has a list of its own, as with the bundler above,
  compare it with `dataFileNames()` in a test, and in TypeScript type it as
  `Partial<Record<DataFileName, string>>`. A loader that serves the whole
  `data` folder has nothing to update.

## Diagnostics

A render does not stop at the first problem. It sets the page with what it
has and lists what went wrong in `page.diagnostics`; each entry has `code`,
`severity`, `message` and, for CSS, `line` and `column`. Branch on `code`:

| Code | Meaning |
|---|---|
| `W0003` | an unknown or unsupported CSS property was ignored |
| `W0004` | a font was not found; the bundled face was used |
| `W0011` | an image could not be loaded or decoded |
| `W0040` | (info) a `<link rel="stylesheet">` was not loaded |

`render_page_rgba` throws a string when it cannot return a page at all.
`render_page_rgba_bounded` throws a `RasterFailure` with `kind`, `message`,
`diagnostics` and the page count instead, and refuses a page above a pixel
budget (`raster_too_large`: lower `scale` and retry). `render_document_pdf`
and `page_count` do not return diagnostics; render a page preview to see
them.

## What is supported

Paged media is the point: `@page` size and margins, margin boxes (running
headers and footers, page numbers), page breaks, footnotes, counters and
cross-references. Layout: block, inline, flex, grid, tables, floats,
multi-column, absolute positioning. Text: full OpenType shaping, kerning and
ligatures, hyphenation, justification, `text-wrap: balance` and `pretty`,
`text-box-trim` / `text-box-edge` (align a block by its cap height and
baseline), right-to-left scripts. Colour: CSS colours, gradients, shadows, masks,
`opacity`, CMYK and spot colours (previewed through `output_intent`).
Images: PNG, JPEG, WebP, SVG (as images and inline).

Not supported, by design: JavaScript in the document, `<link
rel="stylesheet">`, interactive CSS (`:hover`, `cursor`, transitions,
animations), and anything that needs a network: every external file comes
through `assets`.

A document may nest elements at most 128 levels deep here (1024 in the
otisk server and CLI). A deeper one throws `resource limit exceeded: DOM
nesting depth N exceeds the 128 limit`, and the module keeps working. The
same goes for CSS that nests more than 64 levels of parentheses (`:is()`,
`calc()`) or of at-rule blocks: `resource limit exceeded: CSS nesting depth
in a stylesheet exceeds the 64 limit`, and for a selector with more than 256
combinators. An SVG that nests more than 64 levels, what its elements refer
to included, or that refers to itself in a loop is left out of the page with
the warning `W0020`. A
call that throws a `WebAssembly.RuntimeError`, or a `RangeError` ("Maximum
call stack size exceeded"), has left the module unusable: it may answer a
call or two more, but then every call fails. Load it again in a fresh
worker.

The canvas preview approximates a few things the PDF draws exactly: a PDF
placed as an image shows as a striped placeholder of the right size, dashed,
dotted and other non-solid borders paint solid, and a `conic-gradient()`
background paints as a radial one.

## Common mistakes

- **Passing a number for `margin_mm` when the CSS sets `@page` margins.**
  The number wins. Pass `null`.
- **Expecting `<link rel="stylesheet">` to load.** Inline it or pass it as
  `css`.
- **An async resolver.** `assets` must return bytes, not a Promise. Fetch
  first, then render.
- **Testing the same HTML in a browser.** Browsers give `body` an 8px
  margin; otisk gives it none, so the page area is exactly the page minus
  its margins. A layout sized to fill the page area fits here and
  overflows by 16px in a browser's print preview. Set `body { margin: 0 }`
  if both should agree.
- **Forgetting `await init()`.** Every function throws until the module has
  loaded.

## Licence

Apache-2.0 for this package (see `LICENSE` and `NOTICE`). The bundle
includes third-party components listed in `THIRD-PARTY-NOTICES.md`.

# otisk web UI example

A static page that sketches an editor for otisk documents: an HTML and a CSS
tab, a form for the fields of the built-in poster, and a PDF made by the
engine in the browser.

To put otisk into your own page, start from the npm package
[`@otisk/preview`](https://www.npmjs.com/package/@otisk/preview) and its
[README](../../crates/otisk-wasm/npm/README.md) instead. It draws otisk's own
pages on a `<canvas>`; this example does not.

## Run it

From the repository root, build the WebAssembly bundle (needs
[`wasm-pack`](https://github.com/wasm-bindgen/wasm-pack) and the
`wasm32-unknown-unknown` Rust target), then serve the folder:

```sh
wasm-pack build crates/otisk-wasm --target web --out-dir ../../examples/web-ui/pkg --release
python3 -m http.server 4173 --bind 127.0.0.1 --directory examples/web-ui
```

Open <http://127.0.0.1:4173>. The label at the top right says "Browser WASM
engine ready". `pkg/` is git-ignored.

After editing HTML or CSS press "Render in browser": it updates the preview
and the PDF. The form fields and the source dropdown do that by themselves;
the margin slider updates only the preview, so press the button for the PDF.

Without the bundle the page still opens, in "Preview adapter mode": you can
edit and see the browser's preview, but there is no PDF.

The page needs a default build of `otisk-wasm`, because it calls
`render_pdf`. `@otisk/preview` does not export that function (its PDF export
is `render_document_pdf`), so the npm package does not work as `pkg/` here.

## What is otisk's and what is the browser's

| on the page | made by |
|---|---|
| A4 preview | the browser's own layout in an `<iframe>`, with or without the bundle. `@page` rules, page breaks and running headers don't show. The page adds styles of its own (body padding and font, and layout for the built-in demos) that otisk does not get, so a demo's PDF looks different. |
| "Browser PDF" link | otisk: `render_pdf(html, css, margin_mm, assets)`. The margin slider overrides the margins in `@page`. Images and fonts are fetched by URL, relative to this page; another site has to allow it (CORS). One that cannot be fetched is missing from the PDF without a warning. |
| Diagnostics | a small check in `app.js` that knows three CSS properties and flags every other one. They are not the engine's diagnostics, except that a failed render is listed with its error. |
| "PDF/X-4 path" list | fixed text |
| Hash | SHA-256 of the PDF, or of the source when there is no PDF |

"Compare server result" sends this to `POST /render` on the same origin and
compares the hash of the answer with the browser's:

```json
{ "html": "<!doctype html>...", "css": "body { font-size: 12pt; }", "margin_mm": 18 }
```

The static server above has no such endpoint, so the button reports "Adapter
missing". `otisk-server` takes the margin as `options.margins_mm`
([`docs/http-api.md`](../../docs/http-api.md)) and ignores `margin_mm`, so to
compare with it, put a small proxy in between that serves this folder and
translates the body.

## Gallery presets

The source dropdown has two groups:

- **Console demos**: four templates built into `app.js`.
- **Gallery presets**: the documents listed in
  [`presets/manifest.json`](./presets/manifest.json), loaded from
  `presets/<slug>.html` and `presets/<slug>.css`. The field form is hidden for
  them.

The presets are simplified versions of the documents in
[`examples/<slug>/`](../), not exact copies: most leave out the `@font-face`
rules, and some have less CSS. The images, fonts and profiles that a few of
them still name (`brand-brochure`, `czech-book`, `visacka`) are not in this
folder. For the example's real PDF, run `cargo example <slug>`.

| Slug | Document |
|---|---|
| `book` | English book with facing pages |
| `czech-book` | Czech book with facing pages |
| `invoice` | Invoice with a line-item table and totals |
| `brand-brochure` | Two-page CMYK brochure |
| `paper` | Scientific paper with footnotes and endnotes |
| `letterhead` | A4 letterhead with bleed and crop marks |
| `vertical-jp` | Vertical Japanese |
| `business-card` | Business card, front and back, with bleed |
| `data-table` | Quarterly revenue table with CMYK accents |
| `contract` | Multi-page contract with numbered clauses |
| `poster` | A2 poster with bleed |
| `report-with-notes` | Business report with footnotes and endnotes |
| `visacka` | Name badge with bleed |

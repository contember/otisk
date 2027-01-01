# otisk

otisk turns HTML and CSS into print-ready PDF. It is a layout engine written in
Rust, with no browser inside: you give it a document and a stylesheet, it gives
you a PDF/X-4 (ISO 15930-7) with CMYK, spot colors and an ICC output intent, or
a PDF/A-2b for the archive.

The same engine runs in three places:

- as a **Rust library** and a **command-line tool**,
- as an **HTTP service** in Docker,
- in the **browser**, compiled to WebAssembly, for a preview that shares its
  layout with the final PDF.

"Otisk" is Czech for an imprint.

## What it is good for

Invoices, business cards, brochures, posters, reports, books: documents that
are written or generated as HTML and have to come out of a printing press.

- **Print output.** Bleed, crop marks, page boxes, FOGRA39 and SWOP output
  intents, `device-cmyk()`, spot colors, K-only black, overprint.
- **Paged layout.** `@page` with margin boxes, named and left/right pages,
  running headers, footnotes, endnotes, table of contents, widows and orphans,
  multi-column text, floats, tables, flexbox and grid.
- **Typography.** OpenType features, variable fonts, hyphenation (Czech,
  German, English, French), right-to-left and vertical text.
- **Vector stays vector.** SVG and PDF files placed as images are embedded as
  vector art.
- **Deterministic.** The same input gives the same bytes, native and
  WebAssembly alike. A test corpus compares their SHA-256.
- **No system libraries.** Pure Rust, no Chrome, no Ghostscript.

What it can't do is listed [below](#what-it-does-not-do). Read that before you
bring a web page to it: otisk is not a browser.

## Try it

### Command line

You need [Rust](https://rustup.rs) 1.88 or newer.

```bash
git clone https://github.com/contember/otisk
cd otisk
cargo build --release -p otisk-cli
./target/release/otisk render page.html page.css --out page.pdf
```

A CMYK PDF/X-4 with your own fonts and images, read from the document's folder:

```bash
./target/release/otisk render page.html page.css --out page.pdf \
  --asset-dir . --color-profile fogra39
```

The stylesheet is an argument of its own; `<link rel="stylesheet">` in the HTML
is not loaded. Problems the engine notices are printed as warnings, and
`--strict` turns warnings into a failure. `otisk render --help` lists the rest.

### Rust

The crates are not on crates.io. Use a git dependency:

```toml
[dependencies]
otisk = { git = "https://github.com/contember/otisk", tag = "v3.8.1" }
```

```rust
use otisk::{ColorProfile, Engine, FilesystemResolver};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let engine = Engine::builder()
        .with_color_profile(ColorProfile::Fogra39)
        // Fonts and images come from this folder.
        .with_asset_resolver(Box::new(FilesystemResolver::new("template")))
        .build()?;

    let result = engine.render(
        "<h1>Hello, press</h1><p>Body text.</p>",
        "@page { size: A5; bleed: 3mm; marks: crop }
         h1 { color: device-cmyk(0 1 1 0) }",
    )?;

    for diagnostic in &result.diagnostics {
        eprintln!("{diagnostic:?}");
    }
    std::fs::write("hello.pdf", &result.bytes)?;
    Ok(())
}
```

Without a resolver the engine reads no files, and it never touches the network
on its own. [`docs/tutorial.md`](./docs/tutorial.md) goes on from here, and
[`docs/api-reference.md`](./docs/api-reference.md) describes every option.

### Docker

`ghcr.io/contember/otisk` is the command-line tool,
`ghcr.io/contember/otisk-server` the HTTP service. Both are `linux/amd64`.
Without a tag you get `latest`, which follows the `main` branch; for anything
that has to stay the same, name a release, such as
`ghcr.io/contember/otisk:3.8.1`.

```bash
# The tool works in /work, so mount your document there.
docker run --rm -v "$PWD:/work" ghcr.io/contember/otisk \
  render page.html page.css --out page.pdf
```

On Linux add `--user "$(id -u):$(id -g)"` so that it may write into your folder.

```bash
docker run --rm -p 127.0.0.1:8080:8080 ghcr.io/contember/otisk-server

curl -sS http://localhost:8080/render \
  -H 'content-type: application/json' \
  -d '{"html":"<h1>Hello</h1>","css":"@page { size: A5 }"}' \
  -o hello.pdf
```

**The server has no authentication.** Keep it on a private network or put your
own gateway in front of it. The API is in [`docs/http-api.md`](./docs/http-api.md),
the images and the standalone Linux binaries in [`docs/docker.md`](./docs/docker.md).

### Browser

[`@otisk/preview`](https://www.npmjs.com/package/@otisk/preview) paints pages
onto a canvas and makes sRGB PDF/A-2b documents:

```bash
npm install @otisk/preview
```

```js
import init, { render_page_rgba, render_document_pdf } from "@otisk/preview";

await init();

const html = "<h1>Hello</h1>";
const css = "@page { size: A5 }";

const page = render_page_rgba(html, css, null, null, null, 0, 2); // page 1 at 144 dpi
const canvas = document.querySelector("canvas");
canvas.width = page.width;
canvas.height = page.height;
canvas.getContext("2d").putImageData(
  new ImageData(new Uint8ClampedArray(page.rgba), page.width, page.height), 0, 0);

const pdf = render_document_pdf(html, css, null, null); // Uint8Array
```

`@otisk/preview/slim` is the same engine as a smaller download: it asks for
fonts and hyphenation patterns only when a document needs them.

The package makes no print masters: a CMYK PDF/X-4 comes from the CLI, the
library or the server. More in the
[package README](./crates/otisk-wasm/npm/README.md).

## What it does not do

**It is not a browser.**

- JavaScript never runs. Render your templates first.
- Form controls, `<video>` and `<iframe>` are not drawn, MathML is not laid
  out, and a `<canvas>` shows its fallback content.
- Animations, transitions and states such as `:hover` have no effect.

**CSS that has no effect, or only part of it** (not a complete list):

- container queries, `subgrid` and `@property`;
- `position: sticky` stays in place, like `relative`;
- of the filter functions only
  [`blur()`](./docs/api-reference.md#filter-blur) is drawn.

**Fonts and images.**

- System fonts are not used. Without a font of yours the text is set in the
  embedded Noto Sans (Latin, Greek and Cyrillic, plus Hebrew and Arabic).
  Chinese, Japanese and Korean need a font you supply.
- Color fonts are not painted in color, so emoji are best placed as images.
- There is no artificial italic: supply the italic face.
- PNG, JPEG, WebP, SVG and PDF images work. GIF, TIFF, AVIF and BMP don't.

**PDF.**

- PDF/X-4 and PDF/A-2b only. The output is not tagged for screen readers, so
  there is no PDF/UA.
- Output is checked in CI with [veraPDF](https://verapdf.org) and with the
  project's own rules; [`docs/verapdf.md`](./docs/verapdf.md) says what that
  proves. A pass in Adobe Acrobat's Preflight has not been recorded, so have
  your printer check a first file.

**Untrusted input.** Limits on pages, nesting and time are on by default: a
document or stylesheet that nests too deep is refused, such an SVG is left out.
They don't bound everything. Memory is not measured, and an SVG just within the
limits can take many seconds that the time limit does not interrupt. Render
other people's HTML in a separate process with memory and time limits of its
own.

Longer explanations are in
[Known limitations](./docs/api-reference.md#known-limitations).

## Examples

[`examples/`](./examples) holds complete documents, each with the PDF otisk
makes of it and Chrome's print of the same page to compare:
[invoice](./examples/invoice), [business card](./examples/business-card),
[name badge](./examples/visacka), [letterhead](./examples/letterhead),
[contract](./examples/contract), [report with notes](./examples/report-with-notes),
[data table](./examples/data-table), [brochure](./examples/brand-brochure),
[poster](./examples/poster), [paper](./examples/paper),
[English book](./examples/book), [Czech book](./examples/czech-book),
[vertical Japanese](./examples/vertical-jp). `cargo example invoice` renders one
again, `cargo example --all` all of them. [`examples/web-ui`](./examples/web-ui)
is a sketch of an editor for these documents; its preview is the browser's own
layout, not otisk's.

## Documentation

- [`docs/tutorial.md`](./docs/tutorial.md): from a clone to a CMYK document
  with fonts, step by step
- [`docs/api-reference.md`](./docs/api-reference.md): the Rust API, supported
  formats and CSS, known limitations
- [`docs/http-api.md`](./docs/http-api.md): the server
- [`docs/docker.md`](./docs/docker.md): images, binaries and releases
- [`docs/raster-preview.md`](./docs/raster-preview.md): the browser preview
- [`docs/diagnostic-codes.md`](./docs/diagnostic-codes.md): every warning and
  error code
- [`docs/verapdf.md`](./docs/verapdf.md) and
  [`docs/acrobat-preflight-checklist.md`](./docs/acrobat-preflight-checklist.md):
  how the PDF output is checked
- [`docs/versioning.md`](./docs/versioning.md),
  [`docs/migration.md`](./docs/migration.md),
  [`CHANGELOG.md`](./CHANGELOG.md): what is stable, how to upgrade, what changed

## Development

[`CONTRIBUTING.md`](./CONTRIBUTING.md) has the conventions for changes. Report
a vulnerability privately, as [`SECURITY.md`](./SECURITY.md) says.

```bash
cargo test --workspace
cargo build -p otisk-wasm --target wasm32-unknown-unknown
```

Some tests need `qpdf` on `PATH` (`brew install qpdf`, `apt install qpdf`).
Three suites are behind features: `visual_regression` (compares pages with
reference images), `wasm_parity` (native and WebAssembly bytes) and `verapdf`
(needs the `verapdf` command).

CI lints with the newest stable Rust, so update yours before you trust a clean
local run:

```bash
rustup update stable
cargo +stable fmt --all -- --check
cargo +stable clippy --workspace --all-targets --locked -- -D warnings
cargo +stable clippy --workspace --all-targets --all-features --locked -- -D warnings
```

## License

[Apache License 2.0](./LICENSE), see also [`NOTICE`](./NOTICE).

Some of the data built into otisk has terms of its own: the Noto fonts (SIL Open
Font License 1.1), the ICC profiles, the hyphenation patterns, and libraries
under MPL-2.0. [`THIRD-PARTY-NOTICES.md`](./THIRD-PARTY-NOTICES.md) lists
everything with its license; it is generated from the dependency graph and
checked by a test.

Three directories are copies of other projects, all MIT or Apache-2.0:
`crates/svg2pdf` of [svg2pdf](https://github.com/typst/svg2pdf), modified
([changes](./crates/svg2pdf/CHANGELOG-LOCAL.md)), and `crates/usvg`, modified
([changes](./crates/usvg/CHANGELOG-LOCAL.md)), and `crates/resvg`, modified
([changes](./crates/resvg/CHANGELOG-LOCAL.md)), both of [resvg](https://github.com/linebender/resvg).

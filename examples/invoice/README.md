# Invoice

A single-page invoice in the canonical European layout — letterhead band
across the top, two-column parties block, a line-item table with a
totals tfoot, payment terms, and a footer band keyed off the bank /
contact line.

This is the **canonical starting point** for any document-generation
use case: it touches the cascade surface most server-side templates
reach for first.

## What it demonstrates

- `@page { size: A4; margin: …; @bottom-center { content: counter(page) … } }`
  — paged-media geometry + a `counter(page) / counter(pages)` margin box.
- `<table>` with `thead` / `tbody` / `tfoot` and `border-collapse:
  collapse`.
- `colspan` (totals rows span four columns).
- Per-column text alignment via class-level cascade
  (`text-align: right` on the numeric columns).
- Striped rows via `tr:nth-child(even)`.
- `text-transform: uppercase` + `letter-spacing` on column headers.
- Flexbox row (`display: flex; justify-content: space-between`) for
  the letterhead and footer bands.

## How to render

```sh
cargo example invoice
# writes examples/invoice/output.pdf

# Or regenerate every example in one shot:
cargo example --all
```

The generic runner lives under
[`crates/otisk/examples/render.rs`](../../crates/otisk/examples/render.rs).
It reads the HTML + CSS from this directory, wires a
[`FilesystemResolver`](../../crates/otisk-asset/src/lib.rs) rooted
here, drives `otisk::Engine::render`, and writes `output.pdf` in
place.

A matching smoke test in
[`crates/otisk/tests/examples.rs`](../../crates/otisk/tests/examples.rs)
re-runs the same render in CI and asserts the PDF carries the
expected `%PDF-` header plus invoice-specific byte landmarks
(the `Total due` totals label and the invoice number).

## Cross-renderer comparison

`chrome.pdf` ships alongside `output.pdf` as a Chrome `--headless
--print-to-pdf` reference for visual comparison. Regenerate when
this example's HTML / CSS changes meaningfully:

```sh
xtask/regen-example-chrome.sh invoice
```

## Cross-references

- Tutorial: [`docs/tutorial.md` §3 — page geometry](../../docs/tutorial.md#3-reading-renderoptions-field-by-field)
- Tutorial: [`docs/tutorial.md` §8 — multi-page + @page rules](../../docs/tutorial.md#8-multi-page-layout--page-rules)
- API reference: [`docs/api-reference.md`](../../docs/api-reference.md)

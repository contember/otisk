# Data table

A data-dense quarterly revenue table with CMYK direction-of-change
accents — green for year-on-year growth, red for contraction. The
canonical "spreadsheet exported to print" deliverable: 8 regions × 4
quarters + a group total, all right-aligned with thousands separators
and a monospace numeric column for alignment.

## What it demonstrates

- `cmyk()` colour syntax (Issue 71) used for conditional accents. The
  engine emits CMYK operators in the content stream when an output
  intent is configured; falls back to sRGB-approximate rendering
  otherwise.
- Conditional row accents via class-driven cascade (`.yoy-pos` /
  `.yoy-neg`).
- `<table>` with `border-collapse: collapse`, `thead` / `tbody` /
  `tfoot`, and per-column alignment.
- Right-aligned numeric columns with `font-family: monospace` for
  thousand-grouped digits that stack.
- Striped rows via `tr:nth-child(even)`.
- Group-total row in the `tfoot` with a 1 pt brand-blue top border
  acting as a column-summary rule.
- `@page` margin boxes: confidentiality watermark in `@top-right`,
  page numbering in `@bottom-center`.

## How to render

```sh
cargo example data-table
# writes examples/data-table/output.pdf

# Or regenerate every example in one shot:
cargo example --all
```

The generic runner lives under
[`crates/otisk/examples/render.rs`](../../crates/otisk/examples/render.rs).
It reads the HTML + CSS from this directory, drives
`otisk::Engine::render`, and writes `output.pdf` in place.

A matching smoke test in
[`crates/otisk/tests/examples.rs`](../../crates/otisk/tests/examples.rs)
re-runs the same render in CI and asserts the table tfoot survives
into the byte stream.

## Differentiation note

Like `invoice`, this example exercises the table layout surface — but
the invoice is a structured-document deliverable (parties + line
items + subtotal / VAT / total + terms + footer), while data-table
is a pure data-density deliverable (cmyk accent colours flagging
direction of change row-by-row, monospace numeric column alignment,
no document framing beyond the table itself).

## Cross-renderer comparison

`chrome.pdf` ships alongside `output.pdf` as a Chrome `--headless
--print-to-pdf` reference. Regenerate via:

```sh
xtask/regen-example-chrome.sh data-table
```

**Caveats**: The engine emits CMYK accent colours (red for negatives, green for positives) under the default sRGB output intent — see the `CmykNaiveInversion` informational diagnostic on stderr. Chrome renders these as sRGB throughout. The colour values will differ slightly.

## Cross-references

- Tutorial: [`docs/tutorial.md` §5 — CMYK + output intent](../../docs/tutorial.md#5-cmyk-output--output-intent)
- Tutorial: [`docs/tutorial.md` §8 — multi-page + @page rules](../../docs/tutorial.md#8-multi-page-layout--page-rules)
- API reference: [`docs/api-reference.md`](../../docs/api-reference.md)
- Companion: [`examples/invoice/`](../invoice/) — table layout in a
  document framing.

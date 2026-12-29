# Report with notes

A quarterly business / financial report — confidentiality cover band,
executive summary, region revenue table, margin-bridge table, an
operations review, and a dividend confirmation. Footnotes
(`float: footnote`) explain accounting-line items; endnotes
(`flow-into: endnotes`) collect the longer operational asides into a
section after the body.

## What it demonstrates

- `float: footnote` (Issue 56) — inline `<span class="fn">` calls
  with bodies placed at the bottom of the page where the call
  appears.
- `flow-into: endnotes` (Issue 109) — `<aside class="en">` collected
  into a document-end endnotes section.
- `@endnotes { ... }` (Issue 109) — styles the document-end section
  with its own top rule and tightened line-height.
- Multi-page document flow with `<table>` data blocks embedded
  mid-body.
- `<table>` with `tfoot` totals + direction-of-change colour accents
  via `cmyk()` syntax (Issue 71).
- `@page` margin boxes: confidentiality stamp in `@top-right` and
  page numbering in `@bottom-center`.
- Left-rule executive-summary callout using `border-left`.
- Mixed weight / family typography via the bundled Noto Sans
  Regular + Bold + monospace for numeric columns.

## How to render

```sh
cargo example report-with-notes
# writes examples/report-with-notes/output.pdf

# Or regenerate every example in one shot:
cargo example --all
```

The generic runner lives under
[`crates/otisk/examples/render.rs`](../../crates/otisk/examples/render.rs).
It reads the HTML + CSS from this directory, drives
`otisk::Engine::render`, and writes `output.pdf` in place.

A matching smoke test in
[`crates/otisk/tests/examples.rs`](../../crates/otisk/tests/examples.rs)
re-runs the render in CI and asserts the PDF carries enough text
body to cover the footnote + endnote bodies.

## Differentiation note

Like `paper`, this exercises `float: footnote` + `flow-into: endnotes`
— but the visual aesthetic is intentionally different. `paper` is
academic / scientific (LaTeX-feel, abstract + numbered prose
sections, citation-style asides). This report is business /
financial — a quarterly report with a confidentiality band, an
executive summary, data tables interleaved with management
commentary, and a dividend confirmation at the end. Both pathways
exercise the same engine surface so the gallery documents both
content shapes.

## Cross-renderer comparison

`chrome.pdf` ships alongside `output.pdf` as a Chrome `--headless
--print-to-pdf` reference. Regenerate via:

```sh
xtask/regen-example-chrome.sh report-with-notes
```

**Caveats**: Chrome's print path doesn't implement `float: footnote` or `flow-into: endnotes`, so the footnote markers + endnote section won't appear in `chrome.pdf`. The cover band + executive-summary callout + region table still render. Useful for non-footnote layout comparison.

## Cross-references

- Tutorial: [`docs/tutorial.md` §8 — multi-page + @page rules](../../docs/tutorial.md#8-multi-page-layout--page-rules)
- API reference: [`docs/api-reference.md`](../../docs/api-reference.md)
- Companion: [`examples/paper/`](../paper/) — academic shape of the
  same footnote + endnote surface.
- Companion: [`examples/data-table/`](../data-table/) — the pure
  data-density form of the inline tables used here.

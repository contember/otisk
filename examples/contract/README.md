# Contract

A multi-page legal framework supply agreement with numbered clauses,
a parties block, justified body paragraphs, and signature + witness
blocks at the end. The canonical "contract draft to PDF" deliverable.

## What it demonstrates

- Multi-page document flow under default block layout — the body
  paginates across several A4 pages with conservative margins.
- `text-align: justify` on body paragraphs (Issues 43–46).
- Flexbox parties-band laying out supplier vs. customer columns side
  by side.
- Flexbox hanging-indent for numbered clauses (`clause-num` /
  `clause-body` two-column row).
- `break-inside: avoid` on the signature block so the witness lines
  do not split across the last two pages.
- `@page` margin boxes: agreement title in `@top-right` and page
  numbering in `@bottom-center`.
- Mixed serif body face + sans-serif headings via the bundled Noto
  Sans family.

## How to render

```sh
cargo example contract
# writes examples/contract/output.pdf

# Or regenerate every example in one shot:
cargo example --all
```

The generic runner lives under
[`crates/otisk/examples/render.rs`](../../crates/otisk/examples/render.rs).
It reads the HTML + CSS from this directory, drives
`otisk::Engine::render`, and writes `output.pdf` in place.

A matching smoke test in
[`crates/otisk/tests/examples.rs`](../../crates/otisk/tests/examples.rs)
re-runs the render in CI and asserts the PDF spans multiple pages
with the expected signature-block landmarks.

## Differentiation note

Like `paper`, this is a multi-page text document — but `paper` is
academic/scientific (footnotes, endnotes, citation-style asides,
abstract). `contract` is legal — numbered clauses, no footnotes, a
parties-band header, signature + witness blocks at the end. Different
visual aesthetic, different content shape.

## Cross-renderer comparison

`chrome.pdf` ships alongside `output.pdf` as a Chrome `--headless
--print-to-pdf` reference. Regenerate via:

```sh
xtask/regen-example-chrome.sh contract
```

**Caveats**: Engine emits 4 pages; Chrome emits 3 (known page-size drift in Chrome's multi-page `--print-to-pdf` path). The structural layout is comparable per page, but page-count isn't a reliable cross-renderer signal.

## Cross-references

- Tutorial: [`docs/tutorial.md` §8 — multi-page + @page rules](../../docs/tutorial.md#8-multi-page-layout--page-rules)
- API reference: [`docs/api-reference.md`](../../docs/api-reference.md)
- Companion: [`examples/paper/`](../paper/) — academic multi-page
  text document with footnotes + endnotes.

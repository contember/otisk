# Scientific paper — footnotes + endnotes

A multi-page scientific paper showing the two long-form annotation
mechanisms the engine ships: per-page **footnotes** via
`float: footnote` (Issue 56) and per-document **endnotes** via
`flow-into: endnotes` + the top-level `@endnotes { ... }` at-rule
(Issue 109).

## What it demonstrates

- `float: footnote` — inline `<span class="fn">…</span>` calls are
  removed from inline flow at their source position, replaced with a
  superscript counter, and the content laid out at the bottom of the
  same page above the page margin.
- `flow-into: endnotes` — inline `<aside class="en">…</aside>` blocks
  are removed entirely from normal flow at their source position (no
  inline call glyph) and collected into a document-end endnotes
  section.
- `@endnotes { ... }` — top-level at-rule that styles the endnotes
  section (border-top, padding, smaller font).
- `@page` margin boxes with running content (`@bottom-center` carries
  `counter(page) " / " counter(pages)`; `@top-right` carries the
  paper's short title as a running header).
- Multi-page document via natural content overflow — no explicit
  `page-break-before` calls.
- Independent document-scoped counters: footnotes and endnotes both
  start at 1.

## How to render

```sh
cargo example paper
# writes examples/paper/output.pdf

# Or regenerate every example in one shot:
cargo example --all
```

The generic runner lives under
[`crates/otisk/examples/render.rs`](../../crates/otisk/examples/render.rs).
It reads the HTML + CSS from this directory, drives
`otisk::Engine::render`, and writes `output.pdf` in place.

A matching smoke test in
[`crates/otisk/tests/examples.rs`](../../crates/otisk/tests/examples.rs)
re-runs the render in CI and asserts both the footnote and endnote
text bodies surface in the byte stream.

## Cross-renderer comparison

`chrome.pdf` ships alongside `output.pdf` as a Chrome `--headless
--print-to-pdf` reference. Regenerate via:

```sh
xtask/regen-example-chrome.sh paper
```

**Caveats**: The engine emits `float: footnote` (Issue 56) and `flow-into: endnotes` (Issue 109); Chrome's print path implements neither, so its render shows the in-body text only, without the footnote markers / endnote section. Useful for layout comparison but not feature-parity.

## Cross-references

- Tutorial: [`docs/tutorial.md` §8 — multi-page + @page rules](../../docs/tutorial.md#8-multi-page-layout--page-rules)
- API reference: [`docs/api-reference.md`](../../docs/api-reference.md)
- Original footnotes fixture: [`crates/otisk/tests/fixtures/visual/footnotes.html`](../../crates/otisk/tests/fixtures/visual/footnotes.html)
- Original endnotes fixture: [`crates/otisk/tests/fixtures/visual/endnotes.html`](../../crates/otisk/tests/fixtures/visual/endnotes.html)

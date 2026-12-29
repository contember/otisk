# Book (facing pages)

A medium-length **illustrated** book interior — a recto/verso
(facing-pages) edition of the opening chapters of Lewis Carroll's
*Alice's Adventures in Wonderland* (1865, public domain). A
frontispiece plate, then front matter (title page + table of contents),
then four chapter openers, set on a 6 × 9 in trade trim with mirrored
binding margins, running headers, folios, fine justified body type,
genuine John Tenniel engravings (three illustration treatments), and
hand-authored SVG ornaments. The canonical "illustrated book interior
to PDF" deliverable.

## What it demonstrates

- **Facing pages** — `@page :left` / `@page :right` (Issue 50) with
  **mirrored** inner/outer margins: the larger margin sits on the
  binding (inner) edge of each page, and the running header + folio
  anchor toward the **outer** edge (`@top-left`/`@bottom-left` on
  verso, `@top-right`/`@bottom-right` on recto).
- **Running headers + page numbers** — the verso (`:left`) header
  reprints the book title; the recto (`:right`) header reprints the
  **current chapter title** via `string-set: chaptertitle content()`
  on the chapter `<h1>` (Issue 52) resolved through
  `content: string(chaptertitle)` in the margin box. Folios use
  `counter(page)` in the outer-edge footer.
- **Frontispiece + title page + TOC + chapters** — `@page :first`
  (Issue 50) suppresses the running header + folio on **page 1**, which
  is now the full-page frontispiece plate. The title page follows on
  page 2, the table of contents on page 3, and every chapter opener
  starts on a fresh page with `break-before: page`.
- **Illustrations** — genuine 1865 John Tenniel engravings (grayscale,
  opaque PNG) in three layout treatments, plus two hand-authored SVG
  ornaments. See the **Illustrations** section below.
- **Drop caps + fine typography** — each chapter opens with a
  multi-line drop cap (a real `p.opening::first-letter { float: left }`
  at large cap height — Issue 296 — so the following lines narrow
  around it), a `font-variant: small-caps` lead-in on the opening line,
  and a justified body measure with `hyphens: auto` + `widows` /
  `orphans`.

## Drop-cap implementation note

The drop cap is authored as a standard `p.opening::first-letter` rule.
As of **Issue 296** the engine applies `::first-letter` pseudo styles:
the cascade routes the CSS Pseudo-Elements 4 §4.1-applicable property
subset into a `PseudoKind::FirstLetter` bucket
(`crates/otisk/src/style/css/cascade.rs`) and the box-tree builder
splits the first typographic letter unit into its own box, which —
with `float: left` — rides the Issue 57 float line-narrowing path. The
earlier structural `<span class="dropcap">` workaround has been retired
in favour of the real pseudo-element. (`::first-line` remains deferred.)

## Illustrations

The interior carries five genuine **John Tenniel** wood-engravings from
the original 1865 *Alice's Adventures in Wonderland*, in three distinct
layout treatments, plus two original hand-authored SVG ornaments.

### Tenniel engravings used (credits + provenance)

All five plates are scans of the first-edition (1865) Tenniel
engravings, sourced from **Wikimedia Commons** under their
**public-domain** licence tag (the engravings were published in 1865;
John Tenniel died 1914, so the works are PD worldwide). Each Commons
file page confirms the `{{PD-old}}` / "Public domain" status and the
1865 / John Tenniel attribution. They were converted for print with
ImageMagick — flattened onto white, **grayscale, opaque (8-bit
`/ColorType 0` PNG, no alpha channel, no `tRNS`)**, and downsized to a
crisp size for the printed dimensions — so the engine embeds each as a
`DeviceRGB` image XObject with **no `/SMask`** (PDF/X-4 safe, no
problematic transparency).

| Asset                          | Subject (chapter)                                  | Wikimedia Commons source file |
|--------------------------------|----------------------------------------------------|-------------------------------|
| `frontispiece-rabbit.png`      | The White Rabbit checking his watch (frontispiece / Ch. I) | `File:Alice par John Tenniel 02.png` |
| `ch1-drink-me.png`             | Alice and the "DRINK ME" bottle (Ch. I)            | `File:Alice par John Tenniel 04.png` |
| `ch2-pool-of-tears.png`        | Alice swimming in the pool of tears (Ch. II)       | `File:Alice par John Tenniel 07.png` |
| `ch3-dodo-caucus-race.png`     | The Dodo presenting the thimble to the party (Ch. III) | `File:Alice par John Tenniel 09.png` |
| `ch4-bill-the-lizard.png`      | Bill the Lizard shooting from the chimney (Ch. IV) | `File:Alice par John Tenniel 13.png` |

Commons category:
`Category:Illustrations by John Tenniel for Alice's Adventures in
Wonderland` (the `Alice par John Tenniel NN.png` series). Downloaded
from `upload.wikimedia.org`.

### The three layout treatments

1. **Full-page plate (frontispiece)** — `frontispiece-rabbit.png` is the
   only content on page 1, an `<img class="plate">` sized to fill the
   leaf, facing the title page. The `@page :first` rule suppresses the
   header + folio, so the plate carries no chrome.
2. **Inline figures + captions** — Ch. III (the Dodo) and Ch. IV (Bill
   the Lizard) are centred `<figure>`s in the text flow with an italic
   `<figcaption>` below the picture.
3. **Text-wrap floats** — Ch. I floats the small "DRINK ME" vignette
   **right** and Ch. II floats the pool-of-tears vignette **left**; the
   adjacent paragraph's lines narrow around the float's exclusion zone
   (the Issue 57 float line-narrowing path).

### SVG ornaments (hand-authored)

Two small original decorative ornaments — `divider-floral.svg` (a
chapter-opener lozenge-and-rule divider, under each chapter label) and
`dingbat-end.svg` (an end-of-chapter trefoil dingbat) — exercise the
engine's Phase 8 SVG image path (svg2pdf Form XObject, Issue 253). They
use only paths + primitive shapes with solid grayscale fills (no
transparency).

### Image-rendering deviations (how the treatments are realised)

The engine has two limitations the markup works around, both observable
in the committed `examples/brand-brochure/` cover-photo as well:

- **An in-flow `<img>` does not advance the block cursor** (DEVIATIONS,
  Issue 42) — sibling block content after a bare in-flow image rides up
  over the picture. So the **inline figures** and the **SVG ornaments**
  are painted as a centred `background-image` on a fixed-height block
  (a real in-flow box whose height *does* advance the cursor), rather
  than as `<img>` elements; both routes share the same decode + embed
  surface. (The full-page frontispiece is an ordinary `<img>` because
  nothing follows it on the page.)
- **Float text-wrap narrows the single following paragraph, up to a
  band of roughly six lines (~31 mm at this measure).** The two
  text-wrap floats are therefore kept small (image ≤ ~31 mm tall) and
  each is placed directly before a long paragraph, so the wrap covers
  the whole float and the prose resumes full-width cleanly below it. A
  `float: left` figure is also kept clear of the chapter's opening
  paragraph, whose `::first-letter` drop cap is itself a `float: left`
  the engine cannot simultaneously wrap against. Taller plates use the
  full-measure `fig-inline` treatment instead of a float.

Both treatments render equivalently in the engine and in the Chrome
reference (`chrome.pdf`); see **Cross-renderer comparison** below.

## How to render

```sh
cargo example book
# writes examples/book/output.pdf

# Or regenerate every example in one shot:
cargo example --all
```

The generic runner lives under
[`crates/otisk/examples/render.rs`](../../crates/otisk/examples/render.rs).
It reads the HTML + CSS from this directory, wires a
`FilesystemResolver` rooted here so `assets/*.ttf`, `assets/*.png` and
`assets/*.svg` resolve off disk, drives `otisk::Engine::render`, and
writes `output.pdf` in place. The render is **16 pages** (frontispiece
plate + title + TOC + four illustrated chapters).

A matching smoke test in
[`crates/otisk/tests/examples.rs`](../../crates/otisk/tests/examples.rs)
re-runs the render in CI and asserts the PDF emerges with the `%PDF-`
header + a non-trivial byte count, and that `output.pdf` / `chrome.pdf`
ship alongside the source.

## Differentiation note

Like `contract` and `paper`, this is a multi-page justified text
document — but the visual aesthetic is a **book interior**, not a legal
or academic document. It is the only example that exercises the
facing-pages `@page :left` / `@page :right` cascade, the `string-set` /
`string()` running-header pathway, and float drop caps. It is also the
only example that combines all three illustration treatments — a
full-page raster plate, inline figures with captions, and text-wrap
floats — alongside hand-authored SVG ornaments, exercising both the
`<img>` raster path (Issue 42) and the svg2pdf Form-XObject path
(Issue 253) in one document. Different page geometry (6 × 9 in trade
trim, not A4), different content shape (front matter + chaptered prose).

## Cross-renderer comparison

`chrome.pdf` ships alongside `output.pdf` as a Chrome `--headless
--print-to-pdf` reference. Regenerate via:

```sh
xtask/regen-example-chrome.sh book
```

**Caveats**: Chrome honours `@page :left` / `:right` and `string()`
running headers, so the facing-pages layout is broadly comparable. The
6 × 9 in custom `@page { size }` may drift on Chrome's multi-page
`--print-to-pdf` path (a known cross-renderer page-size quirk shared
with the other custom-trim examples), so page-count / page-size is not
a reliable cross-renderer signal. The float drop cap, the Tenniel
plates (frontispiece, inline figures, text-wrap floats) and the SVG
ornaments all render in both engines.

## Cross-references

- Tutorial: [`docs/tutorial.md` §8 — multi-page + @page rules](../../docs/tutorial.md#8-multi-page-layout--page-rules)
- API reference: [`docs/api-reference.md`](../../docs/api-reference.md)
- Companion: [`examples/contract/`](../contract/) — multi-page
  justified legal document (single-sided, no facing-pages cascade).
- Companion: [`examples/report-with-notes/`](../report-with-notes/) —
  multi-page document with running margin boxes + page numbering.

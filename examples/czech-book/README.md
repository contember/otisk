# Czech book (facing pages, Czech typography)

A medium-length **Czech** book interior — a recto/verso (facing-pages)
edition of the opening chapters of Karel Čapek's *Válka s mloky* (*War
with the Newts*, 1936). Čapek died in 1938, so the work has been in the
public domain (EU `life + 70`) since 2009; the text is transcribed from
**Czech Wikisource** (`cs.wikisource.org/wiki/Válka_s_mloky`, licence
tag *PD old 70*). A typographic title page, then a table of contents,
then the **first three chapters in full** (37 pages), set on a
130 × 200 mm Czech novel trim with mirrored binding margins, running
headers, folios, fine justified body type, multi-line drop caps, a
shop-sign and an engraved business-card display block, and hand-authored
**salamander** SVG ornaments themed for the novel (a chapter-opener
divider and an end-of-chapter tailpiece).

Where [`examples/book/`](../book/) (the English *Alice* edition)
exercises the three **illustration** treatments, this example is
**text-forward**: it is the gallery's Czech-typography conformance
artifact, exercising the engine's ČSN 01 6910 + house-style book
machinery end to end.

## What it demonstrates

- **Czech single-letter preposition rule (Issue 306)** — `lang="cs"` on
  `<html>` turns on the ČSN 01 6910 rule that binds the one-letter
  prepositions/conjunctions `k s v z o u a i` to the following word with
  non-breaking glue, so they never strand at a line end. The body text
  is dense with them (`v celých`, `s odpuštěním`, `o čem`, `z Cejlonu`,
  `u svých`); inspect any line end and none is a lone one-letter word.
- **Czech hyphenation (Issues 44/45)** — `hyphens: auto` with the
  embedded Czech patterns breaks long words on Czech syllable
  boundaries (`ta-hle`, `ce-lých`, `nejšpina-vější`, `nepočítá-me-li`).
- **Knuth–Plass justification (Issues 6/165) + hanging punctuation
  (Issue 308)** — a justified book measure with `hanging-punctuation:
  first last force-end`: the opening „ hangs into the left margin and
  line-end stops / commas / hyphens hang past the right edge, optically
  straightening the column.
- **Generalized non-breaking glue (Issue 309)** — name initials
  (`J. van Toch`, `G. H. Bondy`), the `roku 1885` number, and the
  `atd. atd.` abbreviation are kept from breaking across lines.
- **Auto-generated table of contents (Issue 329)** — the `Obsah` page
  is a `<section class="toc" otisk-toc-list>`; each chapter is an
  `<h1 otisk-toc>`. The engine generates one entry per marked heading,
  pulling the title from the heading (single source of truth — no
  duplication) and resolving the folio post-layout via
  `target-counter(attr(otisk-toc-ref), page)`. The `I · / II · / III ·`
  numerals come from a CSS `counter(tocchap, upper-roman)`, so nothing
  in the TOC is hand-typed.
- **Czech display typography** — „české uvozovky“ (U+201E … U+201C) on
  every line of dialogue, the *pomlčka* (en-dash `–` with spaces) for
  parenthetical breaks, `font-variant: small-caps` chapter labels and
  lead-ins (real OpenType `smcp`, incl. accented small caps), and a
  multi-line `::first-letter` drop cap per chapter (Issue 296).
- **Facing pages (Issue 50) + running headers (Issue 52)** —
  `@page :left` / `:right` with **mirrored** inner/outer margins (the
  larger margin on the binding edge); the verso header reprints the
  author, the recto header reprints the **current chapter title** via
  `string-set: chaptertitle content()` resolved through
  `content: string(chaptertitle)`; folios via `counter(page)` on the
  outer edge; `@page :first` suppresses the chrome on the title page.
- **Widows / orphans = 3 (Issue 305)** and **keep-together
  (`break-inside: avoid`, Issue 316)** — the publisher-grade settings
  the typography roadmap recommends over the CSS defaults. See the
  pagination note below.

## Pagination note — `break-inside: avoid` on body paragraphs

Body paragraphs carry `break-inside: avoid` (Issue 316). At this small
trim a chapter opener does not always end on a paragraph boundary, and
the engine's mid-paragraph page split currently interacts poorly with a
drop-cap opener (it can leave a gap with a single stranded line). With
`break-inside: avoid` a paragraph that does not fit the remaining column
bounces **whole** to the next page, so every page break falls on a clean
paragraph boundary. The trade-off is a slightly ragged page bottom on a
few pages (the opener page especially), which is preferable to a
mid-column gap. A future engine fix to the mid-paragraph split (and the
roadmap's baseline-grid work, Issues 313/314) would let body paragraphs
split normally and fill each page to a common baseline.

## Text face

The example is set in **EB Garamond**, shipped as a single **variable**
font (`assets/EBGaramond-VariableFont_wght.ttf`, one `wght` axis spanning
400–800; SIL Open Font License 1.1, text in `assets/EBGaramond-OFL.txt`).
It exercises the engine's variable-font pipeline
(Issue 155) directly: the body (weight 400), the bold chapter headings
and title (weight 700) are all served from the **one** file — the engine
maps `font-weight` onto the `wght` axis (CSS Fonts 4 §3.1) and embeds a
separately-instanced static subset per weight used (the `fvar` table is
stripped, so no PDF-reader cooperation is required). **Noto Sans** stays
in the family list as a glyph fallback (verified Czech diacritic coverage
+ real `smcp` / `onum` / `kern` / `liga`, pinned by Issue 310), though
EB Garamond covers the full text on its own here.

## How to render

```sh
cargo example czech-book
# writes examples/czech-book/output.pdf  (37 pages:
# title + TOC + the first three chapters in full)

# Or regenerate every example:
cargo example --all
```

The generic runner lives at
[`crates/otisk/examples/render.rs`](../../crates/otisk/examples/render.rs):
it reads the HTML + CSS from this directory, wires a `FilesystemResolver`
rooted here so `assets/*.ttf` and `assets/*.svg` resolve off disk, drives
`otisk::Engine::render`, and writes `output.pdf` in place. A matching
smoke test in
[`crates/otisk/tests/examples.rs`](../../crates/otisk/tests/examples.rs)
re-runs the render in CI and asserts a valid `%PDF-` header plus a
non-trivial byte count, and the Issue 299 overlap gate checks the page
geometry carries no text-over-text collisions.

## Cross-renderer comparison

`chrome.pdf` ships alongside `output.pdf` as a Chrome `--headless
--print-to-pdf` reference, regenerated via:

```sh
xtask/regen-example-chrome.sh czech-book
```

**Caveats.** Chrome honours `@page :left` / `:right`, `string()` running
headers, and Czech hyphenation, so the facing-pages layout is broadly
comparable. But Chrome has **no ČSN single-letter-preposition rule**, so
its line breaks differ wherever a one-letter word (`k s v z o u a i`)
would otherwise fall at a line end — that divergence is expected and is
exactly the behaviour this example demonstrates the engine adds. As with
the other custom-trim examples, Chrome's multi-page `--print-to-pdf` path
may drift on the 130 × 200 mm `@page { size }`, so page-count / page-size
is not a reliable cross-renderer signal.

## Differentiation note

Like `book`, `contract`, and `paper`, this is a multi-page justified text
document with facing pages — but it is the only example authored in
**Czech** and the only one that exercises the engine's Czech-specific
typography path: the ČSN single-letter-preposition keep-rule, Czech
hyphenation patterns, „české uvozovky“, the *pomlčka*, and accented
small caps + diacritics end to end. It is the artifact for the Czech
publisher-readiness track on the typography roadmap.

## Cross-references

- Companion: [`examples/book/`](../book/) — the English *Alice* edition
  (illustration treatments, same facing-pages cascade).
- Tutorial: [`docs/tutorial.md` §8 — multi-page + @page rules](../../docs/tutorial.md#8-multi-page-layout--page-rules)
- Source text: Karel Čapek, *Válka s mloky* (1936), Czech Wikisource,
  public domain (*PD old 70*).

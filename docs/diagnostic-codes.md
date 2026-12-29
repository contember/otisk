# Diagnostic codes reference

This file is the canonical user-facing index of every diagnostic code
the otisk emits. Codes are surfaced on
[`otisk::RenderResult::diagnostics`](../crates/otisk/src/lib.rs) as
[`otisk::Diagnostic`](../crates/otisk-diag/src/lib.rs) values; each
diagnostic carries a stable numeric id rendered as a severity-prefixed
slug — `E` for Error-default codes, `W` for Warning- and Info-default
codes (e.g. `E0005`, `W0003`) — a default severity, a
localised message and an optional `help:` pointer at the relevant
upstream spec section.

The table is grouped by **surface** — the pipeline stage that emits the
code. The grouping is exposed at runtime through
[`otisk::DiagCode::surface_group`](../crates/otisk-diag/src/code.rs).

> **Stability contract.** The numeric assignment (the `0001` … `00xx`
> slots) is **append-only**. Once a code ships in a tagged release the
> slot is frozen for the life of the library, even if the variant is
> retired. New codes always take the next free slot; the rendered
> prefix (`E` / `W`) derives from the code's default severity. The
> `DiagCode` enum is `#[non_exhaustive]`, so adding variants is a
> non-breaking change for downstream callers that pattern-match
> defensively.

## Severity vocabulary

| Severity | Meaning | Typical use |
|----------|---------|-------------|
| `Error`   | Non-fatal degradation — render succeeded but the designer's intent was thwarted. | Restricted-license fonts (`E0005`). |
| `Warning` | Something parsed but was not applied; a feature degraded to a fallback. The default for most codes. | Unknown CSS property (`W0003`), font fallback (`W0004`). |
| `Info`    | Purely informational — the render is exactly what was intended. Equivalent to rustc / clang's "note" severity. | Overflow truncation (`W0009`), empty document (`W0010`). |

The [`otisk::DiagSeverity`](../crates/otisk-diag/src/code.rs) type
alias is provided for callers who prefer the disambiguating long name
in their own code; it is type-equal to `Severity`.

## Parse surface

Emitted by HTML / CSS / SVG input parsing. See `crates/otisk/src/dom`,
`crates/otisk/src/style/css/parse`, and `crates/otisk/src/svg` (Issue
252).

| Code    | Severity  | Description                                                              | Spec pointer |
|---------|-----------|--------------------------------------------------------------------------|--------------|
| `W0001` | `Warning` | HTML parser rejected the input or recovered from a well-formedness error. | HTML Living Standard §13.2 (tokenization + tree construction) |
| `W0002` | `Warning` | CSS parser rejected a rule, declaration or value; the declaration is dropped. | CSS Syntax 3 §5.4 (parse a declaration) |
| `W0020` | `Warning` | An SVG document was rejected by the usvg parser; the SVG-bearing element is dropped. | SVG 2 §A (parsing requirements) + `usvg::Error` |
| `W0027` | `Warning` | A `calc()` expression was declared on a property the engine does not resolve calc for; the declaration is dropped (calc is resolved on length-shaped properties — width/height/min/max, margin/padding, insets, font-size, line-height, border widths, gap, text-indent, letter/word-spacing, background-position/size, border-radius). | CSS Values 3 §10 (calc()) + Issue 368 |
| `W0040` | `Info` | The document contains a `<link rel="stylesheet">` that the engine does not load. A render reads the document's `<style>` elements and the `css` argument; linked files are not fetched, because the common pattern links a sheet for browser preview *and* passes the same CSS as the argument, which would apply it twice. The diagnostic names the `href`. If the linked sheet is already passed as `css`, ignore it; otherwise pass its contents there or inline it in a `<style>`. | HTML Living Standard §4.2.4 |

## Cascade surface

Emitted by cascade + computed-style resolution. See
`crates/otisk/src/style/css/cascade` and
`crates/otisk/src/style/computed`.

| Code    | Severity  | Description                                                              | Spec pointer |
|---------|-----------|--------------------------------------------------------------------------|--------------|
| `W0003` | `Warning` | CSS property name is not in the engine's supported set; declaration is ignored. | CSS Syntax 3 §9 (unknown declarations are ignored) |
| `W0007` | `Warning` | CSS colour value was syntactically valid but semantically invalid; declaration is dropped. | CSS Color 4 §15.4 |
| `W0008` | `Warning` | Percentage used against an indefinite containing block; resolved to `0`. | CSS Sizing 3 §5.2 |
| `W0030` | `Warning` | An `@color-profile` rule's `src` could not be fetched, or the fetched bytes failed ICC validation; the named profile is absent from the registry and every `color(--name …)` referencing it uses its fallback colour. One diagnostic per failed rule; the message distinguishes the fetch and ICC-parse variants. | CSS Color 5 §4 (`@color-profile`) + Issue 414 |
| `W0037` | `Warning` | A CSS Masking 1 declaration reached the cascade, computed to a mask that would change the painted result, and was dropped — the element is painted **unmasked**. Since Issue 234 M3/M4/M5 the engine *does* paint a single-layer mask from **every source kind it models** — a raster `url(...)`, a CSS gradient (linear, radial or conic), an external `.svg` used as an image, and a same-document `url(#m)` naming an SVG `<mask>` element — under **any** `mask-mode` (`luminance`, `alpha`, or the initial `match-source` resolved against the source kind, which for `url(#m)` means the referenced element's own `mask-type`); that raises nothing. Issue 234 M6 and M7 then emptied the other two axes as well: every `mask-clip` box paints, `no-clip` included, and so does a **multi-layer stack** under any of the four `mask-composite` operators. What this code covers is therefore the permanent pair, and both are the same `MaskSourceKind::NoImage` seen from two sides: an `<image>` production the engine has no model for (`image-set()`, `cross-fade()`, `element()`), which has no coverage to compute, and a layer inside a stack that declares no source at all (`mask-image: url(a.png), none`), which is a fully transparent black layer no backend can paint as a layer — and a stack is all-or-nothing, so one such layer un-paints the whole element. Covers the whole family Issue 234 parses (`mask`, `mask-image`, `mask-mode`, `mask-position`, `mask-repeat`, `mask-clip`, `mask-origin`, `mask-size`, `mask-composite`, `mask-type`) plus the `-webkit-mask-*` aliases, which are recognised as known-but-unsupported names and raise this instead of `W0003` (two warnings that contradicted each other is what made the old output worse than silence). **One diagnostic per element**, naming every masking property declared on it in spec order — not one per longhand, so a `mask` shorthand yields one warning. Silent when the mask would change nothing: `mask-image: none`, a reference a later declaration overrode back to `none`, or a longhand with no reference to act on (`mask-mode: alpha` alone). Raised identically on the PDF and raster-preview paths. The workaround is to give every layer a source the engine models — reference the artwork as a raster, a gradient or an SVG instead of an `<image>` production, and drop the sourceless slot rather than leaving `none` in the list. | CSS Masking 1 §4 + Issue 234 |
| `W0038` | `Warning` | A CSS mask the engine **paints** reads a source channel that is fully opaque on every pixel, so the mask artwork's own shape cuts nothing away — only its placement rectangle (`mask-size` / `mask-position` / `mask-repeat` / `mask-clip`) still removes anything. The quieter half of `W0037`'s defect class: there the engine did not paint the mask, here it painted exactly what was written and what was written removes nothing. The usual cause is `mask-mode`'s initial value `match-source`, which CSS Masking 1 §4.3 resolves to **alpha** for a raster image, a CSS gradient and an external SVG used as an image — to luminance only for an SVG `<mask>` element's own `mask-type` (measured against Chrome 147 on all six source kinds). So `mask: url(banner-mask.png) center / contain no-repeat` over a black-and-white PNG reads that PNG's alpha, which is 255 everywhere. Correct behaviour, and shared with every browser. The two fixes, both named in the message: declare `mask-mode: luminance` to key on the artwork's brightness, or reference an asset whose alpha channel carries the shape. One diagnostic per element, only for a mask that is painted, and raised identically on the PDF and raster-preview paths. **Raster sources only** (Issue 234 M5): the code's contract is that it reads exactly the plane that will be painted, and for a gradient or an SVG that plane is built by the page assembler from geometry this pass does not have — so the same trap on `linear-gradient(black, white)` under the initial `mask-mode` goes unannounced rather than guessed at. | CSS Masking 1 §4.3 + Issue 234 |
| `W0039` | `Warning` | A `<img src="*.pdf">` source could not be **placed**, so the image is dropped and the page renders without it. The engine does read PDF — it places a page as vector, copying the source page's content stream into the output as a Form XObject and transitively copying the resources that stream references, which is what Illustrator and InDesign do and what makes a brand manual's CMYK/spot logo survive the round trip. This code says *this* PDF cannot be placed, and names which of five reasons applies, because the author acts on each differently: the file is **encrypted** (refused outright — decrypting and re-publishing someone's protected artwork is not a renderer's decision); it is **malformed or truncated**; the `#page=N` fragment names a page that **does not exist**; the page uses **optional content** (OCG layers), which would need the source's `/OCProperties` default configuration merged into the output catalog under ISO 15930-7 §6.4 and is refused until that exists; or placing it would make the output **non-conformant**, which today means a font in the placed page's transitive resource graph with no embedded font program. That last one is the reason this code exists at all: ISO 15930-7 §6.2.11 and ISO 19005-2 §6.3.5 both require every font to be embedded, the engine cannot retrofit a font program into a foreign page, and its own self-preflight (`otisk_pdf::pdf::preflight`) is a flat byte scan that never decompresses a stream nor recurses into an XObject's resources — so nothing downstream would catch it, and the file would claim PDF/X-4 while failing veraPDF and the RIP. Refusing the image is the honest failure. Unsupported *formats* still raise `W0011`; this code is only ever about a PDF the engine tried to read. | ISO 15930-7 §6.2.11 + ISO 19005-2 §6.3.5 + GH #79 |

## Layout surface

Emitted by box + page assembly. See `crates/otisk/src/box_tree`,
`crates/otisk/src/layout` and `crates/otisk/src/page`.

| Code    | Severity  | Description                                                              | Spec pointer |
|---------|-----------|--------------------------------------------------------------------------|--------------|
| `W0006` | `Warning` | A soft resource limit was breached; hard limits surface as `RenderError::ResourceLimit`. | [`ResourceLimits`](./api-reference.md#resource_limits-resourcelimits) |
| `W0009` | `Info`    | Page assembler dropped fragments past the bottom margin.                | CSS Fragmentation 3 §4 |
| `W0010` | `Info`    | Input HTML has no renderable content; output is a blank page.           | — |
| `W0011` | `Warning` | An `<img>` element's `src` could not be fetched or decoded; the image is dropped. Fires for both halves: a fetch that failed, **and** bytes that arrived but no codec accepted — an unsupported container (TIFF / AVIF / BMP / GIF) or a malformed file in a supported one. Decodable formats are PNG, JPEG, WebP and SVG (`docs/api-reference.md` § Supported formats); the message names the `src` and the reason. Also fires for a stylesheet-declared source that fails the same way — a `background-image: url(...)`, and (Issue 234 M2) a `mask-image: url(...)`, since a mask source that goes missing in silence would print the artwork the author asked to cut away. A same-document `mask-image: url(#id)` names an SVG `<mask>` element rather than an asset and is never fetched, so it cannot raise this. | HTML Living Standard §4.8.3 |
| `W0022` | `Info`    | An SVG declaration used `device-cmyk()`, `color()` or `spot-color()` in a form the engine could not recover (malformed arguments, an unknown spot ink), so it is painted black or in sRGB. | SVG 2 §6.3 |
| `W0023` | `Warning` | A `target-counter()` cross-reference named a fragment id that does not exist; the folio renders as `0` (CSS GCPM missing-target fallback). | CSS GCPM 4 §5 (cross-references) + Issue 344 |
| `W0024` | `Warning` | A `<table>` nested inside an `inline-block` interior was dropped; inline-block interiors lay out inline content only (block formatting contexts inside inline-blocks are a deferred follow-up to Issue 173). | CSS 2.1 §9.2.4 (`inline-block`) + Issue 350 |
| `W0025` | `Warning` | A percent `margin-*` / `padding-*` on an inline, inline-block or table-internal box resolved to `0`; percent edges resolve only on block-level boxes (the residual contexts still read the plain-pt computed edges). | CSS 2.1 §8.3/§8.4 |
| `W0026` | `Warning` | A grayscale PNG embedded a Gray `iCCP` profile without a parsable tone curve (`kTRC`); the samples were tagged with the bundled sRGB profile without TRC conversion. (Profiles with a parsable TRC are converted at decode and fire no diagnostic.) | PNG 1.2 §4.2.2.4 (`iCCP`) + ICC.1 `kTRC` + Issue 358 |
| `W0033` | `Warning` | A justified paragraph had no feasible Knuth–Plass line break at the advertised tolerance, so the line breaker left the optimal path: it re-ran with a bounded `\emergencystretch` (TeX's model, 3 em) or, for a genuinely unsettable paragraph, fell back to greedy first-fit. Either way every justified line's inter-word glue is then clamped into the engine's band (⅔× to 2× the natural space), so an affected line stops short of the measure instead of over-stretching. One diagnostic per affected paragraph, naming it by a short text excerpt. Pre-Issue-455 the swap was silent and the unbounded greedy path let word spaces reach 9× natural on ordinary Czech prose at an A5 book measure. | Knuth & Plass (1981) §3 + *The TeXbook* p. 107 + Issue 455 |
| `W0034` | `Warning` | A document with a baseline grid (`line-height-step`) carries an `@page :first` / `:left` / `:right` rule whose **top** margin differs from the bare `@page` by an amount that is not a whole number of grid steps. Honouring it verbatim would translate that page off the baseline ladder every other page sits on and break register with its facing page, so the engine sinks the page to the next whole step instead — never up into the declared top margin. Declare the differing top margin as a whole multiple of the step and the adjustment (and this diagnostic) disappear. One diagnostic per distinct requested shift, not per page. | CSS Paged Media 3 §3.4 (`@page` cascade) + CSS Rhythmic Sizing (`line-height-step`) + Issue 314 |
| `W0041` | `Warning` | A document that uses named pages (`@page <name>` with the `page` property) sets text past the box of one of its pages (a page smaller than the largest named page), and the part past the edge is cut off. The engine lays the document out once, at the size of the largest named page it uses, and then gives every page its own size, margins, bleed and marks; content that flows (text with no set width, a named box running over several pages) on a smaller page therefore breaks at the larger size. Give each named page content that fits it (a block sized to the page, as a business card side or a cover does), or keep pages that carry flowing text at one size. Only text counts: art, backgrounds and shadows past the edge are often meant to be clipped by the page, and text inside a clip or a transform is not checked. One diagnostic per page. | CSS Paged Media 3 §3.2–3.3 + GH #188 |
| `W0042` | `Warning` | An element's `filter: blur()` is drawn sharp in the PDF. PDF has no blur, so the engine paints a blurred element on its own, blurs it and places it as an image with a soft mask (2 px/pt, 1 px/pt for a large one); here it could not, because the build has no raster backend (the `raster-preview` feature) or the image (the element plus 3σ on every side) would pass the 4096 px per-axis cap even at 1 px/pt. The raster preview still blurs it. One diagnostic per element and page, capped per render with a `W0006` truncation summary. | CSS Filter Effects 1 §12.1 |

## Emit surface

Emitted by font loading, PDF serialisation, preflight. See
`crates/otisk/src/text` and `crates/otisk/src/pdf`.

| Code    | Severity  | Description                                                              | Spec pointer |
|---------|-----------|--------------------------------------------------------------------------|--------------|
| `W0004` | `Warning` | `@font-face` source could not be fetched or parsed; falls back to the bundled face. | CSS Fonts 4 §6.4 (font-face descriptor resolution) |
| `E0005` | `Error`   | Font has `OS/2.fsType=2` (Restricted License) and cannot be embedded.    | OpenType OS/2 §fsType |
| `W0021` | `Warning` | An SVG `<text>` element referenced a font family the engine's fontdb could not satisfy; usvg fell back. | CSS Fonts 4 §6.4 + Issue 252 |
| `W0028` | `Warning` | The font fallback chain was exhausted for a source codepoint — no face in the resolved chain (plus the bundled Latin/Hebrew/Arabic/CJK fallbacks) covers it — so the final PDF paints `.notdef` tofu (GID 0). One diagnostic per distinct `(codepoint, font)`, capped at 20 distinct pairs + an "and N more" summary; whitespace / control / default-ignorable codepoints are exempt. | CSS Fonts 4 §6.4 + Issue 59 / Issue 371 |
| `W0029` | `Warning` | An `@font-face` `url(...)` resolved to a TrueType / OpenType Collection (`ttcf`) with more than one face but the source carried no `#index` fragment, so face 0 was used. The render still succeeds; the warning names the collection's face count so the author can append a `url(...#N)` fragment to pick the intended face. One diagnostic per ambiguous source. | CSS Fonts 4 §4.3 (src descriptor) + Issue 375 |
| `W0031` | `Warning` | A blurred `box-shadow`'s rasterised bitmap (shadow rect plus the blur's 3σ reach on every side; for an inset shadow its padding box, at 2 px/pt, or 1 px/pt for one too large for that) would exceed the engine's defensive 4096 px per-axis cap; the shadow is not rasterised and not painted. The cap guards against hostile declarations (`box-shadow: 0 0 100000pt`) allocating gigabytes. One diagnostic per dropped shadow, capped per render with a `W0006` truncation summary. | CSS Backgrounds 3 §6.1 |
| `W0032` | `Warning` | The engine self-preflight ran at `PreflightLevel::Warn` and the emitted file broke at least one conformance rule of the requested target (PDF/X-4 or PDF/A-2b); the bytes are still returned. Exactly one diagnostic per render, naming the profile the rule table ran under and every failed rule id. `PreflightLevel::Fail` turns the same finding into a `RenderError::Preflight` instead. Pre-Issue-454 this was an unstructured `eprintln!`, invisible to WASM and server embeddings. | ISO 15930-7 §6 / ISO 19005-2 + Issue 104 / Issue 454 |
| `W0035` | `Warning` | A file in a directory handed to `EngineBuilder::with_font_dir` (the CLI's `--font-dir`, the server's `OTISK_FONT_DIR`) matched the accepted extensions but provisioned no family: it could not be read, its bytes are not a font this engine can parse, the face declares no `FAMILY` name record, or `OS/2.fsType` forbids embedding it. One diagnostic per skipped file, naming the path and the reason. Files that never matched the extension filter (`README.md`, `.DS_Store`) are not candidates and are silent; a directory the engine could make *nothing* of raises these **and** a `W0036` for the directory itself (a restricted-embedding face does not count towards `W0036` — it is a font the engine understood, and `E0005` still reports it on the road that uses it). Distinct from `W0004`, which reports the demand side (a family the document asked for) rather than the supply side (a file the author handed the engine). | CSS Fonts 4 §6.4 + GH #63 |
| `W0036` | `Warning` | A directory handed to `EngineBuilder::with_font_dir` (the CLI's `--font-dir`, the server's `OTISK_FONT_DIR`) held candidate font files and provisioned **no family at all** — every one of them was refused. One diagnostic per directory, naming the directory, how many candidates it held and the first few refusals (capped at `otisk::FONT_DIR_ERROR_PATH_CAP` paths plus an "and N more" tail), beside the per-file `W0035`s. It exists so a build log can tell *one file in thirty was bad* from *none of them worked* without counting warnings. A directory with no candidate files at all (empty, or images and stylesheets — the `--asset-dir` spelling) raises nothing: nothing was offered, so nothing was refused. Until v2.3.0 this case was a `RenderError::Font` at the builder call; it was downgraded to a diagnostic because promoting a silent fallback to a hard error is a `docs/versioning.md` §2 breaking trigger and the release is a minor. `--strict` still turns it into a failing build. | CSS Fonts 4 §6.4 + GH #63 |

## Display format

Each diagnostic's canonical text form is:

```text
[Wxxxx Sev] <localised message>
  help: <english-only spec pointer>
```

The code slug uses the severity-prefixed form from the tables above
(`E0005` for the Error-default code, `Wxxxx` for everything else) —
exactly what `DiagCode`'s `Display` implementation renders.

The `help:` line is omitted for codes whose
[`DiagCode::help`](../crates/otisk-diag/src/code.rs) returns `None`
(currently only `W0010 EmptyDocument`). The two-space indent on the
help line matches the rustc convention so existing CLI consumers and
IDE plugins don't have to special-case the engine's diagnostics.

Programmatic consumers should read the typed fields off the
[`Diagnostic`](../crates/otisk-diag/src/lib.rs) struct directly
rather than parsing the display form — the struct exposes `code`,
`severity`, `message`, `help`, `args` and an optional source `span`.

## Reporting channels (Issue 454)

`RenderResult::diagnostics` (and its raster twin
`RasterPreview::diagnostics`) is **the** reporting channel. Everything a
caller needs to know about a degraded render arrives there, localised,
with a stable code — nothing is written to the process's stderr by the
engine on the diagnostic path, so WASM and server embeddings see exactly
what the CLI sees.

The engine nonetheless retains a handful of **developer-facing
`eprintln!` buses** in leaf crates. Most are guarded by a process-global
`AtomicBool` / `OnceLock<BTreeSet<_>>` and so fire at most once per
process; the two marked *unguarded* below fire per occurrence. They are
*not* diagnostics and must not be relied on by any consumer:

| Site | Fires when |
|------|------------|
| `otisk-color/src/value.rs` (×2) | `Color::to_rgb_fallback` collapsed a `cmyk()` value with the naive inversion, or an unresolved `CurrentColor` leaked past the cascade. |
| `otisk-color/src/mix.rs` | `color-mix()` percentages do not sum to 100%; the mixer normalises. |
| `otisk-style/src/css/parse.rs` (×2) | A `cmyk()` component was clamped into `[0,1]`; a `font-variant-alternates` function parsed but emits no OpenType feature. |
| `otisk-layout/src/inline.rs` | An unrecognised `font-feature-settings` tag was forwarded to rustybuzz verbatim. |
| `otisk-pdf/src/pdf/content.rs` (×2) | `device-cmyk()` was declared under an sRGB OutputIntent; a `border-radius` box collapsed per-side border differences. |
| `otisk-pdf/src/pdf/emit.rs` (×3) | A PDF/X-4-forbidden annotation subtype was dropped (one-shot; unreachable today); a link annotation referenced an unknown `id` (**unguarded** — one line per broken `href="#…"`); `svg2pdf::to_chunk` failed for an already-decoded SVG (**unguarded** — one line per failed image; a regression signal, not an authoring one). |
| `otisk-page/src/assemble.rs` | Footnote-area reservation did not settle. `#[cfg(debug_assertions)]` only. |

They stay because every one of them sits in a **pure leaf function with
no diagnostics sink in scope** — `Color::to_rgb_fallback(&self) -> Rgb`,
a `cssparser` value-parser closure returning `Result<CssValue,
ParseError>`, the shaper's feature-tag mapper, the content-stream
writer. Converting them means either threading a `&mut Vec<Diagnostic>`
through the CSS value parser, the shaper and the PDF writer (a
cross-crate signature refactor touching six crates), or introducing a
thread-local warning bus — a new piece of global state, which is worse
than what it replaces. Both are their own issue.

The two that *were* reachable have been converted: `@color-profile`
load failures became `W0030` in Issue 414, and the
`PreflightLevel::Warn` finding became `W0032` in Issue 454. The rule for
new code is simple — **if a `&mut Vec<Diagnostic>` is in scope, or can
be reached by returning a typed carrier to the pipeline (the
`ColorProfileLoadFailure` / `ImageBuildError` shape), emit a
`Diagnostic`; never `eprintln!`.**

## Adding a new code

See the rustdoc on [`otisk::DiagCode`](../crates/otisk-diag/src/code.rs)
for the checklist (pick the next free numeric slot, add the variant and
its row to the code table, add the FTL entries, append a row here).

# Changelog

All notable changes to otisk are documented here. The format follows
[Keep a Changelog 1.1.0](https://keepachangelog.com/en/1.1.0/);
versioning follows [Semantic Versioning 2.0.0](https://semver.org/spec/v2.0.0.html)
(see [`docs/versioning.md`](./docs/versioning.md)).

All crates share a single version line; every release entry below
applies to all of them unless stated otherwise.

**Entries up to 3.6.0 describe releases made in a private repository**,
before otisk was published. The issue and pull request numbers, commit
hashes, phases and design documents they cite (`SPECIFICATION.md`,
`DEVIATIONS`, `docs/phaseN-report.md`) belong to that repository and
cannot be looked up in this one. Older entries also use the crates' old
names: `engine` is today's `otisk`, `engine-wasm` is `otisk-wasm`, and
the `gpx` binary is `otisk`.

Companion documents:

- [`docs/versioning.md`](./docs/versioning.md) — the policy that
  decides when a change is breaking and how it is signalled.
- [`docs/migration.md`](./docs/migration.md) — per-release upgrade
  guidance with old → new code diffs.
- [`docs/api-reference.md`](./docs/api-reference.md) — long-form
  reference for the post-v1.0 surface.
- [`crates/otisk/tests/public_api.snapshot`](./crates/otisk/tests/public_api.snapshot)
  — the committed public-surface enumeration; the diff against
  any prior snapshot is the canonical machine-readable view of
  what changed.

Each entry lists, in order: `Breaking`, `Added`, `Changed`,
`Deprecated`, `Removed`, `Fixed`, `Security`. Sections are
omitted when empty.

**`## [Unreleased]` is for HTTP-surface breaks, and is otherwise
empty.** Release notes are cut at release time, in their own commit;
landing a change does not require touching this file. The one
exception is a break to `otisk-server`'s HTTP surface. That surface is
not under SemVer but under the weaker, stated policy in
[`docs/versioning.md`](./docs/versioning.md) §1.5, whose clause 2 is
what makes this file the **contract** rather than a courtesy: a break
that is not listed here is a defect in the release. So a change that
moves `otisk_server::HTTP_SURFACE_REVISION` past the revision the last
release shipped adds a `### Breaking` bullet under `## [Unreleased]`
**in the same commit**, naming the old and the new behaviour — while
the author still knows why they bumped. The pairing is gate-enforced
by `crates/otisk-server/tests/http_surface.rs` (§1.5.5); nothing else
obliges an entry, and a change that does not move the revision needs
no edit here at all. The release cut folds any such bullet into the
version entry, empties `## [Unreleased]`, and moves this marker:

    released-http-surface-revision: 3

The value is the revision the last release served, or `none` while **no
released build reports `http_surface_revision` at all** — every build
before Issue 472 — which a consumer reads as *surface unknown*, not as
revision 0 (§1.5.3). It read `none` until v2.0.0, the first release to
carry the field; carrying it is an addition under §1.5.2, so that
release owed no `### Breaking` entry for it. v2.1.0 is the first release
to *break* the surface, and moved it to 2. A release cut sets the
marker to the revision it ships.

---

## [Unreleased]

## [3.8.1] - 2027-01-01

Photos saved as CMYK JPEGs have the right colours. Other images come out as
before.

**A patch.** Against `v3.8.0`,
[`crates/otisk/tests/public_api.snapshot`](./crates/otisk/tests/public_api.snapshot)
gains only the `#[doc(hidden)]` module `otisk_box_tree::cmyk_jpeg`, which the
engine uses itself. `otisk-server`'s HTTP surface does not change, so
`http_surface_revision` stays **3**.

**If you worked around the old colours**, by inverting a photo or saving it in
another way, go back to the original file, or it will come out wrong now. The
bytes of a PDF with a corrected photo change, so a stored hash of it no longer
matches.

### Fixed

- **CMYK and YCCK JPEGs have their colours**, as an `<img>` and as an
  `<image>` in an SVG, in a PDF and in an image of a page. What was wrong
  depended on the file and on where it was:

  | | with an `Adobe` segment | without one |
  |---|---|---|
  | `<img>` in a PDF | a negative | right, as now |
  | `<img>` in an image of a page | right, as now | a negative |
  | in an SVG, in a PDF | unrelated colours | unrelated colours |
  | in an SVG, in an image of a page | wrong, a YCCK file only in its last quarter | wrong |

  Adobe applications store ink inverted and mark the file with that segment;
  otisk now goes by it. The PDF still carries the JPEG as it is, so its ink
  values are kept. In an SVG the photo is tagged as an `<img>` is: with its
  own CMYK profile, or with Coated FOGRA39.

  An image of a page shows such a photo without its profile, as before, so it
  differs a little in tone from the PDF.
- **`@otisk/preview/slim`** asks for the FOGRA39 file also when a PDF has a
  CMYK photo without a profile inside an SVG.

Measured in MuPDF, Ghostscript and poppler; **not checked in Acrobat or on a
press**.

## [3.8.0] - 2026-12-29

A smaller download for the browser. `@otisk/preview/slim` is the same engine
without the fonts, hyphenation patterns and colour profile that most
documents do not need, and `@otisk/preview` itself is a little smaller and
makes PDFs faster. What a document looks like does not change.

**A minor.** Against `v3.7.0`,
[`crates/otisk/tests/public_api.snapshot`](./crates/otisk/tests/public_api.snapshot)
gains only additions: the module `otisk::asset::data`,
`IccProfile::bytes_or_empty`, `FontFace::shape`, the provided trait method
`FontProvider::passes_over`, and in `otisk-wasm` `supplyData` and
`dataFileNames`, which only a build with the new feature `external-data` has.
Nothing is deprecated, removed or renamed
([`docs/migration.md`](./docs/migration.md) §17). `otisk-server`'s HTTP
surface does not change, so `http_surface_revision` stays **3**.

### Added

- **`@otisk/preview/slim`**, a second entry of the npm package. Its module is
  2.42 MB (gzip) instead of 4.07 MB, and the package carries the files it
  leaves out in `data/`. A render that needs one it was not given throws a
  `MissingDataError` that names it, and never draws something else.
  `withData(load, render)` gets the files through a loader you write and
  renders again; the package makes no request of its own. With its two fonts,
  `examples/invoice` downloads 2.89 MB. The
  [package README](./crates/otisk-wasm/npm/README.md) shows it with a bundler
  and on your own server.

  **The first render costs more**, once per page or worker, because the
  engine lays the document out to find out what it needs. Until the first PDF
  is done, without the time to load the files (Node 26, median of 9):

  | document | `@otisk/preview` | `@otisk/preview/slim` |
  |---|---|---|
  | `examples/invoice` | 14 ms | 22 ms |
  | `examples/book` | 89 ms | 113 ms |
  | `examples/czech-book` | 112 ms | 179 ms |

  Later renders take the same time in both. Handing over a file you know you
  will need with `supplyData` before the first render saves the extra round.

  **Not tried in Firefox and Safari**: the slim entry has run in Chrome and
  in Node.
- **The Cargo feature `external-data`** of `otisk-wasm` and `otisk` makes such
  a build. It has no effect outside wasm32.

### Changed

- **`@otisk/preview` is smaller**: 4.07 MB instead of 4.20 MB (gzip), 3.14 MB
  instead of 3.25 MB (brotli). The module on disk grows from 9.2 to 9.5 MB,
  because it is now optimised for how well it compresses. The unpacked npm
  package grows by about 10 MB, for the second module and the data files.
- **PDFs are faster**, most of all short ones. The engine shapes text with
  plans it keeps, hashes each font once per process and no longer copies the
  colour profiles for every render. In wasm (Node 26, median of 60):

  | document | PDF | first page preview |
  |---|---|---|
  | two lines of text | 2.6 to 1.4 ms | no change |
  | `examples/invoice` | 11.5 to 9.0 ms | 16.2 to 16.0 ms |
  | `examples/book` | 39.8 to 37.7 ms | 33.3 to 32.0 ms |
  | `examples/czech-book` | 106.4 to 101.0 ms | 84.2 to 80.5 ms |

  The CLI and the server run the same code; their gain was not measured.

## [3.7.0] - 2026-12-29

The first public release: otisk is open source under Apache-2.0. Lines stay
inside their box, the side margins of inline elements take their room, and
Czech is hyphenated by new patterns. A deeply nested document renders on any
thread, and CSS and SVGs that nest without end are refused or left out.

**Text can break differently in this release**, in Czech above all. Compare
your documents before you switch; [`docs/migration.md`](./docs/migration.md)
§16 says which ones.

**A minor, with formally breaking changes.** They are listed under
`Breaking`. They touch the engine's internal types and CSS far beyond what
people write by hand, and ship in a minor under the exception in
[`docs/versioning.md`](./docs/versioning.md) §2.3. Against `v3.6.0`,
[`crates/otisk/tests/public_api.snapshot`](./crates/otisk/tests/public_api.snapshot)
removes nothing outside the doc-hidden items. It gains the module
`otisk_style::css::nesting`, the fields
`Stylesheet.{nests_too_deep, selector_too_long}`, `SvgError::TooDeep` and
`From<usvg::Error> for SvgError`,
`EngineInlineMeasurer::{with_deadline, timed_out}`, the provided trait method
`InlineMeasurer::out_of_time`, `LayoutDeadline`, and the type
`InlineBlockFragments`. It does not show that the type of
`InlineLayout.inline_block_fragments` changed, because it records the names
of fields and not their types.

**`http_surface_revision` moves from 2 to 3**, because `otisk-server` refuses
some stylesheets that it used to render (below). Its routes, fields and error
codes do not change. A client that compares the revision at startup needs the
new number.

### Breaking

- **CSS that nests more than 64 levels is refused**, on the server, in the
  CLI, the library and `@otisk/preview`. The levels are those of
  parentheses (`:is()`, `calc()`) or of at-rule blocks, in a stylesheet or a
  `style` attribute. Before, there was no limit. Now the render ends in
  `RenderError::ResourceLimit`; the server answers `500 engine_error` with
  "resource limit exceeded: CSS nesting depth …".
- **A selector with more than 256 combinators is refused** in the same way,
  with "resource limit exceeded: a CSS selector …".
- **Rust: the values of `InlineLayout.inline_block_fragments` are shared**:
  `BTreeMap<BoxId, InlineBlockFragment>` →
  `BTreeMap<BoxId, Arc<InlineBlockFragment>>`, named `InlineBlockFragments`.
  Code that builds the map or takes a fragment out of it needs a change; code
  that only reads one through a reference mostly compiles as it is.
- **Rust: `Stylesheet` has two new fields**, `nests_too_deep` and
  `selector_too_long`. Code that builds it with a struct literal needs them,
  or `..Default::default()`.
- **Rust: the `usvg` types in `otisk::svg` come from another package**:
  `usvg::Tree` and `usvg::Options` of the published `usvg` 0.47 → the same
  types of `otisk-usvg`, the copy in this repository. This concerns
  `SvgDocument.tree`, `build_options` and `build_options_with_resolver`. Code
  that passes them types of the published crate, or takes theirs as such, no
  longer compiles.

[`docs/migration.md`](./docs/migration.md) §16.2 and §16.3 say what to do.

### Changed

- **The licence is Apache-2.0** for the whole project. The bundled fonts,
  colour profiles, hyphenation patterns and libraries keep their own
  licences, listed in
  [`THIRD-PARTY-NOTICES.md`](./THIRD-PARTY-NOTICES.md).
- **The images have a new address**: `ghcr.io/contember/otisk` (the CLI) and
  `ghcr.io/contember/otisk-server`. The standalone Linux binaries are on this
  repository's releases page. The npm package is still `@otisk/preview`.
- **Czech hyphenation** uses the patterns of
  [hyph-cs](https://github.com/contember/hyph-cs) (CC BY 4.0). Words get
  other break points than before, so Czech paragraphs can break differently.
- **The horizontal margins of inline elements take their room**, those of a
  `<span>` and of an `inline-block` alike. They used to be ignored. They keep
  their side in right-to-left text, table columns count them in, and in
  vertical text the left and right margins take no room along the line.
- **An unjustified line is never wider than its box.** Left, right and
  centred text could hang over the edge by the amount a justified line would
  have shrunk its spaces. Such a line now breaks earlier.
- **`W0033` reports only justified paragraphs**, as documented. A build with
  `--strict` no longer fails on it for left, right or centred text.
- **Absolutely positioned artwork that is divided between pages** (in a
  container over several pages, when it does not fit one page with its
  bleed) loses no part: it opens every page it reaches, a line of text that
  the page edge would cut starts the next page, and `overflow: hidden` and
  `clip-path` follow it there. In a table cell, content that starts below
  the page of the cell goes on to the next page. Artwork that is kept whole
  now has its links, bookmarks, named strings, footnotes and layout report
  on the same page as its paint.
- **usvg and resvg 0.47.0 are part of the repository**, as `otisk-usvg` and
  `otisk-resvg`. usvg carries the limits below, resvg is unchanged. The
  copies also reach projects that use the engine as a dependency.

**Output changes.** In the repository's visual corpus the line width fixes
alone changed 86 pages of 82 fixtures, none of which changed its number of
pages. Your documents can: a line that breaks earlier may push the last one
to a new page.

### Fixed

- **A deeply nested document renders on any thread**, up to the documented
  1024 levels: to PDF, to an image and in the layout report. It used to need
  a thread with a large stack. In `@otisk/preview` the limit stays at 128.
- **Nested `inline-block`s take reasonable time**, and `max_render_seconds`
  is now also checked inside layout.
- **An SVG that nests too deep, or refers to itself in a loop, is left out**
  with the warning `W0020`, and the rest of the page renders. The limits are
  64 levels, counting what elements refer to and the SVG images inside, the
  work of about a million plain elements, 256 combinators in a selector, and
  64 MiB for an unpacked gzipped SVG. SVG images inside one another render
  faster.
- **Widths of boxes sized to their content.** An `inline-block` counts with
  its whole box (`min-width`, `width`, padding), also when it holds only an
  image or an SVG. A percentage width or `text-indent` no longer stretches
  such a box over its whole container.
- No empty line after a last word that is wider than its box. Table cells and
  rows with one were a line too tall.
- The last line of a justified paragraph, and a justified line before a
  `<br>`, no longer run past the edge.
- The space a line starts with takes no room on it.
- The background of an inline element is painted under the images and SVGs in
  it, not over them.
- A float around an `inline-block` with margins paints at its own width.

### Security

- **An SVG reads no files by itself.** Images it links to come only from the
  asset resolver; without one they are left out.
- **SVG gradient styles that the engine rewrites are always escaped.**
- **CSS and SVGs have limits on nesting and size**, listed above.
- **The default limits are not enough for untrusted input**, and the
  documentation now says so. They do not bound memory, and
  `max_render_seconds` does not interrupt an SVG while it is converted.
  Render the documents of strangers in a process of their own, with memory
  and time limits from outside.

[`SECURITY.md`](./SECURITY.md) says how to report a vulnerability.

### Known limitations

- The new Czech patterns break `doopravdy` as `doo-p-ravdy`. Setting
  `hyphens: manual` on the word turns the patterns off for it.
- Grids nested in one another many times are still slow to lay out.
  `max_render_seconds` applies to them, except in `@otisk/preview`, which has
  no clock.

## [3.6.0] - 2026-11-30

Shadows, blur and opacity as a browser draws them, in print and in the
preview. `opacity` now fades an element as one piece, a transparency group
(#218); `box-shadow` is one Gaussian shadow in the PDF and the raster
preview alike, with its colour's alpha, `inset`, spread and rounded corners
(#219); and `filter: blur()`, parsed and ignored until now, is drawn (#220).
A hyphenated paragraph no longer ends on a lone word fragment (#223).

**A minor, with formally breaking additions.** Against `v3.5.0`,
[`crates/otisk/tests/public_api.snapshot`](./crates/otisk/tests/public_api.snapshot)
gains only additions: the module `otisk_layout::blur` (the shared Gaussian
and shadow plane), `ShadowClip` and the fields `ShadowFragment.{inset, clip}`,
`BoxShadow.inset`, `BoxShadowValue.inset`, `BlendGroup.{alpha, blur_sigma}`,
`BlendGroupStream.alpha`, the shadow helpers in `otisk_pdf::pdf::shadow`
(`shadow_shape`, `shadow_bitmap_rect`, `shadow_density`, `encode_rgba_image`,
`SHADOW_DENSITY`, `SHADOW_DENSITY_LARGE`), `filter_image_name`,
`DiagCode::FilterBlurNotRasterised`, and behind `raster-preview`
`raster::RasterGroup`, `raster::render_blur_group` and
`MAX_GROUP_LAYER_BYTES`. The new fields on structs with all-`pub` fields
break code that builds them with a struct literal, so under
[`docs/versioning.md`](./docs/versioning.md) §2 this is breaking; as in 3.4.0
and 3.5.0 it ships in a minor. Nothing is deprecated, removed or renamed
([`docs/migration.md`](./docs/migration.md) §15). `otisk-server`'s HTTP
surface does not change, so `http_surface_revision` stays **2**; its renders
change as the engine's output does, and a response may carry the new
`W0042`.

### Added

- **`filter: blur(<length>)`** (CSS Filter Effects 1 §12.1, #220). The
  element's composited content, children included, is blurred by a Gaussian
  with σ = the length; several `blur()`s add up as σ = √(Σσ²). The preview
  blurs the element's layer; PDF cannot blur, so the element is rasterised
  (2 px/pt, 1 px/pt when larger than 4096 px) and placed as an image with a
  soft mask, its text then not selectable. That needs the `raster-preview`
  feature, which `otisk-cli` now builds with (the server already did); a
  build without it, or an element too large, draws the blur sharp and
  reports **`W0042 filter-blur-not-rasterised`**.
- **`box-shadow: inset`** and a `transparent` shadow colour, also inside
  `color-mix()` (#219).

### Changed

- **`opacity` is a transparency group** (CSS Color 4 §3.2, #218). The
  element is composited first and then faded, so its children no longer show
  through each other or its background, nested `opacity` multiplies, and an
  `rgba()` fill inside it takes both alphas. A `mix-blend-mode`, masked or
  semi-transparent element over a page break gets its group on every page.
- **`box-shadow`** (CSS Backgrounds 3 §7.1, #219) is one Gaussian
  (σ = blur / 2, reaching 3σ) in both backends, from
  `otisk_layout::blur`. The preview's shadow no longer ends at a hard edge
  and follows rounded corners; the PDF's takes the colour's alpha (an
  `rgba(0,0,0,.35)` shadow printed about three times too dark) and the
  enclosing `opacity`. An outer shadow is cut out of the border box, so it no
  longer shows through a translucent background. A blurred shadow's image is
  2 px/pt (1 px/pt over 4096 px), and shadow lengths are held to ±10 000 pt.

**Output changes.** Every document with `opacity` below 1 where the element's
content overlaps, with a blurred `box-shadow`, or with `filter: blur()`
prints and previews differently; documents with none of them are
byte-identical. Visual fixtures against Chrome: `box_shadow_css` SSIM 0.980,
`filter_blur` 0.980, `opacity_group_overlap` 0.982 → 0.989.

### Fixed

- 3.5.0's known limitation: `opacity` applied to each painted part instead of
  the element as a whole (#218).
- Table cells painted in the group the walk ended in, not their element's
  (#218).
- **No lone word fragment at a paragraph's end** (#223). A paragraph no
  longer ends on a line holding only the short tail of a hyphenated word
  (`situ- / ace.`): a hyphen break in the last word whose tail is narrower
  than 24 pt (the runt threshold) is not taken, in every hyphenating
  language and for `&shy;`. Paragraphs that ended that way break
  differently.

### Known limitations

- The other filter functions (`brightness()`, `drop-shadow()`,
  `grayscale()`, …) and `backdrop-filter` are parsed and not drawn.
- A build without `raster-preview` (the `otisk` library's and `otisk-wasm`'s
  default features) draws `filter: blur()` sharp in the PDF, with `W0042`.
  The published `@otisk/preview`, the CLI and the server are built with it,
  so their PDFs blur.
- On a page with a `writing-mode` subtree, groups are not emitted: a blur
  there is sharp, without `W0042`.
- A comma-separated list of `box-shadow`s is still dropped.

## [3.5.0] - 2026-11-28

CSS transforms in print and in the browser preview, `text-box-trim`, and a
preview on a transparent background. A `transform` now turns the element's
whole subtree in the PDF, not only its own background, border and text, and
the raster preview (`@otisk/preview`) draws transforms, group opacity, blend
modes, and clips and masks under a transform the way the PDF does (#217). A
rotated photo in a cropping frame can be plain CSS again. `text-box: trim-both
cap alphabetic` trims a heading to its cap height and baseline, an `<svg>`
maps its `viewBox` into the box layout gives it, and `@otisk/preview` renders
straight RGBA with real alpha in one pass (#216).

**A minor, with one formally breaking addition.** Against `v3.4.0`,
[`crates/otisk/tests/public_api.snapshot`](./crates/otisk/tests/public_api.snapshot)
gains only additions: the `text-box` types
(`TextBoxTrimValue`, `TextBoxOverEdge`, `TextBoxUnderEdge`, `TextBoxEdgeValue`),
the variants `Property::TextBox`, `Property::TextBoxTrim` and
`Property::TextBoxEdge`, the fields `ComputedStyle.text_box_trim` and
`ComputedStyle.text_box_edge`, `FontFace::cap_height_pt`,
`otisk_svg::fit_root_to_view_box`, `otisk_svg::viewport_draw_rect`,
`SvgViewport::draw_rect_in`, and behind `raster-preview` `raster::Backdrop`,
`raster::render_page_on`, `EngineBuilder::with_raster_backdrop` and
`OtiskEngine.setTransparentBackground`. `Property` is not
`#[non_exhaustive]` and every field of `ComputedStyle` is `pub`, so under
[`docs/versioning.md`](./docs/versioning.md) §2 the new variants and fields
are breaking for code that matches `Property` exhaustively or builds a
`ComputedStyle` with a struct literal; as in 3.4.0 they ship in a minor.
Nothing is deprecated, removed or renamed
([`docs/migration.md`](./docs/migration.md) §14). `otisk-server`'s HTTP
surface does not change, so `http_surface_revision` stays **2**.

### Added

- **`text-box-trim`, `text-box-edge` and the `text-box` shorthand** (CSS
  Inline 3 §5, #216). The first line's half-leading and ascent trim down to
  the cap height (or x-height, or ascent) and the last line's down to the
  baseline (or descent); the box gets shorter and the lines move with it, so
  the layout report, the PDF and the raster preview see the same geometry.
  A block's trim reaches its first and last line through block children,
  unless a child in between has its own padding or border; it stays out of
  inline-blocks.
- **A transparent raster preview** (#216). `EngineBuilder::with_raster_backdrop(Backdrop::Transparent)`
  and `OtiskEngine.setTransparentBackground(true)` skip the white page and
  return straight RGBA with real alpha, so a host no longer renders once on
  black and once on white. The default (`Paper`) is unchanged, byte for byte.

### Changed

**An `<svg>` with `meet` and other proportions than its `viewBox`** (#216)
is letterboxed to the viewBox: content it draws outside the viewBox no
longer shows.

**Output changes (PDF, #217).** Of the 418 visual fixtures and examples in the
repository, rendered with 3.4 and with #217, the two that use
`skewX()` and `matrix()` differ in what they show, and three with
`mix-blend-mode` and text (`brand_brochure`, `mix_blend_mode`, and the
brand-brochure example with its `web-ui` preset) differ only in their
groups' `/BBox` numbers; they render pixel-identical in print. The raster
preview of `mix_blend_mode` moves by two edge pixels. Three fixes below also change documents
without any `transform`:

- A blend or mask group's `/BBox` covers its text: a glyph's box was
  measured upward from the line box's top, while the glyph hangs below it,
  so text at the edge of a group could lose its lower part.

- An `overflow: hidden` box whose last child has `opacity` printed its
  other children at that opacity too (the `OpacityBegin` landed one
  fragment early). It now starts at the child.
- A page with an `overflow: hidden` box (or another clip or opacity) and a
  `mix-blend-mode` or CSS-masked element could lose everything painted
  after the clip, because the clip's markers shifted every later
  fragment into the wrong blend group. Every envelope now keeps the
  fragment-to-group list in step.

Where an element has a `transform`, the output moves to what CSS and
browsers do:

- The transform applies to the element's descendants too (CSS Transforms 1
  §6). For example, a frame
  `<div style="transform: rotate(-15deg); overflow: hidden; width: 180pt;
  height: 120pt"><img src="photo.jpg" style="width: 300pt"></div>` used to
  print its background rotated but the photo upright, cropped by an
  upright rectangle; the photo and its crop now turn with the frame. The
  same holds for child blocks, `clip-path`, `opacity`, masks and blend modes
  inside a transformed element, including content that continues onto a
  later page (each page turns it about the origin placed on that page),
  content moved back inside an `overflow: hidden` frame from below its
  edge, and the group box of a `mix-blend-mode` element whose children
  are moved. Table cells are the exception: they are
  painted after the rest of the page, outside the envelope, so a table
  inside a transformed element keeps upright cells over its turned
  background, in print and in the preview, as before.
- A transform list composes in CSS order (the last function acts first).
  `transform: translate(-50%, -50%) rotate(45deg)` and the individual
  `translate` / `rotate` / `scale` properties together land where browsers
  put them; before, the translation was rotated (or scaled) as well.
- `skew()`, `skewX()` and `skewY()` are applied (they were parsed and
  ignored).
- `matrix(a, b, c, d, e, f)` is read as CSS defines it, in y-down space with
  `e` / `f` in CSS pixels; it was mirrored vertically and `e` / `f` were
  taken as points. `TransformFunction::Matrix` documents the same reading
  for a host that builds one.
- A `linear-`, `radial-` or `conic-gradient()` background and a repeating
  `background-image` turn with a transformed box (their PDF patterns stayed
  aligned to the page).

### Fixed

- **An `<svg>`'s `viewBox` maps into its laid-out box** (#214, #216). An
  inline `<svg>` sized by layout (`height="100%"` in a flex item, `width`
  without `height`, a CSS size over the attributes) was decoded at the size
  its attributes alone gave and then stretched onto the box, so a
  `preserveAspectRatio="… slice"` crop stretched instead of covering and a
  `meet` graphic distorted. PDF and preview place it the same way.
- The raster preview (#217) applies `TransformBegin` (any 2D affine, nested, with
  `transform-origin`) to everything it paints: rects, rounded fills, borders,
  text, images and SVGs (decoded at the size they cover, at most twice the
  page's longer side), tiled backgrounds,
  gradients and shadows; clips under a transform clip to the transformed
  shape. `clip-path: polygon()` clips to the polygon, not its bounding box.
- The raster preview applies `opacity` and `rgba()` alpha as the PDF does,
  and paints `mix-blend-mode` and CSS-masked elements as isolated groups
  composited with their blend mode and mask, the mask placed by the
  transform in force. `docs/raster-preview.md` describes the model; its
  "documented degradations" no longer list transforms, opacity, blend modes,
  masks under a transform or polygon clips. An untransformed page
  rasterises as fast as before; the wasm bundle grows by 6.7 KB gzip.
- `crates/otisk/tests/raster_transform_parity.rs` renders the fixtures in
  `tests/fixtures/raster_transform/` through the preview and through pdfium
  and compares each colour's envelope, centroid and area: every envelope
  agrees within 2 px and every centroid within 1.2 px at 144 dpi.

### Known limitations

- `opacity` applies to each part an element paints rather than to the
  element as a whole, so where its own content overlaps (a child over the
  element's background) the parts show through each other; a browser
  flattens the element first. Print and preview agree.
- Table cells inside a transformed element stay upright (see Output changes).
- `text-box-edge` does not know the ideographic edges yet (they parse as
  `text`), inline boxes are not trimmed, and a flex or grid container does
  not pass its trim to its items.

## [3.4.0] - 2026-11-19

Highlight strips behind every line of a text, and a lighter, steadier browser
preview. An inline span with `box-decoration-break: clone` now gets its
padding and rounded corners on every line, and the new
`-gs-inline-decoration-layer: block` paints all the strips of a block under
its text, so the strips over a photo in a social post merge into one shape.
`@otisk/preview` answers the layout report itself, no longer grows with every
render, and is 795 KB (gzip) smaller. A line that straddles a page break
moves to the next page instead of running past the bottom.

**A minor, with one formally breaking addition.** Against `v3.3.0`,
[`crates/otisk/tests/public_api.snapshot`](./crates/otisk/tests/public_api.snapshot)
gains `otisk_style::css::property::InlineDecorationLayerValue` (`Line`,
`Block`), the variant `Property::InlineDecorationLayer` and the field
`ComputedStyle.inline_decoration_layer`, and behind `bindgen` the free
function `layout_report` (`layoutReport`) and the method
`OtiskEngine::layout_report` (`layoutReport`). `Property` is not
`#[non_exhaustive]` and every field of `ComputedStyle` is `pub`, so under
[`docs/versioning.md`](./docs/versioning.md) §2 the new variant and field
are breaking for code that matches `Property` exhaustively or builds a
`ComputedStyle` with a struct literal. As with `Property::GapShorthand` in
2.5.4, they ship in a minor. Nothing is deprecated, removed or renamed
([`docs/migration.md`](./docs/migration.md) §13). `otisk-server`'s HTTP
surface does not change, so `http_surface_revision` stays **2**.

**Output changes.** A document without a decorated inline element (an inline
box with a background or a visible border) and without a line that straddles
a page break renders as in 3.3. All 105 templates of five production template
packages render pixel-identical on 3.3.0 and 3.4.0 (compared on #212's
branch, which carries every change below). Where a document has
one of those, the output moves towards CSS:

- `border-radius` on an inline span is drawn (it was always square). Under
  `slice` (the initial value) only the span's own ends are rounded; under
  `clone` every line's fragment is.
- A padded span's box reaches its last glyph (it stopped one glyph short).
- Strips follow `text-align: center | right`, hanging punctuation and bidi
  reordering (they stayed at the pre-alignment position).
- A break hyphen inside a decorated span lies inside its strip.
- Shrink-to-fit boxes (auto table columns, floats, inline-blocks, flex items
  sized by content) are wider by a decorated span's horizontal padding at a
  line edge, because min/max-content now count the span's box.
- An outer span that starts or ends at the same glyph as a padded inner span
  wraps the inner padding.
- Right-to-left `slice` spans put their strips on the right words, in the
  right glyph order.
- A line that runs past the bottom of a page moves to the next page, with
  everything after it, and the boxes around a split block grow to hold the
  moved lines (#191).

### Added

- **Per-line highlight strips** (#212). `box-decoration-break: clone` on an
  inline span repeats its horizontal padding on every line: the line breaker
  (Knuth–Plass, greedy and `text-wrap: balance | pretty`) reserves it at
  every break inside the span, the glyphs after a break start past it, and
  alignment and intrinsic widths count it. `border-radius` on an inline span
  is drawn, on every fragment under `clone` and on the span's own ends under
  `slice`. The new inherited otisk extension
  `-gs-inline-decoration-layer: line | block` (initial `line`) chooses
  between CSS's line-by-line painting, where a strip reaching up into the
  line above covers its descenders, and `block`, which paints every
  inline-span decoration of the block before any of its text (main flow and
  table cells).
- **The layout report in `@otisk/preview`** (#174, #202).
  `layout_report(html, css, ids, marginMm?, assets?)` and
  `OtiskEngine#layoutReport(html, css, ids, assets?)` return the same
  `otisk.layout/1` JSON `otisk-server` answers for `format: "layout"`,
  without the `inputSha256` digest, so a browser can check where elements
  land without a server. More than 512 ids or 200 000 reported lines throws.

### Changed

- **The wasm build refuses DOM nesting deeper than 128 levels** (#205, #207).
  The browser's native stack, which the module cannot size, ran out at about
  190 nested inline-blocks and left the instance broken for every later
  call. A deeper document now gets the engine's own
  `resource limit exceeded: DOM nesting depth N exceeds the 128 limit` and
  the instance keeps working. Native builds (`otisk-server`, CLI) keep 1024.
  Real documents are far from it: #207 measured every template of those
  template packages, compiled in preview and export mode, and the deepest
  nests 20 levels (median 6 to 8). The module's own stack is 4 MiB (3 MiB
  more initial memory, written only when a render recurses that deep).
- **`@otisk/preview` is 795 KB (gzip) smaller** (#206): 4.13 MB instead of
  4.92 MB. The bundled ICC profiles were embedded twice; no output changes.

### Fixed

- **Memory stays flat across renders** (#187, #207). Every render kept a
  copy of every font it parsed (2 to 4.6 MB per render in `@otisk/preview`,
  until wasm hit its 4 GB ceiling and trapped; `otisk-server` leaked the same
  way on the native heap). The bundled fonts are now parsed once per
  process, which also makes a render faster (a business card's first page
  rasters in 3.3 ms instead of 7.8 ms). Outputs are byte-identical.
- **A line that straddles a page break moves to the next page** (#191,
  #200). The break fell at the first line whose top was past the page, so a
  line that started on the page and ran past its bottom stayed there and
  pushed everything after it down; on long documents baselines ended up
  below the page edge and were cut off. A line box is now monolithic, every
  page break of a long block is split, and split boxes (with their
  background, border and `overflow: hidden` clip) grow to hold the moved
  lines. A `break-after: avoid` heading follows a paragraph the orphans rule
  moves whole.
- **Inline span boxes** (#212): a padded span's box stopped one glyph short,
  and strips ignored `text-align`, hanging punctuation and bidi reordering.
  See Output changes above.

### Known limitations

- Right-to-left text with `box-decoration-break: clone` and horizontal
  padding reserves the padding on the wrong visual side, so a strip can run
  past the paragraph edge on one line and leave a gap on another.
  Left-to-right text is unaffected.
- Deeply nested CSS (`:is()` or `calc()` nested several hundred levels) can
  still run `@otisk/preview` out of stack (#210).

## [3.3.0] - 2026-11-12

Every page as an image in one render, and a report of where the layout put
named elements. `POST /render` with `options.pages` lays a document out once
and answers one PNG or JPEG per page, so a six-slide social carousel is one
request; `format: "layout"` answers the boxes, lines and overflow of the
elements a caller names, so a template check can measure instead of guess.
The server also no longer aborts on deeply nested documents.

**A minor.** Against `v3.2.0`,
[`crates/otisk/tests/public_api.snapshot`](./crates/otisk/tests/public_api.snapshot)
gains only additions: the `otisk::layout_report` module (`LayoutQuery`,
`LayoutReport`, `ElementLayout`, `ElementStatus`, `ReportPage`),
`Engine::layout_report` and `Engine::layout_report_with_failure_diagnostics`,
the `RenderError::LayoutReportTooLarge` variant (`RenderError` is
`#[non_exhaustive]`), the `otisk_page::layout_probe` types, and behind
`raster-preview` `RasterDocument` with
`Engine::raster_document_with_failure_diagnostics`. Nothing is deprecated,
removed or renamed ([`docs/migration.md`](./docs/migration.md) §12).
`otisk-server`'s HTTP surface only grows (new options, response shapes and
error codes), so `http_surface_revision` stays **2**.

**Output changes:** a PDF renders byte for byte as in 3.2. Every PNG and
JPEG `otisk-server` answers now embeds the sRGB ICC profile (3 KB); the
pixels are unchanged.

### Added

- **Layout report** (#174, #190, #192). `Engine::layout_report` and
  `LayoutReport::to_json` (`otisk.layout/1`): for caller-named element ids,
  each element's box on every page it spans, its lines with their
  baselines, how far its content overflows and whether something is
  clipped, with an explicit status for an id that is missing or not placed.
  `POST /render` and `POST /render/jobs` answer it for `format: "layout"`
  with `options.layout.ids`; a report over the line budget is
  `413 layout_report_too_large`. Every successful render carries
  `x-otisk-input-sha256` and `x-otisk-engine-build`, so a PDF pairs with
  the report of the same input; `/healthz` lists the report versions it
  serves (`layout_report`).
- **Every page as an image in one render** (#199). `options.pages`
  (`"all"` or a list of 0-based indices) on a `png` / `jpeg` render
  answers `application/zip` with one image per page (`page-1.png` …), or
  with `store_output` one stored object per page, listed with its pixel
  size; `POST /render/jobs` serves the same zip. `options.width_px` /
  `options.height_px` give an exact pixel size per page instead of `dpi`.
  New `OTISK_MAX_RASTER_TOTAL_PIXELS` (default 100 MP) bounds the pages of
  one request before any is painted. Engine: `RasterDocument` lays a
  document out once and paints any of its pages.

### Changed

- Every PNG and JPEG from `otisk-server` carries the sRGB ICC profile
  (#199): the pixels were sRGB already, now the file says so.

### Fixed

- `otisk-server` no longer aborts on deeply nested documents (#193, #194).
  Renders ran on 2 MiB threads, where about 140 nested elements overflowed
  the stack and took the whole process down; every render now runs on a
  thread with a 64 MiB stack, enough for the engine's 1024-level nesting
  limit.

## [3.2.0] - 2026-11-12

Pages of different sizes in one document, and one entry point per render
path. `@page <name>` rules with the `page` property give every page its
own size, margins, bleed and marks, so a business card with a landscape
front and a portrait back, or a leaflet whose cover differs from the
inside, comes out as one PDF. `Engine` keeps one PDF and one raster entry
point; four duplicate render methods are deprecated.

**A minor.** Against `v3.1.0`,
[`crates/otisk/tests/public_api.snapshot`](./crates/otisk/tests/public_api.snapshot)
gains the named-page items: `ParsedPageRule.name` and `Page.name` (public
fields on structs that are not `#[non_exhaustive]`, so a struct literal
without `..Default::default()` stops compiling), the variant
`PageWarning::NamedPageContentOverflow` (`PageWarning` is not
`#[non_exhaustive]`: an exhaustive `match` needs an arm), the `DiagCode`
variant `NamedPageContentOverflow` (`W0041`) and the `resolve_named_page_*`
/ `named_page_strip_size` / `resolve_margin_boxes_for_named_page`
functions. These are classed as additions, as the `PageWarning` variant and
the `Page` field of 1.5.0 were. Four methods are deprecated, nothing is
removed or renamed ([`docs/migration.md`](./docs/migration.md) §11).
`otisk-server`'s HTTP surface is unchanged, so `http_surface_revision`
stays **2**.

**Output changes:** a document that uses no `page` property and no named
`@page` rule renders byte for byte as in 3.1. A document that sets `page`
now gets the forced page breaks CSS Paged Media 3 §3.2 asks for.

### Added

- **Named pages** (#188, #189). `@page <name>` and `@page <name>:first |
  :left | :right` join the per-page cascade above every unnamed rule
  (§3.4). A change of the used page name between sibling blocks forces a
  page break (an `auto` box takes its first child's start value and its
  last child's end value, so a wrapper opens no page of its own); each
  page takes the name of the first block on it, a continuation page the
  name of the page before it, and a blank page inserted by `recto` /
  `verso` the name of the page after it. Size, margins, bleed, marks,
  background, art box, crop box and margin boxes resolve per page name;
  outline destinations use their own page's height. The document is laid
  out once at the size of the largest named page it uses, so flowing
  content on a smaller page breaks at that size; text set past such a page
  raises the new **`W0041 NamedPageContentOverflow`** instead of being cut
  off silently. A block sized to its page is exact.

### Deprecated

- `Engine::render_with_preflight` (use `render`; failed rules arrive as
  `W0032` or `RenderError::Preflight`) and the raster wrappers
  `render_page_rgba`, `render_page_rgba_with_diagnostics` and
  `render_page_rgba_bounded` (use
  `render_page_rgba_bounded_with_failure_diagnostics`) (#109, #179). They
  forward to the canonical methods and keep their 3.1 results.

### Changed

- `@otisk/preview`'s plain `render_page_rgba` export goes through the
  budgeted raster method, so for a page over the per-axis cap it throws
  `… exceed the per-axis cap` instead of `… exceed the cap` (#179).

## [3.1.0] - 2026-11-04

The document's own CSS now counts, PDFs get much smaller, and percentage
sizes land where a browser puts them. A render reads the `<style>`
elements in the HTML as well as the `css` argument, so a saved web page
or an invoice template that carries its CSS inside the document comes
out styled. Every PDF stream is now really compressed (the test corpus
shrinks from 39.1 MB to 12.8 MB). In `@otisk/preview` the page margins
can come from the document's `@page` rule, and the package ships
documentation for JavaScript users.

**A minor.** Against `v3.0.0`,
[`crates/otisk/tests/public_api.snapshot`](./crates/otisk/tests/public_api.snapshot)
gains three items (two `otisk-style` functions and one `DiagCode`
variant, which is `#[non_exhaustive]`) and changes five `[cfg=bindgen]`
signatures from `margin_mm: f32` to `margin_mm: Option<f32>`. Those five
are the `@otisk/preview` exports, whose only consumer is JavaScript; for
it the change widens what is accepted, and every call that passes a
number behaves exactly as before. Seven items are deprecated, nothing is
removed or renamed ([`docs/migration.md`](./docs/migration.md) §10.1).
`otisk-server`'s HTTP surface is unchanged, so `http_surface_revision`
stays **2**.

**Output changes** (details in [`docs/migration.md`](./docs/migration.md)
§10.2):

- **Every PDF changes bytes, not content** (#180): each stream inflates
  to the same data as in v3.0. Regenerate any byte-for-byte golden or
  cache key once.
- **Documents with `<style>` elements now get those styles** (#176). The
  visual corpus cannot show this: none of its 403 fixtures has one.
- **Percentage widths and heights are corrected toward the browser**
  (#181, #182). In the corpus, two documents move; both now match Chrome
  more closely.

### Changed

- **`<style>` elements in the HTML apply, on every path** (PDF, server,
  CLI and `@otisk/preview`) (#176). They apply in document order and
  before the `css` argument, so on equal specificity `css` wins. Before,
  a `<style>` in `<head>` was ignored and a `<style>` in `<body>` printed
  its CSS as page text. **A template that kept browser-only styling in a
  `<style>` element and passed its print CSS as `css` now renders with
  both**: put the browser-only rules in `<style media="screen">`, which
  is skipped, or take them out of the document. A `media` list that
  names only non-print types (`screen`, `speech`, …) is skipped; a list
  with only feature tests, such as `(min-width: 900px)`, applies (#177).
  `<style>` inside `<template>`, with a `type` other than `text/css`, or
  inside inline `<svg>` (where it styles only that SVG) does not apply to
  the document. An `@import`ed file is included once per render, at its
  first position, however many sheets import it.
- **`@otisk/preview`: `margin_mm` is optional on every export**
  (`render_page_rgba`, `render_page_rgba_bounded`, `page_count`,
  `render_document_pdf`, `new OtiskEngine`) (#176). `null` or `undefined`
  leaves the margins to the document's `@page` rule, and to 25 mm when it
  sets none; a number overrides `@page`, as before and as on the server
  and in the CLI. In Rust the five signatures go from `f32` to
  `Option<f32>`; `render_pdf` keeps `f32`.
- **PDF streams are compressed** with `miniz_oxide` at one pinned level
  (#180). Up to v3.0 they were zlib streams of stored blocks. Output stays
  deterministic and byte-identical between native and wasm.
  `otisk::pdf::deflate::encode` keeps its signature but returns a shorter,
  compressed stream.

### Added

- **`W0040 stylesheet-link-ignored`** (Info) (#176): the document has a
  `<link rel="stylesheet">`, which the engine does not fetch. It names the
  `href`, never fails `--strict`, is capped at 50 per render, and is not
  raised for `alternate`, `disabled`, non-print `media` or a link without
  `href`. Inline the sheet in a `<style>` or pass it as `css`.
- `otisk_style::css::parse::parse_stylesheets_with_resolver` (several
  sheets that apply together, in order) and
  `otisk_style::css::parse::media_list_applies` (#176).
- **`@otisk/preview` documentation in the package** (#176): a README for
  JavaScript users (install, canvas preview, PDF in Node, `<style>` and
  `css`, margins, fonts and images, diagnostics, common mistakes), a
  runnable `examples/node.mjs`, and JSDoc on every export in the `.d.ts`.

### Deprecated

- **`ResourceLimits::max_memory_bytes`**: it never had an effect, because
  the engine does not measure its memory. Bound memory in the host
  (#178).
- **`RenderOptions::{preflight, compress_objstm, smart_quotes,
  smart_dashes, smart_numbers}`** (the `self -> Self` setters): use
  `EngineBuilder::with_*`, or assign the field (#178).
- **`otisk_layout::percent`**, now an empty module (#181).

### Fixed

- **`ResourceLimits::max_data_url_bytes` caps each `data:` URL** (#178).
  It was read by nothing and every render used 64 MiB; the default is
  still 64 MiB, so only a caller that set the field sees a change.
- **Percentage and `calc()` widths are laid out once, against the right
  box** (#181): the content box in flow, the flex container, the grid
  area, or an absolute box's padding box. A `width: 50%` in a padded
  parent overflowed its padding, three `width: 50%` flex items in a row
  overlapped, and `calc(50% - 5pt)` in a grid area resolved against the
  whole grid. A percentage `height` on an image in an auto-height table
  cell keeps the image's intrinsic size, and a percentage `max-height` on
  an image in a flex row applies.
- **Percentage heights inside floats' neighbours, anonymous blocks,
  inline-blocks and zero-height boxes resolve like the browser's** (#182).

## [3.0.0] - 2026-11-03

Layout fixes for flex and grid, and CSS that now computes the way it is
written. A flex column with a `min-height` and a growing spacer pushes its
footer to the bottom of the page again, cards in a fixed-height row stretch
to the row, and grid tracks, translations and gradients take their lengths
in every unit. Underneath, the internal Rust surface lost what nothing used.

**A major.** [`docs/versioning.md`](./docs/versioning.md) §2 is decided by
the Rust surface, and
[`crates/otisk/tests/public_api.snapshot`](./crates/otisk/tests/public_api.snapshot)
loses 345 lines and gains 130 against `v2.7.0`: unused and test-only items
removed, the PDF and style entry points folded into options structs,
`Viewport` gone, two crates merged back. Every change is listed with its
replacement in [`docs/migration.md`](./docs/migration.md) §9. No caller
outside this repository builds against that surface (the crate is not
published), and the two surfaces consumers do use are unchanged:
`otisk-server`'s HTTP surface is untouched, so `http_surface_revision`
stays **2**, and `@otisk/preview`'s JS API is the same.

**Emitted PDF bytes change only for documents that hit a path fixed here**
(see `Fixed`): flex and grid containers with `min-*` / `max-*` sizes, a
percentage width with `max-width` or `min-width`, flex items whose children
are blocks in a fixed-height row or a growing column, grid tracks and
shorthands, `translate`, em and rem in gradients and `leader()`, CSS-wide
keywords, the `font` shorthand and inherited table properties. Rendered
against `v2.7.0`, the visual corpus is byte-identical except the two new
fixtures and `aat_morx_substitutions`, which names a synthetic test font
release builds no longer carry (see `Removed`).

### Breaking

- **Rust surface** (`otisk` and its re-exported crates): see
  [`docs/migration.md`](./docs/migration.md) §9.1–9.17 for every item, old
  and new. In short: typed grid track lists (§9.1); unused public items
  removed (§9.3, #139); test fonts and helpers out of release builds
  (§9.4, #141); one options struct each for the content stream, the PDF
  emitter and the ref allocator (§9.5, #142); one `compute_tree` entry
  point with `ComputeOptions`, `Viewport` removed (§9.6, #143); translate,
  gradient, `leader()`, `transform-origin` and `tab-size` lengths keep
  their unit until compute (§9.7, §9.8); output intent, spot registry and
  shared SVG fonts are parameters (§9.9, #150); one copy of each
  diagnostic message (§9.10, #151); `otisk-color-types` and
  `otisk-font-types` merged back, `ColorExt` gone (§9.11, #152);
  interactive-only CSS properties no longer modelled (§9.14, #155);
  `inherit` / `initial` / `unset` reach the compute pass as
  `Property::CssWide` (§9.15, #158).

### Removed

- **The synthetic test fonts `"Morx Test"` and `"CFF Test"`** are no longer
  compiled into release builds or the wasm bundle (#141). A document that
  names either family without its own `@font-face` now falls back to the
  bundled Noto Sans, like any unknown family.
- **Interactive-only CSS properties** (`cursor`, `pointer-events`,
  `user-select`, `will-change` and 14 more) are recognised and dropped
  instead of stored; they still raise no W0003 (#155).

### Fixed

- **Flex and grid containers honour `min-height`, `max-height`,
  `min-width` and `max-width`** (#167, #172). They were dropped, so a page
  laid out as a `min-height` column with a growing spacer collapsed to its
  content and its footer followed the body text.
- **A percentage width is clamped by `max-width` and `min-width`** (#172).
  `width: 100%; max-width: 200pt` painted the box at the full width.
- **Flex items whose children are blocks keep the size the flex algorithm
  gives them** in a fixed-height row (stretch) and in a column
  (`flex-grow`) (#165, #168). They shrank to their content, so cards in a
  250pt row came out as tall as their text. Auto-height rows, wrapping
  containers and grids keep the previous behaviour for now (#171).
- **Grid tracks in every length unit** (#135): em, rem, mm, cm, in and pc
  tracks were dropped, so `1in 1fr` laid out like `1fr`.
- **The `grid` and `grid-template` shorthands set their tracks** (#137).
- **`translate` lengths in every unit** (#145): cm was read as inches, em
  and rem as a fixed 16pt.
- **em and rem resolve against the right font size** in radial and conic
  gradients, `leader()`, `transform-origin`, `tab-size` and `@footnote` /
  `@endnotes` rules (#147).
- **`inherit`, `initial` and `unset` work on every property** (#158):
  `orphans: inherit`, `box-shadow: inherit` and `font: inherit` lost the
  parent's value, and `unset` acted as `initial` on inherited properties.
- **A later `font-size` beats the `font` shorthand, and `font` resets the
  longhands it leaves out** (#161).
- **`border-collapse`, `border-spacing`, `caption-side`, `empty-cells` and
  `marker-side` inherit by default** (#162).

## [2.7.0] - 2026-10-26

Finer control over how headlines and paragraphs are set.
`text-wrap: balance` evens out the lines of a heading, and
`text-wrap: pretty` stops a paragraph ending on a single word. Both were
read and ignored until now. Alongside them, two bugs with `<br>` and
preserved newlines, one of which silently dropped text.

**A minor.** The Rust public surface is unchanged (the new pass is
crate-private, so `public_api.snapshot` does not move). `otisk-server`'s
HTTP surface is untouched, so `http_surface_revision` stays **2**.

**Emitted PDF bytes change for paragraphs that set `text-wrap: balance` or
`text-wrap: pretty`, and for paragraphs with a `<br>` or a preserved
newline** (see `Added` and `Fixed`). Every other paragraph is set as
before. No golden or parity baseline moved.

### Added

- **`text-wrap: balance` and `text-wrap: pretty` are honoured** (Issue
  491). Both were parsed and set like `wrap`. Both keep the line count the
  normal wrap chose and every forced break, and fall back to the normal
  wrap when they cannot improve on it. `balance` evens out the line
  lengths of each run of up to six lines between forced breaks.
  `pretty` repairs a last line that is a single word or shorter than a
  third of the measure, moving at most the last four lines, and leaves
  every other paragraph exactly as `wrap` sets it. Justified lines stay
  inside the same stretch limit the line breaker already uses. `stable`
  still sets like `wrap`.

### Changed

- **`docs/versioning.md` §7 no longer asks for a Cargo feature flag per
  CSS feature.** None ever shipped behind one. The stylesheet is the
  opt-in: a document that does not use a new property or value renders
  as before. Cargo flags gate dependencies and build surfaces only.

### Fixed

- **Text after a `<br>` was dropped** (Issue 492) when a paragraph went to
  the simple line breaker: under `text-justify: none`, or when it held a
  word wider than the column, such as a long URL. Only the lines before
  the first `<br>` or preserved newline were set, and no warning named the
  loss.
- **A justified paragraph with a `<br>` lost its line breaking after it**
  (Issue 492). Every line after the first forced break measured as having
  no stretchable space, so the paragraph always fell to the
  emergency-stretch fallback with a W0033 warning, and could leave a
  single word on a line mid-paragraph.

## [2.6.0] - 2026-10-26

A PDF from the browser. `@otisk/preview` can now turn a document into a PDF
with no server: an sRGB PDF/A-2b file for reading, sending and archiving.
Print masters (PDF/X-4 with a CMYK output intent) still come from
`otisk-server`. Alongside it, absolutely positioned artwork, full-bleed
header and footer bands above all, stays on its containing block's page and
no longer adds pages.

**A minor.** The Rust surface adds 5 identities (the two document exports
with their JS names, and `otisk_layout::taffy_bridge::abs_layout_anchor`)
and removes **none**, with **zero** signature changes. `otisk-server`'s HTTP
surface is untouched, so `http_surface_revision` stays **2**.

**Emitted PDF bytes change only for documents with absolutely positioned
boxes** that the old pagination pass moved (see `Fixed`). No golden or
parity baseline moved.

### Added

- **`@otisk/preview` exports a document PDF** (Issue 489).
  `render_document_pdf(html, css, margin_mm, assets?)` and
  `engine.renderDocumentPdf(html, css, assets?)` return the bytes of an
  sRGB PDF/A-2b file; the handle version embeds the fonts registered on it.
  The colour profile and the conformance level are fixed, not parameters.
  The file identifies itself as PDF/A-2b (`pdfaid` XMP and a `/GTS_PDFA1`
  output intent), so a print shop's preflight sees an archive document, not
  a print master, and `device-cmyk()`, spot colours and CMYK borders are
  converted to sRGB instead of being written as `/DeviceCMYK`. `render_pdf`
  (PDF/X-4, caller-chosen output intent) stays out of the published bundle.
  See [`docs/api-reference.md`](./docs/api-reference.md).

### Changed

- **`@otisk/preview` grows by 1.20 MB gzip**, the cost of the PDF emitter:
  3.65 -> 4.85 MB gzip, 2.86 -> 3.16 MB brotli. That is 97 % of the 5 MB
  bundle target in `SPECIFICATION.md` §4.2.
- **Documentation: `otisk-server` never used lcms2.** Earlier docs said the
  server converts colour through lcms2 and the browser only approximates
  it. Neither was true: both run the same pure-Rust conversion, and native
  and WASM PDFs are byte-identical. The docs now say so. No code changed,
  and colour output is the same as in 2.5.4.

### Fixed

- **Absolutely positioned artwork belongs to its containing block's page**
  (Issue 490, #132). Absolutely positioned boxes now sit outside the
  page-break machinery: they are never pushed to the next page, never split,
  and never push later content down. A box whose containing block is on one
  page is painted on that page, overhang into the margin and bleed
  included. Before, a full-bleed footer band could jump to a new page and
  make the document a page longer, a header band on page 2 lost its top
  bleed, and art slightly taller than the bleed box was sliced across
  pages.

## [2.5.4] - 2026-10-09

These notes were written at the 2.6.0 cut; the tag shipped without them.

### Fixed

- **Bleed artwork could create an extra page** (#131). Absolutely
  positioned artwork that fits inside the declared `@page` bleed is painted
  on its positioned containing block's page instead of being sliced onto
  the next one. 2.6.0 extends this to every absolutely positioned box.

## [2.5.3] - 2026-10-07

### Fixed

- **Raster previews no longer show white fringes at fractional scales**
  (GH #97). Page coordinates now fit the rounded pixel viewport so full-bleed
  solid colors, gradients and SVG backgrounds cover every edge. Intentional
  margins and internal edge antialiasing are preserved.

## [2.5.2] - 2026-10-05

Rounded image and overflow clipping now agree in PDF output and the browser
preview. The public Rust and WASM APIs are unchanged, and
`http_surface_revision` stays **2**. Rendered output changes where content
previously painted outside its rounded clipping edge.

### Fixed

- **Images and block/inline SVGs now respect `border-radius`** (GH #96).
  Replaced content is clipped to the content-edge curve, accounting for
  borders and padding.
- **Rounded `overflow: hidden` containers clip to their padding edge**
  (GH #96). The clip includes the container's own inline content even when
  it fits vertically, preserves borders, and remains active when the border
  consumes the entire corner radius. Transformed inline content keeps its
  clip correctly nested inside the transform.

## [2.5.1] - 2026-10-03

A faster browser preview for photos inside an inline `<svg>`. Editing a
document that places a photo through `<svg><image>` (how some templates
express crops, masks and `preserveAspectRatio`) used to parse the SVG,
decode the photo and draw it at full size again on every keystroke. Repeat
renders now take a few milliseconds.

**A patch.** The public Rust surface is identical to 2.5.0 (the
public-API snapshot does not change). `otisk-server`'s HTTP surface is
untouched, so `http_surface_revision` stays **2**. **Emitted PDF bytes do
not change**; raster-preview pixels change only for a JPEG an SVG draws at
half its size or less (see `Fixed`).

### Fixed

- **A raster image inside an inline `<svg>` was decoded again on every
  render** (GH #92). An SVG decoded with an asset resolver is now kept and
  reused while its markup, cascade, fonts and every resolved `<image
  href>` are unchanged, and its rendered pixels are cached per device size
  in their own 64 MiB cache, apart from the 2.5.0 photo cache. On a render
  miss, a JPEG the SVG draws at half its size or less is decoded at 1/2,
  1/4 or 1/8, by the same rule as `<img>`; coverage is identical to a full
  render and colour is within 3 levels on a test image. Images inside a
  pattern, mask or filter are never reduced. Measured in wasm on the
  issue's repro (2880 x 2160 JPEG in a 928 px `<svg><image>`), repeat
  renders:
  - scale 0.28: 60–63 -> 3–5 ms;
  - scale 0.6: 82–83 -> 6–7 ms;
  - scale 1.1: 150–152 -> 17–18 ms.

  `<img src="*.svg">` and SVG masks use the same document cache. The
  `@otisk/preview` bundle grows by 36 KB gzip (+1.0 %). See
  [`docs/raster-preview.md`](./docs/raster-preview.md).

## [2.5.0] - 2026-10-02

A faster browser preview. Editing a document that holds a photo used to
decode that photo again on every keystroke, about 230 ms each in wasm; it is
now decoded once and reused, so a warm preview render takes a few
milliseconds, and the first render of a JPEG drawn small is about twice as
fast. Alongside it, `compressed-objstm` now builds for wasm, and the wasm CI
gate builds every wasm-capable feature so a hole like that cannot open again
unnoticed.

**A minor.** The Rust surface adds 12 identities (the decode cache and its
budgets) and removes **none**, with **zero** signature changes. The one
behaviour a consumer can trip over is the higher browser floor for
`@otisk/preview`, listed first under `Changed`; an engine-floor move is
minor-level, the same as an MSRV bump under
[`docs/versioning.md`](./docs/versioning.md) §4. `otisk-server`'s HTTP
surface is untouched, so `http_surface_revision` stays **2**.

**Emitted PDF bytes do not change.** No golden, parity baseline or snapshot
other than the additive public-API one moved. Raster-preview pixels change
only for a JPEG drawn at half its size or less (see `Changed`).

### Added

- **Decoded images are cached across renders** (GH #83). Two process-wide,
  byte-budgeted LRU caches keep the expensive part of an image: PNG and
  WebP decode results (64 MiB, `otisk::image::DECODE_CACHE_BUDGET`) and,
  with `raster-preview`, the oriented, premultiplied pixmap the preview
  paints (192 MiB, `otisk::page::raster::PIXMAP_CACHE_BUDGET`). They are
  keyed by the image bytes rather than a URL or an engine, because
  `@otisk/preview` builds a fresh engine per call. A lookup hashes a sample
  and confirms a hit with a full byte compare, so a collision cannot paint
  the wrong image, and a hit is byte-identical to a fresh decode, so output
  never depends on cache state. The mechanism is public as
  `otisk::image::cache::DecodeCache`. Measured on a 2880 x 2160 image:
  - wasm, warm, scale 0.28: JPEG 117 -> 5 ms, PNG 153 -> 12 ms;
  - native, warm: JPEG raster ~38 -> ~1.6 ms, PNG raster ~115 -> ~3.5 ms,
    PNG `page_count` ~80 -> ~1.5 ms.

  The first render of an image costs what it did before, less the JPEG
  saving below.

### Changed

- **`@otisk/preview` now needs wasm SIMD: Chrome / Edge 91, Firefox 89,
  Safari 16.4, Node 16.4.** The bundle is built with `simd128`, which runs
  tiny-skia's SIMD path: a warm JPEG render at scale 1.1 drops from 48 to
  21 ms, and the bundle is 50 KB smaller gzipped. An older engine fails to
  instantiate the module rather than rendering wrongly. Any build of
  `otisk-wasm` for `wasm32-unknown-unknown` must carry the flag, and the
  crate refuses to compile without it; `.cargo/config.toml` sets it for
  builds in this repository. See
  [`crates/otisk-wasm/README.md`](./crates/otisk-wasm/README.md).
- **The raster preview decodes a JPEG at 1/2, 1/4 or 1/8 size when it draws
  the image that small** (GH #83), using jpeg-decoder's reduced IDCT: the
  largest reduction that still covers the destination on both axes, so the
  preview never draws from fewer pixels than it shows. A first render of a
  real 1922 x 2880 photo at scale 0.28 drops from ~205 to ~110 ms in wasm,
  for +28 KB gzip of bundle. A test bounds the reduced decode at 6/255 per
  channel against a downscaled full decode. Full-size draws, CMYK JPEGs and
  the PDF path are unchanged.
- **lopdf moves from 0.36 to 0.42** (GH #81), behind `compressed-objstm`,
  with default features off. The compressed output is byte-identical.

### Fixed

- **`compressed-objstm` builds for `wasm32-unknown-unknown`** (GH #81). It
  failed inside `getrandom` 0.3, which lopdf 0.36 pulled in and which
  refuses that target without a `RUSTFLAGS` cfg. On lopdf 0.42 the final
  wasm artifact picks a backend with a crate feature:
  `getrandom = { version = "0.4", features = ["wasm_js"] }`. `otisk-wasm`
  does so under `bindgen`; a library does not, because that would break
  non-Web wasm hosts. lopdf only draws random bytes to encrypt, or to check
  the password of an encrypted PDF it loads, and the post-process does
  neither, so output stays deterministic.
- **The `http` feature on wasm now fails with a message of its own** (GH
  #81) instead of an error from inside `getrandom`. `HttpResolver` opens
  TCP sockets, which a browser does not have; fetch assets in JS and hand
  them in through `InMemoryResolver`.

## [2.4.0] - 2026-09-14

CSS Masking 1, end to end. Plus the two defects a printed badge exposed: a
`border-radius: 50%` hole that was not round, and a blank second page. One
root cause, and not the one anybody would have guessed.

**A minor, and this time that is a judgement rather than a clean fact.** The
Rust surface adds 162 items and removes **none**, with **zero** signature
changes. (The snapshot diff shows 171 added lines: those 162, plus 8 `use`
re-exports and one trait impl.) But three enums that shipped in 2.3.0 and are not `#[non_exhaustive]`
each gained a variant, which [`docs/versioning.md`](./docs/versioning.md) §2
lists as breaking. They are named under `### Breaking` below rather than
smoothed over. `otisk-server`'s HTTP surface is untouched, so
`http_surface_revision` stays **2**.

**Emitted PDF bytes change for essentially every document**, because box
geometry is no longer snapped to whole points. See `Fixed`. Consumers pinning
golden files should expect the whole corpus to move; this release re-baselined
its own 233 goldens against Chrome and the distribution is quoted below.

### Breaking

- **Three variant additions to enums that are not `#[non_exhaustive]`**, each
  reachable from `otisk::` because `lib.rs` re-exports the leaf crates
  wholesale. An exhaustive `match` written against 2.3.0 will not compile:
  - `otisk::image::DecodedImage::Pdf`
  - `otisk::box_tree::build::ImageErrorKind::PdfSource`
  - `otisk::style::css::property::MaskImageValue::Gradient`

  Add a wildcard arm. The first two *are* PDF-as-image and the third is what
  the mask painter reads a gradient from, so none could be folded away the way
  2.3.0 folded `WoffError::MalformedWoff2`.

  Upgrade path with a code diff: [`docs/migration.md`](./docs/migration.md)
  §8, which also covers `MaskImageValue::Image` no longer carrying
  gradients (they moved to `Gradient`).

  This is the second release running in which an ordinary feature has been
  blocked by an enum no consumer outside the engine matches on. The systemic
  fix (marking these `#[non_exhaustive]`, or narrowing the wholesale
  re-exports) is itself breaking and so belongs in a major.

### Added

- **CSS Masking 1, complete for the unprefixed properties.** `mask-image`, `mask-mode`, `mask-position`,
  `mask-repeat`, `mask-clip`, `mask-origin`, `mask-size`, `mask-composite`, the
  `mask` shorthand and `mask-type`. Every source kind paints: raster images,
  CSS gradients (all three), external SVG used as an image, and a same-document
  `url(#id)` reference to an SVG `<mask>` element, whose own `mask-type` is
  honoured. Multi-layer stacks composite with **all four** operators.

  The family parsed since Issue 234 and **nothing consumed it**: a masked
  element rendered byte-identically to an unmasked one, silently.

  Everything is painted as `/S /Luminosity` with each layer's coverage
  collapsed to an opaque gray plane, never `/S /Alpha`: in an alpha group PDF
  computes group alpha as the union regardless of `/BM`, so every composite
  operator would silently degrade to `add`. All four operators are
  vector-exact (`add`/`exclude`/`intersect` via separable blend modes,
  `subtract` via a nested luminosity mask with an inverting Type 2 `/TR`),
  measured to ≤1.1/255 against the closed form in pdfium, mupdf and
  Ghostscript. No rasterised fallback was needed.

  `W0037` is still raised for `image-set()` / `cross-fade()` / `element()`,
  for a stack containing a sourceless layer, and for the `-webkit-` aliases
  that carry a mask reference (`-webkit-mask`, `-webkit-mask-image`,
  `-webkit-mask-box-image`, `-webkit-mask-box-image-source`). Those aliases
  are not mapped onto the standard properties, so an element masked only
  through them renders unmasked; write the unprefixed property.

- **A PDF can be used as an image**: `<img src="logo.pdf">`,
  `background-image`, `content: url()` and `data:` URIs. The source page is
  placed as a vector **Form XObject**, not rasterised, so a supplied logo keeps
  its outlines, its CMYK and its spot inks. The raster preview has no PDF
  rasteriser, so it paints a marked placeholder at exactly the rectangle the
  page will occupy rather than leaving the spot blank (listed under
  documented degradations in `docs/raster-preview.md`).

  Placement is refused where it would break conformance: a non-embedded font,
  DeviceRGB under a CMYK intent, and DeviceCMYK under an sRGB intent. That last
  one is why the check lives in the engine: the PDF/X-4 allow-list forgives it
  and only PDF/A-2b catches it, so no downstream gate can be relied on to see
  it. `/Annots`, `/AcroForm`, JavaScript and embedded files are never copied,
  so placing a supplied PDF cannot smuggle active content into the output.

- Diagnostics `W0037` (a mask declaration nothing paints), `W0038` (a painted
  mask whose resolved channel is opaque everywhere, so the artwork cuts
  nothing) and `W0039` (a PDF source refused, naming the space, the intent, the
  ISO clause and the fix).

- `otisk-pdfsrc`, a hardened reader for placed PDFs: no xref is parsed at all,
  so xref loops cannot exist; cycle guards, bounded recursion, a recovered
  `/Length`, and decompression capped per-stream and cumulatively. New
  `pdfsrc_place` fuzz target, wired into the CI matrix.

### Fixed

- **Box geometry is no longer snapped to whole points.** The layout tree was
  built with taffy's whole-number rounding enabled: correct on a pixel grid,
  wrong where one unit is 1 pt = 0.353 mm. Because taffy rounds absolute
  *edges*, a box's snapped **size depended on its position**:
  - a 5 mm `border-radius: 50%` circle emitted `14 × 14 pt` at one offset and
    `14 × 15 pt` at another, a visible ellipse;
  - two *identical* single-line boxes emitted heights of `16.0` and `17.0 pt`,
    differing only because their y positions rounded apart;
  - a box exactly the page height overflowed into a blank second page, which
    under `marks: crop` carried crop marks and so looked deliberate.

  Re-baselined against Chrome across all 244 Chrome-referenced fixtures: **38
  improved, 146 unchanged, 60 regressed by at most 0.0054 SSIM** (27 % of the
  0.02 gate tolerance), none near the 0.90 floor. The regressions cluster where
  Chrome itself snaps painted backgrounds to whole CSS pixels, so the old bug
  had been correlating with Chrome's own rounding; the largest single change is
  a **+0.0315 improvement** on a deeply-nested fixture whose rings were visibly
  off-centre before.

## [2.3.0] - 2026-09-12

WOFF2. The format a font service delivers, a design system publishes and an
`@font-face` pipeline emits — refused by name in v2.2.0, read here. Alongside
it, the two gates that let v2.2.0's near-miss happen at all are closed: the
public-API snapshot could not see a method signature change, and a font
directory swallowed every file it could not use.

**A minor.** Comparing public-surface *identities* against the `v2.2.0` tag —
stripping signatures and alias targets, since this release also reshaped how
the snapshot records them — there are **0 non-exempt removals**, and
`WoffError`'s variant set is *exactly equal* to the one v2.2.0 shipped. Three
[`docs/versioning.md`](./docs/versioning.md) §2 triggers did land during
development and all three were made additive before the cut; see `Deprecated`
below and #67.
`otisk-server`'s HTTP surface is untouched, so `http_surface_revision` stays
**2** and §1.5 clause 2 owes no `### Breaking` entry.

**Emitted PDF bytes change only where a document uses something this release
fixes or newly supports**: a WOFF2-registered face, or a font directory that
previously swallowed a file. Nothing else in layout or emit moved.

### Added

- **WOFF2 is read at every font door** — `registerFont`, `tryRegisterFont`,
  `with_font`, `try_with_font`, `with_font_dir` (`.woff2`), `otisk --font-dir`,
  `OTISK_FONT_DIR`, and `@font-face src: url(*.woff2)`. Brotli decompression
  plus a `glyf` / `loca` / `hmtx` reconstruction written here rather than
  vendored: the one pure-Rust candidate does not build for
  `wasm32-unknown-unknown` without a feature posture that cargo unification can
  silently undo, and it returns a table provider rather than the sfnt
  byte-string the byte-identity gate rests on.

  Three gates stand behind it, because an outline-reconstruction bug is a
  subtly wrong letterform **on press**, not a wrong pixel: every reconstructed
  table and glyph record is byte-identical to fontTools' across the whole
  corpus × four transform variants (480 tables, 17 944 records); a face
  registered as WOFF2 produces the same PDF bytes as the `.ttf` it was made
  from; and the reconstruction is byte-identical native ↔ WASM. Adversarial
  review before merge — ~8 000 mutants, 25 hand-built hostile containers, 205
  real system faces — found **no wrong outline** across 11 000+ glyphs, and did
  find a decompression bomb (895 bytes → 1.44 GB RSS), a 32-bit overflow that
  traps on wasm32, and a write past the `head` table. All fixed here; the bomb
  now costs 30 MB and is refused. Cost: **+96 KB gzipped**, 71 % of §4.2's
  budget.
- **`W0035 FontDirFileSkipped`** — a font file in a registered directory that
  could not be read, parsed, or named now says so, with its path and the
  reason, instead of vanishing. **`W0036 FontDirNoFamilies`** distinguishes
  "one file in thirty was bad" from "none of them worked". A directory with no
  font files at all is still silent: nothing was offered, so nothing was
  refused, and pointing `--asset-dir` at a folder of images must not warn.
- `EngineBuilder::skipped_font_files()` and `font_dirs_without_families()`,
  the builder-side readers for the above.

### Changed

- **The public-API snapshot records signatures, not just names.** The
  enumerator skipped every `impl` block, so no method anywhere in the workspace
  was recorded — which is how v2.2.0's `registerFont` signature change reached
  release prep with `UPDATE_SNAPSHOT=1` producing no diff at all. It now
  records method signatures, trait impls, free-function signatures (including
  `render_pdf`, which had the same hole), `const` / `type` targets, trait
  bodies with `required` distinguished from provided, and the **JS** names
  `#[wasm_bindgen]` exports carry, so `registerFont` is findable under the name
  a consumer actually writes. Signature-level anchors mean a break cannot be
  regenerated away with `UPDATE_SNAPSHOT=1`. `docs/versioning.md` §1.1.1 now
  states what the snapshot records **and what it still does not**.
- The CI `clippy` job prints the toolchain it ran with, and the WOFF2 reference
  oracle is pinned (`fonttools==4.63.0`) — deliberately unlike the rolling Rust
  toolchain, since a newer clippy is early warning about our code while a newer
  fontTools can only move the answer a gate compares against.

### Deprecated

- **`otisk::text::woff::WoffError::Woff2`** — the engine reads WOFF2 now, so
  nothing constructs it. A malformed WOFF2 is `MalformedWoff`, whose message
  still names the container. Delete the arm; the variant remains so an
  exhaustive `match` written against v2.2.0 keeps compiling.

### Fixed

- `with_font_dir` no longer drops a font it cannot use behind a bare
  `continue`. Previously a directory of malformed files rendered with `exit=0`,
  empty stderr and the bundled fallback embedded — byte-size identical to
  rendering with an *empty* directory. "I gave you the fonts" and "I gave you
  nothing" produced the same artifact and the same silence. `--strict` turns
  the new warnings into a failing build.

## [2.2.0] - 2026-09-09

Consumer-report release. Fifteen issues from one integration,
and the thread running through nearly all of them is **silence**: output that
looked plausible and was wrong, with nothing anywhere to say so. A photo that
did not render, an icon that vanished, a typeface that quietly fell back, body
copy that disappeared next to an image. Every one of them was found by eye on
an artifact, or by a controlled experiment comparing pixel hashes, because the
engine had no way to tell anyone.

**A minor, not a major.** The Rust surface in
[`crates/otisk/tests/public_api.snapshot`](./crates/otisk/tests/public_api.snapshot)
gains 46 lines and loses none. The WASM class methods are additive too, but the
snapshot is *not* the evidence for that — it does not enumerate inherent-impl
methods at all (GH #60), so `registerFont` was never in it. The evidence there
is direct: `registerFont`'s signature is byte-identical to the one v2.1.0
shipped, and `tryRegisterFont` is a name that did not exist. `otisk-server`'s
HTTP surface is untouched, so `http_surface_revision` stays **2** and this
release owes no `### Breaking` entry under §1.5 clause 2.

**Emitted PDF bytes do change** — for documents that hit a path this release
fixes, and only for those. Concretely: text set beside an image, a centred or
aligned image, an inline `<svg>` without absolute dimensions, a replaced
element inside an `inline-block`, a WebP image, an ICC-tagged WebP, and a face
registered as WOFF. Every one of those previously produced output that was
wrong; the new bytes are the correction. Consumers pinning golden files should
expect diffs there and nowhere else — §3's byte-stability disclaimer covers the
change, and `visual_regression` confirms the other 390 fixtures are unmoved.
The preview-only work (GH #30, GH #36) changed **no** PDF bytes at all,
verified fixture-by-fixture against SHA-256.

### Added

- **The browser preview reports what it dropped.** `RasterResult` gains
  `diagnostics: RasterDiagnostic[]` (`code`, `severity`, `message`, `line`,
  `column`) on both raster entry points, `code` being the stable slug so a host
  branches on `W0011` rather than parsing prose (GH #35). The engine had
  collected these since Issue 297; the binding threw them away, which is the
  single root cause behind the "no diagnostic" half of GH #29, #32 and #33.
- **Failures carry them too.** New `renderPageRgbaBounded` /
  `render_page_rgba_bounded`, throwing `RasterFailure` — `kind`, `message`,
  `diagnostics`, `pageCount`, `widthPx`, `heightPx`, `maxPixels` (GH #49). The
  existing `renderPageRgba` throw is unchanged and pinned by tests, because
  changing it would break every `catch` already written against the published
  package. `RasterResult` also gains `pageCount`, on all four doors.
- **`tryRegisterFont`**, and its native sibling `EngineBuilder::try_with_font`
  — the door that refuses bytes the engine cannot draw with (GH #29).
- **WOFF1 is decompressed and used**, everywhere fonts are taken: `registerFont`,
  `with_font`, `with_font_dir` (`.woff`), `otisk --font-dir`, `OTISK_FONT_DIR`
  and `@font-face src: url(*.woff)`. A WOFF1 face renders **byte-identically**
  to the same face as raw sfnt. WOFF2 is refused **by name**, pointing at
  `woff2_decompress`: its `glyf` is transformed, and a font-format decoder on
  the input path of a print engine is where a subtly wrong outline becomes a
  subtly wrong printed page. New `otisk_text::woff` module (GH #29).
- **WebP decodes** on `<img>`, `background-image`, `content: url()` and data
  URIs, for **+12.8 KB gzipped** — the decoder was already linked through
  `resvg`, so a nested SVG `<image href="*.webp">` had been decoding all along
  while a top-level `<img>` did not. Native↔WASM byte-identity is proven by a
  new parity fixture covering lossy VP8, lossless VP8L with alpha, and animated
  (which decodes to its first frame, by definition rather than by accident)
  (GH #33).
- **A WebP's `ICCP` profile survives into the PDF**, as PNG `iCCP` and JPEG
  APP2 already did — `icc_detect::sniff_webp` (GH #50). Also the first
  image/ICC **fuzz target**; those container walkers had been unreachable from
  `fuzz/`.
- `otisk_layout::path` is public — `trace_rounded_rect`, `inside_rounded_rect`,
  `RoundedRect`, `PathSink`, `YAxis`, `BEZIER_CIRCLE_K` — so the PDF emitter and
  the preview trace and test one rounded-rect geometry instead of two
  (GH #30, GH #36).
- `otisk_svg::resolve_used_size` and `parse_percentage_attr`;
  `SvgViewport.width_percent` / `.height_percent` (GH #32).
- The `clippy` CI job prints its `clippy`/`rustc` version, and `README.md`
  documents `rustup update stable` as a pre-push step (GH #51).

### Changed

- **`fontCount()` no longer promises more than it can keep.** It counts
  *submissions*; a counted face may still fall back with `W0004`. Its doc now
  says so, and says that provisioning through `tryRegisterFont` is what makes
  the stronger assertion hold — that sentence being false was the whole of
  GH #29's report (GH #29, GH #59).
- `W0011 ImageLoadFailed` names both halves of what it covers — fetch **and**
  decode — and the formats that decode (GH #33).
- `docs/api-reference.md`'s known-limitations list, `docs/migration.md` §7.5 and
  `docs/phase8-report.md` no longer describe six closed deferrals as current:
  DEVIATIONS **258.A / 258.B / 258.D / 258.E / 258.F / 258.G** were closed by
  Issues 262 / 264 / 263 / 261 / 265 / 266 and are marked as such. Only 258.C
  remains genuinely open. 258.F in particular reads exactly like a deferral
  covering GH #32 and is not one (GH #48).

### Fixed

- **Body copy silently disappeared beside an image.** `<p>text <img> more</p>`
  rendered the image and neither text run, because two classifiers disagreed
  about a bare `Box::Image`. A replaced leaf sitting next to inline content now
  gets its own anonymous block, so every surrounding run gets a real formatting
  context. No golden moved (GH #45).
- **A replaced element inside an `inline-block` was never painted** — the
  collector skipped it on the premise that layout emits it separately, which is
  false for an interior that never reaches the taffy bridge. Separately, **a
  block whose only in-flow child was an `inline-block` rendered a blank page**,
  text and all, with no diagnostic. Both fixed; the element is now an atomic
  inline in the interior's own formatting context, so §16.2 is applied to it by
  the same emit loop that aligns the surrounding text (GH #47).
- **`text-align` had no effect on an inline replaced element.** A centred logo
  sat flush left while the caption under it centred correctly — wrong in the
  direction that looks deliberate (GH #31).
- **`img { display: block; margin: 0 auto }` did not centre**, because the
  §10.3.3 auto-margin pass gated on `Box::Block` though §10.3.4 routes
  block-level replaced elements through the same rules. Under `direction: rtl`
  the over-constrained case had been emitting a literal `margin-left: 999pt`
  (GH #46).
- **An inline `<svg>` rendered nothing without absolute `width`/`height`.**
  `width="100%"` never parsed, and the atomic-inline path ignored CSS size, so
  a `viewBox`-only icon took the 300 px default object width, overflowed the
  line, and fragmented onto page 2 — which a caller rasterising page 0 reads as
  blank. The conventional icon pipeline emits exactly that markup (GH #32).
- **A WebP `<img>` rendered as nothing** — byte-identical to a page with no
  image, no error, no diagnostic (GH #33).
- **`registerFont` accepted WOFF/WOFF2, reported success, and rendered in the
  bundled fallback.** The render-side `W0004` was in fact already being raised;
  it was invisible only because the binding dropped diagnostics (GH #29).
- **The preview's shadow used the top-left radius for all four corners**, so
  `border-radius: 0 20pt 20pt 20pt` previewed a completely square shadow while
  the artifact rounded three corners. Both preview arms now seed from the same
  per-corner predicate the PDF uses (GH #36).
- **`border-radius` was ignored by the preview backend** — background fill,
  border stroke and `inset(… round …)` clipping all painted square (GH #30).
- **The documented HTTP-surface revision had drifted a full revision behind the
  constant.** v2.1.0 moved it 1 → 2 and left `docs/versioning.md` §1.5.3, the
  `docs/http-api.md` table, the `/healthz` sample body and the boot-assert
  snippet all saying 1. A consumer copying `const EXPECTED_SURFACE = 1` from
  that snippet — which is exactly what the snippet is for — would have shipped
  a check that fails at startup against every 2.1.0+ build. A new gate now
  fails if any documented statement of the current revision drifts from the
  constant (GH #24).

## [2.1.0] - 2026-08-25

Scope release: the engine stops pretending to be a platform. `otisk-server`
gives up authentication and per-caller metering — that work belongs to a
gateway in front of it — and the project's licence is corrected to match what
it actually is.

**A minor, not a major, and deliberately so.** The HTTP surface breaks here,
and [`docs/versioning.md`](./docs/versioning.md) §1.5 clause 1 permits exactly
that: an HTTP break may land in a minor, in exchange for being named in this
file and bumping `http_surface_revision`, both of which it does. What forces a
major is §2 — the Rust surface in
[`crates/otisk/tests/public_api.snapshot`](./crates/otisk/tests/public_api.snapshot)
— and that file is **byte-identical to v2.0.1**. No `otisk` or `otisk-wasm`
caller has anything to change.

**No emitted byte changes.** Nothing here reaches layout or PDF generation.

### Breaking

- **Authentication and per-tenant metering are gone from `otisk-server`.**
  Removed: `OTISK_API_TOKENS` and the bearer-token / `X-API-Key` gate
  (`401 unauthorized`), the per-tenant rate limit and quotas
  (`429 rate_limited`, `429 quota_renders_exhausted`,
  `403 quota_storage_exceeded`, `403 quota_pages_exceeded`,
  `403 quota_render_time_exceeded`), the `X-Quota-*` usage headers, the
  `Retry-After` header and the `retry_after` error-body field, per-tenant
  render-pool fairness (`OTISK_MAX_RENDERS_PER_TENANT`), per-tenant asset
  and job-result namespacing (`OTISK_ASSET_ISOLATION`), and per-tenant job
  ownership — a job id is again the only thing that addresses a job.
  `http_surface_revision` moves **1 → 2**.

  The reasoning is a boundary, not a downgrade: identity, metering, counting
  and billing are one service, and rendering is another. A render engine that
  grows its own tenancy ends up with a half-built billing system nobody can
  bill with. This server serves **one trust domain**; putting more than one
  consumer in front of it is the job of a gateway that can do identity
  properly.

  **What stays** is everything that bounds what a single document can do to
  the process: `OTISK_MAX_PAGES`, `OTISK_MAX_RASTER_PIXELS`,
  `OTISK_MAX_CONCURRENT_RENDERS`, `OTISK_MAX_RENDER_ASSET_BYTES`, the body
  caps, the render timeout and the bounded job queue. Those are engine
  self-protection, not a budget anyone is charged for.

  A deployment that set `OTISK_API_TOKENS` **loses its only access control on
  upgrade** and must put the gate in front of the server instead. So that this
  cannot happen quietly, **the server now refuses to start while
  `OTISK_API_TOKENS` is set**: booting would serve unauthenticated traffic to
  an operator whose configuration says otherwise, and nothing afterwards would
  ever mention it again. The removed metering knobs (`OTISK_QUOTA_*`,
  `OTISK_RATE_LIMIT_*`, `OTISK_MAX_RENDERS_PER_TENANT`,
  `OTISK_ASSET_ISOLATION`) warn instead of aborting — their absence costs money
  or fairness, not access. A deployment that set none of them — the documented
  shape, `otisk-server` behind a private network gateway — is unaffected: with
  auth off, every one of these paths was already a pass-through, and no emitted
  byte changes.

### Changed

- **The licence is now proprietary, except for `@otisk/preview`.** (No longer
  so: since otisk went public, all of it is under Apache-2.0.) otisk's
  source, the engine, the CLI, `otisk-server`, the container images and the
  release tarballs are proprietary — all rights reserved, licensed not sold,
  use only under a separate written agreement. See [`LICENSE`](./LICENSE).
  **`@otisk/preview` stays Apache-2.0 for everyone**, so nothing changes for
  anyone consuming the npm bundle; the grant covers the published artifact and
  not the source it was built from (`LICENSE` §3). SemVer says nothing about
  licence terms, so no version number communicates this — which is why it is
  here.
- **Every distributed artifact now carries its own terms and the third-party
  notices.** [`THIRD-PARTY-NOTICES.md`](./THIRD-PARTY-NOTICES.md) is generated
  from the real dependency graph and ships with the npm package (beside the
  Apache text and a `NOTICE`), inside both container images, and in every
  release tarball. It also covers what `cargo metadata` cannot see: the Noto
  faces (**SIL OFL 1.1**, whose licence must travel with the font bytes), the
  three ICC profiles and the hyphenation pattern sets compiled into every
  binary. Tarball layout is unchanged — the binary is still at the archive
  root.

## [2.0.1] - 2026-08-21

Patch release with one job: **a CLI image that reports the version it
is.** No engine change, no output change, no surface change.

### Fixed

- **The `otisk:X.Y.Z` image reports `X.Y.Z`.** Every CLI
  image before this one reported `1.1.0+dev` — v2.0.0's included, and
  v1.7.0's as `gpx 1.1.0+dev` — because the `Dockerfile` never declared
  `ARG OTISK_RELEASE_VERSION` and the `docker` publish job passed no
  `build-args`. The sibling `otisk-server` image (Issue 467) and the
  release tarballs (Issue 471) were always stamped correctly, one job
  over in the same file. `option_env!`'s `<cargo-version>+dev` fallback
  is right — a non-release build must not claim to be a release — but it
  made an unstamped release **indistinguishable from a development
  build**, reported quietly rather than failing, which is how this
  survived seven releases with a green pipeline every time.
  **v2.0.0's image cannot be corrected** — published images are
  immutable; this release is the first CLI image that identifies itself.
- **A release now fails if a pushed image does not carry its tag.** Both
  docker jobs run the image they just pushed and read the version back —
  the rule Issue 471 established for the release binaries, applied to the
  images. Grepping an image for the version string is not a substitute:
  rustc embeds dependency paths (`…/clap_lex-1.1.0/…`), so a grep passes
  on a completely unstamped binary. Four in-tree tests
  (`crates/otisk/tests/issue_486_docker_version_stamp.rs`) fail in a PR
  if the ARG, its forwarding, the build-args, or the read-back is
  removed — because this defect survived precisely by having nothing
  check earlier than release time, which is after the artefact is public.

## [2.0.0] - 2026-08-21

Naming and honesty release. Three things a consumer can see are
**removed or renamed**, which is what makes this a major rather than the
v1.8.0 it started as: the published `@otisk/preview` bundle no longer
exports a PDF, the CLI binary is no longer called `gpx`, and the wasm
bundle's file names follow the renamed crate.

**No emitted byte changes.** A document that rendered under v1.7.0
renders the same bytes here — the `wasm_parity` corpus is untouched and
the renames reach names, not code paths. Everything breaking is about
what an artefact is *called* or what it *offers*, not what it produces.

The rest of the release is the GH #24 lane: an HTTP surface that now
states its own compatibility policy and reports a revision, diagnostics
that survive a failure instead of being dropped on the floor, and four
gates over claims that were previously green by assertion.

### Breaking

- **`@otisk/preview` no longer exports `render_pdf` / `OtiskEngine#renderPdf`.**
  The package is built `--no-default-features --features raster-preview`,
  so the preview surface (`render_page_rgba`, `page_count`) is all that
  ships. WASM cannot run `lcms2`: a browser-emitted file would carry an
  `/OutputIntent` and `GTS_PDFXVersion` XMP wrapped around the preview's
  RGB approximation — structurally valid PDF/X-4 that passes preflight,
  opens in Acrobat, and **prints wrong**. Print output has one source, the
  native path (`otisk-server` / the `otisk` CLI). Callers who need PDF
  bytes in the browser must `POST /render`. Gated by
  `crates/otisk/tests/issue_483_preview_bundle_surface.rs`. Unlooked-for
  consequence: the bundle lost **1.22 MB gzip (−26 %)**, 4.66 → 3.44 MB.
- **The CLI binary is `otisk`, not `gpx`.** `gpx` was chosen in the first
  commit, collides with the GPS Exchange Format, and never had one stable
  expansion. The package is `otisk-cli` (the library crate holds the name
  `otisk`) but the binary is the plain word. Consequences: release
  tarballs are now `otisk-vX.Y.Z-<arch>-linux-musl.tar.gz`, and
  `otisk --version` reports where `gpx --version` did. **`docker run
  <image> render …` is unaffected** — it goes
  through `ENTRYPOINT`. Only an invocation that spells the binary
  (`docker run … gpx render`, a script calling `gpx`) breaks. The cargo
  profile `gpx-release` is likewise `otisk-release`.
- **The wasm bundle's file names changed.** `crates/engine-wasm` is
  `crates/otisk-wasm`, and wasm-pack names artefacts after the crate, so
  `@otisk/preview` ships `otisk_wasm.js` / `otisk_wasm.d.ts` /
  `otisk_wasm_bg.wasm` instead of `engine_wasm.*`. The package name and
  its remaining exports are unchanged, so `import … from '@otisk/preview'`
  resolves through `main` and sees nothing; a consumer that **names the
  files** — a build step copying them, a deep import — must derive them
  from the package's own `main` or update the literals.

### Added

- **A stated HTTP compatibility policy** ([`docs/versioning.md`](./docs/versioning.md)
  §1.5) with exhaustive breaking / non-breaking lists and the escalation
  to `/v1/render` pre-decided, plus **`http_surface_revision`** (u32) on
  `GET /healthz`. Deliberately the weaker arm: "an HTTP break costs a
  major" would have been violated by the next release. Builds before this
  field report *surface unknown*, not revision 0 (§1.5.3).
- **A diagnostics channel for `POST /render`** — `X-Render-Diagnostics`,
  a JSON array with three stable codes, entries aggregated by
  `(code, severity)` so the bound is a function of the vocabulary rather
  than the document: under 2 KiB, pure ASCII, no caller-controlled text,
  and **no header at all on a clean render**. Stamped on all four output
  sites (inline, `store_output`, job poll, job collect). Harmless raster
  options sent with a PDF render now warn through it.
- **Failures carry what the render saw on the way down.**
  `Engine::render_with_failure_diagnostics` returns
  `FailedRender { error, diagnostics }`, its raster sibling returns
  `FailedRaster`, and a server-side ceiling / encode / post-render-quota
  refusal answers with the same `X-Render-Diagnostics` header a success
  does. Additive throughout: no `RenderError` or `RasterError` variant
  changed, and the originals stay as wrappers.

### Changed

- **The MSRV is Rust 1.88, declared on every workspace member** and true
  for the first time. It was 1.75 in the contract, declared by 2 of 26
  crates, and already false — the tree used APIs stabilised after it.
  Established by toolchain bisection rather than inspection: 1.87 is
  refused outright because two dependencies declare 1.88 themselves.
  `crates/otisk/tests/msrv_declared.rs` fails if a member stops declaring
  it.
- **`wasm_parity` runs on macOS**, the platform its own rustdoc calls the
  oracle and whose `cfg` had excluded it: 9 tests, 92 per-fixture SHA-256
  equalities native↔wasm32, including `brand_brochure` and the variable-font
  and AAT `morx` fixtures. Evidence in place of a sentence.
- **`clippy` runs twice in CI**, default and `--all-features`, because
  three of the four `cfg(not(feature = …))` sites are error paths that
  exist *only* in the shipped default build. The six errors hiding behind
  the gates are cleared with no `#[allow]` in the diff.

### Fixed

- **The changelog clause is enforced.** §1.5 clause 2 said an HTTP break
  not listed here is a defect in the release; nothing checked it. A moved
  `HTTP_SURFACE_REVISION` now requires a `### Breaking` bullet under
  `## [Unreleased]` **in the same commit** — and an unmoved revision asks
  for nothing, pinned by its own test, because a gate that taxed ordinary
  work would be routed around within a month.
- **The HTTP surface cannot go stale unnoticed** — `tests/http_surface.snapshot`
  is a committed 172-line enumeration, 158 lines of it parsed out of `src/`
  with `syn` (route table, per-handler status codes, the exhaustive
  `ApiError` maps, serde fields, four value vocabularies probed through the
  real `parse_lenient`).
- **A flaky admission-cap test is fixed as a measurement, not a claim**:
  reading `cap - available_permits()` off the semaphore on a 1 ms sampler
  instead of reconstructing it from six sequential polls takes it from
  **84/1328 failures (6.3 %) to 0/5440**, reproduced on the unmodified tree
  first so the result is a genuine before/after.

## [1.7.0] - 2026-08-14

Raster + distribution release. Everything here comes from
GH #20 and GH #21 — the same
consumer as v1.6.0, this time reporting that `POST /render` accepted
`format: "png"` and answered `200 application/pdf`.

**The PDF path is byte-identical to v1.6.1**, pinned by a test: a document
that renders today renders the same bytes after upgrading. The public
surface grows by **6 items with zero removals**, and the `wasm_parity`
corpus is untouched.

Minor, not patch: `POST /render` and `POST /render/jobs` gained an output
format they could not previously produce, and the engine gained a bounded
raster entry point.

### Breaking

- **The raster-only options are refused on a PDF render.** `page`, `dpi`
  and `jpeg_quality` sent with `format: "pdf"` (or omitted, which means
  pdf) are now `400`, and `jpeg_quality` with `format: "png"` likewise.
  Before this release those keys were not recognised at all, so serde
  dropped them silently and the render proceeded — the same
  accepted-but-ignored shape GH #20 was filed about. Promoting a silent
  drop to a hard error is a breaking change under
  [`docs/versioning.md`](./docs/versioning.md) §2 even though the fields
  never did anything, so it is named here rather than filed under
  `Changed`. A caller that never sent them is unaffected.

### Added

- **PNG and JPEG output from `POST /render`.** `format: "png"` returns
  `image/png`, `format: "jpeg"` (or `"jpg"`) returns `image/jpeg` — one
  rasterised page, through the **same layout** the PDF path uses, so the
  image and the print file agree on geometry by construction rather than by
  calibration. Pinned by a test comparing a PNG's pixel dimensions at
  72 dpi against the same document's PDF `MediaBox`.
- **`page`** (0-based, default `0`). An index past the last page is
  `400 page_out_of_range` carrying the document's real page count —
  never clamped to the last page, because answering with a page the caller
  did not ask for is the failure this release exists to remove.
- **`dpi`** (default **96**, not 72). One CSS pixel is 1/96 in by
  definition, so at 96 dpi a page authored `1080px` wide comes out exactly
  1080 device px — which is what a social preset means. At 72 dpi the same
  page would silently be 810 px.
- **`jpeg_quality`** (`1..=100`, default 85). JPEG has no alpha, so a
  transparent page composites onto white — the same paper the raster
  backend already seeds every page with, so unpainted margins read as
  paper rather than black.
- **`OTISK_MAX_RASTER_PIXELS`** (default `25000000`) — a ceiling on
  `width_px × height_px`, over which the render is `413 raster_too_large`
  naming the dimensions the request would have produced. An *area* budget
  because area is what costs memory (the buffer is `4 × pixels` bytes),
  and checked **before the buffer is allocated**: a ceiling enforced
  afterwards has already spent what it exists to protect. The engine's
  per-axis `MAX_RASTER_DIM` does not bound this — 20 000 × 20 000 clears
  it and is 1.6 GB.
- **Raster on the async route too.** `POST /render/jobs` takes the same
  options; the `done` poll reports a new `content_type` so a client can
  prepare its sink before fetching, and `…/result` serves the bytes under
  it. **The async result is byte-identical to the sync one** for identical
  inputs — both routes run one shared render-and-encode function, so this
  holds by construction, and a test pins it.
- **`content_type` on the `store_output` response** (`application/pdf`,
  `image/png`, `image/jpeg`). The store is content-addressed and holds no
  per-object metadata, so this response is the only place the media type
  can be stated; it is now stated on every artifact, PDFs included.
- **`Engine::render_page_rgba_bounded`** and **`RasterError`** (behind
  `raster-preview`). The existing raster entry points collapse "that page
  does not exist" and "that buffer is too big" into one
  `RenderError::ResourceLimit` carrying prose, which a host cannot branch
  on without matching a message string. The new entry point takes a
  `max_pixels` budget, checks it before allocating, and returns the two
  refusals as data. `render_page_rgba` / `…_with_diagnostics` are
  unchanged, and a bounded render with `u64::MAX` is pixel-identical to an
  unbounded one.
- **`RasterPreview::page_count`** — the document's page count, read off
  the **same** layout that produced the page, so a caller needing both no
  longer runs `page_count()` as a second full layout pass. Note that this
  is a new field on a struct with public fields: code constructing a
  `RasterPreview` by literal needs the extra field. Nothing constructs it
  outside the engine in practice — it is a return type.
- **`otisk_page::raster::device_extent`** — the device dimensions
  `render_page` would allocate, split out so a host can apply its own
  ceiling before allocation. `render_page` calls it itself, so the checked
  extent and the allocated one cannot drift apart.
- **`gpx --version` and `otisk-server --version`.** `otisk-server` had no
  CLI surface at all, so the only way to ask a binary what it was involved
  starting it, binding a port and calling `/healthz`.
- **`aarch64` release tarballs** for `gpx` and `otisk-server`, alongside
  the existing `x86_64` ones. Cross-compiled with `cross`, which builds
  natively for the target inside a container rather than emulating, so the
  arm leg costs roughly what the x86 leg does. **The Docker images are
  still `amd64` only** — see [`docs/docker.md`](./docs/docker.md) for why
  that half is harder.
- **An opt-in public asset mirror.** The release tarballs live on a
  private repo, so fetching them needs a GitHub token. The publish
  workflow can now mirror them to a public S3-compatible bucket on every
  tag; it is **inert until an operator configures a destination**, so this
  changes nothing about a release until it is turned on. (The
  mirror was removed when otisk went public.)

### Changed

- **`GET /render/jobs/{id}/result` serves the media type the render
  produced** instead of a hard-coded `application/pdf`. Unchanged for PDF
  jobs; it is what lets the async route offer raster at all.
- **`gpx --version` reports the engine version**, not the crate's Cargo
  version. It printed `gpx 0.0.0` — the workspace placeholder — so a
  released `gpx` tarball had no way to say what it was.
- The `415 unsupported_format` body now names the wider accepted set
  (`pdf, png, jpeg`), and a raster format on a route that cannot produce
  it points at the one that can.

### Fixed

- **The raster encode no longer runs on the async runtime thread.** A
  25-megapixel PNG compression is real CPU work; doing it on the reactor
  stalled every other connection the worker thread was driving. It now
  runs on the blocking pool, and the page ceiling is still checked first,
  so an over-ceiling render never pays for an encode that is discarded.
- **A `workflow_dispatch` build no longer stamps the branch name as the
  version.** The stamp export ran unguarded, so a dispatch from `main`
  produced an artifact reporting `engine_version: "main"` — a
  plausible-looking answer that is not a version. It is now tag-guarded
  and falls back to `<cargo-version>+dev`. Present since v1.6.0.
- **The release pipeline now verifies the version stamp landed**, by
  running each built binary and comparing what it reports (aarch64 under
  `qemu-user`). v1.6.1 fixed the *instance* of unstamped tarballs; this
  catches the *class*, including the new way `cross` introduces — it
  passes only whitelisted env vars into its container, and `option_env!`
  treats the resulting empty value as absent.
- Documentation no longer instructs readers to create an `NPM_TOKEN`
  secret; npm publishing moved to OIDC trusted publishing and no release
  credential is stored at all.

## [1.6.1] - 2026-08-13

Release-plumbing fix. **No engine change** — the renderer, the public API
and the `wasm_parity` corpus are all untouched, and a v1.6.0 render is
byte-identical on v1.6.1. Upgrade only if you rely on the version the
server reports.

### Fixed

- **The static binaries now report their version.** v1.6.0's release
  tarballs were built without the version stamp, so `gpx` and
  `otisk-server` reported `1.1.0+dev` / `unknown` from the tarball while
  the Docker images and `@otisk/preview` reported `1.6.0` correctly. A
  binary (non-image) deployment therefore could not participate in the
  native↔WASM parity assertion that v1.6.0 added `/healthz` reporting for.
- **An empty version variable no longer erases the version.**
  `option_env!` reports a variable set to `""` as `Some("")`, so a build
  path that passes it through unconditionally — a Docker `ARG` defaulting
  to empty, a workflow expression yielding `''` off a tag — made the
  engine report an *empty* version string rather than falling back to
  `<cargo-version>+dev`. Empty now counts as absent.

## [1.6.0] - 2026-08-13

Consumer-integration release. Every item here comes from
GH #19 — feedback
from a platform that renders the same compiler output twice, through
`@otisk/preview` in the browser and `otisk-server` for the print PDF, and
depends on native↔WASM byte parity to make the preview trustworthy.

The theme is that the engine could not be **told about resources**, so
callers inlined everything into the document: design tokens flattened to
literals, fonts base64'd into CSS, images base64'd into `<svg><image>`.
Each inlining step is lossy, easy to forget on one render path and not
another, and unverifiable from the output. Five changes remove the need
for all of it.

Minor, not patch: `var()` now resolves per element, so a document that
redefines a custom property under a second selector renders **differently
— correctly, but differently**. The public surface grows by **16 items with
zero removals**, and the `wasm_parity` byte-identity corpus is untouched, so
nothing that compiles against v1.5.0 needs to change.

### Breaking

- **`GET /healthz` returns JSON**, not the bare string `ok`. Anything
  parsing that body must be updated; probes keying off the status code
  (including the container `HEALTHCHECK`) are unaffected.
- **Custom properties cascade.** `.a { --c: red } .b { --c: green }` used
  to paint *every* `var(--c)` green — the last declaration in source order
  won for the whole document. Each element now resolves against its own
  cascaded map. Documents relying on the old global-substitution behaviour
  will render differently; documents declaring one palette on `:root` —
  the overwhelmingly common shape — are unchanged.
- An unresolvable `var()` is now invalid at computed-value time (CSS
  Variables 1 §3.2): the property falls back to inherited/initial rather
  than to an earlier declaration. `color: blue; color: var(--undefined)`
  is no longer blue.

### Added

- **Font registry.** `EngineBuilder::with_font(family, bytes)` /
  `with_font_dir(dir)` make bytes usable without an `@font-face` rule, from
  HTML text and SVG `<text>` alike. Weight and style are read from each
  face's own metadata. Precedence is **author `@font-face` > registered >
  bundled**, so registration provisions and never overrides a document, and
  the OS/2 `fsType` check applies exactly as it does to an `@font-face`
  load.
- **`OTISK_FONT_DIR`** — server-side font provisioning, read once at boot.
  `otisk-server` previously had no font story at all.
- **`OtiskEngine` WASM handle** (`registerFont` / `pageCount` /
  `renderPageRgba` / `renderPdf`). Fonts live on the handle, so the
  paginating and rasterising calls **cannot** be given different font sets
  — a drift that silently moved page breaks. The free functions are
  unchanged.
- **`store_output`** on `POST /render` writes the PDF to the object store
  and answers `{ sha256, bytes, key }`. With the `s3` backend the artifact
  lands in the caller's bucket instead of travelling through their runtime.
- **Engine version reporting** — `otisk::ENGINE_VERSION` /
  `ENGINE_BUILD`, surfaced on `/healthz` and as the WASM `engineVersion()`
  / `engineBuild()` exports. Both halves read one constant, so they cannot
  drift from each other. Assert on `build`: two builds of one tag share a
  version but not necessarily bytes.

### Fixed

- **SVG `<image href="url">` never reached the asset resolver**
  (GH #18).
  `usvg::Options::image_href_resolver` was never set, so usvg's default
  applied — its `data:` arm decoded in-process while its string arm
  resolved a filesystem path, which means nothing in a hermetic engine and
  nothing at all under WASM. Measured per carrier, `<img src>` and
  `background-image` already worked; the SVG carrier painted **zero**
  pixels. Now resolved through `AssetResolver::resolve`, so the `data:`
  interception and the deny-by-default egress posture are unchanged and a
  refused href fails closed.
- **An unresolvable SVG `<image>` is reported.** usvg drops one silently,
  which is how the above reached a user as "the image is just blank". It
  now raises the same `E0011 ImageLoadFailed` an HTML `<img>` failure does.
- **SVG `<text>` could not see a CSS family alias.** `fontdb` names each
  face from its own `name` table, so a face a document called `Brand`
  painted nothing while the same face requested by its real family painted
  fine. Each face is now also exposed under the family the engine knows it
  by, appended so the face's own primary name is unchanged.
- **Inline `style="color: var(--c)"`** resolves against variables
  inherited from `:root` or any ancestor. The attribute was previously
  harvested as its own text buffer and could only see variables declared
  in the same attribute.

### Changed

- `StoreKey::object_path()` is now the single definition of the object
  store layout; the S3 backend derives its `ObjectPath` from it, so the
  path written and the path reported to a caller cannot diverge.

### Known limitations

- `var()` inside `@page`, `@font-face`, `@color-profile`, `@spot-color`
  and `@endnotes` has no element to resolve against and still resolves
  against the stylesheet-global declarations. Declare those on `:root`.
- CSS generic families (`serif`, `sans-serif`, `monospace`) still do not
  resolve inside SVG `<text>`; name the family explicitly. This mirrors the
  engine's documented generic-family gap on the HTML side.
- `store_output` assumes the `s3` backend — there is no
  `GET /assets/{sha256}` route to fetch an artifact stored on the memory or
  disk backends.

## [1.5.0] - 2026-08-12

Two lanes and a set of engine fixes. **PDF/A-2b** joins PDF/X-4 as a
selectable conformance target, and `otisk-server` gains everything
needed to expose the engine to **third-party callers** — key→tenant
identity, job ownership, render fairness, rate limits and quotas, and
per-tenant asset isolation.

Minor (not patch) because line breaking changes: an infeasible
Knuth–Plass paragraph is now rescued with bounded emergency stretch
instead of falling back to unbounded greedy breaking, which moved **22
visual goldens**. The other output-affecting fixes — colour-space
gating on the OutputIntent, and flex/grid items establishing their own
formatting context — moved none, because no fixture exercised the
combinations they correct. The public surface grows by **40 items with
zero removals** (`public_api.snapshot`, 3586 → 3626 lines) and the
`wasm_parity` byte-identity corpus is untouched, so nothing that
compiles against v1.4.0 needs to change.

Scope note: entries below cover `otisk-server` and `gpx` alongside the
`engine` / `engine-wasm` crates this file was originally scoped to. The
SemVer contract in [`docs/versioning.md`](./docs/versioning.md) §1.1
still covers the engine crates only; the server's HTTP surface is
versioned with the tag and governed by its own stated policy —
[`docs/versioning.md`](./docs/versioning.md) §1.5 (a break may ship in a
minor, is always listed here under `Breaking`, and bumps the
`http_surface_revision` reported by `GET /healthz`).

### Added

- **PDF/A-2b conformance target.** A `ConformanceTarget` carrier
  threaded end-to-end selects PDF/A-2b (ISO 19005-2) instead of
  PDF/X-4; A-2b document identity (`pdfaid:part` / `conformance`, the
  `/GTS_PDFA1` OutputIntent subtype, no `pdf:Trapped`) is emitted, the
  engine's self-preflight is conformance-aware, and conformance is
  gated in CI against veraPDF's **native** `-f 2b` profile. The two
  targets are mutually exclusive by construction — a file cannot claim
  both. PDF/X-4 remains the default and is byte-unchanged.
- **Baseline grid** via `line-height-step`: line boxes snap to a
  document-wide rhythm.
- **Facing-page baseline register**: recto and verso pages share one
  grid, so text aligns across a spread.
- **`break-before: recto | verso`** with automatic blank-page
  insertion — chapter openings land on the side they were asked for.
- **`gpx` reports engine diagnostics** and carries an exit-code
  contract, so a degraded render (missing font, unresolved ICC) is
  visible instead of silent.
- **`otisk-server`: third-party access.** API keys map to tenant
  identities (`<keyid>:<tenant>:<secret>`, constant-time selection);
  async jobs are owned by the submitting tenant and invisible to
  others; the render pool is shared per tenant instead of
  first-come-first-served; per-tenant rate limits and quotas refuse
  excess volume with `429`/`403` and report live usage in `X-Quota-*`
  headers; and asset keys are namespaced per tenant. All of it is
  inert unless more than one tenant can authenticate, so
  single-trust-domain deployments are unaffected.
- **`otisk-server`: opt-in completion webhooks** for async jobs, behind
  a deny-by-default egress allow-list with DNS-rebinding protection.
- **`otisk-server`: `OTISK_MAX_PAGES`**, the service page ceiling
  (default 100, the engine's own limit). Raising it raises the engine
  bound, making book-length output reachable.
- The published `otisk-server` image and release tarballs are now built
  with the **`s3` feature**, so `OTISK_STORE_BACKEND=s3` (S3 /
  Cloudflare R2 / MinIO and any S3-compatible endpoint) works without
  a rebuild. The crate's default feature set still pulls no cloud SDK.

### Changed

- Line breaking changes for paragraphs Knuth–Plass previously declared
  infeasible; 22 visual goldens were re-baselined. Documents that never
  hit that path are unaffected.
- `OTISK_API_TOKENS` accepts a three-field `<keyid>:<tenant>:<secret>`
  form alongside the bare secret. Both pre-existing modes — unset
  (auth off) and a flat token set — behave exactly as before, and the
  forms may be mixed, so keys can be qualified incrementally.

### Fixed

- **Separation alternate colour spaces are gated on the OutputIntent.**
  A spot colour whose alternate space contradicts the declared output
  intent is no longer emitted.
- **SVG colour-space objects are gated on the OutputIntent**, closing
  the same defect class in the two SVG paths.
- **Flex and grid items establish an independent formatting context.**
  Margins no longer collapse through a flex or grid item, per CSS
  Flexbox §3. The repro's child painted at 39 px where Chrome puts it
  at 86; it now paints at 87 (a 1 px raster offset).
- **An infeasible Knuth–Plass paragraph is rescued with bounded
  emergency stretch** rather than falling back to unbounded greedy
  breaking. The old fallback assumed infeasibility meant a single
  overlong word; it fires on ordinary Czech prose.
- **`otisk-server`: an over-long render is refused, not truncated.**
  The engine truncates at its page limit rather than erroring, and the
  server only counted pages when a tenant quota was set — so a document
  past the ceiling returned `200` with a well-formed but **incomplete**
  PDF that the caller could not detect. It is now `403`
  (`page_limit_exceeded`, or `quota_pages_exceeded` when a tenant quota
  binds) and the partial PDF is never returned.
- **`otisk-server`: the page-count reader no longer goes blind on long
  documents.** It searched a fixed 512-byte window for `/Count`, but
  `/Kids` grows ~9 bytes per page and is emitted first, so past roughly
  60 pages the count was unreadable and the ceiling silently stopped
  being enforced. This had made the page quota inert since it shipped.

### Security

- Third-party callers are isolated from one another across every
  dimension the server exposes: identity, async job visibility, render
  capacity, request and storage volume, and the content-addressed asset
  keyspace. A `HEAD /assets/{sha}` probe answers only for the caller's
  own namespace, so a tenant holding a candidate document can no longer
  confirm another tenant uploaded it.
- Job callback URLs pass a name gate and an address gate, connect to
  the address validated at submit (no DNS-rebinding window), and never
  follow redirects.

### Upgrade notes

- **Multi-tenant deployments with an existing populated asset store**:
  `OTISK_ASSET_ISOLATION` defaults to `auto`, which namespaces keys as
  soon as more than one tenant can authenticate. Blobs already written
  to the shared keyspace are invisible to namespaced reads. There is no
  migration tool yet — either let clients re-upload (a `422` names the
  missing hashes and the store is content-addressed, so this is
  self-healing) or pin `OTISK_ASSET_ISOLATION=off` to keep the shared
  keyspace and accept the disclosure it documents.
- **Callers relying on a truncated PDF** for documents past the page
  ceiling now receive `403`. Nothing should be relying on this, but the
  status change is observable.

## [1.4.0] - 2026-07-22

GH issue #16 (raster-preview images blank / `height: 100%` collapse),
reported from a template renderer built on it. Two engine fixes
shipped via PR #17: the raster preview's documented SVG no-op is
replaced with a real `resvg` render pass, and percentage heights now
resolve against definite containing-block heights instead of collapsing
to zero. Minor (not patch) because the layout fix changes the rendered
output of documents that use percent heights under definite-height
parents — the affected renders previously drew those boxes at zero
height.

### Fixed

- **Percentage heights resolve against definite containing blocks**
  (GH #16 companion). `height: N%` (and `min-height` / `max-height` /
  `calc(N% ± offset)`) on a non-replaced box now resolves at
  taffy-bridge build time when the containing block's content height is
  definite — explicit length, or a percent chain rooted in one — so a
  `height: 100%` child of an absolutely positioned parent with explicit
  dimensions fills it instead of collapsing to zero. Absolutely
  positioned boxes forward `percent()` to taffy and resolve against
  their positioned-ancestor CB (including through static intermediates
  via the Issue 353 re-parenting). Indefinite containing blocks keep the
  CSS 2.1 §10.5 `auto` computation — zero drift across the fixture
  corpus. Flex items' percent heights remain the documented follow-up.
- **SVG images paint in the raster preview** (GH #16). The
  `raster-preview` backend now renders `DecodedImage::Svg` carriers via
  `resvg` at the destination device size, so `<img src="*.svg">`,
  `background-image: url(*.svg)`, SVG `data:` URIs, and inline `<svg>`
  all paint instead of the former documented no-op. The pass reuses the
  usvg/resvg/tiny-skia versions svg2pdf already ships, so the WASM
  bundle grows only by the render call itself.

## [1.3.0] - 2026-07-11

Full-codebase review sweep (PR #15): every pipeline surface was audited
and the accepted findings applied. Highlights: the preview↔final option
vocabulary and the naive CMYK conversion each collapse to a single
source of truth, the raster preview surfaces the same diagnostics as
the PDF render, the render semaphore's memory claim is now genuinely
byte-aware, and the `gpx` CLI can finally emit the FOGRA39/SWOP
PDF/X-4 output the engine exists for. Large-file structural refactors
(`assemble.rs`, `pipeline.rs`, `inline.rs`) are pure code motion,
verified byte-identical against the SHA-parity and visual-regression
gates.

### Added

- **Raster preview diagnostics parity.** New `RasterPreview { page,
  diagnostics }` and `Engine::render_page_rgba_with_diagnostics`
  (`raster-preview` feature): the preview path now surfaces the same
  front-end diagnostics (font-load `E0004`, Issue-414 color-profile
  failures, unknown-property/@page/image/SVG warnings) the PDF render
  reports — previously it silently discarded them. Fatal conditions
  already erred identically (shared front-end); tests now lock the
  parity. `render_page_rgba` is unchanged and byte-identical.
- **Shared lenient option parsers.** `ColorProfile::parse_lenient` /
  `PreflightLevel::parse_lenient` (otisk-options) and
  `Orientation::parse_lenient` / `PageSize::parse_lenient`
  (otisk-geom) are the single accepted-spellings tables; the HTTP
  server and the WASM surface both delegate, so the preview↔final
  vocabulary can no longer drift. Accepted spellings and error bodies
  are byte-identical to 1.2.0.
- **`gpx`: `--color-profile`, `--page-size`, `--orientation`,
  `--preflight`.** The CLI was the only surface locked to sRGB; it now
  drives the same builder options as the server and WASM, via the
  shared parsers. Bad values exit 2 listing accepted spellings.
- **`otisk-server`: byte-aware render admission.** The render
  semaphore bounded concurrency count only; peak asset-copy memory was
  `renders × largest asset set`. A KiB-denominated budget semaphore
  (`OTISK_MAX_RENDER_ASSET_BYTES`, default = `OTISK_STORE_MAX_BYTES`)
  now reserves each job's total referenced-asset bytes before copies
  are materialised, sync and async alike. A job whose assets alone
  exceed the whole budget fails deterministically with `413
  render_assets_too_large`; a store outage during pre-validation is a
  `503` (previously a false `422`).
- **Linux release binaries.** `v*` tags now attach static
  `x86_64-linux-musl` tarballs of `gpx` and `otisk-server` (plus
  SHA-256 checksums) to the GitHub Release — same `gpx-release`
  profile, `--locked` build, and default feature set as the Docker
  images, runnable on any distro without a glibc floor.
- **`otisk-color`: canonical naive-CMYK policy tier functions.**
  `naive_rgb_to_cmyk` (raw formula), `naive_rgb_to_cmyk_guarded`
  (compute tier), `naive_rgb_to_cmyk_pdf` (emit tier), `round_milli`,
  and `F32_EPS` — six drifted copies of the formula and three of the
  rounding helper across the workspace now delegate to these.

### Changed

- **PDF byte output: emit-tier CMYK values sit on the 0.001 grid.**
  Gradient shading dictionaries, spot-color fallback tint transforms,
  and shadow-pixel K now receive the same `round_milli` byte-stability
  rounding the content stream always had (previously they emitted raw
  f32). Per `docs/versioning.md` §1.2 the exact byte sequence is
  outside the SemVer contract, but consumers pinning output hashes
  should re-baseline: observed drift is confined to CMYK gradient
  fixtures (max pHash distance 2, diff ratio 0.40%); no engine golden
  changed. The compute-tier epsilon black-guard is likewise unified
  (`k >= 1.0 - F32_EPS`, inclusive — the color-mix path previously
  used a strict band, differing only at the exact boundary value).
- **`otisk-server`: the worker queue is a real MPMC channel**
  (`async-channel`) instead of workers locking a shared
  `Mutex<mpsc::Receiver>`. Bounded capacity, `429` rollback-on-full,
  zero-worker accept-until-full, shutdown drain, and TTL failover are
  observationally unchanged.
- **Structural refactors, byte-identical by gate:** the duplicated
  pipeline front-end collapsed into one `build_layout_artifacts`
  (render and raster preview now agree by construction, not by
  parallel maintenance); `otisk-page`'s 14.5k-line `assemble.rs` split
  into eight submodules with `inject_pending_clip` hoisted and the two
  `column_layout.unwrap()` sites made compiler-enforced;
  `Item::Box::glyph_indices` is a `Range<usize>` (one heap allocation
  per text cluster removed from the hottest layout loop); font
  design-unit→pt scaling centralised on `FontFace` accessors;
  `ParagraphFeatures::detect` and `shape_segments_to_clusters`
  extracted from the two largest inline-layout functions;
  `resolve_column_widths` and `measure_cell_heights` extracted from
  `try_layout_table`.

### Removed

- **`otisk-server`: dead fallible store plumbing.** The never-called
  `AssetStore::try_get`/`try_contains` (~8 forwarding sites) are
  gone; in their place a required fallible `size` probe (memory peek,
  disk stat, S3 HEAD) actually feeds byte admission and the S3
  reachability probe. `try_put` is unchanged. (`otisk-server` is not
  a published crate; Docker consumers are unaffected.)
- **`otisk-style`: `collapse_color`,** dead since Issue 98.

### Fixed

- **`EngineBuilder::with_color_profile` rustdoc** no longer claims the
  selection is a Phase-1 no-op — it has driven the PDF/X-4
  OutputIntent since Issue 74. The `engine-wasm` comment claiming
  `ColorProfile` is `#[non_exhaustive]` (it is deliberately
  exhaustive) is also corrected.
- **`otisk-style`: property-dispatch guard tests.** New exhaustive
  tests enumerate the property table from `parse_property`'s own
  source and assert (a) no property parses to `Unknown` and (b) every
  value-bearing property is wired into the css-wide-keyword groups
  with `inherit`/`initial` round-tripping through `compute()` — the
  two failure modes the per-property match statements cannot
  compiler-enforce.

## [1.2.0] - 2026-07-03

`otisk-server` hardening from a full crate review (PR #13). Highlights:
the render semaphore now genuinely bounds peak asset-copy memory (asset
bytes are materialised only under a permit, sync and async alike), the
async job queue is bounded with `429` backpressure, a failed durable
write is a `503` instead of a lying `201` (new fallible `try_put`, plus
fsync in the disk CAS), stale in-flight jobs self-heal, and every
non-2xx now carries the structured JSON error body. Engine and
`engine-wasm` are unchanged — this release carries the server fixes.

### Added

- **`otisk-server`: bounded async-job queue with backpressure.** The job queue
  is now capped by `OTISK_JOB_QUEUE_MAX` (default 64); a submit that finds it
  full is rejected with a structured `429 queue_full` and creates no job.
  Queued jobs also no longer hold asset bytes — a job carries only its pinned
  hashes + sources, and the asset copies are materialised by the worker *after*
  it acquires a render permit (the sync route gained the same ordering), so the
  render semaphore now genuinely bounds peak asset-copy memory.
- **`otisk-server`: in-flight job TTL.** A `queued`/`running` job whose worker
  never delivers a verdict (worker death, restart mid-render) fails over to
  `failed` ("lost — resubmit") after `OTISK_JOB_INFLIGHT_TTL_MS` (default 1 h)
  instead of polling as in-flight forever.
- **`otisk-server`: fallible `AssetStore::try_put`.** `PUT /assets` now answers
  `503 store_unavailable` when the durable backend (disk/s3) cannot persist the
  bytes — previously it answered `201` and warmed the hot cache, so the upload
  silently vanished on cache eviction or restart. The tiered store no longer
  warms its cache on a failed backing write, and the Issue-444 durable-result
  fallback keys off `try_put` (a post-`put` `contains` probe was always
  answered by the just-warmed cache and could never observe the failure).

### Changed

- **`otisk-server`: every non-2xx now carries the structured JSON error body.**
  The `413` for an over-cap body and the `400` for malformed JSON previously
  leaked axum's plain-text defaults past the documented `{ error, message }`
  contract; new `ApiJson`/`ApiBytes` extractors route them through the central
  error map.
- **`otisk-server`: the engine's `max_render_seconds` is aligned to
  `OTISK_RENDER_TIMEOUT_MS`.** The HTTP timeout only detaches the response — it
  cannot cancel a synchronous render — so the engine's own wall-clock limit is
  what actually stops a runaway render and frees its semaphore permit. It
  previously stayed at the engine default (30 s) regardless of the configured
  HTTP timeout.
- **`otisk-server`: async-job ids are now random** (16 bytes from the OS
  CSPRNG) instead of counter-plus-timestamp — unguessable, and collision-free
  across restarts.
- **`otisk-server`: the in-memory LRU store is O(1) amortised** (generation-
  stamped lazy recency queue) instead of a linear scan per get/put, and an
  inline async-job result is collected as a refcounted `Bytes` view instead of
  copying the whole PDF per collect.

### Fixed

- **`otisk-server`: the disk CAS now fsyncs before renaming.** Without it a
  power loss could leave a truncated file under the content-address name —
  and since reads never re-hash, the corrupt asset would be served as valid
  into a print-ready PDF. The shard directory entry is synced best-effort
  after the rename.

## [1.1.6] - 2026-06-29

### Changed

- **npm publish (`@otisk/preview`) now uses OIDC trusted publishing** instead of
  a long-lived `NPM_TOKEN` secret (which had lapsed, failing the 1.1.5 npm
  publish with `ENEEDAUTH` — Docker images shipped, the npm package did not).
  The `wasm` publish job requests a GitHub OIDC token (`id-token: write`) that
  npm exchanges for a short-lived, single-publish credential, and attaches build
  provenance automatically. First successful npm publish of the 1.1.x engine
  feature set (CSS Grid + gradients; see [1.1.4]); engine bytes unchanged.

## [1.1.5] - 2026-06-29

### Fixed

- **`@otisk/preview` npm bundle builds again (wasm-opt feature mismatch).**
  Modern stable Rust emits the wasm 2.0 feature set (bulk-memory, sign-ext,
  nontrapping-float-to-int, …) by default, but wasm-pack's `wasm-opt -O` pass
  validated against the MVP set and aborted (`Bulk memory operations require
  bulk memory`), so the v1.1.4 publish shipped the Docker images but failed to
  publish the npm package. `crates/engine-wasm` now passes `-all` to `wasm-opt`
  (binaryen ≥ 117), enabling the full feature set the bundle's target browsers
  already support. Engine behaviour and the published WASM API are unchanged —
  this carries the same engine features as 1.1.4 to npm.

## [1.1.4] - 2026-06-29

Engine + server feature accumulation since v1.1.3. Highlights: CSS Grid
layout (Issue 438); full CSS gradient backgrounds — linear (439), radial
(440), multiple comma-list layers (441) and conic (446); and the
otisk-server build-out — shared/disk + S3/R2 asset stores (435/442),
bearer-token auth (436 Step 1), the async job path (437) and a durable
job-result store (444). See the entries below for the full list.

### Added

- **Paletted PNGs embed as `/Indexed`; 1/2/4-bit grayscale as
  `/DeviceGray` at source depth (Issue 360).** Colour-type-3 PNGs
  are no longer expanded to 24-bpp `/DeviceRGB`: the PLTE palette
  and the packed index plane embed verbatim as
  `/ColorSpace [/Indexed [/ICCBased <ref>] <hival> <palette>]` with
  `/BitsPerComponent` 1/2/4/8 per the source (`DecodedImage::Indexed`),
  and low-bit grayscale embeds as `/DeviceGray` at the source bit
  depth (`DecodedImage::LowBitGray`). Measured on representative
  fixtures: a 96×96 8-bit palette logo −49.5% PDF bytes, a 512×512
  one −65.8%, a 256×256 1-bit scan −91.4%, a 4-bit ramp −33.0%.
  PNGs with a `tRNS` chunk keep the RGBA + `/SMask` expansion path
  (documented v1 choice — byte-identical output); gray PNGs whose
  Issue 358 treatment requires sample conversion fall back likewise,
  while paletted PNGs with `gAMA`/`cHRM` stay `/Indexed` with the
  conversion applied to the palette entries. 8-bit RGB / RGBA /
  grayscale PNG output is byte-identical to the previous release.

- **PNG `gAMA` / `cHRM` / `sRGB` chunk support + gray `iCCP`
  handling (Issue 358).** PNGs that declare a non-sRGB sample
  encoding via `gAMA` (file gamma) and/or `cHRM` (primaries + white
  point) are now converted to sRGB-encoded samples at decode time —
  γ-decode, RGB→XYZ via the declared primaries, Bradford adaptation
  to D65, XYZ→linear-sRGB, sRGB-encode — so the bundled sRGB profile
  the PDF tags them with is truthful (previously a linear-gamma PNG
  shipped its linear samples tagged as sRGB: a severe silent tone
  shift in PDF/X-4 output). Precedence follows the PNG spec
  (`iCCP` > `sRGB` > `gAMA`/`cHRM` > untagged); an `sRGB` chunk (or
  sRGB-equivalent `gAMA`/`cHRM` values within a documented tolerance)
  is a byte-identical no-op. The conversion math is a deterministic
  pure-Rust kernel (fixed-order IEEE f64 + integer LUTs, no libm
  transcendentals) so native and WASM produce byte-identical output.
  Grayscale PNGs with a Gray (`/N 1`) embedded ICC profile no longer
  lose the profile silently: the profile's `kTRC` tone curve is
  applied at decode (gray → sRGB neutral) and the image is tagged
  with the bundled sRGB profile; profiles without a parsable tone
  curve surface the new `W0026` `ImageGrayProfileDropped` warning
  (EN + CS) instead of disappearing silently.

- **Percentage margins and padding (Issue 357).** `margin: 25%` /
  `padding: 10%` on block-level boxes now resolve against the
  containing block's **width** per CSS 2.1 §8.3/§8.4 (the vertical
  sides resolve against the width too) instead of being silently
  dropped at compute time. The computed style carries a new
  `PercentEdges` sidecar (`ComputedStyle::{margin,padding}_percent`);
  layout forwards the percents to taffy as
  `LengthPercentage::percent` and harvests the used values into
  `LayoutTree::used_edges` for the engine-side passes (margin
  collapse, auto margins, float placement, emit-side insets).
  Percent edges on inline, inline-block and table-internal boxes
  remain unsupported (resolved to 0) and now surface the new
  `W0025` `PercentEdgeUnsupportedContext` warning (EN + CS) instead
  of disappearing silently.

- **Auto-generated table of contents + `target-counter` folios
  (Issue 329).** Mark body headings with `otisk-toc` and add an
  `otisk-toc-list` container; the engine generates one entry per
  heading — title pulled from the heading (no duplication), folio
  resolved post-layout via the new `target-counter(<target>, page)`
  support (CSS GCPM 4 §5). Optional `otisk-toc-label` overrides the
  TOC text; `otisk-toc="N"` sets the nesting level (`.otisk-toc-level-N`
  class). Bespoke entries are still hand-authored anywhere with
  `<a href="#x">` + `target-counter`. New UA defaults render a usable
  TOC with zero author CSS. See `examples/czech-book`.
- **`font-optical-sizing: auto` drives the `opsz` axis (Issue 325).**
  When the resolved variable font carries an `opsz` axis and optical
  sizing is `auto` (the initial value), the used `font-size` (pt) is
  threaded into the `opsz` axis — clamped to the axis range — at both
  shaping and PDF instancing, so large text gets the display-optimised
  optical instance and small text the text-optimised one with no author
  CSS. An explicit `font-variation-settings: "opsz" …` wins; `none`
  disables it. Byte-identical for every font without an `opsz` axis.

### Fixed

- **Fixed-height `overflow: hidden` boxes no longer leak their
  hidden content onto phantom pages (Issue 363).** Content of an
  `overflow: hidden` box that lies fully below the box's clip edge
  used to keep flowing through the multi-page strip: it allocated
  pages (the audit probe — a 200pt box with ~2270pt of lines —
  rendered 5 pages instead of 2) and painted there UNCLIPPED,
  because the per-page clip snapshots only covered pages that
  existed when the container was visited; `pdftotext` could extract
  text the author explicitly hid (Prince 14.1 parity). Lines and
  boxes that start at/below the innermost open clip bottom are now
  culled at fragment-collection time (they can never be visible per
  CSS Overflow 3 §2.1), the page slot-ensure is clamped to the clip
  edge, and — belt-and-braces — every page a clipped subtree touches
  now receives its `ClipBegin`: pages allocated after the
  container's visit get the envelope around their whole fragment
  list, and the container's OWN line content is wrapped when it
  overflows (the line straddling the clip bottom is clipped to the
  visible sliver instead of painting whole). Auto-height
  `overflow: hidden` boxes (BFC wrappers) are unaffected — nothing
  lies below an auto-height content edge. Documents without
  overflowing fixed-height hidden boxes are byte-identical.

- **GPOS placement offsets are no longer dropped at glyph emit
  (Issue 362).** The shape pass read only `x_advance` from
  rustybuzz's glyph positions, so every GPOS `x_offset`/`y_offset` —
  combining-mark attachment, cursive attachment, GPOS-implemented
  `sups`/`subs` — was silently discarded: a combining caron floated
  one full advance to the right of its base, and Arabic marks
  (shadda, fatha, …) piled up at the baseline pen position (Prince
  14/14.2 parity: "OpenType positioning", "reordered Arabic marks").
  `GlyphFragment` now carries the offsets on two dedicated fields
  (`gpos_x_offset_pt`/`gpos_y_offset_pt`) applied at paint time only
  (`Tm` operands in the PDF emit, pen translation in the raster
  preview) per HarfBuzz semantics — they never enter advance,
  cluster width or justification math. The margin-box shaper and the
  footnote continuation-marker shaper thread the offsets the same
  way. Documents whose shaping produces zero offsets (all
  precomposed Latin/Czech text with the bundled fonts) are
  byte-identical.

- **Flex wrap rows no longer tear across page boundaries (Issue
  361).** A `flex-direction: row; flex-wrap: wrap` container taller
  than a page fragmented its items individually in document order, so
  a wrap row whose first item fit the page but whose second straddled
  got torn — item A on page N, item B on page N+1, row alignment
  broken. Each flex LINE is now a keep-together unit (Prince 15
  parity: "fragmentation for multi-line flex row containers"): row
  membership is derived from taffy's computed item geometry (items
  sharing a cross-axis band), and a straddling row moves whole to the
  next page top via the Issue 316 bounce rule — a row taller than a
  page is bounced at most once (top-aligned on a fresh page) and then
  splits as a last resort, so pagination always terminates.
  `flex-wrap: nowrap` containers and column-direction flex keep the
  pre-361 generic fragmentation (documented v1 scope); documents
  without page-crossing wrap rows are byte-identical. Relatedly, the
  taffy measure closure now answers `AvailableSpace::MinContent` with
  the real intrinsic min-content width (longest unbreakable unit)
  instead of `0`, so `flex-shrink` can no longer compress a text flex
  item below its longest word (CSS Flexbox 1 §4.5 automatic minimum
  size).

- **Page-spanning multi-column container left blank pages before its
  next sibling (Issue 359).** A multi-column container's taffy strip
  height was the UN-balanced single-column stack of its children (N×
  the painted, column-compacted extent), so every sibling after a
  page-spanning container inherited a flow position pages past the
  last painted column — the Prince 15 parity audit's probe showed
  three fully blank pages between a 4-page multicol and its `after`
  paragraph. The splitter's balanced height (the same run the paint
  pass consumes — orphan/widow/keep forced breaks and `column-span`
  bands included) now feeds back into the strip: the container's rect
  is pinned to the balanced extent and the flow below it re-stacks, a
  partially-filled overflow batch bills its painted fill instead of a
  full column height, multicol descendants inherit the container's
  flow offset (instead of running break heuristics on phantom strip
  positions), and the page-extent probe clamps descendants to the
  container's band. Containers with an authored `height`, or with
  in-flow block content the column model does not re-route (replaced
  elements, tables, fixed-height blocks), keep the taffy strip height.
  Byte-identical for documents without multi-column content and for
  the repo's single-page multicol fixtures (full HEAD-baseline sweep:
  96 fixtures/examples, zero byte diffs).

- **Orphans/widows: one-line stranded across a page boundary.** When the
  pagination bounced a paragraph (or shifted a line-split tail) onto the
  next page to satisfy `orphans` / `widows`, it targeted the boundary
  exactly; `f32` rounding then left the block ~1 ULP short and the page-
  assignment floor stranded its first line on the previous page — a
  one-line orphan visible throughout a long document. The bounce/shift
  now overshoots the boundary by a sub-typographic 0.01 pt so it floors
  onto the intended page. Byte-identical for documents without an
  orphan/widow bounce.

Future Phase 9 work (the SVG CMYK / font dedup / cascade-fonts / svg2pdf
upstream-bug carry items logged in `docs/phase8-report.md` §9 +
the carried-over Phase 7 items 129.B / 131.B / 136.B / 136.C +
144 / 146 / 147 / 148) lands here as it ships.

---

## [1.1.0] - 2026-05-24

**v1.1 release.** Phase 8 SVG support shipped. All 8 planned
issues (250-257) landed in 2 days (2026-05-23 audit + 2026-05-24
implementation), a dramatic compression from the original 20-issue
/ 4-6-week scope after the Issue 250 audit
(`.plans/pdfx4-engine/audits/phase-8-svg-spike.md`) reframed the
phase from "build a vector SVG → PDF emitter" to "vendor + integrate
the Typst team's `svg2pdf` crate". The crate version moves
`1.0.0` → **`1.1.0`** — a SemVer 2.0.0 minor bump (purely additive
surface; no breaking API changes). See
`docs/phase8-report.md` for the full
closure record.

### Added

- **Four new HTML/CSS surfaces accept SVG bytes end-to-end** —
  each routes through `usvg::Tree` parse + `svg2pdf::to_chunk`
  Form XObject emit + page resource registration as `/IM<n>`:
  - `<img src="*.svg">` (Issue 253; 4 visual fixtures
    `img_svg_{logo,chart,with_text,object_fit}`)
  - `background-image: url(*.svg)` (Issue 254; 2 visual fixtures
    `bg_svg_{single,repeated}`; caught + fixed a critical
    stale-`tail_alloc` bug in
    `allocate_full_with_backgrounds_and_links` as a side effect)
  - `content: url(*.svg)` in pseudo-elements (Issue 255 — closes
    Phase 5 DEVIATIONS 108.A for the SVG carrier; **zero engine
    source changes** — the Phase 8 spec hypothesis held; the
    Issue 134 helper from Phase 6 already routed pseudo-element
    URLs through the URL-keyed dedup cache, and the assemble
    pass's `Fragment::Image` path handles `DocumentImage::Svg`
    symmetrically with the raster carrier)
  - Inline `<svg>` in HTML (Issue 256 — new `Box::Svg` variant +
    `SvgViewport::intrinsic_size`; 1 visual fixture
    `inline_svg_block`; 15 unit tests for the viewport + attribute
    parsers)

- **Vendored `svg2pdf` crate at `crates/svg2pdf/`** (Issue 251;
  upstream commit `6e59bef`, version `0.14.0-vendored.0`;
  MIT / Apache-2.0 dual-licensed with attribution per
  `crates/svg2pdf/NOTICE` / `NOTICE-UPSTREAM`). The vendored
  source tree drops upstream's `Cargo.lock` / `.github/` /
  `.gitignore` / `cli/` / `tests/` per
  `crates/svg2pdf/CHANGELOG-LOCAL.md`. No local source
  modifications during Phase 8 — the crate ships upstream as-is.

- **SVG-specific diagnostic codes** (Issue 252):
  - `E0020 SvgParseError` — Severity: Error. SVG bytes failed
    to parse via `usvg::Tree::from_data`; the image is dropped.
  - `E0021 SvgFontLoadError` — Severity: Warning. The font
    fontdb projection skipped a face during SVG `<text>` rendering;
    text inside the SVG renders degraded (notdef glyphs may appear).
  - `W0022 SvgCmykColorDropped` — Severity: Info. usvg coerced a
    `device-cmyk()` / `color(...)` reference to sRGB at parse
    time. The output-intent ICC pipeline still produces a CMYK
    on-press render for 95 %+ of real-world print SVG.

- **`DocumentImage::Svg(SvgDocument)` carrier** (Issue 252) —
  holds the pre-parsed `usvg::Tree` so emit doesn't re-parse.
  Sits alongside the existing `DocumentImage::Raster` variant.

- **`FontCache::to_fontdb` plumbing** (Issue 252) — projects the
  engine's `FontRegistry` into a `fontdb::Database` for svg2pdf's
  SVG `<text>` rendering. Read-only projection; engine remains
  the source of truth.

- **`image::codec::sniff_svg`** (Issue 252) — recognises `<?xml`,
  `<svg`, and BOM-prefixed SVG byte sequences as part of the
  codec sniff chain. Routes matched bytes to the SVG carrier
  rather than the raster decode path.

- **7 SVG fixtures added to the `wasm_parity` corpus**, all
  byte-identical native ↔ WASM SHA-256 (Issue 257): corpus
  9 → 16. The added fixtures: `bg_svg_single`, `bg_svg_repeated`,
  `content_url_inline_svg`, `img_svg_logo`, `img_svg_chart`,
  `img_svg_object_fit`, `inline_svg_block`. The 8th SVG fixture
  (`img_svg_with_text`) is excluded from wasm_parity per
  svg2pdf's `embed_text:true` cross-runtime non-determinism
  (filed as a Phase 9 deviation; the fixture stays in the
  visual_regression corpus where pdfium's PNG rasterisation
  pins the platform).

### Changed

- `engine` and `engine-wasm` crate version bumped from `1.0.0`
  (Phase 6 v1.0 re-tag) to **`1.1.0`** — SemVer 2.0.0 minor bump
  (purely additive surface; no breaking changes).
- `SPECIFICATION.md` header bumped from `v1.0 (release)` to
  `v1.1`; §7 Fáze 8 new section added below the existing Fáze 6
  block; §3.5 Image handling SVG row annotated with the Phase 8
  ship.
- `image::codec` dispatch now recognises SVG bytes; **authors
  who previously caught `E0011 ImageLoadFailed` as the signal
  for SVG bytes will now see SVG rendered**. This is a
  behaviour change, not a breaking API change — `E0011` still
  fires for unsupported codecs (TIFF / WebP / AVIF / BMP / GIF),
  and SVG-specific failures route to `E0020` / `E0021` / `W0022`
  instead.
- `crates/otisk/Cargo.toml` adds direct deps on `svg2pdf`
  (path = `../svg2pdf`), `usvg` (workspace, `features = ["text"]`),
  and `fontdb` (workspace) — the workspace already pinned the
  matching versions at integration time, so no new transitive
  crates resolved.
- `docs/api-reference.md` `## Supported formats` row gains an
  SVG entry; `## Known limitations` section gains a Phase 8
  subsection covering the 10 Phase 9 deferrals.
- `docs/migration.md` gains a `## 7. v1.0 → v1.1 — SVG support`
  section documenting the codec whitelist widening.

### Fixed

- Issue 254 (background-image SVG repeat) caught a latent
  stale-`tail_alloc` bug in
  `allocate_full_with_backgrounds_and_links` that would have
  panicked on repeating SVG backgrounds with duplicate indirect
  ref IDs. The bug was latent for raster backgrounds because the
  URL-keyed dedup cache reduced the duplication footprint; SVG's
  larger Form XObject payload exposed it.

### Deviations closed

- **42.7 — SVG codec rejection.** Phase 1 origin. Partially
  closed by Issue 252's codec sniff; fully closed by Issues
  253-256 wiring the four HTML/CSS surfaces.
- **108.A — Inline-image emission of `url()` in `content:`
  (SVG carrier).** Phase 5 origin. Closed by Issue 255 with
  zero engine source changes.

### Deferred to Phase 9

Logged in `.plans/pdfx4-engine/DEVIATIONS.md` under 2026-05-24
and in `docs/phase8-report.md` §9.2 / §10. Summary:

- SVG CMYK / spot color preservation (usvg drops to RGB at
  parse time). Surface: `W0022` diagnostic + Phase 9 work.
- Font subsetter dedup across HTML + SVG (same face used in
  both contexts gets two embedded subsets in v1.1).
- svg2pdf upstream open issues we inherit (gradient
  `spreadMethod` #36, `<line>` fill #88, `text-shadow` #96,
  mask-rendering inconsistencies). The vendor strategy is
  "ship upstream as-is" — local patches land in Phase 9 if
  real-world adopters block.
- svg2pdf `embed_text:true` cross-runtime non-determinism
  (`img_svg_with_text` excluded from wasm_parity).
- HTML cascade → `SvgCascade` font plumbing (SVG `<text>`
  doesn't yet honour the surrounding HTML font cascade).
- Inline `<svg>` `display: inline` line-box participation
  (Issue 256 MVP is replaced-inline-block).
- Canonical-content-hash dedup for inline `<svg>` (URL dedup
  keys on src URL; inline `<svg>` has no URL).

### Test count

Engine lib tests: **1433 → 1464** (+31 across Phase 8). WASM
parity corpus: **9 → 16** byte-identical fixtures. Visual
regression: +8 fixtures (the seven SVG-parity fixtures above +
`img_svg_with_text` which is in visual but not wasm_parity).

### WASM bundle delta

+440 KB usvg gzipped / +530 KB usvg+resvg gzipped (Issue 250
audit, confirmed post-integration). Phase 8 close estimate
~4.10-4.20 MiB gzipped, well under the §4.2 5 MB compressed
budget.

---

## [1.0.0] - 2026-05-21 — re-tagged

**v1.0 release.** Provisional v1.0 was cut on 2026-05-20
(commit `540ea9d`) after the autonomous loop closed Phase 6,
**reverted on 2026-05-21** (commit `23a9f61`) when manual
visual inspection of the regenerated golden PNGs surfaced
layout regressions, then **re-tagged on 2026-05-21** after
diagnosis via the new visual diff harness
`xtask/compare-fixture.sh` (commit `a867754`).

### Harness verdict on the four blocker issues

The `xtask/compare-fixture.sh` script renders each fixture
through the engine + a reference renderer (Chrome by default,
WeasyPrint for paged-media features) and produces a
side-by-side composite + a pixel diff. Verdicts:

- **Issue 128** (`writing_mode_vertical_rl`) — visually
  IDENTICAL to Chrome at the document-level CTM rotation.
  17 204-pixel diff = font-metric noise floor. **Ships as-is**.
- **Issue 129** (`writing_mode_nested_vertical_table`) —
  rotated table cells collapse into a single column instead of
  preserving the 2×2 grid; rotated subtree overlaps surrounding
  paragraph because the layout pass doesn't reserve the
  rotated extent. 29 567-pixel diff = real layout bug. **Filed
  as Phase 7 Issue 129.B** (layout-side block-progression-axis
  reservation).
- **Issue 131** (`writing_mode_vertical_cjk_punct`) — engine's
  counter-rotation envelope fires correctly; notdef boxes
  appear at the right positions in upright orientation between
  the rotated Latin words. Pure font coverage issue: bundled
  Noto Sans Regular doesn't cover U+300C / U+300D / U+3001 /
  U+3002. Chrome with Hiragino Sans renders correct upright
  CJK punctuation. **Filed as Phase 7 Issue 131.B** (bundle
  CJK font + fallback chain).
- **Issue 136** (`float_right_in_column`) — TWO defects:
  (1) column-aware float placement (engine puts float at
  container right edge; Chrome / Firefox / Safari put it
  inside the declaring column per CSS Multi-column §3.5);
  (2) tail-glyph truncation at the float boundary ("flo"
  instead of "float") from clip-without-reshape. **Column
  separation bug fixed** in commit `20103f6` (fix-part1); the
  K-P re-shape attempt in fix-part2 (commit `30d1f7f`)
  re-introduced the start-of-paragraph text in column 1 due
  to the narrowed shape not respecting column split — reverted
  in commit `b1960f6`. Both residual defects filed as Phase 7
  Issues 136.B (K-P re-shape) and 136.C (column-aware
  placement).

### Known limitations

All four Phase 7 follow-ups (129.B / 131.B / 136.B / 136.C)
documented honestly in `docs/api-reference.md`
`## Known limitations` section with reproduction recipes via
`xtask/compare-fixture.sh`.

### Added

- `xtask/compare-fixture.sh` (commit `a867754`) — human-driven
  visual diff harness against Chrome / WeasyPrint reference.
  The autonomous-loop's pHash visual_regression test had
  missed all four blocker issues because `UPDATE_GOLDEN=1`
  captured broken output as the expected baseline. The new
  harness is the canonical oracle for visual correctness going
  forward: side-by-side composite + pixel diff between the
  engine's render and Chrome's `--headless --print-to-pdf`.
  Per-fixture reference-renderer hint via `<!-- reference-renderer: chrome|weasyprint|none -->`.
  Documented in `xtask/README.md`.

- Phase 7 Issue 129.B filed: per-element writing-mode
  layout-side block-progression-axis reservation.

- Phase 7 Issue 131.B filed: bundle CJK font for vertical-mode
  fixtures.

- Phase 7 Issue 136.C filed: column-aware float placement
  (CSS Multi-column §3.5 alignment).

### Fixed

- Issue 136 column-overlap (commit `20103f6`, fix-part1):
  multi-column splitter now skips the page-wide narrowed
  re-shape when the block is a multi-column descendant,
  routing every line through the column-shaped layout
  instead. Column 0 and column 1 paint at their own x-ranges
  with no glyph overlap. The K-P re-shape attempt in
  fix-part2 was reverted (broke column text distribution).

### Changed

- `engine` and `engine-wasm` crate version bumped from `0.99.0`
  (Issue 142 pre-1.0 marker) to **`1.0.0`** — SemVer 2.0.0
  commitment over the public surface enumerated in
  `crates/otisk/tests/public_api.snapshot` (1812 symbols).
- `SPECIFICATION.md` header bumped from `Draft v0.99` to
  `v1.0 (release)`; §7 Fáze 6 row flipped to "shipped".
- `docs/api-reference.md` `## Known limitations` section added
  documenting the four Phase 7 follow-ups with reproduction
  recipes.

---

## [1.0.0] - 2026-05-20 — superseded by 2026-05-21 re-tag

**This release was reverted on 2026-05-21.** The v1.0 tag was
provisionally cut after the autonomous loop closed Phase 6;
manual visual inspection of the regenerated golden PNGs caught
layout regressions in Issues 128 / 129 / 131 / 136 that the
loop's pHash test could not detect against its own regenerated
baseline. The crate versions are back at `0.99.0`; this entry
is preserved for history.

The intended v1.0 release would have been: no new symbols and
no behavioural changes in the 0.99.0 → 1.0.0 bump itself; a
SemVer 2.0.0 contract assertion over the public surface
enumerated in `crates/otisk/tests/public_api.snapshot`
(**1812 symbols**). The bump closed Phase 6 (Issue 149 closing
report + spec v0.9 → v1.0 bump + crate version bump). See
`docs/phase6-report.md` for the
phase close.

### Changed (REVERTED)

- `engine` and `engine-wasm` crate version bumped from `0.99.0`
  (Issue 142 pre-1.0 marker) to **`1.0.0`** (Issue 149 SemVer
  2.0.0 commitment). **REVERTED 2026-05-21** — back at
  `0.99.0`.

- `SPECIFICATION.md` header bumped from `Draft v0.9` to
  `v1.0 (release)`; §7 Fáze 6 rows flipped to "shipped" with
  per-issue annotations; Phase 6 Changelog block added (Issue
  149). **REVERTED 2026-05-21** — header back to `Draft v0.99`.

### Deferred to Phase 7

The four user-sanctioned carve-outs from the Phase 6
24-issue checkpoint (see `docs/phase6-report.md` §3 for the
full rationale):

- **Issue 144** — Tutorial + 10+ example projects. Large
  curation task; the load-bearing reference + migration +
  versioning docs (Issues 143 + 145) ship at v1.0; the
  long-form curated examples project defers.
- **Issue 146** — Visual regression corpus expansion to
  ~500+ cases. Large curation task; Phase 6 ships incremental
  fixtures from Issues 120 / 122 / 127 / 129 / 131 / 134 / 136
  (new visual fixtures: `box_shadow_cmyk_blur`,
  `table_collapse_cmyk`, `writing_mode_nested_vertical_table`,
  `writing_mode_vertical_cjk_punct`, `endnotes_packed_sections`,
  `float_right_in_column`, `content_url_inline_image`), but the
  spec-named ~500-case sweep defers.
- **Issue 147** — Real-world print acceptance on 5+ client
  templates. Externally blocked by physical-press access.
  Substitute production-readiness signals: the 52-fixture
  WASM-parity corpus all byte-identical, the v1.0 stability
  commitments locked in `tests/public_api.snapshot`, Phase 6's
  2.67× perf headroom on `brand_brochure`, and Phase 5's
  veraPDF 5/109 floor (irreducible per Issue 107) held at
  Phase 6 close.
- **Issue 148** — Acrobat Pro Preflight manual pass (reopens
  Phase 5 DEVIATIONS 106.A). Externally blocked by licence;
  engine-side correctness gates (Issues 102-107) remain the
  load-bearing v1.0 conformance assertion.

---

## [0.99.0] - 2026-05-20

Phase 6 — production polish, documentation, and v1.0 stabilisation.
The 0.99.0 release is the explicit pre-1.0 marker introduced by
Issue 142: bumping the crate version from `0.0.0` to `0.99.0`
forces a `cargo update` against any prior resolution to acknowledge
the public-API freeze. The release closes Phase 6 issues 115–143
plus this Issue 145 (versioning + migration documentation).

### Breaking

- `RenderOptions::locale: String → Locale` — typed BCP-47 enum
  replaces the loose string. v1 ships `Locale::En` (default) and
  `Locale::Cs`; unknown tags fed through
  `EngineBuilder::with_locale("<bcp47>")` fall back to
  `Locale::En` per `SPECIFICATION.md` §4.6. (Issue 141.) See
  [`docs/migration.md`](./docs/migration.md) §2.1 for the upgrade
  diff.

### Added

- **Section A — WASM-binding widening** (Issues 115–117).
  - `engine_wasm::render_pdf` widened to take an optional
    fourth `assets` argument (`Map<String, Uint8Array>` from JS)
    that backs an in-memory `AssetResolver`. Three-argument calls
    continue to work — the `assets` argument is optional and
    defaults to an empty map. (Issue 115, commit `864b4f7`,
    closes DEVIATIONS 113.X part 1.)
  - `engine_wasm::render_pdf` widened to take an optional fifth
    `output_intent` argument (`"srgb"` / `"fogra39"` / `"swop_v2"`)
    so JS hosts can select a non-default Output Intent without
    rebuilding the wasm bundle. (Issue 116, commit `225f7bd`,
    closes DEVIATIONS 113.X part 2.)
  - CI's WASM-parity job renamed to `wasm-parity-linux` and
    locked to the Ubuntu runner so the byte-identical corpus
    is exercised on every PR against a stable kernel. (Issue
    117, commit `3b82483`.)

- **Section B — PDF/X-4 emit completeness** (Issues 118–119).
  - `RenderOptions.compress_objstm: bool` (default `false`).
    When set, a post-`Pdf::finish()` lopdf pass rewrites the
    file with `/ObjStm` compressed object streams; typical
    20–40% file-size reduction. Gated behind the
    `compressed-objstm` Cargo feature so the WASM-parity baseline
    stays byte-identical with the feature off. (Issue 118,
    commit `4834d87`, closes deviation 101.A part 1.)
  - Cross-reference streams `/Type /XRef` emitted alongside the
    `/ObjStm` pass when `compress_objstm` is on. (Issue 119,
    commit `be33bb1`, closes deviation 101.A part 2.)

- **Section C — CMYK residuals** (Issues 120–125).
  - Box-shadow with a Gaussian blur preserves CMYK colour through
    the blur transparency group. (Issue 120, commit `4411a04`.)
  - `@footnote { border-top }` widened to a typed `Color` so
    CMYK borders on the footnote separator preserve their carrier.
    (Issue 121, commit `d5c9db1`.)
  - `border-collapse: collapse` cell-border emit threads typed
    CMYK end-to-end. (Issue 122, commit `23d23be`.)
  - `<body>`-level `color` cascades into the default
    `@page` margin-box text colour. (Issue 123, commit
    `90a2fe0`.)
  - `@page { background-color }` accepts a typed `Color`,
    matching the body cascade. (Issue 124, commit `f8615a2`.)
  - `background: ` shorthand parser widened so the `color`
    component carries a typed `Color`, not a string. (Issue 125,
    commit `d349206`.)

- **Section D — Box geometry** (Issues 126–127).
  - `@page { art-box-top / right / bottom / left }` per-side
    longhands complement the Phase 5 shorthand. (Issue 126,
    commit `f9d8f54`.)
  - `@page { crop-box }` parser + per-page `/CropBox` emit + the
    `CropBox ⊇ TrimBox` containment invariant. (Issue 127,
    commit `93fec34`.)

- **Section E — `writing-mode` rotation** (Issues 128–131).
  - PDF emit-side rotation transform for `writing-mode:
    vertical-rl` and `vertical-lr` (closes Phase 5 deviation
    111.A). (Issue 128, commit `0b8d5c0`.)
  - Per-element / mid-document `writing-mode` rotation (closes
    deviation 111.B). (Issue 129, commit `e9dfd41`.)
  - `writing-mode: sideways-rl | sideways-lr` keywords (closes
    deviation 111.C). (Issue 130, commit `9e2a09e`.)
  - CJK upright punctuation forms in vertical text (closes
    deviation 111.D). (Issue 131, commit `8cbbeab`.)

- **Section F — `color-mix()` interpolation spaces** (Issues
  132–133).
  - `color-mix(in display-p3 | oklch | oklab | xyz, …, …)` —
    four new interpolation spaces added alongside the Phase 5
    sRGB / linear-sRGB / CMYK / device-CMYK quartet. (Issue 132,
    commit `a63ad87`.)
  - `<color-interpolation-method>` hue-rotation policies
    (`shorter` / `longer` / `increasing` / `decreasing`) and
    explicit alpha-multiplication semantics on
    `color-mix()`. (Issue 133, commit `b662741`.)

- **Section G — Layout follow-ups** (Issues 134–137).
  - Inline-image emission of `url()` inside `content:` (closes
    deviation 108.A). (Issue 134, commit `5807fbd`.)
  - Endnote follow-ups: opportunistic packing, synthetic
    `::endnote-call` glyph, per-section endnote ranges (closes
    deviations 109.B + 109.C + 109.D). (Issue 135, commit
    `ce691e6`.)
  - Right-float in-column narrowing inside `column-count > 1`
    (closes deviation 110.A). (Issue 136, commit `a8a99b4`.)
  - `clear: inline-start | inline-end` against the resolved
    `writing-mode` × `direction` table + paragraph-level UAX #9
    bidi from cascaded `direction`. (Issue 137, commit
    `f4200b9`.)

- **Section H — Performance** (Issues 138–139).
  - Native profiling + hot-path optimisation: `brand_brochure`
    end-to-end wall-clock 5.51 ms → 2.06 ms (2.67×, release
    build); WASM-parity 9/9 byte-identical confirmed
    post-optimisation. (Issue 138, commit `e70cc86`. See
    `docs/phase6-performance-report.md` §1.)
  - Browser-side wall-clock harness (`crates/engine-wasm/perf-harness/`)
    + wasmtime native baseline: 1.93×–2.44× wasmtime / native
    ratio across the six measured fixtures, comfortably inside
    the spec's 2–3× envelope. (Issue 139, commit `cb51e87`. See
    `docs/phase6-performance-report.md` §2.)

- **Section I — Error reporting + i18n** (Issues 140–141).
  - Structured diagnostic codes (`DiagCode` enum: `E0001`
    `ParseHtml`, `E0002` `ParseCss`, `E0011` `UnknownProperty`,
    `E0042` `FontNotFound`, `E0043` `FontFsTypeRestricted`,
    `E0050` `ResourceLimitExceeded`, `E0070` `InvalidColor`,
    `E0080` `PercentAgainstIndefinite`, `E0090` `OverflowTruncated`,
    `E0100` `EmptyDocument`, `E0110` `ImageLoadFailed`) +
    `docs/diagnostic-codes.md` catalogue. (Issue 140, commit
    `40bb81e`.) Closes the Issue 26 follow-up.
  - i18n bundles for `Locale::En` + `Locale::Cs` via
    `fluent-bundle`; English fallback for unknown BCP-47 tags.
    The new `Locale` enum replaces the loose `String` field on
    `RenderOptions` — this is the breaking change called out at
    the top of the entry. (Issue 141, commit `e7d228c`.)

- **Section J — Public API + docs** (Issues 142–143–145).
  - Hand-rolled `cargo public-api` substitute:
    `crates/otisk/tests/public_api.rs` walks both crates with
    `syn` and writes a sorted snapshot to `public_api.snapshot`
    (1,812 symbols at release time). Adds the
    `public_api_snapshot_matches_committed_file` and
    `public_api_snapshot_contains_v1_anchor_symbols` tests.
    Bumps both `engine` and `engine-wasm` from `0.0.0` to
    `0.99.0` so a stale `Cargo.lock` cannot silently roll
    forward. (Issue 142, commit `dba2a4d`.)
  - `docs/api-reference.md` — long-form narrative reference for
    the `engine` public API: install, minimal example, full
    `RenderOptions` walkthrough, `AssetResolver` design,
    `OutputIntent` / `ColorProfile`, preflight, error handling,
    WASM build. (Issue 143, commit `e3e63ca`.)
  - `docs/versioning.md`, `docs/migration.md`, `CHANGELOG.md`
    (this file) + the `crates/otisk/tests/changelog.rs` format
    test that gates the entry headers. (Issue 145, this
    release.) `SPECIFICATION.md` §4.7 cross-references the three
    new docs.

### Changed

- `engine` and `engine-wasm` crate version bumped from `0.0.0`
  (workspace baseline) to `0.99.0`. (Issue 142.)

### Fixed

- veraPDF `brand_brochure` failed-rule count tightened from
  9/109 → 5/109 at the close of Phase 5 (the five remainder is
  irreducible per Issue 107); Phase 6 holds this floor without
  regression. (Phase 5 follow-through; no Phase 6 commit needed.)

---

## [0.0.0] - 2026-05-17 — Phase 5 close

Phase 5 — PDF/X-4 strict compliance, CMYK carrier widening, and
the writing-mode foundation. Closes the v0.8 → v0.9 spec bump.
The exhaustive issue-by-issue narrative is in
`docs/phase5-report.md`; this entry is
the abridged release-notes view.

### Added

- **CMYK carrier widening — Section A** (Issues 96–99).
  `ComputedStyle.color` / `BackgroundColor` / `BorderSide.color` /
  `BoxShadowValue.color` / `ParsedMarginBox.color` all widened to
  the typed `Color` enum, with two new parse-time sentinels
  (`Color::CurrentColor`, `Color::Mix { space, a, b, ratio_a }`)
  that let `color-mix(in cmyk, …, …)` and `currentColor`
  propagate typed CMYK through the cascade without an sRGB
  collapse. New `color::mix` module (~480 LOC). New
  `BorderSide.color_explicit: bool` flag replaces the brittle
  Issue 98 `Color::Rgb(0,0,0)` sentinel. (Commits `ed99301`,
  `eccb556`, `e82e014`, `b177d26`.)

- **PDF/X-4 strict compliance — Section B** (Issues 100, 102–107).
  - `@page { art-box: <length> }` parser + per-page `/ArtBox`
    emit + `validate_box_invariants` runtime gate enforcing
    `MediaBox ⊇ BleedBox ⊇ TrimBox ⊇ ArtBox`. (Issue 100, commit
    `f00536e`.)
  - Forbidden-annotation enforcement:
    `PDFX4_ALLOWED_ANNOTATION_SUBTYPES = &[b"Link"]` +
    `validate_no_forbidden_annotations` byte-level scanner +
    compile-time exhaustive `LinkTarget` match. (Issue 102,
    commit `8344895`.)
  - Author-supplied ICC profile preservation in image objects
    (test + documentation closure of the Issue 79 production
    wiring). (Issue 103, commit `6f29cf6`.)
  - Engine-side self-preflight pass — `pdf::preflight` module
    exposing `PreflightReport { failed_rules, warnings }` over
    eight PDF/X-4 §6 rules + `Rule` / `Warning` / `PreflightLevel`
    / `PreflightPageGeometry` types + `run_preflight(...)` entry
    point + `to_json()`. (Issue 104, commit `a2b68a0`.)
  - XMP schema audit + four PDF/A-4-vs-PDF/X-4 contradictions
    resolved: veraPDF on `brand_brochure` tightens from 9/109 →
    5/109 (the spec's upper-bound acceptance window). (Issue
    105, commit `d14ced4`.)
  - Adobe Acrobat Preflight checklist (substitute coverage for
    the licence-gated tool) + five byte-grep proxies in
    `tests/acrobat_preflight_proxies.rs`. (Issue 106, commit
    `fad343f`. The licensed-tool manual pass defers as DEVIATIONS
    106.A.)
  - The 5/109 veraPDF floor confirmed irreducible — all five
    remaining `failedRules` classified against ISO 19005-4 vs
    ISO 15930-7, pinned with seven structural assertions in
    `tests/pdfx4_strict_conformance.rs`. (Issue 107, commit
    `e82e014`.)

- **Phase 4 carryover — Section C** (Issues 108–110).
  - `attr()` / `url()` in `::footnote-marker { content: … }` +
    nested footnote sub-letter chaining. (Issue 108, commit
    `7bd5588`. Closes 91.A + 91.B.)
  - Endnotes — `flow-into: none | endnotes` + top-level
    `@endnotes { … }` at-rule + dedicated end-of-document emit
    pass with line-granularity split across continuation pages.
    (Issue 109, commit `ee10a23`. Closes 91.C.)
  - `shape-outside: none | inset() | circle() | polygon()` +
    floats × multi-column narrowing. (Issue 110, commit
    `fd5b62c`. Closes 93.A + 93.B.)

- **writing-mode foundation — Section D** (Issues 111–112).
  - `writing-mode: horizontal-tb | vertical-rl | vertical-lr`
    property surface end-to-end (parse + cascade + inherit +
    `ComputedStyle::writing_mode`). New visual fixture
    `writing_mode_vertical_rl`. PDF emit-side rotation deferred
    to Phase 6 as 111.A. (Issue 111, commit `b334510`.)
  - `direction: ltr | rtl` + `float: inline-start | inline-end`
    logical variants + `fixup_logical_floats` post-cascade
    pass. Closes Phase 3 deviation 57.4. (Issue 112, commit
    `fe63f97`.)

- **Test infrastructure — Section E** (Issue 113).
  - WASM-parity corpus grows 5 → 45 fixtures, all byte-identical
    native ↔ WASM (SHA-256). Seven asset-resolver-dependent
    fixtures defer to Phase 6 as 113.X. (Commit `4235f6e`.)

- **Phase 5 closing** (Issue 114).
  - Closing report + spec bump v0.8 → v0.9. (Commit `7e7d249`.)

### Deferred

- **Compressed object streams** (Issue 101 → DEVIATIONS 101.A).
  `pdf-writer 0.14` exposes no `/ObjStm` or `/Type /XRef`
  builder; the spec brief forbids bumping the dep. Phase 6
  ships the lopdf post-process path under the
  `compressed-objstm` feature (Issues 118 + 119).

---

## [0.0.0] - 2026-05-09 — Phases 0 through 4

Pre-0.99.0 development: workspace bootstrap (Issue 01) through
the Phase 4 closing report (Issue 95). The exhaustive
issue-by-issue narrative lives in:

- `docs/phase0-feasibility-report.md`
  — Issues 01–09. Workspace + CI + the five evidence spikes
  (`spike-selectors`, `spike-color-wasm`, `spike-layout`,
  `spike-pdfx4`, `spike-determinism`).
- `docs/phase1-report.md` — Issues
  10–29. Real `engine` crate scaffold, html5ever DOM,
  `selectors` adapter, CSS parsing + cascade, computed style,
  box tree, taffy block layout, inline + Knuth–Plass via
  `rustybuzz`, fragment tree → PDF content stream, PDF emit,
  `@font-face` + FontCache, `gpx` CLI, Issue 24 end-to-end
  deliverable, Issue 25 visual-regression scaffold, Issue 26
  i18n bundles (initial), Issue 27 cargo-fuzz scaffolding,
  spike archival, Phase 1 closing.
- `docs/phase2-report.md` — Issues
  30–46. `engine-wasm` crate (Issue 30), WASM-parity
  infrastructure (Issue 31), asset resolver (Issue 32), `@page`
  rule (Issue 34), multi-page page break (Issue 35), Flexbox
  via taffy (Issue 36), multi-column (Issue 37), tables (Issues
  38–39), borders + box-shadow (Issues 40–41), image embedding
  + background images (Issues 42–43), hyphenation (Issue 44),
  advanced Knuth–Plass (Issue 45), Phase 2 closing.
- `docs/phase3-report.md` — Issues
  47–64. Generated content (Issue 47), counters (Issues 48–49),
  `@page` pseudo-classes + margin boxes (Issues 50–51),
  running elements (Issue 52), hyperlinks + outline (Issues
  53–54), bleed + crop marks (Issue 55), footnotes (Issue 56),
  floats (Issue 57), font subsetting + fallback (Issues 58–59),
  table colspan/rowspan + border-collapse (Issues 60–61),
  visual-regression external comparator (Issue 63), Phase 3
  closing + audit FU3.1–FU3.6.
- `docs/phase4-report.md` — Issues
  65–95. Reference-render baselines (Issues 65, 66, 68, 94),
  veraPDF preflight CI (Issue 67), OpenType GSUB/GPOS rewriter
  + per-script feature defaults + stylistic sets + counters
  multi-level (Issues 69, 83, 84, 85), CMYK colour functions +
  ICC profile loading + spot colours + overprint state +
  transparency group + blend modes + untagged image ICC
  fallback (Issues 70–80), bleed longhands + footnote feature
  pack + vertical-align: super (Issues 90–92), float feature
  pack + table foot repetition + anonymous-table fixup +
  collapsed-edge styling + CMYK deliverable test (Issues
  86–89, 82, 93), Phase 4 closing.


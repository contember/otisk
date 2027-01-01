# Raster preview backend (Issue 297)

A **second** paint backend over the engine's per-page `Fragment` display
list. The PDF emitter (`crate::pdf`) is the first backend; the raster
preview backend (`crate::page::raster`) is the second. Both consume the
same display list — so a browser preview is **guaranteed to match what
the printer gets**, because layout (the expensive, correctness-critical
work) is computed once and shared. Only the rasteriser differs:
`tiny-skia` here, the press RIP / pdfium there.

Motivation: print-shop and web flows need to show the end user what the
printed page will look like **without shipping the print PDF to the
client** (the PDF is for the printer).

## Backend (`crates/otisk/src/page/raster.rs`)

Behind the `raster-preview` Cargo feature (OFF by default, so the
default PDF build and the `wasm_parity` SHA-256 byte-identity baselines
are untouched).

```rust
let ctx = RasterContext { fonts_used, images, icc };
let page: RasterPage = raster::render_page(&page, scale, &ctx)?;
// page.width_px, page.height_px, page.rgba (straight RGBA8, row-major, top-down)
```

`scale` is pixels-per-point (`scale = dpi / 72`). Fragment coordinates
are page-relative **points, y-down**; device pixels are also y-down, so
the mapping is a pure scale with **no** y flip (unlike the PDF emitter,
which flips to y-up). A glyph's `y` is the line-box top; its baseline
sits `ascent_pt` below (Issue 295), so the device baseline is
`(y + ascent_pt) * scale`.

### The engine entry point

`Engine::render_page_rgba_bounded_with_failure_diagnostics` is the engine's
one raster entry point. It keeps the two failures a host must answer
differently ("that page does not exist", "that buffer is too big") apart as
data, adds an **area budget**, and reports the render's diagnostics on both
arms:

```rust
match engine.render_page_rgba_bounded_with_failure_diagnostics(
    html, css, page_index, scale, max_pixels,
) {
    Ok(preview) => { /* preview.page, preview.page_count, preview.diagnostics */ }
    Err(failure) => match failure.error {
        // `failure.diagnostics` holds what the render raised before it failed.
        RasterError::PageOutOfRange { pages, .. }   => { /* 4xx: index */ }
        RasterError::TooManyPixels { width_px, .. } => { /* 4xx: resolution */ }
        RasterError::Render(e)                      => { /* everything else */ }
    },
}
```

`max_pixels` bounds `width_px × height_px` and is checked **before the
pixmap is allocated** (via `raster::device_extent`, which `render_page`
itself calls, so the checked extent and the allocated one cannot drift).
`MAX_RASTER_DIM` (20 000 px) still caps each axis, but it is not an area
bound: 20 000 × 20 000 clears it and is 1.6 GB of RGBA, which is why a
host needs its own budget. Pass `u64::MAX` to opt out.

`RasterPreview::page_count` carries the document's page count off the
**same** layout that produced the page, so a caller needing both (page
navigation; a page ceiling) does not run `page_count()` as a second full
layout pass.

`FailedRaster` carries the diagnostics beside the error, never inside it:
`RasterError` is not `#[non_exhaustive]` and two of its three variants are
struct variants that hosts destructure exhaustively. A failure that raised
nothing yet reports an empty list. This mirrors
`Engine::render_with_failure_diagnostics` / `FailedRender` on the PDF path;
see `docs/api-reference.md`.

### White paper or a transparent canvas

A page is painted onto white paper by default: the print proof, every
pixel opaque. `EngineBuilder::with_raster_backdrop(Backdrop::Transparent)`
paints onto nothing instead, for every raster entry point of that engine
and the `RasterDocument`s it lays out (`raster::render_page_on` is the
backend door). A pixel no fragment paints then comes out with alpha 0, a
translucent paint (an `rgba()` colour, a shadow's halo, an anti-aliased
edge) keeps its alpha, and `rgba` stays straight
(non-premultiplied) RGBA. Composited over white it is the paper page,
within rounding. Whatever the document paints itself, backgrounds
included, still paints; only the paper under it is gone. The PDF is
unaffected.

This replaces the two-render trick (paint once on black, once on white,
recover alpha from the difference): one render, exact alpha. In the WASM
binding it is `OtiskEngine.setTransparentBackground(true)`.

`Engine::render_page_rgba`, `Engine::render_page_rgba_with_diagnostics` and
`Engine::render_page_rgba_bounded` are deprecated since 3.2 and forward to
this method (the first two with `max_pixels = u64::MAX`, flattening an
out-of-range page into `RenderError::ResourceLimit`); see
`docs/migration.md` §11.

`otisk-server` uses this for `POST /render`'s `format: "png"` / `"jpeg"`
(see `docs/http-api.md`). The WASM binding calls it from every raster
export: `render_page_rgba_bounded` (GH #49, below) passes the failure on,
and the plain `render_page_rgba` flattens it into the string it has always
thrown.

### How each `Fragment` variant rasterises

| Variant | Treatment |
|---|---|
| `Rect` | tiny-skia `fill_rect` in the sRGB-preview colour (CMYK / spot collapsed via the ICC registry; spot tint lerps paper-white → ink). A box carrying `border-radius` fills a traced rounded silhouette instead — the y-down mirror of the PDF emitter's `trace_rounded_rect_fill`, sharing its quarter-arc Bézier constant so both backends round a given corner identically (GH #30). |
| `Border` | each visible solid edge → a filled edge rectangle (matches the PDF emitter's Phase-1 solid-only contract). A box carrying `border-radius` instead strokes the traced silhouette once, at the first visible edge's width and colour — the same collapse `emit_rounded_border` makes for the uniform case (GH #30). |
| `Glyph` | `ttf_parser` outline (same face the PDF subsetter reads) → tiny-skia `Path` filled at the pen position × scale, in the glyph's sRGB colour. |
| `Shadow` | the coverage plane of `otisk_layout::blur::shadow_plane`, composited into the RGBA plane in the shadow colour, alpha included. The PDF embeds the *same* plane as the shadow image's soft mask (at 2 px/pt), so both draw one shadow: CSS Backgrounds 3 §7.1's Gaussian with σ = blur / 2 (exact kernel up to σ = 4 px, three box passes above, padded to 3σ so the fade never ends at an edge), anti-aliased per-corner radii grown by the spread, an outer shadow cut out of the border box and an `inset` one drawn only inside the padding box, above the background. |
| `Image` | decode (JPEG via the `image` crate, CMYK and YCCK JPEG via `otisk-jpeg`; `RgbDeviceRgb` planes — PNG and WebP — inflated; SVG rendered via `resvg` at the destination device size) → bilinear blit honouring `clip_box`. |
| `BackgroundImage` | same blit, tiled per `BackgroundTile` (Repeat / RepeatX / RepeatY) within the clip rect. |
| `ClipBegin` / `ClipBeginInset` | push an axis-aligned device clip rect (intersected with the current top of stack). A `ClipBeginInset` carrying `round <border-radius>` also pushes a tiny-skia coverage mask of the traced rounded path, intersected with any mask already in force, so it clips rounded exactly as `trace_clip_inset_path` does in the PDF (GH #30). Under a rotation or skew the clip becomes a coverage mask of the transformed shape. |
| `ClipBeginPolygon` | a coverage mask of the polygon under its fill rule (`nonzero` / `evenodd`), the path `emit_clip_polygon` clips to. |
| `TransformBegin` | concatenates the matrix onto the current transformation, as `cm` does; see below. |
| `OpacityBegin` | sets the constant alpha, as the PDF's `/ca` `gs` does. The page assembler no longer emits it (CSS `opacity` is a group, see below); hosts that build display lists may. |
| `*End` | pops the graphics state, whatever kind of envelope it closes (every `*End` is a bare `Q` in the PDF). |

#### Transforms, opacity and blend groups

The backend keeps the PDF emitter's graphics-state model rather than
approximating CSS on its own, so whatever the display list says, the
preview and the print agree:

- **One state stack.** Each `*Begin` envelope pushes a copy of the current
  state (transformation, clip, constant alpha) and changes one part; each
  `*End` pops. `TransformBegin`'s matrix is in PDF user space (y up), so
  it is conjugated into device pixels (y down, per-axis scale) and
  concatenated the way `cm` concatenates. Every painter takes the
  transformation: rects, rounded fills and rings, borders (a scaled ring
  thickens with its box), gradients, glyph outlines, images (an image or
  SVG is decoded at the size it covers on the page, so a scaled-up photo
  stays sharp, up to twice the page's longer side so a huge `scale()`
  cannot allocate hundreds of megabytes), tiled backgrounds (the lattice turns with the box) and
  shadows. With no transform open, every painter takes its untransformed
  path, which is unchanged.
- **Clips under a transform** become coverage masks of the transformed
  shape; only scaled and translated ones stay rectangles.
- **Opacity is a group.** CSS `opacity` applies to the element as a
  whole (CSS Color 4 §3.2), so the page assembler gives an element with
  `opacity` below 1 a transparency group carrying it (`BlendGroup::alpha`),
  like a blend mode or a mask, below. Overlapping parts of the element do
  not show through each other, `opacity` inside `opacity` multiplies, and
  an `rgba()` fill inside one paints at its own alpha within the group,
  which then fades as a whole. An `rgba()` fill outside any group, and an
  `OpacityBegin` envelope a host builds itself, *set* the constant alpha
  as the PDF's `/ca` does (it replaces the value in force).
- **Blend, mask and opacity groups are layers.** Each `Page::blend_groups`
  entry is the PDF's transparency group XObject: its fragments (routed by
  `fragment_blend_owners`, as the emitter routes them) paint into an
  isolated, transparent layer clipped to the group's `/BBox`, which is
  composited where the group is entered, with its `mix-blend-mode`, its
  alpha (the one in force there when it has none of its own, as the PDF's
  `gs` leaves it), the clip in force there, and its soft mask. The soft
  mask is placed by the transformation in force where the group is entered
  (ISO 32000-1 §11.6.5.2), so a masked element under `rotate()` shows a
  rotated mask. The layer covers the group's box only, not the page. An
  element whose paint runs over a page break has a group on each page.
- **`filter: blur()` is a group too.** A blurred element gets its own
  layer (its box grown by 3σ for the halo), which is blurred, every
  premultiplied channel through the shared Gaussian
  (`otisk_layout::blur`), before it is composited with its opacity, mask
  and blend mode. The PDF places the same layer, painted alone at
  2 px/pt, as an image with a soft mask (`render_blur_group`), so the two
  match.
- **On a transparent backdrop** (above) both keep real alpha: an element
  at `opacity: 0.5` comes out half transparent, and a group's layer
  composites over nothing as it does over paper.

`crates/otisk/tests/raster_transform_parity.rs` holds the two backends to
this: it renders the fixtures in `tests/fixtures/raster_transform/`
(rotated boxes, text, a cropped photo, nested rotate and scale, opacity,
a mask, a blend mode, skew and `matrix()`, rounded corners with a shadow,
a gradient, a tiled background and a `clip-path`) through the preview and
through pdfium at 144 dpi, and compares each colour's envelope, centroid
and area. At the time of writing every envelope agrees within 2 px and
every centroid within 1.2 px. Without pdfium only its analytic checks run
(the preview against geometry computed from the CSS); CI's `visual` job
runs the comparison.

Cost, rasterising only (layout excluded), release build, Apple M-series:
an untransformed text page is unchanged (about 2.1 ms at 96 dpi). A page
with transformed content costs more than it did, because the work is now
done: the fixtures above take 0.2 to 3.3 ms at 96 dpi and 0.3 to 6.8 ms at
144 dpi, the most for a rotated mask, whose coverage is rebuilt under the
transform on every render.

#### Image formats

The preview decodes exactly what the print path decodes — **PNG, JPEG,
WebP and SVG** — because both consume the same `otisk-image` carrier
(`docs/api-reference.md` § Supported formats has the per-format detail,
including WebP's first-frame rule for animations). A format outside that
set, or a malformed file inside it, raises `W0011 ImageLoadFailed` and
paints nothing; the preview never drops an image without saying so.

#### Decoded images are cached across renders (GH #83)

Turning a photo into paintable pixels (decode, EXIF orientation,
premultiply) used to happen on every render, and it was nearly the whole
cost of one: about 230 ms per keystroke in wasm for a 2880 x 2160 JPEG,
whatever the preview `scale`, because the work follows the source pixel
count. Two process-wide caches now keep the results:

| Cache | Holds | Budget |
|---|---|---|
| `otisk_image::decode` | PNG / WebP decode results (flate planes for the PDF) | 64 MiB |
| raster `paint_image` | the oriented, premultiplied source pixmap | 192 MiB |

Both are keyed by the image **bytes**, not by URL or engine, because
`@otisk/preview` builds a fresh engine per call; a lookup hashes a sample
and confirms a hit with a full byte compare, so a collision cannot paint
the wrong image. Least recently used entries are evicted past the budget,
and an image larger than the whole budget is decoded but not kept. A hit
is byte-identical to a fresh decode, so output does not depend on cache
state. The mechanism is `otisk_image::cache::DecodeCache`.

Measured natively (2880 x 2160, release, renders 2 to 5): a JPEG's raster
render drops from ~38 ms to ~1.6 ms; a PNG's `page_count` from ~80 ms to
~1.5 ms and its raster render from ~115 ms to ~3.5 ms. The first render of
an image costs what it did before, except a JPEG drawn at half its size or
less: that one is decoded at 1/2, 1/4 or 1/8 size with jpeg-decoder's
reduced IDCT, the largest reduction that still covers the destination on
both axes (about 205 -> 110 ms for a first render of a 1922 x 2880 photo
in wasm). The reduction is part of the pixmap cache key. Full-size draws,
CMYK and anything jpeg-decoder rejects take the full decode, and the PDF
path never reduces. A general downsampled mip for other formats is not
implemented.

#### SVG images are cached too (GH #92)

An inline `<svg>` was parsed again on every render, and resvg decodes each
raster `<image>` inside it with its own decoder, so the caches above never
saw those images: a photo placed through `<svg><image>` (a
common way to express crops, masks and `preserveAspectRatio`) paid a
parse, a full decode and a full-size draw on every keystroke. Two caches
now cover it.

- **Parsed SVGs** (`otisk-image`, `svg_cache`). An SVG decoded with an
  asset resolver is kept and handed back while its inputs are unchanged.
  The key is the markup, the cascade (`font-family`, `font-size`,
  `currentColor`) and the font database. Fonts are keyed by their metadata
  plus an id from a font interner that compares their bytes, so a key
  never holds a copy of a font. The resolver's answers are only known
  during the parse, so the entry records each href it asked for and what
  came back. A hit resolves those hrefs again and is used only if every
  answer is unchanged. The parse runs against the interner's copy of each
  font, so all cached trees share one copy instead of pinning the copy of
  the render that parsed them. Without a resolver nothing is cached, since
  usvg then reads hrefs from the filesystem.
- **Rendered SVGs** (`raster.rs`, `SVG_PIXMAP_CACHE`, 64 MiB). Keyed by
  the parsed tree's identity plus the device size. The entry holds the
  tree, so its address cannot be reused while the entry exists. This is a
  separate cache from the photos' one, so an SVG rendered at many sizes
  during a live resize evicts only other SVGs.

On a render miss, a JPEG the SVG draws at half its size or less is decoded
reduced, as for `<img>`. resvg decodes images itself and a usvg tree
cannot be edited, so the tree is written out by usvg and parsed again with
the reduced pixels (as an uncompressed PNG) in place of the JPEG and
`preserveAspectRatio="none"` on each `<image>`: usvg keeps an image at its
pixel size under a fit transform, so the smaller bitmap lands on exactly
the original box. Coverage is identical to the full render; colours differ
by a few levels. The second parse refuses every non-`data:` href, so it can
never read a file. The reduction is skipped:

- for an image inside a pattern, mask or filter, whose transform is
  relative to that subroot and so says nothing about its size on the page;
- for a tree with a nested SVG image;
- for an image drawn nearest-neighbour;
- whenever the written text does not have exactly one `<image ` tag per
  image, or a tag already carries `preserveAspectRatio`. A usvg upgrade
  that changes how images are written would trip this check (and fail the
  `gh92_` tests) rather than misplace an image.

Measured in wasm (`@otisk/preview` release builds of `main` and this
change, Bun, a 2880 x 2160 JPEG in a 928 px `<svg><image>`, five renders
each): repeat renders drop from 60–63 ms to 3–5 ms at scale 0.28, from
82–83 ms to 6–7 ms at 0.6 and from 150–152 ms to 17–18 ms at 1.1. The
first render is unchanged at 1.1 (152 ms) and 25–30 % faster at the two
smaller scales. `<img>` renders the same pixels as before. Bundle +36 KB
gzip (+1.0 %).

#### Documented degradations (foundation slice)

- Non-solid border styles approximate to solid.
- **A rounded border collapses to one edge's attributes.** The ring is
  stroked once at the first visible edge's width and colour, so the
  emitter's finer rounded treatments — per-side splits when four visible
  edges genuinely differ, `double`'s two concentric rings, the
  partial-edge open runs at a page break — approximate here, on the same
  terms as the solid-style approximation above.
- **A gradient or SVG mask's coverage plane is built once, at 300 dpi,
  and shared with the print path** (Issue 234 M5), so the preview shows
  the *same* coverage the RIP will get rather than a preview-resolution
  evaluation of the gradient. Only the resampler that places the plane
  differs (tiny-skia's blit here, the RIP's reconstruction there). This
  is why a `conic-gradient()` **mask** is exact in the preview while a
  conic `background-image` is still approximated with a radial ramp
  (tiny-skia has no sweep shader): the mask never goes through the
  preview's own gradient shader at all.
- **Mask coverage is composited in 8-bit sRGB**, not in the PDF group's
  blending colour space. The collapse from source samples to coverage is
  the *same* function on both backends
  (`otisk_image::coverage_plane`, Rec.709 luminance × alpha), so the two
  agree on what each source pixel means; what differs is the resampler
  that places it — tiny-skia's bilinear blit here, the RIP's own
  reconstruction of the `/DeviceGray` plane there — and the quantisation,
  which is 1/255 and in sRGB rather than in the print intent's space
  (Issue 234).

- **A placed PDF page (`<img src="logo.pdf">`, GH #79) paints a marked
  placeholder, not the artwork.** The print backend splices the source
  page in as a Form XObject and the logo appears; this backend has no
  PDF rasteriser, and cannot get one — the published `@otisk/preview`
  bundle targets `wasm32-unknown-unknown`, where pdfium and mupdf are
  not available and even `lopdf` fails to compile. So the preview paints
  8-pixel diagonal stripes in two greys inside a one-pixel border, at
  **exactly** the rectangle the logo will occupy.

  That rectangle is the point. Everything the preview *does* know about
  the placement — position, used size, the `object-fit` result, the
  aspect ratio, z-order, clipping — is correct and visible; only the
  artwork inside it is missing, and it is missing in a way nobody can
  mistake for finished output. Painting nothing instead would make the
  preview **silently** wrong: an author looking at a blank corner cannot
  tell "the logo is missing" from "the logo did not load" from "there is
  no logo here", and a print/preview divergence the viewer cannot see is
  the failure mode Issue 297 exists to prevent. Guessing at the artwork
  would be worse than either.

  A placed PDF is also not usable as a CSS mask source, for the same
  reason — a mask needs a coverage plane and a coverage plane needs a
  rasteriser. `mask-image: url(*.pdf)` leaves the element unmasked,
  which is what CSS Masking 1 prescribes for an invalid mask reference
  and what every browser does.

These are all consistent with the "same page, same layout" fidelity bar;
crisp/interactive rendering is the documented vector-backend follow-up.

## WASM API (`crates/otisk-wasm`)

Behind the `raster-preview` feature (implies `bindgen`). OFF by default,
so the default bundle and its `wasm_parity` baselines are unaffected.

This is the published `@otisk/preview` npm package's preview surface. CI
builds it `--no-default-features --features raster-preview,document-pdf`,
which drops the `pdf-export` feature, so the package exports no
`render_pdf` (Issue 483). Its one PDF export is `render_document_pdf`, an
sRGB PDF/A-2b document that cannot be asked for CMYK (Issue 489). Print
masters come from `otisk-server` / the `otisk` CLI. The PDF bytes are the
same on both targets; what differs is which files each build offers.

```js
// scale = dpi / 72; page_index is 0-based.
const r = render_page_rgba(html, css, margin_mm, assets, output_intent, page_index, scale);
// r.width, r.height, r.rgba (Uint8Array, straight RGBA8)
// r.diagnostics — what the render dropped (GH #35)
// r.pageCount  — pages in the document, off the same layout (GH #49)
const n = page_count(html, css, margin_mm, assets, output_intent);

// GH #49 — the same render with a pixel budget, and a failure that says
// what the render had already found. `max_pixels` is null to opt out.
const b = render_page_rgba_bounded(
  html, css, margin_mm, assets, output_intent, page_index, scale, max_pixels,
);
```

`margin_mm` is a number (millimetres, all four sides, overriding
`@page { margin }`) or `null` / `undefined` to leave the margins to
`@page` and then the 25 mm default.

`assets` / `output_intent` have the same shape the native builder takes
(`{ fetch(url): Uint8Array }` and `"srgb"` / `"fogra39"` / `"swop_v2"`).
`output_intent` still matters in the published bundle: it selects which
ICC registry entry the CMYK → sRGB approximation reads.
Draw to a canvas with:

```js
const img = new ImageData(new Uint8ClampedArray(r.rgba), r.width, r.height);
canvas.getContext("2d").putImageData(img, 0, 0);
```

### `RasterResult.diagnostics` (GH #35)

`RasterResult` carries the render's non-fatal diagnostics — the same list
`RasterPreview::diagnostics` gives a Rust host, and the same codes the print
path reports for the same document, because the two share the layout
front-end. Until GH #35 the binding called a wrapper that discarded them,
so a preview could not report a missing font or an undecodable image at
all: the render succeeded, the output looked plausible, and the only way to
find the omission was to notice it by eye.

Each entry is a `RasterDiagnostic`:

| field | type | notes |
|---|---|---|
| `code` | `string` | The stable slug — `"W0011"`, `"W0004"`. **Branch on this**, never on the prose. |
| `severity` | `string` | `"error"` \| `"warning"` \| `"info"` — the same lower-case vocabulary `otisk-server` puts on the wire. |
| `message` | `string` | Localised, human-readable. Display it; do not parse it. |
| `line` / `column` | `number \| undefined` | 1-based source position, `undefined` when the diagnostic has no span (a font fetch failure references the resolver, not a stylesheet line — so this is the common case). |

```js
for (const d of r.diagnostics) {
  if (d.code === "W0011") warnUser(`image not drawn: ${d.message}`);
}
```

The codes themselves are tabulated in
[`docs/diagnostic-codes.md`](./diagnostic-codes.md). An empty array is the
ordinary answer for a clean document.

Every raster entry point reports them — the free `render_page_rgba` and
`OtiskEngine#renderPageRgba`, and since GH #49 their bounded siblings —
because they share one `RasterResult` type, and a field populated by one
door and not another would be
indistinguishable at the call site from a document that raised nothing. The
addition is purely additive: same arguments, same pixels, and `width` /
`height` / `rgba` read exactly as before.

`pageCount` (GH #49) rides along for the same reason: `RasterPreview` has
carried it since Issue 297 and this struct dropped it, so a preview building
page navigation had to run `page_count()` as a *second* full layout pass.

The **failure** arm of these two exports still throws a stringified error
and carries no diagnostics, deliberately — see the bounded door below.

### `render_page_rgba_bounded` and `RasterFailure` (GH #49)

The engine has answered `Result<RasterPreview, FailedRaster>` since Issue
480, and until GH #49 the binding called neither it nor the bounded wrapper:
it had no bounded entry point at all, and its failures threw a bare string.
So a preview could say what a *successful* render dropped and nothing about
a failed one — and a caller who asked for page 5 of a 3-page document could
not learn the `3` without parsing prose.

The fix is a **new door**, not a changed one. Routing the shipped exports
through `FailedRaster` would mean throwing a structured object where a bare
string has always been thrown, which breaks every existing `catch` in the
published `@otisk/preview` package for a case nobody reported.
`render_page_rgba` throws exactly what it always threw; a host that wants
the list calls the other function. (Same move GH #29 made with
`Engine::try_with_font` natively and `tryRegisterFont` here: add the loud
sibling, leave the quiet one alone.)

```js
try {
  const r = render_page_rgba_bounded(
    html, css, 20, null, null, page_index, scale, 40e6,
  );
  // success: the ordinary RasterResult — pixels, diagnostics, pageCount
} catch (e) {
  switch (e.kind) {
    case "page_out_of_range": showPage(Math.min(page_index, e.pageCount - 1)); break;
    case "raster_too_large":  retryAt(scale * Math.sqrt(e.maxPixels / (e.widthPx * e.heightPx))); break;
    default:                  report(e.message);
  }
  for (const d of e.diagnostics) warnUser(d.message); // what it found before it died
}
```

`OtiskEngine#renderPageRgbaBounded(html, css, assets, page_index, scale,
max_pixels)` is the same call on the handle.

`max_pixels` bounds `width × height` and is checked **before the pixmap is
allocated**, so it is a real memory ceiling: 20 000 × 20 000 clears the
engine's per-axis cap and is 1.6 GB of RGBA. Pass `null` (or omit it) to opt
out and keep only the per-axis cap — the JS spelling of the native
`u64::MAX`. It is a `number`, not a `BigInt`: wasm-bindgen would map a `u64`
argument to `BigInt`, so `40e6` would be a `TypeError`.

`RasterFailure` is the JS projection of `FailedRaster`:

| field | type | notes |
|---|---|---|
| `kind` | `string` | `"page_out_of_range"` \| `"raster_too_large"` \| `"engine_error"` — the same `code` vocabulary `otisk-server`'s JSON error body uses for these three answers. **Branch on this.** |
| `message` | `string` | The failure's own text. The same sentence the string throw carries, minus the `resource limit exceeded:` prefix the plain door has to add when it flattens a bad page index into a resource limit. |
| `diagnostics` | `RasterDiagnostic[]` | What the render raised before it died — the list a successful render would have carried. Empty is ordinary: a document that fails before the cascade has raised nothing yet. |
| `pageCount` | `number \| undefined` | Present for `"page_out_of_range"`: how many pages the document actually laid out, which is knowable only after layout ran. |
| `widthPx` / `heightPx` | `number \| undefined` | Present for `"raster_too_large"`: the device dimensions that were refused, measured before allocation. |
| `maxPixels` | `number \| undefined` | Present for `"raster_too_large"`: the budget they exceeded, echoed back. |

A JS `throw` accepts any value, so this is an ordinary object and **not** an
`Error` — no `.stack`, and `e instanceof Error` is `false`.

Argument mistakes still throw a string even here (a malformed `assets`
object, an unknown `output_intent`, a `max_pixels` that is not a positive
finite number, an engine that cannot be built). They happen before the
render, so there are provably no diagnostics to carry.

The failure arm is tested in `crates/otisk-wasm/src/lib.rs`
(`gh49_bounded_raster_tests`) rather than in `tests/`: it ends in a
`JsValue`, and `JsValue::from_str` aborts the process outside wasm, so only
the private `JsValue`-free inner function is reachable from `cargo test` —
the split GH #29 made for `try_register_font_inner`. That the shipped exports
still throw a bare string is pinned in
`crates/otisk-wasm/tests/gh49_bounded_raster.rs`, on the source, for the
same reason.

### `OtiskEngine.registerFont` / `tryRegisterFont` (GH #29)

Registering a face on the handle is what stops `pageCount` and
`renderPageRgba` disagreeing about which fonts exist. There are two doors
onto the same registry, and they differ only in **when** you find out a
face is unusable:

```js
const engine = new OtiskEngine(0);

// The plain door. Never throws, for any input.
engine.registerFont("Brand", brandBytes);
const r = engine.renderPageRgba(html, css, null, 0, 2);
for (const d of r.diagnostics) {
  if (d.code === "W0004") warnUser(d.message); // ← the report, on the render
}

// The checked door. Throws at the call; stores nothing on a refusal.
try {
  engine.tryRegisterFont("Brand", brandBytes);
} catch (e) {
  // "tryRegisterFont(\"Brand\"): malformed WOFF2 container: …"
}
```

| Bytes | `registerFont` | `tryRegisterFont` |
|---|---|---|
| `.ttf` / `.otf` / `.ttc` (sfnt) | Registered | Registered |
| `.woff` (WOFF 1.0) | Registered — decompressed to the sfnt inside it | Registered |
| `.woff2` (WOFF 2.0) | Registered — reconstructed to the sfnt inside it (GH #62) | Registered |
| a `.woff` / `.woff2` whose container is malformed | Registered, then **`W0004` on every render** | **Throws**, naming the container |
| anything unparseable, or an `OS/2 fsType=2` restricted-embedding face | Registered, then **`W0004` on every render** | **Throws** |

Pick by what your host does with the answer. A service provisioning a
brand face at startup wants `tryRegisterFont` — it would rather fail its
own boot than serve previews in Noto Sans. A viewer that will render
whatever it is given wants `registerFont` and a look at
`RasterResult.diagnostics`.

`registerFont` **keeps** bytes it cannot use rather than dropping them,
deliberately: storing them is what gives the render something to
diagnose, and a silent drop would be GH #29's original silence with a
smaller footprint. It also keeps the signature it shipped with — the
native `EngineBuilder::with_font` contract, and an addition rather than a
change to the published `@otisk/preview` surface.

#### `fontCount()` counts submissions

`fontCount()` is the number of `registerFont` / `tryRegisterFont` calls
that stored something — **not** the number of faces the render can draw
with. `registerFont` stores whatever it is handed, so the count goes up
for a truncated `.woff2` exactly as for a `.ttf`.

That is the sentence GH #29 was really about. A host shipped a banner
renderer on the strength of this count, and found out by eye, on the
output, that the face it counted was never drawn. Read it as *"my
provisioning ran"*, which is true; for *"my provisioning will draw"*,
register every face through `tryRegisterFont` — it stores nothing on a
refusal, so on such a handle the count is a count of usable faces.

See [`docs/api-reference.md`](./api-reference.md) `## Font registry` for
the full format table and what each container costs the bundle.

## Demo + timing harness

`crates/otisk-wasm/raster-harness/` (mirrors the Issue 139
`perf-harness/`). Build the wasm and run a static server:

```sh
wasm-pack build crates/otisk-wasm \
    --target web --out-dir raster-harness/pkg --release \
    -- --features raster-preview
# populate raster-harness/fixtures/paper/ from examples/paper/ (see its README)
cd crates/otisk-wasm/raster-harness && python3 -m http.server
```

Open the page, pick a fixture + DPI, click **Render + time** — it reports
**cold** (first render, includes wasm warm-up) and **warm** (median of N
repeats) ms/page and paints the result on the canvas.

## Measured performance

Native floor (`cargo test -p otisk --features raster-preview --test
raster_preview -- --nocapture`, the `timing_cold_and_warm_paper_page`
test, `text_only` @ 96 dpi, apple-darwin release-equivalent test build):
**see the test's printed `[issue-297 native timing]` line**. The rasterise
step adds only a few ms on top of the ~1 ms/page layout cost,
well under the sub-100 ms/page target.
Browser wall-clock (Chrome, via the harness) lands in the same order of
magnitude; warm renders are well under 100 ms for a typical text page.

## Bundle size

The preview feature adds `tiny-skia` to the `otisk-wasm` bundle. The sizes
are in [`crates/otisk-wasm/README.md`](../crates/otisk-wasm/README.md#size-budget).
The default bundle (no `raster-preview`) is unchanged.

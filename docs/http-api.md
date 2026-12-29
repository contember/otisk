# `otisk-server` HTTP API

`otisk-server` is the long-running HTTP service that wraps the native
`otisk::Engine`. It is the server-side half of the **preview-then-commit**
flow: the browser renders a live preview with `@otisk/preview` (WASM,
RGB-approximate), and on commit the frontend POSTs the **same**
`(html, css, assets)` to this service, which runs the native engine and returns
the authoritative print-ready **PDF/X-4** (full CMYK + ICC).

This is an internal, synchronous request→PDF service that runs behind a private
network gateway, and **that gateway is the trust boundary**. The service itself
has **no authentication and no per-caller accounting**: Issue 487 removed the
API keys, tenants, rate limits and quotas it briefly grew, on the grounds that
identity, metering and billing belong to a service in front of this one rather
than inside a render engine. Anything that can reach these routes is trusted to
use them. What remains are the ceilings that bound what a single document can
do to the process — page count, raster pixels, body size, render concurrency
and timeout — which protect the server, not a budget. CORS is out of scope.
The asset store
is **pluggable** (Issues 435 / 442): an in-memory LRU by default, a durable disk
backend so assets survive restarts and rolling deploys, or an object store
(S3 / Cloudflare R2 / MinIO) shared across replicas for horizontal scale — see
[Asset store backends](#asset-store-backends) below.

**If you are upgrading from a build that had authentication**, note that the
server now **refuses to start** while `OTISK_API_TOKENS` is set. That is
deliberate: booting would leave you serving unauthenticated traffic while your
configuration says you are protected. Move the gate in front of the server,
then delete the variable. The removed metering knobs (`OTISK_QUOTA_*`,
`OTISK_RATE_LIMIT_*`, `OTISK_MAX_RENDERS_PER_TENANT`, `OTISK_ASSET_ISOLATION`)
only warn — losing them costs money or fairness, not access.

**Before you pin a build against this document**, read [Compatibility and the
surface revision](#compatibility-and-the-surface-revision): this API is not
under the engine's SemVer contract, and the revision it reports on
`GET /healthz` is what you assert at boot.

---

## Compatibility and the surface revision

**This API is not under the engine's SemVer contract, and it says so.** The
engine crates promise that a breaking change costs a major version;
`otisk-server`'s HTTP surface — the routes, request bodies, response bodies,
status codes and error `code`s on this page — makes a **weaker but explicit**
promise, stated in full in [`docs/versioning.md`](./versioning.md) §1.5:

1. **A breaking change may land in a minor release.** It does not wait for a
   major.
2. **Every breaking change is listed under `Breaking` in
   [`CHANGELOG.md`](../CHANGELOG.md)**, with the old and the new behaviour
   named. The changelog is the contract, not a courtesy — a break that is
   not listed there is a defect in the release.
3. **Every breaking change bumps `http_surface_revision`**, which
   [`GET /healthz`](#get-healthz) reports, in the same commit that makes the
   change. That is the half you can enforce in code instead of reading.

**Clause 3 is enforced by a gate, not by memory.** The surface described on
this page is enumerated in a committed snapshot
(`crates/otisk-server/tests/http_surface.snapshot`) — routes and their methods,
which of them require a credential, the wire fields of each body with their
JSON types, the error `code` → status map, the accepted option-value spellings
— and a test fails if the server drifts from it. The snapshot carries the
revision on its first line, so the surface and the revision move in one
reviewed diff, and a line that *disappears or changes type* cannot be
re-committed without either bumping the revision or writing down why it was
judged non-breaking. This is the same mechanism `crates/otisk/tests/public_api.snapshot`
gives the Rust surface. It is a change-detector for the people who edit the
server, not a machine-readable spec for you: it is not OpenAPI, it does not
cover numeric limits or headers, and this page remains the description you
should build against.

**Clause 2 is gated as well**, so the changelog read this page sends you on is
not itself honour-system. A revision standing above the one the last release
shipped must be explained by a `### Breaking` bullet under `## [Unreleased]` in
[`CHANGELOG.md`](../CHANGELOG.md), written in the commit that bumped and folded
into the version entry at release time — see [`docs/versioning.md`](./versioning.md)
§1.5.5. What the gate cannot check is whether the prose is *good*; that a break
is named at all, it can.

What counts as breaking (exhaustively, per §1.5.1): a request that
previously succeeded now fails; a response field removed, renamed or
retyped; the status code changing for an unchanged request; an error `code`
renamed or reused for a different condition; a route removed or moved; a
default changing so an unchanged request means something else; a previously
open route starting to require credentials.

What does **not** count, and therefore does not move the revision (§1.5.2):
a new optional request field that defaults to the old behaviour; a **new
field in a response body** — your client must ignore unknown fields; a new
error `code` on a new condition; a new route or method; a widened accepted
value set; error `message` prose (the `code` is the stable identifier); new
response headers.

So the revision is a **compatibility** number, not a feature number: it
answers *"is this the surface I was built against?"*, not *"does this build
have feature X?"*. That is also why it is a plain integer and not a semver
triple — one question, one comparison.

**Worked example — Issue 473, and why it is still revision 1.** That change
made `{"options":{"format":"pdf","dpi":300}}` render instead of `400`, gave
the two surviving raster refusals their own error `code`s, and added the
`X-Render-Diagnostics` header. None of that is a break: no request that
succeeded now fails (this is the reverse — a *widened* accepted value set),
a new response header is explicitly not breaking, and no `code` was renamed
or repointed at a different condition. A consumer built against revision 1
keeps working, unchanged, and strictly better. Bumping would have failed
every consumer's boot assert to announce that something they were already
sending had stopped being refused. See `docs/versioning.md` §1.5.2's closing
note for the two clarifications this first live application forced into the
lists.

**Worked example — Issue 475, and why it is *still* revision 1.** That change
made a refusal carry `X-Render-Diagnostics` (see [Diagnostics on a failed
render](#diagnostics-on-a-failed-render)). §1.5.2's "new response headers"
clause is the one that covers it, and it is worth saying why it still applies
when the header lands on an **error** response a client already parses:
because a header is not a body field. Nothing in `ErrorBody`,
`JobStatusBody` or the `409` body changed — no field added, removed or
retyped — so §1.5.1's response-field trigger is not engaged; the status codes
are untouched (the same renders fail, with the same `code`s); and no request
that succeeded now fails. A client that never reads the header sees a
byte-identical response, which is the test that actually matters. The reverse
would have been breaking and is not what happened: had the diagnostics gone
into `ErrorBody` as a field, that too would be additive under §1.5.2 — but it
would have split one channel across four shapes, which is a design cost the
revision does not measure.

**Worked example — Issue 487, and why it *is* revision 2.** v2.1.0 removed
authentication and per-tenant metering from this server. The removals are what
moved the number: `401 unauthorized` and the `429` / `403` quota `code`s are
gone from the error map, `retry_after` is gone from `ErrorBody`, and the
`X-Quota-*` and `Retry-After` headers are no longer emitted. Read against the
list above that is three separate triggers — a response field removed, error
`code`s removed, and (for a deployment that had set `OTISK_API_TOKENS`) a
change in what a request is answered with. It shipped in a **minor**, which
clause 1 permits, and the two things clause 1 trades for both happened: the
break is named under `Breaking` in [`CHANGELOG.md`](../CHANGELOG.md), and
`http_surface_revision` went `1` → `2` so a client asserting equality at boot
stops at startup instead of on its first authenticated call.

**Revision 3** is v3.7.0. CSS that nests more than 64 levels, and a selector
with more than 256 combinators, used to render and now get a
`500 engine_error`. No route, field or `code` changed; the trigger is a
lowered limit that refuses a body the old build accepted.

Note what this pair of examples means for reading the number: revision 2 is
**not** "the surface after 473 and 475". Those changes are in every build that
serves revision 1 *and* every build that serves 2 — the revision answers
compatibility, not feature presence. If you need to know whether a build
warns-and-renders on `{"format":"pdf","dpi":300}`, that is `engine_version`
and the changelog (it does so from v2.0.0 on), not the revision.

**Why a version is not in the path.** `/v1/render` is a real option, held in
reserve. It gets introduced when one of two things happens (§1.5.4): a
**second independent consumer** appears, on its own upgrade schedule; or a
break lands that a client **cannot absorb by dropping a field** — one where
no single request body satisfies both the old and the new server. Until then
a changelog line plus a boot-time assert cover the case, and a version
segment would touch every route, both images and the client for nothing.

---

## Preview ↔ render parity guarantee

**Identical inputs in → matching layout out.** Because the browser preview
(`@otisk/preview`) and this server call the *same* engine core, they agree on
layout by construction — the `wasm_parity` corpus proves byte-identical
native↔WASM RGB output across the fixture set, and the server adds zero layout
difference on top of a direct `Engine::render`.

**The intended difference is which files each side offers, not colour
accuracy.** The canvas preview shows CMYK as sRGB pixels, because a canvas is
RGB. The published bundle's PDF export is sRGB PDF/A-2b only (Issue 489). The
server is where CMYK output intents (FOGRA39, SWOP v2), spot separations and
PDF/X-4 are offered. The colour maths is the same pure-Rust `otisk-color` on
both targets (no `lcms2` anywhere; an earlier version of this page said
otherwise), so the colour of a server PDF and a WASM PDF of the same inputs
and intent agree. Whole-file byte identity additionally needs the same fonts:
the server registers everything in `OTISK_FONT_DIR`, while a browser caller
only has what it registers on `OtiskEngine` or serves through the resolver, so
do not cache or dedupe server and browser PDFs by hash. Build the preview and the final render from the same `html` /
`css` / asset bytes, and send print jobs to the server.

---

## Content-addressed assets

Print assets are large (a high-res CMYK image is 20–80 MB; embedded fonts
1–5 MB each), so shipping every asset inline on every render is fragile — it
trips body-size caps at multiple layers and re-uploads the same logo/font on
every invoice. Instead, **upload is decoupled from render**, content-addressed
by SHA-256:

- `PUT /assets/{sha256}` uploads one asset; the server verifies the body hashes
  to `{sha256}` and stores it. Idempotent + deduplicating (the same bytes are
  uploaded once and reused across previews **and** the final render) — within a
  callers.
- `POST /render` references assets **by hash**, so the render request stays
  small regardless of asset weight.

This also removes the SSRF surface: the server never fetches user-supplied URLs
— it only serves bytes the client already uploaded and content-verified.

The `assets` map in a render request keys the asset URL **as it appears in the
HTML/CSS** (e.g. `"fonts/Inter.woff2"`, `"img/logo.png"`) to the content hash
the client previously `PUT`. The server builds an `AssetResolver` that, for each
URL the engine asks for, looks up the hash and returns the stored bytes — the
same keying the WASM `assets` resolver uses in the browser, so the frontend can
build both maps from the same upload step.

### Font parity caveat

Uploaded `@font-face` fonts resolve through the asset path and embed exactly.
But a document relying on **system / default fonts** will diverge from the
browser preview unless the server resolves the same faces — the engine has a
bundled default face, but the container carries **no system font set**. Ship
every non-default font as an uploaded asset.

---

## API contract

#### Output format

`options.format` selects the output media type. The field is
case-insensitive, tolerates surrounding whitespace, and an omitted value
means `pdf`.

| `format` | Response `content-type` | Notes |
|---|---|---|
| `"pdf"` *(default)* | `application/pdf` | PDF/X-4, every page. |
| `"png"` | `image/png` | One page, lossless, alpha preserved. With `pages`: `application/zip`, one PNG per page. |
| `"jpeg"` (or `"jpg"`) | `image/jpeg` | One page, lossy; alpha composited onto white. With `pages`: `application/zip`, one JPEG per page. |
| `"layout"` | `application/json` | The layout report (GH #174): how the engine set the elements `options.layout.ids` names. See [Layout report](#layout-report). |

Any other value is refused with **`415 unsupported_format`**, and the error
body names the accepted set:

```json
{ "error": "unsupported_format",
  "message": "output format \"webp\" is not supported here; supported: pdf, png, jpeg, layout" }
```

**Why a refusal rather than a fallback.** Before this field existed, an
unrecognised option was silently dropped and a PDF came back under a `200`.
A caller storing the response by its requested extension — `<label>.<format>`
— therefore wrote PDF bytes to a `.png` key and recorded the wrong format,
with nothing to detect it short of sniffing magic bytes. A well-formed,
plausible, wrong result is worse than an error; this is the same call the
page ceiling makes when it answers `403` rather than returning a truncated
document.

##### Raster options

These apply to `png` / `jpeg` only. **Sending one on a `pdf` render renders
the PDF normally and reports an `option_ignored` diagnostic** naming the
field (see [Render diagnostics](#render-diagnostics)) — never a silent
no-op, and since Issue 473 no longer a `400`.

| Option | Default | Meaning |
|---|---|---|
| `page` | `0` | Which 0-based page to rasterise. A PDF is multi-page and an image is not, so the choice is explicit. Past the last page → `400 page_out_of_range`, carrying the document's real page count. Never clamped. |
| `pages` | *(unset)* | Several pages from **one** layout: `"all"`, or a list of 0-based indices in the order wanted (`[0, 2, 5]`). The answer is a zip, see [Several pages in one render](#several-pages-in-one-render). Exclusive with `page` → else `400 bad_request`; an empty list, a repeated index or any other word is `400 bad_request`; an index past the end is `400 page_out_of_range`. |
| `dpi` | `96` | Resolution in dots per inch (`scale = dpi / 72` internally). Must be finite and above 0 → else `400 invalid_dpi`. |
| `width_px` | *(unset)* | Instead of `dpi`: each page comes out exactly this many pixels wide, its height following the page's aspect ratio. `1..=20000` → else `400 bad_request`. |
| `height_px` | *(unset)* | As `width_px`, for the height. At most one of `dpi`, `width_px` and `height_px` → else `400 bad_request`. |
| `jpeg_quality` | `85` | `1..=100` → else `400 jpeg_quality_out_of_range`. `format: "jpeg"` only; sending it with `png` is an `option_ignored` diagnostic, because PNG is lossless and there is no quality to set. |

**Why `format` is refused while `dpi` is not.** The two look symmetric and
are not, and the difference is what the caller's output looks like when the
field is ignored:

| Ignored field | What you get | Harm |
|---|---|---|
| `format` | a **PDF when you asked for a PNG** | real — PDF bytes land at your `.png` key under a `200`, and nothing short of sniffing magic bytes detects it |
| `dpi` / `page` / `jpeg_quality` on a `pdf` render | **exactly the document you asked for** | none — a PDF is vector; there is no raster to scale and no single page to pick |

So `format` stays a hard `415` and the raster-only knobs warn. Refusing the
second class bought no output correctness and converted a harmless no-op into
a total render failure — including for callers that never sent `format` at
all, since the check lived in the `format`-is-absent branch.

**A field that is ignored is not validated.** `{"dpi": -5}` on a `pdf`
render warns and renders; the same value with `"format": "png"` is
`400 invalid_dpi`. Validating a value you have already decided to discard is
the worst of both answers — it refuses a request whose output would have been
correct, over a number that could not have changed it.

**Why `dpi` defaults to 96, not 72.** One CSS pixel is 1/96 in by
definition, so at 96 dpi a page authored `1080px` wide comes out exactly
1080 device px — which is what every social preset means. At 72 dpi the same
page would silently be 810 px.

**Exact pixel sizes.** A page authored in CSS px is already exact at the
default 96 dpi. `width_px` / `height_px` are for a page authored in mm (or
any page you want at a fixed width whatever its unit): the scale is set per
page, so a 96 × 48 mm page with `"width_px": 1080` is 1080 × 540.

**Colour.** Every PNG and JPEG carries the sRGB ICC profile (3 KB): the
pixels are sRGB, because the rasteriser collapses CMYK and spot colours
through the document's profiles into an sRGB proof, and the profile says so
instead of leaving each viewer to guess. For an image meant for screens,
render with `"color_profile": "srgb"`; a `fogra39` document rasterises as a
proof of the print colours.

**Trim only.** A raster covers the page's trim box. Bleed and printer's
marks are print-only and never painted.

**Resolution ceiling.** `width_px × height_px` may not exceed
`OTISK_MAX_RASTER_PIXELS` (default 25 000 000 — a 100 MB RGBA buffer,
comfortably A4 at 500 dpi). Over → **`413 raster_too_large`**, naming the
dimensions the request would have produced so you can divide down rather
than bisect:

```json
{ "error": "raster_too_large",
  "message": "the requested raster is 8000x11314 px (90512000 pixels), over this service's ceiling of 25000000; lower `dpi`, `width_px` or `height_px` (an operator can raise OTISK_MAX_RASTER_PIXELS)" }
```

The bound is an *area* budget because area is what costs memory, and it is
checked **before the buffer is allocated** — a ceiling enforced afterwards
would already have spent what it exists to protect.

**Geometry matches print.** The raster reuses the same layout the PDF path
produces, so a page rendered as PNG and the same page rendered as PDF agree
on geometry by construction; only the rasteriser differs (tiny-skia here,
the RIP there). See *Preview ↔ render parity guarantee* above.

**Page ceiling still applies.** A raster render is charged the same
`OTISK_MAX_PAGES` ceiling a PDF is: layout runs
over the whole document either way, so asking a 5000-page document for one
PNG is not a way to get it for free.

##### Several pages in one render

`"pages": "all"` (or a list) lays the document out once and paints every
selected page from that layout: a six-slide social carousel is one request,
not six. The answer is **`200 application/zip`** with one entry per page,
in the order selected, named by the 1-based page number and zero-padded to
the document's page count so they sort in page order (`page-1.png` …
`page-6.png`; `page-01.jpg` … `page-12.jpg`). Entries are stored, not
deflated (the images are compressed already), with a fixed timestamp, so
identical input gives identical bytes. Each entry is exactly the image a
`page` render of that page gives.

The shape follows from sending `pages`, not from how many pages it names:
`"pages": [3]` is a zip holding one image.

With `"store_output": true` the pages are not zipped: each is stored as its
own object, and the answer lists them in the order selected:

```json
{ "pages": [
    { "page": 0, "sha256": "9f3c…", "bytes": 81233, "key": "assets/9f3c…",
      "content_type": "image/png", "width_px": 1080, "height_px": 1350 },
    …
] }
```

`POST /render/jobs` accepts `pages` too, and its result is the same zip
under `application/zip`, byte-identical to the sync answer.

**Total ceiling.** Besides the per-page `OTISK_MAX_RASTER_PIXELS`, the
selected pages together may not exceed `OTISK_MAX_RASTER_TOTAL_PIXELS`
(default 100 000 000, about seventy 1080 × 1350 slides). It is checked after
layout and **before the first page is painted**; over it is
**`413 raster_too_large`**, naming the page count and the total. Pages are
painted and encoded one at a time, so at most one page's bitmap is held at
once, beside the encoded images of the pages done so far; the total bounds
both the work of one request and those encoded images. A single-page render
(`page`) is bounded by `OTISK_MAX_RASTER_PIXELS` alone, as before.

##### Layout report

`"format": "layout"` answers, instead of a document, the layout report for
the elements whose `id`s `options.layout.ids` names: their boxes on every
page, the lines they set with baselines, how far their content overflows,
whether it is clipped, and an explicit status. It runs the same layout as a
PDF render of the same request and writes no PDF. The JSON is the engine's
`otisk.layout/1` schema; the fields and their meaning are in
[`docs/api-reference.md`](./api-reference.md#layout-report).

```jsonc
"options": { "format": "layout", "layout": { "ids": ["title", "body"] } }
```

```json
{ "schema": "otisk.layout/1", "engine": { "version": "…", "build": "…" },
  "units": "pt", "origin": "page-top-left", "inputSha256": "…",
  "pages": [{ "width": 419.528, "height": 595.276 }],
  "elements": [{ "id": "title", "status": "complete", "reasons": [], "parent": null,
                 "fragments": [{ "page": 0, "borderBox": { … }, "contentBox": { … } }],
                 "lines": [{ "page": 0, "box": { … }, "baseline": 79.5 }],
                 "overflow": { "bottom": 0, "right": 0 }, "clipped": false, "truncated": false }],
  "diagnostics": [] }
```

- `options.layout` is required with `format: "layout"` (else `400
  bad_request`) and names at most 512 ids (else `400 bad_request`). An id no
  element carries is reported as `not-found`, not refused. A report that would
  list more than 200 000 lines over all its elements (nested ids repeat the
  same lines) is **`413 layout_report_too_large`**: the request, not the
  server, is at fault, and asking for fewer or less nested ids succeeds.
- `options.layout` on any other format, and `page` / `dpi` /
  `jpeg_quality` on a layout report, are `option_ignored` diagnostics
  (`layout_only` and `raster_only`), not refusals.
- The `OTISK_MAX_PAGES` ceiling applies as it does to a raster: `403`, never
  a report of a truncated document.
- The async route answers the same report, byte for byte, under
  `application/json`.

**Pairing a report with a PDF.** Every successful `POST /render` carries
`x-otisk-input-sha256` and `x-otisk-engine-build` headers, and the report
carries the same digest as `inputSha256`. The digest covers the HTML, the CSS,
the asset map, the options that shape the document (`page_size`,
`orientation`, `margins_mm`, `locale`, `color_profile`, `preflight`) and the
fonts this server registers (`OTISK_FONT_DIR`), and
leaves out the ones that only choose the output (`format`, `page`, `pages`,
`dpi`, `width_px`, `height_px`, `jpeg_quality`, `layout`) and the delivery fields (`store_output`,
`callback_url`). So a PDF request and a layout request that differ only in
those get the same digest; with the same engine build, the report describes
that PDF. Two servers with different font directories give different digests
for one request. The async route does not carry the two headers yet; the report body
still carries the digest.

##### The async route produces raster too

`POST /render/jobs` accepts the same `format` / `page` / `dpi` /
`jpeg_quality` options. The `done` poll reports a `content_type`, and
`GET /render/jobs/{id}/result` serves the bytes under it. An unknown format
is still refused synchronously at submit.

**The async result is byte-identical to the sync one** for identical inputs —
raster included. Both routes run the same render-and-encode function, so this
holds by construction rather than by convention, and it is pinned by a test.

A refusal that only the render can discover — an out-of-range `page`, an
over-cap `dpi` — lands on the job as `failed` carrying **the same machine
code** the sync route would have returned (`page_out_of_range`,
`raster_too_large`), so a client branches on one vocabulary for both.

#### Rendering into the store

`"store_output": true` writes the artifact to the configured object store and
answers with a small JSON body instead of the bytes:

```json
{ "sha256": "9f3c…", "bytes": 412903, "key": "assets/9f3c…",
  "content_type": "application/pdf" }
```

| Field | Meaning |
|---|---|
| `sha256` | The artifact's content hash — its address in the store, and a value you can pass straight back as an `assets` entry in a later render. |
| `bytes` | Stored length. |
| `key` | Object path within the backend: `assets/<sha256>`. |
| `content_type` | Media type of the stored bytes — `application/pdf`, `image/png`, `image/jpeg`. The store is content-addressed and holds no per-object metadata, so this response is the only place the type is stated; it is not left to be inferred from the `format` you sent. |

It works for `png` / `jpeg` on identical terms.

**Why.** With `OTISK_STORE_BACKEND=s3` pointed at your bucket, the artifact
lands where you already read, so a poster-sized PDF never travels through
your process on the way out. The read direction has always worked this way
— `assets` references content by hash, so bytes you have stored once are
not re-sent per render — and this closes the write direction.

The key is the artifact's own content hash rather than a caller-supplied
name: the store is content-addressed, so this needs no second naming
scheme. A caller who wants
their own filename copies the object after reading it.

A failed durable write
is a `503`, never a `200` naming an object that is not there.

Omitting the field (or sending `false`) is the pre-466 shape byte-for-byte.

### `GET /healthz`

Liveness / readiness. No engine work, no store access, never authenticated.

```
→ 200 {"status":"ok","engine_version":"3.7.0","build":"9f3c2a1…","http_surface_revision":3,"layout_report":[1]}
```

| Field | Meaning |
|---|---|
| `status` | `"ok"` while the process is serving. Always the first field. |
| `engine_version` | The engine version this build reports. Tag-driven for a release (`1.5.0`); a developer or CI build reports `<cargo-version>+dev`, which is deliberately not a plausible release number. |
| `build` | Exact build identity (commit sha), or `"unknown"` when none was injected. |
| `layout_report` | The layout report schema majors this server answers `format: "layout"` with (`otisk.layout/<major>`). Check the major you parse is listed before asking for a report; a build from before the report existed has no such field. |
| `http_surface_revision` | Integer revision of **this API's** request/response contract — the surface documented on this page. Bumped only by a breaking change to it (see [Compatibility](#compatibility-and-the-surface-revision)). The current surface is **revision 3**; a build from before the field existed (anything older than v2.0.0) reports no such field at all, which is *surface unknown* rather than revision 0. |

**Assert parity at boot.** If you render the same document twice — through
`@otisk/preview` (WASM) for a browser preview and through this service for
the print PDF — the native↔WASM byte-parity guarantee is what makes the
preview trustworthy, and it only holds while the two halves are the *same
engine*. They are pinned independently (an npm version on one side, an image
tag on the other), so a skew is silent: the preview is simply wrong and
nothing fails.

Compare this endpoint's `engine_version` against the WASM bundle's
`engineVersion()` (and `build` against `engineBuild()`, which is the stronger
check — two builds of one tag share a version but not necessarily bytes) and
fail loudly on a mismatch. Both sides read the same constant, so they cannot
drift from each other.

**Assert the surface revision too — it is a different question.**
`engine_version` certifies *render parity*: same engine, same pixels. It
does **not** certify *request compatibility*. Two builds can agree on
`engine_version` and still disagree about whether
`{"format":"pdf","dpi":300}` is a valid request, because the HTTP surface
rides along on the release tag and has its own contract
([Compatibility](#compatibility-and-the-surface-revision)). A client that
asserts only `engine_version` will pass its boot check and then fail on the
first render — which is exactly what v1.7.0 would have done to a client
forwarding `dpi` unconditionally.

```js
// At boot, once. Both numbers are compiled into the client.
const EXPECTED_ENGINE   = "3.7.0";  // must match your @otisk/preview pin
const EXPECTED_SURFACE  = 3;        // the API revision this client was written against

const h = await (await fetch(`${base}/healthz`)).json();  // no credential needed

if (h.engine_version !== EXPECTED_ENGINE) {
  throw new Error(`engine skew: server ${h.engine_version}, expected ${EXPECTED_ENGINE}` +
                  ` — the browser preview is no longer byte-parity with the print render`);
}
if (h.http_surface_revision === undefined) {
  throw new Error("server predates the revision field: HTTP surface unknown — read the CHANGELOG");
}
if (h.http_surface_revision !== EXPECTED_SURFACE) {
  throw new Error(`HTTP surface skew: server revision ${h.http_surface_revision},` +
                  ` client built for ${EXPECTED_SURFACE} — requests may now be rejected`);
}
```

Read the two failures differently: an **engine skew** means the preview is
lying about the output; a **surface skew** means requests may be rejected or
answered in a shape you do not parse. A missing `http_surface_revision` is a
build from before the revision existed — treat it as *unknown*, not as
revision 0.

The server never enforces any of this. It has no idea what revision you were
built against, and a server that refused a mismatched caller would turn a
warning into an outage.

The body was a bare `ok` string before v1.6. The container `HEALTHCHECK` and
any probe keying off the status code are unaffected; `status` stays the first
field for probes that grep the body.

### `HEAD /assets/{sha256}`

Presence check — lets the client skip re-uploading a known asset.

```
→ 200   present
→ 404   absent (also returned for a malformed key)
```

**Presence is global.** Every caller addresses one content-addressed keyspace,
so this answers *"is this content in the store?"* — Issue 487 removed the
per-tenant namespacing that once narrowed it to *"did **I** upload this?"*, since
with a single trust domain there is nobody to keep it from.

### `PUT /assets/{sha256}`

Upload one asset. Body is the raw asset bytes. The server computes
`sha256(body)` and compares it to the `{sha256}` path key.

```
body: raw asset bytes
→ 201 Created           stored; sha256(body) == {sha256}
→ 200 OK                already present (idempotent no-op)
→ 400 Bad Request       sha256(body) != {sha256}, or {sha256} is not 64 lowercase hex
→ 413 Payload Too Large body exceeds OTISK_MAX_ASSET_BYTES
→ 503 Service Unavailable the durable backend (disk/s3) could not persist the
                        bytes — retry; the server never answers 201 for an
                        upload the durable tier didn't retain
```

A single asset per request means the (large) bytes are bounded by the
per-asset body limit and never buffer the whole render set.

### `POST /render`

Run the engine. `Content-Type: application/json`.

```jsonc
{
  "html": "<…>",
  "css":  "…",
  "assets": { "<url-as-referenced-in-html/css>": "<sha256>", … },
  "options": {                      // all optional; engine defaults if omitted
    "page_size":     "A4",          // named, OR { "w_mm": …, "h_mm": … }
    "orientation":   "portrait",    // "portrait" | "landscape"
    "margins_mm":    10.0,          // scalar mm, OR { "top","right","bottom","left" } mm
    "locale":        "cs-CZ",       // BCP-47 tag for diagnostics
    "color_profile": "fogra39",     // "srgb" | "fogra39" | "swop_v2"
    "preflight":     "warn",        // "none" | "warn" | "fail"
    "format":        "pdf",         // "pdf" | "png" | "jpeg" | "layout"; anything else -> 415
    // layout only (format "layout"): the ids to report on. Sending it with
    // another format reports an `option_ignored` diagnostic:
    "layout":        { "ids": ["title", "body"] },
    // raster only (format png/jpeg). Sending these with "pdf" renders the PDF
    // normally and reports an `option_ignored` diagnostic naming the field —
    // see "Render diagnostics" below:
    "page":          0,             // 0-based page to rasterise
    "pages":         "all",         // OR [0, 2, 5]: several pages -> application/zip (not with "page")
    "dpi":           96,            // 96 => 1 CSS px = 1 device px
    "width_px":      1080,          // OR an exact width per page (not with dpi / height_px)
    "height_px":     1350,          // OR an exact height per page (not with dpi / width_px)
    "jpeg_quality":  85             // 1..=100, "jpeg" only (ignored on png)
  },
  "store_output": false             // Issue 466 — see "Rendering into the store"
}
```

```
→ 200 application/pdf    the PDF/X-4 bytes (start with %PDF-)
→ 200 image/png | image/jpeg  one rasterised page, when options.format asks for it
→ 200 application/zip    one image per page, when options.pages is sent
→ 200 application/json   the layout report, when options.format is "layout"
→ 200 application/json   { sha256, bytes, key, content_type } when store_output is true
                        ({ pages: [{ page, sha256, bytes, key, content_type,
                        width_px, height_px }] } with options.pages)
→ 400 Bad Request       malformed JSON, a bad asset hash, or an unknown options enum
                        value (bad_request). On the raster path every refusal has its
                        own code: invalid_dpi (dpi is not finite and above 0),
                        jpeg_quality_out_of_range (outside 1..=100 on a jpeg render),
                        page_out_of_range — the requested raster page does not exist
                        (the body carries the document's real page count; never clamped).
                        A raster-only option on a PDF render is NOT a 400 — it renders
                        and warns; see "Render diagnostics"
→ 403 Forbidden         page_limit_exceeded — the document is longer than the SERVICE
                        page ceiling (OTISK_MAX_PAGES); the truncated PDF is never
→ 413 Payload Too Large the JSON body exceeds OTISK_MAX_RENDER_BODY_BYTES, OR
                        the referenced assets total more than OTISK_MAX_RENDER_ASSET_BYTES
                        (render_assets_too_large — could never be admitted), OR
                        raster_too_large — width_px × height_px would exceed
                        OTISK_MAX_RASTER_PIXELS (checked before the buffer is allocated),
                        or the selected pages together exceed OTISK_MAX_RASTER_TOTAL_PIXELS, OR
                        layout_report_too_large — a layout report would list more than
                        200 000 lines over all its elements
→ 415 Unsupported Media Type  options.format names an output this server cannot
                        produce (unsupported_format; the body names the supported set)
                        — see "Output format" below
→ 422 Unprocessable     a referenced asset hash is not in the store (body lists the missing ones)
→ 500 Internal          engine RenderError (structured body), or the render timed out
→ 503 Service Unavail.  the asset-store backend is down (disk/object-store outage) — retry, don't re-upload
```

`503` (`store_unavailable`) is deliberately distinct from `422`
(`missing_assets`): a `422` means the asset isn't there (PUT it and retry); a
`503` means the *backend* couldn't be reached (the asset may well exist), so the
client should retry the same request rather than re-upload.

The `options` map fields map 1:1 onto the `EngineBuilder` setters
(`with_page_size` / `with_page_orientation` / `with_margins` / `with_locale` /
`with_color_profile` / `with_preflight`); an omitted field keeps the engine
default — the same defaults the `otisk` CLI ships, which already produce PDF/X-4.

### Error body shape

Every non-2xx — including the `413` for an over-cap body and the `400` for
malformed JSON — returns a structured JSON body:

```jsonc
{
  "error":   "missing_assets",       // stable machine-readable code
  "message": "1 referenced asset(s) are not in the store; PUT them and retry",
  "missing": [                        // only on 422
    { "url": "fonts/Inter.woff2", "hash": "…64 hex…" }
  ],

}
```

**Branch on `error`, never on the status.** `429` alone is ambiguous
different fixes). The code is the stable contract; the message is for humans.

### Render diagnostics

A render can succeed and still not be what you asked for. The engine
substitutes a font it could not load, drops a CSS declaration it could not
parse, truncates a box that overflowed its page — and returns a perfectly
valid `200`. Before Issue 473 the HTTP surface discarded every one of those:
`Engine::render` had handed the server a diagnostics list since 1.0 and the
server threw it away, so the one surface that renders the artwork that
actually ships was also the only one that could not say *"this rendered, but
not the way you asked"*.

**The channel is one response header:**

```
X-Render-Diagnostics: [{"code":"option_ignored","severity":"warning","count":1,"field":"dpi","reason":"raster_only"},{"code":"engine_diagnostic","severity":"warning","count":3,"diag":"W0004"}]
```

The value is a JSON array. **An absent header means no diagnostics** — a
clean render (the overwhelming majority) sends nothing at all rather than an
empty `[]`, so the common response is byte-for-byte what earlier builds sent.

#### Why a header and not a response field

`POST /render` answers in three shapes, and one diagnostic has to reach a
caller through all of them:

| Path | Response |
|---|---|
| inline | raw PDF / PNG / JPEG / ZIP bytes + `Content-Type` — **opaque**; there is no field to add |
| `store_output` | the small `StoredArtifact` JSON (`{ pages: [...] }` with `options.pages`) |
| async collect | `GET /render/jobs/{id}/result` — raw bytes again (the `done` poll is JSON) |

Two of the three carry no JSON body at all, so a body field would have been
absent exactly where you are handed bytes you cannot interpret. Turning the
inline response into a JSON envelope would reach all three and break every
existing caller to do it. A header is the only carrier the three shapes
already share — so it is stamped, identically, on the inline `200`, the
`store_output` `200`, the `done` poll, and the job result. You read one
header name and never have to know which shape you asked for.

#### Diagnostics on a failed render

**A refusal carries the same header, on both routes.** A render that
substituted a font, dropped three declarations and *then* ran past the page
ceiling answers `403` — and the `403` carries the diagnostics that explain
why the document ran long. They are what makes the refusal actionable, and
until Issue 475 they were discarded at exactly the moment they became most
useful.

```
POST /render  →  403 Forbidden
content-type: application/json
x-render-diagnostics: [{"code":"option_ignored","severity":"warning","count":1,"field":"dpi","reason":"raster_only"},{"code":"engine_diagnostic","severity":"warning","count":12,"diag":"W0003"}]

{ "error": "page_limit_exceeded", "message": "render produced at least 3 pages, over this service's ceiling of 2; …" }
```

**Why the header and not a field in the error body**, which is where you
already look when something fails: because *your failure is not always an
error body*. On the async route a failed job is reported by a `200` poll
(`{"status":"failed", …}`) and a `409` collect — neither is an `ErrorBody`.
A `diagnostics` field would therefore have had to be added to three
different JSON shapes, and you would need four readers (sync success header,
sync failure body, poll body, collect body) for one channel. The header is
the only carrier every one of those shapes already has. **Sync and async
report byte-identical values for the same input**, and a test pins it.

The second reason is smaller and still worth stating: diagnostics are a
property of a *render*, not of an *error*. On the header they appear exactly
when a render happened; in `ErrorBody` they would be a field on every error
and `404` on this surface, permanently absent.

**Which failures carry them:**

| Failure | Carries |
|---|---|
| the page ceiling, on a PDF or a raster render (`403 page_limit_exceeded`) | everything the render reported |
| a raster encode failure, after the page was laid out | everything the layout reported |
| a post-render storage refusal (`503 store_unavailable` on `store_output`) | everything the render reported |
| an engine `RenderError` on a PDF render (`500 engine_error`) | everything the render reported before it failed (Issue 477) |
| the raster refusals the engine itself raises (`400 page_out_of_range`, `413 raster_too_large`), and an engine `RenderError` reached through a raster render | everything the render reported before it failed (Issue 480) |
| a layout report the engine refuses (`413 layout_report_too_large`, or an engine `RenderError` through a layout render) | everything the layout reported before it failed (GH #174) |
| **a timeout (`500 render_timeout`) or a panic (`500 internal_error`)** | **the request-level entries only — see below** |
| a refusal *before* the render (`400`, `415`, `422`) | nothing: no header at all, because nothing rendered |

**The remaining gap is a timeout or a panic, and it is deliberate and
bounded.** Those two paths have no returned value to read diagnostics from: a
synchronous render cannot be cancelled, so a timeout abandons a task that is
still running, and a panic leaves nothing behind. Reporting anything there
means collecting diagnostics *as they are raised* — a live sink threaded
through the engine boundary and shared across threads, written by the render
thread and read by the timing-out one — in exchange for a report on the one
class of failure where "this document is too slow" is already the entire
finding. It was weighed and declined; if a caller ever needs it, it is a
follow-up on that concurrency question, not a gap in this channel. What those
responses *do* carry is the request-level `option_ignored` entries, which are
known before the render starts.

The engine's own failures used to sit in this paragraph, for a weaker reason:
they *returned*, but the engine had nowhere to put the diagnostics it had
raised, so they died with the error value. Issue 477 gave the PDF path an
additive entry point that carries them beside the error, and Issue 480 gave
the raster path the same — so a document whose fonts fell back and whose boxes
overflowed and which *then* failed PDF emit reports the `500` **and** what it
saw on the way down, and a raster request for a page that does not exist, or
at a resolution over the ceiling, reports the `400` or the `413` **and** what
the layout that discovered it had already raised. That the engine knew is not
a guess: `page_out_of_range` names the document's real page count, which is
only knowable once layout has run.

**Every failure that reaches a value now reports what that value carried.**
The two above are the two that reach no value at all, and that is why they are
the whole of the remainder — checked path by path when Issue 480 landed, not
assumed.

A **pre-render** refusal carries no header at all, and that is the honest
answer rather than an omission: request validation refused before the engine
ran, so there is no render to report on — and the request-level list is built
by the very validation that failed, so it is not even complete. Such a
response is byte-for-byte what every earlier build sent.

#### The `code` vocabulary

Same contract as the error `code`: a stable machine-readable identifier you
branch on, never prose. **New codes may be added** for new conditions — that
is not a breaking change (see [Compatibility and the surface
revision](#compatibility-and-the-surface-revision)) — so ignore a `code` you
do not recognise rather than failing on it.

| `code` | Extra fields | Meaning |
|---|---|---|
| `option_ignored` | `field`, `reason` | A field in `options` had no effect on the output that was produced. `field` names it verbatim; `reason` is `raster_only` (a raster knob on a `pdf` render or a layout report), `jpeg_only` (`jpeg_quality` on a `png`) or `layout_only` (`layout` on a `pdf` or raster render). |
| `engine_diagnostic` | `diag` | A non-fatal diagnostic the render itself raised. `diag` is the engine's own stable slug — `W0004` font not found, `W0009` overflow truncated, … — see [`docs/diagnostic-codes.md`](./diagnostic-codes.md). |
| `diagnostics_truncated` | — | The list was longer than the bound; `count` is how many entries were dropped. |

Every entry carries `code`, `severity` (`error` \| `warning` \| `info`) and
`count`.

**`count` is an occurrence count, and it is what makes the header bounded.**
Entries are aggregated by code: a document with 247 truncated boxes produces
*one* entry reading `"count":247`, not 247 entries. Without that the header
would be unbounded in the size of the document, and no entry cap could fix it
without hiding genuinely distinct diagnostics.

**Engine diagnostics are not (yet) one HTTP code each.** They travel under
the single `engine_diagnostic` code with the engine's slug in `diag`, because
promoting individual `DiagCode`s to stable HTTP-contract status is a larger
piece of work than this channel. The consequence to plan for: the *set* of
`diag` values you may see is the engine's, and it grows with the engine —
`docs/diagnostic-codes.md` is its contract, this document is not. Branch on
`code` freely; treat `diag` as a value you log and look up.

#### The bound, and how truncation is visible

At most **16 entries**, plus a `diagnostics_truncated` entry when there were
more:

```
X-Render-Diagnostics: [ …16 entries… ,{"code":"diagnostics_truncated","severity":"info","count":4}]
```

Exceeding the bound is therefore *visible*: a short list that looked complete
would be the same class of lie this channel exists to end. Because every
token in the value comes from a closed vocabulary — a fixed code, a fixed
severity, a five-character engine slug, an integer — and **no
caller-controlled text ever enters the header**, the entry cap implies a byte
cap of well under 2 KiB, comfortably inside any proxy's header budget. It
also means the value is always pure ASCII, with no escaping or
header-injection question to answer.

#### What a diagnostic never does

- **It never changes a rendered byte.** A render carrying diagnostics is
  byte-identical to the same render without them; the diagnostics are read
  off a value the engine was already producing. Pinned by a test.
- **It never changes the status code.** The header rides on whatever status
  the render was going to produce — a `200`, or the `403` the page ceiling
  was always going to return. A condition serious enough to refuse is an
  error, with an error body; a diagnostic never creates one, and never
  suppresses one.
- **It is not a substitute for `preflight`.** `options.preflight: "fail"` is
  still what turns a preflight finding into a refusal.

---

## Async render jobs (`/render/jobs`)

`POST /render` is **synchronous**: the client holds the connection until the PDF
is ready, bounded by `OTISK_RENDER_TIMEOUT_MS`. That is the right default for
typical documents. For a **heavy** job (hundreds of pages, large images) that
could exceed a sensible HTTP timeout or tie up a connection for its whole
duration, submit it **asynchronously** instead: you get a job id immediately,
then poll for completion and collect the bytes.

**When to use which.** Default to the sync `POST /render`. Reach for the async
job path only when a render is large enough to risk a gateway timeout or you
don't want to hold the request open. The **result is byte-for-byte identical**
between the two modes for identical inputs — the async worker runs the exact
same engine call — so the choice is purely about transport, never output.

> **Scope.** **Polling is the default and is unchanged.** A completion
> **webhook** is available as an opt-in extra (see
> [Completion webhooks](#completion-webhooks-callback_url)); it is off unless an
> operator configures an egress allow-list. Job **metadata** (status,
> timestamps, error, the result pointer) is always in-memory, bounded by a
> retention TTL (`OTISK_JOB_RETENTION_MS`). The **result PDF bytes** live inline
> in that record by default, or — opt-in — in the durable asset store (see
> [Result durability](#result-durability)). Cross-restart recovery of
> *in-flight* jobs and signed (HMAC) callbacks remain deferred follow-ups.

### `POST /render/jobs` — submit

Same JSON body as `POST /render` (`html`, `css`, `assets`, `options`), plus one
optional extra field, `callback_url` (see
[Completion webhooks](#completion-webhooks-callback_url)). Validates + pins the
referenced assets exactly like the sync route, enqueues the job, and returns
**immediately** — no render on the request thread.

```
→ 202 Accepted          { "job_id": "…", "status": "queued" }
                        Location: /render/jobs/{job_id}
→ 400 / 413 / 422       same validation failures as POST /render (e.g. a missing
                        asset is a synchronous 422 — no job is created)
→ 400 Bad Request       callback_url_rejected — the supplied callback_url is not
                        permitted by the egress policy (no job is created and no
                        outbound connection is attempted)
```

The queue is **bounded** (`OTISK_JOB_QUEUE_MAX`, default 64): every queued job
pins its referenced assets and holds its sources, so the bound is the memory
backstop against a submit flood. Queued jobs hold no asset *bytes* — those are
copied under a render permit when a worker picks the job up.

### `GET /render/jobs/{id}` — poll

```jsonc
// queued / running:
{ "job_id": "…", "status": "queued" }          // or "running"

// done:
{ "job_id": "…", "status": "done",
  "size": 482910,                                // result byte length
  "content_hash": "…64 hex…",                    // sha256 of the result bytes
  "content_type": "application/pdf",             // or image/png, image/jpeg, application/zip
  "result_location": "/render/jobs/{id}/result" }

// failed (same { error, message } shape as the sync 500 body):
{ "job_id": "…", "status": "failed",
  "error": "engine_error", "message": "…" }
```

```
→ 200 OK                the status body above
→ 404 Not Found         unknown id, or a result
                        that expired past OTISK_JOB_RETENTION_MS
```

A **terminal** poll — `done` *or* `failed` — carries the
`X-Render-Diagnostics` header ([Render diagnostics](#render-diagnostics)) for
the render behind it. On `done` that is because the poll is where you decide
what to do with the artifact, and having to fetch the bytes first just to
learn the render substituted a font would be the wrong way round. On `failed`
it is because the diagnostics are what explain the failure: the body's `error`
says the render was refused, the header says what it saw on the way there.
The value is byte-identical to what `POST /render` returns for the same body,
whether that answer is a success or a refusal.

A finished job is retained for `OTISK_JOB_RETENTION_MS` (default 10 min) then
reaped; after that, both poll and collect are `404` (`job_not_found`). Unknown,
expired and not-yours are deliberately indistinguishable — the same status, the
same body, the same headers.

A `queued`/`running` job whose worker never delivers a verdict (e.g. the
process was restarted mid-render) fails over to `failed` (with a "lost —
resubmit" diagnostic) after `OTISK_JOB_INFLIGHT_TTL_MS` (default 1 h), so no
job id polls as in-flight forever.

### `GET /render/jobs/{id}/result` — collect

```
→ 200 <content_type>    the rendered bytes — byte-identical to POST /render for
                        the same inputs. application/pdf, or image/png /
                        image/jpeg for a raster job, or application/zip for
                        a raster job with options.pages; the poll body's
                        content_type says which before you fetch
→ 404 Not Found         unknown / expired id
→ 409 Conflict          the job is not done yet (queued/running) or failed —
                        poll GET /render/jobs/{id} to wait / read the failure
```

The `200` carries the same `X-Render-Diagnostics` header the sync route would
have returned for the same body ([Render diagnostics](#render-diagnostics)).
The diagnostics are recorded on the job record when the worker finishes,
because by the time you collect, the render is long over — the async path is
the one shape that could otherwise never say what happened during its own
render.

The `409` for a **`failed`** job carries them too: it is still an answer about
that job, and it reports exactly what its poll reports. (A `409` for a job
that is merely `queued`/`running` carries no header — there is nothing to say
yet.)

### Completion webhooks (`callback_url`)

Polling is the default. If you would rather be told, pass a `callback_url` on
`POST /render/jobs`; when the job reaches a terminal state the server POSTs one
small JSON notification to it:

```jsonc
POST <your callback_url>
Content-Type: application/json

{ "job_id":          "…",
  "status":          "done",                       // or "failed"
  "content_hash":    "…64 hex…",                   // null on "failed"
  "size":            482910,                       // null on "failed"
  "result_location": "/render/jobs/{id}/result" }  // null on "failed"
```

It **links, it does not push**: the PDF is collected from `result_location`
exactly as a poller would collect it — the server never streams megabytes into
your handler. All five keys are always present, so the shape is stable.

Delivery is **best-effort**. Whatever happens to your receiver, the job is
untouched: the terminal state and the result are stored *before* the
notification is attempted, delivery runs on a detached task, and
`GET /render/jobs/{id}/result` keeps serving the bytes. A failed delivery is
logged and nothing else. Anything you must not miss should still be reconciled
by polling.

- **Timeout**: `OTISK_CALLBACK_TIMEOUT_MS` (default 5 s) per attempt.
- **Retries**: `OTISK_CALLBACK_MAX_ATTEMPTS` (default 3, ceiling 5) with
  exponential backoff from `OTISK_CALLBACK_BACKOFF_MS` (default 200 ms).
  Retried on a connection failure, a timeout, `5xx`, or `429`. **Not** retried
  on any other status — that is your receiver's final answer.
- **Redirects are never followed.** A `3xx` is logged as a non-retryable
  rejection. (Following one would let a `302` walk the server into an internal
  address, which is the whole thing this design prevents.)
- **The response body is read up to `OTISK_CALLBACK_MAX_RESPONSE_BYTES`**
  (default 64 KiB) and then dropped. Reply with an empty `200`.
- **Concurrent deliveries** are capped by `OTISK_CALLBACK_MAX_INFLIGHT`
  (default 8).
- The request carries no authentication. **Signed (HMAC) callbacks are a
  deferred follow-up** — until then, treat a notification as a hint and verify
  by fetching `result_location` (which *is* authenticated) rather than trusting
  the body. `content_hash` lets you verify the bytes you collect.

#### Egress policy — `OTISK_CALLBACK_ALLOW` (deny by default)

A `callback_url` makes the server open an outbound connection to an address a
*caller* named. That is a server-side request forgery (SSRF) surface, so it is
locked down hard and it is **off until you configure it**.

`OTISK_CALLBACK_ALLOW` is a comma-separated allow-list. **Unset or empty means
no callbacks at all**: a submit carrying `callback_url` is rejected with `400`
(`callback_url_rejected`) and the server performs no outbound HTTP whatsoever.
An existing deployment that never sets this variable is byte-for-byte on the
polling-only path.

| Entry form | Example | Matches |
|---|---|---|
| host name | `hooks.example.com` | that host, exactly (case-insensitive) |
| domain suffix | `.example.com` | `example.com` and any subdomain |
| IP literal | `192.0.2.10` | that address, written literally in the URL |
| CIDR block | `10.0.0.0/8`, `127.0.0.1/32` | any address in the block |

Every URL passes **two** gates:

1. **Name gate** — the host *as written* must match a name/suffix entry (or, for
   an IP-literal host, an IP/CIDR entry).
2. **Address gate** — the target is resolved and **every** resolved address must
   be globally routable, or explicitly covered by a CIDR entry. Allow-listing a
   name is not enough: if `hooks.example.com` resolves to `169.254.169.254`, the
   submit is refused. Blocked by default: loopback (`127.0.0.0/8`, `::1`),
   link-local (`169.254.0.0/16` — **including the cloud metadata endpoint
   `169.254.169.254`** — and `fe80::/10`), RFC-1918 (`10/8`, `172.16/12`,
   `192.168/16`), CGNAT `100.64/10`, unique-local `fc00::/7`, `0.0.0.0/8`,
   NAT64, multicast and reserved space.

A CIDR entry can deliberately re-open a blocked range — `OTISK_CALLBACK_ALLOW=127.0.0.1/32`
is a legitimate test-deployment or sidecar-receiver configuration — but only if
it is **at least as specific** as the range it overrides. A blanket `0.0.0.0/0`
therefore means "any public IP literal" and can *never* hand back loopback or
the metadata endpoint.

Two further properties worth knowing:

- **The connection is pinned to the validated address.** The name is resolved
  once, at submit; delivery connects to that exact IP and sends the original
  `host:port` as the `Host` header. There is no second lookup, so there is no
  DNS-rebinding window between "checked" and "connected".
- **`http://` only.** This build links no TLS stack, so an `https://` callback
  URL is refused at submit with a message saying so — never silently downgraded
  to cleartext. Put an in-network receiver (or a TLS-terminating hop you
  control) in front if you need transport security.

A malformed allow-list entry is a **hard startup error**: a typo in a security
control must never silently change the policy.

```bash
# Off (the default): callback_url is rejected, no egress is possible.
unset OTISK_CALLBACK_ALLOW

# A named receiver, which must also resolve to a public address.
export OTISK_CALLBACK_ALLOW="hooks.example.com,.events.example.com"

# A sidecar on loopback — explicit, specific, and deliberate.
export OTISK_CALLBACK_ALLOW="127.0.0.1/32"
```

```bash
curl -sS -X POST http://localhost:8080/render/jobs \
  -H 'content-type: application/json' \
  -d '{"html":"<h1>Hi</h1>","css":"","callback_url":"http://hooks.example.com/otisk"}'
# → 202 { "job_id":"…", "status":"queued" }
# → 400 { "error":"callback_url_rejected", "message":"…" } if the policy refuses it
```

### Result durability

`OTISK_JOB_RESULT_STORE` selects **where a finished job's PDF bytes live**:

| Value | Bytes live in | Survives restart? | Trade-off |
|-------|---------------|-------------------|-----------|
| `memory` *(default)* | the in-memory job record (inline) | No | byte-for-byte the v1 (Issue 437) behaviour; large results sit in RAM until the TTL expires — a memory-pressure risk under many concurrent finished jobs. |
| `shared` | the configured `OTISK_STORE_*` asset store, **keyed by the result's content hash** | Yes, with a `disk`/`s3` asset backend | the heavy bytes leave RAM (the record keeps only a hash + size + a pin); an identical re-render → **one** stored blob (free dedup). One extra store round-trip on collect. |

The durable path **reuses the same content-addressed `AssetStore`** the asset
upload routes use (Issues 435 / 442) — it is not a separate storage system. The
result's SHA-256 (`content_hash`, the one the poll already reports) is its asset
key, so a result and an identical re-render share a single blob.

`…/result` returns the **byte-identical** PDF either way — the durable round-trip
changes nothing about the bytes. The poll body's `size` / `content_hash` come
from the lightweight record, so polling never materialises a durable result's
bytes.

**The two retention clocks.** Job *metadata* still expires by
`OTISK_JOB_RETENTION_MS`; the asset store has its own lifecycle (the in-memory
LRU evicts by byte budget; `disk`/`s3` GC is external). To keep them consistent,
a durable result **pins** its key in the asset store's eviction tier for exactly
as long as its metadata record lives — so a collectable job's bytes can never be
evicted before the job itself expires. When the record is reaped at TTL the pin
drops and the bytes become reclaimable. (A never-evicting `disk`/`s3` backend
pins on a no-op tier; the bytes simply outlive the metadata until external GC.)
If a durable write can't be confirmed (a backend outage), that one job
gracefully falls back to inline-in-RAM bytes rather than returning a result the
collect route can't fetch.

> **Out of scope.** A `running` job lost to a process crash is **not** recovered
> — the engine render isn't resumable, so it is simply absent (`404`) on
> restart. `shared` persists *completed result bytes* only, not in-flight job
> state; the metadata map itself is always in-RAM.

### Concurrency

Async workers and the sync `POST /render` share **one global render
concurrency cap** (`OTISK_MAX_CONCURRENT_RENDERS`): a flood of async jobs cannot
push the total in-flight render count past the bound. Excess jobs sit `queued`
until a slot frees. `OTISK_JOB_WORKERS` only bounds how many workers drain the
queue — the render cap is still the global ceiling.

The count cap bounds render *count*, not *memory*: each admitted render still
copies its full referenced-asset set into a private resolver, so
`OTISK_MAX_CONCURRENT_RENDERS × largest-asset-set` is the unbounded worst case
(8 renders × an 800 MB set ≈ 6.4 GB). A second, **byte-aware** bound —
`OTISK_MAX_RENDER_ASSET_BYTES`, also shared by sync + async — caps the total
in-flight asset-copy bytes: before a render copies its assets it reserves their
byte size from the budget, so the sum of all concurrent copies can never exceed
the budget regardless of how many renders the count cap admits. A render whose
asset set alone exceeds the whole budget is a deterministic `413`
(`render_assets_too_large`) — it could never be admitted; one that would exceed
the *remaining* budget waits (like the count cap) until earlier renders free
their bytes.

**Every render runs on its own 64 MiB stack** (GH #193). The engine admits
documents nested up to 1024 levels and recurses once per level, which needs
about 16–20 MiB of stack in a release build; the blocking pool's 2 MiB threads overflowed at about
140 nested elements and aborted the whole process. The render therefore runs
on a dedicated thread with a 64 MiB stack, whatever runtime the server runs
on. That is address space reserved per running render, not memory committed:
pages are touched only as deep as a render recurses. A document past the
engine's depth limit is refused before any recursion, with
`500 engine_error` and a message starting "resource limit exceeded: DOM
nesting depth". A stylesheet or `style` attribute that nests more than 64
levels of parentheses or of at-rule blocks is refused the same way, with
"resource limit exceeded: CSS nesting depth" (GH #210), and a selector with
more than 256 combinators with "resource limit exceeded: a CSS selector". An
SVG that nests more than 64 levels, counting what its elements refer to and
the SVG images inside it, or that refers to itself in a loop, does not fail
the render: it is left out of the page with the warning `W0020`. So is one
that takes more work than a million plain elements, where what is used again
counts again, a use of a mask, clip path, pattern or filter counts as 16
elements on top of its content, and texts, paths and images count by their
size. So is a gzipped SVG that unpacks to more than 64 MiB.

Known limits: both bound the work, not the time. An SVG just within them can
take many seconds, and `max_render_seconds` does not stop it while an SVG
library works on it. A server that renders documents of strangers needs a
time limit from outside, around a process it can end.

**Every distinct font stays in memory for the life of the process** (GH #187).
The engine keeps one copy of each distinct font program it has parsed, because
its parsed faces borrow their bytes for good. Before #187 it kept a copy per
render; now a font that comes back (an `OTISK_FONT_DIR` face, the same
`@font-face` file on every request) costs nothing more. A server whose
clients upload many different fonts, or a freshly subset font on each
request, still grows by each new font's size. Restart it periodically if that
is your traffic.

---

## Size caps at every layer

Two different caps, both configured explicitly so a `413` is clean (never an
OOM):

| Cap                     | Default | Env var                       | Applies to        |
|-------------------------|---------|-------------------------------|-------------------|
| per-asset body          | 128 MB  | `OTISK_MAX_ASSET_BYTES`       | `PUT /assets`     |
| per-render JSON body    | 4 MB    | `OTISK_MAX_RENDER_BODY_BYTES` | `POST /render`    |
| in-memory store / cache | 1 GB    | `OTISK_STORE_MAX_BYTES`       | LRU eviction (memory backend, or the `disk` hot cache) |
| in-flight render asset copies | = `OTISK_STORE_MAX_BYTES` (1 GB) | `OTISK_MAX_RENDER_ASSET_BYTES` | total asset bytes copied across all concurrent renders; over-whole-budget set → `413 render_assets_too_large` |

The render body cap is small on purpose — the body references assets **by
hash**, so it stays in the KB range. axum's stock `DefaultBodyLimit` (2 MB) is
overridden **explicitly per route** so the contract is auditable.

**Match the surrounding layers.** A large `PUT /assets` body must clear every
hop, not just axum:

- **axum** — `DefaultBodyLimit::max(OTISK_MAX_ASSET_BYTES)` (set per-route).
- **reverse proxy** — e.g. nginx `client_max_body_size 128m;` (the stock
  default is ~1 MB and will reject large uploads before they reach the server).
- **platform request ceiling** — Cloud Run caps a request at ~32 MB; **AWS API
  Gateway is a hard 10 MB**. For assets larger than the platform ceiling, put
  the server behind a load balancer that streams (ALB / Cloud Run direct), not
  an API-Gateway-style proxy.

---

## Configuration (`OTISK_*` env)

| Var                            | Default        | Meaning                                            |
|--------------------------------|----------------|----------------------------------------------------|
| `OTISK_BIND`                   | `0.0.0.0:8080` | TCP listen address.                                |
| `OTISK_MAX_ASSET_BYTES`        | `134217728`    | per-asset `PUT` body cap (128 MB).                 |
| `OTISK_STORE_BACKEND`          | `memory`       | asset store backend: `memory` \| `disk` \| `s3`.   |
| `OTISK_STORE_DISK_ROOT`        | `./otisk-assets` | CAS directory root (backend `disk`).             |
| `OTISK_STORE_S3_BUCKET`        | *(unset)*      | object-store bucket (required for `s3`; compiled into the published image + tarballs, see [`s3`](#s3--object-store-s3--cloudflare-r2--minio)). |
| `OTISK_STORE_S3_ENDPOINT`      | *(unset)*      | custom S3 endpoint — Cloudflare R2 / MinIO. Unset → AWS default host. |
| `OTISK_STORE_S3_REGION`        | *(unset)*      | S3 region (R2 uses `auto`).                        |
| `OTISK_STORE_S3_ACCESS_KEY_ID` | *(unset)*      | S3 access key id; unset → standard `AWS_*` / instance-role chain. |
| `OTISK_STORE_S3_SECRET_ACCESS_KEY` | *(unset)*  | S3 secret access key; unset → standard chain.      |
| `OTISK_STORE_MAX_BYTES`        | `1073741824`   | in-memory store / hot-cache budget (1 GB; LRU evicts). |
| `OTISK_MAX_RENDER_BODY_BYTES`  | `4194304`      | `POST /render` JSON body cap (4 MB).               |
| `OTISK_RENDER_TIMEOUT_MS`      | `30000`        | wall-clock budget for one render.                  |
| `OTISK_FONT_DIR`               | *(unset)*      | directory of font files (`.ttf` / `.otf` / `.ttc` / `.woff` — GH #29 — and `.woff2` — GH #62; both WOFF containers are reconstructed to the sfnt inside them, so a directory of web fonts provisions the same faces a directory of desktop fonts does) read **once at startup** and registered on every render's engine. Each face is usable by the family name it declares in its own `name` table, from HTML text and SVG `<text>`, with **no `@font-face` rule in the request**. Without it the only way to get a face into a server render is to inline an `@font-face` rule carrying base64 bytes into every request body. A document's own `@font-face` still wins for the same family. An unreadable directory is not fatal — the service boots and renders with the bundled faces. |
| `OTISK_MAX_PAGES`              | `100`          | **service** ceiling on one render's page count (Issue 462). Over → **`403`** `page_limit_exceeded`. The engine *truncates* at its page limit rather than erroring, so the server renders with `ceiling + 1` and counts pages to detect the overrun — without this the caller would receive a silently shortened PDF with a `200`. Raising it raises the engine's limit too; budget memory and wall clock to match. |
| `OTISK_MAX_RASTER_PIXELS`      | `25000000`     | ceiling on `width_px × height_px` for a `png`/`jpeg` render (25 MP ≈ a 100 MB RGBA buffer; A4 at ~500 dpi). Over → **`413`** `raster_too_large`. An *area* budget because area is what costs memory, and checked **before** the buffer is allocated. The engine's own 20 000 px per-axis cap does not bound this: 20 000 × 20 000 clears it and is 1.6 GB. |
| `OTISK_MAX_RASTER_TOTAL_PIXELS` | `100000000`  | ceiling on the summed `width_px × height_px` of every page one `png`/`jpeg` render paints (`options.pages`). Over → **`413`** `raster_too_large`, checked before the first page is painted. Pages are painted one at a time, so the bitmap in memory is one page; this bounds the request's work and the encoded images it holds. A single-page (`page`) render is not held to it. |
| `OTISK_MAX_CONCURRENT_RENDERS` | `num_cpus`     | semaphore bounding concurrent render *count* (shared by sync **and** async jobs). |
| `OTISK_MAX_RENDER_ASSET_BYTES` | `OTISK_STORE_MAX_BYTES` (1 GB) | total in-flight render asset-copy *byte* budget (shared by sync **and** async); bounds peak asset-copy memory the count cap alone does not. Over-whole-budget → `413`. |
| `OTISK_JOB_WORKERS`            | `num_cpus`     | async-job background worker count (see [Async render jobs](#async-render-jobs-renderjobs)). |
| `OTISK_JOB_RETENTION_MS`       | `600000`       | how long a finished async job + result is retained before it expires → `404` (10 min). |
| `OTISK_JOB_QUEUE_MAX`          | `64`           | max accepted-but-not-yet-running async jobs; a submit beyond this is `429 queue_full` (no job created). |
| `OTISK_JOB_INFLIGHT_TTL_MS`    | `3600000`      | after this long without a worker verdict, a `queued`/`running` job fails over to `failed` ("lost"; 1 h). |
| `OTISK_JOB_RESULT_STORE`       | `memory`       | where finished async-job PDF bytes live: `memory` (inline in RAM, the v1 default) or `shared` (the durable `OTISK_STORE_*` asset store, keyed by content hash). See [Result durability](#result-durability). |
| `OTISK_CALLBACK_ALLOW`         | *(unset)*      | egress allow-list for async-job `callback_url` webhooks (host / `.suffix` / IP / CIDR, comma-separated). **Unset/empty ⇒ callbacks are off and the server makes no outbound requests at all.** See [Egress policy](#egress-policy--otisk_callback_allow-deny-by-default). |
| `OTISK_CALLBACK_TIMEOUT_MS`    | `5000`         | per-attempt wall-clock budget for one callback POST. |
| `OTISK_CALLBACK_MAX_ATTEMPTS`  | `3`            | total callback attempts (first + retries); clamped to 5. |
| `OTISK_CALLBACK_BACKOFF_MS`    | `200`          | base retry backoff; attempt *n* waits `backoff × 2^(n-1)`. |
| `OTISK_CALLBACK_MAX_INFLIGHT`  | `8`            | cap on concurrent in-flight callback deliveries. |
| `OTISK_CALLBACK_MAX_RESPONSE_BYTES` | `65536`   | cap on how many response bytes a callback receiver may make the server read. |
| `OTISK_LOG` / `RUST_LOG`       | `info`         | `tracing-subscriber` env filter.                   |

The engine's own `ResourceLimits` (pages, wall-clock time, decoded `data:`
URL size) bound a single render. The engine does **not** cap its memory use,
so give the container a memory limit; the server has no setting for it. The
HTTP layer adds the body + concurrency caps on top, and aligns the
engine's wall-clock limit (`max_render_seconds`) to `OTISK_RENDER_TIMEOUT_MS`
— the HTTP timeout only detaches the response, so the engine limit is what
actually stops a runaway render and frees its concurrency slot. The render
runs on `tokio::task::spawn_blocking` so a heavy multi-page job doesn't stall
the async reactor. Two admission bounds gate the memory-heavy step: the
concurrency semaphore caps how many renders run at once, and the asset-byte
budget (`OTISK_MAX_RENDER_ASSET_BYTES`) caps how many asset-copy bytes are
resident at once — the count cap alone does *not* bound memory, since each
admitted render still copies its full asset set. Asset bytes are copied into a
render's resolver only *after* it holds both a concurrency permit and its byte
reservation, so waiting requests and queued jobs cost pins + sources, not asset
copies.

---

## Asset store backends

Assets are content-addressed (key = `sha256(bytes)`), which makes the store
trivially safe to share: two replicas — or two `PUT`s — of the same key write
identical content, so there is no write-conflict to coordinate and every `put`
is idempotent. `OTISK_STORE_BACKEND` selects where those bytes live.

| Backend  | Durable? | Shared across replicas? | External dep | Use it for |
|----------|----------|-------------------------|--------------|------------|
| `memory` *(default)* | No — lost on restart | No | none | single instance, dev, v1 parity |
| `disk`   | **Yes** — survives restart | Yes, if the root is a shared volume | none | single host / a shared volume |
| `s3`     | **Yes** — in the bucket | **Yes** — shared across replicas | `object_store` (feature-gated) | horizontal scale (R2 / S3 / MinIO) |

A **misconfigured backend fails fast at startup** — an unknown
`OTISK_STORE_BACKEND`, or a `disk` root that can't be created/written, aborts
the process with a clear error rather than silently falling back to a different
(or empty) store. The default stays `memory`, so existing deploys are
unchanged.

### `disk` — content-addressed directory

Each asset is stored at `<OTISK_STORE_DISK_ROOT>/<aa>/<sha256>` (a 256-way
fan-out by the first two hex chars, so one directory never holds millions of
files). Writes are atomic (temp file + `rename`), so a concurrent reader never
sees a half-written file and a crash mid-write leaves at most an orphan temp
file.

The in-memory LRU sits **in front** of disk as a read-through hot cache
(`OTISK_STORE_MAX_BYTES`): the first `get` of a key reads disk and warms the
cache; subsequent reads are served from memory without touching disk. The disk
tier is the durable source of truth; the cache tier is what an in-flight render
pins against eviction.

Point `OTISK_STORE_DISK_ROOT` at a durable volume. For multiple instances to
share assets, the root must be a shared filesystem (a network volume) — disk
gives durability for free, sharing only if the volume is shared.

### `s3` — object store (S3 / Cloudflare R2 / MinIO)

The object store is the recommended **production** target for a
horizontally-scaled deployment — durable, shared across replicas, and a natural
fit for content-addressing (objects live at `assets/<sha256>` in the bucket, or
`assets/<sha256>`).
Built on the [`object_store`](https://crates.io/crates/object_store) crate,
gated behind the `s3` cargo feature so the **crate's default build pulls no
cloud SDK**.

**The published `ghcr.io/contember/otisk-server` image and the release
tarballs are built `--features s3`**, so `OTISK_STORE_BACKEND=s3` works out of
the box on both — no rebuild needed. The feature only changes what is *compiled
in*; the object-store client is constructed solely on the `s3` arm of
`build_store`, so `memory` and `disk` deployments are byte-for-byte unaffected.

If you build the crate yourself, pass `cargo build -p otisk-server --features
s3`. Without the feature, selecting `OTISK_STORE_BACKEND=s3` is a hard startup
error rather than a silent fallback.

Any S3-compatible provider works, not just AWS and R2 — a custom
`OTISK_STORE_S3_ENDPOINT` automatically switches the client to **path-style
addressing**, which is what self-hosted and PaaS object stores expect.

Like `disk`, the object store is fronted by the in-memory LRU as a read-through
hot cache (`OTISK_STORE_MAX_BYTES`), so repeated renders of the same asset are
served from memory without re-fetching from the bucket each time; the object
store is the durable source of truth and the cache tier is what an in-flight
render pins against eviction. `put` is idempotent (a `HEAD` distinguishes a
fresh upload's `201` from an already-present `200`); a transient bucket outage
surfaces as `503` (`store_unavailable`), kept distinct from the `422` a missing
asset uses — so a client retries rather than re-uploading.

**Configuration.** Set `OTISK_STORE_S3_BUCKET` (required). Point
`OTISK_STORE_S3_ENDPOINT` at your provider:

- **Cloudflare R2** — `OTISK_STORE_S3_ENDPOINT=https://<account-id>.r2.cloudflarestorage.com`,
  `OTISK_STORE_S3_REGION=auto`. Credentials are the R2 API token's access key id
  + secret (`OTISK_STORE_S3_ACCESS_KEY_ID` / `OTISK_STORE_S3_SECRET_ACCESS_KEY`).
- **MinIO (local / test)** — `OTISK_STORE_S3_ENDPOINT=http://<host>:9000`
  (path-style addressing and `http` are enabled automatically for an `http://`
  endpoint), plus the MinIO root user/password as the key/secret.
- **AWS S3** — leave `OTISK_STORE_S3_ENDPOINT` unset to use the default S3 host;
  set `OTISK_STORE_S3_REGION`.

When the access key / secret are unset, the client falls back to the standard
`AWS_*` environment / instance-role credential chain — so on EC2/EKS you can run
with an instance role and no static keys.

### Durability & garbage collection (TTL)

- **`memory`** — entries are evicted under LRU pressure and lost entirely on
  restart. There is no durability and no TTL; the store is a cache.
- **`disk`** — entries are durable and **never expire on their own**. v1 does
  not run an in-process GC sweep; reclaim orphaned assets (content no longer
  referenced by any live job) with an external cron / `find -mtime` over the
  CAS root, or simply let the durable volume grow if churn is low.
- **`s3`** — rely on an **object-store lifecycle policy** (e.g. an S3 / R2
  lifecycle rule expiring objects under the `assets/` prefix after N days) rather
  than an in-process sweep — there is no in-process GC. Because keys are content
  addresses, expiring a still-needed asset is self-healing: the client re-`PUT`s
  it (a `HEAD` first avoids the upload when it's still present).

---

## `curl` examples

Upload an asset, then render a document that references it.

```bash
BASE=http://localhost:8080

# 1. Compute the asset's content address and upload it.
FONT=fonts/Inter.woff2
SHA=$(sha256sum "$FONT" | cut -d' ' -f1)
curl -fsS -X PUT --data-binary "@$FONT" "$BASE/assets/$SHA"
#   → 201 on first upload, 200 if already present.

# 2. (Optional) Skip the upload if the server already has it.
curl -fsS -I "$BASE/assets/$SHA"        # 200 present / 404 absent

# 3. Render, referencing the asset BY HASH under its document URL.
curl -fsS -X POST "$BASE/render" \
  -H 'Content-Type: application/json' \
  -o out.pdf \
  -d @- <<JSON
{
  "html": "<p class=\"x\">Ahoj, světe.</p>",
  "css":  "@font-face { font-family: Inter; src: url(\"fonts/Inter.woff2\"); } .x { font-family: Inter; }",
  "assets": { "fonts/Inter.woff2": "$SHA" },
  "options": { "page_size": "A4", "margins_mm": 20, "color_profile": "fogra39" }
}
JSON
#   → 200 application/pdf written to out.pdf (bytes start %PDF-).

# 4. The same document as a social PNG — page 0, 1 CSS px per device px.
curl -fsS -X POST "$BASE/render" \
  -H 'Content-Type: application/json' \
  -o out.png \
  -d '{ "html": "<p>x</p>", "css": "",
        "options": { "format": "png", "page": 0, "dpi": 96 } }'
#   → 200 image/png written to out.png (bytes start \x89PNG).
```

A render that references a hash the store doesn't have returns `422` listing it:

```bash
curl -sS -X POST "$BASE/render" -H 'Content-Type: application/json' -d '{
  "html": "<p>x</p>", "css": "",
  "assets": { "img/logo.png": "0000000000000000000000000000000000000000000000000000000000000000" }
}'
# → 422 { "error":"missing_assets", "missing":[{"url":"img/logo.png","hash":"000…"}] }
```

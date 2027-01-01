# otisk API reference

This file is the canonical long-form reference for the `otisk` crate's
public Rust API. It complements the inline `rustdoc` (which `docs.rs`
renders) by walking the production surface in narrative order:
**install → minimal example → `RenderOptions` field-by-field →
`AssetResolver` design → `OutputIntent` / `ColorProfile` → preflight →
error handling → WASM build**. Every section cross-references the
relevant rustdoc pages.

The companion documents are:

- [`docs/tutorial.md`](./tutorial.md) — the 30-40-minute hands-on
  walkthrough (clone → minimal example → CMYK + fonts + multi-page +
  preflight + WASM). New readers should start there; this reference
  is the long-form per-field companion.
- [`docs/diagnostic-codes.md`](./diagnostic-codes.md) — the catalogue
  of every `DiagCode` the engine emits.
- [`docs/acrobat-preflight-checklist.md`](./acrobat-preflight-checklist.md)
  — the Acrobat-side acceptance criteria for PDF/X-4 output.
- [`crates/otisk-wasm/README.md`](../crates/otisk-wasm/README.md) —
  the `wasm-pack` build recipe for the JS-facing bundle.

Stability: the public surface follows SemVer, see
[`docs/versioning.md`](./versioning.md). It is enumerated in
[`crates/otisk/tests/public_api.snapshot`](../crates/otisk/tests/public_api.snapshot);
minor additions are non-breaking (`#[non_exhaustive]` everywhere it
matters), and the `public_api` snapshot test fails if the symbol set
changes. Releases are git tags: the crates' own `version` is a
placeholder.

---

## Getting started

### Install

`otisk` is not on crates.io. Consume it as a git dependency:

```toml
[dependencies]
otisk = { git = "https://github.com/contember/otisk", tag = "v3.8.1" }
```

The crate is pure Rust, has no system-library dependencies (no libpng,
no libjpeg, no libharfbuzz, no liblcms2, no libpdfium), and builds for
every Tier-1 host triple plus `wasm32-unknown-unknown`. MSRV is 1.88
(declared in `[workspace.package]`; see `docs/versioning.md` §4 —
`rust-toolchain.toml` selects the *development* channel, not the floor).

The optional features documented in the crate-level rustdoc
(`compressed-objstm`, `visual_regression`, `wasm_parity`, `verapdf`)
are all opt-in; default builds pull only the production dependency
set (`html5ever`, `selectors`, `cssparser`, `taffy`, `rustybuzz`,
`ttf-parser`, `pdf-writer`, `subsetter`, `image`, `fluent-bundle`,
`unicode-bidi`, `hyphenation`).

### Minimal example

The canonical entry point is [`Engine::builder`]. Five lines suffice
to take an `(html, css)` pair to PDF bytes:

```rust
use otisk::Engine;

let engine = Engine::builder().build()?;
let result = engine.render(
    "<h1>Hello, PDF/X-4</h1><p>Body text.</p>",
    "h1 { font-size: 24pt; } p { font-size: 12pt; }",
)?;
std::fs::write("hello.pdf", &result.bytes)?;
```

The same call shape works in every supported configuration:

- Native binary (`cargo run`).
- Library (linked into a Rust application).
- WASM bundle (`otisk-wasm`'s `render_pdf` re-exports the same
  pipeline; the JS-facing shape replaces the builder pattern with a
  flat function call — see [WASM build](#wasm-build) below).

The returned [`RenderResult`] carries two fields: `bytes: Vec<u8>` (the
serialised PDF/X-4 document) and `diagnostics: Vec<Diagnostic>` (any
non-fatal warnings — overflow truncation, font fallbacks, unknown CSS
properties, preflight findings). A failed render returns a [`RenderError`];
[`Engine::render_with_failure_diagnostics`] returns a [`FailedRender`]
instead, which also carries the diagnostics raised before the failure (see
[Error handling](#error-handling)).

A render that needs assets — `@font-face`, `<img>`,
`background-image: url(...)` — requires an [`AssetResolver`] (see
below). Without one, every non-inline asset reference returns
[`FetchError::NotFound`] and the render falls back to the bundled
default font.

### Determinism

`otisk` is deterministic by design: identical input → byte-identical
PDF output. The pipeline avoids every non-deterministic source —

- Dates come from a configured epoch (default a fixed Unix timestamp,
  *not* the system clock).
- File IDs are FNV-1a hashes of the title.
- Every stream is compressed by one encoder (`miniz_oxide`, pure
  integer code) at one pinned level, so the bytes are the same on every
  target.

The same property holds across native ↔ WASM targets — verified by
the 52-fixture corpus in `tests/wasm_parity.rs`. This is the load-
bearing test that any change to the pipeline must not break, and
the reason the `compressed-objstm` and per-render-time-clock paths
are gated behind explicit feature flags / explicit configuration.

---

## `RenderOptions`

[`RenderOptions`] holds every render-time knob the engine respects.
Almost every caller constructs it indirectly through
[`EngineBuilder`]; the struct is `pub` so tests and downstream tools
that want to materialise an options snapshot for inspection can name
the type, and so the precedence stack (builder explicit > `@page`
rule > hard-coded default) is observable.

Every field is documented in the rustdoc; this section narrates the
fields in the order callers typically touch them.

### `locale: Locale`

The locale used to translate diagnostic messages. v1 ships two
bundles — English (`Locale::En`, default) and Czech (`Locale::Cs`).
Set it through [`EngineBuilder::with_locale`] (BCP-47 string) or
[`EngineBuilder::with_locale_typed`] (typed enum). Unknown BCP-47 tags
fall back to English without error.

The locale affects message translation only; it does **not** affect
glyph shaping, layout direction, or hyphenation pattern selection.
Those are driven by CSS properties (`lang`, `direction`,
`hyphenate-language`) and the engine's bidi pipeline (UAX #9).

### `color_profile: ColorProfile`

The output colour intent. See [`OutputIntent` / `ColorProfile`](#outputintent--colorprofile)
below.

### `conformance: ConformanceTarget`

The ISO standard the emitted file **claims conformance to**. Two
variants, and a file can only claim one — the two identifications are
mutually exclusive:

| Variant                      | Standard                        | XMP identification                              | OutputIntent `/S` |
|------------------------------|---------------------------------|-------------------------------------------------|-------------------|
| `ConformanceTarget::PdfX4`   | ISO 15930-7 (PDF/X-4). Default. | `pdfxid:GTS_PDFXVersion = PDF/X-4`              | `/GTS_PDFX`       |
| `ConformanceTarget::PdfA2b`  | ISO 19005-2 level B (PDF/A-2b)  | `pdfaid:part = 2` + `pdfaid:conformance = B`    | `/GTS_PDFA1`      |

Select it through [`EngineBuilder::with_conformance`], the
`otisk render --conformance <pdfx4|pdfa2b>` flag, or the sixth argument
of the WASM `render_pdf` export. All three spellings go through the
same `ConformanceTarget::parse_lenient` (case-insensitive, `-`/`_`
tolerant), so the CLI, the WASM binding and the Rust API can never
disagree about what a name means.

This axis is **independent of `color_profile`**: either target may be
combined with any output intent. Nothing else about the document
moves — same `%PDF-1.7` header, same Info dict, same page tree, same
file `/ID`. The two targets are alternative *claims* about the same
rendered bytes.

Three things change under `PdfA2b`:

1. the XMP identification namespace `pdfxid:` (NPES) becomes `pdfaid:`
   (AIIM), carrying `part = 2` / `conformance = B`;
2. `pdf:Trapped` is dropped from the XMP packet (ISO 19005-2
   §6.6.2.3.1 — it is in neither the predefined nor an extension
   schema). The **Info dict** `/Trapped /False` stays, because
   PDF/A-2's Info↔XMP consistency rule §6.6.2.1 does not cover it;
3. the `/OutputIntents` subtype becomes `/S /GTS_PDFA1` — the value
   PDF/A's colour-space walk keys on when resolving DeviceCMYK
   content against the embedded `DestOutputProfile`.

**Conformance guarantee.** `brand_brochure` — the colour-management
deliverable (CMYK fills, spot colorants, overprint, transparency
groups, an untagged PNG, links, footnotes) — rendered under
`PdfA2b` × `ColorProfile::Fogra39` validates **clean against
veraPDF's native PDF/A-2b profile**: `passedRules=144`,
`failedRules=0`, `isCompliant="true"`, with **no allow-list**. That is
gated in CI by `crates/otisk/tests/verapdf_pdfa2b.rs`
(`xtask/verapdf.sh 2b` for the same check from the shell).

The PDF/X-4 lane has no equivalent one-flag check — veraPDF ships no
PDF/X-4 profile — which is why it needs the PDF/A-4 proxy
allow-list plus two hand-authored gates. See
[Preflight](#preflight) below.

Under an **sRGB** output intent an A-2b render still trips one rule
(§6.2.4.3 t3 — a DeviceCMYK leak with an RGB `DestOutputProfile`);
use a CMYK intent for archival output until that is closed. Tracked
as Issue 451.

### `resource_limits: ResourceLimits`

Resource limits applied during a render. The defaults (100 pages,
30 s wall-clock, 64 MiB per decoded `data:` URL) suit most documents.
They are not enough for untrusted input alone: nothing here bounds
memory, and the time limit does not interrupt an SVG while it is being
converted. Render documents of strangers in a process you can end.

| Field | Default | What happens at the limit |
|---|---|---|
| `max_pages` | 100 | The document is cut at the limit and reports `OverflowTruncated`. Only `0` fails, with [`RenderError::ResourceLimit`]. |
| `max_render_seconds` | 30 | [`RenderError::ResourceLimit`] (fatal, non-recoverable). Not enforced on `wasm32-unknown-unknown`, which has no clock. |
| `max_data_url_bytes` | 64 MiB | A `data:` URL that decodes to more is left out, like any asset that fails to load; the render goes on. |
| `max_memory_bytes` | 200 MiB | **Nothing.** Deprecated since 3.1.0: the engine does not measure its own memory use. Bound memory in the host (container or cgroup limit). |
 Soft warnings (the document approached but
did not exceed a cap) surface as `Diagnostic` with code `W0006`.

### `page_size`, `page_orientation`, `margins`

The three page-geometry knobs. Each is an `Option<...>` because the
engine respects a precedence stack:

1. **Explicit builder call** — `Some(v)` wins absolutely.
2. **`@page` rule in the stylesheet** — applies if the builder did
   not pin the value.
3. **Hard-coded default** — A4 portrait, 25 mm uniform margins.

Set them via [`EngineBuilder::with_page_size`],
[`EngineBuilder::with_page_orientation`],
[`EngineBuilder::with_margins`] or the millimetre-shortcut
[`EngineBuilder::with_margins_mm`]. The resolved values for any
particular render are visible through
[`RenderOptions::effective_page_size`],
[`RenderOptions::effective_page_orientation`] and
[`RenderOptions::effective_margins`].

### `preflight: PreflightLevel`

The engine-side self-preflight pass (Issue 104). Three levels:

| Variant                  | Behaviour                                                                                  |
|--------------------------|--------------------------------------------------------------------------------------------|
| `PreflightLevel::None`   | The pass does not run. PDF bytes are byte-identical to the pre-Issue-104 baseline. Default. |
| `PreflightLevel::Warn`   | Run the pass and log findings via stderr; the render always succeeds.                       |
| `PreflightLevel::Fail`   | Run the pass and return [`RenderError::Preflight`] on any failed rule.                      |

See [Preflight](#preflight) below for the rules checked.

### `compress_objstm: bool` (feature-gated)

Behind the `compressed-objstm` Cargo feature. Default `false` keeps
the WASM-parity byte-identical baseline (52 fixtures) intact; set to
`true` to opt in to the `lopdf`-backed `/ObjStm` + `/XRef`
post-process pass. Typical 20-40 % file-size reduction on text-heavy
fixtures. The pass is **identity on failure** — if `lopdf` cannot
parse the engine's output (it never has, but the contract is
preserved), the unchanged bytes are returned. Configure it via
`EngineBuilder::with_compress_objstm`.

### Hidden / private fields

`RenderOptions` is intentionally a plain `pub struct` with no
constructor — every field is `pub`, every `Default` value is
documented. Adding a new field IS a breaking change for any caller
that struct-initialises the type; production callers should always
go through [`Engine::builder`] / [`EngineBuilder`]. The struct
itself is `#[derive(Debug, Clone, PartialEq)]` so tests can print it
and assert against fixed snapshots.

---

## Font registry

Register a face once on the engine and it is usable by family name from
HTML text **and** SVG `<text>`, with no `@font-face` rule in the document:

```rust
let engine = otisk::Engine::builder()
    .with_font("Brand", std::fs::read("Inter-Regular.ttf")?)
    .with_font("Brand", std::fs::read("Inter-Bold.ttf")?)   // weight read from the face
    .build()?;
```

`with_font_dir(dir)` registers every `.ttf` / `.otf` / `.ttc` / `.woff` /
`.woff2` in a directory under the family name each face declares in its
own `name` table, in sorted path order so the result is deterministic.

A file that matched those extensions and still provisioned no family —
unreadable, unparseable, `fsType=2` restricted, or a face whose `name`
table declares no `FAMILY` record — raises a **`W0035
FontDirFileSkipped`** diagnostic
naming the path and the reason, on every render the resulting engine
makes (GH #63). A file that never matched them — a `README.md`, a
`.DS_Store` — is not a candidate and is passed over in silence.

If the engine could make **nothing** of a directory that held at least
one candidate, it raises one **`W0036 FontDirNoFamilies`** for the
directory as well — naming it, its candidate count and the first few
refusals — so a build log can tell *one file in thirty was bad* from
*none of them worked* without counting `W0035`s. A restricted-embedding
face does not count towards it: the engine understood the font and the
licence is being respected, so the directory still counts as provisioned
and `E0005` fires on the road that uses the face. A directory with no
candidates at all (empty, or holding only images and stylesheets — which
is what the CLI's `--font-dir` / `--asset-dir` is often pointed at)
raises nothing.

`with_font_dir` fails — `Err(RenderError::Font)` — only when `dir`
cannot be read. Through v2.2.0 the all-unusable case failed there too;
v2.3.0 downgraded it to `W0036`, because "promoting a silent fallback to
a hard error" is a [`docs/versioning.md`](./versioning.md) §2 breaking
trigger and §2.2 keeps majors to roughly yearly. A deployment that wants
the refusal back gets it from `--strict` (CLI) or by inspecting
`EngineBuilder::font_dirs_without_families()` before `build()`.

Weight and style come from each face's own metadata, so registering
regular and bold is two calls with no further configuration.

**Precedence: author `@font-face` > registered font > bundled default.**
Registration provisions faces; it does not override a document that
declares what it wants.

Registration is **not** a way around the OS/2 embedding-permission check —
bytes go through the same `fsType` rejection an `@font-face` load does,
and a refused or malformed face surfaces as a font diagnostic instead of
failing the render.

### Accepted font formats

| Container | Extension | Status |
|---|---|---|
| sfnt, TrueType outlines | `.ttf` | Used |
| sfnt, CFF outlines (`OTTO`) | `.otf` | Used |
| TrueType/OpenType Collection (`ttcf`) | `.ttc` | Used — face selected with a `url(...#N)` fragment on the `@font-face` road |
| WOFF 1.0 (`wOFF`) | `.woff` | **Used** — decompressed to the sfnt inside it |
| WOFF 2.0 (`wOF2`) | `.woff2` | **Used** — reconstructed to the sfnt inside it (GH #62) |

This applies everywhere bytes enter: `with_font`, `try_with_font`,
`with_font_dir`, the WASM `registerFont` / `tryRegisterFont`, and an
`@font-face` `src: url(...)` the resolver serves.

A WOFF 1.0 file is a per-table zlib wrapper around an sfnt. The engine
reconstructs the sfnt and uses the face; the reconstruction is lossless,
so registering `Brand.woff` and registering the `Brand.ttf` it was made
from produce **byte-identical PDFs**. It costs no new dependency — the
zlib inflate is `miniz_oxide`, already linked for PNG decode and PDF
stream rewriting — and **+8.0 KB gzipped** of code in the
`@otisk/preview` WASM bundle (`cargo build -p otisk-wasm
--no-default-features --features raster-preview --target
wasm32-unknown-unknown --release`, `gzip -9`: 3 468 241 → 3 476 449 B).

WOFF 2.0 is what a font service delivers, so for many projects it is the
only artifact on disk — and since GH #62 it needs no conversion. Its
payload is brotli-compressed and its `glyf` table is *transformed*
rather than merely compressed, so reading one is a font-format decoder
(`otisk_text::woff2`), not a container unwrapper: point coordinates are
re-encoded across seven parallel streams, `loca` is not carried at all
and is rebuilt from the reconstructed outlines, and `hmtx` may have its
side bearings elided.

v2.2.0 refused it, and the reason was never size — it was that an
outline-reconstruction bug is a subtly wrong letterform on a printed
page, past the proof, with nothing in the pipeline flagging it. What
changed is that the risk was *paid off* rather than argued away. Three
gates run in CI before the decoder is allowed to be reachable:

* **Reconstruction equality against `fontTools`** — for a corpus of real
  faces, every glyph record and every `hmtx` entry must match the
  reference decoder's output
  (`crates/otisk-text/tests/gh62_woff2_reference.rs`).
* **PDF byte-identity against the same face as a `.ttf`** — the gate
  WOFF 1.0 already passes, and load-bearing beyond "it looks right":
  `otisk-pdf`'s subset tag is an FNV-1a digest over the whole face
  byte-string, so a face that reconstructs to different bytes is a
  *different font* in the artifact
  (`crates/otisk/tests/gh62_woff2_container.rs`,
  `gh62_woff2_font_face.rs`).
* **Native↔WASM determinism** — the `wasm_parity` gate every codec in
  this engine has to clear.

Reading it costs the published `@otisk/preview` bundle **+94.1 KB
gzipped** (3.48 → 3.57 MB, 71 % of the 5 MB
budget); see `crates/otisk-wasm/README.md` § Size budget for the
measurement and the recipe.

### When you find out a face is unusable — GH #29

Before GH #29 the answer was *never*: bytes were stored unparsed, the
face count went up, nothing failed, and the render fell back to the
bundled Noto Sans. The only evidence was the wrong typeface in the
output. Nothing is silent now — but *when* you hear about it depends on
which door you register through, and each surface has both:

| Call | Unusable bytes |
|---|---|
| `EngineBuilder::with_font(family, bytes)` | Kept; **every render raises `W0004 FontNotFound`** naming the family and the fallback. A builder method returning `Self` has nowhere to put an error, so the report is deferred to the render — it is not dropped. |
| `EngineBuilder::try_with_font(family, bytes)` | **`Err(RenderError::Font)`** at the call, naming the family and what was wrong with the bytes. Nothing is stored. |
| `OtiskEngine.registerFont(family, bytes)` (WASM) | Kept, and **never throws** — the native `with_font` contract, on the JS side. The render raises `W0004`, which reaches JS through `RasterResult.diagnostics` (GH #35). |
| `OtiskEngine.tryRegisterFont(family, bytes)` (WASM) | **Throws** a stringified reason at the call, naming the call and what was wrong with the bytes. Nothing is stored. |

Reach for a `try*` door whenever the answer changes what the host does —
a service provisioning a brand face wants to fail its own startup, not
print a page in the fallback. Reach for the plain one when a fallback
page is an acceptable outcome and you would rather read the diagnostics
than handle an exception.

Neither plain door *drops* what it cannot use. Storing the bytes is what
gives the render something to diagnose; dropping them silently would be
the same silence GH #29 reported, with a smaller footprint.

The validation is the same set of gates the render applies, so a face
accepted at a `try*` door cannot be rejected at render time.

#### What `fontCount()` counts

`OtiskEngine.fontCount()` counts **submissions**, not faces the render
can draw with: `registerFont` stores whatever it is handed, so the
number goes up for a truncated `.woff2` exactly as it does for a
`.ttf`. It
answers *"my provisioning ran"* truthfully and *"my provisioning will
draw"* not at all — and that gap is what GH #29 was reported about, by a
host that shipped a banner renderer on the strength of the count and
found the fallback typeface by eye, on the output.

Provision through `tryRegisterFont` to close it: that door stores
nothing on a refusal, so on a handle where **every** face went in
through it the count is a count of faces the render will use.

### Why register rather than inject `@font-face`

Injecting an `@font-face` block into a document's CSS works, but it has to
be done on **every** render path. A host that paginates with one call and
rasterises with another must inject into both, or the two disagree on
metrics and pagination drifts with nothing failing. Fonts on the engine
remove the possibility: there is one place they live.

### Other surfaces

| Surface | How |
|---|---|
| `otisk` | `--font-dir <dir>` — registers the directory *and* serves it to `@font-face src: url(...)`. |
| `otisk-server` | `OTISK_FONT_DIR=<dir>` — read once at startup, shared by every render. |
| WASM | `new OtiskEngine(margin)` + `engine.registerFont(family, bytes)`, then `pageCount` / `renderPageRgba` / `renderPdf` on that handle. `registerFont` never throws; bytes the engine cannot draw with are reported by the render's `W0004` on `RasterResult.diagnostics`. Use `engine.tryRegisterFont(family, bytes)` inside a `try` / `catch` (GH #29) where a provisioning failure is something your host wants to act on. |

The WASM handle is what makes the guarantee structural there: the free
functions take fonts per call, so a host could supply them to one call and
not the other.

### SVG `<text>` and family aliases

SVG text resolves through usvg's font database, which names each face from
its own `name` table. A face registered under a *different* CSS family —
`@font-face { font-family: 'Brand' }` over bytes whose name table says
`Inter` — was therefore invisible to `<text font-family="Brand">`, which
painted nothing at all, while the same face requested as `Inter` rendered
fine. Both the registry and `@font-face` now also expose each face under
the family the engine knows it by — added as an extra name, so a face's
own primary family is unchanged.

The CSS generic families (`serif`, `sans-serif`, `monospace`) still do
**not** resolve inside SVG, matching the engine's documented generic-family
gap on the HTML side. Name the family explicitly in SVG `<text>`.

## `AssetResolver`

The engine performs **no automatic
network or filesystem access**. Every byte the renderer needs that
is not inline in the input — fonts (`@font-face`), images (`<img>`,
`background-image`), ICC profiles (`@color-profile`) — flows through
the [`AssetResolver`] trait. The caller injects the resolver into
[`EngineBuilder::with_asset_resolver`]; without one, every fetch
returns [`FetchError::NotPermitted`].

### Trait shape

The trait is intentionally minimal:

```rust
pub trait AssetResolver: Send + Sync {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, FetchError>;
}
```

`Send + Sync` is required so an [`Engine`] can be shared across
threads (a typical pattern for SaaS hosts: build one engine at
startup, render concurrently). The synchronous signature is a
deliberate constraint — implementations that need async I/O should
drive their runtime internally (`block_on` or equivalent) or
pre-fetch every required URL before invoking the engine.

The trait does **not** key on the asset class. Issue 32's spec
considered an `AssetKind { Font, Image, Icc, Generic }` parameter,
but no Phase 2 implementor needed it: image fetching keys on the URL
just like font fetching does, the URL extension is the public-facing
type hint (via [`mime_hint`]), and the resolver does not decode
bytes. A typed-dispatch overload can be added later as an additive
default method without breaking existing implementors.

### Built-in implementations

The engine ships three concrete resolvers:

- [`InMemoryResolver`] — a `HashMap<String, Vec<u8>>` of pre-registered
  blobs. Ideal for tests, deterministic CI runs, and WASM hosts that
  pre-fetch everything before invoking the engine. Unknown URLs return
  [`FetchError::NotFound`].

- [`FilesystemResolver`] — rooted at a single directory; refuses any
  URL with a `..` component or an absolute path. Used by the `otisk`
  CLI's `--font-dir` flag. The sandbox check is on the **raw** URL
  components — the resolver never canonicalises through symlinks,
  which would otherwise let an attacker escape the root by planting
  a link inside it.

- [`AssetCache`] — a transparent wrapper that memoises fetches by URL.
  Off by default (set via [`EngineBuilder::with_asset_cache`]) so
  pre-Issue-32 callers see byte-identical behaviour. With caching on,
  the same URL is fetched exactly once per render; the cache is
  byte-transparent — output PDFs are byte-identical to the
  cache-off path, only the upstream `fetch` count differs.

Custom resolvers are encouraged: an HTTP resolver, an embedded-fonts
resolver, a multi-tenant resolver that keys on a tenant-id prefix —
all compose cleanly behind the trait.

### Native vs WASM resolvers

On native, the resolver is a `Box<dyn AssetResolver>` that flows
straight through [`EngineBuilder::with_asset_resolver`]. The trait is
`Send + Sync`, so an engine carrying a thread-safe resolver can be
shared across worker threads.

On WASM, the [`render_pdf`] export (`otisk-wasm` crate) accepts an
**optional fourth argument**: a JS object exposing
`fetch(url: string) -> Uint8Array`, or a bare callable of the same
shape. The wasm-bindgen wrapper adapts this into a
`Box<dyn AssetResolver>` and hands it to the same engine builder
the native side uses. When the argument is `null` / `undefined` /
omitted, the call defaults to an empty [`InMemoryResolver`] (the
pre-Issue-115 baseline) so every existing call site stays
byte-identical.

The WASM parity harness (Issue 31) exercises both the resolver-less
3-argument path and the resolver-equipped 4-argument path on every
of the 52 corpus fixtures; the SHA-256 of the rendered PDF must
match native byte-for-byte.

### Sandbox contract

The engine assumes the caller upholds
two rules:

1. The resolver returns bytes that have already passed the caller's
   own validation (size limit, content-type check, etc.). The engine
   does not network out, and it imposes no size cap on what a
   resolver returns (the only per-asset cap,
   `ResourceLimits::max_data_url_bytes`, is on inline `data:` URLs,
   which never reach the resolver), nor on its own memory use.
2. The resolver does not block indefinitely. The 30-second default
   `max_render_seconds` cap is wall-clock, so a hung `fetch` will
   eventually surface as [`RenderError::ResourceLimit`], but the
   render does **not** abort the resolver call cooperatively.

Multi-tenant SaaS hosts should compose: validate input upstream,
register a per-tenant resolver, set conservative resource limits.

---

## `OutputIntent` / `ColorProfile`

PDF/X-4 requires every conformant document to declare an
**output intent** — the colour-rendering target the document was
prepared for. The engine ships three options behind the
[`ColorProfile`] enum:

| Variant                | Output intent                                                        | Content-stream colour space |
|------------------------|----------------------------------------------------------------------|-----------------------------|
| `ColorProfile::SrgbOnly` | sRGB IEC 61966-2.1 (Phase 1+ default)                              | DeviceRGB                   |
| `ColorProfile::Fogra39`  | Coated FOGRA39 — European print CMYK reference                     | DeviceCMYK                  |
| `ColorProfile::SwopV2`   | US Web Coated SWOP v2 substitute (CGATS001)                        | DeviceCMYK                  |

Select the profile through [`EngineBuilder::with_color_profile`]. The
enum is `#[non_exhaustive]` — Issue 76 introduces spot-colour
variants without a breaking change.

### What the profile controls

Selecting a CMYK variant flips the PDF emitter into DeviceCMYK mode:

1. The `/OutputIntent` dict declares the CMYK profile by name.
2. Content-stream colour operators become `k` / `K` (instead of
   `rg` / `RG`).
3. The bundled FOGRA39 or SWOP v2 ICC profile is embedded as the
   `DestOutputProfile` stream.

CSS colour declarations are converted on emit: `color: #ff0000` in a
FOGRA39 document becomes the CMYK approximation under the engine's
pure-Rust transform. The transform is deliberately matrix-based, not
LUT-based, because the WASM-parity SHA-256 contract demands the same
bytes on every target — and `lcms2-sys` does not link for
`wasm32-unknown-unknown` (no libc).

The trade-off is real: a matrix transform is visually close to the
LUT result on the bulk of the gamut but cannot reproduce the
spot-press blackpoint shaping that a full LCMS transform delivers.
For most server-side templating use cases (invoices, statements,
brochures) the difference is invisible.

### Spot colours and named colours

[`crate::color::convert::ColorSpaceKind`] exposes a discriminator
for the engine's three families: `DeviceRGB`, `DeviceCMYK`, and
`Separation` (spot). The latter ships as a pre-defined enum of
process-print spot names (`PantoneReflexBlue`, etc.); custom-named
spots can be registered via the spot module (see Issue 76).

CSS `color()` function inputs are widened to typed `Color` variants
that survive end-to-end: a `color: cmyk(0, 0, 0, 1.0)` declaration
inside a SWOP v2 document round-trips into a `k` operator with the
exact ink values, not a round-trip through RGB.

---

## Preflight

The engine ships an internal preflight pass that re-validates its own
output against PDF/X-4 §6 (Issue 104). The pass is off by default
(`PreflightLevel::None`) because running it costs ~1 % of render time
and would otherwise move the WASM-parity SHA-256 baseline; opt in via
[`EngineBuilder::with_preflight`].

The pass exposes its findings through [`PreflightReport`]:

- `failed_rules: Vec<Rule>` — one entry per §6 rule the byte stream
  violated. Empty means the PDF passed every rule the engine knows
  how to check.
- `warnings: Vec<Warning>` — advisory findings that do not trip a
  PDF/X-4 conformance error (e.g. XMP metadata schema completeness
  — Issue 105 will deepen this).

A render reports them through its own result. At `PreflightLevel::Warn`
any failed rule arrives as one `W0032 PreflightFindings` diagnostic in
`RenderResult::diagnostics` and the render succeeds. At
`PreflightLevel::Fail` it fails the render with
`RenderError::Preflight`, whose payload is the report's
`PreflightReport::to_json` form. At `PreflightLevel::None` the pass is
short-circuited entirely. The pass never rewrites the bytes at any level.
(The deprecated [`Engine::render_with_preflight`] also returns the report
on success; see [`docs/migration.md`](./migration.md) §11.)

The rule catalogue is small and stable. Rules that hold for both
conformance targets are shared — box containment, TrimBox, forbidden
annotation subtypes, transparency-group `/CS`, image `/ColorSpace`,
XMP stream presence — and the identification rules are
target-specific: `PDFX-4.*` (`/GTS_PDFX`, `pdfxid`) under
`ConformanceTarget::PdfX4`, `PDFA-2B.*` (`/GTS_PDFA1`, `pdfaid:part`,
no `pdf:Trapped`) under `PdfA2b`. The pass picks the table from
`RenderOptions::conformance`, so `--preflight fail` exits 0 under
either target. The full list, plus per-rule rationale, lives in
[`crate::pdf::preflight`]'s rustdoc and in
[`docs/acrobat-preflight-checklist.md`](./acrobat-preflight-checklist.md).

For an external second opinion the `verapdf` test gates (opt-in via
the `verapdf` Cargo feature) shell out to a veraPDF binary on `$PATH`;
they skip silently when it is absent. CI runs all four:

| Gate | Target | Mechanism |
|---|---|---|
| `verapdf_preflight.rs` | PDF/X-4 | `-f 4` (PDF/A-4) as a proxy + an allow-list of six documented PDF/A-4-vs-PDF/X-4 contradictions |
| `verapdf_pdfx4_direct.rs` | PDF/X-4 | Schematron Policy over the feature report (`xtask/pdfx4.policy.sch`) |
| `verapdf_pdfx4_profile.rs` | PDF/X-4 | custom validation profile (`xtask/pdfx4-profile.xml`) |
| `verapdf_pdfa2b.rs` | PDF/A-2b | `-f 2b` — veraPDF's **native** profile. `failedRules=0` asserted outright, no allow-list |

The three PDF/X-4 gates exist only because veraPDF has no PDF/X-4
profile. The A-2b gate needs none of that machinery: veraPDF *is* the
reference implementation of ISO 19005-2, so any failed rule there is a
genuine violation.

---

## Layout report

`Engine::layout_report` (GH #174) tells a caller how the engine set the
elements it names by `id`, without rasterising or parsing the PDF. It
runs the same pipeline as `Engine::render` up to the laid-out pages and
writes no PDF, so the boxes are the ones the PDF of the same input
paints.

```rust
use otisk::{Engine, LayoutQuery};

let engine = Engine::builder().build()?;
let report = engine.layout_report(html, css, &LayoutQuery::ids(["title", "body"]))?;
let body = report.element("body").expect("requested");
let fits = body.overflow.bottom == 0.0 && !body.clipped && body.lines.len() <= 6;
```

For each requested id the report gives:

| Field | Meaning |
|---|---|
| `status` | `Complete`, `Partial` (see `reasons`), `Unsupported`, `NotFound`, `NotRendered` (`display: none` on it or an ancestor) |
| `reasons` | why a status is not complete: `IN_MULTICOL`, `TRANSFORMED`, `VERTICAL_WRITING`, `IN_TABLE`, `INLINE_LEVEL`, `MOVED_OUT_OF_FLOW`, `PAGE_LIMIT`, `NO_BOX` |
| `parent` | the nearest ancestor that was also requested, or none; name a group and its items and the tree comes back |
| `fragments` | one per page the element spans: `page`, `border_box`, `content_box` (none on a page only its padding or border reaches) |
| `lines` | every line set inside the element, its own and its descendants': `page`, the line box, the baseline y |
| `overflow` | how far the content reaches past the content box, `bottom` and `right`; `0` is fits |
| `clipped` | some of the content is not visible: cut by `overflow: hidden` on the element or an ancestor, past the page edge, or past the end of the document |
| `truncated` | the engine shortened the text; always `false` today, as otisk applies neither `text-overflow` nor `line-clamp` |

Units are points. Coordinates are page coordinates with the origin at
the page's top-left and y down, as in CSS, after `@page :first` /
`:left` / `:right` margins have moved the page's content. `page` is a
0-based index into `report.pages`, which carries each page's size.
Rectangles are the untransformed layout boxes: a transformed element is
`Partial` with `TRANSFORMED`, not an estimate.

A few details decide what a caller can rely on:

- **Overflow counts what shows.** A descendant's own `overflow: hidden`
  hides its content from its ancestors, so a group around a clipping
  frame does not overflow; the frame does, and is `clipped`.
- **Lines a clip culls are not listed.** A line that starts below an
  `overflow: hidden` box's bottom edge is not painted, so it is not in
  `lines`, but it still counts toward `overflow` and makes the element
  `clipped`.
- **Inline elements are `Unsupported`.** Text is set in the lines of its
  block container; put the `id` on that block. Images are measured: the
  engine places an image as a box, on a line of its own.
- **Elements moved out of the body flow are `Unsupported`.** A footnote,
  a running element or an endnote is painted in another area than its
  layout box (`MOVED_OUT_OF_FLOW`).
- **A partial descendant makes its ancestors partial.** A transformed or
  vertical box, a table or a multi-column container anywhere inside an
  element makes that element `Partial` with the same reason: its lines
  and overflow include layout boxes that are painted differently.
- **Tables are measured from the outside.** A table's own box is
  reported (`Partial`, `IN_TABLE`); its rows, cells and their content
  are `Unsupported` until the table pass is measured.
- **Multi-column lines are the painted ones.** An element in a
  multi-column container gets its lines where the columns put them;
  its box is the single-column layout box, hence `Partial` with
  `IN_MULTICOL`.

The engine reports facts; it does not judge them. Limits, tolerances,
baseline grids and what to do about a result stay with the caller. A
query names at most `LayoutQuery::MAX_IDS` (512) ids, and a report lists
at most `LayoutQuery::MAX_REPORTED_LINES` (200 000) lines over all its
elements (nested ids list the same lines again); past either it fails
with `RenderError::LayoutReportTooLarge`. `Engine::layout_report_with_failure_diagnostics`
returns a failure with the diagnostics the layout had raised, as
`Engine::render_with_failure_diagnostics` does. An id no element carries is
`NotFound`, not an error; an id that repeats is the first element
carrying it in document order, rendered or not. `report.diagnostics` carries the
codes the layout raised (the same a PDF render raises up to layout;
codes only the PDF writer or preflight raise are not there).

`LayoutReport::to_json` writes the versioned JSON form,
`schema: "otisk.layout/1"`, with `engine: { version, build }`,
`units: "pt"`, `origin: "page-top-left"`, `pages`, `elements` and
`diagnostics`, field names in camelCase (`borderBox`, `contentBox`).
Within a major schema version fields are only added; a changed meaning
or a removed field is a new major.

---

## Error handling

The engine separates **fatal errors** ([`RenderError`]) from
**non-fatal diagnostics** ([`Diagnostic`]).

### `RenderError`

`#[non_exhaustive]` enum — match with a `_` arm to stay
forward-compatible. Current variants:

| Variant                       | When it fires                                                                                             |
|-------------------------------|-----------------------------------------------------------------------------------------------------------|
| `RenderError::Parse(String)`  | HTML or CSS parsing failed at the input gate.                                                             |
| `RenderError::Layout(String)` | Layout could not be resolved (iteration cap, unsatisfiable constraint).                                   |
| `RenderError::Font(String)`   | Font loading or shaping failed (missing face, malformed font data, unsupported feature).                  |
| `RenderError::Pdf(String)`    | PDF emit / serialisation failed.                                                                           |
| `RenderError::ResourceLimit(String)` | A configured [`ResourceLimits`] cap was exceeded.                                                  |
| `RenderError::Preflight(String)` | Engine-side self-preflight at [`PreflightLevel::Fail`] flagged at least one PDF/X-4 §6 rule. The payload is the JSON form of the failing report so IDE / CLI consumers can parse it. |
| `RenderError::LayoutReportTooLarge(String)` | A layout report (GH #174) names more than `LayoutQuery::MAX_IDS` ids or would list more than `LayoutQuery::MAX_REPORTED_LINES` lines. The caller's request, not an engine fault. |

All variants carry a `String` payload with a human-readable
description; the stable identifier for downstream code is the variant
itself. The payloads are **tuple** fields and existing callers pattern-match
them, so no variant will ever grow a second field — anything a failure needs
to carry beyond its message is carried *beside* the error (see
[`FailedRender`] below).

### `FailedRender`: diagnostics on the failure arm

[`Engine::render`] returns `Result<RenderResult, RenderError>`, so a failing
render reports why it died and nothing else.
[`Engine::render_with_failure_diagnostics`] is the same render with a
`FailedRender` as its error, so a failing render also reports what it raised
before it died:

```rust
pub struct FailedRender {
    pub error: RenderError,
    pub diagnostics: Vec<Diagnostic>,
}

// Result<RenderResult, FailedRender>
let result = engine.render_with_failure_diagnostics(html, css);
```

`error` is the fatal `RenderError`, and `diagnostics` is the list
[`RenderResult::diagnostics`] would have carried had the render finished
(empty is ordinary: a document that fails in stage 1 has raised nothing yet).
A document whose fonts fell back, whose boxes overflowed and which then
failed PDF emit reports all of it.

`FailedRender` implements `Display` (the error's own text, verbatim) and
`std::error::Error` (with `error` as the `source`), and
`From<FailedRender> for RenderError` keeps the error and drops the list, so
`?` into a function returning `RenderError` works unchanged.

[`Engine::render`] **is** this method with the diagnostics discarded, so the
two cannot disagree: same bytes on success, same variant and message on
failure. Use `render` when the error is enough.

**The raster path has the same pair.**
`Engine::render_page_rgba_bounded_with_failure_diagnostics`, the engine's
raster entry point, answers `Result<RasterPreview, FailedRaster>`, where
`FailedRaster` is `FailedRender` with a `RasterError` in place of the
`RenderError`: a sibling struct rather than a generic parameter, so the
`raster-preview`-gated error type stays out of the ungated signature. Both
are behind the `raster-preview` feature; see
[`docs/raster-preview.md`](./raster-preview.md).

**Several pages from one layout.**
`Engine::raster_document_with_failure_diagnostics(html, css)` lays the
document out once and returns a `RasterDocument` (or a `FailedRaster`
carrying a `RasterError::Render`). From it, `page_count()`,
`page_size_pt(i)` (the trim size in points) and `device_extent(i, scale)`
answer before anything is painted, so a host can check a budget across
every page it wants, and `render_page(i, scale, max_pixels)` paints one
page with the same refusals as the single-page method
(`PageOutOfRange`, `TooManyPixels`). The pixels are the ones
`render_page_rgba_bounded_with_failure_diagnostics` paints for that page;
that method is built on this one. `diagnostics()` is the layout's list.

### `RenderResult` and `Diagnostic`

`RenderResult` is the successful-render container:

```rust
pub struct RenderResult {
    pub bytes: Vec<u8>,
    pub diagnostics: Vec<Diagnostic>,
}
```

`diagnostics` carries every non-fatal warning collected during the
render. Each [`Diagnostic`] has:

- `code: DiagCode` — the stable enum identifier.
- `severity: Severity` — `Error`, `Warning`, or `Info`.
- `surface: Surface` — the pipeline stage that emitted the code
  (`Parse`, `Cascade`, `Layout`, `Emit`).
- `message: String` — the already-localised text (per
  `RenderOptions::locale`).
- `span: Option<SourceSpan>` — the optional `(line, column)` pair in
  the input.

### The 11 `DiagCode` variants

| Code    | Variant                  | Surface  | Severity   | When it fires |
|---------|--------------------------|----------|------------|---------------|
| `W0001` | `ParseHtml`             | Parse    | Warning    | HTML parser rejected the input or recovered from a well-formedness error. |
| `W0002` | `ParseCss`              | Parse    | Warning    | CSS parser rejected a rule, declaration or value; declaration is dropped. |
| `W0003` | `UnknownProperty`       | Cascade  | Warning    | CSS property name is not in the engine's supported set; declaration is ignored. |
| `W0004` | `FontNotFound`          | Emit     | Warning    | `@font-face` source could not be fetched or parsed; falls back to the bundled face. |
| `E0005` | `FontFsTypeRestricted`  | Emit     | Error      | Font has `OS/2.fsType=2` (Restricted License) and cannot be embedded. |
| `W0006` | `ResourceLimitExceeded` | Layout   | Warning    | A soft resource limit was breached; hard caps surface as `RenderError::ResourceLimit`. |
| `W0007` | `InvalidColor`          | Cascade  | Warning    | CSS colour value was syntactically valid but semantically invalid. |
| `W0008` | `PercentAgainstIndefinite` | Cascade | Warning  | Percentage used against an indefinite containing block; resolved to `0`. |
| `W0009` | `OverflowTruncated`     | Layout   | Info       | Page assembler dropped fragments past the bottom margin. |
| `W0010` | `EmptyDocument`         | Layout   | Info       | Input HTML has no renderable content; output is a blank page. |
| `W0011` | `ImageLoadFailed`       | Layout   | Warning    | An `<img>` element's `src` could not be fetched or decoded; the image is dropped. |

The numeric assignment is **append-only** — once a code ships in a
tagged release the slot is frozen for the lifetime of the library.
The `DiagCode` enum is `#[non_exhaustive]`, so future variants can
land in a minor release without breaking downstream code that
pattern-matches defensively (with a `_` arm). The canonical
user-facing catalogue is [`docs/diagnostic-codes.md`](./diagnostic-codes.md).

### Per-code rate limiting

To keep the `diagnostics` vector bounded against hostile or
fuzz-generated input, the engine caps each `DiagCode` at
[`crate::diag::PER_CODE_DIAGNOSTIC_CAP`] occurrences per render.
Beyond the cap, additional triggers are silently dropped — the cap
itself is documented and chosen high enough that legitimate inputs
do not bump into it.

### Localised messages

Messages are formatted through Mozilla's Fluent (`fluent-bundle`)
against the bundle configured at [`EngineBuilder::with_locale`]. v1
ships English and Czech; unknown BCP-47 tags fall back to English
without error. The bundle is `include_str!`'d at compile time, so
the engine never touches the filesystem to load a locale at
runtime — preserving the §3.7 sandbox default.

The Fluent ids are kebab-case (`unknown-property`, `font-not-found`)
and stable across releases.

### CLI reporting contract (`otisk`)

`RenderResult::diagnostics` — and, since Issue 477,
[`FailedRender::diagnostics`] on the failure arm — is the *only* channel the
engine reports non-fatal degradation on; there is no ambient logging. `otisk`
stays on [`Engine::render`] and so still prints nothing when a render fails;
extending it to the sibling entry point is a follow-up, not a gap in the
contract below. An embedder
that drops the vector will ship a plausible-looking, wrong file: a
document whose `@font-face` sources and `<img src>` cannot be resolved
renders happily in the bundled fallback face with every image missing.
That is exactly what `otisk` did before Issue 454.

Since Issue 454 the CLI implements this contract, and it is the
reference shape for any other embedder:

- **Every diagnostic is written to `stderr`, one per line**, through
  `Diagnostic`'s `Display` impl — so the line already carries the
  `[W0004 Warning] …` slug and the indented `help:` continuation.
  Nothing is ever written to `stdout`: `otisk render … --out -`-style
  piping stays byte-clean.
- **A render with no diagnostics prints nothing.** No banner, no
  "0 warnings" line. Silence means the render matched the source.
- **Per-code output is capped** at
  [`crate::diag::PER_CODE_DIAGNOSTIC_CAP`] lines, followed by a single
  `… and N more <code> diagnostic(s) suppressed` note. The engine
  already caps some classes on the producing side; the CLI cap covers
  the classes it does not (one `W0004` per `@font-face` rule, say).
- **Messages honour `--locale`** — they are pre-localised by the engine
  at `Diagnostic` construction time, so the CLI does no translation of
  its own. The `help:` line is English-only by design (it points at an
  English spec).

Exit codes:

| Code | Meaning |
|------|---------|
| `0`  | Success. The PDF was written and no diagnostic reached the failure threshold. Warnings and notes may still have been printed. |
| `1`  | `RenderError` — the render did not complete. No PDF is written. |
| `2`  | CLI / I/O error (unreadable input, unwritable output, `clap` parse failure). |
| `3`  | The render **succeeded and the PDF was written**, but at least one diagnostic reached the failure threshold. |

The failure threshold is `Severity::Error` by default. `otisk render
--strict` lowers it to `Severity::Warning`, which is what a CI job that
must not ship a substituted typeface or a dropped image wants.
`Severity::Info` never fails a build.

Exit `3` is deliberately distinct from `1`: the file exists on disk, so
the operator can open it and see the damage rather than infer it. The
engine's *fallback behaviour* is unchanged — falling back to a bundled
face and dropping an unresolvable image is still the right default for
a preview. The exit code says "do not ship this", not "there is nothing
to look at".

`otisk`'s `--font-dir` gates **every** external asset, not just fonts —
`<img src>`, `background-image: url()`, `@color-profile src` and SVG
sub-resources all resolve through the same [`FilesystemResolver`].
`--asset-dir` is a visible alias for the same flag; the historical
spelling keeps working.

---

## Supported formats

The engine accepts the following image formats on the asset-resolver
boundary. Bytes flow through `image::codec` sniff at fetch time; the
selected carrier (raster or SVG) determines the downstream emit path.

| Format | Carrier | Emit path | Phase introduced |
|---|---|---|---|
| **PNG** | raster (`DocumentImage::Raster`) | Image XObject + `/SMask` for alpha + `/ICCBased` ColorSpace via `iCCP` chunk sniff (Issue 79) | Phase 2 (Issue 42) |
| **JPEG** | raster | Image XObject via `/DCTDecode` passthrough; `/ICCBased` via APP2 ICC_PROFILE\\0 segment reassembly (Issue 79). CMYK and YCCK files keep their ink values, also inside an SVG: their own four-component profile, else Coated FOGRA39, and a `/Decode` that inverts when the file has an `Adobe` APP14 segment (without one, 255 is full ink). The raster preview shows them uncalibrated, as `(1 - C)(1 - K)` | Phase 2 (Issue 42) |
| **WebP** | raster | Image XObject: decoded to RGB + `/SMask` for alpha; `/ICCBased` ColorSpace from the container's `ICCP` chunk (GH #50), bundled sRGB when untagged. Lossy (VP8), lossless (VP8L) and animated (first frame) all decode | **GH #33** |
| **SVG** | `DocumentImage::Svg(SvgDocument)` | Form XObject (`/Subtype /Form`) sourced from `svg2pdf::to_chunk` chunks; vendored svg2pdf vector emit covers paths / transforms / gradients / patterns / clip / mask / embedded text; **surgical raster fallback for SVG filters** built into svg2pdf | **Phase 8 (Issues 251-256; v1.1, 2026-05-24)** |
| **PDF** | `DocumentImage::Pdf(PdfCarrier)` | Form XObject (`/Subtype /Form`): the source page's content stream is copied and the resources it references are copied transitively, renumbered into the output's object numbering — what Illustrator and InDesign do when you *place* a PDF. Reader: `otisk-pdfsrc`; splice: `otisk_pdf::pdfimg_emit`. Refuses sources it cannot place conformantly (`W0039`) | **GH #79** |
| TIFF / AVIF / BMP / GIF | (not supported) | Fail with `W0011 ImageLoadFailed` | — |

**Anything that does not decode says so.** A format not in the table
above, and a file in a supported format whose bytes are malformed, both
produce a `W0011 ImageLoadFailed` warning naming the `src` and the
reason; the element is dropped and the render completes. There is no
disposition in which an image silently contributes nothing — see
`crates/otisk/tests/gh33_webp_image.rs`, which pins that against a
blank-page control.

WebP notes:

- **Animation**: an animated WebP (`ANIM` / `ANMF` chunks) embeds its
  **first frame**. A page is one instant; this is a defined, tested
  behaviour rather than a refusal.
- **Colour**: an `ICCP` chunk in the WebP's RIFF container is
  **preserved** (GH #50) — its bytes are embedded verbatim as the image
  XObject's `/ICCBased` colour space, exactly as PNG `iCCP` and JPEG
  APP2 are, so a Display-P3 or Adobe-RGB WebP reaches the PDF as what
  it is. Only the *extended* (`VP8X`-led) container can carry one; a
  simple-format file has no metadata section, and its samples are sRGB
  by definition, so it takes the bundled sRGB profile like any other
  untagged RGB source.

  A declared profile the colour pipeline cannot use falls back to that
  same bundled sRGB tag, without a diagnostic — matching what a PNG
  with a corrupt `iCCP` already does. Two cases reach it: bytes that
  fail the ICC header validator, and a well-formed profile whose
  component count is not 3 (WebP decodes to RGB unconditionally, so a
  Gray or CMYK profile cannot tag the XObject).
- **No passthrough**: PDF has no WebP filter, so — unlike JPEG — the
  pixels are decoded and re-emitted as a flate-compressed sample plane,
  at the same cost PNG already pays.

SVG is accepted on four HTML/CSS surfaces — all routed through the
same Form XObject emit:

- `<img src="*.svg">` (Issue 253; the `Box::Image` carrier dispatches
  on the carrier kind at emit time).
- `background-image: url(*.svg)` (Issue 254; the `Fragment::BackgroundImage`
  path dispatches symmetrically).
- `content: url(*.svg)` in pseudo-elements (Issue 255; the Phase 6
  `try_pseudo_image_box` helper already routed pseudo URLs through
  `fetch_and_register_image`, so SVG carriers flow through too).
- Inline `<svg>` in HTML (Issue 256; the new `Box::Svg` variant +
  `SvgViewport::intrinsic_size` MVP; the underlying emit reuses the
  same Form XObject path).

SVG-specific diagnostic codes ship in Issue 252:

- `W0020 SvgParseError` — Severity: Warning. SVG bytes failed
  `usvg::Tree::from_data`; the image is dropped.
- `W0021 SvgFontLoadError` — Severity: Warning. Font fontdb projection
  skipped a face; SVG text renders degraded (notdef glyphs may appear).
- `W0022 SvgCmykColorDropped` — Severity: Info. usvg coerced a
  `device-cmyk()` / `color(...)` reference to sRGB at parse time.
  The output-intent ICC pipeline still produces a CMYK on-press render
  via the RGB → CMYK conversion at the PDF layer for 95 %+ of
  real-world print SVG.

The vendored `svg2pdf` (`crates/svg2pdf/`) ships at upstream commit
`6e59bef`, version `0.14.0-vendored.0`, MIT/Apache-2.0 with attribution
per `crates/svg2pdf/NOTICE` / `NOTICE-UPSTREAM`. No local source
modifications during Phase 8 (per `crates/svg2pdf/CHANGELOG-LOCAL.md`).


PDF notes (GH #79):

- **Why it is not rasterised.** A brand manual ships its logo as a PDF
  because that PDF is vector and carries CMYK and spot inks. Rasterising
  it would throw both away, so the engine places it the way a layout
  application does: the source page becomes a Form XObject in the output,
  its content stream copied verbatim where it can be and its resource
  graph copied transitively.
- **Which box.** `/TrimBox`, else `/CropBox`, else `/MediaBox` — each
  intersected with the `/MediaBox`, and all four resolved through
  page-tree inheritance. TrimBox first because a placed logo's *finished*
  boundary is what the author drew to; a MediaBox often carries slug and
  registration area that would silently pad the artwork. `/Rotate` is
  honoured and swaps the intrinsic axes.
- **Intrinsic size** is the chosen box in points, converted to CSS pixels
  at 96/72 (a PDF box is in points; an unitless SVG `width` is already in
  pixels). The box tree stores intrinsic dimensions as `u32`, so the
  aspect ratio is quantised — a 100 × 50 pt page is 133 × 67 px, a ratio
  of 1.985 rather than 2.000. That is the carrier-agnostic
  `Box::Image { intrinsic_w: u32, intrinsic_h: u32 }` contract, shared
  with `<img src="*.svg">`; give both axes a CSS length to avoid it.
- **Page selection.** The first page by default. `logo.pdf#page=2`
  selects the second (1-based); the fragment is stripped before the
  asset resolver is called and kept as the image-pool key, so two
  `<img>`s naming different pages of one file are two images. A page
  past the end is refused with `W0039` naming the page count. Any other
  fragment is left on the URL untouched.
- **Name collisions cannot happen.** A Form XObject carries its own
  `/Resources` (ISO 32000-1 §8.10.2) and resource names resolve in the
  dictionary of the stream being executed, so the placed page's `/F1`
  and the engine's `/F1` are different namespaces by construction. What
  does collide is object *numbers*, and every copied object is
  renumbered off the same tail allocator the SVG splice uses.
- **What is refused, and why refusal rather than a warning.** A placed
  page's fonts, colour spaces and transparency become the output's, and
  the engine's own self-preflight is a flat byte scan that never
  decompresses a stream nor recurses into an XObject's resources — so
  nothing downstream can see inside a placed page. Each of these raises
  `W0039 PdfImageRejected` and drops the image:
  - **an encrypted source** — decrypting and re-publishing someone's
    protected artwork is not a renderer's decision;
  - **malformed or truncated bytes**, and an out-of-range `#page=N`;
  - **optional content** (OCG layers), which would need the source's
    `/OCProperties` default configuration merged into the output catalog
    under ISO 15930-7 §6.4;
  - **a font with no embedded font program** anywhere in the placed
    page's transitive resource graph (ISO 15930-7 §6.2.11, ISO 19005-2
    §6.3.5). A Type 3 font is exempt: its glyphs *are* content streams
    and there is no program to embed;
  - **an unmanaged device colour space the output intent does not
    back** (ISO 15930-7 §6.2.4) — DeviceRGB or CalRGB under a CMYK
    intent, DeviceCMYK under sRGB. DeviceGray passes under either.
    ICCBased, `/Lab`, `/Separation`, `/DeviceN` and `/Indexed` are
    colour-managed or reduce to a managed alternate, and are never
    refused. Measured with veraPDF 1.30: a DeviceRGB page under FOGRA39
    adds failed rule **6.2.4.3/2**, outside `xtask/verapdf.sh`'s
    allow-list; a DeviceCMYK page under sRGB passes the PDF/X-4 lane
    (the allow-list already forgives 6.2.4.3/3) but fails the
    **PDF/A-2b** lane, which has no allow-list, with
    `failedRules=1 isCompliant=false`. The second is exactly the case a
    downstream gate provably cannot catch, which is why it is refused
    here. The fix is a matching `--color-profile`.
- **Transparency is fine.** PDF/X-4 permits it. A placed page's
  `/Group` is copied with `/S /Transparency`, its `/I` and `/K` intact,
  and its `/CS` normalised to the output intent's device space — the
  invariant the self-preflight's `PDFX-4.5` rule and the ISO 15930-7
  validation profile's `containsGroupCS` rule both depend on.
- **The preview cannot show it.** `otisk-page`'s tiny-skia backend has
  no PDF rasteriser and none exists for `wasm32-unknown-unknown`, so the
  preview paints a marked placeholder at exactly the rectangle the logo
  will occupy. A documented degradation — see `docs/raster-preview.md`.
- **Not a mask source.** A CSS mask needs a coverage plane, which needs
  a rasteriser; a `mask-image: url(*.pdf)` leaves the element unmasked,
  which is CSS Masking 1's behaviour for an invalid mask reference.

---

## OpenType typography features

The inline shaper (`layout::inline`) runs every text run through
rustybuzz with the font's GSUB/GPOS tables active. The following CSS
typography surfaces are plumbed end-to-end into the rustybuzz feature
array at shape time; the audit pinning these against real shaped output
is `issue_310_*` in `layout::inline_tests`.

| CSS surface | OpenType tag(s) | Default | Notes |
|---|---|---|---|
| (none — initial state) | `liga`, `clig`, `kern`, `mark`, `mkmk`, `calt`, `ccmp` | **on** | rustybuzz applies its per-script default-on set when no author feature is declared; the engine forwards `&[]` and stays byte-identical to the pre-feature baseline. |
| `font-feature-settings: "liga" 0` | `liga` | — | Disables standard ligatures (`fi` → two glyphs instead of one). |
| `font-kerning: none` | `kern` 0 | — | Disables pair kerning; the un-kerned `AV` advance equals the isolated-letter sum. `auto` / `normal` leave the font's GPOS `kern` lookup firing. |
| `font-variant-caps: small-caps` / `font-variant: small-caps` | `smcp` | — | **Real** OpenType small caps — substitutes dedicated small-cap GIDs, never synthesised scaled capitals. |
| `font-variant-caps: all-small-caps` | `c2sc smcp` | — | Applies small caps to both lowercase and uppercase letters. |
| `font-variant-numeric: lining-nums \| oldstyle-nums` | `lnum` / `onum` | — | Figure style (lining vs old-style/text figures). |
| `font-variant-numeric: proportional-nums \| tabular-nums` | `pnum` / `tnum` | — | Figure spacing; `tabular-nums` equalises every digit's advance. |
| `font-variant-numeric: diagonal-fractions \| stacked-fractions` | `frac` / `afrc` | — | Fractions. Also `ordinal` → `ordn`, `slashed-zero` → `zero`. |
| `font-variant-position: super \| sub` | `sups` / `subs` | — | Scientific super/subscript figures. |
| `font-variant-ligatures: …` | `liga` `clig` `dlig` `hlig` `calt` | — | `none` forces all five off; per-axis keywords toggle individually. |
| `font-variant-alternates: styleset(N) \| character-variant(N…) \| historical-forms` | `ssNN` / `cvNN` / `hist` | — | Stylistic sets, character variants, historical forms. |
| `font-feature-settings: "<tag>" <n>` | any raw 4-char tag | — | Author-final override surface (CSS Fonts 4 §6.2 — wins over every higher-level `font-variant-*`). Unrecognised tags are forwarded to rustybuzz verbatim with a one-shot developer warning. |

Precedence at shape time (last-writer-wins in the rustybuzz feature
array): per-script defaults → `font-variant-*` family longhands →
`font-variant-alternates` → `font-feature-settings`.

### Bundled-font feature coverage

The default face is **Noto Sans Regular** (`assets/font.ttf`). Its
GSUB/GPOS tables carry every feature the tests above exercise:

- **GSUB:** `aalt c2sc case ccmp dnom frac liga lnum locl numr onum ordn
  pnum rtlm salt sinf smcp ss03 ss04 ss06 ss07 subs sups tnum zero`
- **GPOS:** `kern mark mkmk`

So `liga` / `kern` / `smcp` / `c2sc` / `onum` / `lnum` / `tnum` / `pnum`
/ `frac` / `sups` / `subs` all produce visible substitutions on the
bundled face. **Limitations on the bundled face:** there is no `kern`
table in `kern` (legacy AAT) form — kerning is GPOS-only, which
rustybuzz handles natively; there is no `dlig` (discretionary
ligatures) or `hlig` (historical ligatures) lookup, no `hist`
(historical forms), and the stylistic-set coverage is partial (`ss03`,
`ss04`, `ss06`, `ss07` only — `ss01`/`ss02`/`ss05` and `ss08`+ are
absent). Declaring an unsupported feature parses and reaches the shaper
cleanly; it simply no-ops because the face has no matching lookup. The
engine never synthesises a feature the font lacks (no faux small caps,
no fake old-style figures) — per the Issue 310 policy, a missing
feature is documented rather than emulated.

---

## `box-shadow`

`box-shadow: [inset]? <offset-x> <offset-y> <blur>? <spread>? <color>?`
draws as CSS Backgrounds 3 §7.1 describes, the same in the PDF and the
raster preview (both use `otisk_layout::blur::shadow_plane`):

- the shape is the border box moved by the offset and grown by the
  spread, with the box's radii grown by the spread;
- it is blurred by a Gaussian with σ = blur / 2, out to 3σ;
- it is painted in the colour including its alpha (`rgba()`,
  `#rrggbbaa`, `color-mix(… transparent)`), through `/ca` in the PDF,
  multiplied by the element's `opacity`;
- an outer shadow is not drawn inside the border box, so it does not
  show through a translucent background;
- `inset` draws inside the padding box, around the padding box moved by
  the offset and shrunk by the spread, above the background and below
  the border.

A blurred shadow is a 2 px/pt soft-masked image in the PDF; a sharp one
(`blur` 0) stays a vector fill with a vector clip. A page of large blurred
shadows is therefore bigger than at 1 px/pt (a test page with 51 shadows:
about 260 KB against 100 KB). A shadow whose image would be over 4096 px
on a side at 2 px/pt (a poster, a wide banner) is drawn at 1 px/pt; over
4096 px even there, it is left out and reported as `W0031`. An inset
shadow's image is its padding box, whatever its blur.

Offsets, blur and spread are held to ±10 000 pt; a length that is not a
finite number (an overflowing `calc()`) drops the declaration.

Not yet: a comma-separated list of shadows (the declaration is dropped);
the `transparent` keyword is understood as a shadow colour and inside
`color-mix()`, not yet as a colour of other properties.

---

## `filter: blur()`

`filter: blur(<length>)` blurs the element's composited content (its
background, borders, text and children together) by a Gaussian whose σ
is the length (CSS Filter Effects 1 §12.1), the same in the raster
preview and the PDF:

- several `blur()`s add up as one, σ = √(a² + b²); σ is held to 1000 pt;
- the halo reaches 3σ past the element on every side;
- the element's `opacity`, `mix-blend-mode` and mask apply to the blurred
  result, as in a browser.

PDF has no blur, so in the PDF the blurred element is an image: painted
alone and blurred by the raster preview's painter, at 2 px/pt (1 px/pt
when that would pass 4096 px on a side), and placed with a soft mask
over everything under it. Its text is therefore not selectable or
searchable, and under a CMYK output intent its colours go through the
engine's naive RGB → CMYK conversion. This needs the `raster-preview`
feature, which the CLI, the server and the published `@otisk/preview` build
with; a build without it (the `otisk` library's or `otisk-wasm`'s default
features), or
an element too large even at 1 px/pt, draws the element sharp and reports
`W0042`.

Not yet: the other filter functions (`brightness()`, `drop-shadow()`,
`grayscale()`, …) and `backdrop-filter` are parsed and not drawn. On a
page that has a `writing-mode` subtree (a vertical block), transparency
groups are not emitted, so a blur there is drawn sharp in the PDF, and
without `W0042`.

---

## Trimming a block to its ink: `text-box-trim` and `text-box-edge`

A line box is taller than its letters: half-leading above and below, and
the font's ascent above the capitals. CSS Inline 3 §5 trims it away, so a
heading can be aligned by the top of its capitals and its baseline:

```css
h1 { text-box: trim-both cap alphabetic; }
/* the same as */
h1 { text-box-trim: trim-both; text-box-edge: cap alphabetic; }
```

- `text-box-trim: none | trim-start | trim-end | trim-both` (not
  inherited) trims the block-start side of the block's first line and / or
  the block-end side of its last line.
- `text-box-edge: auto | <over> [<under>]` (inherited) says where to:
  over edge `text` (the ascent), `cap` (cap height) or `ex` (x-height);
  under edge `text` (the descent) or `alphabetic` (the baseline). One
  keyword sets both where it can (`cap` alone is `cap text`). `auto` is
  `text text`.
- `text-box: normal | <trim> || <edge>`; an omitted trim is `trim-both`,
  an omitted edge `auto`.

The box itself gets shorter, so the next block follows the trimmed
height, and the lines move up with it; ascenders and descenders that
reach past the trimmed edge paint outside the box. The metrics are those
of the block's own primary font at its own `font-size` (the root inline
box): OS/2 `sCapHeight` for `cap` (the ascent when a face lacks it),
`sxHeight` for `ex`. A trim on a block reaches its first (last) line
through block children that start (end) it, unless padding or a border
on that side lies between. Layout report, PDF and raster preview all see
the trimmed geometry.

Not yet: `ideographic` / `ideographic-ink` edges parse and use the
`text` edges; inline boxes (`<span>`) and `display: flex` / `grid`
containers are not trimmed; a CSS-wide keyword on the `text-box`
shorthand resets `text-box-trim` only.

---

## WASM build

The `otisk-wasm` crate wraps the same `otisk` pipeline behind a
`wasm-bindgen` surface. It produces a `cdylib` for the
`wasm32-unknown-unknown` target; the build recipe and the 5 MB
compressed bundle budget are documented in
[`crates/otisk-wasm/README.md`](../crates/otisk-wasm/README.md).

### `render_document_pdf` signature (in `@otisk/preview`)

Issue 489. The published package's PDF export, behind the `document-pdf`
feature:

```ts
function render_document_pdf(
  html: string,
  css: string,
  marginMm: number | null | undefined,
  resolver?: { fetch: (url: string) => Uint8Array } | ((url: string) => Uint8Array) | null,
): Uint8Array;

class OtiskEngine {
  renderDocumentPdf(html: string, css: string, resolver?: object | null): Uint8Array;
}
```

Every export in `@otisk/preview` takes `marginMm` the same way: a number sets all
four margins in millimetres and overrides `@page { margin }`, as
`otisk-server`'s `margins_mm` and the CLI's `--margins` do; `null` or
`undefined` leaves them to `@page`, then the 25 mm default. Before 3.1 the
argument was required, so `@page` margins never applied in the browser.

The output intent is always sRGB and the file always claims PDF/A-2b;
neither is a parameter. CMYK, `@color-profile` and spot colours in the
stylesheet are converted to sRGB. Use it for screen, email and archive
PDFs. For a CMYK PDF/X-4 print master, use `otisk-server` or the `otisk`
CLI.

### `layout_report` signature (in `@otisk/preview`)

GH #174. The [layout report](#layout-report) in the browser, without a
server:

```ts
function layout_report(
  html: string,
  css: string,
  ids: string[],
  marginMm: number | null | undefined,
  resolver?: { fetch: (url: string) => Uint8Array } | ((url: string) => Uint8Array) | null,
): string;

class OtiskEngine {
  layoutReport(html: string, css: string, ids: string[], resolver?: object | null): string;
}
```

Both return the report as a JSON string, the same `otisk.layout/1` document
`otisk-server` answers for `format: "layout"`; `JSON.parse` it. It carries no
`inputSha256`, which only pairs a server report with a server PDF. `ids` names
at most 512 elements; an empty list is an empty report, as on the server.
`ids` that is not an array of strings, too many ids, more than 200 000
reported lines or a failed render throws a string. The array is checked
before anything is copied, and every JS call that reads it catches, so no
`ids` value, not even a Proxy, leaves an `OtiskEngine` unusable. `OtiskEngine#layoutReport` uses the
engine's registered fonts and margin, so it measures what the engine's preview
shows.

### `render_pdf` signature

> **Not in `@otisk/preview`.** This export is present in a **default**
> build of `otisk-wasm`. The published npm package is built
> `--no-default-features --features raster-preview,document-pdf` and
> deliberately omits it, because it takes a CMYK output intent and
> PDF/X-4 and so makes print masters. Print masters come from
> `otisk-server` / the `otisk` CLI. The bytes would be the same either
> way; the split is about which files the browser package offers.
> See Issue 483, Issue 489 and `docs/versioning.md` §5.

The default JS-facing export is:

```ts
function render_pdf(
  html: string,
  css: string,
  marginMm: number,
  resolver?: { fetch: (url: string) => Uint8Array },
  colorProfile?: "srgb" | "fogra39" | "swop_v2",
  conformance?: "pdfx4" | "pdfa2b",
): Uint8Array;
```

The third argument is the uniform-margin shorthand (millimetres). The
fourth, fifth and sixth are **optional** — passing `null` /
`undefined` / omitting them gives the pre-Issue-115 (resolver-less) /
pre-Issue-116 (sRGB-default) / pre-Issue-447 (PDF/X-4-default)
byte-identical baseline.

The colour-profile string is case-insensitive and accepts the
`"swop-v2"` and `"swopv2"` spellings for convenience. The conformance
string is likewise case-insensitive and tolerates `-`/`_` separators
(`"pdf-a2b"`, `"pdf_x4"`); see
[`conformance: ConformanceTarget`](#conformance-conformancetarget).

### Asset-resolver bridging

When the caller supplies a `resolver` argument, the wasm-bindgen
wrapper adapts the JS callable into a `Box<dyn AssetResolver>` that
implements [`AssetResolver`] in terms of one JS-side `fetch` call per
URL. The bridge is synchronous from the engine's perspective — the
JS implementation must return the `Uint8Array` directly, not a
`Promise<Uint8Array>`. Hosts that need async fetching should
pre-resolve every URL on the JS side and serve the cached bytes
synchronously from within the engine's `fetch` callback.

The `Send + Sync` requirement on `AssetResolver` is lifted on WASM
(single-threaded by construction); the wasm-bindgen adapter uses
`!Send`-friendly types internally.

### Raster preview exports (`@otisk/preview`)

Behind the `raster-preview` feature — the whole surface of the published
npm package. Both the free function and the `OtiskEngine` handle answer a
`RasterResult`:

```ts
interface RasterDiagnostic {
  readonly code: string;      // stable slug: "W0011", "W0004" — branch on this
  readonly severity: string;  // "error" | "warning" | "info"
  readonly message: string;   // localised prose — display, do not parse
  readonly line?: number;     // 1-based, absent when the diagnostic has no span
  readonly column?: number;
}

interface RasterResult {
  readonly width: number;             // device pixels
  readonly height: number;
  readonly rgba: Uint8Array;          // straight RGBA8, row-major, top-down
  readonly diagnostics: RasterDiagnostic[];
  readonly pageCount: number;         // pages in the document (GH #49)
}
```

`diagnostics` (GH #35) is the same list `RasterPreview::diagnostics`
gives a Rust host. Before GH #35 the binding called a wrapper that
discarded them, so the browser preview could not report a missing font or
an undecodable image at all.
The codes are identical to the ones the print path reports for the same
document — the two share the layout front-end — so a host can render one
diagnostics list for both surfaces. The table is in
[`docs/diagnostic-codes.md`](./diagnostic-codes.md).

Every raster entry point populates it, for the same reason they share one
`RasterResult` type: a field that only some doors filled in would be
indistinguishable, at the call site, from a document that raised nothing.
`pageCount` (GH #49) is populated by every door on the same terms; it comes
off the layout that produced the page, so a preview does not run
`page_count` as a second full pass to build its page navigation.

#### The bounded door (GH #49)

```ts
declare function render_page_rgba_bounded(
  html: string, css: string, margin_mm: number | null | undefined,
  assets: AssetResolver | null, output_intent: string | null,
  page_index: number, scale: number,
  max_pixels: number | null,        // null = no area budget
): RasterResult;                    // throws RasterFailure

interface RasterFailure {
  readonly kind: string;            // "page_out_of_range" | "raster_too_large" | "engine_error"
  readonly message: string;
  readonly diagnostics: RasterDiagnostic[];  // raised before it died
  readonly pageCount?: number;      // "page_out_of_range": pages the document has
  readonly widthPx?: number;        // "raster_too_large": what was refused…
  readonly heightPx?: number;
  readonly maxPixels?: number;      // …and the budget it broke
}
```

`OtiskEngine#renderPageRgbaBounded(html, css, assets, page_index, scale,
max_pixels)` is the same call on the handle. This is the JS projection of
`Engine::render_page_rgba_bounded_with_failure_diagnostics` → `FailedRaster`,
and `kind` splits `RasterError`'s three arms using `otisk-server`'s own
`code` vocabulary for the same three answers.

It is a **new** export rather than a change to `render_page_rgba` because
handing a JS caller diagnostics alongside a failure means throwing a
structured object where a bare string has always been thrown — a break for
every existing `catch` in the published `@otisk/preview` package. The
shipped exports throw exactly what they always threw, pinned by
`crates/otisk-wasm/tests/gh49_bounded_raster.rs`. Full detail, including the
`max_pixels` opt-out, in [`docs/raster-preview.md`](./raster-preview.md).

### Parity exports

In addition to the bindgen export, the crate ships three raw C-ABI
entry points behind the `parity_export` feature:

- `render_pdf_raw` — the original 3-argument wire format
  (Issue 31; HTML + CSS + margin).
- `render_pdf_raw_with_assets` — adds a pre-serialised asset bundle.
- `render_pdf_raw_with_assets_and_profile` — also adds a colour-
  profile discriminator (Issue 116).

These are used by the WASM-parity harness
(`tests/wasm_parity.rs`) to register fixture bytes on the WASM side
without needing the wasm-bindgen JS glue. Production callers should
always use the bindgen export.

### Bundle size

The Phase 1 release-mode build was ~3.69 MiB uncompressed before
LTO; the spec's 5 MB compressed budget (§4.2) leaves comfortable
headroom for Phase 6's typography + colour growth. Hosts that need
to trim further can drop the `compressed-objstm` feature (not on by
default) and the optional locales — only the locales the host needs
have to be linked.

---

## Public-API stability

[`crates/otisk/tests/public_api.snapshot`](../crates/otisk/tests/public_api.snapshot)
is a line-per-symbol enumeration of every `pub` item in `otisk`
plus `otisk-wasm`. The `public_api` integration test rebuilds the
enumeration from the AST and fails if the snapshot drifts. Updating
the snapshot is a deliberate review step:

```bash
UPDATE_SNAPSHOT=1 cargo test -p otisk --test public_api
```

The snapshot lines carry per-symbol `[cfg=...]` and `[hidden]` tags
so feature-gated and `#[doc(hidden)]` symbols are visible to the
reviewer. Any change to the snapshot is a public-API event that
requires version-bump discipline.

---

## Known limitations

Use `xtask/compare-fixture.sh <fixture-name>` to visually compare any
fixture's rendering against Chrome / WeasyPrint.

### No effect at all

otisk is a print engine, not a browser. These are accepted and do
nothing, or next to nothing, and most of them raise no diagnostic:

- **Scripts, animation, interaction.** JavaScript does not run;
  `animation`, `transition` and `:hover` have no effect.
- **Browser widgets.** `<input>`, `<button>`, `<select>`, `<textarea>`,
  `<video>` and `<iframe>` are not drawn. MathML is not laid out, its text
  runs together. `<canvas>` shows its fallback content.
- **Container queries** (`@container`): the rules inside never apply.
- **`subgrid`**: a grid with `grid-template-columns: subgrid` does not take
  over its parent's tracks.
- **`position: sticky`** is laid out like `relative`.
- **System fonts** are never looked up. A family that no `@font-face`,
  registered font or font directory provides falls back to the embedded
  Noto Sans.
- **Synthetic styles.** There is no artificial italic: `font-style: italic`
  without an italic face paints the upright one.
- **Color fonts** (`COLR`, `sbix`, `CBDT`): the color glyphs are not painted.
- **Tagged PDF.** The output has no structure tree, so it is not PDF/UA.

### Custom properties (`var()`) inside at-rules

Custom properties cascade and inherit, and `var()` resolves per element at
computed-value time, matching CSS Variables 1 §2/§3 — including inside an
inline `style=` attribute, and including a redefinition that scopes to a
subtree.

The exception is a context with **no element** to resolve against:
`@page` and its margin boxes, `@font-face`, `@color-profile`,
`@spot-color`, `@endnotes`, and at-rule preludes. There `var()` resolves
against the stylesheet-global set of `--*` declarations, so the last
declaration in source order wins regardless of the selector it sat under.
Declare variables used by at-rules once — conventionally on `:root` — and
the two models agree.

An unresolvable `var()` (undeclared name, no fallback) makes the
declaration invalid at computed-value time: the property takes its
inherited or initial value rather than falling back to an earlier
declaration of the same property.

`@property` registration and typed custom properties (CSS Properties and
Values API) are not implemented.

### CSS Masking (`mask-*`) is painted for every source kind, warned about for the rest

The whole CSS Masking 1 longhand family — `mask`, `mask-image`,
`mask-mode`, `mask-position`, `mask-repeat`, `mask-clip`, `mask-origin`,
`mask-size`, `mask-composite`, `mask-type` — parses, cascades, and lands
on the computed style. **Masks are painted on both backends** (Issue
234), from **every source kind the engine models**:

| `mask-image` | painted |
|---|---|
| `url(m.png)` / `.jpg` / `.webp` / a raster `data:` URL | yes |
| `linear-gradient()` / `radial-gradient()` / `conic-gradient()`, repeating included | yes |
| `url(shape.svg)` — an SVG file used as an image | yes |
| `url(#m)` — a same-document SVG `<mask>` element | yes |
| `image-set()` / `cross-fade()` / `element()` | no — see below |

…under **any** `mask-mode`, in a **stack of any depth**, under **any** of
the four `mask-composite` operators (`add`, `subtract`, `intersect`,
`exclude`), and under **any** `mask-clip` — every `<geometry-box>`
keyword and `no-clip`. A stack may mix source kinds freely: each layer
resolves its own source, so a gradient composited over a raster is one
mask, not a dropped declaration. `mask-position`, `mask-size`,
`mask-repeat` and `mask-origin` are honoured in full — they are the
`background-*` productions and share their resolver — for every source
but a `url(#m)` mask element, which is not an image and is sized by its
own SVG geometry (Chrome does the same). `mask-origin` positions the
tile and `mask-clip` bounds the painting, independently; `mask-clip:
no-clip` bounds it at the page, so a tile placed past the border box
still paints over whatever the element draws there. The SVG-only
`fill-box` / `stroke-box` / `view-box` keywords take their CSS-box used
values on an HTML element (`content-box`, `border-box`, `border-box`)
per CSS Masking 1 §4.6 / §4.7. The PDF gets a `/S /Luminosity` soft mask
over a `/DeviceGray` coverage plane; the raster preview gets the same
coverage as a clip mask. The mask applies to the element's whole
composited paint — background, border, text and descendants alike — not
only to an image.

A source with no pixels of its own — a gradient, or an SVG that has to be
rendered before it can be read — is collapsed to coverage **once**, by
the page assembler, at **300 dpi** with a 4096 px cap, and both backends
read those same bytes. That density and that cap are a measured pair: at
300 dpi the cap corresponds to 983 pt, so a full-bleed A4 mask resolves
exactly rather than degrading. A raster source keeps its own native
resolution, which is not a density choice.

`mask-mode` is resolved in full, `match-source` included. Its used value
follows CSS Masking 1 §4.3, measured against Chrome 147 on all six source
kinds:

| `mask-mode` | source kind | coverage channel |
|---|---|---|
| `alpha` | any | alpha |
| `luminance` | any | luminance × alpha |
| `match-source` (initial) | raster image | **alpha** |
| `match-source` | external SVG used as an *image* | alpha |
| `match-source` | CSS gradient | alpha |
| `match-source` | SVG `<mask>` element (`url(#m)`) | that element's `mask-type` |

The third row is the one that surprises people, and it is not a
deviation: **a fully-opaque black-and-white PNG under the initial
`mask-mode` masks nothing**, here and in every browser, because its alpha
is 255 everywhere. The fix is either `mask-mode: luminance` or an asset
whose alpha channel carries the shape. The engine says so rather than
letting it reach a proof — see `W0038 MaskSourceUniformlyOpaque` below.

Only two shapes in the family are still **dropped**, and they are the
same `MaskSourceKind::NoImage` seen from two sides: an `<image>`
production the engine has no model for (`image-set()`, `cross-fade()`,
`element()` — there is no coverage to compute, so this one is
permanent), and a layer inside a stack that declares no source at all
(`mask-image: url(a.png), none`), which is a fully transparent black
layer no backend can paint *as a layer*. A stack is all-or-nothing, so
one sourceless slot leaves the whole element unmasked. `clip-path` is a
different property and is not affected.

Two smaller reductions on the SVG paths, both documented rather than
silent. A `url(#m)` mask element is rasterised over its carrier
`<svg>`'s own viewport and stretched onto the masked element's painting
area, so `maskUnits="objectBoundingBox"` is resolved against the carrier
rather than against the referencing HTML box; a carrier that declares
neither a `viewBox` nor a positive size states no design space at all
and is treated as `0 0 100 100`. And the engine's gradient parser does
not accept the `transparent` keyword as a stop colour (in
`background-image` either) — `rgba(0, 0, 0, 0)` is the spelling that
works; a gradient using `transparent` falls through to the unmodelled-
`<image>` arm and raises `W0037` rather than painting something
approximate.

The drop is announced rather than silent: an element whose
computed mask would change the painted result raises `W0037
MaskDeclarationIgnored`, once per element, naming every masking property
declared on it. `--strict` (CLI) turns it into a failing build. It is
silent when the mask would change nothing — `mask-image: none` is the
initial value, a reference a later declaration overrode back to `none`
masks nothing either, and a longhand with no reference to act on
(`mask-mode: alpha` alone) paints identically in a conforming UA.

The `-webkit-mask-*` aliases are recognised as **known-but-unsupported**
names and raise the same `W0037`, not `W0003 UnknownProperty`. Before
that, the only thing the engine said about masking was `Unknown CSS
property "-webkit-mask-image" — declaration ignored`, which reads as *the
standard property was honoured and the prefixed one was redundant* — so
authors deleted the prefixed line and shipped. Their values are
deliberately not parsed (`-webkit-mask-composite` takes WebKit's
`source-over` keywords, not CSS Masking 1's `add` / `subtract`), so these
declarations still contribute nothing to the cascade.

A mask source is nevertheless **fetched**: a `mask-image: url(...)` is
resolved, decoded and registered as a document image exactly as a
`background-image` is, so a mask that names a file which is missing or
undecodable raises `W0011 ImageLoadFailed`. That is
deliberate — a mask that fails open prints the artwork the author asked
to cut away, and finding out at the press is the expensive way. It is
the *only* code raised for that case when the declaration is otherwise
paintable: the mask was not dropped for being unpaintable, its asset
never arrived, and two codes for one missing file each pointing at a
different fix is how a build log stops being read. A
same-document `mask-image: url(#id)` references an SVG `<mask>` element
rather than an asset and is never fetched, so it raises no `W0011`.

A painted mask that **cuts nothing** is announced too: `W0038
MaskSourceUniformlyOpaque`, once per element, when the channel the
resolved `mask-mode` reads is fully opaque on every pixel. It names the
source, the mode, the channel and both fixes. It claims only what the
source proves — the artwork's own shape is ignored; the mask's placement
rectangle still cuts, which with `mask-size: contain` on a
differently-proportioned box is visible. It is raised for **raster**
sources only: its contract is that it reads exactly the plane that will
be painted, and for a gradient or an SVG that plane is built from
geometry the diagnostic pass does not have, so guessing it a second time
would be a second reading of the source. The same trap applies there —
`linear-gradient(black, white)` under the initial `mask-mode` is
uniformly opaque and masks nothing — and goes unannounced.

**Workaround** for the two shapes that are still dropped: give every
layer a source the engine models. Bake the alpha channel into the PNG /
WebP you reference, express the shape as a gradient or an SVG instead of
an `image-set()` / `cross-fade()` / `element()`, or flatten the masked
artwork in the source file — an SVG carries its own `<mask>`, which the
SVG carrier honours (see [Supported formats](#supported-formats)). A
sourceless slot in a layer list is simply removed; `mask-composite` and
`mask-clip: no-clip` need no workaround any more.

### SVG support

SVG works on four HTML/CSS surfaces (see
[Supported formats](#supported-formats)). The entries below say what is
left; one that is marked as closed keeps a smaller residual limitation.

#### CMYK / spot color preservation inside SVG

**Closed since v1.1 by Issue 262.** `device-cmyk()`,
`color(--<name> …)` and `spot-color()` declarations are lifted out of
the raw SVG bytes before usvg parses them, and the svg2pdf-emitted
Form XObject content stream is rewritten to DeviceCMYK (`k`) or a
`/Separation` colour space. `W0022 SvgCmykColorDropped` now fires only
for declarations that could **not** be recovered (malformed arguments,
unknown spot inks). Gradient stops recover their CMYK / Separation
shading dictionaries under Issue 432. Residual: per-element
`stop-color` recovery outside those shading dicts, pattern fills,
ICC-tagged narrow-gamut images inside SVG, and cross-SVG cascade
inheritance still drop to sRGB.

The pre-Issue-262 behaviour, for context: usvg coerces
`device-cmyk()` / `color(--prophoto-rgb …)` / `color(rec2020 …)`
etc. to sRGB **at parse time**. The engine surfaces
the carrier-widening event via the `W0022 SvgCmykColorDropped`
diagnostic. The output-intent ICC pipeline (Phase 4 Issues 76-79)
still produces a CMYK on-press render via the engine-side RGB → CMYK
conversion at the PDF layer when the document's `OutputIntent` is
FOGRA39 / SWOP v2 — so the on-press appearance is still CMYK-correct
for 95 %+ of real-world print SVG. That output-intent conversion is
still in place; Issue 262 added the SVG-internal recovery in front of
it.

#### Font dedup across HTML + SVG

**Closed since v1.1 by Issue 264.** A face used in both HTML body text
and SVG `<text>` is embedded **once**: svg2pdf hands its glyph
requests to the engine's subsetter through an additive
`ConversionOptionsExt` surface on the vendored copy, and the engine
merges them before subsetting. One `/FontFile2` per shared face,
gated by `crates/otisk/tests/issue_264_svg_font_dedup.rs`.

Before Issue 264 the same face was double-embedded — one subset from
the engine's subsetter, one from svg2pdf's — with a measurable
file-size cost on documents heavy in mixed HTML + SVG text
(correctness was unaffected either way).

#### svg2pdf upstream open issues we inherit

Authors of SVG payloads inherit the following open upstream
issues:

- **Gradient `spreadMethod`** (upstream #36) — `pad` works;
  `reflect` / `repeat` may render as `pad`.
- **`<line>` element `fill`** (upstream #88) — `fill` is honoured
  on `<line>` even though the SVG spec says it should be ignored.
  Adjacent `vector-effect` / `non-scaling-stroke` issues may surface.
- **`text-shadow`** (upstream #96) — not supported on SVG `<text>`;
  falls back to no shadow.
- **Mask rendering inconsistencies** — sporadic differences from
  Chrome / Firefox on luminance-mask + alpha-mask edge cases.

The vendor strategy is "stay as close to upstream as the correctness
bar allows", so these four are carried rather than patched out. Note that
`crates/svg2pdf/` is no longer a zero-diff vendor — it is at
`0.14.0-vendored.4` and carries three tagged local patches (Issues
263, 264 and 336; `vendored.4` only removed unused parts of 264), all
logged in
`crates/svg2pdf/CHANGELOG-LOCAL.md`.

#### svg2pdf `embed_text:true` cross-runtime non-determinism

**Closed since v1.1 by Issue 263.** The unstable ordering was in
svg2pdf's font and pending-resource maps (`util/context.rs`,
`util/resources.rs`), not in its text renderer; the vendored copy
switched them to `BTreeMap` (`0.14.0-vendored.1`). `img_svg_with_text`
is **no longer excluded** from the wasm_parity corpus — it is a member
of it, byte-identical native ↔ WASM, as well as of visual_regression.

Before Issue 263, `embed_text:true` built a glyph subset whose layout
shifted between the native and WASM runtimes (no determinism
violation in either runtime alone; the cross-runtime byte-identity
claim broke), and the fixture was excluded for that reason.

#### HTML cascade → `SvgCascade` font plumbing

**Closed since v1.1 by Issue 261.** `SvgCascade::from_computed_style`
projects the surrounding HTML `font-family` / `font-size` / `color`
onto the SVG carrier, and is threaded at all four carrier-register
sites (`<img>`, `background-image`, `content: url()`, inline `<svg>`);
`currentColor` reaches usvg through an injected `svg { color: … }`
stylesheet. An inline `<svg>` inside a
`<p style="font-family: serif">` paragraph now renders its `<text>`
in the cascaded face. Residual: `font-weight`, `font-style` and
`text-decoration` do not thread, and `currentColor` alpha is not
tracked (usvg's `Color` is RGB-only).

#### Inline `<svg>` `display: inline` line-box participation

**Closed since v1.1 by Issue 265.** An `<svg>` with computed
`display: inline` is laid out as an atomic inline: it takes part in
line-breaking, shares the line box with the surrounding text, and is
placed against the line's baseline (baseline = the bottom of the SVG
viewport, per CSS Inline 3 §3.2 / SVG 2 §8.5). `display: inline-block`
and `display: block` keep the Issue 256 replaced-box path
deliberately. Residual: `baseline-shift` / `dominant-baseline`
attributes are not parsed, and `vertical-align: middle | top | bottom`
on an inline SVG is a no-op.

**This entry is about baselines and line-breaking, not about sizing.**
If an inline `<svg>` renders at the wrong size or not at all, that is
a different problem — intrinsic sizing against the containing block,
fixed under GH #32 — and not this deferral.

#### An `<svg>`'s `viewBox` maps into its laid-out box

An `<svg>` element's viewport is the box layout gives it, so its
`viewBox` is mapped into that box with its `preserveAspectRatio`
(SVG 2 §8.2), in the PDF and the raster preview alike. This matters
whenever the box has other proportions than the attributes suggest: a
`height="100%"` svg in a definite flex item or a fixed-height parent,
`width` with no `height`, or CSS `width` / `height` overriding the
attributes. A `slice` crop then covers the box and is clipped to it (the
UA `overflow: hidden` of an `<svg>`), and a `meet` graphic is
letterboxed instead of distorted. `preserveAspectRatio="none"` stretches,
as it should.

There is no need to measure the box first and write its length onto the
svg: a percentage `height` does what it says.

Residual: under `meet`, content the SVG draws outside its `viewBox`
(but inside the letterboxed viewport) is not shown. This applies to
`<svg>` elements; an `<img src="*.svg">` and CSS images follow their own
sizing (`object-fit`, `background-size`) and are drawn as before.

#### Canonical-content-hash dedup for inline `<svg>`

**Closed since v1.1 by Issue 266.** Inline `<svg>` payloads are keyed
by a SHA-256 of their canonical bytes, salted with the resolved
`SvgCascade`, in a table that mirrors the URL-keyed one Issue 42 built
for `<img>` / `background-image` / `content: url()`. A 4-icon menu
with four instances of the same glyph emits **one** Form XObject and
four `Do` invocations (27.6 % smaller PDF on that fixture); four
byte-identical SVGs under distinct cascades correctly stay separate.
Residual: the hash is taken over the pre-parse bytes, so payloads that
differ only in markup trivia (`width=100` vs `width="100"`) miss the
cache.

#### `<vectoreffect>` / `non-scaling-stroke` not honoured

svg2pdf does not honour the SVG `vector-effect` attribute (related
to upstream #88). `vector-effect="non-scaling-stroke"` strokes will
scale with the outer transform.

### `border-image` × `border-collapse: collapse`

Neither CSS 2.1 §17.6 nor CSS Backgrounds 3 §6 specifies how
`border-image` interacts with `border-collapse: collapse` on a
table cell. Browsers diverge: Chrome drops the `border-image`
entirely and falls back to the resolved solid `border-color`;
Firefox paints the `border-image` only on the outer edges of the
table (the inner shared edges still fall back).

The engine ships the **Chrome-aligned disposition**: when a
table has `border-collapse: collapse` AND a cell declares
`border-image-source: url(...)`, the `border-image` is **dropped**
and the cell falls back to the resolved solid `border-color`
painted by the collapsed-edge post-pass (Issue 61).

The gate lives at
`crates/otisk-page/src/assemble.rs::cell_drops_border_image_for_collapsed_table`
and is unit-tested in
`page::assemble::issue_158_border_image_collapse_tests`. The
integration test `tests/issue_158_table_collapse_border_image.rs`
pins the end-to-end disposition; the visual fixture
`table_collapse_border_image` pins the rendered output.

**Workarounds** for authors who want `border-image` inside a
table:

- Use `border-collapse: separate` (the default) — the
  `border-image` then applies to each cell's border-box without
  the shared-edge ambiguity.
- Avoid declaring `border-image` on cells inside a
  `border-collapse: collapse` table; declare it on the wrapping
  `<table>` instead if a single image-bordered table outline
  is what you want.

### Multi-column + float placement (CSS Multi-column §3.5)

Floats declared inside a `column-count: N` container currently
anchor to the **right edge of the container** (for `float: right`)
or the **left edge of the container** (for `float: left`).
Chrome / Firefox / Safari instead anchor floats to the
**declaring column's** edge — text in the declaring column
wraps around the float, while other columns are unaffected.

The engine's behaviour intrudes into the LAST column (for
`float: right`) instead of the column where the float is
declared. Lines in the affected column wrap around the float on
its left; other columns paint at natural width.

CSS Multi-column Layout Module Level 1 §3.5 ("Floats and clears
in multi-column containers") leans toward the browser
interpretation. The engine ships its current behaviour as a
known deviation; tracked as **Phase 7 Issue 136.C**.

Run `xtask/compare-fixture.sh float_right_in_column` to see the
side-by-side.

### Multi-column + float line-break tail truncation

For the column the engine intrudes its float into (see above),
lines whose y-range overlaps the float are SHAPED at the FULL
column width and then **clipped at emit time** past the
narrowed edge. The line-breaker doesn't see the narrower right
boundary, so text past the narrowed edge is **truncated mid-
glyph** (e.g. "float" → "flo", "unaffected" → "unaffecte")
rather than reflowed to the next line as a unit.

A proper Knuth-Plass re-shape against the per-line narrowed
width — coordinated with the column-splitter so the narrowed
shape respects the column text segment — is tracked as
**Phase 7 Issue 136.B**. The current behaviour visibly truncates
words at the float boundary; it does NOT cause text overlap or
incorrect column distribution (those would be hard bugs;
truncation is a documented soft limit).

### Per-element writing-mode subtree layout

`writing-mode: vertical-rl` / `vertical-lr` / `sideways-rl` /
`sideways-lr` at the **document level** (declared on `<body>`)
ships and renders correctly — verified visually against Chrome
via `xtask/compare-fixture.sh writing_mode_vertical_rl`.

When a vertical-mode is declared on a **subtree** (e.g.
`<table style="writing-mode: vertical-rl">` inside a
`horizontal-tb` body), the PDF emit-side per-subtree rotation
CTM is applied correctly, but the **layout pass does not swap
the subtree's block-progression axis**. Consequence: (a) the
subtree's cells (in a rotated table) collapse into a single
column instead of preserving the grid the parent's
horizontal-tb measurement implied, and (b) the subtree's
bounding box in the parent's flow is sized in the parent's
mode, so surrounding content does NOT reserve vertical space
for the rotated extent and overlaps the rotated subtree.

Tracked as **Phase 7 Issue 129.B** (per-element writing-mode
layout-side block-progression-axis reservation). Run
`xtask/compare-fixture.sh writing_mode_nested_vertical_table`
to see the side-by-side.

### CJK font coverage in vertical-mode

The bundled `Noto Sans Regular` font (`crates/otisk/assets/font.ttf`)
does NOT cover U+300C / U+300D / U+3001 / U+3002 / U+30FB /
U+FF0C / U+FF0E / U+FF61 / U+FF64 (the 11-codepoint CJK
upright set). The vertical-mode upright-punctuation path
(Issue 131) emits a counter-rotation envelope around each CJK
punctuation glyph **correctly** (verified visually: notdef
boxes appear at the right positions in upright orientation
between the rotated Latin words) — but the rendered glyph
is `.notdef` because the engine's bundled font has no
coverage.

Chrome with Hiragino Sans (macOS default) renders the correct
upright `「Hello」、World。` typography; bundling a CJK font
into `crates/otisk/assets/` makes the engine produce the
same visual. Tracked as **Phase 7 Issue 131.B** (bundle CJK
font + fallback chain integration; no layout work).

### No recorded Acrobat Preflight pass

No manual pass in Acrobat Pro or pdfaPilot against a PDF/X-4 profile
has been recorded. What stands behind the PDF/X-4 claim is veraPDF
([`docs/verapdf.md`](./verapdf.md)), the engine's own preflight and the
tests (`tests/pdfx4_strict_conformance.rs`,
`tests/acrobat_preflight_proxies.rs`,
`tests/pdfx4_forbidden_annotations.rs`). The recipe for the manual pass
is in [`docs/acrobat-preflight-checklist.md`](./acrobat-preflight-checklist.md).

---

## See also

- [`Engine`] / [`EngineBuilder`] — entry points.
- [`RenderOptions`] / [`ResourceLimits`] — configuration.
- [`AssetResolver`] / [`InMemoryResolver`] / [`FilesystemResolver`] /
  [`AssetCache`] — asset injection surface.
- [`Diagnostic`] / [`DiagCode`] — non-fatal warning surface.
- [`PreflightReport`] / [`PreflightLevel`] — engine-side self-check.
- `docs/diagnostic-codes.md` — diagnostic-code catalogue.
- `docs/acrobat-preflight-checklist.md` — Acrobat acceptance criteria.

[`Engine`]: ../crates/otisk/src/lib.rs
[`Engine::builder`]: ../crates/otisk/src/lib.rs
[`Engine::render`]: ../crates/otisk/src/lib.rs
[`Engine::render_with_preflight`]: ../crates/otisk/src/lib.rs
[`Engine::render_with_failure_diagnostics`]: ../crates/otisk/src/lib.rs
[`EngineBuilder`]: ../crates/otisk/src/lib.rs
[`EngineBuilder::with_locale`]: ../crates/otisk/src/lib.rs
[`EngineBuilder::with_locale_typed`]: ../crates/otisk/src/lib.rs
[`EngineBuilder::with_color_profile`]: ../crates/otisk/src/lib.rs
[`EngineBuilder::with_resource_limits`]: ../crates/otisk/src/lib.rs
[`EngineBuilder::with_page_size`]: ../crates/otisk/src/lib.rs
[`EngineBuilder::with_page_orientation`]: ../crates/otisk/src/lib.rs
[`EngineBuilder::with_margins`]: ../crates/otisk/src/lib.rs
[`EngineBuilder::with_margins_mm`]: ../crates/otisk/src/lib.rs
[`EngineBuilder::with_asset_resolver`]: ../crates/otisk/src/lib.rs
[`EngineBuilder::with_asset_cache`]: ../crates/otisk/src/lib.rs
[`EngineBuilder::with_preflight`]: ../crates/otisk/src/lib.rs
[`RenderResult`]: ../crates/otisk/src/lib.rs
[`RenderResult::diagnostics`]: ../crates/otisk/src/lib.rs
[`FailedRender`]: ../crates/otisk/src/lib.rs
[`FailedRender::diagnostics`]: ../crates/otisk/src/lib.rs
[`RenderOptions`]: ../crates/otisk-options/src/options.rs
[`RenderOptions::effective_page_size`]: ../crates/otisk-options/src/options.rs
[`RenderOptions::effective_page_orientation`]: ../crates/otisk-options/src/options.rs
[`RenderOptions::effective_margins`]: ../crates/otisk-options/src/options.rs
[`ResourceLimits`]: ../crates/otisk-options/src/options.rs
[`ColorProfile`]: ../crates/otisk-options/src/options.rs
[`PreflightLevel`]: ../crates/otisk-pdf/src/pdf/preflight.rs
[`PreflightLevel::Fail`]: ../crates/otisk-pdf/src/pdf/preflight.rs
[`PreflightLevel::None`]: ../crates/otisk-pdf/src/pdf/preflight.rs
[`PreflightReport`]: ../crates/otisk-pdf/src/pdf/preflight.rs
[`AssetResolver`]: ../crates/otisk-asset/src/lib.rs
[`InMemoryResolver`]: ../crates/otisk-asset/src/lib.rs
[`FilesystemResolver`]: ../crates/otisk-asset/src/lib.rs
[`AssetCache`]: ../crates/otisk-asset/src/cache.rs
[`FetchError`]: ../crates/otisk-asset/src/lib.rs
[`FetchError::NotFound`]: ../crates/otisk-asset/src/lib.rs
[`FetchError::NotPermitted`]: ../crates/otisk-asset/src/lib.rs
[`mime_hint`]: ../crates/otisk-asset/src/cache.rs
[`RenderError`]: ../crates/otisk-options/src/error.rs
[`Diagnostic`]: ../crates/otisk-diag/src/lib.rs
[`DiagCode`]: ../crates/otisk-diag/src/code.rs
[`render_pdf`]: ../crates/otisk-wasm/src/lib.rs
[`crate::diag::PER_CODE_DIAGNOSTIC_CAP`]: ../crates/otisk-diag/src/lib.rs
[`crate::color::convert::ColorSpaceKind`]: ../crates/otisk-color/src/convert.rs
[`crate::pdf::preflight`]: ../crates/otisk-pdf/src/pdf/preflight.rs

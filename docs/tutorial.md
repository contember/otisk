# otisk tutorial

A hands-on walkthrough that takes you from `git clone` to a CMYK-tagged,
multi-page, preflight-clean PDF/X-4 — in about 30-40 minutes of reading
plus a few `cargo` invocations.

This tutorial **complements**, not replaces, the reference docs:

- [`docs/api-reference.md`](./api-reference.md) — the canonical
  narrative reference for every type, field, and method.
- [`docs/diagnostic-codes.md`](./diagnostic-codes.md) — the `W0001` /
  `E0005` catalogue.
- [`docs/acrobat-preflight-checklist.md`](./acrobat-preflight-checklist.md)
  — PDF/X-4 acceptance criteria.
- [`docs/versioning.md`](./versioning.md) — semver policy.
- [`docs/migration.md`](./migration.md) — upgrade guidance.
- [`CHANGELOG.md`](../CHANGELOG.md) — release history.

Where the tutorial would otherwise duplicate the reference doc, it
**links there** instead. The reference doc is the source of truth for
field semantics; this tutorial is the source of truth for the workflow.

Every code sample in this document is a complete, paste-and-go Rust
snippet. They are re-run as integration tests in
[`crates/otisk/tests/tutorial_examples.rs`](../crates/otisk/tests/tutorial_examples.rs)
— so the moment a sample drifts from the live API, CI rejects it.

## Table of contents

1. [Installing otisk](#1-installing-otisk)
2. [Your first render — five-line minimal example](#2-your-first-render--five-line-minimal-example)
3. [Reading `RenderOptions` field by field](#3-reading-renderoptions-field-by-field)
4. [Asset resolution — fonts, images, ICC](#4-asset-resolution--fonts-images-icc)
5. [CMYK output + output intent](#5-cmyk-output--output-intent)
6. [Preflight — PDF/X-4 self-checking](#6-preflight--pdfx-4-self-checking)
7. [Error handling — fatal errors vs. diagnostics](#7-error-handling--fatal-errors-vs-diagnostics)
8. [Multi-page layout + `@page` rules](#8-multi-page-layout--page-rules)
9. [Debugging with diagnostic codes](#9-debugging-with-diagnostic-codes)
10. [The WASM bridge — running the engine in a browser](#10-the-wasm-bridge--running-the-engine-in-a-browser)
- [Next steps](#next-steps)

---

## 1. Installing otisk

otisk is not on crates.io. Consume it as a **git dependency**:

```toml
[dependencies]
otisk = { git = "https://github.com/contember/otisk", tag = "v3.8.1" }
```

The crate is pure Rust, has **zero system-library dependencies** (no
libpng, libjpeg, libharfbuzz, liblcms2 or libpdfium), and builds on
every Tier-1 host triple **plus** `wasm32-unknown-unknown`. The MSRV
is **1.88** (declared in `[workspace.package]` and inherited by every
crate; `rust-toolchain.toml` selects the development channel, which is
deliberately newer — see `docs/versioning.md` §4).

### Cloning the repo

For a development workflow — running the test suite, hacking on the
engine, or building the WASM example — clone the repository directly:

```sh
git clone https://github.com/contember/otisk
cd otisk
cargo build --workspace --locked
cargo test -p otisk --lib --locked
```

Both commands run clean against a fresh checkout. The `--locked` flag
keeps you on the committed `Cargo.lock` — important because otisk
asserts byte-for-byte deterministic output and lockfile drift can move
that baseline.

### Feature flags at a glance

The default build pulls only the production dependency set
(`html5ever`, `selectors`, `cssparser`, `taffy`, `rustybuzz`,
`ttf-parser`, `pdf-writer`, `subsetter`, `image`, `fluent-bundle`,
`unicode-bidi`, `hyphenation`). The optional features are all opt-in:

| Feature              | Purpose                                                         |
|----------------------|-----------------------------------------------------------------|
| `compressed-objstm`  | 20-40% smaller PDFs via `/ObjStm` + `/XRef` post-process.       |
| `visual_regression`  | Pulls in `pdfium-render` + `image_hasher` for golden-image diffs. |
| `wasm_parity`        | Pulls in `wasmtime` + `sha2` for the 52-fixture parity gate.    |
| `verapdf`            | Wires the external `verapdf` CLI as a CI gate.                  |

See the crate-level rustdoc on [`otisk`](../crates/otisk/src/lib.rs)
for the full table and rationale.

---

## 2. Your first render — five-line minimal example

The canonical entry point is [`Engine::builder`]. Five lines suffice to
take an `(html, css)` pair to PDF bytes:

```rust
use otisk::Engine;

fn main() {
    let engine = Engine::builder().build().expect("engine");
    let result = engine
        .render(
            "<h1>Hello, PDF/X-4</h1><p>Body text.</p>",
            "h1 { font-size: 24pt; } p { font-size: 12pt; }",
        )
        .expect("render");
    std::fs::write("hello.pdf", &result.bytes).expect("write");
    assert!(result.bytes.starts_with(b"%PDF-"));
}
```

That's it. `cargo run` produces a `hello.pdf` next to your binary —
A4 portrait, 25 mm uniform margins, sRGB output intent, bundled Noto
Sans font, byte-for-byte reproducible.

### What just happened

`Engine::builder()` returns an [`EngineBuilder`] (a `#[must_use]`
struct), `.build()` materialises an [`Engine`] with the default
[`RenderOptions`], and `.render(html, css)` runs the full pipeline:

```
HTML/CSS  →  DOM  →  cascade  →  box tree  →  layout  →  page assembly  →  PDF/X-4 bytes
```

The returned [`RenderResult`] carries two fields:

- `bytes: Vec<u8>` — the serialised PDF/X-4 document.
- `diagnostics: Vec<Diagnostic>` — any non-fatal warnings collected
  during the render (font fallbacks, unknown CSS properties, overflow,
  preflight findings — see [section 9](#9-debugging-with-diagnostic-codes)).

### Determinism — built in, not opt-in

Identical input produces byte-identical output, every time:

```rust
use otisk::Engine;

fn main() {
    let engine = Engine::builder().build().unwrap();
    let a = engine.render("<p>hi</p>", "").unwrap();
    let b = engine.render("<p>hi</p>", "").unwrap();
    assert_eq!(a.bytes, b.bytes);
}
```

This holds across native and WASM targets — the
[`tests/wasm_parity.rs`](../crates/otisk/tests/wasm_parity.rs)
harness asserts SHA-256 byte-identity across 52 corpus fixtures.

The pipeline avoids every non-deterministic source: dates come from a
configured epoch (default a fixed Unix timestamp, **not** the system
clock), file IDs are FNV-1a hashes of the title, and every stream is
compressed by one encoder at one pinned level, so the bytes are the
same on every target.

See [`docs/api-reference.md#determinism`](./api-reference.md) for the
full contract.

---

## 3. Reading `RenderOptions` field by field

[`RenderOptions`] holds every render-time knob the engine respects.
Most callers configure it through [`EngineBuilder`]; the struct is
`pub` so tests and tooling can inspect the resolved configuration.

This section walks the **builder methods** in roughly the order you
will reach for them. For the per-field reference (defaults, precedence
stack, edge cases), see
[`docs/api-reference.md#renderoptions`](./api-reference.md).

### Page geometry — size, orientation, margins

```rust
use otisk::{Engine, Margins, Orientation, PageSize};

fn main() {
    let engine = Engine::builder()
        .with_page_size(PageSize::Letter)
        .with_page_orientation(Orientation::Landscape)
        .with_margins(Margins::new(36.0, 36.0, 54.0, 36.0))
        .build()
        .unwrap();
    let result = engine.render("<p>letter, landscape</p>", "").unwrap();
    assert!(result.bytes.starts_with(b"%PDF-"));
}
```

[`PageSize`] is a `#[non_exhaustive]` enum covering the named ISO / US
sizes (`A3`, `A4`, `A5`, `Letter`, `Legal`, `Tabloid`) plus a
`Custom { width_pt, height_pt }` escape hatch. [`Margins`] takes
points; use [`Margins::uniform`], [`Margins::uniform_mm`], or
[`Margins::new`] (top, right, bottom, left) to construct it.

There's also a millimetre shortcut for uniform margins:

```rust
use otisk::Engine;

fn main() {
    let engine = Engine::builder().with_margins_mm(18.0).build().unwrap();
    let _ = engine.render("<p>18 mm margins</p>", "").unwrap();
}
```

**Precedence stack** (the same as [`docs/api-reference.md`](./api-reference.md)):

1. Explicit builder call — wins absolutely.
2. `@page { size / margin: … }` rule in the stylesheet.
3. Hard-coded default — A4 portrait, 25 mm uniform.

Once the builder pins a value, an `@page` rule **cannot** override it.
That's by design: explicit configuration always trumps document
hints.

### Locale — diagnostic message language

```rust
use otisk::{Engine, Locale};

fn main() {
    let engine = Engine::builder()
        .with_locale_typed(Locale::Cs)
        .build()
        .unwrap();
    let _ = engine.render("<p>ahoj</p>", "p { font-size: 12pt; }").unwrap();
}
```

v1 ships two bundles — English (default) and Czech. Use the typed
[`Locale`] enum (recommended) or the BCP-47 string form
([`EngineBuilder::with_locale`]); unknown tags fall back to English
without error.

The locale **only** affects diagnostic message text. Glyph shaping,
bidi direction, and hyphenation are driven by CSS properties
(`lang`, `direction`, `hyphenate-language`), independent of the
diagnostic locale.

### Resource limits — hard caps

```rust
use otisk::{Engine, ResourceLimits};

fn main() {
    let limits = ResourceLimits {
        max_pages: 10,
        max_render_seconds: 5,
        // Cap on a single decoded `data:` URL payload (inline base64 /
        // percent-encoded image, font, ICC profile, …).
        max_data_url_bytes: 8 * 1024 * 1024,
        ..Default::default()
    };
    let engine = Engine::builder()
        .with_resource_limits(limits)
        .build()
        .unwrap();
    let _ = engine.render("<p>bounded</p>", "").unwrap();
}
```

The defaults are 100 pages, 30 s wall-clock and 64 MiB per `data:` URL.
A host that renders documents of strangers should tighten them, and also
run the engine in a process with memory and time limits of its own: these
limits don't bound memory, and an SVG can run past the time limit.

Each limit acts differently. A document longer than `max_pages` is cut
at the limit and reports `OverflowTruncated` (only `max_pages: 0`
fails). Running past `max_render_seconds` returns
[`RenderError::ResourceLimit`] (non-recoverable). A `data:` URL that
decodes to more than `max_data_url_bytes` is left out, like any asset
that fails to load. The engine does not measure its own memory use, so
bound memory in the host (a container or cgroup limit);
`max_memory_bytes` is deprecated and has no effect. Soft warnings — the document **approached** but
did not exceed a cap — surface as a `Diagnostic` with code `W0006`.

---

## 4. Asset resolution — fonts, images, ICC

The engine performs **no automatic
network or filesystem access**. Every byte the renderer needs that
isn't inline in the input — `@font-face` sources, `<img>` `src`,
`background-image: url(...)`, `@color-profile` — flows through the
[`AssetResolver`] trait.

Without a resolver, every non-inline asset reference returns
[`FetchError::NotPermitted`]; the engine falls back to the bundled
default font and skips missing images.

### The `AssetResolver` trait

The trait is intentionally minimal:

```rust
pub trait AssetResolver: Send + Sync {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, FetchError>;
}
```

`Send + Sync` is required so an [`Engine`] can be shared across
threads — a typical SaaS host builds one engine at startup and renders
concurrently.

The signature is **synchronous** on purpose. Implementations needing
async I/O should either drive their runtime internally (`block_on`)
or pre-fetch every required URL before invoking the engine.

### Built-in resolvers

The engine ships three concrete implementations. Pick the one that
fits your deployment, or implement your own.

#### `InMemoryResolver` — the testing workhorse

```rust
use otisk::{Engine, InMemoryResolver};

fn main() {
    let mut resolver = InMemoryResolver::new();
    resolver.add("logo.png", include_bytes!("../assets/logo.png").to_vec());
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .unwrap();
    let _ = engine
        .render(
            r#"<img src="logo.png" alt="logo">"#,
            "img { width: 50mm; }",
        )
        .unwrap();
}
```

Ideal for tests, deterministic CI runs, and WASM hosts that pre-fetch
everything before invoking the engine. Unknown URLs return
[`FetchError::NotFound`].

(Tip: the integration test in `crates/otisk/tests/tutorial_examples.rs`
uses an `InMemoryResolver` keyed on a bundled font, so you can paste
this snippet's shape against your own assets without needing the
`include_bytes!` file on disk.)

#### `FilesystemResolver` — designer-supplied fonts off disk

```rust
use otisk::{Engine, FilesystemResolver};

fn main() {
    let resolver = FilesystemResolver::new("./assets");
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .unwrap();
    let _ = engine
        .render(
            "<p>hello</p>",
            r#"@font-face { font-family: 'Inter'; src: url('Inter.ttf'); }
               body { font-family: 'Inter'; font-size: 12pt; }"#,
        )
        .unwrap();
}
```

`FilesystemResolver` is rooted at a single directory and **refuses**
any URL with a `..` component or an absolute path
([`FetchError::NotPermitted`]). The sandbox check operates on the
**raw** URL components — the resolver never canonicalises through
symlinks, which would otherwise let an attacker escape the root by
planting a symlink inside it.

If `Inter.ttf` doesn't exist under `./assets/`, the `@font-face`
contributes no face and the bundled fallback is used; a `W0004`
`FontNotFound` diagnostic surfaces in `result.diagnostics`.

#### `AssetCache` — memoise repeat fetches

```rust
use otisk::{Engine, InMemoryResolver};

fn main() {
    let resolver = InMemoryResolver::new();
    let engine = Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .with_asset_cache(true)
        .build()
        .unwrap();
    let _ = engine.render("<p>cached</p>", "").unwrap();
}
```

`AssetCache` wraps the configured resolver and memoises fetches by URL.
Off by default; flip it on with [`EngineBuilder::with_asset_cache`]
when the document references the same URL many times (e.g. a logo
reused across selectors). The cache is **byte-transparent** — output
PDFs are byte-identical to the cache-off path, only the upstream
`fetch` count differs.

For finer control over cache capacity, construct the [`AssetCache`]
yourself and pass it through [`EngineBuilder::with_asset_resolver`].

### Writing your own resolver

Anything that implements [`AssetResolver`] composes cleanly. A
tenant-aware SaaS host might key URLs on a prefix:

```rust
use otisk::{AssetResolver, FetchError};

pub struct TenantResolver {
    tenant_id: String,
    base: std::collections::HashMap<String, Vec<u8>>,
}

impl AssetResolver for TenantResolver {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, FetchError> {
        let scoped = format!("{}/{url}", self.tenant_id);
        self.base.get(&scoped).cloned().ok_or(FetchError::NotFound)
    }
}
```

See [`docs/api-reference.md#assetresolver`](./api-reference.md) for the
full design discussion (sandbox contract, native-vs-WASM bridging,
typed-dispatch deferral rationale).

### Cross-renderer parity tip — bundle your own fonts

When you want the engine's output to line up with a browser-print
reference (Chrome `--print-to-pdf`, Firefox print-to-PDF, …) for
diffing or QA, **do not lean on the CSS generic keywords** (`serif`,
`sans-serif`, `monospace`). They resolve to different system faces on
each renderer — the engine falls back to bundled Noto Sans; Chrome on
macOS picks Helvetica; Chrome on Linux picks Liberation Sans — so the
text metrics will drift and the side-by-side diff will be noisy even
when the layout code is correct.

Instead, ship the font bytes alongside your document and reference them
via `@font-face`:

```css
@font-face {
  font-family: "Noto Sans";
  src: url("assets/NotoSans-Regular.ttf") format("truetype");
}
body { font-family: "Noto Sans", sans-serif; }
```

The engine resolves `assets/NotoSans-Regular.ttf` through its
[`AssetResolver`] (use [`FilesystemResolver`] rooted at the document
directory, or pre-load the bytes into an [`InMemoryResolver`]). Chrome
resolves the same relative URL via its `file://` loader. Both renderers
load **identical** font bytes, so the glyph metrics, kerning, and line
heights align. See `examples/_template/README.md` §"Bundled fonts" for
the canonical block the example gallery uses across all ten examples
(it declares Regular, Bold, the variable face, and the Arabic / CJK /
Hebrew fallback faces in one go).

---

## 5. CMYK output + output intent

PDF/X-4 requires every conformant document to declare an **output
intent** — the colour-rendering target the document was prepared for.
The engine ships three profiles behind the [`ColorProfile`] enum:

| Variant                  | Output intent                                       | Content-stream colour space |
|--------------------------|-----------------------------------------------------|-----------------------------|
| `ColorProfile::SrgbOnly` | sRGB IEC 61966-2.1 (default)                        | DeviceRGB                   |
| `ColorProfile::Fogra39`  | Coated FOGRA39 — European print CMYK reference      | DeviceCMYK                  |
| `ColorProfile::SwopV2`   | US Web Coated SWOP v2 substitute (CGATS001)         | DeviceCMYK                  |

### Switching to FOGRA39

```rust
use otisk::{ColorProfile, Engine};

fn main() {
    let engine = Engine::builder()
        .with_color_profile(ColorProfile::Fogra39)
        .build()
        .unwrap();
    let result = engine
        .render(
            r#"<p style="color: cmyk(0.2, 0.4, 0.6, 0.0)">cmyk text</p>"#,
            "",
        )
        .unwrap();
    assert!(result.bytes.starts_with(b"%PDF-"));
}
```

Selecting FOGRA39 flips the PDF emitter into DeviceCMYK mode:

1. The `/OutputIntent` dict declares the FOGRA39 profile by name.
2. Content-stream operators become `k` (non-stroking fill) and `K`
   (stroking) — **not** `rg` / `RG`.
3. The bundled FOGRA39 ICC profile is embedded as the
   `DestOutputProfile` stream.

CSS colour declarations are converted on emit. The author can choose:

```css
/* Profile-managed CMYK — round-trips through the engine's RGB↔CMYK
   transform. Use this when the value is conceptually a CMYK target. */
p.brand { color: cmyk(0.2, 0.4, 0.6, 0.0); }

/* Device CMYK — the four components flow through untouched, bit-exact.
   Use this when the press operator gave you exact ink percentages. */
p.spot  { color: device-cmyk(0.0, 1.0, 0.0, 0.0); }

/* RGB input under CMYK intent — converted to CMYK at emit time via
   the engine's naïve GCR transform. */
p.web   { color: rgb(255, 0, 0); }
```

Per [`docs/api-reference.md#outputintent--colorprofile`](./api-reference.md),
the conversion is **matrix-based**, not LUT-based — the WASM-parity
SHA-256 contract demands the same bytes on every target and
`lcms2-sys` does not link for `wasm32-unknown-unknown`. The trade-off:
a matrix transform is visually close to the LUT result on the bulk of
the gamut but cannot reproduce the spot-press blackpoint shaping a
full LCMS transform delivers. For most templated server-side use cases
(invoices, statements, brochures) the difference is invisible.

### SWOP v2

```rust
use otisk::{ColorProfile, Engine};

fn main() {
    let engine = Engine::builder()
        .with_color_profile(ColorProfile::SwopV2)
        .build()
        .unwrap();
    let _ = engine.render("<p>swop press</p>", "").unwrap();
}
```

Same shape; the bundled CGATS001 / SWOP v2 ICC profile is embedded as
`DestOutputProfile` instead.

The [`ColorProfile`] enum is `#[non_exhaustive]` — spot-colour
variants (`Separation`, `DeviceN`) ship in later phases without a
breaking change. See [`otisk::color::convert::ColorSpaceKind`] for
the current discriminator.

---

## 6. Preflight — PDF/X-4 self-checking

The engine ships an internal preflight pass (Issue 104) that
re-validates its own output against PDF/X-4 §6 rules: box containment,
output-intent presence, TrimBox on every page, forbidden annotation
subtypes, transparency-group colour spaces, image-XObject ColorSpace,
`/Trapped` value, XMP metadata presence.

The pass is **off by default** ([`PreflightLevel::None`]) because
running it costs ~1% of render time. Opt in with
[`EngineBuilder::with_preflight`]:

```rust
use otisk::{Engine, PreflightLevel};

fn main() {
    let engine = Engine::builder()
        .with_preflight(PreflightLevel::Warn)
        .build()
        .unwrap();
    let result = engine.render("<p>auditable</p>", "").unwrap();
    // Render always succeeds at `Warn`; failed rules (if any) arrive as
    // one `W0032 PreflightFindings` diagnostic in `result.diagnostics`.
    assert!(result.bytes.starts_with(b"%PDF-"));
}
```

### Three levels

| Variant                  | Behaviour                                                                              |
|--------------------------|----------------------------------------------------------------------------------------|
| `PreflightLevel::None`   | Pass does not run. PDF bytes are byte-identical to the pre-preflight baseline. Default. |
| `PreflightLevel::Warn`   | Pass runs; failed rules arrive as one `W0032` diagnostic. Render always succeeds.       |
| `PreflightLevel::Fail`   | Pass runs and returns [`RenderError::Preflight`] on any failed rule.                    |

### Inspecting the report

At `Fail` level a failed rule fails the render with
[`RenderError::Preflight`], whose payload is the full report as stable JSON
(CLI and IDE consumers parse it without pulling `serde_json`):

```rust
use otisk::{Engine, PreflightLevel, RenderError};

fn main() {
    let engine = Engine::builder()
        .with_preflight(PreflightLevel::Fail)
        .build()
        .unwrap();
    match engine.render("<p>audited</p>", "") {
        Ok(result) => println!("clean: {} PDF bytes", result.bytes.len()),
        Err(RenderError::Preflight(json)) => eprintln!("preflight failed: {json}"),
        Err(other) => eprintln!("render failed: {other}"),
    }
}
```

At `Warn` level the same findings arrive as the `W0032 PreflightFindings`
diagnostic, listing each failed rule's id and detail. At
`PreflightLevel::None` the pass is short-circuited. The pass is pure
observation at every level: it reads the bytes, never rewrites them.

See [`docs/acrobat-preflight-checklist.md`](./acrobat-preflight-checklist.md)
for the per-rule rationale and the Acrobat-side acceptance criteria.

For an external second opinion, the `verapdf` test gate (opt-in via
the `verapdf` Cargo feature) shells out to a veraPDF binary on `$PATH`
and asserts the failed-rules count for every fixture stays at or
below a committed baseline.

---

## 7. Error handling — fatal errors vs. diagnostics

otisk separates **fatal errors** ([`RenderError`]) from
**non-fatal diagnostics** ([`Diagnostic`]).

### `RenderError`

Returned from [`Engine::render`] when the render cannot finish. The
enum is `#[non_exhaustive]` — match with a `_` arm to stay
forward-compatible:

```rust
use otisk::{Engine, RenderError};

fn main() {
    let engine = Engine::builder().build().unwrap();
    match engine.render("<p>ok</p>", "") {
        Ok(result) => println!("PDF: {} bytes", result.bytes.len()),
        Err(RenderError::Parse(msg))         => eprintln!("parse: {msg}"),
        Err(RenderError::Layout(msg))        => eprintln!("layout: {msg}"),
        Err(RenderError::Font(msg))          => eprintln!("font: {msg}"),
        Err(RenderError::Pdf(msg))           => eprintln!("pdf: {msg}"),
        Err(RenderError::ResourceLimit(msg)) => eprintln!("limit: {msg}"),
        Err(RenderError::Preflight(json))    => eprintln!("preflight: {json}"),
        Err(other)                           => eprintln!("other: {other}"),
    }
}
```

Per [`docs/api-reference.md#renderror`](./api-reference.md):

| Variant                              | When it fires                                            |
|--------------------------------------|----------------------------------------------------------|
| `Parse(String)`                      | HTML/CSS parsing failed at the input gate.               |
| `Layout(String)`                     | Layout could not be resolved (iteration cap).            |
| `Font(String)`                       | Font loading or shaping failed.                          |
| `Pdf(String)`                        | PDF emit / serialisation failed.                         |
| `ResourceLimit(String)`              | A configured [`ResourceLimits`] cap was exceeded.        |
| `Preflight(String)` (Phase 6)        | Self-preflight at `Fail` level flagged at least one rule. The payload is the [`PreflightReport::to_json`] form. |

### `Diagnostic` — non-fatal

`RenderResult::diagnostics` carries every non-fatal warning. Each
[`Diagnostic`] has:

- `code: DiagCode` — stable enum identifier (e.g. `W0003`,
  `FontNotFound`).
- `severity: Severity` — `Error`, `Warning`, or `Info`.
- `surface: Surface` — `Parse`, `Cascade`, `Layout`, or `Emit`.
- `message: String` — already-localised text.
- `span: Option<SourceSpan>` — optional `(line, column)`.
- `help: Option<String>` — English-only pointer at the relevant
  spec section.

```rust
use otisk::{DiagCode, Engine, Severity};

fn main() {
    let engine = Engine::builder().build().unwrap();
    let result = engine
        .render(
            "<p>unknown property</p>",
            "p { totally-made-up-property: 1px; font-size: 12pt; }",
        )
        .unwrap();
    for diag in &result.diagnostics {
        println!(
            "[{:?}/{:?}] {}",
            diag.code, diag.severity, diag.message,
        );
    }
    // The unknown property surfaces as W0003 / UnknownProperty / Warning.
    assert!(result
        .diagnostics
        .iter()
        .any(|d| d.code == DiagCode::UnknownProperty
            && d.severity == Severity::Warning));
}
```

### Per-code rate limit

To keep `diagnostics` bounded against hostile input, the engine caps
each `DiagCode` at [`otisk::diag::PER_CODE_DIAGNOSTIC_CAP`]
occurrences per render. Beyond the cap, additional triggers are
silently dropped. The cap is documented and chosen high enough that
legitimate input never bumps into it.

---

## 8. Multi-page layout + `@page` rules

For multi-page output, let the document drive size + margins via CSS
[`@page`](https://www.w3.org/TR/css-page-3/) rules. **Do not** call
the builder's `.with_page_size` / `.with_margins` setters — they
**pin** the geometry and an `@page` rule cannot override the pin.

```rust
use otisk::Engine;

fn main() {
    let html = r#"
        <h1>Chapter 1</h1>
        <p>First page body.</p>
        <p style="page-break-before: always;">Second page body.</p>
        <p style="page-break-before: always;">Third page body.</p>
    "#;
    let css = r#"
        @page {
            size: A4 portrait;
            margin: 25mm 20mm;
        }
        h1 { font-size: 24pt; }
        p  { font-size: 12pt; }
    "#;
    let engine = Engine::builder().build().unwrap();
    let result = engine.render(html, css).unwrap();
    assert!(result.bytes.starts_with(b"%PDF-"));
    // Three explicit page breaks → at least three pages in the output.
}
```

### Page-break controls

CSS-side: `page-break-before`, `page-break-after`, `page-break-inside`
(and their CSS-Fragmentation-3 successors `break-before`,
`break-after`, `break-inside`). Use `page-break-before: always` to
force a new page, `page-break-inside: avoid` to keep a box together.

### Resource-limit reminder

The default `max_pages` cap is **100**. For longer documents bump it
explicitly via [`ResourceLimits`] (section 3) — the cap is hard, not
advisory, and breaching it returns [`RenderError::ResourceLimit`].

### `@page` margin boxes

CSS [`@page` margin
boxes](https://www.w3.org/TR/css-page-3/#margin-boxes) (`@top-left`,
`@bottom-center`, `@top-right-corner`, etc.) are wired through the
engine's page-margin-box assembler. Counters work too:

```css
@page {
    margin: 25mm;
    @bottom-center {
        content: "Page " counter(page) " of " counter(pages);
    }
}
```

The full set of supported `@page` features is the CSS Paged Media 3
surface enumerated in the engine's `page::at_page` module rustdoc.

---

## 9. Debugging with diagnostic codes

Every diagnostic the engine emits is in
[`docs/diagnostic-codes.md`](./diagnostic-codes.md). The catalogue is
**stable** — once a code (`W0001` … `E0005` … `W00xx`) ships in a
tagged release, the slot is frozen for the life of the library.

### Reading diagnostics by severity

```rust
use otisk::{Engine, Severity};

fn main() {
    let engine = Engine::builder().build().unwrap();
    let result = engine
        .render(
            r#"<p>missing image: <img src="not-registered.png"></p>"#,
            "p { font-size: 12pt; }",
        )
        .unwrap();
    let errors:   usize = result.diagnostics.iter().filter(|d| d.severity == Severity::Error).count();
    let warnings: usize = result.diagnostics.iter().filter(|d| d.severity == Severity::Warning).count();
    let infos:    usize = result.diagnostics.iter().filter(|d| d.severity == Severity::Info).count();
    println!("errors={errors} warnings={warnings} infos={infos}");
    assert!(result.bytes.starts_with(b"%PDF-"));
}
```

### Surfacing diagnostics from a CLI

When wiring diagnostics into a CLI's output, key on the **numeric
code** (stable) rather than the message text (translated). The numeric
form is available via [`DiagCode::code`]:

```rust
use otisk::{DiagCode, Engine};

fn main() {
    let engine = Engine::builder().build().unwrap();
    let result = engine
        .render(
            "<p>weird</p>",
            "p { totally-made-up-property: 1px; font-size: 12pt; }",
        )
        .unwrap();
    for diag in &result.diagnostics {
        println!(
            "{} [{:?}] {}: {}",
            diag.code,
            diag.severity,
            diag.code.fluent_id(),
            diag.message,
        );
    }
    // `UnknownProperty` is W0003; sanity-check it's surfaced.
    assert!(result.diagnostics.iter().any(|d| d.code == DiagCode::UnknownProperty));
}
```

### When to escalate

Diagnostics are non-fatal by design — the render still succeeded.
Escalate to a hard error in **your** code when you want strict mode
(e.g. CI gating documents before they go to press):

```rust
use otisk::{Engine, Severity};

fn render_strict(html: &str, css: &str) -> Result<Vec<u8>, String> {
    let engine = Engine::builder().build().map_err(|e| e.to_string())?;
    let result = engine.render(html, css).map_err(|e| e.to_string())?;
    if result
        .diagnostics
        .iter()
        .any(|d| matches!(d.severity, Severity::Error | Severity::Warning))
    {
        return Err(format!(
            "strict mode: {} non-info diagnostics",
            result.diagnostics.len(),
        ));
    }
    Ok(result.bytes)
}

fn main() {
    let _ = render_strict("<p>ok</p>", "p { font-size: 12pt; }").unwrap();
}
```

For PDF/X-4 conformance specifically, prefer
[`PreflightLevel::Fail`] (section 6) — that escalates **only** on
PDF/X-4 §6 rule violations, not on every cascade warning.

---

## 10. The WASM bridge — running the engine in a browser

The companion `otisk-wasm` crate wraps the same engine pipeline
behind a `wasm-bindgen` surface. The build recipe lives at
[`crates/otisk-wasm/README.md`](../crates/otisk-wasm/README.md);
the resulting `cdylib` produces a JS-callable `render_pdf` function.

Note this is the **default** build. The published `@otisk/preview` npm
package has no `render_pdf` (Issue 483). Its PDF export is
`render_document_pdf(html, css, marginMm, resolver?)`, which always
renders sRGB and always claims PDF/A-2b: a document for screen, email
and archive, never a print master (Issue 489). Build the crate yourself,
as below, when you want `render_pdf` with a CMYK output intent; for
print, use `otisk-server` or the `otisk` CLI.

### `render_pdf` signature (JS side)

```ts
function render_pdf(
  html: string,
  css: string,
  marginMm: number,
  resolver?: { fetch: (url: string) => Uint8Array },
  colorProfile?: "srgb" | "fogra39" | "swop_v2",
): Uint8Array;
```

The third argument is the uniform-margin shorthand in millimetres.
The fourth and fifth are **optional** — passing `null` /
`undefined` / omitting them gives the resolver-less, sRGB-default
baseline.

### Bridging an asset resolver from JS

The JS-side `resolver` must expose a **synchronous**
`fetch(url) -> Uint8Array`. Async fetching is up to the host: pre-fetch
every URL the document references on the JS side, then serve the
cached bytes synchronously from within the `fetch` callback.

```js
import init, { render_pdf } from "./pkg/otisk_wasm.js";

await init();

const assets = new Map();
assets.set("logo.png", new Uint8Array(await (await fetch("logo.png")).arrayBuffer()));
assets.set("Inter.ttf", new Uint8Array(await (await fetch("Inter.ttf")).arrayBuffer()));

const resolver = {
    fetch: (url) => {
        const bytes = assets.get(url);
        if (!bytes) throw new Error(`unresolved: ${url}`);
        return bytes;
    },
};

const pdfBytes = render_pdf(
    "<p>hello from the browser</p>",
    "p { font-size: 12pt; }",
    18,            // uniform margin in mm
    resolver,
    "fogra39",     // CMYK output intent
);

// Hand the bytes to a Blob → object URL, or POST to the server, etc.
const blob = new Blob([pdfBytes], { type: "application/pdf" });
```

### Native ↔ WASM parity

The 52-fixture parity harness
[`tests/wasm_parity.rs`](../crates/otisk/tests/wasm_parity.rs)
asserts SHA-256 byte-identity across both targets. This is the
load-bearing test that any change to the pipeline must not break,
and the reason `compressed-objstm` and per-render-time-clock paths
are gated behind explicit feature flags.

### See it running

A static browser console lives at
[`examples/web-ui/`](../examples/web-ui/). You edit HTML and CSS,
press "Render in browser" and download the PDF `render_pdf` makes of them;
the preview beside them is the browser's own layout, not otisk's. Build the bundle and serve
the folder:

```sh
wasm-pack build crates/otisk-wasm --target web --out-dir ../../examples/web-ui/pkg --release
python3 -m http.server 4173 --bind 127.0.0.1 --directory examples/web-ui
# open http://127.0.0.1:4173
```

The demo's [README](../examples/web-ui/README.md) says what on the page
comes from otisk. For otisk's own pages on a `<canvas>`, use
[`@otisk/preview`](../crates/otisk-wasm/npm/README.md).

---

## Next steps

You now know the canonical workflow:

1. **Install** — git dependency, MSRV 1.88, pure Rust.
2. **Render** — `Engine::builder().build()?.render(html, css)?`.
3. **Configure** — page geometry, locale, resource limits via the
   builder; document-level details via CSS `@page`.
4. **Resolve assets** — inject an `AssetResolver` for fonts, images,
   ICC profiles.
5. **Pick a color intent** — `ColorProfile::Fogra39` /
   `ColorProfile::SwopV2` for press, `SrgbOnly` for screen.
6. **Preflight** — opt in to `PreflightLevel::Warn` or `Fail` for
   strict-mode CI.
7. **Handle errors** — match on `RenderError`, walk
   `result.diagnostics` for non-fatal warnings.
8. **Multi-page** — let CSS `@page` drive geometry; remember the
   100-page default cap.
9. **Debug** — read [`docs/diagnostic-codes.md`](./diagnostic-codes.md);
   key on `DiagCode::code()` not on message text.
10. **WASM** — `render_pdf(html, css, marginMm, resolver?, profile?)`
    on the JS side; native ↔ WASM byte-identity holds across 52
    fixtures.

### Where to go next

- **Reference docs** — [`docs/api-reference.md`](./api-reference.md)
  is the canonical narrative reference for every field and method.
- **Diagnostic catalogue** — [`docs/diagnostic-codes.md`](./diagnostic-codes.md)
  for the full `W0001` … `W0030` table.
- **PDF/X-4 conformance** — [`docs/acrobat-preflight-checklist.md`](./acrobat-preflight-checklist.md)
  walks the Acrobat-side acceptance criteria.
- **Versioning policy** — [`docs/versioning.md`](./versioning.md).
- **Upgrade guidance** — [`docs/migration.md`](./migration.md).
- **WASM demo** — [`examples/web-ui/`](../examples/web-ui/) is the
  browser console; its
  [README](../examples/web-ui/README.md) says how to build and run it.
- **Visual regression workflow** —
  `xtask/compare-fixture.sh <fixture-name>` opens a side-by-side
  diff between the engine's render, Chrome, and (optionally)
  WeasyPrint. The canonical visual oracle for authoring new fixtures
  or chasing rendering regressions.

[`Engine`]: ../crates/otisk/src/lib.rs
[`Engine::builder`]: ../crates/otisk/src/lib.rs
[`Engine::render`]: ../crates/otisk/src/lib.rs
[`EngineBuilder`]: ../crates/otisk/src/lib.rs
[`EngineBuilder::with_locale`]: ../crates/otisk/src/lib.rs
[`EngineBuilder::with_asset_cache`]: ../crates/otisk/src/lib.rs
[`EngineBuilder::with_asset_resolver`]: ../crates/otisk/src/lib.rs
[`EngineBuilder::with_preflight`]: ../crates/otisk/src/lib.rs
[`RenderResult`]: ../crates/otisk/src/lib.rs
[`RenderOptions`]: ../crates/otisk-options/src/options.rs
[`ResourceLimits`]: ../crates/otisk-options/src/options.rs
[`ColorProfile`]: ../crates/otisk-options/src/options.rs
[`PageSize`]: ../crates/otisk-geom/src/lib.rs
[`Margins`]: ../crates/otisk-geom/src/lib.rs
[`Margins::uniform`]: ../crates/otisk-geom/src/lib.rs
[`Margins::uniform_mm`]: ../crates/otisk-geom/src/lib.rs
[`Margins::new`]: ../crates/otisk-geom/src/lib.rs
[`PreflightLevel`]: ../crates/otisk-pdf/src/pdf/preflight.rs
[`PreflightLevel::None`]: ../crates/otisk-pdf/src/pdf/preflight.rs
[`PreflightReport`]: ../crates/otisk-pdf/src/pdf/preflight.rs
[`PreflightReport::to_json`]: ../crates/otisk-pdf/src/pdf/preflight.rs
[`AssetResolver`]: ../crates/otisk-asset/src/lib.rs
[`InMemoryResolver`]: ../crates/otisk-asset/src/lib.rs
[`FilesystemResolver`]: ../crates/otisk-asset/src/lib.rs
[`AssetCache`]: ../crates/otisk-asset/src/cache.rs
[`FetchError`]: ../crates/otisk-asset/src/lib.rs
[`FetchError::NotFound`]: ../crates/otisk-asset/src/lib.rs
[`FetchError::NotPermitted`]: ../crates/otisk-asset/src/lib.rs
[`RenderError`]: ../crates/otisk-options/src/error.rs
[`RenderError::ResourceLimit`]: ../crates/otisk-options/src/error.rs
[`RenderError::Preflight`]: ../crates/otisk-options/src/error.rs
[`Diagnostic`]: ../crates/otisk-diag/src/lib.rs
[`DiagCode`]: ../crates/otisk-diag/src/code.rs
[`DiagCode::code`]: ../crates/otisk-diag/src/code.rs
[`Locale`]: ../crates/otisk-diag/src/i18n.rs
[`otisk::diag::PER_CODE_DIAGNOSTIC_CAP`]: ../crates/otisk-diag/src/lib.rs
[`otisk::color::convert::ColorSpaceKind`]: ../crates/otisk-color/src/convert.rs

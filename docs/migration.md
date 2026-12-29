# Migration guide

This document is the consolidated upgrade path for callers moving
from a pre-1.0 build of `otisk` (the `engine` and `otisk-wasm`
crates) to the v1.0 release. Each section names the change, the
release that introduced it, the failing-code symptom, and the fix.

Companion documents:

- [`docs/versioning.md`](./versioning.md) — the policy that decides
  *when* a change is breaking and *how* it is signalled.
- [`CHANGELOG.md`](../CHANGELOG.md) — the chronological list of
  every release.
- [`docs/api-reference.md`](./api-reference.md) — long-form walk
  through the post-v1.0 public surface.
- [`crates/otisk/tests/public_api.snapshot`](../crates/otisk/tests/public_api.snapshot)
  — the committed list of every public symbol; the diff against
  any prior snapshot is the definitive list of surface changes.

---

## 0. Before you start

Pin the version line you are migrating *from* and *to* in your
`Cargo.toml`:

```toml
[dependencies]
# Pre-1.0 — any 0.x build, including the 0.99.0 pre-1.0 marker.
engine = { git = "…", tag = "v0.99.0" }
```

then bump to:

```toml
[dependencies]
engine = { git = "…", tag = "v1.0.0" }
```

(The crates are not on crates.io. This repository has the tags from
v3.7.0 on; earlier versions were released from a private one.)

`cargo build` will surface every breaking change as a compile
error or deprecation warning. Walk the errors with this document
open and apply each fix in turn. The post-migration build MUST
pass `cargo build --workspace --all-targets --locked` and
`cargo test --workspace --all-features --locked`; if it does
not, see the troubleshooting section at the bottom.

---

## 1. Pre-1.0 to v1.0 — the v1.0 surface stability anchors

v1.0 freezes the public surface against the snapshot enumerated in
`crates/otisk/tests/public_api.snapshot`. The fourteen
**anchor symbols** pinned by the
`public_api_snapshot_contains_v1_anchor_symbols` test (Issue 142)
are the surface every downstream consumer should construct their
integration against. They are guaranteed to keep their identity
and signature across the v1.x line:

| Anchor symbol | Crate | Role |
|---|---|---|
| `otisk::Engine` | `engine` | Top-level builder consumer. |
| `otisk::EngineBuilder` | `engine` | Type-state builder that constructs an `Engine`. |
| `otisk::RenderResult` | `engine` | Result type for `Engine::render` — carries `bytes: Vec<u8>` + `diagnostics: Vec<Diagnostic>`. |
| `otisk::error::RenderError` | `engine` | Top-level error type. |
| `otisk::options::RenderOptions` | `engine` | Render-time knobs (locale, color profile, resource limits, page geometry, preflight level, `compress_objstm`). |
| `otisk::options::ResourceLimits` | `engine` | Hard caps to keep the engine safe under untrusted input. |
| `otisk::options::ColorProfile` | `engine` | Output Intent + ICC selector (`Srgb` / `Fogra39` / `SwopV2`). |
| `otisk::asset::AssetResolver` | `engine` | Trait JS / FS / network hosts implement to supply `@font-face`, `<img>`, and `background-image: url(...)` assets. |
| `otisk::diag::Diagnostic` | `engine` | Single diagnostic record. |
| `otisk::diag::code::DiagCode` | `engine` | The exhaustive enum of diagnostic codes (e.g. `E0042 FontNotFound`). |
| `otisk::diag::i18n::Locale` | `engine` | Typed locale for diagnostic translation. v1 ships `En` + `Cs`. |
| `otisk::page::geometry::Margins` | `engine` | Per-edge margin struct. |
| `otisk::page::geometry::PageSize` | `engine` | Page-size enum (named sizes + `Custom { width, height }`). |
| `otisk_wasm::render_pdf` | `otisk-wasm` | The single JS-facing WASM entry point. |

If your code uses only the anchor surface, your upgrade to v1.0 is
likely a no-op — the snapshot test exists precisely to make that
the default outcome.

The full surface is broader (1,812 symbols at the time of writing
— see the snapshot file for the exhaustive list); the anchor set
is the catastrophic-regression catch, not the entire contract.
Everything that is `pub` from `otisk::` or `otisk_wasm::` and
not marked `#[doc(hidden)]` is part of the contract.

---

## 2. Breaking changes between pre-1.0 and v1.0

Phases 0 through 6 of development are all "pre-1.0" — the bulk of
surface churn happened during the 0.x → 0.99 → 1.0 trajectory.
This section calls out the specific renames a caller upgrading
from a snapshot taken anywhere in the 0.x line will hit on the way
to v1.0.

### 2.1 `RenderOptions::locale: String → Locale`

**Introduced by:** Issue 141 (Phase 6 — i18n bundles refresh),
commit `e7d228c`.

**Symptom before fix:**

```rust
let opts = RenderOptions::default();
opts.locale = "cs".to_string(); // ← compile error in v1.0
```

```text
error[E0308]: mismatched types
  --> src/main.rs:LL:CC
   |
LL |     opts.locale = "cs".to_string();
   |                   ^^^^^^^^^^^^^^^^ expected `Locale`, found `String`
```

**Why the change:** the pre-Issue-141 `locale: String` field
allowed callers to set a BCP-47 tag the engine had no fluent
bundle for (e.g. `"de"` — German bundles do not ship in v1).
The engine would silently fall back to English, which made
locale typos invisible. The typed `Locale` enum makes the
"this is a locale the engine ships" check a compile-time
constraint, and reserves the looser BCP-47 string path for
the `EngineBuilder::with_locale(&str)` setter where unknown
tags are documented to fall back to `Locale::En`.

**Fix:**

```rust
use otisk::diag::Locale;

let mut opts = RenderOptions::default();
opts.locale = Locale::Cs;
```

or, equivalently, via the builder (which accepts a BCP-47 string
and does the lookup):

```rust
let engine = Engine::builder()
    .with_locale("cs")
    .build()?;
```

The builder path is preferred for application code that takes a
user-supplied locale tag (the lookup centralises the unknown-tag
fallback in one place).

**WASM callers:** the `render_pdf` JS signature was never
locale-aware in any 0.x release (locale was a builder-only knob
that the WASM shim did not surface), so there is no JS-side
migration. The `Locale::from_bcp47` helper has the same fallback
semantics if you ever do plumb a locale through `otisk-wasm`.

### 2.2 No other renames between 0.99.0 and v1.0

The Issue 142 audit (Phase 6) explicitly froze the
`otisk::Engine` / `EngineBuilder` / `RenderResult` / `RenderError`
/ `RenderOptions` / `ResourceLimits` / `ColorProfile` /
`AssetResolver` / `Diagnostic` / `DiagCode` / `Locale` / `Margins`
/ `PageSize` / `render_pdf` surface for the v1.0 promotion. No
further rename ships in the 0.99 → 1.0 step; the bump is a contract
assertion, not a feature release. See the v1.0 CHANGELOG entry.

---

## 3. Behavioural changes worth knowing

These do not break callers (no compile error) but can change
rendered output. The visual-regression corpus
(`crates/otisk/tests/visual_regression.rs`, 51 fixtures) is the
backstop — a CHANGELOG entry exists for every fixture-affecting
diff.

- **Phase 5 — CMYK carrier widening** (Issues 96–99). Output for
  `color:`, `background-color`, `border-color`, and `box-shadow`
  preserves a CMYK or named-profile colour through the cascade
  without an sRGB collapse. Pre-Phase-5 output silently dropped
  the typed CMYK to sRGB at multiple seams; if your reference
  PDFs were rendered before Phase 5, expect colour delta when you
  rebuild against v1.0. The fix is to regenerate the reference
  renders.
- **Phase 5 — PDF/X-4 strict compliance** (Issues 100, 102–105,
  107). The emitted PDF now declares `/Trapped /False`,
  `/ArtBox`, the NChannel `/Colorants` dictionary for
  registration spot colour, and the DeviceCMYK transparency-group
  blend space when the Output Intent is CMYK. Existing PDFs that
  passed a less-strict preflight will continue to pass; the
  veraPDF baseline tightens from 9/109 to 5/109 (the floor —
  Issue 107 proves the remaining five are irreducible PDF/A-4
  vs PDF/X-4 contradictions).
- **Phase 6 — Issue 118 `compress_objstm`**. The new
  `RenderOptions.compress_objstm: bool` field defaults to `false`
  so the WASM-parity baseline does not move. Set it to `true`
  for 20–40% smaller files (via lopdf `/ObjStm` +
  `/Type /XRef` post-process); the rendered output is
  semantically identical.
- **Phase 6 — Issue 128–131 writing-mode rotation**. The
  `writing-mode` property surface (Issue 111) was property-only
  through Phase 5; Phase 6 (Issues 128–131) ships the PDF emit-
  side rotation transform, per-element rotation,
  `sideways-rl` / `sideways-lr` keywords, and CJK upright
  punctuation in vertical text. Documents that previously
  rendered as if `writing-mode` were `horizontal-tb` will now
  rotate; this is the intended behaviour.
- **Phase 6 — Issue 132–133 `color-mix()` interpolation spaces**.
  `color-mix(in display-p3, …)`, `… in oklch`, `… in oklab`, and
  `… in xyz` now interpolate in their named space rather than
  falling back to sRGB. `color-mix(in cmyk, …, …)` continues to
  interpolate in CMYK (Issue 99).

---

## 4. Migration checklist

A condensed step-by-step for upgrading a downstream consumer from
any 0.x build to v1.0:

1. **Update the dependency** to `engine = "1.0"` in `Cargo.toml`.
2. **Run `cargo build`**. Read the compile errors top-down — the
   first non-trivial error is almost always §2.1's `Locale` change
   if your code touches `RenderOptions::locale`.
3. **Replace `opts.locale = "<tag>".to_string()` with `opts.locale = Locale::<…>`**
   or switch to the `EngineBuilder::with_locale("<tag>")` setter.
4. **Re-run `cargo test`**. If you have golden-file tests against
   rendered PDFs, expect colour deltas where your fixtures
   exercise CMYK paths (§3). Regenerate the goldens; the new
   colour values are correct.
5. **Re-run any preflight pipeline** (veraPDF, Acrobat Pro,
   pdfaPilot). Output should pass strictly more rules than before;
   if a rule that was previously green is now red, file an issue
   — it's a regression we want to catch.
6. **Update WASM consumers**: the `render_pdf(html, css,
   margin_mm, assets?, output_intent?)` signature is unchanged
   from `0.99.0`. If you were on `0.98.x` or earlier, see Issues
   115 + 116 — the `assets` and `output_intent` parameters became
   optional fourth and fifth arguments; calls passing only the
   first three continue to work.
7. **Pin to `=1.0.0`** initially if you want explicit upgrade
   control, then relax to `^1.0` once you have CI green against
   the new release.

---

## 5. Troubleshooting

### 5.1 `error[E0277]: the trait bound 'AssetResolver' is not satisfied`

You implemented `AssetResolver` for your own type but the trait
signature changed. The Phase 6 surface freeze (Issue 142) makes
this signature part of the v1.0 contract. Re-read the trait
definition in `crates/otisk/src/asset.rs`; the canonical
implementation example is in `crates/otisk/tests/fixtures/`.

### 5.2 Rendered PDF differs from the pre-1.0 output

Expected if your fixtures exercise CMYK colours, the `@page`
descriptor stack, `writing-mode`, `color-mix()`, or floats
inside multi-column. See §3 above for the catalogue. Regenerate
the fixtures and compare against the visual-regression corpus to
confirm the new output matches an upstream reference render
(Chrome or WeasyPrint, depending on the fixture).

### 5.3 `unknown feature: …` from `cargo`

The feature flag's name or stability level changed. See
[`docs/versioning.md`](./versioning.md) §5 for the v1.0 catalogue.
Experimental flags are the ones that can rename across releases;
stable flags are guaranteed by SemVer and any rename is a
breaking change (= major bump) called out in the CHANGELOG.

### 5.4 Diagnostic messages changed wording

The `DiagCode` enum (e.g. `E0042 FontNotFound`) is the stable
identifier; the human-readable string in any locale is not part
of the contract (see [`docs/versioning.md`](./versioning.md) §1.2).
If your code keys off the message text, switch to the code.

---

## 6. Future migrations

When v1.x ships a breaking change, this document grows a new
section (§7, §8, …) following the same shape: rename, symptom,
why, fix. The CHANGELOG entry for the major release indexes into
the relevant section by anchor; the snapshot diff is the canonical
machine-readable view of the change set.

---

## 7. v1.0 → v1.1 — SVG support (2026-05-24)

v1.1 is a **purely additive** release. No symbols renamed, no
behavioural changes for non-SVG content, no breaking API changes.
The crate version bump `1.0.0 → 1.1.0` is a SemVer 2.0.0 minor
bump.

The migration story is therefore short: existing v1.0 code keeps
compiling and rendering byte-identical output. The change set is
new HTML/CSS surface coverage (SVG) and new diagnostic codes.

### 7.1 Codec whitelist widening (the only behaviour change)

In v1.0, the engine rejected SVG bytes at the asset-resolver
boundary with `E0011 ImageLoadFailed` (the umbrella code for any
codec the engine could not decode). In v1.1, SVG bytes are
**accepted** and routed through the vendored `svg2pdf` Form
XObject emit path (see `docs/api-reference.md` `## Supported formats`).

If your code keys off `E0011` as the signal that "the asset was
SVG and we need to fall back", you now need to update the fallback
condition. The diagnostic surface changes as follows:

| v1.0 (rejected) | v1.1 (accepted) |
|---|---|
| `E0011 ImageLoadFailed` for `<img src="*.svg">` | Silent success (SVG renders as a Form XObject); `W0022 SvgCmykColorDropped` if the SVG referenced `device-cmyk()` / `color(...)` colours (info, not failure) |
| `E0011` for `background-image: url(*.svg)` | Silent success |
| `E0011` for `content: url(*.svg)` (or text-fallback per old 108.A) | Silent success — Form XObject emit at the pseudo-element position |
| Parse-time DOM rejection for `<svg>` in HTML (`<svg>` was preserved in the DOM but not rendered) | Inline `<svg>` renders as a replaced inline-block via Issue 256's `Box::Svg` variant |
| New code: SVG parse-failure | `E0020 SvgParseError` (hard failure; image dropped — the closest v1.1 analogue to v1.0's `E0011` for SVG) |
| New code: SVG font-resolve degraded | `E0021 SvgFontLoadError` (warning; SVG `<text>` renders with notdef glyphs) |

**If your application has code along the lines of:**

```rust
let result = engine.render(&html, &css, &options);
if result.diagnostics.iter().any(|d| d.code == DiagCode::ImageLoadFailed
    && d.message.contains(".svg"))
{
    // fall back to rasterising the SVG with an external tool
    fall_back_to_external_svg_renderer(&html);
}
```

**update to:**

```rust
let result = engine.render(&html, &css, &options);
if result.diagnostics.iter().any(|d| d.code == DiagCode::SvgParseError) {
    // The SVG payload itself failed to parse via usvg — fall back
    // is the same as v1.0.
    fall_back_to_external_svg_renderer(&html);
}
// E0011 still fires for TIFF / WebP / AVIF / BMP / GIF — those
// codecs remain unsupported in v1.1.
```

### 7.2 New diagnostic codes (`DiagCode` enum widened)

`DiagCode` grows three variants in v1.1:

- `E0020 SvgParseError` (Severity: Error)
- `E0021 SvgFontLoadError` (Severity: Warning)
- `W0022 SvgCmykColorDropped` (Severity: Info)

This **is** a change to the v1.0 `public_api.snapshot` — the snapshot
gets regenerated as part of the v1.1 ship. The change is
**additive** (new variants on an existing enum); per `docs/versioning.md`'s
SemVer policy, adding variants to a non-`#[non_exhaustive]` enum is
strictly speaking a SemVer-major event. **However**, `DiagCode` is
declared `#[non_exhaustive]` (see `crates/otisk/src/diag/code.rs`)
exactly so future Phase-N work can add variants without breaking
downstream matchers. v1.1 is therefore a clean minor bump.

If you have a `match` over `DiagCode` without a `_ => …` arm,
upgrading from v1.0 to v1.1 will fail to compile with a
`non-exhaustive patterns` error. Add the three new arms or a
catch-all wildcard; we recommend the catch-all because future
Phase-N work will continue to add variants.

### 7.3 No other renames or signature changes between 1.0.0 and 1.1.0

The `Engine`, `EngineBuilder`, `RenderOptions`, `ResourceLimits`,
`AssetResolver`, `RenderResult`, `RenderError`, and
`otisk_wasm::render_pdf` public surfaces are byte-identical between
v1.0 and v1.1 at the signature level. The only addition is the new
`DiagCode` variants documented above plus the (private) SVG carrier
types (`DocumentImage::Svg`, `SvgDocument`, `SvgViewport`) inside
the engine.

### 7.4 Migration checklist

1. Bump the `engine` / `otisk-wasm` dependency line in your
   `Cargo.toml` from `1.0.0` (or `1.0`) to `1.1.0` (or `1.1`).
2. Re-run `cargo update` to pick up the new resolver.
3. If your code matches on `DiagCode` without a wildcard arm, add
   the three new arms (`E0020`, `E0021`, `W0022`) or a `_ => …`
   catch-all.
4. If your code keys off `E0011 ImageLoadFailed` as a signal that
   the asset was SVG and you need to fall back — update the
   condition per §7.1 above (the new code is `E0020`).
5. (Optional) Author SVG content and confirm it now renders via
   `<img src="*.svg">` / `background-image: url(*.svg)` /
   `content: url(*.svg)` / inline `<svg>`.
6. Note the Known Limitations from `docs/api-reference.md`
   `## Known limitations` → `### Phase 8 — SVG support`:
   CMYK in SVG drops to RGB (output-intent ICC still produces
   CMYK on-press); font dedup across HTML+SVG double-embeds; the
   svg2pdf upstream open issues (gradient `spreadMethod`,
   `<line>` `fill`, `text-shadow`, mask inconsistencies); the
   `embed_text:true` cross-runtime non-determinism caveat (the
   default engine path avoids it). **Since v1.1 all of these but
   the svg2pdf upstream issues have closed** — see the note under
   §7.5 below.

### 7.5 Troubleshooting

> **Note (2026-09-09, GH #48).** This section describes v1.1 as
> released. On a build newer than v1.1, §7.5.2 and §7.5.3 no longer
> apply: the HTML cascade threads into SVG `<text>` (Issue 261,
> DEVIATIONS 258.E) and `device-cmyk()` / `color(--name …)` /
> `spot-color()` are recovered rather than dropped (Issue 262,
> DEVIATIONS 258.A). Their workarounds are unnecessary there. Of the
> Phase 8 SVG deferrals only the svg2pdf upstream bugs (258.C) are
> still carried; `docs/api-reference.md` `## Known limitations` is the
> current authority.

#### 7.5.1 `non-exhaustive patterns` on `DiagCode` match

Add a `_ => …` catch-all arm or list `E0020 SvgParseError`,
`E0021 SvgFontLoadError`, and `W0022 SvgCmykColorDropped` explicitly.
We recommend the catch-all because Phase 9+ will continue to add
variants.

#### 7.5.2 SVG renders with wrong text glyphs

The bundled `Noto Sans Regular` covers Latin + Cyrillic + Greek
basics. Phase 8 ships `FontCache::to_fontdb` projection from the
engine's `FontRegistry` only; the HTML cascade does NOT thread
into SVG `<text>` resolution. Workarounds: use the SVG's own
`font-family` attribute pointing to a face the engine has
registered, or render the SVG text outside the SVG by overlaying
HTML text elements. Tracked as DEVIATIONS 258.E (Phase 9
follow-up).

#### 7.5.3 SVG renders with wrong colours (CMYK author intent)

usvg coerces `device-cmyk()` and `color(...)` to sRGB at parse
time. The engine surfaces the carrier-widening event via
`W0022 SvgCmykColorDropped`. The output-intent ICC pipeline
still produces a CMYK on-press render via the RGB → CMYK
conversion at the PDF layer; the result is CMYK-correct for
95 %+ of real-world print SVG even though the SVG-internal CMYK
is dropped. Tracked as DEVIATIONS 258.A.

#### 7.5.4 PDF byte output differs from v1.0 on the same input

If the input contains no SVG, the v1.1 output should be
byte-identical to v1.0 — the engine's non-SVG codepaths are
unchanged. If you observe drift on a pure HTML/CSS payload, file
an issue: it likely indicates an unintended side effect of the
Phase 8 changes (Issue 251's Rust 1.93 clippy modernization +
`public_api.snapshot` regen was the only non-SVG-touching commit;
the wasm_parity 9-fixture baseline held across every Phase 8 PR,
so any drift surfaces immediately).

If the input contains SVG, the output is now a Form XObject where
v1.0 emitted nothing or a placeholder. That's the expected v1.1
behaviour; the previous output was the codec-rejection failure
mode documented in §7.1 above.

---

## 8. v2.3 → v2.4: masks paint, PDFs as images (2026-09-14)

**v2.4.0 contains breaking changes in a minor version.** This was a
deliberate call, not an oversight: three enums that are not
`#[non_exhaustive]` gained a variant, which
[`docs/versioning.md`](./versioning.md) §2 classes as breaking, and
holding CSS Masking and PDF-as-image back for a major (§2.2: at most
yearly, with a 3-month RC window) was judged worse than the break. The
only code it affects is an **exhaustive `match`** on one of those enums.
Everything else in the surface is additive (162 new items, nothing
removed, no signature changed).

If you depend on `otisk = "^2.3"`, `cargo update` will pull 2.4.x. Pin
`=2.3.x` until you have worked through §8.4 if that is a problem.

### 8.1 Three enums gained a variant

| Enum (as reached from `otisk::`) | New variant | What it carries |
|---|---|---|
| `otisk::image::DecodedImage` | `Pdf(PdfCarrier)` | a placed source-PDF page (GH #79) |
| `otisk::box_tree::build::ImageErrorKind` | `PdfSource` | a PDF source refused for conformance; surfaces as `W0039 PdfImageRejected` |
| `otisk::style::css::property::MaskImageValue` | `Gradient(Gradient)` | a parsed CSS gradient in `mask-image` |

**Symptom:** `error[E0004]: non-exhaustive patterns` where you `match`
on one of them.

**Fix:** handle the new variant, or add a wildcard arm. The wildcard is
the better choice: these enums are expected to keep growing until a
major release marks them `#[non_exhaustive]`.

```rust
// v2.3
match &image.decoded {
    DecodedImage::Jpeg { .. } => jpeg(),
    DecodedImage::RgbDeviceRgb { .. }
    | DecodedImage::Indexed { .. }
    | DecodedImage::LowBitGray { .. } => raster(),
    DecodedImage::Svg(_) => vector(),
}

// v2.4
match &image.decoded {
    DecodedImage::Jpeg { .. } => jpeg(),
    DecodedImage::RgbDeviceRgb { .. }
    | DecodedImage::Indexed { .. }
    | DecodedImage::LowBitGray { .. } => raster(),
    DecodedImage::Svg(_) | DecodedImage::Pdf(_) => vector(),
    // `_ => other(),` instead keeps the next variant from breaking you.
}
```

**Do this:** add `_ => …` to every `match` on `DecodedImage`,
`ImageErrorKind` and `MaskImageValue`.

### 8.2 `MaskImageValue`: gradients moved out of `Image`

Beyond the compile error, one meaning changed. In 2.3 a gradient in
`mask-image` parsed to `MaskImageValue::Image(String)` holding the raw
`linear-gradient(...)` text. In 2.4 it parses to
`MaskImageValue::Gradient`, and `Image(String)` is left for image
functions the engine has no model for (`image-set()`, `cross-fade()`,
`element()`).

Code that recognised gradients by matching `Image(s)` and inspecting
`s` compiles after §8.1's fix but **silently stops seeing them**. Match
`Gradient(_)` instead.

### 8.3 Behaviour changes (no code change needed, but output moves)

| Input | v2.3 | v2.4 |
|---|---|---|
| Any document | Box geometry snapped to whole points | Not snapped. **PDF bytes change for essentially every document**; re-baseline byte-pinned goldens |
| `mask-image` / `mask` (unprefixed) | Parsed, **not painted**, no diagnostic | Painted. A mask nothing paints (`image-set()` / `cross-fade()` / `element()` sources, a sourceless layer) raises the new `W0037 MaskDeclarationIgnored` |
| `-webkit-mask`, `-webkit-mask-image` (non-`none`) | Not painted, reported as an unknown property (`W0003`) | Still not painted; now recognised and reported as `W0037`. Use the unprefixed property |
| `<img src="*.pdf">`, `url(*.pdf)` | `W0011 ImageLoadFailed`, image dropped | Placed as a vector Form XObject. A PDF that cannot be placed (encrypted, malformed, no such `#page=N`, optional content, or one that would break the output intent) raises the new `W0039 PdfImageRejected` instead of `W0011` |
| A painted mask whose channel is opaque everywhere | (masks did not paint) | Painted, plus the new `W0038 MaskSourceUniformlyOpaque`: it cuts nothing |

If your pipeline treated `W0011` on a `.pdf` URL as "rasterise it
ourselves", switch the condition to `W0039`. If it filtered `W0003` to
spot `-webkit-mask*`, filter `W0037` instead.

### 8.4 Migration checklist

1. Bump to `otisk = "2.4"` and build. Fix each `non-exhaustive
   patterns` error per §8.1, preferring a wildcard arm.
2. Search for `MaskImageValue::Image` and apply §8.2.
3. Search for handling of `W0011` / `ImageLoadFailed` and of `W0003`
   on mask properties, and re-check it against §8.3. Decide what to do
   with the three new warnings (`W0037`, `W0038`, `W0039`).
4. Re-render your golden corpus and re-baseline it: output moves even
   for documents with no masks and no PDFs (§8.3, first row).
5. If a stylesheet relies on `-webkit-mask*` alone, add the unprefixed
   property next to it.

---

## 9. v2.7 → v3.0: typed grid track lists, unused and test-only items removed (2026-11-03)

Two CSS Grid declaration types changed shape so that grid tracks are
parsed once, in `otisk-style`, instead of being re-read from text by
the layout bridge. Neither enum is `#[non_exhaustive]`, so
[`docs/versioning.md`](./versioning.md) §2 classes both as breaking.
Only code that builds or matches these values is affected; the
`public_api.snapshot` does not show either change, because it records
variant names and not their payloads.

### 9.1 What changed

| Item (as reached from `otisk::style::css::property`) | Before | After |
|---|---|---|
| `GridTemplateValue` | `None_`, `Tokens(String)` | adds `Tracks(Vec<GridTrackListComponent>)`, used by the four track-sizing longhands |
| `Property::GridTemplate` | `GridTemplate(GridTemplateValue)`, the declaration text | `GridTemplate { rows, columns, areas }` |
| `Property::Grid` | `Grid(GridTemplateValue)`, the declaration text | `Grid { rows, columns, areas, auto_rows, auto_columns, auto_flow }` |

The shorthands now expand into the longhands they set (`areas` stays a
`Tokens` string list; every other track field is `None_` or `Tracks`).
`GridTemplateValue::Tokens` is now only produced for
`grid-template-areas`.

**Symptom:** `error[E0004]: non-exhaustive patterns` on a `match` over
`GridTemplateValue`, or `error[E0164]: expected tuple struct or tuple
variant, found struct variant` on `Property::Grid(..)` /
`Property::GridTemplate(..)`.

**Fix:**

```rust
// v2.7
match prop {
    Property::Grid(v) | Property::GridTemplate(v) => text(v),
    _ => {}
}

// v3.0
match prop {
    Property::Grid { rows, columns, .. } | Property::GridTemplate { rows, columns, .. } => {
        tracks(rows, columns)
    }
    _ => {}
}
```

**Do this:** switch `Property::Grid(..)` / `Property::GridTemplate(..)`
patterns to struct patterns, and add a `Tracks(_)` (or wildcard) arm to
every `match` on `GridTemplateValue`.

### 9.2 Behaviour changes

| Input | v2.7 | Next release |
|---|---|---|
| A grid track in `em`, `rem`, `mm`, `cm`, `in` or `pc` | Track dropped | Sized |
| `grid-template: <rows> / <columns>`, `grid: …` | The whole value applied to both axes (`40pt / 1fr 1fr` gave three rows and three columns) | Rows and columns sized as declared; `grid` also sets `grid-auto-flow` and the implicit track sizes |

### 9.3 Unused public items removed

Nine items reachable from `otisk::` had no caller in the engine, or
were only called from the engine's own tests, and are gone. The
`public_api.snapshot` diff shows each one (twelve lines, counting the
`inherit` module and the two `pub use` lines of `inherits`).
[`docs/versioning.md`](./versioning.md) §2 classes every removal as
breaking.

| Item | Use instead |
|---|---|
| `otisk::layout::inline::BUNDLED_FONT_BYTES` | `otisk::text::DEFAULT_FONT_BYTES`, the same bytes |
| `otisk::layout::fragment::ImagePlacementOrientation::swaps_axes()` | `o.quarter_turns % 2 == 1`, or `otisk::image::exif_orientation_swaps_axes` for an EXIF tag |
| `otisk::page::Document::single_page(page)` | a `Document { .. }` literal; every field is `pub` |
| `otisk::page::Document::is_single_page()` | `doc.pages.len() == 1` |
| `otisk::box_tree::BoxArena::running_element(name)` | `arena.running_elements.get(name).copied()` |
| `otisk::text::FontCache::format_cache()` | none; it was a test aid |
| `otisk::text::FontCacheProvider::axes_for_handle(h)` | `axes_used()[h.0 as usize]` (or `.get(..)`), the same map |
| `otisk::style::inherits`, `otisk::style::computed::inherit` | none; read inherited values off `ComputedStyle`. The predicate listed sixteen properties and missed many the cascade does inherit (`line-height`, `text-align`, `visibility`, `quotes` and others) |
| `otisk::style::Property::is_known()` | `!matches!(p, Property::Unknown { .. } \| Property::CalcUnsupported { .. } \| Property::CustomProperty { .. } \| Property::PendingVar { .. })` |

**Symptom:** `error[E0425]: cannot find value` / `cannot find function`,
`error[E0599]: no method named … found`, or `error[E0432]: unresolved
import` on one of the paths above.

**Fix:**

```rust
// v2.7
let doc = Document::single_page(page);
let footer = arena.running_element("footer");

// v3.0
let doc = Document {
    page_size: page.size,
    warnings: page.warnings.clone(),
    pages: vec![page],
    string_set_node_pages: BTreeMap::new(),
    element_positions: BTreeMap::new(),
    outline: Vec::new(),
    baseline_grid_step_pt: 0.0,
};
let footer = arena.running_elements.get("footer").copied();
```

**Do this:** replace each call with the right-hand column of the table.
The rendered PDF does not change.

### 9.4 Test fonts and test helpers left the release build

The engine shipped test fixtures in every build, the wasm bundle
included. They now compile only into the workspace's own tests, behind
a `test-support` feature of the internal `otisk-text` and
`otisk-layout` crates that only `[dev-dependencies]` enable.

| Item | Use instead |
|---|---|
| The font families `"Morx Test"` and `"CFF Test"` in a document | an `@font-face` rule with your own copy of the font. Without one the text falls back to the bundled Noto Sans, like any unknown family |
| `otisk::text::cache::MORX_TEST_FAMILY`, `MORX_TEST_FONT_BYTES`, `CFF_TEST_FAMILY`, `CFF_TEST_FONT_BYTES` | none; they were test fixtures |
| `otisk::layout::inline::BundledFontProvider` (also re-exported as `otisk::layout::BundledFontProvider`) | `otisk::text::FontCacheProvider::new(&cache)` over a `FontCache::with_default()` you own |

The doc-hidden `otisk::text::test_ttc`, `test_woff` and `test_woff2`
modules went the same way. [`docs/versioning.md`](./versioning.md)
§1.2 keeps doc-hidden items out of the contract, so they are listed
here only so a search finds them. The `public_api.snapshot` loses 45
lines: the four constants, five `BundledFontProvider` lines and the
36 lines of the three hidden modules.

**Symptom:** `error[E0425]: cannot find value`, `error[E0412]: cannot
find type` or `error[E0432]: unresolved import` on one of the paths
above, or text set in `"Morx Test"` / `"CFF Test"` now rendering in
Noto Sans.

**Fix:**

```rust
// v2.7
let provider = otisk::layout::BundledFontProvider::new();

// v3.0
let cache = otisk::text::FontCache::with_default();
let provider = otisk::text::FontCacheProvider::new(&cache);
```

**Do this:** replace each use with the right-hand column of the table.
Documents that never name the two test families render exactly as
before.

### 9.5 One entry point each for the content stream, the emitter and the ref allocator

`otisk::pdf` grew a new function every time a feature added a
parameter, each one wrapping the previous (`emit_with_shadows`,
`emit_with_shadows_and_images`, ...). Each chain is now one function
that takes a struct with a `Default`, so a call names only the settings
it changes. [`docs/versioning.md`](./versioning.md) §2 classes the
removals and the three signature changes as breaking. The rendered
bytes do not change.

The `public_api.snapshot` diff: 36 lines removed and 34 added. Gone are
eight `build_content_stream_with_*` functions and their eight
`otisk::pdf` re-exports, five `emit_with_*` functions and four
re-exports, and eight `PageRefs::allocate*` constructors. The lines for
`build_content_stream`, `emit` and `PageRefs::allocate` are replaced
with their new signatures. Added are the four structs below, their 24
fields, and the `otisk::pdf` re-exports of the first three.

| Item (under `otisk::pdf`) | Before | After |
|---|---|---|
| `build_content_stream` | `(page, fonts, remappers) -> Vec<u8>` | `(page, fonts, remappers, &ContentStreamOptions) -> PageContentStream` |
| `content::build_content_stream_with_intent`, `_with_intent_and_policy`, `_with_intent_policy_overprint`, `_with_intent_policy_overprint_icc`, `_with_blend_groups`, `_with_blend_groups_icc`, `_with_writing_mode_subtrees`, `_with_writing_mode_subtrees_wm` | one positional argument per setting | `build_content_stream` with the matching `ContentStreamOptions` fields set |
| `emit::emit` | `(doc, fonts, streams, subsets, codepoints, &EmitOptions)` | `(doc, fonts, streams, subsets, codepoints, &EmitResources, &EmitOptions)` |
| `emit::emit_with_shadows`, `_with_shadows_and_images`, `_with_shadows_images_and_overprint`, `_with_shadows_images_overprint_and_icc`, `_with_shadows_images_overprint_icc_and_blend` | one slice argument per resource | `emit` with the matching `EmitResources` fields set |
| `refs::PageRefs::allocate` | `(page_count, font_count)` | `(&RefCounts)` |
| `refs::PageRefs::allocate_with_shadows`, `allocate_full`, `allocate_full_with_backgrounds`, `_with_backgrounds_and_links`, `_with_outline`, `_with_icc`, `_with_blend_groups`, `_with_blend_groups_and_registration` | one argument per tier | `allocate` with the matching `RefCounts` fields set |

`ContentStreamOptions` has `output_intent`, `black_policy`,
`overprint_mode`, `icc_registry`, `writing_mode_subtrees` and
`page_writing_mode`; the default is sRGB, `BlackPolicy::True`, the
default overprint mode, no registry, no subtrees and `horizontal-tb`.
`PageContentStream` returns `bytes`, `overprint_pool` and
`blend_groups`. The old variants that returned `Vec<u8>` or
`(bytes, pool)` ignored the page's blend groups and painted every
fragment into the page stream. `build_content_stream` always honours
them, so on a page with `mix-blend-mode` or a soft mask the grouped
fragments move into `blend_groups`, which then have to reach `emit`
through `EmitResources::blend_groups`. On any other page the bytes are
the same as before.

`EmitResources` has `shadow_images`, `images`, `overprint_pools`,
`icc_pool` and `blend_groups`, all empty by default. A per-page field
left empty means none on any page, as the old wrappers passed. A
non-empty one still needs exactly one entry per page.

**Symptom:** `error[E0425]: cannot find function` or `error[E0432]:
unresolved import` on one of the removed names, `error[E0061]: this
function takes 4 arguments but 3 arguments were supplied` on
`build_content_stream`, `error[E0061]` (7 arguments) on `emit`, or
`error[E0308]: mismatched types` where a `build_content_stream` result
was used as a `Vec<u8>`.

**Fix:**

```rust
use otisk::pdf::{build_content_stream, emit, ContentStreamOptions, EmitOptions, EmitResources};

// v2.7
let bytes = build_content_stream_with_intent_and_policy(
    page, &fonts, &remappers, OutputIntent::Fogra39, BlackPolicy::Rich,
);
let pdf = emit_with_shadows_and_images(
    &doc, &fonts, &streams, &subsets, &codepoints, &shadows, &images, &opts,
)?;
let refs = PageRefs::allocate_full(pages, fonts, &shadows_per_page, &needs_smask);

// v3.0
let bytes = build_content_stream(
    page,
    &fonts,
    &remappers,
    &ContentStreamOptions {
        output_intent: OutputIntent::Fogra39,
        black_policy: BlackPolicy::Rich,
        ..ContentStreamOptions::default()
    },
)
.bytes;
let pdf = emit(
    &doc,
    &fonts,
    &streams,
    &subsets,
    &codepoints,
    &EmitResources { shadow_images: &shadows, images: &images, ..EmitResources::default() },
    &opts,
)?;
let refs = PageRefs::allocate(&RefCounts {
    pages,
    fonts,
    shadows_per_page: &shadows_per_page,
    image_needs_smask: &needs_smask,
    ..RefCounts::default()
});
```

**Do this:** replace each removed call with the new entry point and set
the fields its arguments used to fill. A plain `emit(...)` call gains
`&EmitResources::default()` before the options; a plain
`build_content_stream(...)` gains `&ContentStreamOptions::default()`
and reads `.bytes`.

### 9.6 One entry point for the style computation, and no `Viewport`

`otisk::style::computed` had the same kind of chain: five
`compute_tree*` functions and three `compute*` functions, each one
passing a new registry to the next. Every one of them also took a
`Viewport` and threw it away. Nothing reads the page size while
computing styles: the engine does not support viewport units (`vw`,
`vh`, `vmin` and `vmax` are never resolved against the page), `@media`
is matched on its media type alone while the stylesheet is parsed, and
`@page` sizing reads the stylesheet and `RenderOptions`, never this
value. Each chain
is now one function and `Viewport` is gone.
[`docs/versioning.md`](./versioning.md) §2 classes the removals and
the two signature changes as breaking. The rendered bytes do not
change.

The `public_api.snapshot` diff: 14 lines removed and 8 added. Gone are
`Viewport` (the struct, its `Default` impl, its two fields and its two
re-exports), `compute_with_registry`, `compute_with_registries`,
`compute_tree_with_registry`, `compute_tree_with_pseudos`,
`compute_tree_with_pseudos_and_registry` and
`compute_tree_with_pseudos_and_registries`. The lines for `compute`
and `compute_tree` are replaced with their new signatures. Added are
`ComputeOptions`, its three fields and its two re-exports.

| Item (under `otisk::style::computed`) | Before | After |
|---|---|---|
| `compute::compute` (also `otisk::style::compute`) | `(declared, parent, Viewport, root_font_size) -> ComputedStyle` | `(declared, parent, root_font_size, icc_registry, spot_registry) -> ComputedStyle` |
| `compute::compute_with_registry`, `compute_with_registries` | the same plus one or two registries | `compute` |
| `tree::compute_tree` (also `otisk::style::compute_tree`) | `(doc, matched, Viewport) -> StyleMap` | `(doc, matched, &ComputeOptions) -> (StyleMap, PseudoStyleMap)` |
| `tree::compute_tree_with_registry`, `_with_pseudos`, `_with_pseudos_and_registry`, `_with_pseudos_and_registries` | one positional argument per input | `compute_tree` with the matching `ComputeOptions` fields set |
| `compute::Viewport` (also `otisk::style::Viewport`) | page width and height in points | none; drop the argument |

`ComputeOptions` has `pseudo_matched`, `icc_registry` and
`spot_registry`, all `None` by default. Without `pseudo_matched` the
returned `PseudoStyleMap` is empty, which is what `compute_tree` and
`compute_tree_with_registry` returned implicitly.

**Symptom:** `error[E0425]: cannot find function` or `error[E0432]:
unresolved import` on one of the removed names or on `Viewport`,
`error[E0061]: this function takes 3 arguments` on `compute_tree`, or
`error[E0308]: mismatched types` where a `compute_tree` result was used
as a `StyleMap`.

**Fix:**

```rust
use otisk::style::computed::tree::{cascade_with_ua_pseudos, compute_tree, ComputeOptions};

// v2.7
let styles = compute_tree(&doc, &matched, Viewport::default());
let (styles, pseudo_styles) = compute_tree_with_pseudos_and_registries(
    &doc, &matched, &pseudo_matched, viewport, Some(&icc), Some(&spot),
);
let style = compute(&declared, &parent, Viewport::default(), 12.0);

// v3.0
let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
let (styles, pseudo_styles) = compute_tree(
    &doc,
    &matched,
    &ComputeOptions {
        pseudo_matched: Some(&pseudo_matched),
        icc_registry: Some(&icc),
        spot_registry: Some(&spot),
    },
);
let style = compute(&declared, &parent, 12.0, None, None);
```

**Do this:** delete every `Viewport` value and argument, replace each
removed call with `compute_tree` or `compute` and the fields or
arguments it used to fill, and destructure the `compute_tree` result.

### 9.7 Translate lengths keep their unit until compute

The `translate()`, `translateX()` and `translateY()` transform functions
and the `translate` property converted their lengths to points while
the stylesheet was parsed, with a unit table of their own: `cm` was
read as inches, `em` and `rem` as a fixed 16pt whatever the font size,
and an unknown unit as points. The lengths now stay `LengthValue`s with
the author's unit, and the compute pass resolves them like every other
length (`em` against the element's own font-size, `rem` against the
root's). `TranslateComponent` is gone.
[`docs/versioning.md`](./versioning.md) §2 classes the removal and the
two payload changes as breaking.

The `public_api.snapshot` diff: 6 lines removed, for the
`TranslateComponent` struct, its two fields and its three methods. The
payload changes do not show, because the snapshot records variant
names and not their payloads.

| Item (as reached from `otisk::style::css::property`) | Before | After |
|---|---|---|
| `TransformFunction::Translate` | `Translate(TranslateComponent, TranslateComponent)` | `Translate(LengthValue, LengthValue)` |
| `TranslateValue::Values` | `Values { x: TranslateComponent, y: TranslateComponent }` | `Values { x: LengthValue, y: LengthValue }` |
| `TranslateComponent` (`pt`, `percent`, `from_pt`, `from_percent`, `resolve`) | a length in points plus a percentage | none; a `LengthValue`, whose unit is `LengthUnit::Percent` for a percentage |

In a parsed `Property::Transform` or `Property::Translate` a component
has the declared unit. In a `ComputedStyle` (`transform` and
`translate`) it is `LengthUnit::Pt` or `LengthUnit::Percent`; a
percentage still resolves against the element's own border box (width
for X, height for Y).

**Symptom:** `error[E0412]: cannot find type 'TranslateComponent'`,
`error[E0432]: unresolved import`, or `error[E0609]: no field 'pt'` /
`no field 'percent'` on a translate component.

**Fix:**

```rust
use otisk::style::css::value::{LengthUnit, LengthValue};

// v2.7
let f = TransformFunction::Translate(TranslateComponent::from_pt(10.0), TranslateComponent::from_percent(-50.0));
let dx = tx.resolve(box_w);

// v3.0
let f = TransformFunction::Translate(
    LengthValue::new(10.0, LengthUnit::Pt),
    LengthValue::new(-50.0, LengthUnit::Percent),
);
let dx = match tx.unit {
    LengthUnit::Percent => tx.value * 0.01 * box_w,
    _ => tx.value, // a computed translate length is in points
};
```

**Do this:** build translate components with `LengthValue::new`, and
read a computed one as points, or as a percentage of the border box when
its unit is `LengthUnit::Percent`.

| Input | v2.7 | Next release |
|---|---|---|
| `translate(1cm)` | 72pt | 28.35pt |
| `translate(1em)`, `translate(1rem)` | 16pt | the element's font-size, the root's font-size |
| `translate(1vw)`, `translateX(2ex)`, any unit the engine does not support | the number as points | the declaration is invalid and dropped |
| `translate(10)`, a bare number other than `0` | 10pt | the declaration is invalid and dropped |
| `radial-gradient(circle 1cm, …)`, a `cm` size or `at` position | read as inches | read as centimetres |
| `radial-gradient(circle 1vw, …)`, an unknown unit in a size or position | the number as points | the gradient is invalid and dropped |
| `content: leader('.', 1cm)`, the minimum width | read as inches; an unknown unit as points | read as centimetres; an unknown unit drops the declaration |

`em` and `rem` in a radial-gradient size or position and in a
`leader()` minimum width resolve against the element's font sizes too:
see §9.8.

### 9.8 Gradient, `leader()`, `transform-origin` and `tab-size` lengths keep their unit until compute

Five places converted a length to points somewhere the element's font
size was not known, so `em` and `rem` came out wrong: the radial and
conic gradient size and centre and the `leader()` minimum width used a
fixed 16pt, `transform-origin` and `tab-size` read `rem` as `em`, and a
`border-top` width in `em` or `rem` inside `@footnote` or `@endnotes`
fell back to the default rule. The gradient and `leader()` lengths now
stay `LengthValue`s with the author's unit, and the compute pass
resolves them, `transform-origin` and `tab-size` like every other length
(`em` against the element's own font-size, `rem` against the root's).
`RadialAxisLength` is gone. [`docs/versioning.md`](./versioning.md) §2
classes the removal, the payload and field type changes, and the
computed `transform_origin` and `tab_size` now being in points as
breaking.

The `public_api.snapshot` diff: 3 lines removed, for the
`RadialAxisLength` enum and its two variants, and 1 added, for
`compute::resolve_length_pt`, now public so the page assembler resolves
the note rule widths with the same unit table. The payload and field
changes do not show, because the snapshot records names and not types.

| Item (as reached from `otisk::style`) | Before | After |
|---|---|---|
| `computed::style::RadialShape::CircleLength` | `CircleLength(f32)`, points | `CircleLength(LengthValue)` |
| `computed::style::RadialShape::EllipseLengths` | `{ x: RadialAxisLength, y: RadialAxisLength }` | `{ x: LengthValue, y: LengthValue }` |
| `computed::style::RadialAxisLength` (`Length(f32)`, `Percent(f32)`) | one radius in points or a percentage | none; a `LengthValue`, whose unit is `LengthUnit::Percent` for a percentage |
| `computed::style::RadialPosition` `x`, `y` | `BackgroundLength` | `LengthValue` |
| `css::property::ContentItem::Leader` `min_width` | `Option<f32>`, points | `Option<LengthValue>` |
| `computed::compute::resolve_length_pt` | private | `pub fn (LengthValue, current_font_size, root_font_size) -> Option<f32>` |

In a parsed declaration these lengths have the declared unit. In a
`ComputedStyle` (`background`, `mask`, `content`) a length is
`LengthUnit::Pt` and a percentage `LengthUnit::Percent`, which the
gradient resolves against the painting area as before. A radial or
conic centre is never `BackgroundLength::Auto` or one of the far-edge
variants: the parser never produced them. `ComputedStyle::transform_origin`
and a `TabSizeValue::Length` in `ComputedStyle::tab_size` keep their
types but are now in points (or a percentage, for `transform-origin`)
instead of the declared unit.

**Symptom:** `error[E0412]: cannot find type 'RadialAxisLength'`,
`error[E0432]: unresolved import`, or `error[E0308]: mismatched types`
where a radius, a centre axis or a leader minimum width was read as
`f32` or `BackgroundLength`.

**Fix:**

```rust
use otisk::style::css::value::{LengthUnit, LengthValue};

// v2.7
let r = match shape {
    RadialShape::CircleLength(r) => r,
    RadialShape::EllipseLengths { x: RadialAxisLength::Percent(p), .. } => box_w * p / 100.0,
    // ...
};
let cx = match center.x {
    BackgroundLength::Length(pt) => pt,
    BackgroundLength::Percent(p) => box_w * p / 100.0,
    // ...
};

// v3.0, on a computed gradient
let axis = |l: LengthValue, extent: f32| match l.unit {
    LengthUnit::Percent => extent * l.value / 100.0,
    _ => l.value, // a computed gradient length is in points
};
let r = match shape {
    RadialShape::CircleLength(r) => r.value,
    RadialShape::EllipseLengths { x, .. } => axis(x, box_w),
    // ...
};
let cx = axis(center.x, box_w);
```

**Do this:** build radii, centres and leader minimum widths with
`LengthValue::new`, and read a computed one as points, or as a
percentage of the painting area when its unit is `LengthUnit::Percent`.
Read a computed `transform_origin` or `tab_size` length as points.

| Input | v2.7 | Next release |
|---|---|---|
| `radial-gradient(circle 2em at 1rem 1em, …)`, `conic-gradient(at 1em 1rem, …)` | 16pt per `em` and `rem` | the element's font-size per `em`, the root's per `rem` |
| `content: leader('.', 3em)` | 48pt | three times the element's font-size |
| `transform-origin: 1rem 1rem`, `tab-size: 2rem` | the element's font-size per `rem` | the root's font-size per `rem` |
| `tab-size: 2em` on an element whose descendants change font size | each descendant used its own font-size | descendants inherit the width the declaring element computed |
| `@footnote { border-top: 0.5em solid }`, `@endnotes { border-top: 0.1rem solid }` | the default 0.5pt rule | `em` against the block's `font-size` descriptor (the root's font-size when there is none), `rem` against the root's |
| `@footnote` / `@endnotes` `border-top` width in `mm` or `cm` | `value * 72 / 25.4`, `value * 72 / 2.54` | `value * MM_TO_PT`, `value * CM_TO_PT`, the shared ratios; the width may move in its last bit |
| `radial-gradient(circle calc(10pt + 2pt), …)`, a `calc()` of absolute lengths in a gradient size or centre | the gradient is invalid and dropped | the computed length |

### 9.9 Output intent, spot registry and shared SVG fonts are parameters

The PDF emitter and the box-tree builder learned four values through
thread-locals that a caller had to install before the call and clear
after it: the document's output intent and its `@spot-color` registry
for the SVG splice, the table of fonts that SVG `<text>` shares with
the HTML text, and the output intent's colour family for the placed-PDF
check. Each is now an ordinary argument or an `EmitResources` field, so
nothing has to be set up on the calling thread, and a render can no
longer see a value another render left behind.
[`docs/versioning.md`](./versioning.md) §2 classes the removals and the
three signature changes as breaking. The rendered bytes do not change.

The `public_api.snapshot` diff: 11 lines removed and 7 added. Gone are
the three `set_*_for_current_thread` setters,
`current_output_intent_for_thread`, `OutputIntentGuard` (the struct,
its `install` method and its `Drop` impl) and
`emit_svg_form_xobject_with_recovery`. The lines for
`emit_svg_form_xobject`, `decode_pdf` and
`build_with_resolver_pseudos_and_fonts` are replaced with their new
signatures. Added are the two `EmitResources` fields, a `Debug` impl
for `ExternalFontEntry`, and the `otisk::image::IntentSpace`
re-export. `otisk-pdfsrc`'s `set_intent_space_for_thread`,
`current_intent_space` and `IntentSpaceGuard` are gone too; that crate
is not re-exported, so the snapshot does not list them.

| Item | Before | After |
|---|---|---|
| `otisk::svg_emit::emit::emit_svg_form_xobject` | `(doc, root, alloc, pdf) -> Result<(), SvgError>` | `(doc, root, alloc, pdf, OutputIntent, &EmitResources) -> Result<RecoveryOutcome, SvgError>` |
| `otisk::svg_emit::emit::emit_svg_form_xobject_with_recovery` | `(doc, root, alloc, pdf, Option<&SpotColorRegistry>)`, intent and shared fonts from the thread | `emit_svg_form_xobject` with `EmitResources::spot_registry` set |
| `otisk::svg_emit::emit::set_output_intent_for_current_thread`, `current_output_intent_for_thread`, `OutputIntentGuard` | installed the intent the SVG splice read | `EmitOptions::output_intent`, which `emit` passes on; `emit_svg_form_xobject` takes it as an argument |
| `otisk::svg_emit::emit::set_spot_registry_for_current_thread` | installed the registry the SVG splice read | `EmitResources::spot_registry` |
| `otisk::svg_emit::emit::set_external_fonts_for_current_thread` | installed an `Rc<BTreeMap<fontdb::ID, ExternalFontEntry>>` | `EmitResources::svg_external_fonts`, a borrowed `BTreeMap` |
| `otisk::image::decode_pdf` | `(bytes, page_index)`, the intent from the thread | `(bytes, page_index, Option<IntentSpace>)` |
| `otisk::box_tree::build_with_resolver_pseudos_and_fonts` | `(doc, styles, pseudos, resolver, font_cache, max_pages)` | the same plus `Option<IntentSpace>` |

`EmitResources::spot_registry` and `svg_external_fonts` are `None` by
default. With no registry a `spot-color()` paint inside an SVG falls
back to its declared fallback colour, and with no table svg2pdf embeds
every SVG font itself: what a direct `emit` call got before when it
installed nothing. `emit` already applied `EmitOptions::output_intent`
to the SVG splice, so a direct `emit` call needs no change for it. A
`None` intent for `decode_pdf` or the box-tree build skips the
placed-PDF colour check, which is what happened when nothing was
installed; the render pipeline passes `Some`.

**Symptom:** `error[E0425]: cannot find function` or `error[E0432]:
unresolved import` on one of the removed names, `error[E0061]` on
`emit_svg_form_xobject`, `decode_pdf` or
`build_with_resolver_pseudos_and_fonts`, or `error[E0308]: mismatched
types` where an `emit_svg_form_xobject` result was used as `()`.

**Fix:**

```rust
use otisk::image::IntentSpace;
use otisk::pdf::{EmitResources, OutputIntent};

// v2.7
let _intent = OutputIntentGuard::install(OutputIntent::Fogra39);
let _ = set_spot_registry_for_current_thread(Some(Arc::new(registry.clone())));
let outcome = emit_svg_form_xobject_with_recovery(&doc, root, &mut alloc, &mut pdf, None)?;
let _ = set_spot_registry_for_current_thread(None);
let image = decode_pdf(&bytes, 0)?;

// v3.0
let outcome = emit_svg_form_xobject(
    &doc,
    root,
    &mut alloc,
    &mut pdf,
    OutputIntent::Fogra39,
    &EmitResources { spot_registry: Some(&registry), ..EmitResources::default() },
)?;
let image = decode_pdf(&bytes, 0, Some(IntentSpace::Cmyk))?;
```

**Do this:** delete every thread-local setter and guard, pass the
values they installed as the new arguments or `EmitResources` fields,
and add an intent argument (`None` keeps the old unchecked behaviour) to
`decode_pdf` and `build_with_resolver_pseudos_and_fonts`.

### 9.10 One copy of each diagnostic message

Every diagnostic message was kept three times: in the Fluent bundles
(`locales/{en,cs}.ftl`) that a render formats with, in a Rust `match`
behind `message_template`, and in two JSON files. Only the Fluent copy
ever reached a `Diagnostic`, and the copies had already drifted: since
v2.4.0 `message_template` and the JSON returned the current `W0037`
text while every render printed the older one. The Rust and JSON
copies are gone. The `.ftl` bundles are the only source, and the crate
does not compile if one of them lacks a message for a `DiagCode`.
`DiagCode::description()` went too: nothing called it, and
`docs/diagnostic-codes.md` is the description it duplicated.
[`docs/versioning.md`](./versioning.md) §2 classes every removal as
breaking.

The `public_api.snapshot` diff: 6 lines removed (`message_template`
and its `pub use`, `json_bundle`, `EN_JSON`, `CS_JSON`, `description`).
`DiagCode::code`, `fluent_id`, `default_severity`, `surface_group` and
`help` are now `const fn`, so their five lines move from `pub method`
to `pub const method`; that adds a capability and breaks no caller.

| Item | Use instead |
|---|---|
| `otisk::diag::message_template(code, locale)`, also reached as `otisk::diag::i18n::message_template` | `LocaleBundle::for_locale(locale).format(code, &BTreeMap::new())`, which returns the template with every `{$arg}` placeholder left as written |
| `otisk::diag::i18n::json_bundle(locale)`, `EN_JSON`, `CS_JSON` | the bundles themselves, `crates/otisk-diag/locales/<tag>.ftl` |
| `otisk::DiagCode::description()` | the code's row in `docs/diagnostic-codes.md` |

**Behaviour change:** `W0037`'s message now says what the engine
paints today, in both locales: every source kind it models, in a stack
of any depth, under any `mask-mode`, `mask-composite` and `mask-clip`,
and that what still raises it is an `<image>` production with no model
(`image-set()`, `cross-fade()`, `element()`) or a layer with no source.
It used to say only a single-layer raster mask paints. The code, its
severity and its `help:` line do not change.

**Symptom:** `error[E0425]: cannot find function` /
`cannot find value`, `error[E0432]: unresolved import`, or
`error[E0599]: no method named description found` on one of the items
above.

**Fix:**

```rust
use std::collections::BTreeMap;
use otisk::{DiagCode, Locale, LocaleBundle};

// v2.7
let template = otisk::diag::message_template(DiagCode::FontNotFound, Locale::Cs);

// v3.0
let template = LocaleBundle::for_locale(Locale::Cs).format(DiagCode::FontNotFound, &BTreeMap::new());
```

**Do this:** replace each use with the right-hand column of the table.
The rendered PDF does not change.

### 9.11 `otisk-color-types` and `otisk-font-types` merged back, `ColorExt` gone

The `<color>` value types (`Color`, `Rgb`, `CmykMode`) moved from the
internal `otisk-color-types` crate into `otisk-color`, and the font
primitives (`FontStyle`, `FontHandle`) from `otisk-font-types` into
`otisk-style`. Both small crates are gone. With the value types in the
same crate as the ICC registry, the `ColorExt` extension trait is no
longer needed: `resolve_named_against` is an inherent method of
`Color`, and `to_rgb_via_registry`, which nothing called, is gone.
[`docs/versioning.md`](./versioning.md) §2 classes the removals as
breaking. The rendered bytes do not change.

Every path a consumer could name before still resolves:
`otisk::style::css::value::{Color, Rgb, CmykMode}` and
`otisk::layout::inline::{FontStyle, FontHandle}` are re-exports of the
same types. The types are also reachable at their new homes,
`otisk::color::{Color, Rgb, CmykMode}` (and `otisk::color::value`) and
`otisk::style::font::{FontStyle, FontHandle}`.

The `public_api.snapshot` diff: 40 lines removed and 40 added. 34 of
them are the same items, now listed under their defining crate
(`otisk_color::value::…` instead of `otisk_color_types::…`,
`otisk_style::font::…` instead of `otisk_font_types::…`). Gone are the
`otisk_color::ext` module, the `ColorExt` trait with its two methods,
its `pub use` and its impl for `Color`. Added are the inherent
`Color::resolve_named_against`, the `otisk_color::value` and
`otisk_style::font` modules, and the three `otisk_color` re-exports of
the value types.

| Item | Use instead |
|---|---|
| `otisk::color::ColorExt`, `otisk::color::ext` | nothing to import: `color.resolve_named_against(profiles)` is an inherent method |
| `ColorExt::to_rgb_via_registry(&color, registry)` | `otisk::color::collapse_to_rgb(&color, registry)`, the function it called |

**Symptom:** `error[E0432]: unresolved import` on `otisk::color::ColorExt`
or `otisk::color::ext`, or `error[E0599]: no method named
to_rgb_via_registry found`.

**Fix:**

```rust
// v2.7
use otisk::color::ColorExt;
let named = color.resolve_named_against(registry.profiles_view());
let rgb = color.to_rgb_via_registry(&registry);

// v3.0
let named = color.resolve_named_against(registry.profiles_view());
let rgb = otisk::color::collapse_to_rgb(&color, &registry);
```

**Do this:** delete the `ColorExt` import and replace
`to_rgb_via_registry` with `collapse_to_rgb`.

### 9.12 Additions: one copy of the naive CMYK to RGB inversion and of byte quantisation

Nothing is removed or renamed, so no code needs to change. Two
functions were added to `otisk::color` (and `otisk::color::naive`)
because the engine had the same arithmetic written out inline at many
call sites:

| Item | What it does |
|---|---|
| `naive_cmyk_to_rgb(c, m, y, k)` | `(1 - C) · (1 - K)` per channel, clamped to `[0, 1]`, not rounded. `naive_cmyk_to_rgb_pdf` is this plus `round_milli`. |
| `unit_to_byte(v)` | `[0, 1]` to `0..=255`: scale, round, clamp. Saturates out-of-range input and maps `NaN` to `0`. |

The `public_api.snapshot` diff: 4 lines added (each function and its
`pub use`). The rendered PDF does not change.

### 9.13 Additions: the accepted names of each `parse_lenient`

Nothing is removed or renamed, so no code needs to change.
`PageSize`, `Orientation`, `ColorProfile`, `ConformanceTarget` and
`PreflightLevel` each gained a `NAMES: &[&str]` constant: the canonical
spelling of every variant `parse_lenient` accepts, in declaration order
(`PageSize::Custom` has no name). The CLI, the HTTP server and the
WASM surface build their "unknown value" messages from it instead of
each keeping its own copy of the list.

The `public_api.snapshot` diff: 5 lines added, one per constant.

**Behaviour change:** two HTTP `400` reasons are worded like the
others. An unknown `orientation` now reads `accepted: "portrait",
"landscape"` (was `expected "portrait" or "landscape"`), and an unknown
`preflight` reads `accepted: "none", "warn", "fail"`. The WASM
`page_count` now lists the accepted `output_intent` names, like the
other WASM entry points. Error prose is outside the HTTP contract
([`docs/versioning.md`](./versioning.md) §1.5); the CLI messages do
not change.

### 9.14 Interactive-only CSS properties are no longer modelled

Eighteen properties that only mean something on an interactive screen
were parsed into typed values, stored on `ComputedStyle` and carried
through the cascade, and then read by nothing: a PDF has no pointer,
caret, form controls, scrolling, colour-scheme switch or incremental
rendering. They are now recognised by name and dropped, the way
`animation`, `transition` and `scroll-snap-*` already were. They still
raise no diagnostic (no `W0003`), and the rendered PDF does not change.
[`docs/versioning.md`](./versioning.md) §2 classes every removal as
breaking.

The properties: `cursor`, `pointer-events`, `user-select`,
`touch-action`, `caret-color`, `accent-color`, `appearance`, `resize`,
`scroll-behavior`, `color-scheme`, `forced-color-adjust`,
`overflow-anchor`, `contain`, `content-visibility`, `container`,
`container-type`, `container-name`, `will-change`. The
`contain-intrinsic-*` family keeps its typed value.

The `public_api.snapshot` diff: 157 lines removed and 1 added. Gone are
the 18 `Property` variants, the 17 `ComputedStyle` fields, the 18 value
types (`CursorValue`, `PointerEventsValue`, `UserSelectValue`,
`TouchActionValue`, `CaretColorValue`, `AccentColorValue`,
`AppearanceValue`, `ResizeValue`, `ScrollBehaviorValue`,
`ColorSchemeValue`, `ForcedColorAdjustValue`, `OverflowAnchorValue`,
`ContainValue`, `ContentVisibilityValue`, `ContainerTypeValue`,
`ContainerNameValue`, `ContainerShorthand`, `WillChangeValue`) with
their variants, fields and constants, and
`otisk::style::css::parse::is_p4_deferred_property`. The one line added
is `is_print_ignored_property`, the same predicate under a name that
fits what it now covers.

| Item | Use instead |
|---|---|
| `Property::Cursor(..)` and the other 17 variants | `Property::Unknown { name, .. }` with `name` one of the properties above; the value is not kept |
| `ComputedStyle::cursor` and the other 16 fields | none; the engine never read them |
| `CursorValue` and the other 17 value types | none |
| `otisk::style::css::parse::is_p4_deferred_property(name)` | `otisk::style::css::parse::is_print_ignored_property(name)`, which also returns `true` for the 18 properties above |

**Symptom:** `error[E0599]: no variant named Cursor found for enum
Property`, `error[E0609]: no field cursor on type ComputedStyle`,
`error[E0432]: unresolved import` on one of the value types, or
`error[E0425]: cannot find function is_p4_deferred_property`.

**Fix:**

```rust
use otisk::style::css::parse::is_print_ignored_property;
use otisk::style::css::property::Property;

// v2.7
if let Property::Cursor(c) = &decl.property {
    note_cursor(c);
}

// v3.0: the declaration is recognised, its value is not kept
if let Property::Unknown { name, .. } = &decl.property {
    if is_print_ignored_property(name.as_str()) {
        note_ignored(name.as_str());
    }
}
```

**Do this:** delete code that reads the removed fields or matches the
removed variants, and rename `is_p4_deferred_property` to
`is_print_ignored_property`.

### 9.15 `inherit`, `initial` and `unset` reach the compute pass on every property

Most typed property parsers used to turn a CSS-wide keyword into the
property's initial value while parsing, so `orphans: inherit`,
`box-shadow: inherit`, `text-shadow: inherit` or `font: inherit` came out
with the initial value instead of the parent's, and `unset` behaved as
`initial` even on inherited properties. A declaration whose whole value is
`inherit`, `initial` or `unset` now parses to one new variant,
`Property::CssWide { name, keyword }`, for every property the engine
models, and the compute pass resolves it per element: `unset` inherits an
inherited property and resets any other (CSS Cascade 4 §7.3), and
`all: inherit | initial | unset` applies the keyword to every property
except `direction`. `Property` is not `#[non_exhaustive]`, so
[`docs/versioning.md`](./versioning.md) §2 classes the new variant as
breaking, and the four variants that only ever carried a CSS-wide keyword
are gone.

| Item (as reached from `otisk::style::css`) | Before | After |
|---|---|---|
| `property::Property` | the keyword folded into each property's own variant | adds `CssWide { name: &'static str, keyword: CssWideKeyword }`; `name` is the canonical name (`block-size: inherit` gives `name: "height"`, the name `Property::name` reports for `block-size: 10pt`) |
| `value::CssWideKeyword` | did not exist | `Inherit`, `Initial`, `Unset`, with `as_str` |
| `property::Property::Border` | `Border(BorderShorthandValue)` | `Border(BorderShorthand)` |
| `property::BorderShorthandValue` | `CssWide(KeywordValue)`, `Components(BorderShorthand)` | removed |
| `Property::BorderWidth(CssValue)`, `Property::BorderColor(CssValue)`, `Property::BorderStyle(CssValue)` | `border-width` / `-color` / `-style` set to a CSS-wide keyword | removed; component values still parse to `BorderWidthShorthand` / `BorderColorShorthand` / `BorderStyleShorthand` |

Declarations inside `@page` margin boxes and `@endnotes` still parse with
each property's own grammar, as before.

The `public_api.snapshot` diff: 8 lines added (the variant,
`CssWideKeyword` with its three variants and `as_str`, and its two
re-exports) and 6 removed (`BorderShorthandValue` with its two variants,
and the three `Property` variants).

**Symptom:** `error[E0004]: non-exhaustive patterns: Property::CssWide { .. }
not covered`, `error[E0599]: no variant named BorderWidth found for enum
Property`, or `error[E0432]: unresolved import` on `BorderShorthandValue`.
Code that matched a typed variant to find, say, every `orphans` declaration
compiles but no longer sees `orphans: inherit`.

**Fix:**

```rust
use otisk::style::css::{CssWideKeyword, Property};

// v2.7
match &decl.property {
    Property::Border(BorderShorthandValue::Components(b)) => border(b),
    Property::Border(BorderShorthandValue::CssWide(_)) => {}
    Property::Orphans(n) => orphans(*n),
    _ => {}
}

// v3.0
match &decl.property {
    Property::Border(b) => border(b),
    Property::Orphans(n) => orphans(*n),
    Property::CssWide { name: "orphans", keyword } => orphans_keyword(*keyword),
    _ => {}
}
```

**Do this:** add a `Property::CssWide { .. }` arm (or a wildcard) to every
exhaustive `match` on `Property`, unwrap `Property::Border` patterns, and
match `Property::CssWide { name, .. }` wherever a declaration's property is
identified by its variant and a CSS-wide keyword has to count.

| Input | v2.7 | Next release |
|---|---|---|
| `inherit` on a property that is not inherited by default (`orphans`, `box-shadow`, `flex`, …) | The initial value for most of them | The parent's value |
| `font: inherit` | Nothing (an earlier `font-size` or `font-weight` on the element stood) | Every longhand of `font` from the parent |
| `unset` on an inherited property (`color`, `letter-spacing`, …) | The initial value | The parent's value |
| `all: inherit \| initial \| unset` | Recorded, nothing reset | Every property but `direction` |
| `font-size: initial` with `em` lengths declared before it | The lengths resolved against the parent's size | Against the initial size |

### 9.16 The `font` shorthand resets what it leaves out, and loses to a later `font-size`

`font` now follows CSS Fonts 4 §2.8 against its longhands in both
directions. A `font-size` declared after `font` (later in the same
block, in a later or more specific rule, or `!important`) wins: the
compute pass used to re-apply the shorthand's size after the longhand,
so `font: 20pt serif; font-size: 10pt` rendered at 20pt. And a `font`
declaration resets every longhand it can set to its initial value
before applying the ones it carries, so an earlier or inherited
`font-weight`, `font-style`, `font-variant-*`, `font-stretch`,
`font-kerning`, `font-feature-settings` and the rest of the `font` row
no longer survive a shorthand that leaves them out (`line-height`
already did). `small-caps` and the `font-stretch` keywords in the
shorthand now apply instead of being ignored.

`FontShorthand` gained two fields to carry those keywords:

| Field (on `otisk::style::css::property::FontShorthand`) | Type |
|---|---|
| `font_variant_caps` | `Option<FontVariantCapsValue>`: `Some(SmallCaps)` for `small-caps` |
| `font_stretch` | `Option<FontStretchValue>`: the keyword's percentage |

The `public_api.snapshot` diff: 2 lines added, one per field. The
struct is not `#[non_exhaustive]`, so a struct literal that names
every field fails with `error[E0063]: missing fields font_stretch and
font_variant_caps`; add them, or end the literal with
`..Default::default()`. The corpus renders byte-identical.

| Input | v2.7 | Next release |
|---|---|---|
| `font: 20pt serif; font-size: 10pt` | 20pt | 10pt |
| `font-weight: 700; font: 12pt serif` (or `700` inherited) | 700 | 400 |
| `font-variant-caps: small-caps; font: 12pt serif` | `small-caps` | `normal` |
| `font: small-caps condensed 12pt serif` | caps and width ignored | `small-caps`, 75% width |

### 9.17 The table properties and `marker-side` inherit by default

`border-collapse`, `border-spacing`, `caption-side`, `empty-cells` (CSS
2.1 §17) and `marker-side` (CSS Lists 3) are inherited properties, and
an element that declares none of them now takes its parent's value, as
it already did for `inherit` and `unset`. `table-layout` is not
inherited and still starts at `auto`. No API changes; the
`ComputedStyle.table` and `ComputedStyle.marker_side` a style map
returns carry the inherited values.

The UA stylesheet (`UA_STYLESHEET`) gains `border-collapse: separate;
border-spacing: 0` on `table`, so an HTML `<table>` starts from those
values whatever its ancestors declare, as in browsers (which reset
`border-spacing` to `2px`). A `display: table` element that is not a
`<table>` inherits all four. The corpus renders byte-identical.

| Input | v2.7 | Next release |
|---|---|---|
| `.box { border-collapse: collapse }` around a `<div style="display: table">` | `separate` | `collapse` |
| `.box { border-spacing: 4pt }` around a `<div style="display: table">` | `0` | `4pt` |
| `table.outer { border-collapse: collapse }` with a `<table>` nested in a cell | `separate` | `separate` |
| `table.outer { caption-side: bottom }` with a captioned `<table>` nested in a cell | top | bottom |

## 10. v3.0 → v3.1: `<style>` elements apply, streams compressed, a memory limit and duplicate setters deprecated (2026-11-04)

Nothing is removed or renamed, so code written against v3.0 keeps
compiling. Seven items are `#[deprecated(since = "3.1.0")]`, following
[`docs/versioning.md`](./versioning.md) §6: they compile and behave
exactly as before, and each use site gets a warning naming the
replacement. They go in the next major. The `public_api.snapshot` does
not move, because it does not record deprecation.

### 10.1 What changed

| Item | Status | Replacement |
|---|---|---|
| `ResourceLimits::max_memory_bytes` | deprecated, no effect (it never had any) | none in the engine: bound memory in the host |
| `RenderOptions::preflight(self, PreflightLevel)` | deprecated | `EngineBuilder::with_preflight`, or assign `RenderOptions::preflight` |
| `RenderOptions::compress_objstm(self, bool)` | deprecated | `EngineBuilder::with_compress_objstm`, or assign the field |
| `RenderOptions::smart_quotes(self, bool)` | deprecated | `EngineBuilder::with_smart_quotes`, or assign the field |
| `RenderOptions::smart_dashes(self, bool)` | deprecated | `EngineBuilder::with_smart_dashes`, or assign the field |
| `RenderOptions::smart_numbers(self, bool)` | deprecated | `EngineBuilder::with_smart_numbers`, or assign the field |
| `otisk_layout::percent` (an empty module: its only function was crate-private) | deprecated, empty | none needed: percentage widths are resolved during layout |

Only the five setter **methods** are deprecated. The public fields with
the same names stay, undeprecated.

**Symptom:** `warning: use of deprecated field
'otisk_options::options::ResourceLimits::max_memory_bytes'`, or `use of
deprecated method 'otisk_options::options::RenderOptions::smart_quotes'`
(an error under `-D warnings`).

**Fix:**

```rust
// v3.0
let limits = ResourceLimits {
    max_pages: 10,
    max_memory_bytes: 50 * 1024 * 1024,
    max_render_seconds: 5,
    ..Default::default()
};
let opts = RenderOptions::default().smart_quotes(true);

// v3.1
let limits = ResourceLimits {
    max_pages: 10,
    max_render_seconds: 5,
    ..Default::default()
};
let engine = Engine::builder().with_smart_quotes(true).build()?;
// or, where a bare `RenderOptions` is what you need:
let opts = RenderOptions {
    smart_quotes: true,
    ..RenderOptions::default()
};
```

**Do this:** delete every `max_memory_bytes` assignment and set a memory
limit on the container or process instead; replace each
`RenderOptions::<name>(value)` call with `EngineBuilder::with_<name>(value)`
or a field assignment.

### 10.2 Behaviour changes

`ResourceLimits::max_data_url_bytes` is now the cap a render applies to
each `data:` URL. In v3.0 the field was read by nothing, and every
render applied the 64 MiB constant `DEFAULT_MAX_DATA_URL_BYTES`. The
default is still 64 MiB, so only a caller that set the field sees a
change.

| Input | v3.0 | v3.1 |
|---|---|---|
| `max_data_url_bytes` left at its default | 64 MiB cap | 64 MiB cap |
| `max_data_url_bytes: 1024`, a 2 KiB inline `data:` image | Image rendered | Image left out, `ImageLoadFailed` |
| `max_data_url_bytes: 128 << 20`, a 100 MiB inline `data:` image | Image left out | Image rendered |
| `max_memory_bytes` set to any value | No effect | No effect, and a deprecation warning |

`otisk-server` exposes neither limit: no environment variable or
request option sets them, so a server render always runs with the
defaults, and the server's behaviour does not change.

Every stream in the PDF is now really compressed. Up to v3.0 the
engine wrapped page content, fonts, images and ICC profiles in zlib
streams made of stored (uncompressed) blocks; v3.1 compresses them with
`miniz_oxide` at one pinned level. Nothing renders differently: every
stream inflates to the same bytes as before, and every other object is
unchanged. Only the file bytes move.

| Input | v3.0 | v3.1 |
|---|---|---|
| Size of the 433-document test corpus | 39.1 MB | 12.8 MB |
| `examples/book` | 5.9 MB | 1.5 MB |
| `examples/brand-brochure` (FOGRA39 output intent) | 1.21 MB | 0.88 MB |
| Same input, same version, native or wasm | byte-identical | byte-identical |
| Same input, v3.0 against v3.1 | | different bytes, same content |

`otisk::pdf::deflate::encode` keeps its signature and still returns a
zlib stream that inflates to its input, but the stream is now
compressed, so it is shorter and its bytes differ from v3.0's.

**Do this:** nothing, unless you compare rendered PDFs byte for byte
against files produced by v3.0 (a cache key, a golden file). Regenerate
those once; determinism within one version is unchanged
([`docs/versioning.md`](./versioning.md) §3).

Percentage and `calc()` widths now come from the layout pass alone, so
some documents lay out differently, each time closer to what a browser
does. Up to v3.0 a second pass rewrote every block's percentage width
after layout, against the parent's border box, without moving the
box's contents or siblings. v3.1 drops that pass; a `calc(p% + length)`
width is laid out at its exact length instead.

| Input | v3.0 | v3.1 (and Chrome) |
|---|---|---|
| `width: 50%` in a 400pt parent with 50pt side padding | 250pt, overflows the padding | 200pt |
| three `width: 50%` flex items in a 300pt row | 150pt each, overlapping | 100pt each |
| `position: absolute; width: 50%` in a 400pt box with a 20pt border | 220pt | 200pt |
| `width: calc(50% + 20pt)` flex item in a 400pt row, then a sibling | sibling starts at 200pt, under the box | sibling starts at 220pt |
| `width: calc(50% - 5pt)` grid item spanning a 260pt grid area of a 400pt grid | 215pt (against the grid's border box) | 125pt (against its grid area) |
| `<img style="height: 50%">` in an auto-height table cell | stretched to the cell width | intrinsic size |
| `<img style="max-height: 50%">` as an item of a 100pt-tall flex row | ignored | 50pt |

In the test corpus two documents move: a `width: 100%` panel inside a
padded box loses 40pt of overflow, and a `width: 50%` box inside a
padded one narrows by 9pt.

**Do this:** nothing. Check documents that put a percentage width
inside a padded or bordered box: they now match the browser preview.

A render now reads the document's `<style>` elements, in document
order, before the `css` argument (so `css` wins a tie). Up to v3.0 only
`css` applied: a `<style>` in `<head>` was ignored and a `<style>` in
`<body>` printed its CSS as page text. `<link rel="stylesheet">` is still
not fetched; it now raises the info-level `W0040`.

| Input | v3.0 | v3.1 |
|---|---|---|
| CSS only in a `<style>` element, `css` empty | unstyled | styled |
| `<style>` with browser-only rules, print CSS passed as `css` | `css` only | both; `css` wins a tie |
| `<style media="screen">` | ignored | ignored |
| `<style>` in `<body>` | its CSS printed as text | applies, prints nothing |
| `<link rel="stylesheet" href="a.css">` | ignored, silently | ignored, `W0040` (Info) |

**Do this:** look for templates that keep browser-only styling (a grey
page background, a shadow, preview padding) in a `<style>` element and
pass their print CSS as `css`. Put those rules in
`<style media="screen">` or take them out of the document.

In `@otisk/preview`, `margin_mm` is optional on every export. A number
overrides `@page { margin }`, as before; `null` or `undefined` leaves the
margins to `@page`, and to 25 mm when it sets none. In Rust the five
`[cfg=bindgen]` signatures take `Option<f32>`; a Rust caller of those
exports wraps its number in `Some(...)`.

**Do this:** nothing in JavaScript. To let the document's `@page` rule
decide, pass `null`.

## 11. v3.1 → v3.2: duplicate render methods deprecated, named pages (2026-11-12)

Nothing is removed or renamed, so code written against v3.1 keeps
compiling. Four items are `#[deprecated(since = "3.2.0")]`, following
[`docs/versioning.md`](./versioning.md) §6: they compile and behave
exactly as before, and each use site gets a warning naming the
replacement. They go in the next major. The `public_api.snapshot` does
not move, because it does not record deprecation.

### 11.1 What changed

`Engine` had seven render methods: three PDF and four raster. The PDF path
keeps two: `render`, the short form most callers want, and
`render_with_failure_diagnostics`, which also reports what a failed render
raised before it died. `render` is that method with the failure's
diagnostics dropped, so the two return the same bytes and the same error.
The raster path keeps one entry point,
`render_page_rgba_bounded_with_failure_diagnostics`, which reports the
render's diagnostics on success and on failure. The other four forward to
these and are deprecated:

| Item | Status | Replacement |
|---|---|---|
| `Engine::render_with_preflight(&self, &str, &str) -> Result<(RenderResult, PreflightReport), RenderError>` | deprecated | `Engine::render`; failed rules arrive as a `W0032 PreflightFindings` diagnostic at `PreflightLevel::Warn` and as `RenderError::Preflight` (the report as JSON) at `PreflightLevel::Fail` |
| `Engine::render_page_rgba(…, page_index, scale) -> Result<RasterPage, RenderError>` | deprecated | `Engine::render_page_rgba_bounded_with_failure_diagnostics(…, page_index, scale, u64::MAX)`, then `.page` |
| `Engine::render_page_rgba_with_diagnostics(…, page_index, scale) -> Result<RasterPreview, RenderError>` | deprecated | `Engine::render_page_rgba_bounded_with_failure_diagnostics(…, page_index, scale, u64::MAX)` |
| `Engine::render_page_rgba_bounded(…) -> Result<RasterPreview, RasterError>` | deprecated | `Engine::render_page_rgba_bounded_with_failure_diagnostics`; the `RasterError` is `FailedRaster::error` |

No type is deprecated. `FailedRaster` is the raster path's error type;
`RasterError` stays as the `error` field inside it.
`From<FailedRaster> for RasterError` keeps the error and drops the list.

**Symptom:** `warning: use of deprecated method
'otisk::Engine::render_with_preflight'`, or the same for
`render_page_rgba`, `render_page_rgba_with_diagnostics` or
`render_page_rgba_bounded`.

**Fix:**

```rust
// v3.1
let (result, report) = engine.render_with_preflight(html, css)?;
let page = engine.render_page_rgba(html, css, 0, 2.0)?;
let preview = engine.render_page_rgba_with_diagnostics(html, css, 0, 2.0)?;
match engine.render_page_rgba_bounded(html, css, 0, 2.0, budget) {
    Ok(preview) => show(preview),
    Err(RasterError::TooManyPixels { .. }) => lower_resolution(),
    Err(e) => fail_raster(e),
}

// v3.2
let result = engine.render(html, css)?; // failed rules: W0032 or RenderError::Preflight
let page = engine
    .render_page_rgba_bounded_with_failure_diagnostics(html, css, 0, 2.0, u64::MAX)?
    .page;
let preview =
    engine.render_page_rgba_bounded_with_failure_diagnostics(html, css, 0, 2.0, u64::MAX)?;
match engine.render_page_rgba_bounded_with_failure_diagnostics(html, css, 0, 2.0, budget) {
    Ok(preview) => show(preview),
    Err(failure) => {
        log_all(&failure.diagnostics); // new: what the render raised first
        match failure.error {
            RasterError::TooManyPixels { .. } => lower_resolution(),
            e => fail_raster(e),
        }
    }
}
```

The `?` in the two unbudgeted raster lines needs a function whose error
type takes a `FailedRaster` (a `Box<dyn Error>`, say). The deprecated
unbudgeted methods reported an out-of-range page as
`RenderError::ResourceLimit("page_index N out of range (document has M page(s))")`;
the replacement reports it as `RasterError::PageOutOfRange` with the
same sentence as its `Display`.

`render_with_preflight` also returned the whole `PreflightReport` on a
successful render. Its failed rules are on the render's own result (the
`W0032` diagnostic at `Warn`, `RenderError::Preflight` at `Fail`), so a
caller that only checked for failures loses nothing. Its advisory
`warnings` (today only the `-shallow` note that the XMP identification
schema could not be read) have no replacement yet; if you rely on them,
keep the deprecated call. What replaces them is to be settled before 4.0
(GH #183).

**Do this:** call `render` where you called `render_with_preflight`. For
the raster methods, rename each call to
`render_page_rgba_bounded_with_failure_diagnostics`, add `u64::MAX` as the
budget where the old call had none, take `.page` where you used
`render_page_rgba`, and match on `failure.error` where you matched on the
error.

### 11.2 Behaviour changes

The Rust methods, deprecated or not, report exactly what they reported in
v3.1. One string changes in `@otisk/preview`: the plain `render_page_rgba`
export (free and on `OtiskEngine`) now goes through the engine's budgeted
raster method, so for a page whose device dimensions are degenerate or over
the 20 000 px per-axis cap it throws `raster page dimensions are degenerate
or exceed the per-axis cap` (it threw `… exceed the cap` before), the same
sentence `render_page_rgba_bounded` has always carried. Only a caller that
compared the thrown text sees the change.

### 11.3 Named pages (#188)

`@page <name>` rules (CSS Paged Media 3 §3.3) and the `page` property now
work: one document can hold pages of different sizes, margins, bleed and
marks. Before 3.2 a named `@page` rule was dropped with a parse warning and
`page` was parsed and ignored.

New public items (additions; listed because a struct literal or an
exhaustive `match` notices them):

| Item | Note |
|---|---|
| `ParsedPageRule.name: Option<String>` | the page name of `@page <name>`; build rules with `..ParsedPageRule::default()` |
| `Page.name: Option<String>` | the used page name of each laid-out page; build pages with `..Page::default()` |
| `PageWarning::NamedPageContentOverflow { page_index_1_based, page_name }` | `PageWarning` is not `#[non_exhaustive]`: an exhaustive `match` needs an arm (or `_`) |
| `DiagCode::NamedPageContentOverflow` (`W0041`) | text set past a page smaller than the largest named page |
| `otisk_page::at_page::{resolve_named_page_geometry, resolve_named_page_marks_bleed, resolve_named_page_background_color, resolve_named_page_art_inset, resolve_named_page_crop_inset, named_page_strip_size}`, `otisk_page::margin_box::resolve_margin_boxes_for_named_page` | the per-page resolvers with a page name; the unnamed functions are unchanged |

**Behaviour changes:**

- A document that sets `page: <name>` now gets a forced page break where
  the used page name changes between sibling blocks (§3.2), even without a
  matching `@page <name>` rule.
- A document with named pages is laid out at the size of the largest named
  page it uses, and each page then gets its own geometry. Flowing content on
  a smaller page (text with no set width, a named box running over several
  pages) wraps and breaks at the larger size; text set past such a page is
  reported as `W0041`. A block sized to its page (a business card side, a
  cover) is exact.
- A document without `page` and without named `@page` rules renders byte
  for byte as in 3.1.

**Do this:** nothing, unless you build `Page` or `ParsedPageRule` with struct
literals (add `..Default::default()`) or match `PageWarning` exhaustively (add
an arm for `NamedPageContentOverflow`).

## 12. v3.2 → v3.3: layout report, every page as an image (2026-11-12)

Nothing is deprecated, removed or renamed, and a PDF renders byte for byte
as in 3.2. Code written against v3.2 keeps compiling unless it matches
`RenderError` exhaustively, which `#[non_exhaustive]` already rules out.

New public items (all additions):

| Item | Note |
|---|---|
| `otisk::layout_report::{LayoutQuery, LayoutReport, ElementLayout, ElementStatus, ReportPage}` | the layout report (`otisk.layout/1`) |
| `Engine::layout_report`, `Engine::layout_report_with_failure_diagnostics` | build a report for caller-named element ids |
| `RenderError::LayoutReportTooLarge` | a query over `LayoutQuery::MAX_IDS` ids or a report over `MAX_REPORTED_LINES` lines |
| `otisk_page::layout_probe::{BoxFragment, LayoutRect, LineBox, Overflow, LayoutReason}` | the measured shapes the report is built from |
| `RasterDocument`, `Engine::raster_document_with_failure_diagnostics` (`raster-preview`) | lay out once, paint any page; `render_page_rgba_bounded_with_failure_diagnostics` is built on it and paints the same pixels |

**`otisk-server` (HTTP surface revision stays 2):**

- `options.pages`, `options.width_px`, `options.height_px` on `png` / `jpeg`
  renders; `format: "layout"` with `options.layout.ids`. Sent with a format
  that does not use them, each is an `option_ignored` diagnostic, as the
  other raster options are.
- New response shapes: `application/zip` for `options.pages`, and
  `{ "pages": [...] }` for it with `store_output`.
- New refusals: `413 layout_report_too_large`, and `413 raster_too_large`
  also for the selected pages together (`OTISK_MAX_RASTER_TOTAL_PIXELS`).
- Every PNG and JPEG now embeds the sRGB ICC profile, so the bytes of a
  raster differ from 3.2 while its pixels do not. A caller that compared
  raster bytes against a 3.2 baseline needs a new baseline.

**Do this:** nothing, unless you pin raster bytes (see above).

## 13. v3.3 → v3.4: per-line highlight strips, layout report in the preview (2026-11-19)

Nothing is deprecated, removed or renamed. Code written against v3.3 keeps
compiling unless it matches `Property` exhaustively or builds a
`ComputedStyle` with a struct literal: both gain a member, which
[`docs/versioning.md`](./versioning.md) §2 counts as breaking and which ships
in a minor, as `Property::GapShorthand` did in 2.5.4.

New public items (all additions):

| Item | Note |
|---|---|
| `otisk_style::css::property::InlineDecorationLayerValue::{Line, Block}` | the value of `-gs-inline-decoration-layer` |
| `Property::InlineDecorationLayer` | the property itself (`Property` is not `#[non_exhaustive]`) |
| `ComputedStyle.inline_decoration_layer` | its computed value, inherited, initial `Line` |
| `otisk_wasm::layout_report` / `layoutReport`, `OtiskEngine::layout_report` / `layoutReport` (`bindgen`) | the layout report (`otisk.layout/1`) in `@otisk/preview` |

**`otisk-server` (HTTP surface revision stays 2):** no change to routes,
fields or error codes. Its renders change only as the engine's output does
(below), and it no longer grows its heap by the fonts of every render.

**`@otisk/preview`:** a document nested deeper than 128 levels is refused
with `resource limit exceeded: DOM nesting depth N exceeds the 128 limit`
(native builds keep 1024). The bundle is 4.13 MB gzip instead of 4.92 MB.

**Output changes**, all of them only for a document with a decorated inline
element (an inline box with a background or a visible border) or a line that
straddles a page break: an inline span's `border-radius` is drawn, a padded
span's box reaches its last glyph, strips follow `text-align` and bidi
reordering, shrink-to-fit boxes count a decorated span's horizontal padding
at a line edge, and a line that runs past the bottom of a page moves to the
next one. The CHANGELOG's 3.4.0 entry lists them all.

**Do this:** add an arm for `Property::InlineDecorationLayer` if you match
`Property` exhaustively, and `..Default::default()` if you build
`ComputedStyle` with a struct literal. If you pin PDF or raster bytes of
documents with decorated inline spans or long flowing text, take new
baselines.

## 14. v3.4 → v3.5: transforms in print and preview, `text-box-trim`, transparent preview (2026-11-28)

Nothing is deprecated, removed or renamed. Code written against v3.4 keeps
compiling unless it matches `Property` exhaustively or builds a
`ComputedStyle` with a struct literal: both gain members, which
[`docs/versioning.md`](./versioning.md) §2 counts as breaking and which ship
in a minor, as in 3.4.

New public items (all additions):

| Item | Note |
|---|---|
| `otisk_style::css::property::{TextBoxTrimValue, TextBoxOverEdge, TextBoxUnderEdge, TextBoxEdgeValue}` | the values of `text-box-trim` and `text-box-edge` |
| `Property::{TextBox, TextBoxTrim, TextBoxEdge}` | the properties (`Property` is not `#[non_exhaustive]`) |
| `ComputedStyle.text_box_trim`, `ComputedStyle.text_box_edge` | their computed values |
| `FontFace::cap_height_pt` | OS/2 `sCapHeight`, the ascent when a face has none |
| `otisk_svg::fit_root_to_view_box`, `otisk_svg::viewport_draw_rect`, `SvgViewport::draw_rect_in` | where an `<svg>`'s `viewBox` lands in its laid-out box |
| `raster::Backdrop::{Paper, Transparent}`, `raster::render_page_on`, `EngineBuilder::with_raster_backdrop` (`raster-preview`) | a raster on a transparent background, straight RGBA |
| `OtiskEngine.setTransparentBackground(bool)` (`bindgen`) | the same in `@otisk/preview` |

**`otisk-server` (HTTP surface revision stays 2):** no change to routes,
fields or error codes. Its renders change only as the engine's output does
(below).

**`@otisk/preview`:** pages with `transform`, `opacity`, `mix-blend-mode`,
CSS masks or `clip-path: polygon()` now look as they print; they used to be
drawn upright, opaque and unblended. A host that drew its own workaround for
any of these (a second render, a CSS rotation over the canvas) can drop it.
The preview painter adds 6.7 KB gzip to the bundle.

**Output changes**, all of them only for a document with a `transform`, an
`<svg>` whose size comes from layout, `opacity` in an `overflow: hidden`
box, or `mix-blend-mode` next to a clip: a transform turns the element's
descendants too and composes in CSS order, `skew()` and `matrix()` are
applied as CSS defines them, gradients and tiled backgrounds turn with their
box, and an `<svg>` maps its `viewBox` into its box. The CHANGELOG's 3.5.0
entry lists them all.

**Do this:** add arms for `Property::{TextBox, TextBoxTrim, TextBoxEdge}` if
you match `Property` exhaustively, and `..Default::default()` if you build
`ComputedStyle` with a struct literal. If you pin PDF or raster bytes of
documents with transforms or layout-sized SVGs, take new baselines.

## 15. v3.5 → v3.6: opacity groups, Gaussian `box-shadow`, `filter: blur()` (2026-11-30)

Nothing is deprecated, removed or renamed. Code written against v3.5 keeps
compiling unless it builds one of the structs below with a struct literal:
they gain `pub` fields, which [`docs/versioning.md`](./versioning.md) §2
counts as breaking and which ship in a minor, as in 3.4 and 3.5.

New public items (all additions):

| Item | Note |
|---|---|
| `otisk_layout::blur` (`gaussian_blur`, `shadow_plane`, `shadow_extent`, `ShadowShape`, `RoundedBox`, …) | the one Gaussian and shadow coverage plane both backends use |
| `ShadowFragment.{inset, clip}`, `ShadowClip` | an inset shadow and the box a shadow is cut against |
| `BoxShadow.inset`, `BoxShadowValue.inset` | the `inset` keyword |
| `BlendGroup.{alpha, blur_sigma}`, `BlendGroupStream.alpha` | `opacity` and `filter: blur()` as groups |
| `otisk_pdf::pdf::shadow::{shadow_shape, shadow_bitmap_rect, shadow_density, encode_rgba_image, SHADOW_DENSITY, SHADOW_DENSITY_LARGE}`, `content::filter_image_name` | PDF placement of blurred shadows and blurred groups |
| `DiagCode::FilterBlurNotRasterised` (`W0042`) | a blur drawn sharp in the PDF |
| `raster::{RasterGroup, render_blur_group, MAX_GROUP_LAYER_BYTES}` (`raster-preview`) | a blurred group painted alone |

**`otisk-server` (HTTP surface revision stays 2):** no change to routes,
fields or error codes. Its renders change as the engine's output does, and
a render's diagnostics may include `W0042`.

**`@otisk/preview`:** semi-transparent elements, shadows and blurred
elements now look as they print, which is as a browser draws them.

**Output changes**, only for a document with `opacity` below 1 where the
element's content overlaps, a blurred `box-shadow`, an `inset` shadow, or
`filter: blur()`: the element fades as one piece, the shadow is a Gaussian
that takes its colour's alpha and follows rounded corners, and a blurred
element is an image in the PDF (its text not selectable). A hyphenated
paragraph that ended on a line holding only a short word fragment now breaks
differently (#223). The CHANGELOG's 3.6.0 entry lists them all.

**Do this:** add the new fields if you build `ShadowFragment`, `BoxShadow`,
`BoxShadowValue`, `BlendGroup` or `BlendGroupStream` with a struct literal.
If you pin PDF or raster bytes of documents with any of the above, take new
baselines. If you used an SVG or a second render to fake a shadow or a blur,
you can drop it.

## 16. v3.6 → v3.7: open source, line widths, inline margins, Czech hyphenation, limits (2026-12-29)

Nothing is deprecated or renamed. What needs your attention is the output:
text can break differently, and a document that nests without end is refused.

**Upgrade the server and `@otisk/preview` together.** Lines break
differently in 3.7, so a preview from one version does not match a PDF from
the other.

**Where to get it.**

| | Address |
|---|---|
| CLI image | `ghcr.io/contember/otisk:3.7.0` |
| Server image | `ghcr.io/contember/otisk-server:3.7.0` |
| Linux binaries, `x86_64` and `aarch64` | [releases page](https://github.com/contember/otisk/releases) |
| Browser | `@otisk/preview@3.7.0`, the same name as before |

The images are `linux/amd64`. The licence is now Apache-2.0.

### 16.1 Documents to compare before you switch

Render them with both versions and look at the line breaks and the number of
pages.

| Document | What changes | What to do |
|---|---|---|
| Czech text with `hyphens: auto` | words break at other points | Read the paragraphs again. For a break you don't want, set `hyphens: manual` on the word and place `&shy;` yourself. |
| Left, right or centred text that filled its box | a line that hung over the edge now breaks earlier | If you made the box narrower to make up for it, undo that. |
| Horizontal `margin` on a `<span>` or an `inline-block` | it takes its room; it used to be ignored | Remove margins that were there with no effect, and the padding or spaces that stood in for them. |
| Boxes sized to their content (floats, flex items, table cells) with an `inline-block`, an image or an SVG inside | the box is as wide as all of its content | Remove widths you set by hand to make up for it. |
| A cell or row with a word wider than itself | one empty line less | Nothing. |
| Absolutely positioned boxes divided between pages | no part is lost and no line is cut; there can be a page more | Give the box a page of its own if it should stay whole. |

If you pin PDF or raster bytes, take new baselines.

### 16.2 What is refused or left out

| Input | Result |
|---|---|
| CSS nested more than 64 levels (parentheses or at-rule blocks) | the render fails with `ResourceLimit` |
| A selector with more than 256 combinators | the render fails with `ResourceLimit` |
| An SVG nested more than 64 levels, in a loop, with a selector of more than 256 combinators, too much work, or over 64 MiB when unpacked | the SVG is left out, warning `W0020` |

CSS written by hand stays far below this; look at generated CSS and SVGs.
`--strict` turns `W0020` into a failed build. The other way round, `W0033`
no longer appears for text that is not justified, so a `--strict` build may
pass where it used to fail.

**`otisk-server` (HTTP surface revision 2 → 3):** the two refusals of CSS
above are a `500 engine_error` with a message that starts "resource limit
exceeded". A request with such CSS used to succeed, which is why the revision
moves. Routes, fields and error codes do not change. If your client compares
`http_surface_revision` at startup, set it to 3 together with the upgrade.

**`@otisk/preview`:** the same refusals are thrown as errors, and the module
keeps working after them. The limit on nested elements stays at 128.

**Documents from strangers:** these limits do not bound memory, nor the time
an SVG takes. Render such documents in a process with limits of its own.

### 16.3 Rust code

If you only build an `Engine` and call `render`, nothing here concerns you.
Three changes can stop other code from compiling. They are in a minor under
the exception in [`docs/versioning.md`](./versioning.md) §2.3.

**The fragments in `InlineLayout.inline_block_fragments` are in an `Arc`.**
Wrap what you put in, and clone what you take out to own it:

```rust
// 3.6
layout.inline_block_fragments.insert(id, fragment);
let owned: Option<InlineBlockFragment> = layout.inline_block_fragments.remove(&id);

// 3.7
layout.inline_block_fragments.insert(id, Arc::new(fragment));
let owned: Option<InlineBlockFragment> =
    layout.inline_block_fragments.remove(&id).map(Arc::unwrap_or_clone);
```

**`Stylesheet` has two new fields.** Fill the rest from the default:

```rust
// 3.6: every field named
let sheet = Stylesheet { rules, /* … */ custom_properties };

// 3.7
let sheet = Stylesheet { rules, ..Default::default() };
```

If you parse a stylesheet yourself, check both fields afterwards: when one of
them is `true`, the sheet is incomplete and should not be rendered.

**The `usvg` types in `otisk::svg` come from `otisk-usvg`.** The engine now
has its own copies of `usvg` and `resvg`, named `otisk-usvg` and
`otisk-resvg`, and their types are not those of the published crates. If you
work with `SvgDocument.tree` or with what `build_options` returns, change the
dependency; the library is still called `usvg`, so your code stays the same:

```toml
# 3.6
usvg = "0.47"

# 3.7
usvg = { package = "otisk-usvg", git = "https://github.com/contember/otisk", tag = "v3.7.0" }
```

The same goes for `resvg` (`package = "otisk-resvg"`) if you render such a
tree with it.

All the changes:

| Item | Note |
|---|---|
| `Stylesheet.{nests_too_deep, selector_too_long}` | new fields: break a struct literal |
| `InlineLayout`'s `inline_block_fragments` | the values are `Arc<InlineBlockFragment>`, type `InlineBlockFragments` |
| `SvgError::TooDeep`, `From<usvg::Error> for SvgError` | an SVG past the limits (`SvgError` is `#[non_exhaustive]`) |
| `otisk_style::css::nesting::{MAX_CSS_NESTING, MAX_SELECTOR_COMBINATORS, nests_too_deep, has_too_many_combinators}` | the limits, to check CSS before a render |
| `EngineInlineMeasurer::{with_deadline, timed_out}`, `InlineMeasurer::out_of_time`, `LayoutDeadline` | the time limit inside layout; the trait method has a default |

`otisk_svg::build_options`, which takes no resolver, no longer opens an
image's `href` as a file: use `build_options_with_resolver`.

The crates are not on crates.io. Point the git dependency at the tag:

```toml
otisk = { git = "https://github.com/contember/otisk", tag = "v3.7.0" }
```

**Do this:** change the image address, move the server and the preview to
3.7.0 in one step, compare the documents of §16.1, and look for new `W0020`
warnings.

## 17. v3.7 → v3.8: a smaller download for the browser (2026-12-29)

Nothing is deprecated, removed or renamed, and what a document looks like does
not change. Code written against v3.7 keeps compiling, and an
`import … from "@otisk/preview"` keeps working as it is.

New public items (all additions):

| Item | Note |
|---|---|
| `@otisk/preview/slim`: `withData`, `supplyData`, `dataFileNames`, `MissingDataError` | the same exports as `@otisk/preview`, without its data files |
| `otisk::asset::data::{DataItem, SupplyError, supply, watch, LEFT_OUT}` | the data files of an `external-data` build |
| `external-data` (feature of `otisk-wasm` and `otisk`) | leaves those files out of a wasm module; no effect on a native target |
| `IccProfile::bytes_or_empty`, `FontFace::shape` | used by the engine itself |
| `FontProvider::passes_over` | a trait method with a default |

**`otisk-server` (HTTP surface revision stays 3):** no change to routes,
fields or error codes.

**Whether to switch to `@otisk/preview/slim`.** It pays off where the download
matters: `examples/invoice` needs 2.89 MB instead of 4.07 MB (gzip). In
return you serve the data files and write the loader that fetches them, and
the first render of a page or worker lays the document out twice. If your
loader lists the files by name, check that list with every upgrade. The entry
has not been tried in Firefox and Safari. The
[package README](../crates/otisk-wasm/npm/README.md) has the steps.

**Do this:** nothing. The unpacked npm package is about 10 MB larger; the
module `@otisk/preview` downloads is not.

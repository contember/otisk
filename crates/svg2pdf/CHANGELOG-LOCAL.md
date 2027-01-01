# `crates/svg2pdf/` — local modification log

This file tracks engine-local modifications applied on top of the
upstream `github.com/typst/svg2pdf` source tree, per Apache-2.0 §4(b).
Upstream's own release notes are preserved verbatim in `CHANGELOG.md`.

Each entry below answers the question: *if a maintainer ran
`git diff <upstream-sha>..HEAD -- crates/svg2pdf/` what would they see,
and why?*

## Unreleased, on top of v0.14.0-vendored.4

* `src/render/text.rs` (`fill_fonts`): the tree of an `ImageKind::SVG`
  image is walked once, as one of the node's `subroots`. The explicit
  `Node::Image` arm walked it a second time, so the time doubled with
  every SVG image inside another. The walk only fills sets, so the output
  is unchanged.
* `src/render/image.rs`, `src/util/context.rs`, `src/lib.rs`: a
  four-component (CMYK, YCCK) JPEG keeps its four components. Upstream tags
  it `/DeviceRGB`, because `image` decodes it to RGB. It is now `/ICCBased`
  with the profile the caller lists in
  `ConversionOptionsExt::cmyk_jpeg_profiles`, or `/DeviceCMYK` without one,
  and has an inverting `/Decode` when the file stores inverted samples
  (`otisk-jpeg` decides). Other images are written as before.

## v0.14.0-vendored.4 (2026-11-02)

Shrinks the `vendored.2` (Issue 264) patch; no new behaviour. Still
based on upstream commit `6e59bef`. Closes otisk issue #122 for the
fork.

### Removed public API

* **`ConversionOptionsExt::glyph_use_callback`**. The engine always
  set it to `None`: it harvests SVG glyph usage through
  `collect_glyph_usage`, which takes its callback directly.
  `Context::new_with_ext` now runs `fill_fonts` without a callback,
  the same as `Context::new`.
* **`to_pdf_with_ext`**. It had no callers; the engine only embeds
  SVGs as chunks (`to_chunk` / `to_chunk_with_ext`).

`ConversionOptionsExt` (with `base` and `external_fonts`),
`ExternalFont`, `GlyphUseEvent`, `collect_glyph_usage` and
`to_chunk_with_ext` are unchanged, as is the `fill_fonts` callback
parameter `collect_glyph_usage` uses.

### Tests / verification

* No output change: the engine passed `glyph_use_callback: None`, so
  `fill_fonts` already ran without a callback on the emit path. The
  otisk render corpus is byte-identical before and after.

## v0.14.0-vendored.3 (2026-06-06)

Third non-trivial local patch on top of `v0.14.0-vendored.2` (still
based on upstream commit `6e59bef`). Closes otisk Issue 336 (Prince 16
parity audit) — negative SVG `stroke-dashoffset` emitted a negative
PDF dash phase.

### Background

PDF 32000-1 §8.4.3.6 requires the dash phase operand of the `d`
operator to be non-negative, and Chrome's PDF viewer rejects negative
phases in practice. Negative `stroke-dashoffset` is valid SVG, and
usvg 0.47 validates the dash *array* (rejecting negative entries) but
passes the dash *offset* through unclamped — so
`stroke-dashoffset="-7"` with `stroke-dasharray="10 5"` produced a
literal `[10 5] -7 d` in the content stream.

### Source-code modifications

* `src/render/path.rs` (`stroke`, the dasharray arm of the dash-
  pattern emit, ~line 204): instead of forwarding
  `stroke.dashoffset()` verbatim into `set_dash_pattern`, the phase
  is normalized into the dash period:

  ```rust
  let sum: f32 = dasharray.iter().sum();
  let phase = if sum > 0.0 && sum.is_finite() && stroke.dashoffset().is_finite() {
      stroke.dashoffset().rem_euclid(sum)
  } else {
      0.0
  };
  let phase = if phase >= sum { 0.0 } else { phase };
  ```

  Dash patterns are periodic, so `rem_euclid` against the period sum
  is visually identical for any offset and guarantees
  `0.0 <= phase < sum` (the second binding folds the float-rounding
  edge where `rem_euclid` returns exactly `sum` back to `0.0`).
  Non-finite offsets / degenerate dash sums clamp to `0.0`, matching
  the `set_dash_pattern(vec![], 0.0)` reset in the no-dasharray arm.
  Non-negative offsets within one period (`0 <= offset < sum`, the
  overwhelmingly common case) round-trip unchanged, so existing
  output without negative offsets is byte-identical.

Every touched line carries a
`// otisk local patch (v0.14.0-vendored.3, Issue 336): ...`
comment so a future upstream-sync can locate and review the diff.

### Upstreaming path

This is a self-contained one-function correctness fix against the PDF
spec — a good candidate for a standalone upstream PR against
`github.com/typst/svg2pdf` independent of the larger
`ConversionOptionsExt` RFC from `vendored.2`. Tracked on the Issue
267 upstream-carry line in the otisk STATUS ledger.

### Tests / verification

* otisk integration tests added under Issue 336
  (`crates/otisk/tests/issue_336_svg_dash_phase_clamp.rs`):
  negative offset `-7` against `[10 5]` pins `[10 5] 8 d`
  (`rem_euclid(-7, 15) = 8`) and asserts no negative phase reaches
  any `d` operator; a positive-offset control (`3`) pins `[10 5] 3 d`
  unchanged; an end-to-end engine render with a negative-offset SVG
  `<img>` asserts the clamped phase in the inflated content streams.
* `cargo test -p svg2pdf` (vendored smoke) still passes.
* Existing SVG fixtures contain no `stroke-dashoffset`, so the
  visual-regression and wasm_parity corpora are byte-identical.

## v0.14.0-vendored.2 (2026-05-27)

Second non-trivial local patch on top of `v0.14.0-vendored.1` (still
based on upstream commit `6e59bef`). Closes otisk Phase 9 Issue 264
(DEVIATIONS 258.B) — cross-pipeline font-subset dedup between the
engine's HTML body-text path and svg2pdf's SVG `<text>` embed_text
path.

### Background

When the same face appears in both HTML body text (subsetted by the
engine's `pdf::subset::subset_all_fonts`) AND inside an SVG `<text>`
(subsetted by svg2pdf's `render::text::write_font` against its own
`GlyphRemapper`), the resulting PDF ships TWO subsets for that face:
two `FontDescriptor` entries, two `FontFile2` streams. The subsets
overlap heavily but are not deduplicated at the subsetter level —
wasting ~30-150 KB per face per document depending on overlap.

Closing the gap requires svg2pdf to (a) tell the engine which glyphs
the SVG path uses (so the engine's union subset is complete) and
(b) hand its emit responsibility off to the engine for any face the
engine takes ownership of. Both directions are added below as opt-in
callbacks — when neither is wired the produced chunk is byte-
identical to `v0.14.0-vendored.1`.

### New public API surface

Three additions in `src/lib.rs` (all gated behind `#[cfg(feature =
"text")]`):

1. **`ConversionOptionsExt`** — non-`Copy` extension struct carrying:
   * `base: ConversionOptions` — the legacy options forwarded
     verbatim.
   * `glyph_use_callback: Option<Box<dyn FnMut(GlyphUseEvent<'_>)>>` —
     fires once per (face, glyph, text) tuple encountered during
     `fill_fonts` (observational; the chunk emit is unaffected).
   * `external_fonts: Option<BTreeMap<fontdb::ID, ExternalFont>>` —
     per-face handoff. When a face's ID is keyed here:
       * svg2pdf substitutes `ExternalFont::type0_ref` for the
         locally-allocated font Ref. The Form XObject's
         `/Resources /Font /F<n>` therefore points at the
         engine-managed font dict directly.
       * svg2pdf applies `ExternalFont::gid_remap(orig_gid)` to
         compute the CID written into each `show` operator. The
         engine's `GlyphRemapper` becomes the source of truth for
         that face's CID space.
       * `write_global_objects` SKIPS the per-font emit for the
         face (no duplicate `FontDescriptor` / `FontFile2` /
         `ToUnicode` indirect objects). The engine has already
         emitted them against `type0_ref`.

2. **`GlyphUseEvent<'a>`** — payload of the glyph-use callback.
   Non-exhaustive struct carrying `face_id: fontdb::ID`,
   `face_data: &'a [u8]`, `face_index: u32`,
   `original_glyph_id: u16`, `text: &'a str`. Enough surface for
   the engine to (a) identify the face against its own
   `Vec<Arc<FontFace>>` and (b) extend its per-face
   `combined_used: BTreeSet<u16>` + `combined_codepoints: BTreeMap<u16, u32>`
   pre-subset.

3. **`ExternalFont`** — non-`Clone` per-face handoff: `type0_ref: Ref`
   + `gid_remap: Box<dyn Fn(u16) -> Option<u16>>`. The engine
   constructs one entry per face per `to_chunk_with_ext` call.

Three new entry points (additive — every legacy `to_chunk` /
`to_pdf` caller continues to work byte-identically):

* **`to_chunk_with_ext(tree, ext) -> Result<(Chunk, Ref)>`** —
  extended counterpart of `to_chunk`. Default `ext`
  (`ConversionOptionsExt::default()`) is the pre-Issue-264 fast path
  and produces byte-identical chunks to `to_chunk`.
* **`to_pdf_with_ext(tree, ext, page_options) -> Result<Vec<u8>>`** —
  counterpart of `to_pdf`.
* **`collect_glyph_usage(tree, callback) -> Result<()>`** —
  lightweight side-door for engines that want to harvest (face,
  glyph) tuples WITHOUT running the full chunk-emit pipeline. The
  engine wires this BEFORE its own subsetter runs so SVG-side
  glyph requests join the union before subset bytes are produced.

### Source-code modifications

* `src/lib.rs` — added the three public surfaces above plus their
  helper structs / forward functions. The legacy `to_chunk` and
  `to_pdf` functions are NOT touched (Issue 264 keeps the legacy
  surface byte-stable). +~270 lines.
* `src/util/context.rs` —
    * Added a `external_fonts: Option<BTreeMap<ID, ExternalFont>>`
      field on `Context`.
    * Added `Context::new_with_ext(tree, &mut ext)` constructor
      that forwards `ext.base` into the existing storage, takes
      `ext.external_fonts`, and runs `fill_fonts` with
      `ext.glyph_use_callback`. Legacy `Context::new` constructs
      `external_fonts: None`.
    * `write_global_objects` now skips the per-font emit when a
      face's `fontdb::ID` is keyed in `external_fonts`.
* `src/render/text.rs` —
    * `fill_fonts` gained a fourth parameter
      `glyph_use: Option<&mut Box<dyn FnMut(GlyphUseEvent<'_>)>>`.
      Each glyph fires the callback after `glyph_set.insert` /
      `glyph_remapper.remap`. Recursive calls
      (`Node::Group`, `ImageKind::SVG`, `child.subroots(...)`)
      thread the callback through via `as_deref_mut()`.
    * `fill_fonts` consults `ctx.external_fonts` when constructing
      a `Font`; if the face is keyed there, the font's
      `reference` field is set to the engine-supplied
      `type0_ref` and the local `RefAllocator` is NOT bumped.
    * `render::text::render` precomputes per-glyph CIDs into a
      side `Vec<u16>` BEFORE the fill/stroke closures (which
      borrow `ctx` mutably for resource registration). When the
      face is in `ctx.external_fonts`, the CID is computed via
      `external.gid_remap`; otherwise via the upstream
      `font.glyph_remapper.get(gid)` path. Failed lookups
      degrade to `0` (`.notdef`) rather than panic on the
      handoff side — the engine's subset may legitimately omit
      glyphs only used by HTML body text.

Every touched line carries a
`// otisk local patch (v0.14.0-vendored.2, Issue 264): ...`
comment so a future upstream-sync can locate and review the diff.

### Upstreaming path

We intend to file an RFC + PR against
`github.com/typst/svg2pdf` proposing the additive callback surface
once Phase 9 stabilises:

* `ConversionOptionsExt` is purely additive — no legacy surface is
  narrowed, every default behaviour matches `vendored.1`.
* The `glyph_use_callback` is general (not otisk-specific):
  any consumer doing cross-pipeline font management benefits.
* The `external_fonts` handoff is a natural generalisation of the
  existing `Context::fonts` indirection — upstream may prefer a
  different ergonomics shape (e.g. a single trait the consumer
  implements instead of two callbacks); we'll defer to
  reviewer preference.

Until upstream lands, this patch stays local and the vendored crate
version carries the `vendored.2` suffix.

### Determinism

* `external_fonts` is a `BTreeMap` (sorted by `fontdb::ID`),
  matching the Issue 263 invariant.
* `gid_remap` is a pure function from `u16 → Option<u16>` — the
  engine wraps `subsetter::GlyphRemapper` which is itself
  deterministic over its insertion sequence.
* The `glyph_use_callback` fires in `fill_fonts` walk order (DFS
  over `usvg::Tree`), which is deterministic for a given parsed
  tree.

### Tests / verification

* `cargo test -p svg2pdf` continues to pass (the vendored smoke
  test exercises the legacy `to_chunk` path; the new callback
  surfaces are covered by the engine-side integration tests
  cited below).
* otisk integration tests added under Issue 264:
    * `issue264_same_face_html_and_svg_dedupes_subset` — assert
      ONE `/FontFile2` per face in a doc with HTML body text +
      SVG `<text>` against the same face.
    * `issue264_different_faces_html_and_svg_no_false_merge` —
      assert both faces ship as expected, no merge.
    * `issue264_svg_text_only_no_html_works` — assert the
      legacy SVG-only path still emits a font (the engine's
      pre-pass picks up the SVG glyphs even when no HTML text
      touches the face).
* `cargo test -p engine --features wasm_parity --test wasm_parity`
  continues at 9/9. The patch keeps native ↔ WASM byte
  identity because every new ordering is `BTreeMap`-backed and
  every callback is invoked in a deterministic walk order.

## 2026-05-27 — Periodic re-check (Issue 267)

Watch-only re-check of the four upstream bugs carried under DEVIATIONS
258.C. No source changes. Queried `typst/svg2pdf` via `gh` CLI:

- #36 (gradient `spreadMethod` — reflect/repeat fall back to pad):
  **still OPEN**. No `closedAt`.
- #88 (`<line>` element honours `fill` despite SVG spec):
  **still OPEN**. No `closedAt`.
- #96 (`text-shadow` not supported on `<text>`):
  **still OPEN**. No `closedAt`.
- Mask rendering inconsistencies: upstream tracker is #78
  ("Masked SVG rendered inconsistently") — **still OPEN**. No
  newly-closed mask-related issues in the closed-issue search
  (only #17 from 2023-01-03, unrelated — Rust-logo rendering).
- Latest upstream release: **v0.13.0** (cut 2025-03-04). No v0.14
  tag has been published — the vendor still tracks upstream commit
  `6e59bef` ahead of any tagged release.

**Outcome:** no action. All four tracked bugs remain open upstream,
no release ≥ v0.14 is available, and no real-world adopter has
escalated. Issue 267 stays open per acceptance criteria. Next
re-check on the quarterly cadence.

## v0.14.0-vendored.1 (2026-05-25)

First non-trivial local patch against upstream commit `6e59bef`. Closes
otisk Phase 9 Issue 263 (DEVIATIONS 258.D) — cross-runtime
byte-identity for `embed_text:true` PDFs. Admits `img_svg_with_text` to
the engine's `wasm_parity` corpus.

### Background

The `embed_text:true` codepath builds two collections whose iteration
order ends up encoded in the PDF byte stream:

1. `Context::fonts: HashMap<fontdb::ID, Option<Font>>`
   (`src/util/context.rs:23`) — iterated by
   `write_global_objects` (`src/util/context.rs:81`) as
   `for font in self.fonts.values_mut() { write_font(...) }`. Each
   `write_font` call allocates four secondary refs
   (`cid_ref`, `descriptor_ref`, `cmap_ref`, `data_ref`) from the
   shared `RefAllocator`. With multiple fonts in the SVG, the order
   in which `values_mut()` yields entries determines which font
   receives which block of ref numbers — and refs are written
   verbatim into the PDF object stream + cross-reference table.
2. `ResourceContainer::pending_resources: HashMap<Ref, PendingResource>`
   (`src/util/resources.rs:77`) — iterated by `finish()`
   (`src/util/resources.rs:159`) as `self.pending_resources.values()`
   to emit each page's `/Resources` dictionary entries. Hash-order
   determines the order of `/Name reference` pairs serialised into
   the resource dict.

`HashMap`'s iteration order depends on the runtime's hash seed
(`std::collections::hash_map::RandomState`), which differs between
native (e.g. glibc/SipHash) and `wasm32-unknown-unknown`. Both
runtimes are internally deterministic; the divergence is purely
cross-runtime. This made `embed_text:true` the only `usvg`/`resvg`
codepath whose output drifted between native and the engine's WASM
target — Issue 257 excluded `img_svg_with_text` from `wasm_parity` to
quarantine the bit.

### Source-code modifications

- `src/util/context.rs`: replaced `std::collections::HashMap` with
  `std::collections::BTreeMap` for the `Context::fonts` field
  (3 sites — import, struct field, constructor). `fontdb::ID`
  derives `Ord` upstream, so the swap is type-clean.
- `src/util/resources.rs`: replaced `std::collections::HashMap` with
  `std::collections::BTreeMap` for the
  `ResourceContainer::pending_resources` field (3 sites — import,
  struct field, constructor). `pdf_writer::Ref` derives `Ord`
  upstream (it wraps `NonZeroI32`), so the swap is type-clean.

Both swaps are local to type-position only. No method bodies, no
iteration sites, no logic changed. Every touched line carries a
`// otisk local patch (v0.14.0-vendored.1, Issue 263): ...`
comment so a future `git fetch typst/svg2pdf` re-sync can locate and
re-apply (or upstream + drop) the patch trivially.

### Upstreaming path

Intend to file an upstream issue / PR against `github.com/typst/svg2pdf`
once Phase 9 stabilises — the cross-runtime determinism property is
not unique to otisk. Until then, this patch stays local and the
vendored crate version carries the `vendored.1` suffix.

### Tests / verification

`cargo test --test wasm_parity --features wasm_parity -p engine` now
admits `img_svg_with_text` and the corpus passes byte-identical native
↔ WASM for every fixture including the new one. The pre-existing
visual-regression corpus is unchanged (the patch produces a different
PDF byte stream than the unpatched native build for any multi-font
embed_text SVG, so the visual-regression golden may need a refresh on
the next golden-resync if it captures a multi-font fixture — but the
specific `img_svg_with_text` fixture only contains one font and
exercises the `pending_resources` ordering, so its golden PNG is
unaffected).

## v0.14.0-vendored.0 (2026-05-24)

Vendored from upstream commit `6e59bef`
("Bump dependencies (#97)", 2026-01-24) — the merge that aligned
svg2pdf with `pdf-writer 0.14` / `usvg 0.47` / `fontdb 0.23`, matching
the otisk workspace's existing pins.

### Files NOT carried over from upstream (drops vs. spec)

- `Cargo.lock` — workspace owns the resolved graph (`/Cargo.lock`).
- `.github/` — upstream's CI workflows (irrelevant to otisk CI).
- `.gitignore` — upstream's gitignore (covered by repo-root `.gitignore`).
- `cli/` — upstream's `svg2pdf-cli` standalone binary crate. Not needed
  for engine-side library integration; depended on `clap`, `termcolor`,
  `clap_complete`, `clap_mangen`. Keeping it would have meant either
  promoting those deps to the workspace (noise for a binary we never
  ship) or excluding the crate sub-directory from the workspace member
  glob — neither is worth it.
- `tests/` — upstream's `svg2pdf-tests` standalone snapshot-regression
  crate. This is the test suite PR #97's contributor flagged as broken,
  and it depends on:
    * `pdfium-render` (FFI to libpdfium dynlib) for PDF rasterization
    * `oxipng` for snapshot PNG optimization
    * A ~25 MB SVG/PNG/font corpus (`tests/svg/`, `tests/ref/`,
      `tests/fonts/`) we do not ship
    * A private `tests/pdfium/` directory containing the dynlib path
      the tests look up at runtime
  None of those are buildable inside the otisk workspace without
  the corpus payload + a libpdfium drop, and even with both, PR #97's
  contributor explicitly notes the tests fail to reproduce upstream.
  **Track as exclusion** — Issue 257 will replace this with a
  otisk-owned visual-regression corpus that lives under
  `crates/engine/tests/fixtures/svg/`.
- `rustfmt.toml` — upstream's rustfmt config (kept locally as
  `crates/svg2pdf/rustfmt.toml` so `cargo fmt -p svg2pdf` matches
  upstream style; workspace-level `cargo fmt --check` walks the file
  too, but the per-directory file overrides at the crate level).

### Files renamed (vs. upstream)

- `NOTICE` (upstream) → `NOTICE-UPSTREAM` (this directory). Upstream's
  `NOTICE` is the CC0 declaration for the bundled ICC profiles under
  `src/icc/*` — it is NOT a vendoring attribution notice. We need our
  own `NOTICE` for the otisk vendoring attribution per Apache-2.0
  §4(b), so the upstream file is preserved under a distinct name and
  cross-referenced from the new `NOTICE`.

### Source-code modifications

**None.** No `.rs` file under `src/` was modified — this issue ships a
clean vendor at upstream `6e59bef`. Engine integration (Issue 252+)
may need to grow internal API extensions (FontRegistry plumbing,
CMYK / spot-color preservation for Phase 9); those will be tracked as
discrete `v0.14.0-vendored.N` entries below.

### Cargo.toml replacements

The upstream `Cargo.toml` was a workspace manifest with `members =
["cli", "tests"]` and a `[workspace.package]` table; we replaced it
with a single-crate manifest because:

1. We dropped `cli/` and `tests/` (see above).
2. The otisk workspace at `/Cargo.toml` already owns
   `[workspace.package]`, `[workspace.dependencies]`, and
   `[workspace.lints]`.
3. Per the issue brief: `version = "0.14.0-vendored.0"`,
   `publish = false`, and dep inheritance via `.workspace = true`
   for the four pins shared with the engine (`pdf-writer`, `usvg`,
   `resvg`, `fontdb`, `tiny-skia`).

The set of feature flags (`default = ["image", "filters", "text"]`)
and the dep set are otherwise byte-identical to upstream's
`[features]` + `[dependencies]` tables — only the version-pin
expression form changes.

The `[lints.rust] unsafe_code = "allow"` and
`[lints.clippy] all = "allow"` lines are local additions. The engine
workspace defaults to `unsafe_code = "deny"` + `clippy::all = warn`;
those defaults are reasonable for our code but inappropriate for
vendored upstream sources that we do not own. Without these, the
strict workspace policy would force diff churn against upstream every
time a clippy lint moves.

### Test exclusions / fixes

`cargo test -p svg2pdf` runs only the smoke test we added
(`tests/vendored_smoke.rs`). The upstream `tests/` crate is excluded
in full (see above). PR #97's reported test failures are therefore
neither reproduced nor fixed in this issue — the deferred remediation
path is Issue 257's otisk-owned visual-regression corpus.

### Smoke test added

`tests/vendored_smoke.rs` — a single integration test that converts a
trivial inline SVG (`<rect>` on a viewBox) through
`svg2pdf::to_chunk` and asserts the resulting `Chunk` is non-empty +
the `Ref` is valid. Proves the vendor builds, the API surface is
reachable, and the default features (`image + filters + text`) link
through to a runnable binary.

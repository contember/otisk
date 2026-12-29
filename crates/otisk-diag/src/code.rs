//! Diagnostic code registry.
//!
//! Every diagnostic the engine emits carries a stable `DiagCode`. The
//! rendered form (`W0001` … `E0005` … `W00xx` — the prefix follows the
//! code's default severity, `E` for Error, `W` for Warning / Info) is
//! what designers see in the CLI output and what bug reports cite; the
//! Fluent id (kebab-case, matching
//! the keys in `locales/*.ftl`) is what the localiser uses to look up a
//! message template.
//!
//! ## Code surface groups
//!
//! Codes are partitioned by the pipeline stage that emits them, so a
//! consumer (CLI, IDE plugin) can filter or colour-code by surface. The
//! grouping is exposed via [`DiagCode::surface_group`], and
//! `docs/diagnostic-codes.md` lists the codes of each [`Surface`].
//!
//! The numeric assignment is **append-only** — once a code ships in a
//! tagged release the numeric slot is frozen for the lifetime of the
//! library, even if the variant is retired.
//!
//! ## Adding a new code
//!
//! 1. Pick the next free numeric slot. Codes are append-only; never
//!    reuse a retired number. The rendered prefix (`E` / `W`) derives
//!    from the new code's default severity.
//! 2. Add the variant to [`DiagCode`] and its row to the `code_table!`
//!    below: numeric slot, Fluent id, default severity, surface and help
//!    pointer. A variant without a row does not compile.
//! 3. Add a message under the Fluent id to every `locales/*.ftl`. A
//!    bundle without it does not compile either.
//! 4. Append a row to `docs/diagnostic-codes.md`, the canonical
//!    user-facing reference. `diag::tests` fails until it is there.

use std::fmt;

/// Stable error code identifier.
///
/// Every variant has a frozen numeric id (visible via [`Self::code`] /
/// [`fmt::Display`]) — once shipped, the number is preserved across
/// releases even if the variant is later retired.
///
/// `#[non_exhaustive]` so future minor releases can add codes without a
/// breaking change. Callers should treat unknown variants defensively
/// (e.g. CLI: fall back to the bare numeric code if no styling is
/// registered).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
#[non_exhaustive]
pub enum DiagCode {
    /// `W0001` — **Parse surface.** HTML parser rejected the input or
    /// recovered from a well-formedness error. Phase 1's `html5ever` is
    /// forgiving, so this code is mostly reserved for the rich-error
    /// parser Phase 2 wires up; the slot is kept so the numbering stays
    /// append-only.
    ///
    /// Default severity: [`Severity::Warning`].
    ParseHtml,
    /// `W0002` — **Parse surface.** CSS parser rejected a rule,
    /// declaration or value. The declaration is dropped; cascade
    /// continues with whatever did parse. See CSS Syntax 3 §5.4 (Parse a
    /// Declaration) for the error-recovery model.
    ///
    /// Default severity: [`Severity::Warning`].
    ParseCss,
    /// `W0003` — **Cascade surface.** CSS property name is not in the
    /// engine's supported set (see `SPECIFICATION.md` §7). The
    /// declaration is ignored by the computed-style pass. Capped per
    /// render at [`super::PER_CODE_DIAGNOSTIC_CAP`] occurrences to keep
    /// the diagnostic vector bounded against hostile / fuzz input.
    ///
    /// Default severity: [`Severity::Warning`].
    UnknownProperty,
    /// `W0004` — **Emit surface.** `@font-face` source could not be
    /// fetched / parsed. The rule contributes no face; lookups for the
    /// family fall through to the bundled fallback (e.g.
    /// "GsEngine Default"). See CSS Fonts 4 §6.4 (font-face descriptor
    /// resolution).
    ///
    /// Default severity: [`Severity::Warning`].
    FontNotFound,
    /// `E0005` — **Emit surface.** Font has `OS/2.fsType=2` (Restricted
    /// License). Per `SPECIFICATION.md` §3.6 and ISO 14289-1 §7 this is a
    /// hard "cannot embed" — the pipeline records the diagnostic and
    /// skips the face.
    ///
    /// Default severity: [`Severity::Error`].
    FontFsTypeRestricted,
    /// `W0006` — **Layout surface.** One of [`crate::ResourceLimits`]
    /// was breached. Carried as a [`crate::Diagnostic`] when the limit
    /// is soft (warning); hard variants surface as
    /// [`crate::RenderError::ResourceLimit`] instead. See
    /// `SPECIFICATION.md` §3.8 (DoS-resistant by design).
    ///
    /// Default severity: [`Severity::Warning`].
    ResourceLimitExceeded,
    /// `W0007` — **Cascade surface.** CSS colour value was
    /// syntactically valid but semantically invalid (e.g. unknown named
    /// colour, out-of-range `color()` sample); the declaration is
    /// dropped. See CSS Color 4 §15.4 (handling of invalid colour
    /// values).
    ///
    /// Default severity: [`Severity::Warning`].
    InvalidColor,
    /// `W0008` — **Cascade surface.** Percentage was used in a position
    /// whose containing block has no definite size; resolved to `0` per
    /// CSS Sizing 3 §5.2.
    ///
    /// Default severity: [`Severity::Warning`].
    PercentAgainstIndefinite,
    /// `W0009` — **Layout surface.** Page assembler dropped fragments
    /// past the bottom margin. Issue 19's
    /// [`crate::page::PageWarning::OverflowTruncated`] pumps into this
    /// code. Severity is `Info` — overflow is expected in Phase 1's
    /// single-page output and not in itself a problem. See CSS
    /// Fragmentation 3 §4.
    ///
    /// Default severity: [`Severity::Info`].
    OverflowTruncated,
    /// `W0010` — **Layout surface.** Input HTML has no content the
    /// renderer can lay out (e.g. `<html></html>`). The output is a
    /// blank A4 page.
    ///
    /// Default severity: [`Severity::Info`].
    EmptyDocument,
    /// `W0011` — **Layout surface.** An `<img>` element's `src` could
    /// not be fetched or decoded (Issue 42). The `<img>` is dropped
    /// from the box tree but the rest of the page still renders.
    /// Severity is `Warning` — a missing image is degrading but not
    /// fatal. See HTML Living Standard §4.8.3 for `<img>` error handling.
    ///
    /// Default severity: [`Severity::Warning`].
    ImageLoadFailed,
    /// `W0020` — **Parse surface.** The SVG bytes were recognised by the
    /// codec sniff (Phase 8 / Issue 252) but `usvg::Tree::from_data`
    /// rejected the document (malformed XML, unsupported SVG construct,
    /// truncated stream). The `<img src="*.svg">` (or other SVG-bearing
    /// surface) is dropped from the box tree, mirroring
    /// [`Self::ImageLoadFailed`]'s "image is degrading but not fatal"
    /// policy. See SVG 2 §A (parsing requirements) and usvg's
    /// `Error` enum.
    ///
    /// Default severity: [`Severity::Warning`].
    SvgParseError,
    /// `W0021` — **Emit surface.** An SVG `<text>` element referenced a
    /// `font-family` that the engine's [`crate::text::FontCache`]
    /// (mirrored into `fontdb` at decode time) could not satisfy. usvg
    /// falls back to the next family on its chain — the diagnostic is
    /// informational, not fatal. Mirrors [`Self::FontNotFound`] but
    /// scoped to the SVG decode pass so authors can tell SVG font misses
    /// apart from `@font-face`-driven HTML misses.
    ///
    /// Default severity: [`Severity::Warning`].
    SvgFontLoadError,
    /// `W0022` — **Layout surface.** An SVG declaration used a colour
    /// the engine cannot yet preserve as native CMYK / spot ink —
    /// `device-cmyk()` or a CSS Color 5 `color()` literal. usvg silently
    /// drops to black; this diagnostic surfaces the loss so authors can
    /// migrate to author-side RGB or wait for Phase 9. Also fired (with
    /// the `placeholder` reason) when `<img src="*.svg">` reaches the
    /// surface placeholder code path in Issue 252 — the Form XObject
    /// embed lands in Issue 253; until then SVG `<img>` boxes render as
    /// no-op + this info-level diagnostic.
    ///
    /// Default severity: [`Severity::Info`].
    SvgCmykColorDropped,
    /// `W0023` — **Layout surface.** A `target-counter(<target>, page)`
    /// cross-reference (Issue 329 auto-TOC folios / Issue 344) named a
    /// fragment id that does not exist in the rendered document — the
    /// author pointed at a missing id, or the target element was
    /// pruned. Per CSS GCPM ("missing target counter is 0") the folio
    /// renders as `0`; this diagnostic surfaces the dangling reference
    /// so the authoring error is not silent in print output (Prince
    /// warns on the same condition).
    ///
    /// Default severity: [`Severity::Warning`].
    TargetCounterTargetNotFound,
    /// `W0024` — **Layout surface.** A `<table>` nested inside a
    /// `display: inline-block` interior was dropped from the output
    /// (Issue 350). Inline-block interiors are laid out by the v1
    /// atomic-inline sub-pass (Issue 173), which supports inline
    /// content only — a block formatting context inside an
    /// inline-block is a deferred follow-up. Until it lands, the
    /// nested table contributes no fragments; this diagnostic replaces
    /// the pre-350 silent disappearance. Tables nested in block-bearing
    /// table CELLS render fully (Issue 350) and do not fire this code.
    ///
    /// Default severity: [`Severity::Warning`].
    NestedTableInInlineBlock,
    /// `W0025` — **Layout surface.** A percent `margin-*` /
    /// `padding-*` was declared on a box in a layout context that
    /// still reads the plain-pt computed edges (Issue 357): an
    /// inline-level box (the inline shaping walk), a `display:
    /// inline-block` atom (the Issue 173 sub-pass), or a
    /// table-internal box (cell / row / caption in the custom table
    /// pass). The percent side resolves to `0` there. Block-level
    /// percent margins/padding resolve fully against the containing
    /// block's width (CSS 2.1 §8.3/§8.4) via taffy + the layout
    /// tree's used-edge map; this diagnostic replaces the pre-357
    /// silent drop for the residual contexts. See
    /// `.plans/pdfx4-engine/DEVIATIONS.md`.
    ///
    /// Default severity: [`Severity::Warning`].
    PercentEdgeUnsupportedContext,
    /// `W0026` — **Layout surface.** A grayscale PNG embedded a
    /// Gray-space (`/N 1`) `iCCP` ICC profile whose tone-reproduction
    /// curve (`kTRC` tag) could not be parsed (Issue 358). The PNG
    /// decode path always expands gray planes to 3-channel RGB, so a
    /// 1-component profile can never tag the emitted XObject; when
    /// the TRC parses the engine applies it at decode (profile-aware
    /// gray → sRGB conversion, no diagnostic). This code fires for
    /// the residual unparsable-TRC case: the samples pass through
    /// unconverted and are tagged with the bundled sRGB profile — a
    /// lossy approximation that pre-358 happened *silently*.
    ///
    /// Default severity: [`Severity::Warning`].
    ImageGrayProfileDropped,
    /// `W0027` — **Parse surface.** A `calc()` expression was declared
    /// on a property the engine does not yet resolve calc for (Issue
    /// 368). calc() is supported on the length-shaped properties
    /// (`width` / `height` / `min`/`max-*`, `margin` / `padding`,
    /// insets, `font-size`, `line-height`, `border-*-width`, `gap`,
    /// `text-indent`, `letter`/`word-spacing`, `background-position` /
    /// `-size`, `border-radius`); on any other property the declaration
    /// is dropped. This code replaces the pre-368 silent drop so the
    /// authoring trap is surfaced (Prince warns on the same condition).
    ///
    /// Default severity: [`Severity::Warning`].
    CalcUnsupportedProperty,
    /// `W0028` — **Emit surface.** The font fallback chain was
    /// exhausted for a source codepoint: no face in the resolved chain
    /// (the author's `font-family` list plus the engine's bundled Latin
    /// / Hebrew / Arabic / CJK fallbacks) carries a glyph for it, so the
    /// final PDF paints the `.notdef` tofu box (GID 0) for that
    /// codepoint (Issue 59 / Issue 371). The render still succeeds —
    /// matching Prince, which paints `⯑` for the same condition — but a
    /// print-grade pipeline must surface "this PDF contains tofu" to the
    /// caller, which the pre-371 one-shot `eprintln!` did not. One
    /// diagnostic is emitted per distinct `(codepoint, font)` pair,
    /// capped at 20 distinct pairs with a trailing "and N more"
    /// summary (the same `W0028` code, with the `{$count}` arg set).
    /// Whitespace / control / default-
    /// ignorable codepoints are exempt (they legitimately shape as
    /// `.notdef` on every face) and never fire this code.
    ///
    /// Default severity: [`Severity::Warning`].
    FontFallbackExhausted,
    /// `W0029` — **Emit surface.** An `@font-face` `url(...)` resolved to
    /// a TrueType / OpenType Collection (`ttcf`) carrying more than one
    /// face, but the source gave no `#index` fragment — so the engine
    /// defaulted to face 0 (Issue 375). The render still succeeds with
    /// face 0, matching Prince's behaviour, but the author very likely
    /// wanted a specific face (Regular vs Bold of a packed `.ttc`): this
    /// code surfaces the collection's face count and tells them to append
    /// a `url(...#N)` fragment, replacing the pre-375 silent
    /// wrong-face trap. One diagnostic is emitted per ambiguous
    /// `@font-face` source.
    ///
    /// Default severity: [`Severity::Warning`].
    TtcFaceIndexDefaulted,
    /// `W0030` — **Cascade surface.** An `@color-profile` rule's `src`
    /// could not be fetched through the asset resolver, or the fetched
    /// bytes failed ICC validation (Issue 414). The named profile is
    /// absent from the per-document ICC registry, so every
    /// `color(--name c1 c2 …)` declaration referencing it quietly
    /// resolves to its fallback colour for the rest of the render —
    /// mirroring [`Self::ImageLoadFailed`]'s "degrading but not fatal"
    /// policy. One diagnostic per failed rule; the message distinguishes
    /// the fetch-failure and ICC-parse-failure variants via the
    /// `{$reason}` argument. See CSS Color 5 §4 (`@color-profile`).
    ///
    /// Default severity: [`Severity::Warning`].
    ColorProfileLoadFailed,
    /// `W0031` — **Emit surface.** A blurred `box-shadow`'s rasterised
    /// bitmap (the shadow rect plus a `blur_radius`-wide halo on every
    /// side, at 1 px / 1 pt) would exceed the engine's defensive
    /// per-axis cap (`SHADOW_MAX_DIM` = 4096 px), so the shadow is not
    /// rasterised and not painted (Issue 424). The cap exists so a
    /// hostile `box-shadow: 0 0 100000pt` cannot allocate gigabytes;
    /// pre-424 the drop was silent *and* desynced the `SX{n}` resource
    /// naming for every later blurred shadow on the page. One
    /// diagnostic per dropped shadow, capped per render at
    /// [`super::PER_CODE_DIAGNOSTIC_CAP`] with a
    /// [`Self::ResourceLimitExceeded`] truncation summary.
    ///
    /// Default severity: [`Severity::Warning`].
    ShadowRasterLimitExceeded,
    /// `W0032` — **Emit surface.** The engine-side self-preflight pass
    /// ran at [`crate::options`]' `PreflightLevel::Warn` and the
    /// emitted file violated at least one conformance rule of the
    /// requested target (PDF/X-4 or PDF/A-2b). The bytes are still
    /// returned — `Warn` is observation-only; `PreflightLevel::Fail`
    /// turns the same finding into a `RenderError::Preflight`.
    ///
    /// Issue 454 — pre-454 this was a one-shot `eprintln!` in
    /// `pipeline.rs`, which meant WASM and server embeddings never saw
    /// it at all and the CLI printed it outside the diagnostic channel
    /// (so it bypassed `--locale` and could not fail a `--strict`
    /// build). Same rationale as Issue 414's `ColorProfileLoadFailed`
    /// conversion. Exactly one diagnostic per render, carrying the
    /// profile the rule table ran under and the failed rule ids.
    ///
    /// Default severity: [`Severity::Warning`].
    PreflightFindings,
    /// `W0033` — **Layout surface.** A justified paragraph had no
    /// feasible Knuth–Plass line break at the advertised tolerance, so
    /// the line breaker left the optimal path: it re-ran with a bounded
    /// `\emergencystretch` (TeX's model) or, for a genuinely unsettable
    /// paragraph, fell back to greedy first-fit. Either way every
    /// justified line's inter-word glue is then clamped into the
    /// engine's band (⅔× to 2× the natural space), so an affected line
    /// stops short of the measure instead of over-stretching.
    ///
    /// Issue 455 — pre-455 the paragraph silently swapped line-breaking
    /// algorithm and the unbounded greedy path let justified word spaces
    /// reach 9× natural on ordinary Czech prose at an A5 book measure.
    /// The author has to be able to see which paragraph fell off the
    /// optimal path rather than discover it in print. One diagnostic per
    /// affected paragraph, naming it by a short text excerpt, capped per
    /// render at [`super::PER_CODE_DIAGNOSTIC_CAP`].
    ///
    /// Default severity: [`Severity::Warning`].
    JustificationFallback,
    /// `W0034` — **Layout surface.** A document with a baseline grid
    /// (`line-height-step`) carries an `@page :first` / `:left` /
    /// `:right` rule whose **top** margin differs from the bare `@page`
    /// by an amount that is not a whole number of grid steps.
    ///
    /// Issue 314 — the per-page cascade translates that page's whole
    /// fragment list down (or up) by the margin delta, which would
    /// slide it off the baseline ladder every other page sits on and
    /// break register with its facing neighbour: hold the spread up to
    /// the light and the lines no longer coincide. The engine instead
    /// sinks the page to the next whole step — never up into the
    /// declared top margin — so the spread stays in register at the
    /// cost of up to one step of extra sink on that page. This code
    /// makes that trade visible; declaring the differing top margin as
    /// a whole multiple of the step makes it disappear. One diagnostic
    /// per distinct requested shift, not per page.
    ///
    /// Default severity: [`Severity::Warning`].
    BaselineGridPageShift,
    /// `W0035` — **Emit surface.** One file in a directory handed to
    /// `EngineBuilder::with_font_dir` could not be used, and provisioned
    /// no family: it could not be read, its bytes are not a font this
    /// engine can parse, the face it parsed declares no `FAMILY` name to
    /// register it under, or its `OS/2.fsType` forbids embedding.
    ///
    /// GH #63 — the directory walk dropped all three cases on a bare
    /// `continue`, so a `--font-dir` of four malformed WOFF2 files
    /// rendered with `exit=0`, an empty stderr and the bundled fallback
    /// embedded: byte-size identical to pointing at an *empty*
    /// directory. "I gave you the fonts" and "I gave you nothing"
    /// produced the same artifact and the same silence, while the same
    /// bytes reached through `@font-face` correctly raised `W0004`.
    ///
    /// Distinct from [`Self::FontNotFound`] on purpose. `W0004` reports
    /// the *demand* side — a family the document asked for that nothing
    /// could satisfy — and its message names a family and a fallback.
    /// This reports the *supply* side: a file the author explicitly
    /// handed the engine, named by path, with the reason it was refused.
    /// A build log can act on the second without triaging the first.
    ///
    /// One diagnostic per skipped file, on every render the engine
    /// makes. A directory the engine could make **nothing** of raises
    /// one of these per file *and* a single
    /// [`Self::FontDirNoFamilies`] for the directory, so a build log can
    /// tell "one file in thirty was bad" from "none of them worked".
    /// A restricted-embedding face does not count towards the second:
    /// it is a font the engine understood, and
    /// [`Self::FontFsTypeRestricted`] still reports it on whichever road
    /// tries to use it.
    ///
    /// Default severity: [`Severity::Warning`].
    FontDirFileSkipped,
    /// `W0036` — **Emit surface.** A directory handed to
    /// `EngineBuilder::with_font_dir` held candidate font files and
    /// provisioned **no family at all**: every one of them was refused.
    ///
    /// The whole-directory sibling of [`Self::FontDirFileSkipped`], and
    /// the reason the two are separate codes: a build log has to
    /// distinguish *one file in thirty was bad* from *none of them
    /// worked*. Thirty `W0035`s say the first perfectly well and the
    /// second only by arithmetic the reader has to do — count the
    /// warnings, know how many files were in the directory, compare.
    /// This code states it outright, once per directory, and names the
    /// count.
    ///
    /// GH #63 first made this case a hard `RenderError::Font` at the
    /// builder call. It was downgraded to this diagnostic because
    /// promoting a silent fallback to a hard error is a
    /// `docs/versioning.md` §2 breaking trigger — the last one on the
    /// list, whose parenthetical example is exactly this change — and
    /// §2.2 caps majors at roughly yearly. The loudness survives the
    /// downgrade: every refused file still raises its own `W0035`, this
    /// code names the directory, and `--strict` turns either into a
    /// failing build.
    ///
    /// A directory holding no candidate files at all — an empty one, or
    /// one of images and stylesheets, which is what the CLI's
    /// `--asset-dir` spelling is often pointed at — does not raise
    /// this: nothing was offered, so nothing was refused. Nor does a
    /// directory whose only "skips" are restricted-embedding faces:
    /// those are fonts the engine understood and a licence it is
    /// respecting, and [`Self::FontFsTypeRestricted`] reports them on
    /// whichever road tries to use them.
    ///
    /// Default severity: [`Severity::Warning`].
    FontDirNoFamilies,
    /// `W0037` — **Cascade surface.** A CSS Masking 1 declaration
    /// reached the cascade, computed to a mask that would change the
    /// painted result, and was then dropped. The element is painted
    /// **unmasked**.
    ///
    /// **What is left, after M3-M7.** The engine now paints every source
    /// kind it models — a raster `url(...)`, a CSS gradient, an SVG used
    /// as an image and a same-document `url(#m)` `<mask>` element — under
    /// any `mask-mode`, in a stack of any depth, under any of the four
    /// `mask-composite` operators and under every `mask-clip` /
    /// `mask-origin` box keyword, `no-clip` included. Two shapes still
    /// raise this code, and they are the same
    /// `MaskSourceKind::NoImage` seen from two sides: an `<image>`
    /// production there is no model for (`image-set()`, `cross-fade()`,
    /// `element()`), and a layer that declares no source at all — a
    /// stack composites as a whole, so one such layer un-paints the
    /// element. The history below is why the code exists at all.
    ///
    /// Issue 234 shipped the whole longhand family as parser + cascade
    /// only — `mask`, `mask-image`, `mask-mode`, `mask-position`,
    /// `mask-repeat`, `mask-clip`, `mask-origin`, `mask-size`,
    /// `mask-composite` and `mask-type` all parse into
    /// `Property::Mask*` and compute onto `ComputedStyle.mask_*`, and
    /// nothing downstream ever reads them back. A `<div>` with
    /// `mask-image: url(mask.svg); mask-mode: alpha` rendered
    /// byte-identically to the same `<div>` without it, at `exit=0`,
    /// with the entire artwork the mask was supposed to cut away still
    /// on the page — the failure mode that puts a wrong banner on a
    /// press.
    ///
    /// Worse than silent, before this code: the only thing the engine
    /// said about masking was `W0003 UnknownProperty
    /// "-webkit-mask-image"`, which an author correctly reads as *the
    /// standard property was honoured and the prefixed one was
    /// redundant*. They then delete the prefixed line and ship. The
    /// `-webkit-mask-*` aliases are therefore recognised as
    /// known-but-unsupported names now: they raise this code instead of
    /// `W0003`, so the two messages cannot contradict each other.
    ///
    /// **One diagnostic per element**, not per longhand — the `mask`
    /// shorthand expands to eight declarations and eight warnings for
    /// one mistake is a log nobody reads. The message names every
    /// masking property declared on that element, in spec order, as the
    /// author spelled it (the shorthand is reported as `mask`).
    ///
    /// **Fires only when the mask would change the output.** The
    /// trigger is the element's *computed* mask reference: `mask-image:
    /// none` is the initial value and masks nothing, so it is silent,
    /// and so is a `mask-image: url(...)` that a later declaration
    /// overrode back to `none`. A masking longhand with no reference to
    /// act on (`mask-mode: alpha` alone) paints identically in a
    /// conforming UA and is likewise silent.
    ///
    /// Both front-ends raise it — the PDF emit path and the raster
    /// preview — because it is collected in the shared layout front-end
    /// the two have in common. Issue 297's preview/print diagnostic
    /// drift is a documented hazard and this code does not reintroduce
    /// it.
    ///
    /// This code is a **diagnostic, not a deferral marker**: when the
    /// masking pipeline lands, a mask that is actually painted must stop
    /// raising it, or the warning becomes the new lie.
    ///
    /// Default severity: [`Severity::Warning`].
    MaskDeclarationIgnored,

    /// Issue 234 (M4) — a CSS mask **is** painted, and its source cuts
    /// nothing away, because the channel the resolved `mask-mode` reads
    /// is fully opaque on every pixel.
    ///
    /// The counterpart of [`Self::MaskDeclarationIgnored`], and the
    /// quieter half of the same defect class. `W0037` says *the engine
    /// did not paint your mask*. This says *the engine painted exactly
    /// what you wrote, and what you wrote removes nothing* — which looks
    /// identical on the press sheet and has a completely different fix.
    ///
    /// **Why an author lands here.** `mask-mode`'s initial value is
    /// `match-source`, and CSS Masking 1 §4.3 resolves that to **alpha**
    /// for a raster image, a CSS gradient, and an external SVG used as an
    /// image — luminance only for an SVG `<mask>` element's `mask-type`.
    /// Measured against Chrome 147 on all six source kinds (masking plan
    /// §A3). So the natural thing to write —
    ///
    /// ```css
    /// mask: url(banner-mask.png) center / contain no-repeat;
    /// ```
    ///
    /// — over a black-and-white PNG reads that PNG's *alpha*, which is
    /// 255 everywhere, and the black shape the author drew is never
    /// consulted. This engine, Chrome, Firefox and Safari all agree; the
    /// behaviour is correct and the surprise is real, so it is said out
    /// loud rather than left as a blank result the author has to guess at.
    ///
    /// **What is and is not claimed.** Only the *source* is inspected, so
    /// the message says only what the source proves: the artwork's own
    /// shape has no effect. The mask's placement rectangle (`mask-size` /
    /// `mask-position` / `mask-repeat` / `mask-clip`) still cuts, and with
    /// `contain` on a differently-proportioned box it visibly does. That
    /// is why this is not phrased as "your mask does nothing".
    ///
    /// The two fixes, both of which the message names: declare
    /// `mask-mode: luminance` to key on the artwork's brightness, or
    /// reference an asset whose **alpha** channel carries the shape.
    ///
    /// One diagnostic per element, and only for a mask the engine
    /// actually paints — a shape `W0037` already reported cannot also
    /// raise this, because there is nothing painted to be a no-op.
    ///
    /// Default severity: [`Severity::Warning`].
    MaskSourceUniformlyOpaque,
    /// GH #79 — a `<img src="*.pdf">` source could not be placed.
    ///
    /// Distinct from `W0011` because the reason is never "the engine does
    /// not read this format": it reads PDF. The reason is that *this*
    /// PDF is encrypted, malformed, has no such `#page=N`, uses optional
    /// content, or would make the output non-conformant — and the author
    /// can act on each of those differently, so the message names which.
    ///
    /// The conformance half is the load-bearing one. A placed page's
    /// fonts become the output's fonts, and the engine's self-preflight
    /// (`otisk_pdf::pdf::preflight`) is a flat byte scan that never
    /// decompresses a stream nor recurses into an XObject's resources —
    /// so a non-embedded font inside a placed logo would reach the RIP
    /// with nothing in between having noticed. Refusing the image is the
    /// honest failure; shipping a file that claims PDF/X-4 and is not one
    /// is the dishonest one.
    ///
    /// Default severity: [`Severity::Warning`] — the page still renders,
    /// without the logo.
    PdfImageRejected,

    /// A `<link rel="stylesheet">` in the document is not loaded. A
    /// render reads the document's `<style>` elements and the `css`
    /// argument. Linked files are not fetched because the common pattern
    /// links a sheet for browser preview *and* passes the same CSS as the
    /// argument, which would apply it twice.
    ///
    /// Default severity: [`Severity::Info`]. Linking a sheet for browsers
    /// while passing the same CSS as the argument is a supported pattern,
    /// so this must not fail a `--strict` run.
    StylesheetLinkIgnored,
    /// `W0041` — **Layout surface.** A page of a document that uses named
    /// pages (`@page <name>`, CSS Paged Media 3 §3.3) has text set past its
    /// own page box, which is cut off. The engine lays the
    /// document out once, at the size of the largest named page it uses, and
    /// then gives each page its own size: flowing content on a smaller page
    /// therefore breaks at the larger size. Keep each named page's content
    /// to what fits it (a sized block per page). One diagnostic per page.
    ///
    /// Default severity: [`Severity::Warning`].
    NamedPageContentOverflow,
    /// `W0042` — **Emit surface.** An element's `filter: blur()` is drawn
    /// sharp in the PDF. PDF has no blur, so the engine rasterises a
    /// blurred element into an image; it could not here, because this
    /// build has no raster backend (the `raster-preview` feature) or the
    /// image would pass the per-axis size cap. The raster preview still
    /// blurs it. One diagnostic per element and page.
    ///
    /// Default severity: [`Severity::Warning`].
    FilterBlurNotRasterised,
}

/// Severity classification for a [`crate::diag::Diagnostic`].
///
/// `Error` is reserved for non-fatal-but-degrading conditions (e.g. a
/// restricted font that drops back to fallback); fatal conditions surface
/// as [`crate::error::RenderError`] instead. `Warning` is the default
/// when a feature degrades silently; `Info` is for purely informational
/// observations (e.g. overflow truncation, which is expected in Phase 1).
///
/// The Issue-140 audit considered renaming `Info` to `Note` to align
/// with the rustc / clang severity vocabulary, but kept the existing
/// name — `Severity` ships in the public API since Phase 1 and a
/// rename would be a breaking change for downstream CLIs that pattern
/// match on the variant. The [`DiagSeverity`] type alias is provided
/// for callers who prefer the longer name in their code.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[non_exhaustive]
pub enum Severity {
    /// Non-fatal degradation of output quality. The render still
    /// succeeded but the designer should know.
    Error,
    /// Something parsed but was not applied; a property was unknown; a
    /// feature degraded to a fallback. The default for most codes.
    Warning,
    /// Purely informational; the render is exactly what was intended.
    /// Equivalent to rustc / clang's "note" severity.
    Info,
}

/// Long-form alias for [`Severity`] introduced by Issue 140.
///
/// Some callers (and downstream CLIs) prefer the disambiguating
/// `DiagSeverity` name when `Severity` is too generic in their own
/// vocabulary. The alias is type-equal to `Severity`, so a value of
/// either name interoperates freely. New code may use either name.
pub type DiagSeverity = Severity;

impl Severity {
    /// Lower-case string form (`"error"`, `"warning"`, `"info"`).
    ///
    /// Useful for JSON / machine-readable output where the
    /// human-facing capitalised [`fmt::Display`] form is unwanted.
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Info => "info",
        }
    }
}

impl fmt::Display for Severity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Severity::Error => "Error",
            Severity::Warning => "Warning",
            Severity::Info => "Info",
        })
    }
}

/// Pipeline stage that emitted a diagnostic.
///
/// Used by consumers (CLI pretty-printer, IDE plugins) to group or
/// filter diagnostics by the surface they originate from. See the
/// module-level documentation for the full mapping.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
#[non_exhaustive]
pub enum Surface {
    /// HTML / CSS input parsing. Emit sites in `crate::dom` and
    /// `crate::style::css::parse`.
    Parse,
    /// Cascade + computed-style resolution. Emit sites in
    /// `crate::style::css::cascade` and `crate::style::computed`.
    Cascade,
    /// Box + page assembly. Emit sites in `crate::box_tree`,
    /// `crate::layout` and `crate::page`.
    Layout,
    /// Font loading, PDF serialisation, preflight. Emit sites in
    /// `crate::text` and `crate::pdf`.
    Emit,
}

impl fmt::Display for Surface {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Surface::Parse => "Parse",
            Surface::Cascade => "Cascade",
            Surface::Layout => "Layout",
            Surface::Emit => "Emit",
        })
    }
}

impl DiagCode {
    /// Every diagnostic code shipped in the current release, in
    /// numeric order. Used by the test suite to enumerate the surface
    /// without reflection.
    ///
    /// Built from the same table as every other method here, so it
    /// cannot miss a variant.
    pub const ALL: &'static [DiagCode] = ALL_CODES;

    /// Numeric slot value (the `xxxx` of the rendered `Wxxxx` / `Exxxx`
    /// slug). Stable across releases — never reused once retired.
    #[must_use]
    pub const fn code(&self) -> u32 {
        self.meta().code
    }

    /// Fluent message id (`kebab-case`) for the locale bundles.
    ///
    /// Every bundled `locales/*.ftl` defines a message under this id; the
    /// crate does not compile otherwise (see `bundle.rs`).
    #[must_use]
    pub const fn fluent_id(&self) -> &'static str {
        self.meta().fluent_id
    }

    /// Default severity for this code, used by callers that don't need
    /// to override (the common case).
    #[must_use]
    pub const fn default_severity(&self) -> Severity {
        self.meta().severity
    }

    /// Pipeline stage that emits this code. See [`Surface`].
    #[must_use]
    pub const fn surface_group(&self) -> Surface {
        self.meta().surface
    }

    /// Short "help: see …" pointer at the relevant CSS / PDF spec
    /// section, returned as a static string the
    /// [`crate::Diagnostic`] formatter can attach beneath the message.
    ///
    /// Returns [`None`] for diagnostics that don't usefully point at a
    /// spec section (e.g. empty-document is purely engine behaviour).
    ///
    /// The string never includes the leading `help:` prefix — that is
    /// added by [`crate::Diagnostic`]'s `Display` implementation.
    #[must_use]
    pub const fn help(&self) -> Option<&'static str> {
        self.meta().help
    }
}

/// Everything the engine knows about one code except its message, which
/// the `locales/*.ftl` bundles hold under `fluent_id`.
#[derive(Clone, Copy)]
struct CodeMeta {
    code: u32,
    fluent_id: &'static str,
    severity: Severity,
    surface: Surface,
    help: Option<&'static str>,
}

/// Builds `ALL_CODES` and `DiagCode::meta` from one list of rows, each
/// `Variant => code, "fluent-id", Severity, Surface, help;`. `meta` is an
/// exhaustive match, so a variant without a row fails to compile, and
/// `ALL_CODES` is the same list in the same order.
macro_rules! code_table {
    ($($variant:ident => $code:literal, $id:literal, $severity:ident, $surface:ident, $help:expr;)*) => {
        const ALL_CODES: &[DiagCode] = &[$(DiagCode::$variant),*];

        impl DiagCode {
            const fn meta(&self) -> CodeMeta {
                match self {
                    $(DiagCode::$variant => CodeMeta {
                        code: $code,
                        fluent_id: $id,
                        severity: Severity::$severity,
                        surface: Surface::$surface,
                        help: $help,
                    },)*
                }
            }
        }
    };
}

// Rows in numeric order: `DiagCode::ALL` follows this order.
code_table! {
    ParseHtml => 1, "parse-html", Warning, Parse,
        Some("see HTML Living Standard §13.2 (tokenization + tree construction)");
    ParseCss => 2, "parse-css", Warning, Parse,
        Some("see CSS Syntax 3 §5.4 (parse a declaration) for the parser's error-recovery model");
    UnknownProperty => 3, "unknown-property", Warning, Cascade,
        Some("see docs/api-reference.md for the supported CSS; vendor-prefixed and draft properties are ignored");
    FontNotFound => 4, "font-not-found", Warning, Emit,
        Some("see CSS Fonts 4 §6.4 (font-face descriptor resolution)");
    FontFsTypeRestricted => 5, "font-fs-type-restricted", Error, Emit,
        Some("see OpenType OS/2 table §fsType; remove the restriction or provide a different face");
    ResourceLimitExceeded => 6, "resource-limit-exceeded", Warning, Layout,
        Some("see docs/api-reference.md (resource limits); raise the cap via RenderOptions::resource_limits if appropriate");
    InvalidColor => 7, "invalid-color", Warning, Cascade,
        Some("see CSS Color 4 §15.4 for the list of recognised colour syntaxes");
    PercentAgainstIndefinite => 8, "percent-against-indefinite", Warning, Cascade,
        Some("see CSS Sizing 3 §5.2 (percentages and indefinite sizes)");
    OverflowTruncated => 9, "overflow-truncated", Info, Layout,
        Some("see CSS Fragmentation 3 §4 — content past the page bottom is discarded");
    EmptyDocument => 10, "empty-document", Info, Layout,
        None;
    ImageLoadFailed => 11, "image-load-failed", Warning, Layout,
        Some("see HTML Living Standard §4.8.3 — failed image loads degrade to no image");
    SvgParseError => 20, "svg-parse-error", Warning, Parse,
        Some("see SVG 2 §A (parsing requirements) and usvg::Error — the SVG source was malformed or used an unsupported construct");
    SvgFontLoadError => 21, "svg-font-load-error", Warning, Emit,
        Some("see CSS Fonts 4 §6.4 — register the missing family via @font-face or remove the explicit font-family attribute from the SVG");
    SvgCmykColorDropped => 22, "svg-cmyk-color-dropped", Info, Layout,
        Some("device-cmyk() / CSS Color 5 color() inside SVG are not yet preserved end-to-end; tracked as a Phase 9 follow-up");
    TargetCounterTargetNotFound => 23, "target-counter-target-not-found", Warning, Layout,
        Some("see CSS GCPM 4 §5 (cross-references) — a missing target counter resolves to 0; check the id the target-counter() / otisk-toc reference points at");
    NestedTableInInlineBlock => 24, "nested-table-in-inline-block", Warning, Layout,
        Some("inline-block interiors lay out inline content only (Issue 173 v1 scope); move the table out of the inline-block or wrap it in a table cell / block context");
    PercentEdgeUnsupportedContext => 25, "percent-edge-unsupported-context", Warning, Layout,
        Some("percent margin/padding resolves only on block-level boxes (CSS 2.1 §8.3/§8.4); use a length on inline, inline-block and table-internal boxes");
    ImageGrayProfileDropped => 26, "image-gray-profile-dropped", Warning, Layout,
        Some("the gray PNG's iCCP profile carries no parsable kTRC curve (curv/para); re-export with a standard gray profile or strip the iCCP chunk to use the sRGB fallback intentionally — see Issue 358");
    CalcUnsupportedProperty => 27, "calc-unsupported-property", Warning, Parse,
        Some("calc() is resolved on length-shaped properties (width/height/min/max, margin/padding, insets, font-size, line-height, border widths, gap, text-indent, letter/word-spacing, background-position/size, border-radius); other properties drop the declaration — see CSS Values 3 §10 and Issue 368");
    FontFallbackExhausted => 28, "font-fallback-exhausted", Warning, Emit,
        Some("no face in the resolved font-family chain (plus the bundled Latin/Hebrew/Arabic/CJK fallbacks) covers this codepoint; add an @font-face that provides the glyph or extend the font-family fallback list — see CSS Fonts 4 §6.4 and Issue 371");
    TtcFaceIndexDefaulted => 29, "ttc-face-index-defaulted", Warning, Emit,
        Some("append a #index fragment to the url() to select a face of the collection (e.g. url(family.ttc#1)); without one the engine uses face 0 — see CSS Fonts 4 §4.3 (src descriptor) and Issue 375");
    ColorProfileLoadFailed => 30, "color-profile-load-failed", Warning, Cascade,
        Some("see CSS Color 5 §4 (@color-profile) — check the rule's src url() is reachable through the asset resolver and the bytes are a valid ICC profile; until it loads, color(--name …) resolves to its fallback color");
    ShadowRasterLimitExceeded => 31, "shadow-raster-limit-exceeded", Warning, Emit,
        Some("the blurred-shadow rasteriser caps bitmaps at 4096 px per axis as a DoS guard; reduce the blur radius or the shadowed box's size so the padded bitmap fits — see Issue 424");
    PreflightFindings => 32, "preflight-findings", Warning, Emit,
        Some("see ISO 15930-7 §6 (PDF/X-4) or ISO 19005-2 (PDF/A-2b) for the rule the emitted file broke; raise the level to PreflightLevel::Fail to turn the same finding into a hard RenderError::Preflight");
    JustificationFallback => 33, "justification-fallback", Warning, Layout,
        Some("the measure is too narrow for this text to justify within the engine's glue band; widen the column, enable hyphens: auto with a lang the dictionary covers, or accept the short line — see Knuth & Plass (1981) §3 and Issue 455");
    BaselineGridPageShift => 34, "baseline-grid-page-shift", Warning, Layout,
        Some("declare the per-page margin-top as a whole multiple of line-height-step (or drop the per-page override) and the page needs no adjustment; facing-page register requires every page's content to sit on the same ladder — see CSS Paged Media 3 §3.4 and Issue 314");
    FontDirFileSkipped => 35, "font-dir-file-skipped", Warning, Emit,
        Some("the accepted extensions are .ttf / .otf / .ttc / .woff / .woff2 and the family name is taken from the face's own name table; remove the file from the directory, replace it with one this engine can read, or register it explicitly with EngineBuilder::with_font — see CSS Fonts 4 §6.4 and GH #63");
    FontDirNoFamilies => 36, "font-dir-no-families", Warning, Emit,
        Some("every page of this render is set in a fallback face: check that the directory is the one you meant, that the files in it are fonts this engine reads (.ttf / .otf / .ttc / .woff / .woff2), and read the W0035 beside this one for each file's own reason — see CSS Fonts 4 §6.4 and GH #63");
    MaskDeclarationIgnored => 37, "mask-declaration-ignored", Warning, Cascade,
        Some("give every layer a source the engine models — a raster url(...), a CSS gradient, an SVG used as an image, or a same-document url(#m) <mask> element — and drop any layer that declares no source, because a stack composites as a whole. The one permanently unpaintable source is an <image> production the engine has no model for (image-set(), cross-fade(), element()); for that, pre-composite the mask into the asset instead — bake the alpha channel into the PNG / WebP you reference, or flatten the masked artwork in the source file (an SVG can carry its own <mask>, which the SVG carrier does honour) — see CSS Masking 1 §4 and Issue 234");
    MaskSourceUniformlyOpaque => 38, "mask-source-uniformly-opaque", Warning, Layout,
        Some("mask-mode's initial value is match-source, and CSS Masking 1 §4.3 resolves that to alpha for a raster image, a CSS gradient and an external SVG used as an image — to luminance only for an SVG <mask> element's own mask-type (measured against Chrome on all six source kinds). Add mask-mode: luminance to key on the artwork's brightness, or re-export the asset with its shape in the alpha channel (a PNG / WebP with real transparency) — see CSS Masking 1 §4.3 and Issue 234");
    PdfImageRejected => 39, "pdf-image-rejected", Warning, Layout,
        Some("a PDF placed as an image is copied into the output as a Form XObject, so its fonts, colour spaces and transparency become the output's — which is why the engine refuses a source it cannot place conformantly rather than shipping a file that claims PDF/X-4 and is not one. Re-export the logo with every font embedded or converted to outlines, remove the encryption, flatten its layers, or supply the same artwork as SVG — see ISO 15930-7 §6.2.11, ISO 19005-2 §6.3.5 and GH #79");
    StylesheetLinkIgnored => 40, "stylesheet-link-ignored", Info, Parse,
        Some("the engine reads the document's <style> elements and the css argument, not linked files; pass the linked sheet's contents as the css argument (or inline it in a <style> element), or ignore this if you already pass the same CSS");
    NamedPageContentOverflow => 41, "named-page-content-overflow", Warning, Layout,
        Some("a document with named pages is laid out once at the size of the largest named page it uses, so flowing content on a smaller page breaks at that size and its overflow is cut off; give each named page content that fits it (a block sized to the page), or keep pages that carry flowing text at one size — see CSS Paged Media 3 §3.3 and GH #188");
    FilterBlurNotRasterised => 42, "filter-blur-not-rasterised", Warning, Emit,
        Some("PDF cannot blur, so a blurred element is placed as an image the engine rasterises; build with the raster-preview feature, or keep the blurred element (with its blur's reach, 3 × the radius on every side) under the size cap");
}

impl fmt::Display for DiagCode {
    /// Render as the canonical severity-prefixed slug, zero-padded to
    /// four digits: `E` for Error-default codes (`E0005`), `W` for
    /// Warning- and Info-default codes (`W0003`, `W0009`) — matching
    /// the canonical table in `docs/diagnostic-codes.md` byte-for-byte
    /// (Issue 422; the docs' Info-severity rows, e.g. `W0022`, use the
    /// `W` prefix too). The prefix derives from
    /// [`Self::default_severity`], not from any per-diagnostic
    /// severity override, so the rendered slug is as stable as the
    /// numeric id.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let prefix = match self.default_severity() {
            Severity::Error => 'E',
            Severity::Warning | Severity::Info => 'W',
        };
        write!(f, "{prefix}{:04}", self.code())
    }
}

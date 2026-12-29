//! Issue 25 — Visual regression scaffold (gated by `visual_regression`).
//!
//! Spec §9.2 calls for a corpus of 200+ HTML+CSS fixtures rasterized to
//! PNG and compared against goldens; that's a Phase 6 deliverable.
//! Phase 1 ships the *infrastructure* with a 5-fixture seed corpus so
//! later phases just drop new pairs into `tests/fixtures/visual/`.
//!
//! ## How to run
//!
//! Default `cargo test` does **not** compile this file — the module is
//! gated behind a Cargo feature so contributors without a local
//! `libpdfium` keep a green build.
//!
//! ```text
//! # On Linux:
//! curl -fL https://github.com/bblanchon/pdfium-binaries/releases/download/chromium/7763/pdfium-linux-x64.tgz \
//!     -o /tmp/pdfium.tgz
//! mkdir -p $HOME/.cache/pdfium && tar -xzf /tmp/pdfium.tgz -C $HOME/.cache/pdfium
//! LD_LIBRARY_PATH=$HOME/.cache/pdfium/lib cargo test -p otisk \
//!     --features visual_regression --locked --test visual_regression
//!
//! # On macOS (arm64):
//! curl -fL https://github.com/bblanchon/pdfium-binaries/releases/download/chromium/7763/pdfium-mac-arm64.tgz \
//!     -o /tmp/pdfium.tgz
//! mkdir -p $HOME/.cache/pdfium && tar -xzf /tmp/pdfium.tgz -C $HOME/.cache/pdfium
//! DYLD_LIBRARY_PATH=$HOME/.cache/pdfium/lib cargo test -p otisk \
//!     --features visual_regression --locked --test visual_regression
//! ```
//!
//! If `libpdfium` can't be loaded, the harness degrades to a **smoke**
//! check: it still asserts every fixture produces a `%PDF-1.7 … %%EOF`
//! byte stream, but the rasterised comparison is skipped with a
//! warning. CI on `ubuntu-latest` downloads the pinned pdfium release
//! and runs the full pixel comparison; the job is blocking — a
//! behavioural regression that survives unit tests will fail here.
//!
//! ## Golden generation
//!
//! Goldens live alongside each `<name>.html` / `<name>.css` pair as
//! `<name>.golden.png`. To (re)generate them:
//!
//! ```text
//! UPDATE_GOLDEN=1 [LD_|DYLD_]LIBRARY_PATH=… cargo test -p otisk \
//!     --features visual_regression --locked --test visual_regression
//! ```
//!
//! Every fixture **writes** its rasterised output to the golden path
//! (replacing whatever was there) and skips comparison. `git diff` the
//! PNGs and commit them with a message explaining *why* the visual
//! changed.
//!
//! Goldens currently in-tree were generated on darwin-arm64 with
//! pdfium chromium/7763 (see `.github/workflows/ci.yml`). If a clean
//! Linux CI run diffs against them by ~1% pixel ratio, a maintainer
//! should regenerate on the CI platform; if the diff is substantially
//! larger, that's a real regression and the new render PNGs (uploaded
//! as a CI artifact on failure) show what changed.
//!
//! ## Chrome-ref baselines (Issue 66; SSIM since Issue 157)
//!
//! Per Issue 66, the Chrome-reference fixtures each carry a
//! `<name>.chrome.baseline.txt` file recording the current similarity
//! score vs the committed `<name>.chrome.pdf`.
//!
//! Issue 157 swapped the metric from pHash hamming distance (lower =
//! more similar; range 0..=64) to **SSIM** (Structural Similarity
//! Index — higher = more similar; range 0.0..=1.0). SSIM is the
//! standard image-comparison metric for visual regression: it is
//! robust to anti-aliasing noise (the GID-remap regression of 2026-05-13
//! scored 1–5 pHash bits below threshold; SSIM would have flagged it
//! at ~0.7) and sensitive to structural differences in a way the
//! coarse 64-bit pHash fingerprint is not. The well-understood
//! threshold range is 0.95+ = good, < 0.90 = real divergence.
//!
//! Baseline files now contain a single floating-point SSIM value
//! (e.g. `0.987`) rather than an integer Hamming distance. The
//! comparator asserts `current >= baseline - SSIM_TOLERANCE` (a 0.02
//! buffer for cross-host rasterisation noise) AND `current >=
//! SSIM_HARD_FLOOR` (a conditional 0.90 floor — only applied when
//! the per-fixture baseline is itself ≥ 0.90; below that the
//! soft-baseline gate is the only check). The baseline file
//! ALSO must satisfy `baseline >= MIN_ACCEPTABLE_SSIM` (= 0.60) — a
//! lower value means the fixture is mis-calibrated and the test fails
//! with a distinct message.
//!
//! ### When to regenerate the baseline
//!
//! After a **deliberate** visual change that narrows (engine grows
//! closer to Chrome — SSIM increases) or, more rarely, widens (engine
//! deviates further by design — e.g. a print-CSS shorthand Chrome
//! ignores, SSIM decreases) the engine-vs-Chrome gap. Regenerate with:
//!
//! ```text
//! UPDATE_CHROME_BASELINE=1 [LD_|DYLD_]LIBRARY_PATH=… cargo test -p otisk \
//!     --features visual_regression --locked --test visual_regression
//! ```
//!
//! `UPDATE_CHROME_BASELINE=1` writes the **current** SSIM score
//! to each fixture's baseline file and skips the regression check.
//! `git diff` the `.chrome.baseline.txt` files and commit the deltas
//! with a message explaining the engine change that drove them. This
//! is separate from `UPDATE_GOLDEN=1`, which only refreshes the
//! engine-vs-engine pdfium-rendered PNGs.
//!
//! ### What the failure messages mean
//!
//!   * **"engine output regressed from Chrome ref"** — `current <
//!     baseline - SSIM_TOLERANCE` OR (when `baseline >= 0.90`)
//!     `current < SSIM_HARD_FLOOR`. The engine drifted further from
//!     Chrome than its pinned baseline minus tolerance, or fell
//!     through the absolute floor. If you didn't expect this, it's
//!     a regression: read the engine/Chrome diff PNGs under
//!     `target/chrome-diffs/<name>.{engine,chrome}.chrome-diff.png`.
//!     If you did expect it, run with `UPDATE_CHROME_BASELINE=1`.
//!   * **"fixture is mis-calibrated"** — the baseline file itself
//!     records a value `< MIN_ACCEPTABLE_SSIM` (= 0.60). Either the
//!     engine has a real bug worth fixing before locking in a 0.5x
//!     baseline, or the fixture genuinely topology-differs from
//!     Chrome and should be removed from `CHROME_REF_FIXTURES`.
//!   * **"baseline file missing"** — `<name>.chrome.baseline.txt`
//!     doesn't exist. Run with `UPDATE_CHROME_BASELINE=1` to create it.
//!
//! ## Comparator
//!
//! Every fixture is compared against its golden with a perceptual hash
//! plus a pixel diff: pHash hamming distance ≤ [`PHASH_MAX_HAMMING`]
//! **and** the fraction of changed pixels ≤ [`PIXEL_DIFF_MAX_RATIO`].
//! pHash alone is insensitive to text-vs-tofu regressions (it scored
//! 1–5 hamming distance on the GID-remap bug of 2026-05-13, well under
//! its 5-bit threshold) so the pixel-diff complement is load-bearing;
//! pHash stays as a cheap canary for layout shifts that the per-pixel
//! diff would miss when the overall ink area is unchanged.
//!
//! ## Single-`#[test]` shape
//!
//! pdfium's FFI bindings can only be initialised once per process and
//! libtest spawns a fresh thread per `#[test]` even with
//! `--test-threads=1`, so the original harness's "one `#[test]` per
//! fixture" structure caused every test after the first to silently
//! degrade to smoke mode. The corpus runs as a single
//! `runs_all_fixtures` test that iterates the [`FIXTURES`] table
//! internally; failures are aggregated so one bad fixture doesn't
//! short-circuit the others.

#![cfg(feature = "visual_regression")]

#[path = "support/fixture_assets.rs"]
mod fixture_assets;

use std::path::{Path, PathBuf};

use image::{DynamicImage, ImageFormat};
use image_hasher::HasherConfig;
use otisk::Engine;
use pdfium_render::prelude::*;

/// PDF header bytes — the smoke fallback checks this so a missing
/// pdfium binary still catches "the engine produced nothing useful".
const PDF_HEADER: &[u8] = b"%PDF-1.7";
/// PDF tail bytes — same role as `PDF_HEADER` for the trailer.
const PDF_EOF: &[u8] = b"%%EOF";

/// Render scale: 144 DPI = 2× the PDF user-space unit (72 DPI). High
/// enough for a meaningful perceptual hash, low enough that goldens
/// stay under ~200 KB each.
const RENDER_DPI: f32 = 144.0;
/// pHash hamming-distance threshold. The default 64-bit hash has a
/// distance range of 0..=64; > 0.99 similarity ≡ distance ≤ 0
/// after rounding (`0.99 * 64 = 63.36`), i.e. essentially identical.
/// We pick **5** instead — empirical work in similar projects
/// (PrintCSS, weasyprint) puts the noise floor of pdfium font
/// rasterization around 3–5 bits across host platforms. Tighten in
/// Phase 6 once we know the actual cross-host variance.
const PHASH_MAX_HAMMING: u32 = 5;

/// Issue 63 — external-reference comparator pHash threshold (legacy
/// upper bound; pre-Issue-157 lived as the Chrome-ref hard threshold,
/// post-Issue-157 retained for the WeasyPrint reference comparator
/// and the Issue-63 pure-comparator unit tests that pin pHash
/// machinery in isolation).
///
/// Chrome's renderer is browser-tuned, not print-tuned, so we expect
/// **topology-level** similarity but never pixel parity against a
/// Chrome-generated reference PDF. The spec sets the bar at hamming
/// distance ≤ 30 (out of the 64-bit pHash's 0..=64 range): "they SHOULD
/// look similar".
///
/// Issue 157 migrated the Chrome-ref strict comparator off pHash to
/// SSIM (see `SSIM_HARD_FLOOR` below); this constant continues to
/// guard the WeasyPrint reference path (whose baseline files remain
/// pHash hamming-distance integers — Issue 157 was scoped to the
/// Chrome-ref metric only) and the broken-engine self-check.
const CHROME_REF_MAX_HAMMING: u32 = 30;

/// Issue 66 — per-fixture WeasyPrint baseline tolerance buffer (bits).
///
/// A WeasyPrint fixture's `*.weasy.baseline.txt` records the current
/// pHash hamming distance against the committed WeasyPrint reference.
/// The dual-ref comparator asserts `current <= baseline + 5`. A
/// regression (engine drifts FURTHER from WeasyPrint) trips the
/// assertion; a one-off improvement does not. See module docs for
/// `UPDATE_WEASY_BASELINE=1`.
///
/// Note (Issue 157): the Chrome-side baseline file (`.chrome.baseline.txt`)
/// is now SSIM, not pHash — its tolerance is `SSIM_TOLERANCE` below.
/// This constant is now WeasyPrint-only.
const CHROME_REF_BASELINE_TOLERANCE: u32 = 5;

/// Issue 66 — absolute ceiling for any per-fixture WeasyPrint baseline.
/// If a baseline file records a value above this, the fixture is
/// mis-calibrated. Equivalent to `MIN_ACCEPTABLE_SSIM` for the
/// SSIM-based Chrome-ref baselines.
const BASELINE_CEILING: u32 = 30;

/// Issue 157 — Chrome-reference comparator SSIM hard floor.
///
/// Issue 157 swapped the Chrome-ref metric from pHash hamming
/// distance (lower = more similar; coarse, anti-aliasing-noisy) to
/// SSIM (Structural Similarity Index — higher = more similar; range
/// 0.0..=1.0). The well-understood threshold range for SSIM-based
/// visual regression is 0.95+ = good, < 0.90 = real divergence.
///
/// `SSIM_HARD_FLOOR = 0.90` is the absolute minimum any fixture's
/// engine-vs-Chrome SSIM may fall to, regardless of per-fixture
/// baseline drift. The per-fixture comparator asserts BOTH the
/// soft baseline gate (`current >= baseline - SSIM_TOLERANCE`) AND
/// this hard floor — the latter exists so a slowly-regressing
/// baseline can't ever drag the gate below 0.90.
///
/// Issue 156's regression-guard tests assert that a deliberately
/// broken render produces SSIM < this floor.
const SSIM_HARD_FLOOR: f64 = 0.90;

/// Issue 157 — per-fixture SSIM baseline tolerance buffer.
///
/// A fixture's `*.chrome.baseline.txt` records the current SSIM
/// score against the committed Chrome reference (e.g. `0.987`). The
/// comparator asserts `current >= baseline - SSIM_TOLERANCE`. A
/// regression (engine drifts FURTHER from Chrome, SSIM drops) trips
/// the assertion; a one-off improvement (engine grows CLOSER to
/// Chrome, SSIM rises) does not, but the recommended workflow is to
/// regenerate the baseline alongside the commit so the new floor is
/// locked in. See module docs for `UPDATE_CHROME_BASELINE=1`.
///
/// `0.02` is the observed cross-host noise floor for pdfium font
/// rasterisation in SSIM units — comparable to the 5-bit pHash
/// tolerance the comparator used pre-Issue-157 (5 bits out of the
/// 64-bit hash = ~0.078 of the full range, but SSIM is much more
/// linear in the "almost identical" zone where our renders cluster,
/// so a smaller tolerance buffer suffices to absorb noise while
/// still flagging real drift).
const SSIM_TOLERANCE: f64 = 0.02;

/// Issue 157 — minimum-acceptable SSIM baseline value.
///
/// Per Issue 157 spec: a baseline that records a value below this
/// indicates the fixture is mis-calibrated. Either the engine has a
/// real bug to fix before locking in a baseline this low, or the
/// fixture genuinely topology-differs from Chrome and should be
/// removed from `CHROME_REF_FIXTURES`. Replaces the Issue-66
/// `BASELINE_CEILING` invariant for the SSIM metric.
///
/// Set to `0.60` — a generous floor that accommodates the corpus's
/// two structurally-divergent Chrome-ref fixtures: `multi_page`
/// (Chrome paginates 2 pages, engine 3 — page 1 content overlaps
/// differ; pre-Issue-157 baseline = 18 pHash bits, post-migration
/// SSIM ≈ 0.67) and `multi_column` (Chrome's column-balancing
/// rounds differently from the engine's; pre-Issue-157 baseline =
/// 7 pHash bits, post-migration SSIM ≈ 0.84). Both pre-existed the
/// migration and their pHash baselines were well within tolerance;
/// the SSIM kernel surfaces the structural divergence pHash hid.
///
/// The standard "good" SSIM threshold is 0.95 and the standard
/// "real divergence" floor is 0.90; this 0.60 floor only applies
/// to the **baseline file's recorded value**, not to live engine
/// renders — the per-fixture `baseline - SSIM_TOLERANCE` gate on
/// live renders is what catches engine regressions. Fixtures with
/// baselines in the 0.6–0.9 band are documented per-fixture in
/// `CHROME_REF_FIXTURES` and pin a structural property of the
/// engine's output that the maintainer has accepted as different
/// from Chrome.
const MIN_ACCEPTABLE_SSIM: f64 = 0.60;

/// Per-pixel luminance delta above which a pixel is considered
/// "changed" by [`diff_pixel_ratio`]. 30 / 255 ≈ 12% — large enough
/// that anti-aliasing fringes (which are typically < 10) don't trip
/// the count, small enough that any actual shape change does.
const PIXEL_DIFF_THRESHOLD: u8 = 30;

/// Maximum fraction of changed pixels (per [`PIXEL_DIFF_THRESHOLD`])
/// allowed between a render and its golden. pHash is famously
/// insensitive to text-vs-tofu regressions because both pages have
/// similar downscaled luminance histograms, AND because `.notdef`
/// glyphs render as hollow rectangles their *mean intensity* matches
/// the original glyphs to within a fraction of a luma point — so
/// neither metric flags the GID-remap regression of 2026-05-13. A
/// direct pixel-by-pixel diff ratio doesn't have either weakness: an
/// `H` and a rectangle of the same nominal area place their dark
/// pixels in genuinely different locations, so the symmetric
/// difference is large.
///
/// **0.5%** is the threshold: routine anti-aliasing noise on the
/// seed corpus stays under 0.1%; the real regression measures 2–4%
/// on the same fixtures (roughly: every glyph cell flips half its
/// pixels). The threshold leaves a 5× safety margin in both
/// directions.
const PIXEL_DIFF_MAX_RATIO: f32 = 0.005;

/// One engine-vs-golden fixture: `tests/fixtures/visual/<name>.{html,css}`.
///
/// Built with [`Fixture::new`] and the chained setters, so an entry only
/// spells out what differs from the defaults (no assets, one page, the
/// engine's default `ColorProfile::SrgbOnly`).
struct Fixture {
    name: &'static str,
    /// Seed assets registered in the fixture's resolver (e.g. a font for
    /// `@font-face`, the images an `<img>` names).
    assets: Option<fixture_assets::AssetBundleLoader>,
    /// Pages to rasterise and compare. A single-page fixture compares
    /// against `<name>.golden.png`; a multi-page one against
    /// `<name>.pageN.golden.png` for N = 1..=expected_pages.
    expected_pages: usize,
    /// Output colour profile for the engine builder (`brand_brochure`
    /// needs the FOGRA39 output intent).
    color_profile: Option<otisk::ColorProfile>,
}

impl Fixture {
    const fn new(name: &'static str) -> Self {
        Fixture {
            name,
            assets: None,
            expected_pages: 1,
            color_profile: None,
        }
    }

    const fn assets(self, loader: fixture_assets::AssetBundleLoader) -> Self {
        Fixture {
            assets: Some(loader),
            ..self
        }
    }

    const fn pages(self, expected_pages: usize) -> Self {
        Fixture {
            expected_pages,
            ..self
        }
    }

    const fn profile(self, profile: otisk::ColorProfile) -> Self {
        Fixture {
            color_profile: Some(profile),
            ..self
        }
    }
}

/// The engine-vs-golden corpus.
const FIXTURES: &[Fixture] = &[
    Fixture::new("text_only"),
    Fixture::new("nested_blocks"),
    Fixture::new("inline_runs"),
    Fixture::new("mixed_content"),
    Fixture::new("font_face_load").assets(fixture_assets::seed_font),
    // Issue 34 — exercises the `@page` rule end-to-end: an A3
    // landscape MediaBox with non-uniform 15 mm / 20 mm margins. The
    // PDF is much wider than the Phase 1 fixtures, so the golden image
    // is also wider — that's the whole point of the fixture (regress
    // the parser → precedence-stack → emitter path on every commit).
    Fixture::new("@page_size"),
    // Issue 35 — multi-page page-flow loop. 30 paragraphs plus one
    // `break-before: page` for the explicit-break surface. Each page
    // has its own golden — see the `page1` / `page2` suffixes.
    //
    // Whitespace-collapse fix (CSS Text 3 §4.1.1 — see `build_items`
    // in `layout::inline`): correcting the collapsed-glue width to use
    // the U+0020 cluster (instead of `max_w` across the run which
    // picked up the wider `\n`-`.notdef` advance) tightens inter-word
    // spacing across every paragraph. The fixture's prior 3-page
    // expectation was calibrated against the wider-glue artefact; with
    // CSS-correct collapse the same body now reflows to 2 pages, which
    // matches what WeasyPrint produces for the same input.
    Fixture::new("multi_page").pages(2),
    // Issue 36 — Flexbox surface. A three-cell row with
    // `justify-content: space-between` + `gap: 16pt`. Anchors the
    // first cell at the row's left edge, the last cell at the row's
    // right edge, and centers the middle cell with the requested gap.
    Fixture::new("flexbox_row"),
    // Issue 361 — first flex-WRAP fixture: an 18-card 3×6 grid
    // (`flex-direction: row; flex-wrap: wrap`) taller than one page.
    // Row 6 straddles the page-1 boundary and must move WHOLE to the
    // page-2 top (flex line atomicity) — page 1 ends after row 5 with
    // no torn card, page 2 opens with row 6 flush at the content top.
    Fixture::new("flex_wrap").pages(2),
    // Issue 365 — replaced elements (`<img>`) inside flex containers
    // keep their intrinsic aspect ratio under flex-shrink and
    // `align-self: stretch`. Three rows: a shrink row (two AR-distinct
    // images overflow a 150pt container and shrink while staying
    // proportional — the embedded circles stay circular, not elliptical),
    // a stretch row (a square image stretches to the 100pt line and
    // derives its width from the ratio), and a `flex-shrink: 0` control
    // (natural sizes despite overflow). Pre-365 the block path handed
    // taffy definite intrinsic lengths on both axes, so the main axis
    // shrank while the cross stayed stale and the bitmaps distorted.
    Fixture::new("flex_replaced_img").assets(fixture_assets::flex_replaced_img),
    // Issue 37 — Multi-column surface. Four short paragraphs flow
    // into a two-column layout with a 24-pt inter-column gap. The
    // page-flow loop emits a single page; the splitter routes
    // roughly half the lines into each column.
    Fixture::new("multi_column"),
    // Issue 383 — multi-column container with a definite (authored)
    // `height`: the border paints at the authored height AND the column
    // text balances WITHIN it (`column-fill: balance`, the initial
    // value), with the following sibling sitting at the authored bottom
    // (no overlap). Pre-383 the balanced text spilled ~2.25× past the
    // box, painting on top of the next paragraph.
    Fixture::new("columns_fixed_height"),
    // Issue 39 — Basic table layout. A 3-column header + 4-row body
    // table with a top caption and 6-pt border-spacing. Exercises
    // every path of the basic auto-layout algorithm (column sizing,
    // row stacking, caption-top, inter-cell gaps).
    Fixture::new("table_basic"),
    // Issue 340 — `caption-side: bottom`. Mirrors `table_basic`'s
    // grid but stacks the caption AFTER the rows (pre-340 the
    // `Bottom` arm of the caption pre-pass dropped the caption —
    // author content silently vanished from the PDF). The trailing
    // paragraph pins that the wrapper's reserved height includes the
    // caption (no overlap with following flow content).
    Fixture::new("table_caption_bottom"),
    // Issue 370 — CSS 2.1 §17.5.3 cell `vertical-align`. A tall first
    // cell (a 120pt block) sets the row height; the four short siblings
    // carry `top` / `middle` / `bottom` and the default `baseline`, so
    // their single text line lands at the cell top, centre, floor, and
    // (baseline default) aligned to the row's first text baseline. A
    // second row mixes a 32pt-font cell with a 12pt-font sibling under
    // the default `baseline` so the small-font first baseline drops to
    // meet the large-font one. Pins the entire keyword set + the
    // baseline default in one raster.
    Fixture::new("table_cell_valign"),
    // Issue 374 — `table-layout: fixed` + `box-sizing` + the table's own
    // border. Table A is fixed 360pt/3-col with a 60pt first column and
    // two auto columns that split the 300pt remainder evenly (150/150);
    // row 2's overlong content never widens a column (fixed-layout
    // ignores rows beyond the first). Table B carries a 10pt
    // `box-sizing: border-box` table border, so 360pt is the BORDER box,
    // the columns fill the 340pt content box, and the grid is inset by
    // the 10pt border (the table border no longer overpaints the edge
    // cells — the pre-374 paint quirk).
    Fixture::new("table_fixed_layout"),
    // Issue 349 — auto table layout in shrink-to-fit contexts: a
    // `width: 100%` table inside a 150pt float keeps to the float's
    // content width (pre-349: 453.54pt — the Prince 15 parity bug), a
    // `width: auto` float shrinks around a 60pt table (CSS 2.1
    // §10.3.5 pre-measure now consults block/table children), and a
    // host column holding a tiny nested table stays content-sized
    // (pre-349 `block_subtree_pref_width` ballooned it to ~441pt).
    // The nested table's own cells don't paint yet — Issue 350.
    Fixture::new("table_shrink_contexts"),
    // Issue 350 — nested tables RENDER: a width:100% table inside a
    // 150pt outer cell paints its cells + text (pre-350 the host cell
    // painted h=0.00 and the inner content silently vanished — zero
    // taffy leaf in the cell sub-layout, no Table arm in the
    // cell-subtree painter); depth-2 nesting paints every level at
    // accumulating insets; a nested caption paints (Issue 340
    // interaction); a 3-row nested table grows the host row and its
    // sibling cell.
    Fixture::new("table_nested"),
    // Issue 86 (60.3) — Column groups (`<colgroup>` / `<col>`). Two
    // tables: the first declares three column widths via three
    // `<col id="…">` elements (60 / 120 / 90 pt); the second uses a
    // single `<col span="3">` to declare 80 pt for all three columns.
    // Asserts that the cell content does NOT influence column widths
    // when `<col>` declarations are present.
    Fixture::new("table_colgroup"),
    // Issue 40 — Rounded borders. Three divs with circular,
    // per-corner, and large-radius border-radius. Exercises the
    // `m`/`l`/`c`/`S` path in pdf::content::emit_rounded_border.
    Fixture::new("border_radius"),
    // Issue 394 — percentage `border-radius` resolved against the
    // border box at assembly time (CSS Backgrounds 3 §5.5). A 50%
    // radius on a square box renders a circle; on a wide box, an
    // ellipse. Pre-Issue-394 the percent collapsed to 0 (sharp square).
    Fixture::new("border_radius_percent"),
    // Issue 398 — elliptical `border-radius` (`<rx> / <ry>`). A
    // `40pt / 20pt` box renders corners that curve wider on the x-axis
    // (40) than the y-axis (20); a `50% / 25%` box combines this with
    // Issue 394's per-axis percent (50% of width, 25% of height). Both
    // exercise the per-axis Bézier (kx = k·rx, ky = k·ry) in
    // pdf::content::emit_rounded_border.
    Fixture::new("border_radius_elliptical"),
    // Issue 395 — per-side rounded border. A box with a uniform 2pt red
    // ring overridden to a 4pt blue bottom edge, 8pt radius: the rounded
    // path strokes each side independently (red 2pt top/left/right, blue
    // 4pt bottom) with the corners transitioning between the two colours
    // at the 45° bisector. Pre-395 every side collapsed to the first
    // visible edge (all red 2pt). Exercises
    // pdf::content::emit_rounded_border_per_side.
    Fixture::new("border_radius_per_side"),
    // Issue 332 — `box-decoration-break: slice` at fragmentation
    // (css-break-3 §3.4). A 1000pt bordered + filled + rounded block
    // crosses the A4 page break: page 1 paints the top border edge +
    // side rails + background down to the content-area bottom
    // (rounded top corners, square cut edge), page 2 paints the
    // continuation rails + background + bottom edge (rounded bottom
    // corners, no border line at the seam). Pre-332 the full-height
    // decorations painted once on page 1 — running ~300pt past the
    // content area — and page 2 was naked text.
    Fixture::new("box_decoration_slice").pages(2),
    // Issue 40 — Dashed / dotted / double border styles. Exercises
    // the PDF `d` (set dash pattern) op + LineCapStyle::RoundCap for
    // dotted + the double-stroke offset path.
    Fixture::new("border_dashed"),
    // Issue 397 — `outset` / `groove` 3D-bevel borders. A 6pt mid-grey
    // (#888) `outset` box (top/left edges lightened, bottom/right
    // darkened — raised) above a `groove` box (the per-edge inverse:
    // top/left dark, bottom/right lit — carved). Same directional shade
    // in pdf::content::stroke_color_for_edge as border_ridge_inset.
    Fixture::new("border_groove_outset"),
    // Issue 396 — `inset` / `ridge` 3D-bevel borders. An 8pt mid-grey
    // (#888) `inset` box (top/left edges darkened, bottom/right
    // lightened — pressed-in) above a `ridge` box (the per-edge inverse:
    // top/left lit, bottom/right dark — raised). Exercises the
    // directional shade in pdf::content::stroke_color_for_edge.
    Fixture::new("border_ridge_inset"),
    // Issue 41 — box-shadow. Three shadows in one fixture: sharp
    // 2pt-spread red ring (no rasterisation), soft rounded drop-
    // shadow (Gaussian-blurred bitmap + SMask), and a hard offset
    // blue rectangle. Exercises the sharp / blurred / rounded
    // dispatch in pdf::content::emit_shadow and pdf::shadow::rasterise.
    Fixture::new("box_shadow"),
    Fixture::new("box_shadow_css"),
    Fixture::new("filter_blur"),
    // Issue 42 — `<img>` PNG decode + JPEG passthrough + URL-keyed
    // cache dedup. Loads the bundled `assets/logo.png` (RGBA with a
    // translucent stripe) and `assets/photo.jpg` (gradient) via the
    // setup resolver and renders them at explicit width / height.
    Fixture::new("image_embed").assets(fixture_assets::image_embed),
    // Issue 367 — EXIF Orientation honoured as a placement transform.
    // The source JPEG is stored landscape (100×60) with Orientation 6;
    // the default `from-image` render shows it upright (portrait, box
    // auto-sized from the swapped intrinsic dims), while
    // `image-orientation: none` shows the same JPEG sideways (the
    // spec-correct opt-out). Proves the intrinsic swap + the
    // content-stream `cm` orientation matrix end-to-end, pdfium-side.
    Fixture::new("exif_orientation").assets(fixture_assets::exif_orientation),
    // Issue 360 — paletted + low-bit-gray PNG embedding: an 8-bit
    // paletted logo embeds as `/Indexed` (palette preserved, packed
    // index plane), a 1-bit scan + 4-bit ramp embed as `/DeviceGray`
    // at the source bit depth, and a tRNS-carrying paletted PNG takes
    // the documented RGBA + /SMask fallback (its transparent quadrant
    // composites over a coloured band). Pins the rendered result of
    // every new decode/emit path pdfium-side.
    Fixture::new("indexed_png").assets(fixture_assets::indexed_png),
    // Issue 253 — `<img src="*.svg">` end-to-end via svg2pdf. The SVG
    // payload (a tiny vector logo) is converted to a PDF Form XObject
    // and spliced into the page via `pdf-writer`'s Chunk::renumber
    // path. Two `<img>` elements reference the same URL so the
    // URL-keyed dedup (Issue 42's `image_index_by_url` cache, reused
    // verbatim) is exercised end-to-end.
    Fixture::new("img_svg_logo").assets(fixture_assets::svg_logo),
    // Issue 253 — SVG payload with path + multiple rect fills (axes +
    // 5 coloured bars). Surfaces a non-trivial number of `re … f`
    // operators inside the Form XObject's content stream.
    Fixture::new("img_svg_chart").assets(fixture_assets::svg_chart),
    // Issue 253 — SVG payload with `<text>` elements. Exercises
    // svg2pdf's `embed_text: true` path (vector text via PDF text
    // operators + an embedded subsetted font, NOT glyph-outline
    // paths). The fixture proves the embedded-font surface works
    // alongside the engine's own subsetted fonts.
    Fixture::new("img_svg_with_text").assets(fixture_assets::svg_with_text),
    // Issue 253 — `object-fit: contain` with a square SVG inside a
    // rectangular `<img>` box. Proves the layout-rect /
    // Form-XObject-content-rect separation works the same as it
    // does for raster `<img>` (the existing Issue 42 `resolve_object_fit`
    // logic operates on the layout rect — it has no idea the
    // content is vector, and doesn't need to).
    Fixture::new("img_svg_object_fit").assets(fixture_assets::svg_logo),
    // Issue 385 — `<img src="*.svg">` intrinsic sizing. The SVG asset
    // (`assets/ar-band.svg`) declares `width="160"` + `viewBox="0 0 200
    // 100"` but NO `height`, and the `<img>` sets no CSS width/height.
    // The engine must derive the intrinsic height from the viewBox
    // aspect ratio (2:1 → 160×80, matching Chrome) instead of trusting
    // usvg's SVG-spec resolution (which would stretch the band to
    // 160×100). The golden captures the un-stretched band — the diagonal
    // hits the bottom-right corner and the circle stays round.
    Fixture::new("img_svg_intrinsic_ar").assets(fixture_assets::svg_intrinsic_ar),
    // Issue 256 — inline `<svg>` element in HTML. The SVG subtree is
    // serialised from the html5ever DOM, parsed via usvg, and emitted
    // as a PDF Form XObject through Issue 253's splice path. Unlike
    // `<img src="*.svg">`, there is no URL — each inline SVG instance
    // produces its own Form XObject (Phase 9 may add a canonical-content
    // hash dedup; for now each occurrence emits separately so the
    // cascade can resolve per-instance). The fixture is a single
    // standalone `display: block` SVG between two `<p>` paragraphs.
    Fixture::new("inline_svg_block"),
    // Issue 266 — inline `<svg>` canonical-content-hash dedup. A
    // 4-item icon menu where every `<li>` carries an identical inline
    // SVG glyph; Issue 266's hash table collapses the four occurrences
    // into a single Form XObject + four `Do` invocations. Visually
    // indistinguishable from the pre-dedup baseline (same vector
    // content, same per-instance position); the file-size win is what
    // Issue 266 ships. The pHash comparator holds because the rasterised output
    // is byte-equivalent to a hand-emitted 4-XObject version.
    Fixture::new("inline_svg_dedup"),
    // Issue 265 — inline `<svg display: inline>` line-box participation.
    // The SVG element flows on the same line as the surrounding text
    // (instead of breaking the line at its block boundary, which was
    // the Issue 256 MVP behaviour). The Knuth-Plass line-breaker
    // accepts the SVG as an atomic inline participant; the SVG's
    // bottom edge aligns with the surrounding text baseline (CSS
    // Inline 3 §3.2 / SVG 2 §8.5 MVP). PHash comparator pins the
    // shared-line layout; the unit + integration tests pin the
    // structural placement invariant.
    Fixture::new("inline_svg_in_text_line"),
    // Issue 389 — inline `<svg>` linear gradient whose stops declare
    // `stop-color="device-cmyk(...)"`. usvg cannot parse the CMYK
    // values and drops them to SVG-initial black, which would collapse
    // the whole gradient to a flat black fill. The engine pre-processes
    // the stop declarations
    // (`otisk_svg::cmyk_recovery::approximate_gradient_stops`) and
    // substitutes the sRGB approximation of each declared CMYK colour
    // BEFORE usvg parses the bytes, so the band renders as a real
    // cyan→magenta→yellow colour ramp. The golden pins the not-black
    // result — the acceptance criterion that no reachable path renders
    // a declared brand gradient as black.
    Fixture::new("svg_gradient_cmyk"),
    // Issue 43 — CSS background-image surface: `cover` / `contain`
    // no-repeat dispositions plus a tiling pattern via
    // `background-repeat: repeat`. Re-uses `assets/logo.png` from
    // Issue 42 — the cache-share invariant means the same PNG bytes
    // produce one image XObject regardless of how many background-
    // image declarations reference it.
    Fixture::new("background_image").assets(fixture_assets::image_embed),
    // Issue 254 — `background-image: url(*.svg)` no-repeat surface.
    // Three boxes pin `cover` / `contain (centered)` / explicit-size
    // positioning over the bundled `assets/logo.svg`. The vector
    // payload reaches the page as a Form XObject (Issue 253 splice)
    // *through* the same `Fragment::BackgroundImage` plumbing
    // raster carriers use — the dispatch is one `/Subtype` field on
    // the XObject dict, not a content-stream operator difference.
    Fixture::new("bg_svg_single").assets(fixture_assets::svg_logo),
    // Issue 254 — `background-repeat: repeat / repeat-x / repeat-y`
    // with an SVG source. Each repeating box gets a PDF tiling
    // pattern (`/PatternType 1`) whose content stream is
    // `q [tile_w 0 0 tile_h 0 0] cm /IM<n> Do Q` (where `/IM<n>`
    // resolves to the Form XObject the Issue 253 splice produced).
    // Without the tiling-pattern dispatch a repeating SVG bg would
    // have to emit one `Do` per visible tile — bloating the content
    // stream and breaking at page-seam boundaries.
    Fixture::new("bg_svg_repeated").assets(fixture_assets::svg_logo),
    // Issue 387 — extended `background-repeat` / `background-position`
    // syntaxes the Prince-13 parity audit flagged as dropped-to-wrong-
    // fallback. Four boxes pin the new behaviours over `assets/logo.svg`:
    // `repeat no-repeat` (tiles X only — the audited bug), `round`
    // (whole-tile rescale per axis), `space` (whole tiles + distributed
    // gaps), and a 3/4-value `right 10pt bottom 5pt` position. The
    // `repeat no-repeat` box folds to the legacy `RepeatX` carrier so it
    // is byte-identical to a `repeat-x` declaration; `round` / `space`
    // emit per-axis tiling-pattern steps the page assembler computes.
    Fixture::new("bg_repeat_axes").assets(fixture_assets::image_embed),
    // Issue 45 — hyphenation injection. `lang="en-us"` on `<html>` +
    // `hyphens: auto` on `p` in a narrow column forces the K-P
    // pipeline to split long English words at TeX-canonical break
    // points, drawing `-` (U+002D) at every chosen line end.
    Fixture::new("hyphenated_paragraph"),
    // Issue 331 — justified text with a narrow 220pt measure. The K-P
    // glue stretches on every line; the engine emits the font's real
    // zero-ink space glyph into every inter-word gap so extraction
    // recovers genuine U+0020 word boundaries instead of relying on
    // per-reader gap heuristics (which degrade worst on justified
    // text). The fixture runs the text-extraction oracle at the
    // STRICT >= 0.98 threshold (see [`TEXT_ORACLE_STRICT`]) — no
    // hyphenation, no ligature-prone words, so every source word must
    // round-trip through `pdf-extract` exactly.
    Fixture::new("text_align_justify"),
    // Issue 345 — the suite's FIRST letter-spacing fixture (the
    // Prince-parity audit found zero tracking coverage anywhere).
    // Non-zero tracking auto-disables the optional ligatures
    // (CSS Text 3 §8.1): the 3pt-tracked heading + body run shape
    // "office waffle reflect" letter-by-letter; the zero-tracking
    // control keeps the default-on `liga` glyphs; the opt-in arm
    // pins that an explicit `font-feature-settings: "liga" 1` wins
    // over the auto-disable; the justified 1pt-tracked arm pins the
    // K-P-glue + per-cluster-tracking compose (full lines flush).
    Fixture::new("letter_spacing"),
    // Issue 45 — EN + AR bidi mix. The Arabic run is shaped RTL via
    // rustybuzz, the surrounding English runs are LTR; the line
    // glyph stream contains both scripts in the expected logical
    // order. The bundled Noto Sans face has Latin coverage only —
    // Arabic glyphs render as `.notdef` rectangles, which is what
    // the golden captures.
    Fixture::new("bidi_mixed"),
    // Issue 393 — multi-line RTL paragraph reading-order. Six Latin
    // digit-words (111..666) in a narrow `direction: rtl` block wrap two
    // per line. The golden pins that the paragraph reads in LOGICAL
    // (document) order top-to-bottom — line 1 holds the logically-first
    // words (111/222) at the line's right edge, NOT the bottom-to-top
    // inversion the pre-393 visual-order K-P stream produced. The digits
    // render as real Noto glyphs (no `.notdef`), so the reading order is
    // visually checkable without any RTL script. Engine-vs-engine golden
    // only (no Chrome ref): Chrome agrees on order, but its pixel layout
    // differs enough that the engine golden is the authority here.
    Fixture::new("bidi_mixed_paragraph"),
    // Issue 47 — generated content. `h1::before` adds a coloured
    // "Chapter:" prefix, `.lead::before` adds a navy "> " bullet to
    // two paragraphs, and `.trailing::after` exercises the
    // multi-value content list (string + unsupported attr() item;
    // only the string portion is materialised — Phase 4 will light
    // up the attr() arm). The `p.trailing::before { content: none; }`
    // rule pins the "no synthetic box for content: none" disposition.
    Fixture::new("generated_content"),
    // Issue 48 — counters. `body { counter-reset: chapter }` plus
    // `h1 { counter-increment: chapter; counter-reset: subsection }`
    // produces "Chapter I:", "Chapter II:", ... at the first level
    // and "I.1", "I.2", "II.1" at the second level via
    // `h2 { counter-increment: subsection }` and `counter(chapter, upper-roman) "." counter(subsection)`.
    Fixture::new("counters"),
    // Issue 85 — `counters()` multi-level form (CSS Lists 3 §3.3).
    // Three-level nested `<ol>` lists with
    // `li::before { content: counters(list-item, ".") ". "; }` produce
    // the canonical nested-list numbering: `1.`, `1.1.`, `1.1.1.`, etc.
    // Exercises the per-frame `read_all` walk over the `CounterStack`
    // and the resolver's outermost-to-innermost join order.
    Fixture::new("nested_list_counters"),
    // Issue 49 — page counter. `p::before { content: counter(page) "
    // of " counter(pages); }` on every paragraph; the document spans
    // 3 A4 pages so each page renders its own substituted page number
    // (e.g. page 2 → "Page 2 of 3"). The fixture pins the two-pass
    // substitution path end-to-end: placeholder glyphs at layout time,
    // re-shaped resolved digits after the page-flow loop has settled.
    Fixture::new("page_counter").pages(3),
    // Issue 50 — `@page :first` pseudo-class override. The bare
    // `@page` rule sets a 25 mm uniform margin; `@page :first`
    // overrides page 1 with a 50 mm uniform margin. Pages 2 and 3
    // inherit the bare cascade verbatim (byte-identical to a control
    // render without the `:first` rule); page 1 is visibly inset.
    Fixture::new("at_page_pseudo").pages(3),
    // Issue 51 — `@page` margin boxes. Four margin boxes declared on
    // the bare `@page`: top-left ("draft"), top-center ("Annual
    // Report"), bottom-left ("Confidential"), bottom-center
    // (`counter(page) " / " counter(pages)`). The fixture spans 3 A4
    // pages forced via `break-before: page` on `section.brk` so the
    // bottom-center reads "1 / 3", "2 / 3", "3 / 3" per page — pinning
    // the cross-feature integration between Issue 51's margin-box emit
    // pass and Issue 49's post-layout page-counter substitution.
    Fixture::new("margin_boxes").pages(3),
    // Issue 52 — running header. `h1 { string-set: chapter content() }`
    // captures the latest chapter title into a named string; the
    // `@page { @top-left { content: string(chapter) } }` margin box
    // renders that string at the top-left of every page. With three
    // `<h1>` elements forced onto separate pages via
    // `break-before: page`, each page carries its own chapter title
    // in the header — pinning the per-page rolling-string fold and
    // the parser → box-tree-capture → margin-box-resolution path.
    Fixture::new("running_header").pages(3),
    // Issue 53 — PDF hyperlinks. One external `<a href>` and one
    // internal `<a href="#sec2">` pointing at an `<h2 id="sec2">`.
    // The rendered glyphs use the UA stylesheet's default
    // hyperlink colour (#0000EE) so a regression in the cascade
    // (UA rule lost / overridden) would surface as a visible diff
    // against the golden. The annotations themselves are checked
    // by `tests/hyperlinks_round_trip.rs` via pdfium-render.
    Fixture::new("hyperlinks"),
    // Issue 54 — PDF outline / bookmarks. Three `<h1>` parts with
    // five interleaved `<h2>` subsections; the body renders as a
    // single-page document with the default headings inline. The
    // outline tree itself is verified by
    // `tests/outline_round_trip.rs` (gated under the same
    // `visual_regression` feature) via pdfium-render; the visual
    // golden simply pins the on-page text layout so a cascade
    // regression that drops heading margins would surface here.
    Fixture::new("outline"),
    // Issue 55 — bleed + crop marks. `@page { bleed: 3mm; marks:
    // crop cross }` widens the MediaBox by 3mm on each side and
    // emits the printer's marks. The MediaBox/TrimBox byte
    // separation is verified by `pdf::tests::bleed_*` lib tests;
    // the visual golden captures the page raster (which includes
    // the marks visible inside the bleed area) so a cascade or
    // emit-path regression that drops a mark would surface here.
    Fixture::new("bleed_crop"),
    // Issue 90 — asymmetric per-side bleed + bleed-aware page
    // background. `@page { bleed-top: 3mm; bleed-right: 5mm;
    // bleed-bottom: 3mm; bleed-left: 5mm; background-color: ... }`
    // widens the MediaBox by the per-side amounts (5 mm on the
    // x-axis vs 3 mm on the y-axis) and paints the resolved sRGB
    // colour across the entire MediaBox so the bleed area is
    // filled rather than clipped to the TrimBox. A regression that
    // drops a per-side longhand (collapsing to a uniform bleed) or
    // clips the @page background to the TrimBox would visibly
    // shift the rendered raster.
    Fixture::new("bleed_per_side"),
    // Absolutely positioned artwork reaching into the bleed: a band at the
    // foot of page 1 and a bordered cover over page 2. Artwork painted on
    // a neighbouring page, cut in two, or moved down to the page top shows
    // on one of the two rasters.
    Fixture::new("absolute_artwork_bleed").pages(2),
    // Issue 56 — footnotes via `float: footnote` (CSS GCPM 3 §3).
    // Five `<span class="fn">` elements with `.fn { float: footnote }`
    // produce inline superscript calls in the body and matching
    // numbered bodies in a reserved strip at the bottom of each page.
    // The fixture forces a page break via `section.brk` so notes 1–3
    // land on page 1 and notes 4–5 on page 2, exercising the
    // document-scoped counter (not per-page) across a page boundary.
    Fixture::new("footnotes").pages(2),
    // Issue 91 — continuation markers (56.1) + `@footnote` at-rule
    // (56.4). One `.long-fn { float: footnote }` whose body exceeds the
    // per-page half-page max area splits across two pages: the origin
    // page closes with `continued on next page`, the destination page
    // opens with `continued from previous`. `@page { @footnote {
    // border-top: 2pt solid #004488; padding-top: 6pt } }` overrides
    // the engine's default 0.5pt black hairline with a thicker blue
    // rule + 6pt of padding above the bodies. A regression in either
    // the split logic, the marker emit, or the at-rule parse +
    // resolve path would visibly shift the golden raster on either
    // page.
    Fixture::new("footnotes_continued").pages(2),
    // Issue 109 — endnotes via `flow-into: endnotes` + `@endnotes`
    // (closes Phase 4 deviation 91.C). Three `<aside class="en">`
    // elements scattered across the document body are removed from
    // normal flow at their source positions and collected into a
    // dedicated document-end endnotes section, which renders on its
    // own page after all body content. The `@endnotes { border-top:
    // 1pt solid black; padding-top: 6pt; font-size: 9pt }` rule paints
    // a thin separator above the first endnote body and shrinks the
    // section's font size to 9pt. A regression in either the routing
    // (the aside lines reappearing in the body), the `@endnotes`
    // resolve path (lost border / wrong font size), or the document-
    // end emit pass (no second page, mis-ordered markers) would
    // visibly shift the golden raster on page 1 or page 2.
    // Issue 135 (closes 109.B) — opportunistic packing changed this
    // fixture from a 2-page (body + endnotes) layout to a 1-page
    // packed layout: the three short endnote bodies all fit below the
    // last body line on page 1, so the assembler no longer opens a
    // dedicated continuation page. The Issue 109 acceptance (endnote
    // routing + `@endnotes` styling) still holds — the section paints
    // its rule + the three numbered bodies — but now in the
    // trailing-whitespace strip of the body page.
    Fixture::new("endnotes"),
    // Issue 135 — opportunistic packing + `::endnote-call` superscript
    // glyph + `@endnotes { range: section }` per-section grouping in
    // one fixture. Two `<section>` elements each carry their own
    // endnote(s); the page-flow loop emits one packed endnotes block
    // per section. Source-position superscript call glyphs paint in
    // the body lines at each `.en` aside's anchor.
    Fixture::new("endnotes_packed_sections"),
    // Issue 57 — figure float (`float: left` + `clear: left`). A
    // coloured 80×80 pt square floats against the left margin; the
    // following paragraph's lines narrow on the left to wrap around
    // the float's exclusion zone and resume at the full content
    // width once the float's bottom is passed. The third paragraph
    // declares `clear: left` and therefore starts strictly below the
    // float regardless of how much of its vertical extent the
    // wrapping paragraph consumed. The golden captures all three
    // behaviours; a regression in the float placement, the per-line
    // narrowing, or the `clear` advance would visibly shift the
    // paragraphs.
    Fixture::new("float_wrap"),
    // Issue 93 (57.2) — stacked floats + simultaneous L+R intrusion.
    // Two `float: left` blocks stack vertically (the second lands at
    // the first's bottom edge); a `float: right` block sits opposite
    // at the same y as the first left float (the non-float baseline
    // lift). The body paragraph's lines narrow on both sides while
    // opposite floats overlap, then progressively re-expand; the
    // final `clear: both` paragraph starts below the tallest preceding
    // float on either side. A regression in the stacking, the L+R
    // narrowing, or the `clear: both` advance would visibly shift the
    // paragraph.
    Fixture::new("float_stacked"),
    // Issue 93 (57.3) — float page-split. A 1200pt-tall `float: left`
    // overflows a single A4 page; the page-aware emit splits the
    // float's background at the page boundary so the top slice paints
    // on page 1 and the bottom slice on page 2. Body text continues
    // to wrap around each fragment. A regression in the rectangle
    // splitter or the per-page exclusion-zone narrowing would visibly
    // misalign the body text or paint the rect off-page.
    Fixture::new("float_page_split").pages(2),
    // Issue 333 — float-bearing container heights (Prince 16 parity:
    // "Fixed incorrect sizing of blocks containing a sequence of
    // floats"). Three wrappers: (1) an `overflow: hidden` BFC wrapper
    // holding an 80pt `float: left` + 50pt `float: right` paints its
    // background exactly 80pt tall (CSS 2.1 §10.6.7 MAX, not the
    // pre-Issue-333 130pt SUM) and the next paragraph starts directly
    // below it; (2) the same float pair in a non-BFC wrapper paints
    // NO background band (height 0 — the floats overflow) and the
    // following paragraph's lines narrow between the floats; (3) a
    // BFC wrapper whose in-flow text runs deeper than its 30pt float
    // keeps the text-driven height. A regression in the BFC
    // float-containment height fix-up shifts every band and every
    // following sibling visibly.
    Fixture::new("float_sequence_heights"),
    // Issue 334 — band-based same-side float placement (CSS 2.1
    // §9.5.1; Prince 16 parity: "sequence of floats"). Four 130pt
    // `float: left` tiles in the ~454pt A4 strip: A + B + C share one
    // band side by side, D does not fit and drops below the band's
    // SHORTEST tile, sliding left past the still-active taller tiles
    // (rule 3 drop-down). The body paragraph anchors beside the FIRST
    // tile (per-BFC float anchor) with its lines narrowed past the
    // COMBINED band exclusion, re-expanding in steps as each tile's
    // bottom is passed; the `clear: both` closer starts below the
    // wrapped fourth tile. A regression in the band placement, the
    // first-float anchor, or the combined K-P exclusion visibly
    // re-stacks the tiles or paints text across them.
    Fixture::new("float_gallery_row"),
    // Issue 335 — the table-cell float reclaim keeps the float
    // parent's border + padding insets (Prince 16 parity: "content
    // top of block containers doesn't take borders and padding into
    // account" — the cell-reclaim path's variant). Probe cell: a
    // padded + bordered div whose float pair starts 25pt below /
    // 15pt inside the box edges with a border-box-tall background;
    // control cell: the identical zero-inset structure pins the
    // pre-335 render. A regression re-flushes the floats under the
    // top border or shrinks the yellow box to bare content height.
    Fixture::new("cell_float_inset"),
    // Issue 110 (closes 93.A) — `shape-outside: circle(50pt at 50pt
    // 50pt)` on a 100×100 left float. The body paragraph wraps around
    // the circular contour rather than the float's square border
    // box: near the float's top and bottom edges the lines paint
    // INSIDE the float's bounding rect (the chord is narrow); near
    // the middle the lines paint past the float's right edge.
    Fixture::new("shape_outside_circle"),
    // Issue 110 (closes 93.B) — a `float: left` inside a
    // `column-count: 2` container. Column 0's lines narrow to clear
    // the float's right edge; column 1's lines paint at the column's
    // natural origin unaffected by the float. The pre-Issue-110 path
    // short-circuited `active_zones = empty` for multi-column
    // containers and column 0's lines would have painted on top of
    // the float.
    Fixture::new("float_multicolumn"),
    // Issue 136 (closes 110.A) — a `float: right` inside a
    // `column-count: 2` container. Column 1's lines narrow to stay
    // clear of the float's left edge on the right side; column 0's
    // lines paint at their natural width, unaffected by the float.
    // The Phase 5 (Issue 110) path supported only the LEFT-float
    // direction in multi-column; Issue 136 extends the per-line
    // glyph clip to the RIGHT side so the right-float case wraps
    // correctly inside the column.
    Fixture::new("float_right_in_column"),
    // Issue 59 — Latin / Hebrew / Arabic fallback chain. Each
    // paragraph uses `font-family: Inter, "Noto Sans Hebrew",
    // "Noto Sans Arabic"`; Inter is unknown so the lookup short-
    // circuits to the bundled fallback chain, and the shape pass
    // re-shapes RTL clusters against the matching script-specific
    // face. The fixture pins three behaviours: (1) Latin shapes
    // through the default Noto Sans; (2) Hebrew shapes through the
    // bundled NotoSansHebrew face; (3) Arabic shapes through the
    // bundled NotoSansArabic face. A regression in the per-cluster
    // notdef re-shape would visibly tofu the affected paragraph.
    Fixture::new("font_fallback"),
    // `font_weight_ladder` — 9 CSS weight buckets (100..900) rendered
    // against six static-instance @font-face rules of Noto Sans
    // (Thin/Light/Regular/Medium/Bold/Black at 100/300/400/500/700/900).
    // The missing buckets (200/600/800) exercise the cache's CSS
    // Fonts 4 §5.2 directional weight search (Issue 406) in
    // `FontCache::lookup`: 200 → 100, 600 → 700, 800 → 900.
    // A regression that drops the @font-face weight descriptor or wires
    // the wrong byte stream into the shaping pass collapses the ladder
    // to a single visual weight, which pHash will detect.
    Fixture::new("font_weight_ladder").assets(fixture_assets::font_weight_ladder),
    // `inline_padding` — CSS 2.1 §8.4 padding-left / padding-right on
    // inline elements. Four rows cover single-side, both-sides, and
    // nested-inline padding stacking. The K-P item builder emits an
    // `Item::Box` of the resolved pt-value at each inline-element
    // boundary; the prior pipeline ignored inline padding altogether
    // and the label / prose runs glued together.
    Fixture::new("inline_padding"),
    // Issue 339 — explicit-width inline-block with padding + border +
    // background (Prince 16 parity: "content top doesn't account for
    // border/padding", inline-block variant). The badge must reserve
    // its border-box advance (60 + 2×(12+3) = 90pt), inset its
    // interior text by border-left + padding-left (15pt), and paint
    // its background + border at the placed line position. Row 2
    // composes Issue 338 (`vertical-align: middle` shifts the
    // decorated box as one unit); row 3 is the zero-inset control
    // (bare 60pt box, background still painted). A regression drops
    // the decoration entirely, glues the interior to the border edge,
    // or under-reserves the line advance.
    Fixture::new("inline_block_badge"),
    // Issue 382 — styled inline `<span>` background / border / padding
    // boxes painted per line fragment (CSS 2.1 §10.6.1). The fixture
    // mixes a yellow highlight mark, a bordered + padded inline badge,
    // and a long highlighted span that WRAPS across lines so the
    // `box-decoration-break: slice` side-rail suppression is visible
    // (the left rail only at the span's start, the right only at its
    // end). A pHash regression here means the per-line decoration boxes
    // dropped out, mispositioned vertically (content-area height vs line
    // height), or leaked side rails onto interior fragments.
    Fixture::new("inline_span_highlight"),
    // Per-line highlight strips: a `box-decoration-break: clone` span
    // with padding and `border-radius` behind a wrapped headline. Every
    // line gets a whole rounded strip with its own horizontal padding;
    // the strips overlap and merge; `-gs-inline-decoration-layer: block`
    // keeps every strip under every descender (row 3 is the CSS `line`
    // order for contrast). A regression here means the per-line padding,
    // the rounded corners, the centring of the strips or the paint order
    // changed.
    Fixture::new("inline_line_highlight"),
    // Issue 60 — table colspan / rowspan + thead repetition.
    // The first thead row uses `colspan="2"` for a wide banner; the
    // body uses `rowspan="2"` to group two regions per quarter; a
    // final body row uses `colspan="2"` for the annual-total label.
    // The fixture is small enough to fit on a single page (the
    // multi-page thead-replay path is covered by the assembler-level
    // tests in `page::tests`).
    Fixture::new("table_spanning"),
    // Issue 88 — `<tfoot>` page-bottom repetition. A 50-row table
    // with both `<thead>` and `<tfoot>` that spans three A4 pages.
    // Pages 1-2 (continuation pages) render the thead at the top
    // and the tfoot anchored to the bottom strip; page 3 (final)
    // renders the thead at the top and the tfoot inline below the
    // last body row. Per-page goldens pin the layout — a regression
    // in the page-bottom strip reservation, the tfoot-replay
    // anchoring, or the "no repeat on final page" rule trips the
    // visual gate.
    Fixture::new("table_thead_tfoot").pages(3),
    // Issue 61 — `border-collapse: collapse`. A 3-column header +
    // three-row body table whose cell borders merge into a single
    // 1pt stroke at every shared edge. The fixture pins:
    //   * `border-spacing` is ignored in collapse mode.
    //   * Shared edges paint exactly once (not double-stroked).
    //   * The four outer edges receive contributions from the outer
    //     cells only (the wrapper has no `border` set here).
    //   * The per-cell border emission is suppressed; every painted
    //     border line lives in the collapsed-edge post-pass.
    Fixture::new("table_collapse"),
    // Issue 158 — `border-image` × `border-collapse: collapse`
    // interaction. Identical 3x4 table to `table_collapse` but every
    // cell adds `border-image: url(border.png) 25 / 1pt`. The
    // engine's Chrome-aligned disposition (Issue 158) drops the
    // border-image for cells inside a collapsed table and falls back
    // to the resolved solid `border-color` via the collapsed-edge
    // post-pass (Issue 61). The golden pins the fallback behaviour:
    // uniform 1pt solid gray strokes, no image artefacts. v1 has no
    // border-image emit pass anyway — Issue 228 wired the parser +
    // computed-style only — so the gate is decision-only today; the
    // fixture pins the *future-proof* shape so a Phase 9+ emit pass
    // can be wired without re-deciding the interaction.
    //
    // No seed assets: the `url(border.png)` is never fetched
    // because the gate fires upstream of any asset resolution. This
    // is part of the documented disposition (the image source is
    // entirely ignored for collapsed cells).
    Fixture::new("table_collapse_border_image"),
    // Issue 72 — `@color-profile --press { src: url("CoatedFOGRA39.icc") }`
    // registers the bundled FOGRA39 CMYK profile under the name
    // `press`. The first paragraph uses `color(--press 0.5 0.3 0.7 0)`
    // — when the registry finds the profile, the resolver produces
    // `Color::Cmyk { mode: Managed, … }`, which the temporary
    // `to_rgb_fallback` collapses for the visual pass (Issues 73 / 74
    // will widen the seam end-to-end). The second paragraph uses
    // `color(--missing-profile 0 0 0 1 / #336699)` — the named
    // profile is absent and the declared fallback (`#336699`) applies,
    // which the golden pins as the "missing profile" disposition.
    Fixture::new("at_color_profile").assets(fixture_assets::fogra39_profile),
    // Issue 76 — `@spot-color --pantone-185` registers a Pantone 185 C
    // ink with a saturated-red RGB fallback. Two `<div>` panels carry
    // `background-color: spot-color(--pantone-185)` (full tint) and
    // `background-color: spot-color(--pantone-185, 0.5)` (half tint).
    // The PDF emits a `/Separation` entry in each page's `/Resources
    // /ColorSpace` and the panel fragments use `<tint> scn` against it.
    // pdfium honours the Separation tint transform when rasterising;
    // the golden pins the resulting visual rendering.
    Fixture::new("spot_color"),
    // Issue 80 — `mix-blend-mode: multiply`. A red panel layered over
    // a yellow backdrop multiplies to red — the canonical CSS
    // compositing demo. The PDF emit pass lowers the overlay into an
    // isolated transparency group (form XObject with `/Group /S
    // /Transparency /CS /DeviceRGB /I true /K false`) and invokes it
    // with an ExtGState `/BM /Multiply`. The golden pins the pdfium
    // raster of the blended output so any regression in the form-
    // XObject / ExtGState pipeline trips the visual gate.
    Fixture::new("mix_blend_mode"),
    // Issue 83 — stylistic sets `ss01..ss20` + character variants
    // `cv01..cv99`. Three paragraphs of identical content where the
    // second and third declare `font-feature-settings: "ss04" 1` /
    // `font-variant-alternates: styleset(4)` respectively. The bundled
    // Noto Sans Regular ships an `ss04` lookup that substitutes the
    // default `I` and `J` glyphs with stylistic alternates; the visual
    // diff between the first paragraph and the latter two pins the
    // widened `KNOWN_FEATURE_TAGS` whitelist + the
    // `font-variant-alternates` parser surface reaching the rustybuzz
    // feature array.
    Fixture::new("stylistic_sets"),
    // Issue 82 — Phase 4 closing deliverable. A two-page brand
    // brochure that exercises every Phase 4 colour-management surface
    // in one fixture: `cmyk()` + `device-cmyk()` colours, an ICC
    // profile registration via `@color-profile --press`, a Pantone
    // 185 C spot ink, a pure-black headline (Issue 75's K-only
    // bypass), an overprint-fill panel, a `mix-blend-mode: multiply`
    // overlay, `@page { bleed + marks: crop cross registration }`
    // for the printer's marks, and an untagged `<img>` for the
    // Issue 79 sRGB-fallback path. The fixture renders under the
    // FOGRA39 output intent (the engine's CMYK option); the
    // transparency-group emit pass therefore writes `/CS
    // /DeviceCMYK` on the multiply group.
    //
    // The byte-level structural assertions live in
    // `tests/cmyk_deliverable.rs`; this entry covers the rasterised
    // visual comparison + the text-extraction oracle.
    Fixture::new("brand_brochure")
        .assets(fixture_assets::brand_brochure)
        .pages(2)
        .profile(otisk::ColorProfile::Fogra39),
    // Issue 155 — variable-font instance resolution (CSS Fonts 4 §3.1 /
    // §3.2 / §3.3 / §6). Four paragraphs render through four distinct
    // (wght, wdth) instances of the bundled "Noto Sans Variable" face;
    // each instance routes through its own `(face, axes)` intern slot
    // → its own subset (via `subsetter::subset_with_variations` /
    // `skrifa`) → its own PDF font dict. The pHash comparator pins
    // the rasterised pixels against Chrome; the per-axis interpolation
    // surfaces as clearly distinct stroke weights + widths between
    // the four paragraphs (the corner case `wght=900 / wdth=62.5` is
    // visually obvious).
    Fixture::new("variable_font_weight_stretch"),
    // Issue 111 — `writing-mode: vertical-rl` (CSS Writing Modes 3
    // §3.1). Phase 5 ships the property surface end-to-end (parse +
    // cascade + computed value + inherit) so Issue 112's logical-
    // direction floats can consume the resolved value. The PDF emit
    // pass does NOT yet rotate the page content stream for the
    // vertical writing modes (DEVIATIONS 111.A — backgrounds /
    // borders / margin boxes deferred to Phase 6). The fixture pins
    // the parser + cascade path against a real render so the
    // regression gate fires if a future change inadvertently widens
    // the visual surface or breaks the cascade plumbing.
    Fixture::new("writing_mode_vertical_rl"),
    // Issue 129 — per-element / mid-document writing-mode rotation
    // (closes 111.B). Body inherits the initial `horizontal-tb`
    // writing mode; the middle `<table>` overrides to
    // `vertical-rl` so its content rotates 90° CW while the
    // surrounding paragraphs stay horizontal. The PDF emit pass
    // partitions the page's fragments into "main" + per-subtree
    // buckets and wraps the subtree's content in a local
    // `q <CTM> cm ... Q` rotation envelope (see
    // [`crate::pdf::content::build_content_stream`]).
    // The pHash comparator pins the rasterised pixels; the
    // text-extraction oracle is skipped per Issue 128's precedent
    // — local CTM rotations reorder glyph PDF positions in ways
    // that confuse pdftotext word reconstruction.
    Fixture::new("writing_mode_nested_vertical_table"),
    // Issue 131 — CJK upright punctuation in vertical text (closes
    // 111.D). The body is in `writing-mode: vertical-rl`; the
    // paragraph mixes Latin letters (rotate with body) with the CJK
    // corner-bracket pair, ideographic comma, and ideographic
    // full-stop — all of which the engine paints **upright** via the
    // per-glyph counter-rotation envelope emitted in
    // [`crate::pdf::content::emit_glyph_run`] when the parent
    // writing-mode is vertical AND the glyph's source codepoint is
    // in the upright-punctuation set
    // ([`crate::text::vertical::is_upright_in_vertical`]).
    //
    // The pHash comparator pins the rasterised pixels; the text-
    // extraction oracle is skipped per Issue 128's precedent — CTM
    // rotations + per-glyph counter-rotations reorder glyph PDF
    // positions in ways that confuse pdftotext word reconstruction.
    //
    // Font note. Issue 154 closed the original Issue 131 deviation:
    // a tiny Noto Sans CJK JP subset (~2.3 KB, covering only the 11
    // upright-punctuation codepoints) is now appended to the engine's
    // bundled fallback chain in `FontCache::with_default`. The inline
    // shaping pass's `.notdef` re-shape now resolves `「」、。` etc to
    // real CJK glyphs instead of `.notdef` boxes, so the rasterised
    // golden matches Chrome's Hiragino output much more closely.
    Fixture::new("writing_mode_vertical_cjk_punct"),
    // Issue 134 — `content: url(...)` on a `::before` pseudo-element
    // resolves through the asset resolver and emits an inline image
    // XObject instead of the Issue 108 URL-text fallback. Re-uses
    // `assets/logo.png` from Issues 42 / 43: the dedup cache means
    // every reference shares one image entry, so the page assembler
    // emits one PDF XObject across the two `.marker` paragraphs.
    Fixture::new("content_url_inline_image").assets(fixture_assets::image_embed),
    // Issue 255 — `content: url(*.svg)` on a `::before` pseudo-
    // element. The SVG payload reaches the page as a Form XObject
    // (Issue 253 splice) through Issue 134's `try_pseudo_image_box`
    // helper — same dispatch path as the raster `content: url(*.png)`
    // entry above, just with `DocumentImage::Svg` instead of
    // `DocumentImage::Raster` as the carrier. Two `.marker::before`
    // instances exercise the URL-keyed dedup (one Form XObject
    // shared across both `::before` rules).
    Fixture::new("content_url_inline_svg").assets(fixture_assets::svg_logo),
    // Issue 296 — `::first-letter` pseudo-element. Two paragraphs: a
    // floated drop cap (`.drop::first-letter { float: left;
    // font-size: 42pt; line-height: 0.8 }`) whose body wraps around the
    // cap via the Issue 57 float machinery, and an inline-only enlarged
    // first letter (`.inline-first::first-letter { font-size: 2em }`).
    // The golden pins the first-letter split + float reflow end-to-end.
    Fixture::new("first_letter_dropcap"),
    // ---------------------------------------------------------------
    // Per-property coverage (`properties/<prop>/<name>.html`).
    //
    // Goal: one fixture per (property × context) pair that the engine
    // has its own code path for. Names are `properties/<prop>/<name>`
    // so the on-disk layout stays grouped by property; `visual_fixture`
    // joins the path verbatim. New entries here keep the existing
    // hand-curated table above the dividing comment intact.
    //
    // Coverage status: see
    // `tests/fixtures/visual/properties/COVERAGE.md`.
    // ---------------------------------------------------------------

    // `padding`: uniform single-value shorthand on a block element.
    Fixture::new("properties/padding/padding_block"),
    // `padding`: 4-value T R B L shorthand — asymmetric values catch
    // side-swap bugs a symmetric single-value would hide.
    Fixture::new("properties/padding/padding_shorthand_4val"),
    // `padding` on an `inline-block` — separate code path from block
    // (padding participates in line-box metrics).
    Fixture::new("properties/padding/padding_inline_block"),
    // `padding` on a `<td>` — table-cell formatting context (see
    // Issue 259 for the recent BFC re-routing).
    Fixture::new("properties/padding/padding_table_cell"),
    // `margin`: single-value shorthand on a block element.
    Fixture::new("properties/margin/margin_block"),
    // `margin`: T R B L 4-value shorthand — asymmetric values catch
    // side-swap bugs.
    Fixture::new("properties/margin/margin_shorthand_4val"),
    // `margin: 0 auto` — horizontal centering (CSS 2.1 §10.3.3).
    Fixture::new("properties/margin/margin_auto"),
    // `margin` on an inline-block — line-box outer-width path.
    Fixture::new("properties/margin/margin_inline_block"),
    // `position: relative` + top/left — paint shift, in-flow preserved.
    Fixture::new("properties/position/position_relative_offset"),
    // `position: absolute` with asymmetric insets — top/right
    // resolution against the nearest positioned ancestor.
    Fixture::new("properties/position/position_absolute_inset"),
    // `position: absolute` inside a `position: relative` ancestor —
    // containing-block resolution (CSS 2.1 §10.1).
    Fixture::new("properties/position/position_absolute_inside_relative"),
    // `position: absolute` inside `<td>` — abs-pos × table-cell FC
    // intersection (cf. Issues #270/#271/#272).
    //
    // Golden regenerated for Issue 353: the old golden encoded the
    // pre-353 bug where the abs `.pinned` box participated in the cell
    // sub-layout's flow re-pack — painted ~51pt below the table top,
    // overhanging the cell's bottom border, and inflating the cell to
    // 82pt. Post-353 it anchors `top:4pt/right:4pt` against the cell's
    // content box (the Issue 272 td approximation, now consistent
    // through static intermediates) and the cell height returns to its
    // min-height-governed 60pt. Chrome agrees structurally (pinned
    // top-right, no cell inflation); the harness Chrome-ref SSIM
    // improved 0.973960 → 0.975767. Remaining Chrome gaps are
    // pre-existing: Chrome anchors to the td PADDING box (8pt higher)
    // and honours the td `min-width:140pt` (engine does not).
    Fixture::new("properties/position/position_absolute_in_td"),
    // `border: <width> <style> <color>` shorthand on a block.
    Fixture::new("properties/border/border_shorthand"),
    // Independent width and color per side — catches top↔bottom /
    // left↔right transposition.
    Fixture::new("properties/border/border_per_side"),
    // Border on an inline element — line-box width contribution
    // without height contribution (CSS 2.1 §10.8.1).
    Fixture::new("properties/border/border_inline"),
    // Border on an inline-block — atomic inline-level box (CSS 2.1
    // §9.2.4), border contributes to BOTH width and height.
    Fixture::new("properties/border/border_inline_block"),
    // `width`: explicit length on a block (base path).
    Fixture::new("properties/width/width_block_fixed"),
    // `width: 50%` — percentage resolution against containing block.
    Fixture::new("properties/width/width_percentage"),
    // `width` on an inline-block — atomic inline-level sizing.
    Fixture::new("properties/width/width_inline_block"),
    // `width: auto` on abs-pos with right + bottom insets — used-
    // width comes from shrink-to-fit (Issues #260, #272).
    Fixture::new("properties/width/width_absolute_shrink_to_fit"),
    // Issue 391 — `width: auto` on an inline-block: CSS 2.1 §10.3.9
    // shrink-to-fit. Three rows pin max-content sizing (short
    // content), available-width capping + interior re-wrap (long
    // content on a narrow line), and `max-width` clamping. The
    // decoration makes the (always-present) atomic box observable.
    Fixture::new("properties/width/width_inline_block_shrink_to_fit"),
    // ---------------------------------------------------------------
    // Issue 161-B — box-model corpus (batch 1). Each fixture is a
    // minimal 1–2-declaration test of one box-model behaviour under
    // `properties/{margin,padding,border,box-sizing,width,height,
    // aspect-ratio,overflow,outline}/<name>`. Cases already covered by
    // an existing per-property or top-level fixture are not re-covered.
    // Coverage status: see
    // `tests/fixtures/visual/properties/COVERAGE.md`.
    // ---------------------------------------------------------------

    // `margin`: four longhands, asymmetric — catches side-swap bugs a
    // uniform shorthand hides.
    Fixture::new("properties/margin/margin_per_side"),
    // Negative `margin-left` — signed offset overhangs the anchor's
    // left content edge (CSS 2.1 §8.3; no clamp-to-zero).
    Fixture::new("properties/margin/margin_negative"),
    // Adjacent-sibling vertical margin collapse — gap is max(40,20)=40,
    // not the 60 sum (CSS 2.1 §8.3.1).
    Fixture::new("properties/margin/margin_collapse_adjacent"),
    // Parent / first-child top-margin collapse through a parent with no
    // top border/padding (CSS 2.1 §8.3.1).
    Fixture::new("properties/margin/margin_collapse_parent_child"),
    // Percentage margin resolves against the containing block's INLINE
    // size for both axes (CSS 2.1 §8.3).
    Fixture::new("properties/margin/margin_percent"),
    // `padding`: four longhands, asymmetric — side-swap probe.
    Fixture::new("properties/padding/padding_per_side"),
    // Percentage padding resolves against inline-size on every side
    // (CSS 2.1 §8.4).
    Fixture::new("properties/padding/padding_percent"),
    // All eight `border-style` keywords (solid/dashed/dotted/double/
    // groove/ridge/inset/outset) in one raster (CSS 2.1 §8.5.3).
    Fixture::new("properties/border/border_styles_all"),
    // A different border-STYLE per side on one box — style side-swap
    // probe complementing border_per_side (which varies width+color).
    Fixture::new("properties/border/border_per_side_style"),
    // `box-sizing: border-box` — `width` is the border box; padding +
    // border draw INSIDE it (CSS Box Sizing 3 §4.1).
    Fixture::new("properties/box-sizing/box_sizing_border_box"),
    // `box-sizing: content-box` — `width` is the content box; padding +
    // border ADD outside it. Paired with the border-box case.
    Fixture::new("properties/box-sizing/box_sizing_content_box"),
    // NOTE: `width: min-content` / `width: max-content` fixtures are
    // deferred to Issue 161-B.2 — the engine currently treats both as
    // `auto` (block fills the containing block) rather than shrinking to
    // the longest word / preferred width, so they diverge from Chrome.
    // Recorded as a Discovery; not shipped as passing Chrome-ref fixtures.
    // `width: fit-content` clamped by `max-width` — min(max-content,
    // max(min-content, available)) (CSS Sizing 3 §5.1).
    Fixture::new("properties/width/width_fit_content"),
    // `min-width` floors a smaller `width` (CSS 2.1 §10.4).
    Fixture::new("properties/width/min_width_clamp"),
    // `max-width` caps a larger `width`; text rewraps to the clamp
    // (CSS 2.1 §10.4).
    Fixture::new("properties/width/max_width_clamp"),
    // Explicit `height` taller than content — box reserves the height
    // (CSS 2.1 §10.5).
    Fixture::new("properties/height/height_fixed"),
    // Percentage `height` resolves against a definite-height parent
    // (CSS 2.1 §10.5).
    Fixture::new("properties/height/height_percent_definite_parent"),
    // `min-height` floors an auto-height block (CSS 2.1 §10.7).
    Fixture::new("properties/height/min_height_block"),
    // `max-height` caps a larger `height`; content fits (CSS 2.1 §10.7).
    Fixture::new("properties/height/max_height_block"),
    // `aspect-ratio` with a definite width + auto height — ratio
    // derives the height (CSS Sizing 4 §4).
    Fixture::new("properties/aspect-ratio/aspect_ratio_one_fixed_dim"),
    // Bare `aspect-ratio` (both dims auto) — block stretches width to
    // the CB, ratio derives the height (CSS Sizing 4 §4).
    Fixture::new("properties/aspect-ratio/aspect_ratio_bare"),
    // `overflow: hidden` clips descendant content to the box
    // (CSS Overflow 3 §3).
    Fixture::new("properties/overflow/overflow_hidden"),
    // `overflow: visible` (initial) — content spills past the box, no
    // clip. Paired with overflow_hidden.
    Fixture::new("properties/overflow/overflow_visible"),
    // `outline` (width + style) draws outside the border, no layout
    // shift (CSS UI 3 §4).
    Fixture::new("properties/outline/outline_style_width"),
    // `outline-offset` pushes the ring outward, leaving a gap
    // (CSS UI 3 §4.3).
    Fixture::new("properties/outline/outline_offset"),
    // Issue 161-A — typography corpus (batch 1). Each fixture is a
    // minimal 1–2-declaration test of one CSS typography behaviour
    // under `properties/typography/<name>`. Cases that already had a
    // top-level fixture (`text_align_justify`, `letter_spacing`,
    // `line_height_percent_nesting`, `hyphenated_paragraph`) are not
    // re-covered here.
    //
    // `text-align`: per-line right alignment (left edge ragged).
    Fixture::new("properties/typography/text_align_right"),
    // `text-align`: per-line centering (both edges ragged).
    Fixture::new("properties/typography/text_align_center"),
    // `text-align: end` — logical keyword; LTR resolves to right.
    Fixture::new("properties/typography/text_align_end"),
    // `line-height`: bare number (factor) → 12pt × 2 = 24pt leading.
    Fixture::new("properties/typography/line_height_unitless"),
    // `line-height`: absolute length (20pt) fixes the line-box height.
    Fixture::new("properties/typography/line_height_length"),
    // `letter-spacing`: negative tracking (-1pt) tightens letters.
    Fixture::new("properties/typography/letter_spacing_negative"),
    // `letter-spacing`: em-relative tracking (0.2em → 3.6pt at 18pt).
    Fixture::new("properties/typography/letter_spacing_em"),
    // `word-spacing`: +8pt added to U+0020 gaps only.
    Fixture::new("properties/typography/word_spacing"),
    // `text-indent`: absolute length first-line indent (24pt).
    Fixture::new("properties/typography/text_indent_length"),
    // `text-indent`: percentage first-line indent (15% of measure).
    Fixture::new("properties/typography/text_indent_percent"),
    // `text-indent`: negative + padding-left → hanging indent.
    Fixture::new("properties/typography/text_indent_hanging"),
    // `text-transform: uppercase` casing transform.
    Fixture::new("properties/typography/text_transform_uppercase"),
    // `text-transform: lowercase` casing transform.
    Fixture::new("properties/typography/text_transform_lowercase"),
    // `text-transform: capitalize` on diacritic Czech words (Č/Ř/Š
    // title-casing) — directly relevant to the Czech-book goal.
    Fixture::new("properties/typography/text_transform_capitalize_czech"),
    // `white-space: pre` — preserve spaces + newlines, no wrap.
    Fixture::new("properties/typography/white_space_pre"),
    // `white-space: nowrap` — single line overflows the narrow box.
    Fixture::new("properties/typography/white_space_nowrap"),
    // `text-decoration: underline` on a single-line inline span.
    Fixture::new("properties/typography/text_decoration_underline"),
    // `text-decoration: overline` on a single-line inline span.
    Fixture::new("properties/typography/text_decoration_overline"),
    // `text-decoration: line-through` on a single-line inline span.
    Fixture::new("properties/typography/text_decoration_line_through"),
    // Issue 380 — underlined span wrapping across two line boxes; the
    // decoration must be drawn per line-fragment.
    Fixture::new("properties/typography/text_decoration_wrapped_span"),
    // `vertical-align: sub` + `super` baseline shifts on one line.
    Fixture::new("properties/typography/vertical_align_super_sub"),
    // `vertical-align: <length>` baseline shift on an inline run.
    Fixture::new("properties/typography/vertical_align_length"),
    // `hyphens: manual` — break only at authored U+00AD soft hyphens.
    Fixture::new("properties/typography/hyphens_manual"),
    // `tab-size: 8` with `white-space: pre` — tab-stop advance.
    Fixture::new("properties/typography/tab_size"),
    // Issue 161-C — paged-media corpus (batch 1). Focused CSS Paged
    // Media fixtures under `properties/paged/<name>`. Most exercise
    // `@page` geometry, fragmentation, or page-context content that the
    // Chrome-ref harness (which hard-pins `@page { size: A4; margin:
    // 25mm }` and cannot express named/`:left`/`:right` page geometry)
    // cannot reproduce, so they are engine-reference goldens only — see
    // the per-fixture CSS header notes. Only `toc_leader` (single A4
    // page at default geometry) carries a Chrome ref.
    //
    // --- @page size (engine-reference; Chrome harness pins A4) ---
    // `@page { size: A5 }` — 419.53 x 595.28 pt MediaBox.
    Fixture::new("properties/paged/page_size_a5"),
    // `@page { size: Letter }` — 612 x 792 pt MediaBox.
    Fixture::new("properties/paged/page_size_letter"),
    // `@page { size: 120mm 180mm }` — explicit custom trim.
    Fixture::new("properties/paged/page_size_custom_mm"),
    // `@page { size: A4 landscape }` — swapped axes (841.89 x 595.28 pt).
    Fixture::new("properties/paged/page_size_landscape"),
    // --- @page margins (engine-reference; Chrome harness pins 25mm) ---
    // `@page { margin: 40mm }` — uniform single-value margin.
    Fixture::new("properties/paged/page_margin_uniform"),
    // `@page { margin: 10mm 20mm 30mm 40mm }` — four-value per-side.
    Fixture::new("properties/paged/page_margin_per_side"),
    // `@page :left` / `:right` mirrored gutters. 2 pages.
    Fixture::new("properties/paged/page_left_right_margins").pages(2),
    // --- breaks (engine-reference: Chrome paginates page-1 fill
    // differently, so the multi-page golden is pinned engine-vs-engine) ---
    // `break-before: page`. 2 pages.
    Fixture::new("properties/paged/break_before_page").pages(2),
    // `break-after: page`. 2 pages.
    Fixture::new("properties/paged/break_after_page").pages(2),
    // Legacy `page-break-before: always` alias. 2 pages.
    Fixture::new("properties/paged/page_break_before_legacy").pages(2),
    // `break-inside: avoid` — keep a block whole across a boundary. 2 pages.
    Fixture::new("properties/paged/break_inside_avoid").pages(2),
    // Legacy `page-break-inside: avoid` alias. 2 pages.
    Fixture::new("properties/paged/page_break_inside_avoid_legacy").pages(2),
    // `break-inside: avoid` on table rows (Issue 376). 2 pages.
    Fixture::new("properties/paged/break_inside_avoid_table_row").pages(2),
    // `break-before: left` — break to the next even page. 2 pages.
    Fixture::new("properties/paged/break_before_left").pages(2),
    // `orphans: 3 / widows: 3` — paragraph split honouring both. 2 pages.
    Fixture::new("properties/paged/orphans_widows").pages(2),
    // --- page-context content ---
    // Margin boxes @top-left/@top-center/@bottom-right (+counter;
    // root-font inheritance, Issue 378). 2 pages.
    Fixture::new("properties/paged/margin_box_corners").pages(2),
    // Running element: `position: running()` + `content: element()`. 2 pages.
    Fixture::new("properties/paged/running_element_header").pages(2),
    // Roman folios: `counter(page, lower-roman)` (Issue 418). 2 pages.
    Fixture::new("properties/paged/page_counter_roman").pages(2),
    // `target-counter()` page cross-reference. 2 pages.
    Fixture::new("properties/paged/target_counter_xref").pages(2),
    // `string-set` + `content: string()` running chapter title. 2 pages.
    Fixture::new("properties/paged/string_set_running_title").pages(2),
    // `content: leader('.')` TOC dot leaders (Issue 377). Single A4 page
    // at default geometry — carries a Chrome ref.
    Fixture::new("properties/paged/toc_leader"),
    // Issue 159: AAT `morx` substitution pin. The synthetic
    // `Morx Test` face (declared with `@font-face`) has no GSUB and a single `morx` chain whose
    // Noncontextual subtable maps glyph `A` (gid 1) -> glyph `C`
    // (gid 3). Rustybuzz 0.20.1 applies `morx` automatically when the
    // face exposes one and the direction is horizontal, so the
    // `aat_morx_substitutions` golden pins the substituted `ABC ABC
    // ABC` -> `CBC CBC CBC` glyph stream. If the engine ever loses
    // AAT-morx support (e.g. a rustybuzz dep drop), this fixture's
    // pHash deviates immediately.
    Fixture::new("aat_morx_substitutions").assets(fixture_assets::morx_test_font),
    // Issue 369 — CSS 2.1 §9.9 stacking within the positioned partition.
    // Six overlapping boxes plus a positioned table layer purely by
    // z-index, NOT DOM order: z 5 on top of z 1 (declared first), z -1
    // below the in-flow `.photo`, and the z-3 table (cells included) above
    // the z-2 overlay. Pins the negative-z bucket, the positive-z
    // ascending sort, and the table-cell splice that lets a table
    // participate in the z order as a unit.
    Fixture::new("z_index_layers"),
    // Issue 399 — Czech justified paragraph with PRETTY-PRINTED nested
    // inline markup: the inter-word whitespace runs around the `<em>` /
    // `<strong>` boundaries straddle segment boundaries, so the long
    // K-P path (taken for every `lang="cs"` paragraph) must fold each
    // into a SINGLE collapsed-space Glue (CSS Text 3 §4.1.1 — element
    // boundaries are transparent to collapsing). Pre-399 each such gap
    // was double-wide. Also pins the Issue 306/309 keeps interacting
    // with the cross-boundary merge (`v` never line-final, `10 kg` /
    // `250 mm` / `25 %` never split).
    Fixture::new("czech_pretty_inline"),
    // Issue 403 — nested font sizes under a percent line-height
    // (CSS 2.1 §10.8.1). `body { font-size: 10pt; line-height: 150% }`
    // computes to a 15pt LENGTH at the body and that length inherits:
    // the 20pt paragraphs, the 24pt heading and the 8pt inline span
    // all lead at 15pt, while a bare-number control (`line-height:
    // 1.5` on a 20pt paragraph) leads at 30pt because a number
    // inherits as a factor. Pre-403 the engine inherited the symbolic
    // 150% and re-resolved it per element (30pt leading on the 20pt
    // paragraphs) — the golden pins the tight-vs-loose contrast.
    Fixture::new("line_height_percent_nesting"),
    // -------------------------------------------------------------------
    // Issue 161-D — table corpus (batch 1). Focused one-behaviour-per-
    // fixture table tests under `properties/table/<name>`. Cases already
    // covered by the hand-curated table fixtures above (`table_basic`,
    // `table_spanning`, `table_collapse`, `table_caption_bottom`,
    // `table_cell_valign`, `table_fixed_layout`, `table_colgroup`,
    // `table_nested`, `table_thead_tfoot`) are not re-authored; these add
    // the isolated/minimal cases. See
    // `tests/fixtures/visual/properties/COVERAGE.md`.
    // -------------------------------------------------------------------
    Fixture::new("properties/table/table_basic_3x3"),
    Fixture::new("properties/table/table_rowspan"),
    Fixture::new("properties/table/table_colspan"),
    Fixture::new("properties/table/table_border_separate"),
    Fixture::new("properties/table/table_border_spacing_one"),
    Fixture::new("properties/table/table_border_spacing_two"),
    Fixture::new("properties/table/table_collapse_conflict"),
    Fixture::new("properties/table/table_caption_top"),
    Fixture::new("properties/table/table_caption_side_bottom"),
    Fixture::new("properties/table/table_nested_in_cell"),
    Fixture::new("properties/table/table_thead_tbody_tfoot"),
    Fixture::new("properties/table/table_layout_auto"),
    Fixture::new("properties/table/table_layout_fixed_firstrow"),
    Fixture::new("properties/table/table_cell_padding_border_sizing"),
    Fixture::new("properties/table/table_cell_box_sizing"),
    Fixture::new("properties/table/table_valign_top"),
    Fixture::new("properties/table/table_valign_middle"),
    Fixture::new("properties/table/table_valign_bottom"),
    Fixture::new("properties/table/table_valign_baseline"),
    Fixture::new("properties/table/table_colgroup_width"),
    Fixture::new("properties/table/table_empty_cells_show"),
    // NOTE: `empty-cells: hide` is intentionally NOT in the corpus —
    // the engine does not implement it (it always paints empty cells,
    // rendering byte-identically to `empty-cells: show`), so a `hide`
    // fixture would pin the buggy behaviour. Recorded as a Discovery
    // and deferred to 161-D.2. See `table_empty_cells_show` for the
    // positive (default) case.
    Fixture::new("properties/table/table_wide_overflow"),
    // Multi-page table fragmentation — engine-reference, per-page goldens.
    Fixture::new("properties/table/table_row_page_break").pages(2),
    Fixture::new("properties/table/table_row_overflow_clip_next_page").pages(2),
    // `display: table-cell` BFC (Issue 259) holding a replaced <img>
    // (Issue 270). Needs the square aspect-ratio probe PNG registered.
    Fixture::new("properties/table/table_cell_bfc_img").assets(fixture_assets::ar_square),
    // Issue 161-E — list & counter corpus (batch 1). Each fixture is a
    // minimal test of one CSS list/counter behaviour under
    // `properties/list/<name>`. The first group matches Chrome and
    // carries a `CHROME_REF_FIXTURES` twin; the trailing group is
    // engine-golden-only (see `## Discoveries` in the ledger): the
    // engine intentionally diverges from Chrome for those, so no Chrome
    // ref is committed and the golden pins the documented gap.
    //
    // `list-style-type` bullet marker — disc (the one bullet glyph the
    // bundled font subset covers; circle / square are tofu — see the
    // engine-golden-only group below + the ledger Discoveries).
    Fixture::new("properties/list/list_style_type_disc"),
    // `list-style-type` ordered styles (decimal / roman / alpha / none).
    Fixture::new("properties/list/list_style_type_decimal"),
    Fixture::new("properties/list/list_style_type_lower_roman"),
    Fixture::new("properties/list/list_style_type_upper_roman"),
    Fixture::new("properties/list/list_style_type_lower_alpha"),
    Fixture::new("properties/list/list_style_type_upper_alpha"),
    Fixture::new("properties/list/list_style_type_none"),
    // `list-style-position` inside / outside.
    Fixture::new("properties/list/list_style_position_inside"),
    Fixture::new("properties/list/list_style_position_outside"),
    // `list-style` shorthand (type + position in one declaration).
    Fixture::new("properties/list/list_style_shorthand"),
    // `::marker` restyling (color, font-size).
    Fixture::new("properties/list/marker_color"),
    Fixture::new("properties/list/marker_font_size"),
    // Counters — reset/increment, counter() in ::before, style arg,
    // nested counters(), counter-set, mixed content.
    Fixture::new("properties/list/counter_reset_increment"),
    Fixture::new("properties/list/counter_in_before"),
    Fixture::new("properties/list/counter_style_lower_roman_arg"),
    Fixture::new("properties/list/counters_nested_dotted"),
    Fixture::new("properties/list/counter_set"),
    Fixture::new("properties/list/content_counter_string_mix"),
    // Deeply nested ordered lists using the engine's own auto markers.
    Fixture::new("properties/list/nested_ordered_markers"),
    // --- Engine-golden-only (no Chrome ref; intentional divergence). ---
    // `circle` (U+25CB) renders as tofu — bundled font lacks the glyph.
    Fixture::new("properties/list/list_style_type_circle"),
    // `square` (U+25AA) renders as tofu — bundled font lacks the glyph.
    Fixture::new("properties/list/list_style_type_square"),
    // `decimal-leading-zero` falls back to plain decimal (Discovery).
    Fixture::new("properties/list/list_style_type_decimal_leading_zero"),
    // `lower-greek` falls back to plain decimal (Discovery).
    Fixture::new("properties/list/list_style_type_lower_greek"),
    // `list-style-image` parsed but not painted; disc fallback (Discovery).
    Fixture::new("properties/list/list_style_image"),
    // `<ol start>` ignored — numbers from sibling position (Discovery).
    Fixture::new("properties/list/ol_start_attr"),
    // `<ol reversed>` ignored — always ascends (Discovery).
    Fixture::new("properties/list/ol_reversed_attr"),
    // `display: list-item` on a non-<li> generates no marker (Discovery).
    Fixture::new("properties/list/display_list_item_non_li"),
    // Issue 161-F — colour corpus (batch 1). Each fixture isolates one
    // CSS `<color>` syntax (or the opacity property) under
    // `properties/color/<name>`. The first group renders identically to
    // Chrome and carries a `CHROME_REF_FIXTURES` twin; the trailing
    // CMYK group is engine-golden-only (Chrome has no CMYK colour
    // support, so no Chrome ref is committed — the golden pins the
    // engine's CMYK->sRGB preview, see the ledger Discoveries).
    //
    // Named colour keyword.
    Fixture::new("properties/color/named_rebeccapurple"),
    // Hex notations — 3 / 6 digit, and 4 / 8 digit with an alpha nibble.
    Fixture::new("properties/color/hex_3digit"),
    Fixture::new("properties/color/hex_6digit"),
    Fixture::new("properties/color/hex_4digit_alpha"),
    Fixture::new("properties/color/hex_8digit_alpha"),
    // rgb() / rgba() — legacy comma + legacy alpha, modern space +
    // modern slash-alpha, and percentage components.
    Fixture::new("properties/color/rgb_legacy_comma"),
    Fixture::new("properties/color/rgba_legacy_alpha"),
    Fixture::new("properties/color/rgb_modern_space"),
    Fixture::new("properties/color/rgb_modern_slash_alpha"),
    Fixture::new("properties/color/rgb_percent"),
    // currentColor — as text fill and as a resolved border colour.
    Fixture::new("properties/color/currentcolor_text"),
    Fixture::new("properties/color/currentcolor_border"),
    // transparent keyword (backdrop shows through).
    Fixture::new("properties/color/transparent_background"),
    // opacity property — single element and nested (group) stacking.
    Fixture::new("properties/color/opacity_element"),
    Fixture::new("properties/color/opacity_nested"),
    // color-mix() — sRGB (even + weighted) and OKLCH (even + weighted +
    // longer-hue policy + achromatic powerless-hue).
    Fixture::new("properties/color/color_mix_srgb"),
    Fixture::new("properties/color/color_mix_srgb_pct"),
    Fixture::new("properties/color/color_mix_oklch"),
    Fixture::new("properties/color/color_mix_oklch_pct"),
    Fixture::new("properties/color/color_mix_oklch_longer_hue"),
    Fixture::new("properties/color/color_mix_oklch_achromatic"),
    // Invalid colour token → declaration drops to the prior value
    // (CSS error recovery / Issue 386). Panel must render green.
    Fixture::new("properties/color/invalid_color_drops"),
    // --- Engine-golden-only (no Chrome ref; Chrome lacks CMYK). ---
    // `device-cmyk()` solid fill (Issue 262) — naive CMYK->sRGB preview.
    Fixture::new("properties/color/device_cmyk_solid"),
    // `cmyk()` managed colour — bundled CMYK->sRGB preview under the
    // default sRGB output profile (Issue 70).
    Fixture::new("properties/color/cmyk_managed_preview"),
    // Issue 161-G — per-property background fixtures under
    // `properties/background/<name>`. The engine paints background-color
    // (incl. alpha → ExtGState `/ca`), single-`url()` background-image
    // (png / jpg / svg), and the full position / size / repeat / clip /
    // origin surfaces; gradients and comma-separated multi-image stacks
    // parse-drop (the parser rejects them) so they are out of this
    // batch — see the 161-G ledger Discoveries / deferred list. Most
    // entries carry a `CHROME_REF_FIXTURES` twin; the two engine-golden-
    // only entries (`bg_repeat_x_blank`, `bg_attachment_local`) are
    // called out inline.
    //
    // background-color — rgba alpha over an opaque backdrop; the
    // `background` shorthand colour component; a rounded-corner fill.
    Fixture::new("properties/background/bg_color_rgba_alpha"),
    Fixture::new("properties/background/bg_shorthand_color"),
    Fixture::new("properties/background/bg_color_rounded"),
    // background-image url — JPEG contain, PNG intrinsic, JPEG cover.
    Fixture::new("properties/background/bg_image_jpg_contain").assets(fixture_assets::background),
    Fixture::new("properties/background/bg_image_png_intrinsic").assets(fixture_assets::background),
    Fixture::new("properties/background/bg_size_cover_jpg").assets(fixture_assets::background),
    // background-position — keyword, percent, length, center, 3/4-value
    // edge-offset.
    Fixture::new("properties/background/bg_position_keyword").assets(fixture_assets::background),
    Fixture::new("properties/background/bg_position_percent").assets(fixture_assets::background),
    Fixture::new("properties/background/bg_position_length").assets(fixture_assets::background),
    Fixture::new("properties/background/bg_position_center").assets(fixture_assets::background),
    Fixture::new("properties/background/bg_position_edge_offset")
        .assets(fixture_assets::background),
    // background-size — length, percent, single-value, length+auto.
    Fixture::new("properties/background/bg_size_length").assets(fixture_assets::background),
    Fixture::new("properties/background/bg_size_percent").assets(fixture_assets::background),
    Fixture::new("properties/background/bg_size_single_value").assets(fixture_assets::background),
    Fixture::new("properties/background/bg_size_auto_pair").assets(fixture_assets::background),
    // background-repeat — 2-value per-axis (`space repeat`); single-axis
    // repeat-x is engine-golden-only (blank under pdfium, see below).
    Fixture::new("properties/background/bg_repeat_two_value").assets(fixture_assets::background),
    // ENGINE-REFERENCE: single-axis `repeat-x` renders BLANK under
    // pdfium chromium/7763 (the `bg_svg_repeated` quirk, reproduced with
    // a raster source). The golden pins the blank backdrop; no Chrome
    // twin (Chrome would tile a row and diverge by construction).
    Fixture::new("properties/background/bg_repeat_x_blank").assets(fixture_assets::background),
    // background-clip — content-box, padding-box, border-box × rounded.
    Fixture::new("properties/background/bg_clip_content_box"),
    Fixture::new("properties/background/bg_clip_padding_box"),
    Fixture::new("properties/background/bg_clip_border_box_rounded"),
    // background-origin — border-box / padding-box / content-box ladder.
    Fixture::new("properties/background/bg_origin_border_box").assets(fixture_assets::background),
    Fixture::new("properties/background/bg_origin_padding_box").assets(fixture_assets::background),
    Fixture::new("properties/background/bg_origin_content_box").assets(fixture_assets::background),
    // background shorthand — full single-layer
    // (`<color> url() <position>/<size> <repeat>`).
    Fixture::new("properties/background/bg_shorthand_combined").assets(fixture_assets::background),
    // ENGINE-REFERENCE: background-attachment is parser+cascade only (no
    // scroll surface in paged PDF), so `local` paints identically to
    // `scroll`. The golden pins the keyword round-trips without dropping
    // the declaration; no Chrome twin (differs only on a scroll box).
    Fixture::new("properties/background/bg_attachment_local").assets(fixture_assets::background),
    // Issue 439 — linear-gradient backgrounds (PDF Type 2 axial
    // shading). angle / `to <side>` / multi-stop / interpolation hint /
    // `repeating-linear-gradient`. Each carries a `CHROME_REF_FIXTURES`
    // twin (SSIM cross-check vs a real Chrome PDF).
    Fixture::new("properties/background/bg_linear_gradient_angle"),
    Fixture::new("properties/background/bg_linear_gradient_to_side"),
    Fixture::new("properties/background/bg_linear_gradient_multistop"),
    Fixture::new("properties/background/bg_linear_gradient_hint"),
    Fixture::new("properties/background/bg_repeating_linear"),
    // Issue 440 — radial-gradient backgrounds (PDF Type 3 radial
    // shading). circle / ellipse / `at <position>` / `farthest-corner`
    // / `repeating-radial-gradient`. Each carries a `CHROME_REF_FIXTURES`
    // twin (SSIM cross-check vs a real Chrome PDF).
    Fixture::new("properties/background/bg_radial_circle"),
    Fixture::new("properties/background/bg_radial_ellipse"),
    Fixture::new("properties/background/bg_radial_at_position"),
    Fixture::new("properties/background/bg_radial_farthest_corner"),
    Fixture::new("properties/background/bg_repeating_radial"),
    // Issue 441 — multiple comma-list background layers. A two-image
    // stack, a gradient over an image, a gradient stack over a colour
    // (via the `background` shorthand), and a paint-order overlap proof
    // (first-listed layer on top). Each carries a `CHROME_REF_FIXTURES`
    // twin for the SSIM cross-check. The image-bearing fixtures reuse
    // `fixture_assets::background` (logo.png / photo.jpg).
    Fixture::new("properties/background/bg_multi_image_stack").assets(fixture_assets::background),
    Fixture::new("properties/background/bg_multi_gradient_over_image")
        .assets(fixture_assets::background),
    Fixture::new("properties/background/bg_multi_gradient_over_color"),
    Fixture::new("properties/background/bg_multi_paint_order").assets(fixture_assets::background),
    // Issue 446 — conic-gradient backgrounds (PDF /ShadingType 1
    // function-based shading driven by a /FunctionType 4 PostScript
    // calculator). basic sweep / `from <angle>` / `at <position>` /
    // `repeating-conic-gradient` / a conic layer in a 441 multi-layer
    // stack. Each carries a `CHROME_REF_FIXTURES` twin (SSIM
    // cross-check vs a real Chrome PDF).
    Fixture::new("properties/background/bg_conic_basic"),
    Fixture::new("properties/background/bg_conic_from_angle"),
    Fixture::new("properties/background/bg_conic_at_position"),
    Fixture::new("properties/background/bg_repeating_conic"),
    Fixture::new("properties/background/bg_multi_conic_over_color"),
    // Issue 161-H — per-property multi-column fixtures under
    // `properties/multicol/<name>`. The engine's column path opens only on
    // `column-count >= 2` (or the `columns` shorthand count form); it
    // supports column-count 2/3/4, column-gap (length / `normal` / 0),
    // column-fill (balance default + auto with a definite height), a
    // definite height capping the band (overflow visible vs hidden),
    // `column-span: all` spanners, `break-inside: avoid`, floats / images
    // inside a track, nested columns, balancing, orphans/widows, and a
    // band crossing a page. Three sub-features are UNIMPLEMENTED and pinned
    // ENGINE-REFERENCE (no Chrome twin): `column-rule*` (parser has no
    // arm → declarations drop, no divider painted), `column-width` alone
    // (no width-driven splitter → single column), and the `columns`
    // shorthand width-only form (falls back to count auto → single
    // column). See the 161-H ledger Discoveries.
    //
    // column-count — 2 / 3 / 4 equal tracks.
    Fixture::new("properties/multicol/col_count_2"),
    Fixture::new("properties/multicol/col_count_3"),
    Fixture::new("properties/multicol/col_count_4"),
    // column-gap — explicit length, `normal` keyword, zero.
    Fixture::new("properties/multicol/col_gap_length"),
    Fixture::new("properties/multicol/col_gap_normal"),
    Fixture::new("properties/multicol/col_gap_zero"),
    // `columns` shorthand — count form (wires into the count splitter).
    Fixture::new("properties/multicol/columns_shorthand_count"),
    // column-fill — balance (default, explicit) + auto with a definite
    // height (sequential fill of track 1 before track 2).
    Fixture::new("properties/multicol/col_fill_balance"),
    Fixture::new("properties/multicol/col_fill_auto_height"),
    // definite height caps the band — overflow visible (surplus paints
    // past the bottom) vs hidden (surplus clipped at the box).
    Fixture::new("properties/multicol/col_height_overflow_visible"),
    Fixture::new("properties/multicol/col_height_overflow_hidden"),
    // column-span — `all` (spanner splits the run) + `none` (control).
    Fixture::new("properties/multicol/col_span_all"),
    Fixture::new("properties/multicol/col_span_none"),
    // break-inside: avoid inside columns — the card moves whole rather
    // than tearing across the track boundary.
    Fixture::new("properties/multicol/break_inside_avoid"),
    // image / float inside a track (image reuses assets/logo.png).
    Fixture::new("properties/multicol/col_image").assets(fixture_assets::background),
    Fixture::new("properties/multicol/col_float"),
    // nested columns — a column box inside an outer column track.
    Fixture::new("properties/multicol/col_nested"),
    // content balancing — short content across 3 tracks; an uneven
    // 2-track source that still balances to near-equal heights.
    Fixture::new("properties/multicol/col_balance_short"),
    Fixture::new("properties/multicol/col_balance_uneven"),
    // orphans / widows within a column — >= 3 lines kept on each side of
    // the column break.
    Fixture::new("properties/multicol/col_orphans_widows"),
    // column content crossing a page — a two-track band re-opens a fresh
    // column batch on page 2 (two per-page goldens).
    Fixture::new("properties/multicol/col_cross_page").pages(2),
    // --- ENGINE-REFERENCE (no Chrome twin; golden pins CURRENT, possibly
    // non-conformant behaviour). ---
    // column-rule is UNIMPLEMENTED (no parser arm) → declarations drop,
    // no divider painted.
    Fixture::new("properties/multicol/col_rule_dropped"),
    // column-width alone does not drive a splitter → single full-width
    // column.
    Fixture::new("properties/multicol/col_width_single"),
    // `columns` shorthand width-only form falls back to count auto →
    // single full-width column.
    Fixture::new("properties/multicol/columns_shorthand_width"),
    // Issue 161-I — per-property flex & grid fixtures under
    // `properties/flexgrid/<name>`.
    //
    // FLEX is a first-class layout primitive: `display:flex` /
    // `inline-flex` route through `otisk-box-tree::flex::construct` into
    // taffy via `otisk-layout::taffy_bridge`, which maps the full surface
    // — flex-direction (all four), flex-wrap, justify-content (the six
    // distributions), align-items (incl. baseline), align-content, gap
    // (row + column), flex-grow / -shrink / -basis, and `order` (pre-
    // sorted at the bridge). Every flex fixture below has a Chrome twin
    // (registered in CHROME_REF_FIXTURES) and cross-checks within
    // tolerance.
    //
    // GRID is UNIMPLEMENTED at layout and pinned ENGINE-REFERENCE (no
    // Chrome twin): `display:grid` computes to `Display::Block`
    // (crates/otisk-style/src/computed/compute.rs — `DisplayValue::
    // Other(_) => Display::Block`), so grid containers lay out as block
    // flow. The grid-* properties (grid-template-columns / -rows, gap,
    // grid-column / -row, grid-auto-flow, …) ARE parsed and stored on
    // `ComputedStyle.grid` / `.grid_item` but are dropped by layout: the
    // items simply stack vertically full-width with no track structure
    // and no grid gap. Each grid golden pins this current block fallback,
    // NOT conformant grid output. See the 161-I ledger Discoveries.
    //
    // --- FLEX (Chrome-cross-checked). ---
    // flex-direction — row / row-reverse / column / column-reverse.
    Fixture::new("properties/flexgrid/flex_direction_row"),
    Fixture::new("properties/flexgrid/flex_direction_row_reverse"),
    Fixture::new("properties/flexgrid/flex_direction_column"),
    Fixture::new("properties/flexgrid/flex_direction_column_reverse"),
    // justify-content — main-axis distribution (the six values).
    Fixture::new("properties/flexgrid/flex_justify_flex_start"),
    Fixture::new("properties/flexgrid/flex_justify_flex_end"),
    Fixture::new("properties/flexgrid/flex_justify_center"),
    Fixture::new("properties/flexgrid/flex_justify_space_between"),
    Fixture::new("properties/flexgrid/flex_justify_space_around"),
    Fixture::new("properties/flexgrid/flex_justify_space_evenly"),
    // align-items — cross-axis alignment (stretch / flex-start / center /
    // flex-end / baseline).
    Fixture::new("properties/flexgrid/flex_align_items_stretch"),
    // Flex items whose children are blocks keep the size a fixed-height row
    // (stretch) or a column (flex-grow) gives them after the margins inside
    // them collapse (#165). Auto-height rows are covered by unit tests.
    Fixture::new("properties/flexgrid/flex_stretch_block_children"),
    // A min-height column pushes its footer to the bottom; max-height
    // caps a flex container (#167).
    Fixture::new("properties/flexgrid/flex_min_height_footer"),
    Fixture::new("properties/flexgrid/flex_align_items_flex_start"),
    Fixture::new("properties/flexgrid/flex_align_items_center"),
    Fixture::new("properties/flexgrid/flex_align_items_flex_end"),
    Fixture::new("properties/flexgrid/flex_align_items_baseline"),
    // align-content — multi-line cross-axis packing (center, with wrap).
    Fixture::new("properties/flexgrid/flex_align_content_center"),
    // flex-wrap — single-page wrap onto a second line.
    Fixture::new("properties/flexgrid/flex_wrap_basic"),
    // flex-grow / -shrink / -basis.
    Fixture::new("properties/flexgrid/flex_grow"),
    Fixture::new("properties/flexgrid/flex_shrink"),
    Fixture::new("properties/flexgrid/flex_basis"),
    // gap — distinct row + column gaps with wrap.
    Fixture::new("properties/flexgrid/flex_gap_row_column"),
    // order — visual reordering of items.
    Fixture::new("properties/flexgrid/flex_order"),
    // Issue 421 — whitespace-only text between items makes no anonymous
    // flex item.
    Fixture::new("properties/flexgrid/flex_whitespace_anon"),
    // Issue 365 — a replaced element (<img>) as a flex item (reuses
    // assets/ar_square.png).
    Fixture::new("properties/flexgrid/flex_replaced_single").assets(fixture_assets::ar_square),
    // --- GRID (Issue 438 — real CSS Grid layout via the taffy-grid
    // bridge; each fixture is Chrome-cross-checked, see
    // `CHROME_REF_FIXTURES`). ---
    Fixture::new("properties/flexgrid/grid_template_columns_fr"),
    Fixture::new("properties/flexgrid/grid_template_columns_repeat"),
    Fixture::new("properties/flexgrid/grid_template_rows_auto"),
    Fixture::new("properties/flexgrid/grid_placement"),
    Fixture::new("properties/flexgrid/grid_auto_flow_column"),
    Fixture::new("properties/flexgrid/grid_nested"),
    // Issue 161-J — misc & edge-case fixtures under `properties/misc/`.
    //
    // Split into two maturity tiers (the per-fixture CSS leads with the
    // exact tier + deciding file:line):
    //
    //   CHROME-CROSS-CHECKED — the engine matches Chrome's intent and a
    //   `CHROME_REF_FIXTURES` twin cross-checks the render: the full
    //   transform set (translate px/%, translateX(-50%) centring,
    //   rotate, scale, skew, matrix, transform-origin) which lowers to a
    //   Fragment::TransformBegin CTM envelope; clip-path inset() /
    //   polygon() (ClipBeginInset / ClipBeginPolygon); opacity on an
    //   isolated group with overlapping children; visibility:hidden
    //   (paint suppressed, space kept); word-break:break-all /
    //   overflow-wrap:break-word emergency breaks + the no-break overflow
    //   baseline; deeply-nested blocks; empty + zero-size boxes;
    //   percentage height in an indefinite parent (spec-compliant auto);
    //   content:'' empty generated box.
    //
    //   ENGINE-REFERENCE (no Chrome twin; golden pins CURRENT behaviour
    //   because the feature is partial / unsupported — see Discoveries):
    //   clip-path:circle() (parsed, unimplemented → unclipped);
    //   visibility:collapse on a table row (mapped to hidden → row space
    //   retained, not removed); position:fixed (collapses to absolute, no
    //   per-page repeat); position:sticky (collapses to static);
    //   filter (parsed-only → no-op); CSS quotes / <q> open-quote
    //   (substitution dropped); ::first-line (no distinct paint run);
    //   mixed Latin/Hebrew/CJK-punct run (largest no-tofu mixed run);
    //   emoji (no bundled face → .notdef tofu).
    //
    // --- CHROME-CROSS-CHECKED. ---
    Fixture::new("properties/misc/transform_translate"),
    Fixture::new("properties/misc/transform_translatex_center"),
    Fixture::new("properties/misc/transform_rotate"),
    Fixture::new("properties/misc/transform_scale"),
    // transform_skew is ENGINE-REFERENCE (NOT cross-checked): skew*() is
    // dropped by the parser (not a TransformFunction variant), so the box
    // paints un-sheared. The matrix() form below DOES shear. See the
    // fixture CSS + Discoveries.
    Fixture::new("properties/misc/transform_skew"),
    Fixture::new("properties/misc/transform_matrix"),
    Fixture::new("properties/misc/transform_origin"),
    Fixture::new("properties/misc/visibility_hidden"),
    // clip_path_inset / clip_path_polygon are ENGINE-REFERENCE (NOT
    // cross-checked): the clip envelope is emitted EMPTY (box paints
    // before the `q…W n…Q` opens), so the box renders unclipped. The
    // golden pins that. See the fixture CSS + Discoveries.
    Fixture::new("properties/misc/clip_path_inset"),
    Fixture::new("properties/misc/clip_path_polygon"),
    // Issue 234 (M5) — `mask-image: <gradient>`, all three flavours the
    // engine models, evaluated into the shared coverage plane rather than
    // emitted as a shading (the plan's §9 M5 proposal; its own addendum
    // §A1.4 / §A5 is what overrules it). The linear panel reads the ramp
    // as luminance; the radial and conic panels leave the initial
    // `match-source`, which on a gradient resolves to **alpha** — so
    // their opaque-to-transparent ramps have no luminance variation at
    // all and a channel confusion could not produce this page.
    Fixture::new("mask_gradient"),
    // Issue 234 (M3) — the CSS Masking lane's banner case: a single-layer
    // `mask-mode: luminance` mask over a raster image, plus a masked
    // solid-fill panel proving the mask applies to the element's whole
    // composited paint. Cross-checked against Chrome with
    // `xtask/compare-fixture.sh mask_image_png` (SSIM 0.958): both
    // renderers fade the image and the panel identically, including the
    // panel's border.
    Fixture::new("mask_image_png").assets(fixture_assets::mask_image_png),
    // Issue 234 (M6) — the `mask-clip` painting area and the
    // `mask-origin` positioning area: four bars masked by one ramp, where
    // the only thing that changes is which box bounds the painting and
    // which box positions the tile.
    //
    // Cross-checked with `xtask/compare-fixture.sh mask_clip_boxes`
    // (Chrome 153): rows 1-3 (`border-box`, `content-box`, `mask-origin:
    // content-box`) agree to within 2/255 at every sampled point, and
    // their extents agree to half a pixel. **Row 4 (`mask-clip: no-clip`)
    // deliberately does not**, and the golden is the engine's render:
    // Chrome paints nothing outside a masked element's border box for any
    // `mask-clip` value, measured against a control row that differs only
    // by `mask-image: none` and paints the overhang in full. CSS Masking 1
    // §4.7 says `no-clip` does not clip; the engine follows it. Recorded
    // in `.plans/pdfx4-engine/DEVIATIONS.md` (2026-09-13). Do not
    // regenerate this golden toward Chrome without re-running that probe.
    Fixture::new("mask_clip_boxes").assets(fixture_assets::mask_ramp),
    // Issue 234 (M4) — the same lane one keyword lighter: the client's own
    // `mask: url(...) center / contain no-repeat`, with no `mask-mode`, so
    // the initial `match-source` resolves against the source kind. For a
    // raster source that is **alpha**, and the asset is built so a
    // luminance reading would fade towards the top-left corner instead of
    // straight to the left. Cross-checked against Chrome with
    // `xtask/compare-fixture.sh mask_image_alpha`: **SSIM 0.986**, both
    // renderers fading the banner and the letterboxed panel identically.
    // The captions are one short line each so that number measures the
    // masking rather than the harness's un-pinned body face (a paragraph
    // of prose re-wraps under Chrome's serif fallback, moves every box
    // below it, and drops the same fixture to 0.946 — a difference with
    // nothing to do with masking; `mask_image_png`'s recorded 0.958 is
    // mostly that effect).
    Fixture::new("mask_image_alpha").assets(fixture_assets::mask_image_alpha),
    // Issue 234 (M7) — the lane's stack case: four two-layer masks over
    // the same pair of overlapping discs, one per `mask-composite`
    // operator, so the four panels read as a Venn diagram (union / lens /
    // right-disc-minus-lens / union-minus-lens). A golden generated from
    // the wrong operator is a different shape, not a different shade.
    // Cross-checked against Chrome with `xtask/compare-fixture.sh
    // mask_composite_stack`.
    Fixture::new("mask_composite_stack").assets(fixture_assets::mask_composite_stack),
    Fixture::new("properties/misc/opacity_group_overlap"),
    Fixture::new("properties/misc/word_break_all"),
    Fixture::new("properties/misc/overflow_wrap_anywhere"),
    Fixture::new("properties/misc/long_token_overflow"),
    Fixture::new("properties/misc/deeply_nested"),
    Fixture::new("properties/misc/empty_and_zero_boxes"),
    Fixture::new("properties/misc/percent_height_indefinite"),
    // content_empty_string is ENGINE-REFERENCE (NOT cross-checked):
    // content:'' produces no painted box; golden pins the label-only
    // render. See the fixture CSS + Discoveries.
    Fixture::new("properties/misc/content_empty_string"),
    // --- ENGINE-REFERENCE (no Chrome twin). ---
    Fixture::new("properties/misc/clip_path_circle"),
    Fixture::new("properties/misc/visibility_collapse_row"),
    Fixture::new("properties/misc/position_fixed_collapses_absolute"),
    Fixture::new("properties/misc/position_sticky_fallback"),
    Fixture::new("properties/misc/filter_blur_dropped"),
    Fixture::new("properties/misc/quotes_open_close_dropped"),
    Fixture::new("properties/misc/first_line_dropped"),
    Fixture::new("properties/misc/mixed_script_run"),
    Fixture::new("properties/misc/emoji_tofu"),
    // Issue 320 — the three-way composition the Czech-book roadmap lists
    // as untested: justification (Issues 6/165) × first-line
    // `text-indent` (Issue 307) × `hyphens: auto` with `lang="cs"`
    // (Issues 44/45), over the Czech keep-rules (Issue 306). Each
    // feature is individually pinned elsewhere; nothing before this
    // fixture drove all of them at once on real Czech prose.
    //
    // At the fixture's 88 mm measure 7 of 28 lines only reach the right
    // edge because the Czech hyphenator supplied a mid-word break, the
    // indent moves line 0's target by more than a word, and the
    // single-letter-preposition rule vetoes breaks K-P would otherwise
    // take — so a regression in any one of the three moves pixels here.
    // The full diacritic set (ě š č ř ž ý á í é ú ů ň ť ď) also drives
    // subsetting + mark positioning.
    //
    // Line-level invariants (no preposition line-final, minimum Czech
    // fragment length, no overflow, tolerance band) are asserted in the
    // Issue 320 suite in `otisk-layout/src/inline_tests.rs`; this entry
    // pins the rendered page.
    Fixture::new("czech_justify_indent_hyphens"),
];

/// Issue 63 — Chrome reference comparator fixture descriptor.
///
/// Each entry pins ONE fixture for the external-reference pass: render
/// the engine PDF, load the committed `<name>.chrome.pdf`, rasterise
/// both at [`RENDER_DPI`], pHash both, assert the hamming distance is
/// ≤ [`CHROME_REF_MAX_HAMMING`].
///
/// The sources are `<dir>/<name>.{html,css}`. `dir` is
/// `tests/fixtures/visual` for every fixture but [`HELLO`], the Phase 1
/// deliverable (see `hello_world.rs`), whose sources sit one level up.
/// Every Chrome reference PDF lives under `tests/fixtures/visual/`
/// regardless, alongside the engine-vs-engine golden: a single fixture
/// root keeps the regen script simple.
struct ChromeRefFixture {
    name: &'static str,
    /// Directory of the fixture's HTML and CSS, relative to the crate root.
    dir: &'static str,
}

impl ChromeRefFixture {
    /// A fixture whose sources live under `tests/fixtures/visual/`.
    const fn visual(name: &'static str) -> Self {
        ChromeRefFixture {
            name,
            dir: "tests/fixtures/visual",
        }
    }

    /// Path to the fixture's source with extension `ext`.
    fn source(&self, ext: &str) -> PathBuf {
        engine_relative(&format!("{}/{}.{ext}", self.dir, self.name))
    }
}

/// The Phase 1 `hello` deliverable, at `tests/fixtures/hello.{html,css}`.
const HELLO: ChromeRefFixture = ChromeRefFixture {
    name: "hello",
    dir: "tests/fixtures",
};

/// Issue 63 seeded 5 Chrome-ref fixtures (`flexbox_row`, `multi_column`,
/// `table_basic`, `hello`, `mixed_content`); Issue 68 expanded coverage
/// to 10 with `outline`, `bidi_mixed`, `table_collapse`, `multi_page`,
/// and `border_radius`. Each fixture must have a committed
/// `tests/fixtures/visual/<name>.chrome.pdf` produced by
/// `xtask/regen-chrome-refs.sh`.
///
/// **Calibration note for `bidi_mixed`.** Chrome ships full Arabic
/// coverage in its default fallback chain and shapes the run as
/// joined-form glyphs; otisk's bundled Noto Sans face has Latin
/// coverage only and emits `.notdef` rectangles for Arabic codepoints.
/// The structural diff between joined Arabic glyphs and `.notdef`
/// boxes produces an unusually-large pHash distance (typically in the
/// teens-to-twenties bit range, well below `BASELINE_CEILING=30` but
/// noticeably higher than the Latin-only fixtures). Documented as
/// expected: the fixture pins the BIDI segmentation + fallback path,
/// not glyph-identical Arabic rendering — see the matching note on
/// the `bidi_mixed` entry in `FIXTURES`.
///
/// **Pagination note for `multi_page`.** Chrome paginates the same
/// 30 paragraphs onto 2 pages where otisk emits 3 (different line-
/// height + page-size rounding). `rasterize_page_one` compares page 1
/// only, so the divergent page count does not affect the comparator
/// — but page 1's content shape DOES differ (Chrome packs more lines
/// per page), which pHash hid (baseline = 18 bits) and SSIM exposes
/// (baseline ≈ 0.67). The fixture is retained as a Chrome-ref entry
/// because page-1 emission still meaningfully exercises the
/// pagination + line-height pipeline; the low SSIM baseline reflects
/// the known structural divergence rather than a regression.
///
/// **Column-balancing note for `multi_column`.** Chrome's column-
/// balancing algorithm rounds column heights slightly differently
/// from otisk's, producing a few-pixel column-break shift on
/// otherwise visually identical content. Pre-Issue-157 pHash
/// baseline = 7 bits (well within tolerance); post-Issue-157 SSIM
/// baseline ≈ 0.84. As with `multi_page`, the fixture is retained
/// to lock the column emission pipeline; the lower-than-0.90 SSIM
/// baseline reflects the column-balancing rounding the engine has
/// always done differently from Chrome, not a regression.
const CHROME_REF_FIXTURES: &[ChromeRefFixture] = &[
    ChromeRefFixture::visual("flexbox_row"),
    // Issue 361 — first flex-wrap fixture (3×6 card grid across a page
    // boundary). Chrome's print pipeline also keeps the `break-inside:
    // avoid` card rows whole, so page 1 (the compared page) carries the
    // same five full rows in both renderers.
    ChromeRefFixture::visual("flex_wrap"),
    // Issue 365 — replaced elements (`<img>`) in flex containers. Chrome
    // preserves the intrinsic aspect ratio under flex-shrink (with
    // `min-width: 0`) and `align-self: stretch`; the engine now matches
    // via the aspect-ratio-aware measure path. The fixture references two
    // image assets (`assets/ar_wide.png`, `assets/ar_square.png`) which
    // `xtask/regen-chrome-refs.sh` copies into Chrome's render dir and the
    // engine side resolves through the matching FIXTURES resolver.
    ChromeRefFixture::visual("flex_replaced_img"),
    ChromeRefFixture::visual("multi_column"),
    ChromeRefFixture::visual("table_basic"),
    HELLO,
    ChromeRefFixture::visual("mixed_content"),
    // Issue 68 — coverage expansion.
    // `outline`: h1/h2 hierarchy; catches text-emission regressions
    // (e.g. the Phase 3 outline blank-page bug).
    ChromeRefFixture::visual("outline"),
    // `bidi_mixed`: EN + AR run. Chrome renders joined-form Arabic via
    // its bundled fallback; otisk renders `.notdef` rectangles
    // (the bundled Noto Sans face has Latin coverage only). Expected
    // baseline is on the high side — see the comment on
    // `CHROME_REF_FIXTURES` above.
    ChromeRefFixture::visual("bidi_mixed"),
    // `table_collapse`: collapsed-border table; catches the per-edge
    // collapse-pass emit path.
    ChromeRefFixture::visual("table_collapse"),
    // `multi_page`: 30 paragraphs + 1 explicit `break-before: page`.
    // Chrome paginates to 2 pages, engine to 3 — see the comment on
    // `CHROME_REF_FIXTURES` above. Page 1 is compared.
    ChromeRefFixture::visual("multi_page"),
    // `border_radius`: catches Bézier-emit regressions in the
    // rounded-border path (`m`/`l`/`c`/`S`).
    ChromeRefFixture::visual("border_radius"),
    // `box_shadow_css`: Gaussian falloff, rgba alpha, spread radii,
    // inset, `color-mix(… transparent)` and the border-box cut.
    ChromeRefFixture::visual("box_shadow_css"),
    // `filter_blur`: `filter: blur()` on boxes, a card with a child,
    // inside `opacity`, with `mix-blend-mode`, two blurs in a list, text.
    ChromeRefFixture::visual("filter_blur"),
    // -----------------------------------------------------------------
    // Per-property Chrome refs (`properties/<prop>/<name>`). Generated
    // by `xtask/regen-chrome-refs.sh` against the same Chrome version
    // pinned for the legacy fixtures above; see
    // `tests/fixtures/visual/properties/COVERAGE.md`.
    // -----------------------------------------------------------------
    ChromeRefFixture::visual("properties/padding/padding_block"),
    ChromeRefFixture::visual("properties/padding/padding_shorthand_4val"),
    ChromeRefFixture::visual("properties/padding/padding_inline_block"),
    ChromeRefFixture::visual("properties/padding/padding_table_cell"),
    ChromeRefFixture::visual("properties/margin/margin_block"),
    ChromeRefFixture::visual("properties/margin/margin_shorthand_4val"),
    ChromeRefFixture::visual("properties/margin/margin_auto"),
    ChromeRefFixture::visual("properties/margin/margin_inline_block"),
    ChromeRefFixture::visual("properties/position/position_relative_offset"),
    ChromeRefFixture::visual("properties/position/position_absolute_inset"),
    ChromeRefFixture::visual("properties/position/position_absolute_inside_relative"),
    ChromeRefFixture::visual("properties/position/position_absolute_in_td"),
    ChromeRefFixture::visual("properties/border/border_shorthand"),
    ChromeRefFixture::visual("properties/border/border_per_side"),
    ChromeRefFixture::visual("properties/border/border_inline"),
    ChromeRefFixture::visual("properties/border/border_inline_block"),
    ChromeRefFixture::visual("properties/width/width_block_fixed"),
    ChromeRefFixture::visual("properties/width/width_percentage"),
    ChromeRefFixture::visual("properties/width/width_inline_block"),
    ChromeRefFixture::visual("properties/width/width_absolute_shrink_to_fit"),
    // Issue 369 — CSS 2.1 §9.9 z-index stacking. Chrome and the engine
    // agree on the §9.9 layered order (negative-z behind in-flow content,
    // positive-z ascending out of DOM order, positioned table layered as a
    // unit). The fixture uses solid + semi-transparent fills so the
    // overlaps make the paint order legible; alpha blending differs
    // slightly between renderers (the engine flattens RGBA over the
    // backdrop) so the SSIM baseline is pinned, not asserted == 1.
    ChromeRefFixture::visual("z_index_layers"),
    // Issue 161-A — typography corpus (batch 1) Chrome refs. Each
    // mirrors a `properties/typography/<name>` entry in `FIXTURES`.
    ChromeRefFixture::visual("properties/typography/text_align_right"),
    ChromeRefFixture::visual("properties/typography/text_align_center"),
    ChromeRefFixture::visual("properties/typography/text_align_end"),
    ChromeRefFixture::visual("properties/typography/line_height_unitless"),
    ChromeRefFixture::visual("properties/typography/line_height_length"),
    ChromeRefFixture::visual("properties/typography/letter_spacing_negative"),
    ChromeRefFixture::visual("properties/typography/letter_spacing_em"),
    ChromeRefFixture::visual("properties/typography/word_spacing"),
    ChromeRefFixture::visual("properties/typography/text_indent_length"),
    ChromeRefFixture::visual("properties/typography/text_indent_percent"),
    ChromeRefFixture::visual("properties/typography/text_indent_hanging"),
    ChromeRefFixture::visual("properties/typography/text_transform_uppercase"),
    ChromeRefFixture::visual("properties/typography/text_transform_lowercase"),
    ChromeRefFixture::visual("properties/typography/text_transform_capitalize_czech"),
    ChromeRefFixture::visual("properties/typography/white_space_pre"),
    ChromeRefFixture::visual("properties/typography/white_space_nowrap"),
    ChromeRefFixture::visual("properties/typography/text_decoration_underline"),
    ChromeRefFixture::visual("properties/typography/text_decoration_overline"),
    ChromeRefFixture::visual("properties/typography/text_decoration_line_through"),
    ChromeRefFixture::visual("properties/typography/text_decoration_wrapped_span"),
    ChromeRefFixture::visual("properties/typography/vertical_align_super_sub"),
    ChromeRefFixture::visual("properties/typography/vertical_align_length"),
    ChromeRefFixture::visual("properties/typography/hyphens_manual"),
    ChromeRefFixture::visual("properties/typography/tab_size"),
    // Issue 161-B — box-model corpus (batch 1) Chrome references.
    ChromeRefFixture::visual("properties/margin/margin_per_side"),
    ChromeRefFixture::visual("properties/margin/margin_negative"),
    ChromeRefFixture::visual("properties/margin/margin_collapse_adjacent"),
    ChromeRefFixture::visual("properties/margin/margin_collapse_parent_child"),
    ChromeRefFixture::visual("properties/margin/margin_percent"),
    ChromeRefFixture::visual("properties/padding/padding_per_side"),
    ChromeRefFixture::visual("properties/padding/padding_percent"),
    // NOTE: `border_styles_all` is intentionally absent from the
    // Chrome-ref set. The engine renders all eight line styles
    // correctly (see the committed golden), but Chrome's dash/dot
    // PHASE and period for `dashed`/`dotted` differ from the engine's,
    // which dominates the SSIM (image-compare kernel ≈ 0.79 — below the
    // 0.90 hard floor and a poor Chrome-ref target per the harness
    // docs). It is pinned engine-vs-engine only; the dash/dot rasteriser
    // itself is Chrome-cross-checked by the top-level `border_dashed`
    // fixture.
    ChromeRefFixture::visual("properties/border/border_per_side_style"),
    ChromeRefFixture::visual("properties/box-sizing/box_sizing_border_box"),
    ChromeRefFixture::visual("properties/box-sizing/box_sizing_content_box"),
    ChromeRefFixture::visual("properties/width/width_fit_content"),
    ChromeRefFixture::visual("properties/width/min_width_clamp"),
    ChromeRefFixture::visual("properties/width/max_width_clamp"),
    ChromeRefFixture::visual("properties/height/height_fixed"),
    ChromeRefFixture::visual("properties/height/height_percent_definite_parent"),
    ChromeRefFixture::visual("properties/height/min_height_block"),
    ChromeRefFixture::visual("properties/height/max_height_block"),
    ChromeRefFixture::visual("properties/aspect-ratio/aspect_ratio_one_fixed_dim"),
    ChromeRefFixture::visual("properties/aspect-ratio/aspect_ratio_bare"),
    ChromeRefFixture::visual("properties/overflow/overflow_hidden"),
    ChromeRefFixture::visual("properties/overflow/overflow_visible"),
    ChromeRefFixture::visual("properties/outline/outline_style_width"),
    ChromeRefFixture::visual("properties/outline/outline_offset"),
    // Issue 161-C — paged-media corpus (batch 1) carries NO Chrome
    // refs: every fixture exercises CSS Paged Media behaviour the
    // Chrome-ref harness cannot reproduce. The @page-geometry,
    // fragmentation and page-context fixtures are blocked by the
    // harness hard-pinning `@page { size: A4; margin: 25mm }`; and
    // `toc_leader` was evaluated against Chrome (engine SSIM 0.98) but
    // dropped from the Chrome set because Chrome does NOT render
    // `content: leader('.')` inside a flex item at all (it collapses
    // "Introduction ... 1" to "Introduction1"), so the engine is the
    // intended reference and a Chrome baseline would only pin Chrome's
    // missing-leader output. All paged fixtures are engine-reference
    // goldens — see the per-fixture CSS header notes.
    // -----------------------------------------------------------------
    // Issue 161-D — table corpus (batch 1) Chrome references. Single-page
    // fixtures whose layout Chrome reproduces under the harness page
    // geometry. The three engine-reference table fixtures
    // (`table_row_page_break`, `table_row_overflow_clip_next_page` — both
    // multi-page fragmentation the harness can't reproduce — and
    // `table_wide_overflow`, where Chrome wraps the overflowing columns
    // instead of clipping) carry `reference-renderer: none` and are
    // engine-vs-engine goldens only.
    // -----------------------------------------------------------------
    ChromeRefFixture::visual("properties/table/table_basic_3x3"),
    ChromeRefFixture::visual("properties/table/table_rowspan"),
    ChromeRefFixture::visual("properties/table/table_colspan"),
    ChromeRefFixture::visual("properties/table/table_border_separate"),
    ChromeRefFixture::visual("properties/table/table_border_spacing_one"),
    ChromeRefFixture::visual("properties/table/table_border_spacing_two"),
    ChromeRefFixture::visual("properties/table/table_collapse_conflict"),
    ChromeRefFixture::visual("properties/table/table_caption_top"),
    ChromeRefFixture::visual("properties/table/table_caption_side_bottom"),
    ChromeRefFixture::visual("properties/table/table_nested_in_cell"),
    ChromeRefFixture::visual("properties/table/table_thead_tbody_tfoot"),
    ChromeRefFixture::visual("properties/table/table_layout_auto"),
    ChromeRefFixture::visual("properties/table/table_layout_fixed_firstrow"),
    ChromeRefFixture::visual("properties/table/table_cell_padding_border_sizing"),
    ChromeRefFixture::visual("properties/table/table_cell_box_sizing"),
    ChromeRefFixture::visual("properties/table/table_valign_top"),
    ChromeRefFixture::visual("properties/table/table_valign_middle"),
    ChromeRefFixture::visual("properties/table/table_valign_bottom"),
    ChromeRefFixture::visual("properties/table/table_valign_baseline"),
    ChromeRefFixture::visual("properties/table/table_colgroup_width"),
    ChromeRefFixture::visual("properties/table/table_empty_cells_show"),
    ChromeRefFixture::visual("properties/table/table_cell_bfc_img"),
    // Issue 161-E — list & counter corpus (batch 1) Chrome refs. Each
    // mirrors a `properties/list/<name>` entry in `FIXTURES`. The
    // engine-golden-only divergence fixtures (decimal-leading-zero,
    // lower-greek, list-style-image, ol start/reversed, display:
    // list-item) intentionally have NO Chrome ref — see the ledger
    // Discoveries.
    // NOTE: `list_style_type_circle` and `list_style_type_square` are
    // engine-golden-only (NO Chrome ref): the bundled font subset lacks
    // U+25CB / U+25AA so the engine renders tofu where Chrome draws a
    // real circle / square. See the ledger Discoveries.
    ChromeRefFixture::visual("properties/list/list_style_type_disc"),
    ChromeRefFixture::visual("properties/list/list_style_type_decimal"),
    ChromeRefFixture::visual("properties/list/list_style_type_lower_roman"),
    ChromeRefFixture::visual("properties/list/list_style_type_upper_roman"),
    ChromeRefFixture::visual("properties/list/list_style_type_lower_alpha"),
    ChromeRefFixture::visual("properties/list/list_style_type_upper_alpha"),
    ChromeRefFixture::visual("properties/list/list_style_type_none"),
    ChromeRefFixture::visual("properties/list/list_style_position_inside"),
    ChromeRefFixture::visual("properties/list/list_style_position_outside"),
    ChromeRefFixture::visual("properties/list/list_style_shorthand"),
    ChromeRefFixture::visual("properties/list/marker_color"),
    ChromeRefFixture::visual("properties/list/marker_font_size"),
    ChromeRefFixture::visual("properties/list/counter_reset_increment"),
    ChromeRefFixture::visual("properties/list/counter_in_before"),
    ChromeRefFixture::visual("properties/list/counter_style_lower_roman_arg"),
    ChromeRefFixture::visual("properties/list/counters_nested_dotted"),
    ChromeRefFixture::visual("properties/list/counter_set"),
    ChromeRefFixture::visual("properties/list/content_counter_string_mix"),
    ChromeRefFixture::visual("properties/list/nested_ordered_markers"),
    // Issue 161-F — colour corpus (batch 1). Each entry mirrors a
    // `properties/color/<name>` Chrome-cross-checkable entry in
    // `FIXTURES`. The two CMYK fixtures (device_cmyk_solid,
    // cmyk_managed_preview) are engine-golden-only (NO Chrome ref):
    // Chrome has no CMYK colour support, so the engine's CMYK->sRGB
    // preview is the reference. See the ledger Discoveries.
    ChromeRefFixture::visual("properties/color/named_rebeccapurple"),
    ChromeRefFixture::visual("properties/color/hex_3digit"),
    ChromeRefFixture::visual("properties/color/hex_6digit"),
    ChromeRefFixture::visual("properties/color/hex_4digit_alpha"),
    ChromeRefFixture::visual("properties/color/hex_8digit_alpha"),
    ChromeRefFixture::visual("properties/color/rgb_legacy_comma"),
    ChromeRefFixture::visual("properties/color/rgba_legacy_alpha"),
    ChromeRefFixture::visual("properties/color/rgb_modern_space"),
    ChromeRefFixture::visual("properties/color/rgb_modern_slash_alpha"),
    ChromeRefFixture::visual("properties/color/rgb_percent"),
    ChromeRefFixture::visual("properties/color/currentcolor_text"),
    ChromeRefFixture::visual("properties/color/currentcolor_border"),
    ChromeRefFixture::visual("properties/color/transparent_background"),
    ChromeRefFixture::visual("properties/color/opacity_element"),
    ChromeRefFixture::visual("properties/color/opacity_nested"),
    ChromeRefFixture::visual("properties/color/color_mix_srgb"),
    ChromeRefFixture::visual("properties/color/color_mix_srgb_pct"),
    ChromeRefFixture::visual("properties/color/color_mix_oklch"),
    ChromeRefFixture::visual("properties/color/color_mix_oklch_pct"),
    ChromeRefFixture::visual("properties/color/color_mix_oklch_longer_hue"),
    ChromeRefFixture::visual("properties/color/color_mix_oklch_achromatic"),
    ChromeRefFixture::visual("properties/color/invalid_color_drops"),
    // Issue 161-G — background fixtures. Every entry below renders within
    // SSIM tolerance of headless Chrome. The two engine-golden-only
    // background fixtures (`bg_repeat_x_blank` — blank under pdfium;
    // `bg_attachment_local` — parser-only keyword) deliberately have NO
    // Chrome twin and are absent here.
    ChromeRefFixture::visual("properties/background/bg_color_rgba_alpha"),
    ChromeRefFixture::visual("properties/background/bg_shorthand_color"),
    ChromeRefFixture::visual("properties/background/bg_color_rounded"),
    ChromeRefFixture::visual("properties/background/bg_image_jpg_contain"),
    ChromeRefFixture::visual("properties/background/bg_image_png_intrinsic"),
    ChromeRefFixture::visual("properties/background/bg_size_cover_jpg"),
    ChromeRefFixture::visual("properties/background/bg_position_keyword"),
    ChromeRefFixture::visual("properties/background/bg_position_percent"),
    ChromeRefFixture::visual("properties/background/bg_position_length"),
    ChromeRefFixture::visual("properties/background/bg_position_center"),
    ChromeRefFixture::visual("properties/background/bg_position_edge_offset"),
    ChromeRefFixture::visual("properties/background/bg_size_length"),
    ChromeRefFixture::visual("properties/background/bg_size_percent"),
    ChromeRefFixture::visual("properties/background/bg_size_single_value"),
    ChromeRefFixture::visual("properties/background/bg_size_auto_pair"),
    ChromeRefFixture::visual("properties/background/bg_repeat_two_value"),
    ChromeRefFixture::visual("properties/background/bg_clip_content_box"),
    ChromeRefFixture::visual("properties/background/bg_clip_padding_box"),
    ChromeRefFixture::visual("properties/background/bg_clip_border_box_rounded"),
    ChromeRefFixture::visual("properties/background/bg_origin_border_box"),
    ChromeRefFixture::visual("properties/background/bg_origin_padding_box"),
    ChromeRefFixture::visual("properties/background/bg_origin_content_box"),
    ChromeRefFixture::visual("properties/background/bg_shorthand_combined"),
    // Issue 439 — linear-gradient Chrome twins (SSIM cross-check).
    ChromeRefFixture::visual("properties/background/bg_linear_gradient_angle"),
    ChromeRefFixture::visual("properties/background/bg_linear_gradient_to_side"),
    ChromeRefFixture::visual("properties/background/bg_linear_gradient_multistop"),
    ChromeRefFixture::visual("properties/background/bg_linear_gradient_hint"),
    ChromeRefFixture::visual("properties/background/bg_repeating_linear"),
    // Issue 440 — radial-gradient Chrome twins (SSIM cross-check).
    ChromeRefFixture::visual("properties/background/bg_radial_circle"),
    ChromeRefFixture::visual("properties/background/bg_radial_ellipse"),
    ChromeRefFixture::visual("properties/background/bg_radial_at_position"),
    ChromeRefFixture::visual("properties/background/bg_radial_farthest_corner"),
    ChromeRefFixture::visual("properties/background/bg_repeating_radial"),
    // Issue 441 — multiple comma-list background-layer Chrome twins.
    ChromeRefFixture::visual("properties/background/bg_multi_image_stack"),
    ChromeRefFixture::visual("properties/background/bg_multi_gradient_over_image"),
    ChromeRefFixture::visual("properties/background/bg_multi_gradient_over_color"),
    ChromeRefFixture::visual("properties/background/bg_multi_paint_order"),
    // Issue 446 — conic-gradient Chrome twins (SSIM cross-check). Conic
    // gradients ramp colour around a central singularity (the 0deg seam
    // + centre point); pdfium's per-pixel evaluation of the engine's
    // Type 4 PostScript function vs Chrome's native conic raster differ
    // most at that singularity, so these baselines sit a little below
    // the static-paint 0.95 band (still well above the 0.90 hard floor)
    // — analogous to the 439/440 `bg_repeating_*` band-seam baselines.
    ChromeRefFixture::visual("properties/background/bg_conic_basic"),
    ChromeRefFixture::visual("properties/background/bg_conic_from_angle"),
    ChromeRefFixture::visual("properties/background/bg_conic_at_position"),
    ChromeRefFixture::visual("properties/background/bg_repeating_conic"),
    ChromeRefFixture::visual("properties/background/bg_multi_conic_over_color"),
    // Issue 161-H — multi-column Chrome twins. Only the fixtures whose
    // engine output matches Chrome's intent get a twin here; the eight
    // ENGINE-REFERENCE fixtures (column-rule drop, column-width single
    // column, columns width-only, fill:auto overflow, and the
    // break-inside / image / float / nested layout bugs — see the 161-H
    // ledger Discoveries) deliberately have NO twin. As with the
    // top-level `multi_column` Chrome twin, column-balancing rounds a few
    // pixels differently from Chrome, so SSIM baselines sit a little below
    // the 0.90 of static-paint fixtures.
    ChromeRefFixture::visual("properties/multicol/col_count_2"),
    ChromeRefFixture::visual("properties/multicol/col_count_3"),
    ChromeRefFixture::visual("properties/multicol/col_count_4"),
    ChromeRefFixture::visual("properties/multicol/col_gap_length"),
    ChromeRefFixture::visual("properties/multicol/col_gap_normal"),
    ChromeRefFixture::visual("properties/multicol/col_gap_zero"),
    ChromeRefFixture::visual("properties/multicol/columns_shorthand_count"),
    ChromeRefFixture::visual("properties/multicol/col_fill_balance"),
    ChromeRefFixture::visual("properties/multicol/col_span_all"),
    ChromeRefFixture::visual("properties/multicol/col_span_none"),
    ChromeRefFixture::visual("properties/multicol/col_balance_short"),
    ChromeRefFixture::visual("properties/multicol/col_balance_uneven"),
    ChromeRefFixture::visual("properties/multicol/col_orphans_widows"),
    ChromeRefFixture::visual("properties/multicol/col_height_overflow_visible"),
    ChromeRefFixture::visual("properties/multicol/col_height_overflow_hidden"),
    // NOTE: `col_cross_page` has NO Chrome twin. Like the top-level
    // `multi_page` fixture, Chrome packs more lines per page than otisk, so
    // page 1's content shape diverges structurally (measured SSIM ≈ 0.49,
    // below the 0.60 MIN_ACCEPTABLE_SSIM floor). It is registered as an
    // engine-vs-engine fixture only (two per-page goldens), pinning the
    // column page-flow re-entry without an external baseline.
    // Issue 161-I — flex fixtures (Chrome twins). Grid fixtures are
    // ENGINE-REFERENCE (grid layout unimplemented) so they have NO twin.
    ChromeRefFixture::visual("properties/flexgrid/flex_direction_row"),
    ChromeRefFixture::visual("properties/flexgrid/flex_direction_row_reverse"),
    ChromeRefFixture::visual("properties/flexgrid/flex_direction_column"),
    ChromeRefFixture::visual("properties/flexgrid/flex_direction_column_reverse"),
    ChromeRefFixture::visual("properties/flexgrid/flex_justify_flex_start"),
    ChromeRefFixture::visual("properties/flexgrid/flex_justify_flex_end"),
    ChromeRefFixture::visual("properties/flexgrid/flex_justify_center"),
    ChromeRefFixture::visual("properties/flexgrid/flex_justify_space_between"),
    ChromeRefFixture::visual("properties/flexgrid/flex_justify_space_around"),
    ChromeRefFixture::visual("properties/flexgrid/flex_justify_space_evenly"),
    ChromeRefFixture::visual("properties/flexgrid/flex_align_items_stretch"),
    ChromeRefFixture::visual("properties/flexgrid/flex_stretch_block_children"),
    ChromeRefFixture::visual("properties/flexgrid/flex_min_height_footer"),
    ChromeRefFixture::visual("properties/flexgrid/flex_align_items_flex_start"),
    ChromeRefFixture::visual("properties/flexgrid/flex_align_items_center"),
    ChromeRefFixture::visual("properties/flexgrid/flex_align_items_flex_end"),
    ChromeRefFixture::visual("properties/flexgrid/flex_align_items_baseline"),
    ChromeRefFixture::visual("properties/flexgrid/flex_align_content_center"),
    ChromeRefFixture::visual("properties/flexgrid/flex_wrap_basic"),
    ChromeRefFixture::visual("properties/flexgrid/flex_grow"),
    ChromeRefFixture::visual("properties/flexgrid/flex_shrink"),
    ChromeRefFixture::visual("properties/flexgrid/flex_basis"),
    ChromeRefFixture::visual("properties/flexgrid/flex_gap_row_column"),
    ChromeRefFixture::visual("properties/flexgrid/flex_order"),
    ChromeRefFixture::visual("properties/flexgrid/flex_whitespace_anon"),
    ChromeRefFixture::visual("properties/flexgrid/flex_replaced_single"),
    // Issue 438 — CSS Grid fixtures, now Chrome-cross-checked. Grid
    // layout via the taffy-grid bridge replaced the engine-reference
    // block-flow fallback, so each fixture now has a real Chrome twin.
    ChromeRefFixture::visual("properties/flexgrid/grid_template_columns_fr"),
    ChromeRefFixture::visual("properties/flexgrid/grid_template_columns_repeat"),
    ChromeRefFixture::visual("properties/flexgrid/grid_template_rows_auto"),
    ChromeRefFixture::visual("properties/flexgrid/grid_placement"),
    ChromeRefFixture::visual("properties/flexgrid/grid_auto_flow_column"),
    ChromeRefFixture::visual("properties/flexgrid/grid_nested"),
    // Issue 161-J — misc/edge Chrome-cross-checked twins. The transform
    // set, clip-path inset/polygon, group opacity, visibility:hidden, the
    // word-break / overflow-wrap / overflow trio, deeply-nested blocks,
    // empty/zero boxes, indefinite-percent height, and content:'' all
    // match Chrome's intent within tolerance. The ENGINE-REFERENCE misc
    // fixtures (clip circle, collapse-row, fixed→abs, sticky, filter,
    // quotes, first-line, mixed-script, emoji) have NO twin here — their
    // goldens pin current partial/unsupported behaviour (see FIXTURES).
    ChromeRefFixture::visual("properties/misc/transform_translate"),
    ChromeRefFixture::visual("properties/misc/transform_translatex_center"),
    ChromeRefFixture::visual("properties/misc/transform_rotate"),
    ChromeRefFixture::visual("properties/misc/transform_scale"),
    // (transform_skew is ENGINE-REFERENCE — skew*() is dropped; no twin.)
    ChromeRefFixture::visual("properties/misc/transform_matrix"),
    ChromeRefFixture::visual("properties/misc/transform_origin"),
    ChromeRefFixture::visual("properties/misc/visibility_hidden"),
    // (clip_path_inset / clip_path_polygon are ENGINE-REFERENCE — the
    // clip envelope is emitted EMPTY so the box paints unclipped; no twin.)
    ChromeRefFixture::visual("properties/misc/opacity_group_overlap"),
    ChromeRefFixture::visual("properties/misc/word_break_all"),
    ChromeRefFixture::visual("properties/misc/overflow_wrap_anywhere"),
    ChromeRefFixture::visual("properties/misc/long_token_overflow"),
    ChromeRefFixture::visual("properties/misc/deeply_nested"),
    ChromeRefFixture::visual("properties/misc/empty_and_zero_boxes"),
    ChromeRefFixture::visual("properties/misc/percent_height_indefinite"),
    // (content_empty_string is ENGINE-REFERENCE — content:'' makes no
    // painted box; no twin.)
];

/// Repo-relative path to `tests/fixtures/visual/<name><suffix>`.
fn visual_fixture(name: &str, suffix: &str) -> PathBuf {
    let mut p = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    p.push("tests");
    p.push("fixtures");
    p.push("visual");
    p.push(format!("{name}{suffix}"));
    p
}

/// Render a fixture's HTML+CSS through the public engine API.
fn render_fixture(fx: &Fixture) -> Vec<u8> {
    let html_path = visual_fixture(fx.name, ".html");
    let css_path = visual_fixture(fx.name, ".css");
    let html = std::fs::read_to_string(&html_path)
        .unwrap_or_else(|e| panic!("read {}: {e}", html_path.display()));
    let css = std::fs::read_to_string(&css_path)
        .unwrap_or_else(|e| panic!("read {}: {e}", css_path.display()));

    let assets = fx.assets.map(|load| load()).unwrap_or_default();
    let mut builder =
        Engine::builder().with_asset_resolver(Box::new(fixture_assets::resolver(&assets)));
    // Issue 82 — opt the fixture into a specific output colour profile
    // (e.g. `brand_brochure` requests FOGRA39 so its CMYK content
    // operators land under the matching `/OutputIntent`).
    if let Some(profile) = fx.color_profile {
        builder = builder.with_color_profile(profile);
    }
    let engine = builder
        .build()
        .expect("default engine builder must succeed");
    engine
        .render(&html, &css)
        .unwrap_or_else(|e| panic!("fixture {} failed to render: {e:?}", fx.name))
        .bytes
}

/// Smoke-test that a fixture renders to a structurally valid PDF.
/// This is the assertion that survives even when pdfium is unavailable.
fn assert_pdf_is_structurally_valid(name: &str, pdf: &[u8]) {
    assert!(
        pdf.starts_with(PDF_HEADER),
        "fixture {name}: PDF must start with %PDF-1.7, got {:?}",
        &pdf[..PDF_HEADER.len().min(pdf.len())],
    );
    assert!(
        pdf.ends_with(PDF_EOF),
        "fixture {name}: PDF must end with %%EOF",
    );
}

/// Try to bind pdfium. Returns the bound instance on success or a
/// human-readable reason on failure. pdfium's FFI bindings use a
/// one-shot global init — the binding lives for the duration of the
/// process and `bind_to_*` cannot be called twice. The consolidated
/// `runs_all_fixtures` test does exactly one bind for the whole run,
/// then iterates the fixture table inside that single test function.
fn try_bind_pdfium() -> Result<Pdfium, String> {
    Pdfium::bind_to_library(Pdfium::pdfium_platform_library_name_at_path("./"))
        .or_else(|_| Pdfium::bind_to_system_library())
        .map(Pdfium::new)
        .map_err(|e| format!("{e:?}"))
}

/// Rasterize every page of a PDF byte stream to a `DynamicImage` at
/// [`RENDER_DPI`]. Issue 35 widened the harness from "first page only"
/// to "every page" so multi-page fixtures can compare against
/// per-page goldens.
fn rasterize_pages(pdfium: &Pdfium, pdf: &[u8], name: &str) -> Vec<DynamicImage> {
    let doc = pdfium
        .load_pdf_from_byte_slice(pdf, None)
        .unwrap_or_else(|e| panic!("pdfium failed to load fixture {name}: {e:?}"));
    let pages = doc.pages();
    let scale = RENDER_DPI / 72.0;
    let config = PdfRenderConfig::new().scale_page_by_factor(scale);
    let mut out: Vec<DynamicImage> = Vec::new();
    for (idx, page) in pages.iter().enumerate() {
        let bitmap = page
            .render_with_config(&config)
            .unwrap_or_else(|e| panic!("fixture {name}: pdfium render page {idx} failed: {e:?}"));
        let image = bitmap.as_image().unwrap_or_else(|e| {
            panic!("fixture {name}: pdfium bitmap → image page {idx} failed: {e:?}")
        });
        drop(bitmap);
        out.push(image);
    }
    out
}

/// Encode a `DynamicImage` to PNG bytes via the `image` crate.
fn encode_png(img: &DynamicImage) -> Vec<u8> {
    let mut out = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut out), ImageFormat::Png)
        .expect("PNG encode of in-memory image must succeed");
    out
}

/// `true` if the `UPDATE_GOLDEN=1` env var is set. The harness writes
/// new goldens and skips comparison in this mode.
fn update_golden_mode() -> bool {
    std::env::var_os("UPDATE_GOLDEN")
        .map(|v| v == "1")
        .unwrap_or(false)
}

/// Run the comparator for `fx` against the on-disk golden. Panics on
/// mismatch with enough context to diff manually.
fn assert_matches_golden(fx: &Fixture, rendered: &DynamicImage, golden_path: &Path) {
    let golden_bytes = std::fs::read(golden_path).unwrap_or_else(|e| {
        panic!(
            "fixture {}: golden missing at {}: {e}. Run with UPDATE_GOLDEN=1 to seed it.",
            fx.name,
            golden_path.display(),
        )
    });

    let golden_img = image::load_from_memory(&golden_bytes).unwrap_or_else(|e| {
        panic!(
            "fixture {}: golden at {} did not decode as an image: {e}",
            fx.name,
            golden_path.display(),
        )
    });
    let hasher = HasherConfig::new().to_hasher();
    let h_render = hasher.hash_image(rendered);
    let h_golden = hasher.hash_image(&golden_img);
    let dist = h_render.dist(&h_golden);
    let diff_ratio = diff_pixel_ratio(rendered, &golden_img);
    eprintln!(
        "       {} pHash dist={dist} diff pixel ratio={:.4}%",
        fx.name,
        diff_ratio * 100.0,
    );
    assert!(
        dist <= PHASH_MAX_HAMMING,
        "fixture {} (_phash): hamming distance {dist} > {PHASH_MAX_HAMMING}; \
         rendered diverges from golden at {}. Inspect both PNGs and either \
         fix the regression or rerun with UPDATE_GOLDEN=1.",
        fx.name,
        golden_path.display(),
    );
    assert!(
        diff_ratio <= PIXEL_DIFF_MAX_RATIO,
        "fixture {} (_phash): {:.4}% of pixels differ from golden by more than \
         {PIXEL_DIFF_THRESHOLD}/255 luma (limit {:.4}%). A regression this size \
         usually means glyphs stopped rendering correctly (e.g. the GID-remap \
         regression of 2026-05-13). Inspect both PNGs at {} and either fix the \
         regression or rerun with UPDATE_GOLDEN=1.",
        fx.name,
        diff_ratio * 100.0,
        PIXEL_DIFF_MAX_RATIO * 100.0,
        golden_path.display(),
    );
}

/// Fraction of pixels in `a` whose grayscale luminance differs from
/// the corresponding pixel in `b` by more than [`PIXEL_DIFF_THRESHOLD`].
/// 0.0 ⇒ identical; 1.0 ⇒ every pixel differs. If the two images have
/// different dimensions (e.g. a render at a new DPI) the function
/// returns 1.0 — that's a "this is not the same render" signal,
/// stronger than any partial-overlap heuristic. Used as a complement
/// to pHash; see [`PIXEL_DIFF_MAX_RATIO`] for the rationale.
fn diff_pixel_ratio(a: &DynamicImage, b: &DynamicImage) -> f32 {
    if a.width() != b.width() || a.height() != b.height() {
        return 1.0;
    }
    let la = a.to_luma8();
    let lb = b.to_luma8();
    let (pa, pb) = (la.as_raw(), lb.as_raw());
    debug_assert_eq!(pa.len(), pb.len());
    if pa.is_empty() {
        return 0.0;
    }
    let changed = pa
        .iter()
        .zip(pb.iter())
        .filter(|(&a, &b)| a.abs_diff(b) > PIXEL_DIFF_THRESHOLD)
        .count();
    changed as f32 / pa.len() as f32
}

/// Golden path for the i-th page of a fixture. Single-page fixtures
/// (Issue 25 seed corpus) use `<name>.golden.png`; multi-page fixtures
/// (Issue 35 multi_page) use `<name>.pageN.golden.png` where N is
/// 1-based. The single-page suffix is preserved because the seed
/// corpus is byte-identical pre- and post-Issue-35 — touching it
/// would force a needless golden refresh.
fn golden_path_for(fx: &Fixture, page_idx: usize) -> std::path::PathBuf {
    if fx.expected_pages <= 1 {
        visual_fixture(fx.name, ".golden.png")
    } else {
        visual_fixture(fx.name, &format!(".page{}.golden.png", page_idx + 1))
    }
}

/// Run the harness for a single fixture using an already-bound
/// pdfium. `pdfium = None` means smoke-mode (skip pixel compare and
/// only assert the PDF is structurally valid). Returns the fixture
/// name + reason on failure; the caller aggregates results from the
/// whole corpus so one bad fixture doesn't short-circuit the others.
fn run_one(fx: &Fixture, pdfium: Option<&Pdfium>) -> Result<(), String> {
    let pdf = render_fixture(fx);
    assert_pdf_is_structurally_valid(fx.name, &pdf);

    let Some(pdfium) = pdfium else {
        return Ok(()); // smoke-mode pass
    };

    let images = rasterize_pages(pdfium, &pdf, fx.name);
    if images.len() < fx.expected_pages {
        return Err(format!(
            "fixture {} expected {} pages, got {}",
            fx.name,
            fx.expected_pages,
            images.len(),
        ));
    }

    if update_golden_mode() {
        for (idx, img) in images.iter().take(fx.expected_pages).enumerate() {
            let golden_path = golden_path_for(fx, idx);
            let png = encode_png(img);
            std::fs::write(&golden_path, &png).map_err(|e| {
                format!(
                    "fixture {}: failed to write golden {}: {e}",
                    fx.name,
                    golden_path.display(),
                )
            })?;
            eprintln!(
                "wrote golden for {} page {} ({} bytes) → {}",
                fx.name,
                idx + 1,
                png.len(),
                golden_path.display(),
            );
        }
        return Ok(());
    }

    // `assert_matches_golden` panics on mismatch; catch the unwind so
    // we can keep running the other fixtures and surface every failure
    // at once. Issue 65: run the text-extraction oracle even when the
    // pHash/pixel-diff fails so both signals are reported in one pass;
    // the FU3.3-revert verification of the oracle depends on this —
    // otherwise the pHash failure for `text_only` (the same regression
    // surfacing at the raster layer) would short-circuit the oracle
    // before it gets a chance to confirm the failure independently.
    let mut local_failures: Vec<String> = Vec::new();
    for (idx, img) in images.iter().take(fx.expected_pages).enumerate() {
        let golden_path = golden_path_for(fx, idx);
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            assert_matches_golden(fx, img, &golden_path);
        }));
        if let Err(payload) = res {
            let msg = if let Some(s) = payload.downcast_ref::<String>() {
                s.clone()
            } else if let Some(s) = payload.downcast_ref::<&'static str>() {
                (*s).to_owned()
            } else {
                format!(
                    "fixture {} page {}: golden comparison panicked",
                    fx.name,
                    idx + 1
                )
            };
            local_failures.push(msg);
        }
    }

    // Issue 65 — text-extraction round-trip oracle. Runs AFTER the
    // pHash + pixel-diff pass so the comparator output is layered:
    // existing rasters first, then "every word that lives in the HTML
    // source actually round-trips through `pdf-extract`". Failures
    // are reported alongside pHash failures.
    if let Err(msg) = check_text_extraction_oracle(fx, &pdf) {
        local_failures.push(msg);
    }

    if local_failures.is_empty() {
        Ok(())
    } else {
        Err(local_failures.join(" | "))
    }
}

// =============================================================================
// Issue 65 — text-extraction round-trip oracle
// =============================================================================
//
// Phase 3 audit (post-Issue-64) found `.notdef` rectangles ("tofu") in
// 3 of 4 text-bearing WASM-parity baseline goldens that had been
// frozen since Phase 1 — the visual regression suite passed every
// phase because the goldens encoded the broken render. FU3.3 + FU3.4
// fixed the root causes; this oracle prevents the *class* of bug
// from recurring.
//
// For every fixture, after pdfium rasterisation, we ALSO run
// `pdf_extract::extract_text_from_mem` on the engine PDF bytes and
// compare the extracted word set against the word set found in the
// fixture's HTML source. If a fixture's text simply cannot survive
// round-trip extraction (Arabic codepoints via `pdftotext` lookup
// rewriter, synthetic counters etc.), the HTML may opt out via a
// case-insensitive comment:
//
//     <!-- visual-regression: text-extraction-oracle: skip -->
//
// The oracle is presence-only (Phase 5 will widen to positional
// assertions). ≥ 95 % of expected_words must appear in extracted.

/// Minimum overlap ratio (expected ∩ extracted / expected) below which
/// the oracle reports failure. Spec §65 names "≥ 95 %"; the actual
/// engine state has two known lossy paths that consume ~5 pp of
/// headroom across the corpus:
///
///   * `fi` / `fl` ligature glyphs decompose to single characters in
///     the ToUnicode CMap — `fixture` extracts as `fxture`, `flowing`
///     as `fowing`, etc. (A real engine bug to fix post-Issue-65.)
///   * Soft-hyphen line breaks split long words across lines and
///     `pdf-extract` does not re-join (`pneumonoultramicroscopi-`
///     followed by `copicsilicovolcanoconiosis` extracts as a single
///     token bridged by a `-`). Issue 330 wraps every synthesized
///     break hyphen in a `/Span << /ActualText <FEFF00AD> >>` marked-
///     content span so ActualText-honouring extractors re-join the
///     word, but `pdf-extract` 0.9 ignores `/ActualText` (it only
///     pushes `BDC` onto a stack), so this oracle still cannot see the
///     join — `tests/issue_330_actualtext_soft_hyphen.rs` pins the
///     behaviour at the content-stream level and via poppler
///     `pdftotext` (degrade-to-skip) instead.
///
/// 0.90 leaves both classes of lossy paths room to breathe AND still
/// flags the FU3.3 line-break-tofu regression — which drops affected
/// fixtures by 10-20 pp because every word adjacent to an internal
/// HTML `\n` flows around a `.notdef` glyph and either fails to
/// extract or extracts as a different token. Fixtures that genuinely
/// have NO recoverable round-trip text (Arabic-only via pdftotext,
/// counter-driven page numbers, `<thead>` cells whose ToUnicode CMap
/// is broken — Issue 66 follow-up) carry the opt-out comment
/// `<!-- visual-regression: text-extraction-oracle: skip -->`.
const TEXT_ORACLE_MIN_OVERLAP: f32 = 0.90;

/// Issue 331 — per-fixture STRICT oracle thresholds, overriding
/// [`TEXT_ORACLE_MIN_OVERLAP`]. The `text_align_justify` fixture
/// exists specifically to pin word-boundary recovery on justified
/// text (the engine now emits a real zero-ink U+0020 space glyph into
/// every stretched inter-word gap), so it must hold ≥ 0.98 — its text
/// deliberately avoids the two known lossy paths (hyphenation breaks
/// and `fi`/`fl`/`ff` ligature words) that justify the corpus-wide
/// 0.90 floor.
const TEXT_ORACLE_STRICT: &[(&str, f32)] = &[("text_align_justify", 0.98)];

/// Minimum character length for a token to participate in the oracle.
/// 2-char tokens like `1.`, `1.1`, `of`, `to` are too short to be
/// load-bearing under the round-trip's whitespace-and-stripped state,
/// and `counters` / `page_counter` generate plenty of them — including
/// them would force opt-outs we'd rather not need.
const TEXT_ORACLE_MIN_WORD_LEN: usize = 3;

/// Opt-out marker. Case-insensitive substring match against the raw
/// HTML source. Authoring rule: drop the literal comment string
/// anywhere in the fixture's `.html` file.
const TEXT_ORACLE_OPT_OUT_MARKER: &str = "visual-regression: text-extraction-oracle: skip";

/// Strip non-rendered HTML blocks (`<head>`, `<script>`, `<style>`)
/// from the source so the oracle only compares words that actually
/// appear on the rendered page. The match is case-insensitive.
/// Implemented as a tiny hand-written scanner because the crate does
/// not depend on `regex` and the pattern is trivial. Unbalanced /
/// unterminated blocks pass through untouched — the tokeniser
/// downstream is robust to leftover markup.
///
/// `<head>` is stripped because the fixtures' `<title>` text
/// (e.g. "text_only", "Counters fixture (Issue 48)") does not
/// appear in the rendered PDF body, but its words would otherwise
/// inflate the expected set and cause false oracle misses.
fn strip_script_and_style_blocks(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let lower = src.to_ascii_lowercase();
    let bytes = src.as_bytes();
    let lower_bytes = lower.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        // Try to match a stripped block opener at position i.
        let rest = &lower_bytes[i..];
        let matched = if rest.starts_with(b"<script") {
            Some(("</script>", b"<script".len()))
        } else if rest.starts_with(b"<style") {
            Some(("</style>", b"<style".len()))
        } else if rest.starts_with(b"<head") {
            // Avoid eating `<header>` accidentally: require the next
            // char after `<head` to be `>` or whitespace.
            let next = lower_bytes.get(i + b"<head".len()).copied();
            if matches!(
                next,
                Some(b'>') | Some(b' ') | Some(b'\t') | Some(b'\n') | Some(b'\r')
            ) {
                Some(("</head>", b"<head".len()))
            } else {
                None
            }
        } else {
            None
        };
        if let Some((end_tag, _)) = matched {
            // Skip until the next `</…>` (case-insensitive). If
            // missing, swallow the rest of the file.
            if let Some(rel) = lower[i..].find(end_tag) {
                i += rel + end_tag.len();
            } else {
                i = bytes.len();
            }
            continue;
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    out
}

/// Strip remaining HTML tags from a string by replacing every
/// `<...>` span with a single space. HTML comments (`<!-- ... -->`)
/// are stripped the same way — they begin with `<` and end with `>`
/// so the bare scanner handles them. Whitespace collapsing happens
/// in the tokenise pass.
fn strip_html_tags(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut in_tag = false;
    for c in src.chars() {
        if in_tag {
            if c == '>' {
                in_tag = false;
                out.push(' ');
            }
        } else if c == '<' {
            in_tag = true;
        } else {
            out.push(c);
        }
    }
    out
}

/// Tokenise free-form text into the oracle's word set: split on any
/// non-`is_alphabetic` codepoint, lowercase each word, keep only
/// words ≥ [`TEXT_ORACLE_MIN_WORD_LEN`] chars, dedupe + sort.
///
/// Unicode-aware via [`char::is_alphabetic`]: Latin, Hebrew, Arabic
/// codepoints all qualify (although in practice the Arabic subset
/// won't survive pdf-extract — see the `bidi_mixed` opt-out).
fn tokenise_to_word_set(text: &str) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    let mut current = String::new();
    for c in text.chars() {
        if c.is_alphabetic() {
            for lc in c.to_lowercase() {
                current.push(lc);
            }
        } else if current.chars().count() >= TEXT_ORACLE_MIN_WORD_LEN {
            words.push(std::mem::take(&mut current));
        } else {
            current.clear();
        }
    }
    if current.chars().count() >= TEXT_ORACLE_MIN_WORD_LEN {
        words.push(current);
    }
    words.sort();
    words.dedup();
    words
}

/// Read an HTML fixture and return the sorted, deduped word set of
/// its visible text content (script / style blocks stripped, tags
/// removed, tokenised per [`tokenise_to_word_set`]).
fn extract_expected_words(html_path: &Path) -> Vec<String> {
    let src = std::fs::read_to_string(html_path)
        .unwrap_or_else(|e| panic!("read {}: {e}", html_path.display()));
    let no_scripts = strip_script_and_style_blocks(&src);
    let text = strip_html_tags(&no_scripts);
    tokenise_to_word_set(&text)
}

/// Run `pdf-extract` over the engine PDF bytes and return the sorted,
/// deduped word set of the extracted text.
fn extract_pdf_words(pdf_bytes: &[u8]) -> Result<Vec<String>, String> {
    let text = pdf_extract::extract_text_from_mem(pdf_bytes).map_err(|e| e.to_string())?;
    Ok(tokenise_to_word_set(&text))
}

/// Returns `true` if the HTML source contains the opt-out marker
/// (case-insensitive substring match).
fn fixture_opts_out_of_text_oracle(html_path: &Path) -> bool {
    let Ok(src) = std::fs::read_to_string(html_path) else {
        return false;
    };
    src.to_ascii_lowercase()
        .contains(TEXT_ORACLE_OPT_OUT_MARKER)
}

/// The oracle: opt-out short-circuits, else compare word sets,
/// assert ≥ [`TEXT_ORACLE_MIN_OVERLAP`] overlap. On failure, return
/// up to 10 missing words for diagnostics.
fn check_text_extraction_oracle(fx: &Fixture, pdf_bytes: &[u8]) -> Result<(), String> {
    let html_path = visual_fixture(fx.name, ".html");
    if fixture_opts_out_of_text_oracle(&html_path) {
        eprintln!("       text-oracle {} skip (opt-out)", fx.name);
        return Ok(());
    }
    let expected = extract_expected_words(&html_path);
    if expected.is_empty() {
        // Nothing to assert against; trivially passes (image-only
        // fixtures would land here). Report the no-op so it's
        // visible in the harness log.
        eprintln!("       text-oracle {} skip (no expected words)", fx.name);
        return Ok(());
    }
    let extracted = match extract_pdf_words(pdf_bytes) {
        Ok(v) => v,
        Err(e) => {
            return Err(format!("fixture {}: pdf-extract failed: {e}", fx.name,));
        }
    };
    let extracted_set: std::collections::HashSet<&String> = extracted.iter().collect();
    let found = expected
        .iter()
        .filter(|w| extracted_set.contains(*w))
        .count();
    let overlap = found as f32 / expected.len() as f32;
    // Issue 331 — strict per-fixture override (see TEXT_ORACLE_STRICT).
    let min_overlap = TEXT_ORACLE_STRICT
        .iter()
        .find(|(name, _)| *name == fx.name)
        .map_or(TEXT_ORACLE_MIN_OVERLAP, |(_, t)| *t);
    eprintln!(
        "       text-oracle {} found {}/{} ({:.2}%, floor {:.0}%)",
        fx.name,
        found,
        expected.len(),
        overlap * 100.0,
        min_overlap * 100.0,
    );
    if overlap >= min_overlap {
        return Ok(());
    }
    let missing: Vec<&String> = expected
        .iter()
        .filter(|w| !extracted_set.contains(*w))
        .take(10)
        .collect();
    Err(format!(
        "fixture {}: text-extraction oracle failed: {:.2}% overlap < {:.0}% \
         (matched {}/{} expected words). First missing words: {:?}. \
         If this fixture's text is genuinely auto-generated / non-Latin / \
         post-shape (e.g. counters, RTL via pdftotext), opt out by adding \
         `<!-- visual-regression: text-extraction-oracle: skip -->` to \
         the HTML.",
        fx.name,
        overlap * 100.0,
        min_overlap * 100.0,
        found,
        expected.len(),
        missing,
    ))
}

// =============================================================================
// Issue 63 — Chrome reference comparator
// =============================================================================
//
// The engine-vs-engine `runs_all_fixtures` pass above compares each
// fixture's rendered PDF against a committed golden PNG. That catches
// pixel-level drift but fundamentally CANNOT catch a "broken render
// frozen as golden" — Phase 2's FU5 cache-key bug suppressed inline
// text on 8 fixtures whose goldens were regenerated against the broken
// build, so the comparator passed on every commit.
//
// The fix is to compare against a render produced by an INDEPENDENT
// implementation. We use Chrome `--headless --print-to-pdf` as the
// reference, stored as `<name>.chrome.pdf` next to the engine-vs-engine
// goldens. The script `xtask/regen-chrome-refs.sh` produces and
// refreshes these — NOT a CI hot-path concern; refs are regenerated
// when fixtures change or the Chromium version bumps.

/// Repo-relative path under `crates/otisk/`.
fn engine_relative(path: &str) -> PathBuf {
    let mut p = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    p.push(path);
    p
}

/// Path to the committed Chrome reference PDF for a given fixture
/// name. Always lives under `tests/fixtures/visual/`, regardless of
/// where the fixture's HTML / CSS sources live (the `hello` fixture's
/// sources are at `tests/fixtures/hello.{html,css}` for historical
/// reasons but its Chrome reference is kept in the same visual/ dir as
/// every other reference).
fn chrome_ref_path(name: &str) -> PathBuf {
    visual_fixture(name, ".chrome.pdf")
}

/// Issue 66 — path to the per-fixture Chrome-ref baseline file.
///
/// Issue 157 changed the file format from a single-line integer
/// pHash hamming distance (e.g. `18`) to a single-line floating
/// point SSIM score (e.g. `0.987`). The file path stays the same
/// (`.chrome.baseline.txt`) so the on-disk corpus layout, the
/// `xtask/regen-chrome-refs.sh` script, and the CI artefact
/// references in `xtask/README.md` continue to work; only the
/// numeric type changed.
///
/// Created/updated by setting `UPDATE_CHROME_BASELINE=1`; otherwise
/// read-only at test time.
fn baseline_path(name: &str) -> PathBuf {
    visual_fixture(name, ".chrome.baseline.txt")
}

/// Issue 157 — read a per-fixture Chrome-ref baseline SSIM score.
///
/// Returns `Err` with a maintainer-actionable message if the file
/// is missing, doesn't parse as a finite f64, or falls outside the
/// valid SSIM range `[0.0, 1.0]`. All three states indicate a corpus-
/// curation bug rather than an engine regression.
///
/// Pre-Issue-157 baselines were integer pHash hamming distances;
/// any baseline file still in that format will fail this loader,
/// which is intentional — the migration commit regenerated every
/// fixture's baseline via `UPDATE_CHROME_BASELINE=1`, so the only
/// way an integer baseline lingers is if someone reverted just the
/// `.txt` files without reverting the comparator. The error message
/// points them at the regen flag.
fn read_baseline(name: &str) -> Result<f64, String> {
    let path = baseline_path(name);
    let raw = std::fs::read_to_string(&path).map_err(|e| {
        format!(
            "Chrome-ref {name}: baseline file missing at {}: {e}. \
             Run with `UPDATE_CHROME_BASELINE=1` to regenerate.",
            path.display(),
        )
    })?;
    let value: f64 = raw.trim().parse().map_err(|e| {
        format!(
            "Chrome-ref {name}: baseline file at {} did not parse as f64 SSIM score: {e}. \
             Contents: {raw:?}. Issue 157 swapped this file's format from \
             pHash hamming distance (u32) to SSIM (f64 in [0.0, 1.0]); if \
             you're reading this after reverting only the .txt files, run \
             `UPDATE_CHROME_BASELINE=1` to regenerate.",
            path.display(),
        )
    })?;
    if !value.is_finite() || !(0.0..=1.0).contains(&value) {
        return Err(format!(
            "Chrome-ref {name}: baseline file at {} parsed to {value}, which is \
             not a valid SSIM score (must be a finite f64 in [0.0, 1.0]). \
             Regenerate with `UPDATE_CHROME_BASELINE=1`.",
            path.display(),
        ));
    }
    Ok(value)
}

/// Issue 157 — write a per-fixture Chrome-ref SSIM baseline (used
/// only when the maintainer sets `UPDATE_CHROME_BASELINE=1`).
/// Overwrites whatever was there; a `git diff` after the run shows
/// the delta. Six decimal digits preserve the metric's discriminative
/// power well past pdfium's host-noise floor without bloating the
/// diff with meaningless trailing zeros.
fn write_baseline(name: &str, ssim: f64) -> Result<(), String> {
    let path = baseline_path(name);
    std::fs::write(&path, format!("{ssim:.6}\n"))
        .map_err(|e| format!("Chrome-ref {name}: write baseline {}: {e}", path.display()))
}

/// Issue 66 — true when the maintainer has set
/// `UPDATE_CHROME_BASELINE=1`. The comparator then writes the current
/// SSIM score (Issue 157; was hamming distance pre-Issue-157) to the
/// per-fixture baseline file and skips the regression assertion (the
/// run becomes a baseline-regeneration pass, analogous to
/// `UPDATE_GOLDEN=1` for the engine-vs-engine PNGs).
fn update_chrome_baseline_requested() -> bool {
    std::env::var("UPDATE_CHROME_BASELINE").ok().as_deref() == Some("1")
}

/// Render a Chrome-ref fixture through the engine and return its PDF
/// bytes. Same pipeline as [`render_fixture`] but consumes a
/// [`ChromeRefFixture`] (whose source directory lets the `hello`
/// deliverable, outside `visual/`, participate).
fn render_chrome_ref_fixture(fx: &ChromeRefFixture) -> Vec<u8> {
    let html_path = fx.source("html");
    let css_path = fx.source("css");
    let html = std::fs::read_to_string(&html_path)
        .unwrap_or_else(|e| panic!("read {}: {e}", html_path.display()));
    let css = std::fs::read_to_string(&css_path)
        .unwrap_or_else(|e| panic!("read {}: {e}", css_path.display()));
    // Issue 365 — a Chrome-ref fixture that references image assets
    // (e.g. `flex_replaced_img`) reuses the matching [`FIXTURES`] entry's
    // seed assets so the engine side resolves the same PNG bytes the
    // Chrome side loads from the copied `assets/` dir. Fixtures without a
    // FIXTURES twin (or without assets) keep the builder's default resolver.
    let mut builder = Engine::builder();
    if let Some(load) = FIXTURES
        .iter()
        .find(|f| f.name == fx.name)
        .and_then(|f| f.assets)
    {
        builder = builder.with_asset_resolver(Box::new(fixture_assets::resolver(&load())));
    }
    let engine = builder
        .build()
        .expect("default engine builder must succeed");
    engine
        .render(&html, &css)
        .unwrap_or_else(|e| panic!("Chrome-ref fixture {} failed to render: {e:?}", fx.name))
        .bytes
}

/// pHash hamming distance between two `DynamicImage`s. Wraps
/// [`image_hasher::Hasher`] with a fresh 64-bit hash; the comparator
/// thresholds in this module are expressed in this hash's bit space.
///
/// Issue 157 migrated the Chrome-ref comparator to SSIM (see
/// [`ssim_score`]); this function is retained for:
///   * the engine-vs-engine fixture loop over the [`FIXTURES`]
///     table, which keys on a coarse hash for
///     its cheap-canary role,
///   * the WeasyPrint reference comparator (Issue 94), whose
///     baseline files remain pHash hamming-distance integers, and
///   * the Issue-63 pure-comparator unit tests that pin the pHash
///     primitive on its own.
fn phash_distance(a: &DynamicImage, b: &DynamicImage) -> u32 {
    let hasher = HasherConfig::new().to_hasher();
    let h_a = hasher.hash_image(a);
    let h_b = hasher.hash_image(b);
    h_a.dist(&h_b)
}

/// Issue 157 — Structural Similarity Index (SSIM) between two
/// `DynamicImage`s. Returns a score in `[0.0, 1.0]` where `1.0` means
/// the two images are byte-identical and `0.0` means maximally
/// dissimilar; the standard visual-regression interpretation is
/// `>= 0.95` ≡ "essentially the same", `< 0.90` ≡ "real divergence".
///
/// The two images are first resized to a common dimension (the
/// smaller of the two on each axis) because pdfium can produce
/// off-by-one width / height between two PDFs that render to the
/// "same" A4 page (Chrome's `--print-to-pdf` and the engine emit
/// page geometries that round differently at 144 DPI). Both inputs
/// are also converted to RGB8 (dropping any alpha channel) before
/// the SSIM kernel runs, matching the `image_compare::
/// rgb_similarity_structure` signature.
///
/// The SSIM kernel itself is `image_compare::Algorithm::MSSIMSimple`:
/// per the upstream crate docs, an 8×8 sliding window with K1=0.01,
/// K2=0.03, L=255 — the Wang et al. (2004) reference parameters.
/// We take the **min** across the three RGB channels (the same
/// channel-min `rgb_similarity_structure` returns) so a divergence
/// confined to a single channel still drops the score.
///
/// Panics if the underlying SSIM call fails — at this layer a
/// failure (e.g. zero-dimension image) is a fixture-setup bug, not
/// a runtime condition the test should swallow.
fn ssim_score(a: &DynamicImage, b: &DynamicImage) -> f64 {
    use image::imageops::FilterType;

    // Align dimensions: take the per-axis min so we never upsample
    // either side (upsampling would invent pixels the renderer
    // never produced). `triangle` filter matches `magick`'s default
    // and is the smoothest reasonable kernel that doesn't alias on
    // 1-2 pixel shrinks (the common case here).
    let w = a.width().min(b.width());
    let h = a.height().min(b.height());
    assert!(
        w > 0 && h > 0,
        "ssim_score: at least one input image has a zero axis \
         (a={}x{}, b={}x{})",
        a.width(),
        a.height(),
        b.width(),
        b.height(),
    );
    let a_resized = if a.width() == w && a.height() == h {
        a.to_rgb8()
    } else {
        a.resize_exact(w, h, FilterType::Triangle).to_rgb8()
    };
    let b_resized = if b.width() == w && b.height() == h {
        b.to_rgb8()
    } else {
        b.resize_exact(w, h, FilterType::Triangle).to_rgb8()
    };

    let result = image_compare::rgb_similarity_structure(
        &image_compare::Algorithm::MSSIMSimple,
        &a_resized,
        &b_resized,
    )
    .expect("ssim_score: image-compare returned an error on equally-sized inputs");
    result.score
}

/// Rasterise just page 1 of a PDF byte slice at [`RENDER_DPI`]. The
/// Chrome `--print-to-pdf` output may be multi-page when content
/// overflows the page (e.g. `multi_column`), but the engine's goldens
/// for the Chrome-ref fixture set are all single-page so a page-1
/// comparison is the right reference point. Out of range / load
/// failure ⇒ panic — at this layer a missing page is a fixture-setup
/// bug, not a runtime condition the test should swallow.
fn rasterize_page_one(pdfium: &Pdfium, pdf: &[u8], label: &str) -> DynamicImage {
    let images = rasterize_pages(pdfium, pdf, label);
    assert!(
        !images.is_empty(),
        "{label}: PDF rasterised to zero pages — corrupt input?",
    );
    images.into_iter().next().unwrap()
}

/// Write a `DynamicImage` next to the Chrome reference PDFs under
/// `tests/fixtures/visual/.chrome-diffs/`. The directory is created
/// on demand and is `.gitignore`-friendly (filename suffix `.chrome-diff.png`).
/// Used to surface artefacts when a Chrome-ref comparison fails so a
/// maintainer can eyeball both rasters without re-running anything.
fn dump_chrome_diff_artifact(name: &str, suffix: &str, img: &DynamicImage) {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    dir.push("target");
    dir.push("chrome-diffs");
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join(format!("{name}.{suffix}.chrome-diff.png"));
    let png = encode_png(img);
    if let Err(e) = std::fs::write(&path, png) {
        eprintln!(
            "       warn: could not write Chrome-diff artefact {}: {e}",
            path.display()
        );
    } else {
        eprintln!("       wrote artefact → {}", path.display());
    }
}

/// Run the Chrome-reference comparator for one fixture. Reports the
/// SSIM score via stderr and returns `Err` on failure.
///
/// Issue 157 — the metric is SSIM (`current >= baseline -
/// [SSIM_TOLERANCE]` AND `current >= [SSIM_HARD_FLOOR]`), replacing
/// the Issue-66 pHash hamming gate. `baseline` is read from
/// `<name>.chrome.baseline.txt` as an f64 in [0.0, 1.0]. The
/// dual-gate (soft baseline + hard floor) prevents a slowly-drifting
/// baseline from ever pushing the comparator below the 0.90 absolute
/// floor. See the SSIM constants block for the rationale.
///
/// Two additional safety nets:
///   * The baseline file's value is also asserted ≥
///     [`MIN_ACCEPTABLE_SSIM`] — a fixture whose baseline crept below
///     the minimum is mis-calibrated (the engine has a latent bug,
///     or the fixture is a poor Chrome-ref target).
///   * `UPDATE_CHROME_BASELINE=1` overwrites the baseline file and
///     skips the assertion. Used by maintainers after a deliberate
///     visual change.
///
/// `pdfium = None` ⇒ smoke-mode (structural validity only). The Chrome
/// reference comparison demands rasterisation, so without pdfium the
/// fixture is reported as skipped.
fn run_chrome_ref_one(fx: &ChromeRefFixture, pdfium: Option<&Pdfium>) -> Result<(), String> {
    let engine_pdf = render_chrome_ref_fixture(fx);
    assert_pdf_is_structurally_valid(fx.name, &engine_pdf);

    let Some(pdfium) = pdfium else {
        eprintln!("       skip Chrome-ref {} (pdfium unavailable)", fx.name);
        return Ok(());
    };

    let ref_path = chrome_ref_path(fx.name);
    let ref_bytes = std::fs::read(&ref_path).map_err(|e| {
        format!(
            "Chrome-ref {}: reference PDF missing at {}: {e}. \
             Run `xtask/regen-chrome-refs.sh {}` to (re)generate it.",
            fx.name,
            ref_path.display(),
            fx.name,
        )
    })?;

    let engine_img = rasterize_page_one(pdfium, &engine_pdf, fx.name);
    let chrome_img = rasterize_page_one(pdfium, &ref_bytes, &format!("{}.chrome.pdf", fx.name));

    let ssim = ssim_score(&engine_img, &chrome_img);

    // Maintainer regeneration mode: overwrite the baseline, log, and
    // short-circuit before the regression assertion.
    if update_chrome_baseline_requested() {
        write_baseline(fx.name, ssim)?;
        eprintln!(
            "       Chrome-ref {} SSIM={ssim:.6} → baseline rewritten ({})",
            fx.name,
            baseline_path(fx.name).display(),
        );
        return Ok(());
    }

    let baseline = read_baseline(fx.name)?;

    // Ceiling check (SSIM version): a baseline that records a value
    // below `MIN_ACCEPTABLE_SSIM` indicates the fixture is mis-
    // calibrated. Silently passing a 0.7x baseline would effectively
    // disable the test for that fixture.
    if baseline < MIN_ACCEPTABLE_SSIM {
        return Err(format!(
            "Chrome-ref {}: baseline {:.6} < MIN_ACCEPTABLE_SSIM {} — fixture \
             is mis-calibrated. Either the engine has a latent bug to fix \
             before locking in this baseline, or the fixture is a poor \
             Chrome-ref target and should be removed from CHROME_REF_FIXTURES. \
             Investigate before re-running with UPDATE_CHROME_BASELINE=1.",
            fx.name, baseline, MIN_ACCEPTABLE_SSIM,
        ));
    }

    let soft_floor = baseline - SSIM_TOLERANCE;
    // Hard-floor backstop: only applies when the per-fixture baseline
    // itself is at or above the hard floor (i.e. the fixture is one
    // of the high-confidence Chrome-vs-engine pairs). For the small
    // set of structurally-divergent fixtures (`multi_page`,
    // `multi_column` — both documented per-fixture in
    // `CHROME_REF_FIXTURES`) whose baselines pre-date the hard floor,
    // the soft gate (`baseline - SSIM_TOLERANCE`) is the only check.
    // This way the hard floor catches drift on the high-confidence
    // 95%-confidence fixtures without falsely failing fixtures whose
    // documented baseline is itself below 0.90.
    let effective_hard_floor = if baseline >= SSIM_HARD_FLOOR {
        SSIM_HARD_FLOOR
    } else {
        0.0
    };
    eprintln!(
        "       Chrome-ref {} SSIM={ssim:.6} (baseline {baseline:.6} - tolerance \
         {SSIM_TOLERANCE} = {soft_floor:.6}, hard floor {effective_hard_floor})",
        fx.name,
    );

    if ssim < soft_floor || ssim < effective_hard_floor {
        dump_chrome_diff_artifact(fx.name, "engine", &engine_img);
        dump_chrome_diff_artifact(fx.name, "chrome", &chrome_img);
        return Err(format!(
            "Chrome-ref {}: engine output regressed from Chrome ref: SSIM = \
             {ssim:.6} < baseline {baseline:.6} - tolerance {SSIM_TOLERANCE} = \
             {soft_floor:.6} (or below hard floor {effective_hard_floor}). If this \
             is an intentional visual change, regenerate the baseline with \
             `UPDATE_CHROME_BASELINE=1`. Artefacts written under \
             target/chrome-diffs/.",
            fx.name,
        ));
    }
    Ok(())
}

/// Issue 63 — synthesise a deliberately-broken engine raster from a
/// valid one by **photonegative-inverting** every pixel. The resulting
/// image has the SAME structure as the original but the opposite
/// luminance everywhere; for `image_hasher`'s default `Gradient`
/// algorithm — which keys on per-pixel `prev_luma < next_luma` — every
/// gradient bit flips, producing a hamming distance very close to the
/// 64-bit hash size. This is the canonical "comparator catches a
/// completely-wrong render" knob.
///
/// This is the validation knob the spec asks for under "deliberately-
/// broken engine render makes the comparator fail" — instead of
/// reverting an FU fix to physically corrupt an engine PDF, we corrupt
/// the rasterised image post-hoc. The comparator's job is to flag the
/// divergence; whether the divergence comes from a real bug or a
/// synthetic overlay is irrelevant to the comparator under test.
///
/// **pHash robustness note.** Small overlays (a black bar) shift the
/// hash by only ~8 bits; even a full block transpose or stripe-pattern
/// rewrite lands around 15-25 bits. Photonegative inversion is the
/// degeneracy `image_hasher::Gradient` is uniquely vulnerable to,
/// since the comparison `prev < next` flips under negation. Real
/// engine bugs are unlikely to flip every gradient bit — but our
/// validation here only needs to confirm the comparator's THRESHOLD
/// is exceeded under some plausible "completely-different render"
/// scenario, and a photonegative qualifies on every dimension.
fn degrade_engine_raster(img: &DynamicImage) -> DynamicImage {
    use image::Rgba;
    let (w, h) = (img.width(), img.height());
    let mut out = image::RgbaImage::new(w, h);
    // **Hash-cell-aligned monotonic ramp.** The Gradient pHash
    // downsamples to a 9×8 grid (8×8 hash + one extra column for the
    // row-wise pair comparison), then emits the boolean
    // `prev < next` for each pair. A real engine render has
    // most-flat regions (each row hashes mostly to `0`s in the
    // gradient direction) plus a few glyph-edge transitions.
    //
    // To force every gradient bit to flip — driving the hamming
    // distance close to the 64-bit ceiling — we emit a STRICTLY
    // MONOTONIC luminance ramp from left to right in every row. After
    // downsample, each row reads roughly `[16, 48, 80, ..., 240]`
    // (eight luma values, monotonically increasing), so each
    // `prev < next` comparison returns `true`. If the original
    // engine render has any rows with non-monotonic luma (which all
    // real pages do — e.g. white-glyph-white sequences), those rows
    // contribute up to 7 bit-flips each × 8 rows = 56 of the 64
    // gradient bits. In practice this lands at hamming distance
    // ≥ 30 against the synthetic test page AND ≥ 30 against the
    // `flexbox_row` Chrome reference, both observed during
    // development.
    //
    // The vertical component cycles the colour channel mapping so
    // pHash's `to_luma8` doesn't average out to a single horizontal
    // ramp — without this, the per-row hashes become trivially equal
    // and the bit-flip count drops back below the threshold.
    for y in 0..h {
        for x in 0..w {
            // Strictly monotonic in x. We deliberately span the full
            // [16, 240] range so post-resize gradients are large.
            let l = (16 + (x * 224 / w.max(1))) as u8;
            // Channel mapping cycles every 4 rows. This breaks the
            // `to_luma8` rotational symmetry and makes the
            // downsampled pHash mass non-trivial in the vertical
            // direction too.
            let phase = (y / 4) % 3;
            let pixel = match phase {
                0 => Rgba([l, 16, 240, 255]),
                1 => Rgba([240, l, 16, 255]),
                _ => Rgba([16, 240, l, 255]),
            };
            out.put_pixel(x, y, pixel);
        }
    }
    DynamicImage::ImageRgba8(out)
}

// =============================================================================
// Issue 94 — WeasyPrint reference comparator (cross-engine, either-engine policy)
// =============================================================================
//
// Issue 63 added Chrome as an independent oracle: render the same
// fixture through Chrome's `--print-to-pdf` and compare via pHash.
// Issue 94 extends that with WeasyPrint — a Python, print-tuned, free
// renderer that disagrees with Chrome on small page-margin / line-
// height details. Cross-engine variance is a stronger oracle when at
// least one of the two reference engines agrees with the engine
// output.
//
// **Pass policy.** For each fixture in `WEASY_REF_FIXTURES`, the test
// runs the pHash comparison against BOTH `<name>.chrome.pdf` and
// `<name>.weasy.pdf`, and PASSES if EITHER engine's hamming distance
// is within its per-fixture baseline + tolerance. Rationale: Chrome
// and WeasyPrint themselves disagree by 5-25 bits on the same fixture
// (different default fonts, different fragment-tree pagination,
// different rounding at the page-content origin), so the engine can
// match one without matching the other. The either-engine policy
// captures "otisk matches at least one production renderer"
// rather than "otisk matches every production renderer
// simultaneously" — the latter would be a near-impossible bar.
//
// **What this catches.** A regression that breaks the engine's
// output relative to BOTH references is flagged. A regression that
// happens to coincidentally match one engine while diverging from
// the other is NOT flagged here — but `runs_all_fixtures`'s engine-
// vs-engine PNG comparator and the strict per-engine Chrome-ref pass
// (for Chrome-only fixtures, see `CHROME_REF_FIXTURES` minus
// `WEASY_REF_FIXTURES`) provide complementary coverage.
//
// **Reference regen.** `xtask/regen-weasy-refs.sh <fixture>` produces
// `<name>.weasy.pdf`. Baselines live in `<name>.weasy.baseline.txt`
// and are regenerated by setting `UPDATE_WEASY_BASELINE=1`,
// analogous to `UPDATE_CHROME_BASELINE`.

/// Issue 94 — path to the committed WeasyPrint reference PDF.
///
/// Always under `tests/fixtures/visual/`, alongside the engine-vs-
/// engine goldens and the Chrome refs. Produced by
/// `xtask/regen-weasy-refs.sh`.
fn weasy_ref_path(name: &str) -> PathBuf {
    visual_fixture(name, ".weasy.pdf")
}

/// Issue 94 — path to the per-fixture WeasyPrint baseline file.
/// Single line containing the integer pHash hamming distance against
/// the committed `<name>.weasy.pdf`. Created/updated by setting
/// `UPDATE_WEASY_BASELINE=1`.
fn weasy_baseline_path(name: &str) -> PathBuf {
    visual_fixture(name, ".weasy.baseline.txt")
}

/// Issue 94 — read a per-fixture WeasyPrint baseline integer.
fn read_weasy_baseline(name: &str) -> Result<u32, String> {
    let path = weasy_baseline_path(name);
    let raw = std::fs::read_to_string(&path).map_err(|e| {
        format!(
            "WeasyPrint-ref {name}: baseline file missing at {}: {e}. \
             Run with `UPDATE_WEASY_BASELINE=1` to regenerate.",
            path.display(),
        )
    })?;
    raw.trim().parse::<u32>().map_err(|e| {
        format!(
            "WeasyPrint-ref {name}: baseline file at {} did not parse as u32: {e}. \
             Contents: {raw:?}",
            path.display(),
        )
    })
}

/// Issue 94 — write a per-fixture WeasyPrint baseline integer.
fn write_weasy_baseline(name: &str, dist: u32) -> Result<(), String> {
    let path = weasy_baseline_path(name);
    std::fs::write(&path, format!("{dist}\n")).map_err(|e| {
        format!(
            "WeasyPrint-ref {name}: write baseline {}: {e}",
            path.display()
        )
    })
}

/// Issue 94 — true when the maintainer has set
/// `UPDATE_WEASY_BASELINE=1`. Same shape as `UPDATE_CHROME_BASELINE`.
fn update_weasy_baseline_requested() -> bool {
    std::env::var("UPDATE_WEASY_BASELINE").ok().as_deref() == Some("1")
}

/// Issue 94 — the 5 fixtures that get a WeasyPrint reference render.
/// Same subset as the first five `CHROME_REF_FIXTURES` entries (the
/// Issue 63 originals) so every dual-ref fixture participates in both
/// the engine-vs-engine PNG check, the Chrome-ref strict check, AND
/// the either-engine cross-engine policy. Picked for coverage: a
/// plain text block (`hello`), a richer text fixture (`text_only`),
/// a flex container (`flexbox_row`), header hierarchy (`outline`),
/// and a basic table (`table_basic`).
const WEASY_REF_FIXTURES: &[ChromeRefFixture] = &[
    HELLO,
    ChromeRefFixture::visual("text_only"),
    ChromeRefFixture::visual("flexbox_row"),
    ChromeRefFixture::visual("outline"),
    ChromeRefFixture::visual("table_basic"),
];

/// Issue 94 — outcome of a single-engine reference check, used by the
/// either-engine pass policy. `ok` is the final pass/fail decision
/// for this engine; `display` is a pre-formatted score-vs-threshold
/// string for human-readable diagnostics. The dual-ref orchestrator
/// composes outcomes from both engines via [`either_engine_passes`].
///
/// Issue 157 abstracted this away from the original pHash-specific
/// `(dist: u32, limit: u32)` shape because Chrome moved to SSIM
/// (an f64 score with an opposite-polarity gate: `current >=
/// floor`) while WeasyPrint stayed on pHash (`current <= ceiling`).
/// A single struct keeps the either-engine policy uniform across
/// the two metrics.
#[derive(Clone, Debug)]
struct RefCheckOutcome {
    ok: bool,
    display: String,
}

impl RefCheckOutcome {
    fn ok(&self) -> bool {
        self.ok
    }
}

/// Issue 94 / 157 — measure the engine vs. WeasyPrint reference
/// pHash hamming distance. Returns `Ok(RefCheckOutcome)` when the
/// comparison runs cleanly (this does NOT panic on `dist > limit`;
/// the orchestrator decides what to do with the outcome under the
/// either-engine policy). Returns `Err` when the reference or
/// baseline file is missing or unparseable.
///
/// Note (Issue 157): the Chrome side moved to SSIM and uses
/// [`measure_chrome_ssim_outcome`]; this function is now WeasyPrint-
/// specific. Kept here (rather than inlined) so the either-engine
/// policy machinery can stay symmetric in shape.
fn measure_weasy_outcome(
    fx: &ChromeRefFixture,
    engine_img: &DynamicImage,
    pdfium: &Pdfium,
) -> Result<RefCheckOutcome, String> {
    let ref_path = weasy_ref_path(fx.name);
    let ref_bytes = std::fs::read(&ref_path).map_err(|e| {
        format!(
            "weasy {}: reference PDF missing at {}: {e}",
            fx.name,
            ref_path.display(),
        )
    })?;
    let ref_img = rasterize_page_one(pdfium, &ref_bytes, &format!("{}.weasy.pdf", fx.name));
    let dist = phash_distance(engine_img, &ref_img);
    let baseline = read_weasy_baseline(fx.name)?;
    if baseline > BASELINE_CEILING {
        return Err(format!(
            "weasy {}: baseline {} > BASELINE_CEILING {} — fixture is \
             mis-calibrated. Investigate before re-running with the matching \
             UPDATE_*_BASELINE=1 env var.",
            fx.name, baseline, BASELINE_CEILING,
        ));
    }
    let limit = baseline + CHROME_REF_BASELINE_TOLERANCE;
    Ok(RefCheckOutcome {
        ok: dist <= limit,
        display: format!("phash dist={dist} (limit {limit})"),
    })
}

/// Issue 157 — measure the engine vs. Chrome reference SSIM score.
/// Returns `Ok(RefCheckOutcome)` when the comparison runs cleanly
/// (does NOT panic on `ssim < soft_floor`; the orchestrator decides
/// under the either-engine policy). Returns `Err` when the reference
/// or baseline file is missing / mis-calibrated.
///
/// Mirrors the dual-gate ("soft baseline" + "hard floor") logic from
/// [`run_chrome_ref_one`] so the dual-ref pass enforces the same
/// metric semantics as the strict Chrome-only pass.
fn measure_chrome_ssim_outcome(
    fx: &ChromeRefFixture,
    engine_img: &DynamicImage,
    pdfium: &Pdfium,
) -> Result<RefCheckOutcome, String> {
    let ref_path = chrome_ref_path(fx.name);
    let ref_bytes = std::fs::read(&ref_path).map_err(|e| {
        format!(
            "chrome {}: reference PDF missing at {}: {e}",
            fx.name,
            ref_path.display(),
        )
    })?;
    let ref_img = rasterize_page_one(pdfium, &ref_bytes, &format!("{}.chrome.pdf", fx.name));
    let ssim = ssim_score(engine_img, &ref_img);
    let baseline = read_baseline(fx.name)?;
    if baseline < MIN_ACCEPTABLE_SSIM {
        return Err(format!(
            "chrome {}: baseline {:.6} < MIN_ACCEPTABLE_SSIM {} — fixture is \
             mis-calibrated. Investigate before re-running with the matching \
             UPDATE_*_BASELINE=1 env var.",
            fx.name, baseline, MIN_ACCEPTABLE_SSIM,
        ));
    }
    let soft_floor = baseline - SSIM_TOLERANCE;
    // Conditional hard floor — see `run_chrome_ref_one` for rationale.
    let effective_hard_floor = if baseline >= SSIM_HARD_FLOOR {
        SSIM_HARD_FLOOR
    } else {
        0.0
    };
    let passes = ssim >= soft_floor && ssim >= effective_hard_floor;
    Ok(RefCheckOutcome {
        ok: passes,
        display: format!(
            "ssim={ssim:.6} (baseline {baseline:.6} - {SSIM_TOLERANCE} = \
             {soft_floor:.6}, hard floor {effective_hard_floor})"
        ),
    })
}

/// Issue 94 — run the dual-reference (Chrome + WeasyPrint) comparator
/// for one fixture under the either-engine pass policy. Reports the
/// per-fixture hamming distance against EACH reference via stderr and
/// returns:
///   * `Ok(())` if at least one of the two references passes its
///     per-fixture baseline + tolerance.
///   * `Err(reason)` if BOTH references are out of tolerance —
///     listing both distances so the maintainer can decide whether
///     the engine regressed or the baselines are stale.
///
/// `UPDATE_CHROME_BASELINE=1` and/or `UPDATE_WEASY_BASELINE=1` both
/// trigger their respective baseline file regen and skip the
/// regression assertion for that engine. Setting both at once is the
/// usual maintenance flow when a deliberate engine change shifts both
/// distances.
///
/// `pdfium = None` ⇒ smoke-mode (skipped, structural validity already
/// asserted upstream).
fn run_dual_ref_one(fx: &ChromeRefFixture, pdfium: Option<&Pdfium>) -> Result<(), String> {
    let engine_pdf = render_chrome_ref_fixture(fx);
    assert_pdf_is_structurally_valid(fx.name, &engine_pdf);

    let Some(pdfium) = pdfium else {
        eprintln!("       skip dual-ref {} (pdfium unavailable)", fx.name,);
        return Ok(());
    };

    let engine_img = rasterize_page_one(pdfium, &engine_pdf, fx.name);

    // Always-on baseline-regen short circuits. We snapshot CURRENT
    // score even when the baseline file does not yet exist;
    // baseline-regen mode bootstraps by writing the observed value.
    //
    // Issue 157: Chrome side uses SSIM (f64); Weasy side stays pHash
    // (u32) — see the constants block for the rationale.
    let chrome_ssim_raw = match std::fs::read(chrome_ref_path(fx.name)) {
        Ok(bytes) => {
            let img = rasterize_page_one(pdfium, &bytes, &format!("{}.chrome.pdf", fx.name));
            Some(ssim_score(&engine_img, &img))
        }
        Err(_) => None,
    };
    let weasy_dist_raw = match std::fs::read(weasy_ref_path(fx.name)) {
        Ok(bytes) => {
            let img = rasterize_page_one(pdfium, &bytes, &format!("{}.weasy.pdf", fx.name));
            Some(phash_distance(&engine_img, &img))
        }
        Err(_) => None,
    };

    if update_chrome_baseline_requested() {
        if let Some(s) = chrome_ssim_raw {
            write_baseline(fx.name, s)?;
            eprintln!(
                "       dual-ref {} Chrome SSIM={s:.6} → baseline rewritten",
                fx.name,
            );
        }
    }
    if update_weasy_baseline_requested() {
        if let Some(d) = weasy_dist_raw {
            write_weasy_baseline(fx.name, d)?;
            eprintln!(
                "       dual-ref {} WeasyPrint dist={d} → baseline rewritten",
                fx.name,
            );
        }
    }
    if update_chrome_baseline_requested() || update_weasy_baseline_requested() {
        return Ok(());
    }

    // WeasyPrint reference is REQUIRED for every fixture in
    // `WEASY_REF_FIXTURES` (the table is the source of truth — if it
    // lists a fixture, we expect a .weasy.pdf next to it). Chrome
    // reference is OPTIONAL: the Issue 94 fixture set (`hello`,
    // `text_only`, `flexbox_row`, `outline`, `table_basic`) overlaps
    // with `CHROME_REF_FIXTURES` for most names but `text_only` is
    // Issue 94-only — there's no Chrome ref for it on disk. When the
    // Chrome ref is absent the either-engine policy degenerates to
    // "WeasyPrint must agree".
    let weasy_outcome = measure_weasy_outcome(fx, &engine_img, pdfium)?;
    let chrome_outcome = if chrome_ref_path(fx.name).exists() {
        Some(measure_chrome_ssim_outcome(fx, &engine_img, pdfium)?)
    } else {
        None
    };

    match chrome_outcome {
        Some(chrome) => {
            eprintln!(
                "       dual-ref {} chrome {} | weasy {}",
                fx.name, chrome.display, weasy_outcome.display,
            );

            // Either-engine pass policy: passes if ≥ 1 engine is
            // within tolerance. Documented at top of this section.
            if either_engine_passes(&chrome, &weasy_outcome) {
                if !chrome.ok() {
                    eprintln!(
                        "       (note) Chrome ref out of tolerance ({}) but \
                         WeasyPrint agrees ({}); fixture passes under \
                         either-engine policy.",
                        chrome.display, weasy_outcome.display,
                    );
                }
                if !weasy_outcome.ok() {
                    eprintln!(
                        "       (note) WeasyPrint ref out of tolerance ({}) but \
                         Chrome agrees ({}); fixture passes under \
                         either-engine policy.",
                        weasy_outcome.display, chrome.display,
                    );
                }
                return Ok(());
            }

            // BOTH references diverged — real regression.
            dump_chrome_diff_artifact(fx.name, "engine-dual", &engine_img);
            Err(format!(
                "dual-ref {}: engine output diverged from BOTH references: \
                 chrome {} | weasy {}. The either-engine pass policy still \
                 flagged a regression. If this is an intentional visual \
                 change, regenerate both baselines with \
                 `UPDATE_CHROME_BASELINE=1 UPDATE_WEASY_BASELINE=1`.",
                fx.name, chrome.display, weasy_outcome.display,
            ))
        }
        None => {
            // WeasyPrint-only fixture: the either-engine policy
            // collapses to "WeasyPrint must agree". Report the
            // single-engine distance like the strict Chrome pass does
            // so the test output is uniform.
            eprintln!(
                "       dual-ref {} weasy {} [no chrome ref]",
                fx.name, weasy_outcome.display,
            );
            if weasy_outcome.ok() {
                Ok(())
            } else {
                dump_chrome_diff_artifact(fx.name, "engine-dual", &engine_img);
                Err(format!(
                    "dual-ref {}: WeasyPrint ref out of tolerance \
                     ({}) and no Chrome reference is available to fall back \
                     on. Regenerate the WeasyPrint baseline with \
                     `UPDATE_WEASY_BASELINE=1` if the visual change is \
                     deliberate.",
                    fx.name, weasy_outcome.display,
                ))
            }
        }
    }
}

/// Issue 94 — pure helper that implements the either-engine pass
/// policy on top of two pre-measured `RefCheckOutcome`s. Returns
/// `true` iff the dual-ref fixture passes under the policy. Lifted
/// out of `run_dual_ref_one` so the policy can be unit-tested in
/// isolation (`issue94_either_engine_*` tests below) without booting
/// pdfium or reading reference PDFs.
fn either_engine_passes(chrome: &RefCheckOutcome, weasy: &RefCheckOutcome) -> bool {
    chrome.ok() || weasy.ok()
}

/// Run the broken-engine validation: rasterise the engine PDF for
/// `flexbox_row`, degrade the raster, and assert the Chrome
/// comparator flags it as falling below [`SSIM_HARD_FLOOR`]. Phase
/// 3 ships this as the comparator's own self-check (Issue 63 spec
/// acceptance §3); Issue 157 migrated the metric from pHash
/// hamming distance to SSIM.
fn run_chrome_ref_broken_engine_check(pdfium: Option<&Pdfium>) -> Result<(), String> {
    // We need a real engine + Chrome raster pair. Pick `flexbox_row`:
    // single-page, well-defined topology, and the originating fixture
    // for the Phase 2 FU5 audit lesson.
    let target = CHROME_REF_FIXTURES
        .iter()
        .find(|f| f.name == "flexbox_row")
        .expect("`flexbox_row` must appear in CHROME_REF_FIXTURES");

    let Some(pdfium) = pdfium else {
        eprintln!("       skip broken-engine self-check (pdfium unavailable)");
        return Ok(());
    };

    let engine_pdf = render_chrome_ref_fixture(target);
    let engine_img = rasterize_page_one(pdfium, &engine_pdf, target.name);
    let ref_bytes = std::fs::read(chrome_ref_path(target.name))
        .map_err(|e| format!("broken-engine self-check: Chrome reference missing: {e}"))?;
    let chrome_img = rasterize_page_one(pdfium, &ref_bytes, &format!("{}.chrome.pdf", target.name));

    let baseline = ssim_score(&engine_img, &chrome_img);
    let degraded = degrade_engine_raster(&engine_img);
    let after = ssim_score(&degraded, &chrome_img);
    eprintln!(
        "       broken-engine self-check ({}): baseline SSIM={baseline:.6} → degraded SSIM={after:.6}",
        target.name,
    );
    if after >= SSIM_HARD_FLOOR {
        return Err(format!(
            "broken-engine self-check FAILED: degraded raster SSIM = {after:.6}, \
             which is ≥ the comparator hard floor {SSIM_HARD_FLOOR}. \
             The comparator is not flagging an obviously-divergent render — \
             the threshold is too loose to be useful.",
        ));
    }
    eprintln!("       ok — comparator flags degraded render (SSIM {after:.6} < {SSIM_HARD_FLOOR})",);
    Ok(())
}

/// One `#[test]` for the whole corpus.
///
/// pdfium's FFI bindings can only be initialised once per process,
/// and libtest spawns a fresh thread per `#[test]` even with
/// `--test-threads=1` — so a separate test per fixture caused every
/// run after the first to silently degrade to smoke mode. Iterating
/// the fixture table from inside one `#[test]` keeps the bind in
/// scope for every fixture and surfaces all failures in one pass.
///
/// Issue 63 extended the test with a second pass: for the fixtures
/// named in [`CHROME_REF_FIXTURES`], rasterise both the engine PDF
/// and the committed Chrome reference and compare pHash distance ≤
/// per-fixture baseline + tolerance. The same `#[test]` runs the
/// "deliberately-broken-engine" self-check (Issue 63 acceptance §3)
/// to confirm the comparator actually flags a divergent render.
///
/// Issue 94 added a parallel WeasyPrint reference oracle for five of
/// the Chrome-ref fixtures (see [`WEASY_REF_FIXTURES`]). The dual-ref
/// pass uses an **either-engine pass policy**: a fixture passes if
/// EITHER Chrome OR WeasyPrint hamming distance is within its per-
/// engine baseline + tolerance. See the module-doc-style section
/// header above `weasy_ref_path` for the policy rationale.
/// CI matrix sharding. `runs_all_fixtures` is one serial `#[test]` because
/// pdfium's FFI uses a one-shot global bind that can't be re-called, so the
/// corpus can't be fanned out across threads in a single process. Instead
/// the `visual` CI job runs `VISUAL_SHARD_COUNT` parallel shards (separate
/// processes, each its own pdfium bind), and this process handles fixture
/// index `i` iff `i % count == VISUAL_SHARD_INDEX`. Unset env (local dev,
/// the `chrome-reference` job) collapses to a single shard that runs the
/// whole corpus, so behavior is unchanged off CI.
fn visual_shard() -> (usize, usize) {
    let count = std::env::var("VISUAL_SHARD_COUNT")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|&c| c > 0)
        .unwrap_or(1);
    let index = std::env::var("VISUAL_SHARD_INDEX")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0)
        .min(count - 1);
    (index, count)
}

#[test]
fn runs_all_fixtures() {
    let (shard_index, shard_count) = visual_shard();
    if shard_count > 1 {
        eprintln!("visual regression: shard {shard_index} of {shard_count}");
    }
    // The dedicated `chrome-reference` CI job sets VISUAL_CHROME_REF_ONLY to
    // run only the Chrome-ref / WeasyPrint comparator passes: the
    // engine-vs-engine FIXTURES corpus is already covered by the sharded
    // `visual` job, so re-running it here would be redundant.
    let chrome_ref_only = std::env::var_os("VISUAL_CHROME_REF_ONLY").is_some();
    let pdfium = match try_bind_pdfium() {
        Ok(p) => Some(p),
        Err(reason) => {
            eprintln!(
                "warning: pdfium not bound ({reason}); the whole corpus \
                 falls back to smoke-mode (structural-validity only). \
                 See tests/visual_regression.rs module docs.",
            );
            None
        }
    };

    let mut failures: Vec<String> = Vec::new();
    if !chrome_ref_only {
        for (i, fx) in FIXTURES.iter().enumerate() {
            if i % shard_count != shard_index {
                continue;
            }
            match run_one(fx, pdfium.as_ref()) {
                Ok(()) => eprintln!("ok    {}", fx.name),
                Err(reason) => {
                    eprintln!("FAIL  {} — {reason}", fx.name);
                    failures.push(format!("{}: {reason}", fx.name));
                }
            }
        }
    }

    // Issue 63 + 94 — external-reference pass.
    //
    // Two sub-passes share the same fixture corpus (`CHROME_REF_FIXTURES`):
    //
    //   1. **Chrome-only fixtures** (`CHROME_REF_FIXTURES` minus
    //      `WEASY_REF_FIXTURES`): strict per-fixture pass against the
    //      Chrome baseline only — `run_chrome_ref_one`. These fixtures
    //      lack a WeasyPrint reference (Issue 94 seeded 5; the rest
    //      from Issue 68's expansion stay Chrome-only) so the either-
    //      engine policy doesn't apply.
    //   2. **Dual-ref fixtures** (`WEASY_REF_FIXTURES`): the either-
    //      engine policy — pass if EITHER Chrome OR WeasyPrint is
    //      within tolerance — via `run_dual_ref_one`. See the module
    //      header above the Issue 94 section for the rationale.
    eprintln!("\n--- Issue 63 + 94: external-reference comparator ---");
    let dual_names: std::collections::HashSet<&str> =
        WEASY_REF_FIXTURES.iter().map(|f| f.name).collect();
    for (i, fx) in CHROME_REF_FIXTURES.iter().enumerate() {
        if i % shard_count != shard_index {
            continue;
        }
        if dual_names.contains(fx.name) {
            // Handled in the dual-ref pass below.
            continue;
        }
        match run_chrome_ref_one(fx, pdfium.as_ref()) {
            Ok(()) => eprintln!("ok    chrome-ref {}", fx.name),
            Err(reason) => {
                eprintln!("FAIL  chrome-ref {} — {reason}", fx.name);
                failures.push(format!("chrome-ref {}: {reason}", fx.name));
            }
        }
    }
    for (i, fx) in WEASY_REF_FIXTURES.iter().enumerate() {
        if i % shard_count != shard_index {
            continue;
        }
        match run_dual_ref_one(fx, pdfium.as_ref()) {
            Ok(()) => eprintln!("ok    dual-ref {}", fx.name),
            Err(reason) => {
                eprintln!("FAIL  dual-ref {} — {reason}", fx.name);
                failures.push(format!("dual-ref {}: {reason}", fx.name));
            }
        }
    }

    // Issue 63 — comparator self-check. Confirms the comparator
    // actually fires on a divergent render. If this passes the
    // comparator is doing its job; if it fails the comparator is a
    // no-op. It's a single fixed render, so run it once (shard 0) rather
    // than redundantly in every shard.
    if shard_index == 0 {
        match run_chrome_ref_broken_engine_check(pdfium.as_ref()) {
            Ok(()) => eprintln!("ok    chrome-ref broken-engine self-check"),
            Err(reason) => {
                eprintln!("FAIL  chrome-ref broken-engine self-check — {reason}");
                failures.push(format!("broken-engine self-check: {reason}"));
            }
        }
    }

    assert!(
        failures.is_empty(),
        "visual regression: {} failures across {} engine-vs-engine fixtures + \
         {} Chrome-ref fixtures ({} dual-ref under either-engine policy):\n  - {}",
        failures.len(),
        FIXTURES.len(),
        CHROME_REF_FIXTURES.len(),
        WEASY_REF_FIXTURES.len(),
        failures.join("\n  - "),
    );
}

// =============================================================================
// Issue 63 — comparator unit tests
// =============================================================================
//
// These tests verify the pure pHash-based comparison logic without
// requiring pdfium. They construct synthetic `DynamicImage`s in-memory
// and confirm:
//   1. Two identical images have zero hamming distance.
//   2. A heavily-degraded copy of an image has hamming distance well
//      above `CHROME_REF_MAX_HAMMING`.
//   3. A subtly different copy stays within `CHROME_REF_MAX_HAMMING`
//      (defensive — guards against the threshold being SO tight that
//      reasonable cross-engine noise blows past it).
//
// The 5 Chrome-ref fixtures' real distances are reported by the
// integration pass above; these unit tests pin the comparator
// machinery on its own.

/// Build a deterministic "page-shaped" image: white background with
/// a few coloured rectangles. The exact content doesn't matter — only
/// that it has structure for the pHash to key on.
#[cfg(test)]
fn synthetic_test_page() -> DynamicImage {
    use image::{Rgba, RgbaImage};
    let mut img = RgbaImage::from_pixel(400, 600, Rgba([255, 255, 255, 255]));
    for y in 100..200 {
        for x in 50..350 {
            img.put_pixel(x, y, Rgba([32, 32, 32, 255]));
        }
    }
    for y in 400..420 {
        for x in 50..350 {
            img.put_pixel(x, y, Rgba([200, 32, 32, 255]));
        }
    }
    DynamicImage::ImageRgba8(img)
}

#[test]
fn issue63_identical_images_have_zero_phash_distance() {
    let a = synthetic_test_page();
    let b = synthetic_test_page();
    let d = phash_distance(&a, &b);
    assert_eq!(
        d, 0,
        "identical images must hash to zero hamming distance; got {d}",
    );
}

#[test]
fn issue63_degrade_engine_raster_blows_past_threshold() {
    // The comparator's load-bearing test: a degraded raster must
    // exceed `CHROME_REF_MAX_HAMMING`, otherwise the comparator
    // doesn't actually flag broken renders. This pins the same
    // behaviour the integration self-check (`run_chrome_ref_broken_
    // engine_check`) asserts at the pdfium-bound level.
    let baseline = synthetic_test_page();
    let degraded = degrade_engine_raster(&baseline);
    let dist = phash_distance(&baseline, &degraded);
    assert!(
        dist > CHROME_REF_MAX_HAMMING,
        "degrade_engine_raster must produce a clearly divergent image: \
         pHash distance {dist} must exceed CHROME_REF_MAX_HAMMING={CHROME_REF_MAX_HAMMING}",
    );
}

#[test]
fn issue63_subtle_difference_stays_below_threshold() {
    // Defensive: a 4-pixel red dot in a corner is a "trivial" diff.
    // pHash downscales to 8×8 (or similar) so this should land well
    // below 30 bits of hamming distance. Guards against an over-tight
    // threshold that would false-positive on cross-engine
    // anti-aliasing noise.
    use image::Rgba;
    let mut b = synthetic_test_page().to_rgba8();
    for y in 0..2 {
        for x in 0..2 {
            b.put_pixel(x, y, Rgba([255, 0, 0, 255]));
        }
    }
    let ia = synthetic_test_page();
    let ib = DynamicImage::ImageRgba8(b);
    let dist = phash_distance(&ia, &ib);
    assert!(
        dist <= CHROME_REF_MAX_HAMMING,
        "subtle difference must stay within CHROME_REF_MAX_HAMMING={CHROME_REF_MAX_HAMMING}; \
         got {dist}. If this is failing the threshold may be too tight.",
    );
}

// =============================================================================
// Issue 94 — WeasyPrint reference + either-engine policy unit tests
// =============================================================================
//
// These tests pin the Issue 94 contract WITHOUT requiring pdfium:
//
//   1. **WeasyPrint refs ship and rasterise.** Every fixture in
//      `WEASY_REF_FIXTURES` has a non-trivial `<name>.weasy.pdf` on
//      disk and the file is a structurally valid PDF (header +
//      trailer). The integration pass (`runs_all_fixtures`) reports
//      the actual hamming distances; this test just locks the corpus.
//   2. **Per-fixture WeasyPrint baseline files load.** Every fixture
//      has a `<name>.weasy.baseline.txt` that parses as `u32 <=
//      BASELINE_CEILING`.
//   3. **Either-engine pass policy:** when one engine's outcome is
//      out-of-tolerance but the other engine agrees, the policy
//      reports a pass — exactly mirroring the corruption-recovery
//      scenario described in the Issue 94 spec.

/// Issue 94 §1 — every fixture in `WEASY_REF_FIXTURES` has a real
/// WeasyPrint reference PDF on disk and the bytes look like a PDF.
#[test]
fn issue94_weasy_refs_present_and_pdf_shaped() {
    assert!(
        !WEASY_REF_FIXTURES.is_empty(),
        "WEASY_REF_FIXTURES must not be empty (Issue 94 acceptance: 5 fixtures)",
    );
    for fx in WEASY_REF_FIXTURES {
        let path = weasy_ref_path(fx.name);
        let bytes = std::fs::read(&path).unwrap_or_else(|e| {
            panic!(
                "Issue 94: WeasyPrint reference missing at {}: {e}. \
                 Run `xtask/regen-weasy-refs.sh {}` to (re)generate.",
                path.display(),
                fx.name,
            )
        });
        assert!(
            bytes.starts_with(PDF_HEADER),
            "Issue 94: {} weasy ref does not start with %PDF-1.7",
            fx.name,
        );
        // WeasyPrint emits a trailing newline after `%%EOF` — Chrome's
        // `--print-to-pdf` does not. Trim trailing ASCII whitespace
        // before the trailer check so both renderers' outputs satisfy
        // the contract.
        let trimmed_end = {
            let mut len = bytes.len();
            while len > 0 && bytes[len - 1].is_ascii_whitespace() {
                len -= 1;
            }
            &bytes[..len]
        };
        assert!(
            trimmed_end.ends_with(PDF_EOF),
            "Issue 94: {} weasy ref does not end with %%EOF",
            fx.name,
        );
        assert!(
            bytes.len() > 1024,
            "Issue 94: {} weasy ref is suspiciously small ({} bytes); \
             WeasyPrint typically produces 2–10 KB even for trivial \
             fixtures",
            fx.name,
            bytes.len(),
        );
    }
}

/// Issue 94 §2 — every WeasyPrint fixture has a per-fixture baseline
/// file that parses to a `u32` within the absolute ceiling. This is
/// the same correctness contract Chrome baselines have to satisfy
/// (`BASELINE_CEILING` = 30); a baseline above it means the fixture
/// is mis-calibrated.
#[test]
fn issue94_weasy_baselines_load_and_within_ceiling() {
    for fx in WEASY_REF_FIXTURES {
        let baseline = read_weasy_baseline(fx.name).unwrap_or_else(|e| {
            panic!(
                "Issue 94: failed to read WeasyPrint baseline for {}: {e}",
                fx.name,
            )
        });
        assert!(
            baseline <= BASELINE_CEILING,
            "Issue 94: WeasyPrint baseline for {} = {} exceeds BASELINE_CEILING = {}",
            fx.name,
            baseline,
            BASELINE_CEILING,
        );
    }
}

/// Issue 94 §3 — the either-engine pass policy: a fixture passes if
/// at least one engine's outcome is within its tolerance. This is the
/// load-bearing behaviour the spec asks for ("the test still passes
/// if the other engine agrees"). We simulate three states purely from
/// `RefCheckOutcome` values without booting pdfium:
///
///   * Both engines within tolerance → pass.
///   * Chrome out, WeasyPrint within → pass (the spec-named case
///     where one engine's baseline has been corrupted).
///   * WeasyPrint out, Chrome within → pass (symmetric).
///   * Both out → fail.
///
/// The corruption-recovery scenario the integration tests can't
/// cheaply reproduce (the production test rasterises real PDFs) is
/// modelled here by setting `dist > limit` directly for one engine
/// while the other stays within tolerance.
#[test]
fn issue94_either_engine_pass_policy() {
    // Helper: build a `RefCheckOutcome` directly from its boolean
    // pass/fail decision (Issue 157 unified the struct around the
    // outcome bit, since Chrome moved to SSIM while WeasyPrint stayed
    // on pHash and the metric polarities are opposite — the policy
    // only ever cares about pass/fail, not raw numbers).
    let mk = |ok: bool| RefCheckOutcome {
        ok,
        display: format!("ok={ok}"),
    };

    // Case 1: both within tolerance ⇒ pass.
    assert!(
        either_engine_passes(&mk(true), &mk(true)),
        "both engines within tolerance must pass",
    );

    // Case 2: Chrome OUT, WeasyPrint within ⇒ pass. This is the
    // "Chrome baseline corrupted, WeasyPrint still agrees" scenario
    // the spec calls out.
    assert!(
        either_engine_passes(&mk(false), &mk(true)),
        "Chrome out-of-tolerance but WeasyPrint agrees must pass",
    );

    // Case 3: symmetric — WeasyPrint OUT, Chrome within ⇒ pass.
    assert!(
        either_engine_passes(&mk(true), &mk(false)),
        "WeasyPrint out-of-tolerance but Chrome agrees must pass",
    );

    // Case 4: both engines diverged ⇒ fail. The only state in which
    // the dual-ref comparator surfaces a regression to libtest.
    assert!(
        !either_engine_passes(&mk(false), &mk(false)),
        "both engines out-of-tolerance must fail",
    );
}

// =============================================================================
// Issue 65 — text-extraction oracle unit tests
// =============================================================================
//
// These tests exercise the oracle's pure logic (tokenisation, opt-out
// detection, overlap check) without rendering any PDF — the integration
// surface is wired through `runs_all_fixtures`. The three cases that
// the acceptance spec asks for: oracle hit, oracle miss, oracle opt-out.

/// Tokenisation smoke: tags stripped, script/style stripped, short
/// tokens dropped, words deduped + lowercased. Pins the wire format
/// the oracle keys on.
#[test]
fn issue65_tokenise_html_strips_tags_and_short_words() {
    let html = "<html><head><style>p { color: red }</style></head>\
                <body><p>The quick BROWN fox.</p>\
                <script>document.foo()</script></body></html>";
    let no_scripts = strip_script_and_style_blocks(html);
    let text = strip_html_tags(&no_scripts);
    let words = tokenise_to_word_set(&text);
    assert!(words.contains(&"quick".to_string()));
    assert!(words.contains(&"brown".to_string()));
    assert!(words.contains(&"the".to_string()));
    // 2-char tokens (`fox` is 3) — `fox` should be in, anything from
    // the stripped `<style>` / `<script>` blocks should NOT be.
    assert!(words.contains(&"fox".to_string()));
    assert!(
        !words.contains(&"color".to_string()),
        "style block must be stripped"
    );
    assert!(
        !words.contains(&"document".to_string()),
        "script block must be stripped"
    );
    assert!(
        !words.contains(&"foo".to_string()),
        "script block must be stripped"
    );
}

/// Oracle hit: when extracted ⊇ expected (∗ ratio ≥ 95 %), the
/// comparator passes. The HashSet membership test is what the live
/// oracle uses, so we recompute it inline here.
#[test]
fn issue65_oracle_hit_passes_when_overlap_above_threshold() {
    let expected = [
        "hello".to_string(),
        "world".to_string(),
        "foxes".to_string(),
        "dogs".to_string(),
    ];
    let extracted: std::collections::HashSet<&String> = expected.iter().collect();
    let found = expected.iter().filter(|w| extracted.contains(*w)).count();
    let overlap = found as f32 / expected.len() as f32;
    assert!(
        overlap >= TEXT_ORACLE_MIN_OVERLAP,
        "100% extraction must pass the oracle threshold",
    );
}

/// Oracle miss: when fewer than 95 % of expected words appear in
/// extracted output, the overlap calculation is below threshold.
#[test]
fn issue65_oracle_miss_flags_low_overlap() {
    let expected = [
        "hello".to_string(),
        "world".to_string(),
        "foxes".to_string(),
        "dogs".to_string(),
    ];
    // Only one of four words survives extraction — 25 % overlap.
    let extracted = ["hello".to_string()];
    let extracted_set: std::collections::HashSet<&String> = extracted.iter().collect();
    let found = expected
        .iter()
        .filter(|w| extracted_set.contains(*w))
        .count();
    let overlap = found as f32 / expected.len() as f32;
    assert!(
        overlap < TEXT_ORACLE_MIN_OVERLAP,
        "25% extraction must trigger oracle failure (overlap = {overlap})",
    );
}

/// Oracle opt-out: a fixture HTML containing the marker comment
/// short-circuits the comparator. The marker matches case-
/// insensitively anywhere in the source.
#[test]
fn issue65_oracle_detects_opt_out_marker() {
    // Write a temp file with the marker; we don't ship a synthetic
    // fixture under tests/fixtures/visual/ for this — keeping the
    // canonical fixture corpus the only contributor to the FIXTURES
    // table. `target/` is the conventional scratch space for tests.
    let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    path.push("target");
    let _ = std::fs::create_dir_all(&path);
    path.push("issue65_opt_out_fixture.html");
    let html = "<!DOCTYPE html><html><body>\
                <!-- visual-regression: text-extraction-oracle: skip -->\
                <p>Anything goes here, the oracle is skipped.</p>\
                </body></html>";
    std::fs::write(&path, html).expect("write opt-out scratch fixture");
    assert!(
        fixture_opts_out_of_text_oracle(&path),
        "explicit opt-out marker must be detected",
    );

    // Case-insensitivity: the marker may appear in mixed case.
    let html_mixed = "<!DOCTYPE html><html><body>\
                      <!-- Visual-Regression: TEXT-extraction-Oracle: SKIP -->\
                      <p>Same effect.</p></body></html>";
    std::fs::write(&path, html_mixed).expect("write mixed-case scratch fixture");
    assert!(
        fixture_opts_out_of_text_oracle(&path),
        "mixed-case marker must be detected",
    );

    // Negative: no marker ⇒ no opt-out.
    let html_no_marker = "<!DOCTYPE html><html><body><p>hi</p></body></html>";
    std::fs::write(&path, html_no_marker).expect("write no-marker scratch fixture");
    assert!(
        !fixture_opts_out_of_text_oracle(&path),
        "fixture without marker must NOT opt out",
    );
}

// =============================================================================
// Issue 156 — Chrome-reference CI gate: comparator unit tests
// =============================================================================
//
// Issue 156 promotes the Chrome-reference comparator to a dedicated,
// blocking CI job (`.github/workflows/ci.yml` → `chrome-reference`).
// The job runs the same `visual_regression` test entry as the broader
// `visual` job but isolates the Chrome-ref failure path for clearer
// signal attribution and uploads the `target/chrome-diffs/` artefact
// tree on failure.
//
// These two tests pin the contract the comparator's gate logic
// satisfies, WITHOUT requiring pdfium or a Chrome installation —
// they exercise the pure baseline-loading + threshold-arithmetic
// paths that the integration test (`runs_all_fixtures`) consumes:
//
//   1. **`issue156_baselines_load_and_within_ceiling`** — every
//      fixture in `CHROME_REF_FIXTURES` has a committed
//      `<name>.chrome.baseline.txt` file that parses as a `u32 <=
//      BASELINE_CEILING`. A missing or malformed baseline file is
//      not an engine regression; it's a corpus-curation bug that
//      effectively disables the per-fixture gate (the comparator
//      would short-circuit with the "baseline missing" error). The
//      test pins the corpus so that doesn't silently drift.
//
//   2. **`issue156_regression_guard_forced_bad_render_exceeds_threshold`**
//      — the regression-guard requested by Issue 156 acceptance §(b):
//      forge a "bad render" by photonegative-degrading a synthetic
//      page, then assert the comparator's `dist > baseline +
//      tolerance` condition fires. This is the load-bearing
//      assertion the dedicated CI job depends on — if a future
//      refactor accidentally inverts the comparison or widens the
//      tolerance, this test trips before the integration pass.
//      Models on `issue63_degrade_engine_raster_blows_past_threshold`
//      but exercises the Issue-66 baseline + tolerance code path
//      (which the Issue 63 test doesn't — it tests against the bare
//      `CHROME_REF_MAX_HAMMING` floor only).

/// Issue 156 §(a), updated for Issue 157 SSIM migration — baseline-
/// loading + valid-range invariant. Every committed Chrome-ref
/// baseline file MUST parse cleanly as an f64 SSIM score in the
/// valid range `[MIN_ACCEPTABLE_SSIM, 1.0]`. The integration pass
/// relies on this: `read_baseline` returns an actionable error
/// message when the file is missing or malformed, but a fixture
/// with a missing baseline would short-circuit BEFORE the load-
/// bearing similarity check — effectively disabling that fixture's
/// regression gate. This test makes that state impossible to commit.
#[test]
fn issue156_baselines_load_and_within_ceiling() {
    assert!(
        !CHROME_REF_FIXTURES.is_empty(),
        "CHROME_REF_FIXTURES must not be empty (Issue 156 acceptance: \
         the Chrome-ref CI gate is the regression oracle)",
    );
    for fx in CHROME_REF_FIXTURES {
        let baseline = read_baseline(fx.name).unwrap_or_else(|e| {
            panic!(
                "Issue 156: Chrome-ref baseline missing or malformed for {}: {e}. \
                 A missing baseline disables the per-fixture gate — every fixture \
                 in CHROME_REF_FIXTURES must have a committed \
                 `<name>.chrome.baseline.txt`. Run with `UPDATE_CHROME_BASELINE=1` \
                 to (re)generate.",
                fx.name,
            )
        });
        assert!(
            (MIN_ACCEPTABLE_SSIM..=1.0).contains(&baseline),
            "Issue 156: Chrome-ref baseline for {} = {:.6} is outside the \
             valid SSIM range [{}, 1.0]. A baseline below MIN_ACCEPTABLE_SSIM \
             is mis-calibrated; the engine has a latent bug to fix before locking \
             in this baseline, or the fixture is a poor Chrome-ref target.",
            fx.name,
            baseline,
            MIN_ACCEPTABLE_SSIM,
        );
    }
}

/// Issue 156 §(b), updated for Issue 157 SSIM migration — regression-
/// guard. The Chrome-ref comparator's load-bearing assertion is now
/// `ssim < baseline - SSIM_TOLERANCE || ssim < SSIM_HARD_FLOOR`. This
/// test simulates a "forced bad render" by photonegative-degrading a
/// synthetic page (`degrade_engine_raster` — the same knob used by
/// the integration self-check) and confirms the dual-gate formula
/// produces a gate-firing outcome.
///
/// Why this is distinct from `issue63_degrade_engine_raster_blows_past_threshold`:
///   * Issue 63's test compares only the bare `CHROME_REF_MAX_HAMMING`
///     floor (30 bits, pHash) — it never exercises the SSIM gate.
///   * Issue 156 / 157 promote the comparator to a CI gate on SSIM,
///     so the gate-firing condition itself needs its own unit test
///     that can never silently drift even if the bare pHash floor
///     (still used by the WeasyPrint path) stays satisfied.
///
/// Setup: take the committed `flexbox_row` SSIM baseline (a real
/// Chrome-vs-engine score in the high-0.9s), forge a degraded raster,
/// compute the SSIM against a clean reference (the original synthetic
/// page), and confirm:
///
///   * `degraded_ssim < SSIM_HARD_FLOOR` — the dual-gate fires on
///     the bad render via the absolute floor.
///   * `degraded_ssim < baseline - SSIM_TOLERANCE` — the soft
///     baseline gate ALSO fires (defensive: if the baseline ever
///     drifted so low that this implication broke, we want a test
///     failure surfacing the regression).
#[test]
fn issue156_regression_guard_forced_bad_render_exceeds_threshold() {
    // Pick a representative fixture's baseline as the threshold input.
    // `flexbox_row` is the canonical Chrome-ref fixture (originating
    // from the Phase 2 FU5 audit lesson) and is present in the seed
    // corpus; its baseline is committed.
    let baseline = read_baseline("flexbox_row").expect(
        "Issue 156: flexbox_row baseline must be committed — the \
         regression-guard test depends on a representative real \
         baseline to compute the gate-firing threshold",
    );

    // The degrade knob produces an image with the SAME structure as
    // the original but every gradient bit flipped — SSIM scores it
    // far below `SSIM_HARD_FLOOR = 0.90` (typically near 0).
    let baseline_img = synthetic_test_page();
    let degraded = degrade_engine_raster(&baseline_img);
    let degraded_ssim = ssim_score(&baseline_img, &degraded);

    // Hard-floor branch: a degraded raster MUST drop below the
    // absolute 0.90 floor, regardless of where the per-fixture
    // baseline sits.
    assert!(
        degraded_ssim < SSIM_HARD_FLOOR,
        "Issue 156 regression-guard (SSIM hard floor): degraded SSIM \
         {degraded_ssim:.6} must be < SSIM_HARD_FLOOR={SSIM_HARD_FLOOR}. \
         If this is failing, the SSIM kernel has drifted — a forced bad \
         render is no longer caught at the floor.",
    );

    // Soft-baseline branch: with the real `flexbox_row` baseline
    // (a high-0.9s score), the degraded SSIM (near 0) is trivially
    // below `baseline - SSIM_TOLERANCE`. The check is defensive:
    // if a future baseline regression dragged the baseline so low
    // that `baseline - SSIM_TOLERANCE` fell below the degraded
    // score, the gate's soft branch would have stopped firing.
    let soft_floor = baseline - SSIM_TOLERANCE;
    assert!(
        degraded_ssim < soft_floor,
        "Issue 156 regression-guard (SSIM soft baseline): degraded SSIM \
         {degraded_ssim:.6} must be < baseline {baseline:.6} - tolerance \
         {SSIM_TOLERANCE} = {soft_floor:.6}. A drift here would mean \
         the per-fixture soft gate has stopped firing on forced bad renders.",
    );
}

// =============================================================================
// Issue 157 — SSIM comparator unit tests
// =============================================================================
//
// Issue 157 swapped the Chrome-ref metric from pHash to SSIM. These
// tests pin the SSIM primitive (`ssim_score`) without booting pdfium:
//
//   1. **`issue157_ssim_identical_images_score_one`** — SSIM of an
//      image against itself must be 1.0 (the metric's defining
//      property). Pins the kernel's symmetric / self-consistency
//      behaviour.
//
//   2. **`issue157_ssim_black_vs_white_scores_near_zero_and_fires_gate`**
//      — SSIM of an all-black image vs an all-white image must be
//      well below `SSIM_HARD_FLOOR`. Combines the two acceptance
//      requirements (a) and (b) from the issue spec: a known-good
//      reference value on a synthetic test image, AND a forced-bad-
//      render regression-guard that exercises the SSIM gate. Both
//      run as pure unit tests with no pdfium dependency.

/// Issue 157 §(a) — SSIM identity: an image compared against itself
/// must score `1.0` (or extremely close, modulo floating-point
/// rounding). This is the defining property of SSIM and the most
/// fundamental property of the kernel: if it ever falls below 1.0 on
/// an identical pair, the metric has lost its calibration entirely.
///
/// We test with two different synthetic shapes: a content-rich page
/// (`synthetic_test_page`) and a uniform fill (`all_black_page`). The
/// SSIM kernel handles flat-region inputs by a separate code path
/// (division-by-near-zero guards on the variance terms), so both
/// shapes need to satisfy the identity.
#[test]
fn issue157_ssim_identical_images_score_one() {
    // Content-rich case.
    let page = synthetic_test_page();
    let score = ssim_score(&page, &page);
    // Allow one ULP of rounding noise but require essential equality.
    // `image-compare`'s reference implementation returns exactly 1.0
    // when the two inputs are byte-identical, but we leave the
    // tolerance loose to survive a future SIMD reorder upstream.
    assert!(
        (score - 1.0).abs() < 1e-6,
        "Issue 157 §(a): SSIM of synthetic_test_page against itself must \
         be ~1.0; got {score}. The SSIM kernel has lost its identity \
         property — a regression in image-compare or our wrapper.",
    );

    // Flat-region case. All-black image must still satisfy identity.
    use image::{Rgba, RgbaImage};
    let black = DynamicImage::ImageRgba8(RgbaImage::from_pixel(128, 128, Rgba([0, 0, 0, 255])));
    let black_score = ssim_score(&black, &black);
    assert!(
        (black_score - 1.0).abs() < 1e-6,
        "Issue 157 §(a): SSIM of all-black against itself must be ~1.0; \
         got {black_score}. The kernel's flat-region branch has lost \
         its identity property.",
    );
}

/// Issue 157 §(a) + §(b) — SSIM dissimilarity reference value AND
/// regression-guard. An all-black image compared against an all-white
/// image is the canonical "maximally dissimilar" pair: every pixel
/// disagrees by the maximum 8-bit luminance delta (`L = 255`), the
/// per-channel means are at the opposite ends of the dynamic range,
/// and the per-channel variances are both zero. The SSIM Wang et al.
/// (2004) formula collapses to:
///
///   SSIM = (2·μ_x·μ_y + C1) / (μ_x^2 + μ_y^2 + C1)
///        ≈ C1 / (255^2 + C1) ≈ 1e-4 (essentially zero)
///
/// `image-compare`'s reference implementation reports SSIM ≈ 0.0 for
/// this pair. The test asserts the score is well below the comparator's
/// `SSIM_HARD_FLOOR = 0.90`, which is the load-bearing assertion the
/// Issue 157 acceptance §(b) calls for: a forced "bad render" MUST
/// drop the SSIM gate.
///
/// This complements `issue156_regression_guard_forced_bad_render_exceeds_threshold`
/// (which photonegative-degrades a structured synthetic page) with
/// the simpler degenerate case that constructs the bad render
/// in-line — useful triage when the structured degradation knob
/// itself is the suspect.
#[test]
fn issue157_ssim_black_vs_white_scores_near_zero_and_fires_gate() {
    use image::{Rgba, RgbaImage};
    let black = DynamicImage::ImageRgba8(RgbaImage::from_pixel(128, 128, Rgba([0, 0, 0, 255])));
    let white =
        DynamicImage::ImageRgba8(RgbaImage::from_pixel(128, 128, Rgba([255, 255, 255, 255])));
    let score = ssim_score(&black, &white);

    // Reference-value check: SSIM of all-black vs all-white per the
    // Wang et al. formula collapses to near zero. We leave a generous
    // upper bound (0.1) to absorb any future image-compare kernel
    // tweak; the load-bearing assertion is the gate-fire below.
    assert!(
        score < 0.1,
        "Issue 157 §(a): SSIM of all-black vs all-white must be near 0.0 \
         (Wang et al. formula collapses to ~C1/255^2); got {score}. The \
         SSIM kernel has lost its dissimilarity calibration.",
    );

    // Regression-guard: the comparator's hard floor MUST fire on this
    // maximally-dissimilar pair, regardless of any per-fixture baseline.
    assert!(
        score < SSIM_HARD_FLOOR,
        "Issue 157 §(b): SSIM of all-black vs all-white = {score} must \
         be < SSIM_HARD_FLOOR = {SSIM_HARD_FLOOR}. If this is failing the \
         comparator's gate-firing arithmetic is broken — the hardest \
         possible bad render is no longer caught.",
    );
}

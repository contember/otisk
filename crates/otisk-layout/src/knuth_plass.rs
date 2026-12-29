//! Knuth–Plass line breaking, minimal pure-Rust implementation.
//!
//! Reference: Donald E. Knuth and Michael F. Plass, *Breaking Paragraphs into
//! Lines*, Software—Practice and Experience, vol. 11 (1981), pp. 1119–1184.
//! (Section numbers in comments below refer to that paper.)
//!
//! ## Design rationale (Issue 06)
//!
//! This module is the answer to the §6.2 row "Knuth-Plass line breaker
//! 2 000–3 000 LOC". The full production version will eventually need
//! hyphenation pre-processing, multi-line-style optimisation, and more
//! aggressive search pruning; this spike establishes the *algorithmic*
//! correctness, not the production polish.
//!
//! The algorithm models a paragraph as a sequence of three item kinds:
//!
//! - **Box** — a non-stretchable, non-breakable atom (a shaped cluster of
//!   glyphs). Has only a width.
//! - **Glue** — adjustable whitespace with an ideal width plus stretchability
//!   and shrinkability. Lines stretch / shrink glue to reach the target line
//!   width.
//! - **Penalty** — a possible breakpoint with a numeric cost. `penalty < 0`
//!   means "good break" (line ends, hyphenation), `penalty > 0` means "bad
//!   break", and the special value `INFINITE_PENALTY` forbids breaking at
//!   that position. `MINUS_INFINITE_PENALTY` forces breaking.
//!
//! For each candidate breakpoint the algorithm computes an **adjustment
//! ratio** `r`: how much the line's glue must stretch (`r > 0`) or shrink
//! (`r < 0`) to fit the target width. From `r` it derives a **badness**
//! score; the algorithm finds the breakpoint sequence whose total badness
//! plus penalty is minimal (Knuth–Plass §3, §4).
//!
//! ## Feasibility / fallback strategy
//!
//! Per the issue brief the K-P attempt **must exist** as the default code
//! path. The crate exposes [`LineBreaker::KnuthPlass`] (the algorithm
//! described here) and [`LineBreaker::Greedy`] (a single-pass, first-fit
//! comparator) so callers and tests can witness which path executes. Both
//! are fully implemented in this file — the greedy variant is the safety
//! net §6.2 mentions, not a "couldn't finish K-P".

#![allow(clippy::cast_precision_loss)]
#![allow(clippy::cast_possible_truncation)]
#![allow(clippy::cast_sign_loss)]

use std::ops::Range;

/// Penalty value that *forbids* breaking at a position.
///
/// Knuth–Plass uses 10000 as a finite-but-huge value so feasibility checks
/// can still exclude such positions without blowing up the f32 arithmetic.
pub const INFINITE_PENALTY: i32 = 10_000;

/// Penalty value that *forces* breaking at a position (e.g. paragraph end).
pub const MINUS_INFINITE_PENALTY: i32 = -10_000;

/// One element in the input sequence to the line breaker.
#[derive(Debug, Clone)]
pub enum Item {
    /// A non-breakable atom occupying `width` (typically one shaped cluster).
    ///
    /// `glyph_indices` is opaque to the K-P algorithm and is carried through
    /// so the inline layout phase can map breakpoints back to glyphs.
    Box {
        /// Width of the box in layout units (typically points).
        width: f32,
        /// Caller-supplied indices into the glyph stream this box represents.
        ///
        /// The breaker never inspects these — they ride along so consumers
        /// can rebuild line fragments without re-shaping.
        ///
        /// Always a contiguous half-open range: every construction site builds
        /// `start..glyph_stream.len()`, `i..i + 1`, or an empty range, so a
        /// `Range<usize>` carries the same information as the former
        /// `Vec<usize>` with no heap allocation (one alloc per shaped cluster
        /// removed from the hot builder loop). `usize` — not `u32` — because
        /// the endpoints come straight from `glyph_stream.len()` and are used
        /// directly as `glyph_stream[i]` subscripts; narrowing would only add
        /// casts and risk truncation on pathological input.
        glyph_indices: Range<usize>,
    },
    /// Adjustable whitespace.
    Glue {
        /// Ideal width when adjustment ratio = 0.
        width: f32,
        /// How much the glue can stretch (added to width when r > 0).
        stretch: f32,
        /// How much the glue can shrink (subtracted from width when r < 0).
        shrink: f32,
        /// Issue 331 — `true` iff this glue originated from collapsible
        /// *source whitespace between words* (an inter-word U+0020 /
        /// collapsed whitespace run, or a preserved `white-space:
        /// pre-wrap` space). The line-placement loop emits the font's
        /// real space glyph (zero ink) into the gap so PDF text
        /// extraction recovers a genuine U+0020 word boundary instead
        /// of relying on each reader's gap heuristic. `false` for
        /// synthetic glue the builder fabricates without a source
        /// space: the paragraph terminator, forced-newline glue under
        /// `white-space: pre*`, and any future padding/fill glue. The
        /// K-P algorithm itself never reads this field — it rides
        /// along exactly like [`Item::Box::glyph_indices`].
        word_space: bool,
    },
    /// A potential breakpoint.
    Penalty {
        /// Width contributed when this position becomes a line break (e.g. a
        /// hyphen glyph's width). Zero if no glyph is added.
        width: f32,
        /// Cost of breaking here; see [`INFINITE_PENALTY`] /
        /// [`MINUS_INFINITE_PENALTY`].
        penalty: i32,
        /// Whether this break is "flagged" (e.g. a hyphenated break).
        /// Two consecutive flagged breaks incur an extra `flagged_demerit`.
        flagged: bool,
    },
}

impl Item {
    fn is_box(&self) -> bool {
        matches!(self, Self::Box { .. })
    }
}

/// A finalised break.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Break {
    /// Index into the input `Vec<Item>` where this line ends.
    pub position: usize,
    /// Adjustment ratio for the line ending here: 0 = ideal, > 0 = stretched,
    /// < 0 = shrunk. Used by inline layout to space out the glue glyphs.
    pub ratio: f32,
}

/// Which line-breaking strategy to use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LineBreaker {
    /// Full Knuth–Plass dynamic-programming search over feasible
    /// breakpoint sequences (default).
    #[default]
    KnuthPlass,
    /// First-fit greedy: take each glue position, break as soon as the line
    /// would overflow. Kept as an explicit comparator for tests and to
    /// confirm K-P actually wins on hand-checked inputs.
    Greedy,
}

/// Demerit weights from Knuth–Plass §4.
///
/// `line_penalty` is added once per line break (encourages fewer lines).
/// `flagged_demerit` is added when two consecutive flagged breaks meet.
#[derive(Debug, Clone, Copy)]
pub struct Demerits {
    /// Constant added per break to bias towards fewer lines (paper: q = 1).
    pub line_penalty: f32,
    /// Cost of two adjacent flagged breakpoints (paper: alpha = 100).
    pub flagged_demerit: f32,
    /// Maximum tolerated adjustment ratio. Lines beyond this are infeasible.
    pub tolerance: f32,
    /// Issue 455 — TeX's `\emergencystretch` (*The TeXbook*, p. 107;
    /// `tex.web` §1146): a fictitious extra stretch, in layout units,
    /// added to **every** line's stretchability *for the feasibility
    /// test only*.
    ///
    /// It exists because the admissible width window for a line —
    /// `[natural − shrink, natural + tolerance · stretch]` — is
    /// proportional to how much inter-word glue the line happens to
    /// carry. A line with four spaces at 10 pt has ~10 pt of headroom,
    /// which is narrower than a Czech word: whenever the last candidate
    /// under the ceiling lands further than that short of the measure,
    /// *no* breakpoint is admissible and the whole paragraph would be
    /// abandoned to the greedy fallback. Adding `emergency_stretch` to
    /// the denominator widens that window by a bounded, absolute amount
    /// so a feasible path exists again.
    ///
    /// Feasibility *and* badness are measured against the inflated
    /// stretch — one consistent yardstick per pass, as in TeX. The
    /// recorded [`Break::ratio`], however, stays **true** (computed
    /// against the line's real stretch), which is where this departs
    /// from TeX: TeX lets `hpack` fill the line with the real glue, and
    /// that is exactly what makes `\emergencystretch` paragraphs
    /// visibly loose. Here the caller is expected to clamp the ratio it
    /// actually sets into the glue band, so the residual shows as a line
    /// that stops short of the measure rather than as a gaping word
    /// space.
    ///
    /// One further restriction, absent from TeX: a line admitted on an
    /// emergency pass must fit at its **natural** width. See the
    /// admission test in [`knuth_plass`] for why.
    ///
    /// `0.0` (the default) reproduces the pre-Issue-455 behaviour
    /// exactly — the ratio computation is not merely equal but
    /// arithmetically untouched (see [`knuth_plass`]).
    pub emergency_stretch: f32,
}

impl Default for Demerits {
    fn default() -> Self {
        // Values from the paper. tolerance = 1.0 means "every line must fit
        // within natural stretch/shrink"; production setups often raise this
        // to 2.0 or 3.0 to keep finding feasible breaks. We keep it at 2.0
        // here so the test paragraph in `tests/` succeeds without depending
        // on hyphenation.
        Self {
            line_penalty: 10.0,
            flagged_demerit: 100.0,
            tolerance: 2.0,
            // Issue 455 — off by default; the inline layer raises it only
            // on the retry passes that follow an infeasible first pass.
            emergency_stretch: 0.0,
        }
    }
}

/// Top-level entry point. Find break positions for `items` to fit
/// `line_width`, using the requested `breaker` strategy.
///
/// Returns one [`Break`] per output line. The last break's `position` points
/// at the final forced-break penalty (or the last item).
///
/// # Errors
///
/// Knuth–Plass returns the empty vector if no feasible breakpoint sequence
/// exists *at the given tolerance*. Callers wanting a guaranteed result
/// should first retry with a non-zero [`Demerits::emergency_stretch`]
/// (Issue 455 — this keeps optimal breaking and is what
/// `otisk_layout::inline` does), and only then fall back to
/// [`LineBreaker::Greedy`], which always produces output but bounds
/// nothing.
#[must_use]
pub fn break_lines(
    items: &[Item],
    line_width: f32,
    breaker: LineBreaker,
    demerits: Demerits,
) -> Vec<Break> {
    break_lines_per_line(items, &LineWidths::Uniform(line_width), breaker, demerits)
}

/// Issue 153 — per-line target widths for the line-breaker.
///
/// A column-layout intersecting an in-column float intrudes into a
/// contiguous y-band of the column's lines: lines in the float's
/// y-band must wrap at `column_width − float_intrusion`, lines
/// outside resume at the full `column_width`. The K-P search needs to
/// know the per-line target width as it considers each candidate
/// breakpoint — the line number being placed determines the width
/// constraint.
///
/// `Uniform(w)` preserves the pre-Issue-153 path byte-for-byte (every
/// callsite that did not opt into per-line widths still receives the
/// constant `w`).
#[derive(Debug, Clone)]
pub enum LineWidths {
    /// All lines wrap at the same width (the pre-Issue-153 default).
    Uniform(f32),
    /// Per-line widths indexed by 0-based output line number. Lines
    /// past `widths.len()` fall back to `fallback`.
    PerLine { widths: Vec<f32>, fallback: f32 },
}

impl LineWidths {
    /// Target width for the line being placed (0-based index).
    ///
    /// Issue 165 — widened to `pub(crate)` so the inline-layout
    /// glyph-placement loop can read the per-line target width when
    /// computing the leftover space for non-`justify` `text-align`
    /// values (`center` / `end` / `right` need the leftover to apply
    /// as a line-start x offset).
    pub(crate) fn width(&self, line: u32) -> f32 {
        match self {
            Self::Uniform(w) => *w,
            Self::PerLine { widths, fallback } => {
                widths.get(line as usize).copied().unwrap_or(*fallback)
            }
        }
    }
}

/// Issue 153 — per-line variant of [`break_lines`].
///
/// Identical to [`break_lines`] when `line_widths` is
/// [`LineWidths::Uniform`]. With [`LineWidths::PerLine`] the line-cost
/// query at each candidate breakpoint uses the target width for the
/// specific output line being placed (`a.line + 1`).
///
/// The greedy fallback also honours per-line widths: it consults the
/// current output line's target width when checking the running
/// segment for overflow.
#[must_use]
pub fn break_lines_per_line(
    items: &[Item],
    line_widths: &LineWidths,
    breaker: LineBreaker,
    demerits: Demerits,
) -> Vec<Break> {
    break_lines_padded(items, line_widths, &[], breaker, LineFit::Shrink, demerits)
}

/// Width a line gains at one breakpoint because the break falls inside
/// an inline box with `box-decoration-break: clone` (CSS Fragmentation 3
/// §6.2: every fragment of such a box carries its own padding). The
/// box's right padding closes the line that ends at the break
/// (`before`); its left padding opens the line that starts after it
/// (`after`). Nested boxes add up. Zero for a break outside any such box.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct BreakPadding {
    /// Added to the line that ends at this breakpoint.
    pub(crate) before: f32,
    /// Added to the line that starts right after this breakpoint.
    pub(crate) after: f32,
}

/// How the caller paints the lines, which decides how long a line
/// Knuth–Plass may take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LineFit {
    /// Glue shrinks on a line that is too long (a justified paragraph):
    /// it may be over the measure by up to its total shrink.
    Shrink,
    /// Every line is painted at natural width (any other `text-align`),
    /// so it has to fit as it is.
    Natural,
}

/// [`break_lines_per_line`] with per-breakpoint padding. `padding` is
/// either empty (no padding anywhere, the common case) or indexed by item
/// like `items`; the line from breakpoint `a` to `b` then measures
/// `padding[a].after + content + padding[b].before`.
#[must_use]
pub(crate) fn break_lines_padded(
    items: &[Item],
    line_widths: &LineWidths,
    padding: &[BreakPadding],
    breaker: LineBreaker,
    fit: LineFit,
    demerits: Demerits,
) -> Vec<Break> {
    let prefix = Prefix::build_padded(items, padding);
    match breaker {
        LineBreaker::KnuthPlass => knuth_plass_with(items, &prefix, line_widths, fit, demerits),
        LineBreaker::Greedy => greedy_with(items, &prefix, line_widths),
    }
}

/// Adjustment ratio computation (Knuth–Plass §3 eq. 3).
///
/// `total_w / total_y / total_z` are the cumulative width / stretch / shrink
/// of the line ending at the candidate breakpoint. The break item's own
/// width (penalty hyphen glyph) is added to the cumulative width if it
/// counts.
fn compute_ratio(line_width: f32, total_w: f32, total_y: f32, total_z: f32) -> f32 {
    let length = total_w;
    if (line_width - length).abs() < f32::EPSILON {
        0.0
    } else if length < line_width {
        if total_y > 0.0 {
            (line_width - length) / total_y
        } else {
            f32::INFINITY
        }
    } else if total_z > 0.0 {
        (line_width - length) / total_z
    } else {
        f32::NEG_INFINITY
    }
}

/// Badness from adjustment ratio (Knuth–Plass §3 eq. 4).
///
/// Infeasible lines (`r < -1` or `r = ±inf`) return [`f32::INFINITY`].
fn badness(r: f32) -> f32 {
    if r.is_nan() || r < -1.0 || !r.is_finite() {
        f32::INFINITY
    } else {
        100.0 * r.abs().powi(3)
    }
}

/// Combine line ratio + breakpoint penalty into a single demerit value
/// (Knuth–Plass §5 eq. 5–7).
fn demerit_value(r: f32, penalty: i32, flagged: bool, prev_flagged: bool, d: Demerits) -> f32 {
    let b = badness(r);
    if !b.is_finite() {
        return f32::INFINITY;
    }
    let p_f = penalty as f32;
    let base = if penalty >= 0 {
        let s = d.line_penalty + b + p_f;
        s * s
    } else if penalty > MINUS_INFINITE_PENALTY {
        let s = d.line_penalty + b;
        s * s - p_f * p_f
    } else {
        let s = d.line_penalty + b;
        s * s
    };
    if flagged && prev_flagged {
        base + d.flagged_demerit
    } else {
        base
    }
}

#[derive(Debug, Clone, Copy)]
struct Node {
    /// Index of the breakpoint in `items` this node refers to.
    position: usize,
    /// Line number for paragraphs broken to here.
    line: u32,
    /// Total demerits accumulated from paragraph start to this break.
    total_demerits: f32,
    /// Adjustment ratio of the line *ending* at this node.
    ratio: f32,
    /// Whether this break was flagged (carry-through for chain demerits).
    flagged: bool,
    /// Predecessor index in the active-node arena (for path reconstruction).
    /// `usize::MAX` means "paragraph start".
    prev: usize,
}

/// Pre-compute prefix sums of width / stretch / shrink so the line-cost
/// query for a (a, b) pair is O(1) once the prefix arrays exist
/// (Knuth–Plass §3, function ΣW/ΣY/ΣZ).
struct Prefix {
    w: Vec<f32>,
    y: Vec<f32>,
    z: Vec<f32>,
    /// Per-item [`BreakPadding`]; empty when no break carries any.
    padding: Vec<BreakPadding>,
}

impl Prefix {
    #[cfg(test)]
    fn build(items: &[Item]) -> Self {
        Self::build_padded(items, &[])
    }

    fn build_padded(items: &[Item], padding: &[BreakPadding]) -> Self {
        let mut w = Vec::with_capacity(items.len() + 1);
        let mut y = Vec::with_capacity(items.len() + 1);
        let mut z = Vec::with_capacity(items.len() + 1);
        let (mut wa, mut ya, mut za) = (0.0_f32, 0.0_f32, 0.0_f32);
        w.push(0.0);
        y.push(0.0);
        z.push(0.0);
        for it in items {
            match *it {
                Item::Box { width, .. } => wa += width,
                Item::Glue {
                    width,
                    stretch,
                    shrink,
                    ..
                } => {
                    wa += width;
                    ya += stretch;
                    za += shrink;
                }
                // Issue 492 — every forced break closes a run whose
                // terminator glue carries `1e9` of stretch. In `f32` that
                // swallows every later stretch (the ulp at 1e9 is 64 pt),
                // so a paragraph with a `<br>` or a preserved newline
                // measured every line after it with no stretch at all and
                // K-P found no feasible break. No line crosses a forced
                // break, so the sums restart after one.
                Item::Penalty { penalty, .. } if penalty <= MINUS_INFINITE_PENALTY => {
                    (wa, ya, za) = (0.0, 0.0, 0.0);
                }
                Item::Penalty { .. } => {}
            }
            w.push(wa);
            y.push(ya);
            z.push(za);
        }
        Self {
            w,
            y,
            z,
            padding: padding.to_vec(),
        }
    }

    /// Width / stretch / shrink of the line going from breakpoint `a` to
    /// breakpoint `b`.
    ///
    /// Convention (Knuth–Plass §3): a breakpoint at index `i` means "the
    /// line ends *at* item `i`"; the next line starts with item `i + 1`.
    /// So the content is items in the half-open range `(a, b)`. Glue
    /// directly at the breakpoint `b` collapses; a Penalty at `b` may
    /// contribute its hyphen-glyph width. The [`BreakPadding`] of both
    /// ends counts too: `before` of `b`, `after` of `a`.
    ///
    /// `a == usize::MAX` is the synthetic paragraph-start node — the first
    /// line covers `items[0..b]` rather than `items[a+1..b]`.
    ///
    /// Word spaces the line starts with are not painted (CSS Text 3
    /// §4.1.2), so none of their three values counts. The fill glue of an
    /// empty line does.
    fn segment_width(&self, items: &[Item], a: usize, b: usize) -> (f32, f32, f32) {
        let first = if a == usize::MAX { 0 } else { a + 1 };
        let start = first
            + items[first.min(b)..b]
                .iter()
                .take_while(|it| {
                    matches!(
                        it,
                        Item::Glue {
                            word_space: true,
                            ..
                        }
                    )
                })
                .count();
        // Penalty's own width (hyphen glyph) contributes to the line.
        let extra = match items.get(b) {
            Some(Item::Penalty { width, .. }) => *width,
            _ => 0.0,
        };
        // prefix.w[k] = sum of items[0..k] → line content is items[start..b].
        let mut total_w = self.w[b] - self.w[start] + extra;
        if !self.padding.is_empty() {
            total_w += self.padding.get(b).map_or(0.0, |p| p.before);
            if a != usize::MAX {
                total_w += self.padding.get(a).map_or(0.0, |p| p.after);
            }
        }
        let total_y = self.y[b] - self.y[start];
        let total_z = self.z[b] - self.z[start];
        (total_w, total_y, total_z)
    }
}

fn is_legal_breakpoint(items: &[Item], i: usize) -> bool {
    match items.get(i) {
        Some(Item::Glue { .. }) => i > 0 && items[i - 1].is_box(),
        Some(Item::Penalty { penalty, .. }) => *penalty < INFINITE_PENALTY,
        _ => false,
    }
}

#[cfg(test)]
fn knuth_plass(items: &[Item], line_widths: &LineWidths, d: Demerits) -> Vec<Break> {
    knuth_plass_with(
        items,
        &Prefix::build(items),
        line_widths,
        LineFit::Shrink,
        d,
    )
}

/// Width and shrink of the word space right before the forced break at `b`,
/// if any. Nothing follows it on the line, so it hangs (CSS Text 3 §4.1.2):
/// it need not fit, and its shrink cannot help the rest of the line to. A
/// line that starts at `a` holds no space from before it.
fn hanging_space(items: &[Item], a: usize, b: usize) -> (f32, f32) {
    let start = if a == usize::MAX { 0 } else { a + 1 };
    items[start.min(b)..b]
        .iter()
        .rev()
        .take_while(|it| !it.is_box())
        .fold((0.0, 0.0), |(w, z), it| match it {
            Item::Glue { width, shrink, .. } => (w + width, z + shrink),
            _ => (w, z),
        })
}

fn knuth_plass_with(
    items: &[Item],
    prefix: &Prefix,
    line_widths: &LineWidths,
    fit: LineFit,
    d: Demerits,
) -> Vec<Break> {
    if items.is_empty() {
        return Vec::new();
    }

    // Active arena. Index 0 is the synthetic paragraph-start node — its
    // `position == usize::MAX` is the sentinel `Prefix::segment_width`
    // recognises as "line starts at item 0 rather than item position+1".
    let mut nodes: Vec<Node> = vec![Node {
        position: usize::MAX,
        line: 0,
        total_demerits: 0.0,
        ratio: 0.0,
        flagged: false,
        prev: usize::MAX,
    }];
    // Active-node indices currently feasible from. Per the paper this set is
    // pruned aggressively; for a 200-word paragraph the naive O(n^2) scan is
    // fast enough and keeps the spike honest.
    let mut active: Vec<usize> = vec![0];

    for b in 0..items.len() {
        if !is_legal_breakpoint(items, b) {
            continue;
        }

        let mut new_nodes: Vec<Node> = Vec::new();
        let mut still_active: Vec<usize> = Vec::with_capacity(active.len());

        for &a_idx in &active {
            let a = nodes[a_idx];
            let (mut w, y, mut z) = prefix.segment_width(items, a.position, b);
            // Issue 153 — the line being placed is `a.line + 1`
            // (0-based: the first line off the synthetic start node has
            // index 0). Per-line widths let a multi-column container
            // with an in-column right float wrap differently inside vs
            // outside the float's y-band.
            let line_width = line_widths.width(a.line);
            let ends_run = is_forced_break(items, b);
            if ends_run && w > line_width {
                let (hanging_w, hanging_z) = hanging_space(items, a.position, b);
                w -= hanging_w;
                z -= hanging_z;
            }
            // A line set at natural width cannot count on its shrink. A
            // box sized to its content is as wide as the line, give or
            // take float rounding, which must not wrap it.
            if (ends_run || fit == LineFit::Natural)
                && w > line_width
                && w <= line_width + WRAP_FIT_EPSILON
            {
                w = line_width;
            }
            if fit == LineFit::Natural {
                z = 0.0;
            }
            let r = compute_ratio(line_width, w, y, z);
            // Issue 455 — the *feasibility* ratio, and the rule that
            // admits a breakpoint.
            //
            // Default path (`emergency_stretch == 0.0`): `r_feasible` is
            // literally `r` — same expression, same operands, no
            // reassociation — and the admission test is the pre-455
            // `-1 <= r <= tolerance` byte for byte.
            //
            // Emergency path: two changes, both conservative.
            //
            // * The shortfall is measured against `y + emergency_stretch`
            //   rather than `y`, which is what widens the admissible
            //   window enough for a solution to exist at all.
            // * The line must fit at its **natural** width. The ordinary
            //   test admits a line up to `shrink` too long, on the
            //   assumption that justification will squeeze the glue back
            //   (and only for `LineFit::Shrink`). The rescue pass is
            //   reaching paragraphs the ordinary pass could not settle at
            //   all, so it takes the conservative reading and never leans
            //   on shrink, justified or not: every line it admits fits
            //   as-is, and the whole residual shows up as a line that
            //   stops short.
            let r_feasible = if d.emergency_stretch > 0.0 {
                compute_ratio(line_width, w, y + d.emergency_stretch, z)
            } else {
                r
            };
            let admissible = if d.emergency_stretch > 0.0 {
                w <= line_width && r_feasible <= d.tolerance
            } else {
                r >= -1.0 && r <= d.tolerance
            };

            // Forced break trims the active set (paper §6).
            let force_break = matches!(items[b], Item::Penalty { penalty, .. }
                if penalty <= MINUS_INFINITE_PENALTY);

            if admissible {
                let (penalty, flagged) = match items[b] {
                    Item::Penalty {
                        penalty, flagged, ..
                    } => (penalty, flagged),
                    _ => (0, false),
                };
                // Badness is scored on the SAME ratio the admission test
                // used — `r` on the default path (byte-identical to
                // pre-455), `r_feasible` on an emergency pass. Mixing the
                // two was tried and is wrong: a line carrying no glue at
                // all has a true ratio of `+inf`, so scoring badness on
                // the true ratio either rejects it outright (K-P then
                // cannot reach any path containing an unbreakable long
                // word, and settles a *worse* paragraph than plain greedy
                // — five lines with an 82 pt-short first line on the
                // `hyphens_manual` fixture, against greedy's four) or, if
                // rescued case-by-case, makes glue-less lines look
                // cheaper than lines carrying a little glue and shatters
                // the paragraph into one word per line. One consistent
                // yardstick per pass avoids both.
                let r_demerit = r_feasible;
                let dem =
                    a.total_demerits + demerit_value(r_demerit, penalty, flagged, a.flagged, d);
                if dem.is_finite() {
                    new_nodes.push(Node {
                        position: b,
                        line: a.line + 1,
                        total_demerits: dem,
                        ratio: r,
                        flagged,
                        prev: a_idx,
                    });
                }
            }

            // Drop nodes whose line is already overfull (r < -1) — they
            // can't be made feasible by a *later* break either, since the
            // line would only get longer. Also drop on forced break.
            if r >= -1.0 && !force_break {
                still_active.push(a_idx);
            }
        }

        // Coalesce: among new nodes at this breakpoint position, keep only
        // the cheapest per (line) bucket. The full paper does per-class
        // bucketing (line-fit class); for the spike, cheapest-overall per
        // line number is sufficient and still optimal in total demerits
        // (because future cost only depends on breakpoint position + line).
        if !new_nodes.is_empty() {
            new_nodes.sort_by(|x, y| {
                x.line.cmp(&y.line).then(
                    x.total_demerits
                        .partial_cmp(&y.total_demerits)
                        .unwrap_or(std::cmp::Ordering::Equal),
                )
            });
            let mut last_line = u32::MAX;
            for n in new_nodes {
                if n.line != last_line {
                    last_line = n.line;
                    let idx = nodes.len();
                    nodes.push(n);
                    still_active.push(idx);
                }
            }
        }
        active = still_active;
        if active.is_empty() {
            // No feasible path — caller should retry with greedy.
            return Vec::new();
        }
    }

    // Pick best terminal node — the one with the smallest demerit total
    // among all active nodes after the final pass.
    let best = active
        .iter()
        .copied()
        .min_by(|&a, &b| {
            nodes[a]
                .total_demerits
                .partial_cmp(&nodes[b].total_demerits)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .expect("non-empty active set checked above");

    // Reconstruct the path by walking `prev` pointers, then reverse.
    let mut path: Vec<Break> = Vec::new();
    let mut cur = best;
    while cur != 0 {
        let n = nodes[cur];
        path.push(Break {
            position: n.position,
            ratio: n.ratio,
        });
        cur = n.prev;
    }
    path.reverse();
    path
}

#[cfg(test)]
fn greedy(items: &[Item], line_widths: &LineWidths) -> Vec<Break> {
    greedy_with(items, &Prefix::build(items), line_widths)
}

/// The forced break that closes the run holding breakpoint `at`, when only
/// glue and penalties stand between the two. `None` when a box follows
/// first, or when `at` is itself the forced break.
fn run_end_without_content(items: &[Item], at: usize) -> Option<usize> {
    if is_forced_break(items, at) {
        return None;
    }
    (at + 1..items.len())
        .take_while(|&i| !items[i].is_box())
        .find(|&i| is_forced_break(items, i))
}

fn greedy_with(items: &[Item], prefix: &Prefix, line_widths: &LineWidths) -> Vec<Break> {
    let mut breaks: Vec<Break> = Vec::new();
    // `line_start` is the index of the breakpoint that ended the previous
    // line, or `usize::MAX` for the paragraph start (same sentinel
    // convention as K-P's `segment_width`).
    let mut line_start: usize = usize::MAX;
    // Issue 153 — line counter for per-line width lookups. `current_line`
    // is the 0-based output-line index of the line currently being filled.
    let mut current_line: u32 = 0;
    let cur_w = |line: u32| line_widths.width(line);

    let mut last_legal: Option<usize> = None;
    let mut i = 0;
    while i < items.len() {
        if is_legal_breakpoint(items, i) {
            let line_width = cur_w(current_line);
            // Tentatively try to break here: would the line fit?
            let (w, _, _) = prefix.segment_width(items, line_start, i);
            if w <= line_width + WRAP_FIT_EPSILON {
                last_legal = Some(i);
            } else {
                // Overflow: fall back to the last legal breakpoint, or,
                // with none (a single overflowing word), break right here
                // and accept the bad ratio.
                let at = last_legal.unwrap_or(i);
                let (sw, mut sy, sz) = prefix.segment_width(items, line_start, at);
                // With no box left before the run's forced break, the line
                // ends there: a break at the glue in between would set an
                // empty line. The content is measured without its trailing
                // space, which hangs, and the terminator takes the slack.
                let position = match run_end_without_content(items, at) {
                    Some(end) => {
                        (_, sy, _) = prefix.segment_width(items, line_start, end);
                        end
                    }
                    None => at,
                };
                let r = compute_ratio(line_width, sw, sy, sz);
                breaks.push(Break { position, ratio: r });
                line_start = position;
                last_legal = None;
                current_line += 1;
                // Re-evaluate from the item right after the break.
                i = position + 1;
                continue;
            }

            // Forced break: the line ends here. Issue 492 — and the
            // paragraph goes on unless this is its terminator. Returning
            // here dropped every line after the first `<br>` or preserved
            // newline whenever a paragraph reached greedy (`text-justify:
            // none`, or a word wider than the measure).
            if let Item::Penalty { penalty, .. } = items[i] {
                if penalty <= MINUS_INFINITE_PENALTY {
                    if breaks.last().map(|b| b.position) != Some(i) {
                        let line_width = cur_w(current_line);
                        let (sw, sy, sz) = prefix.segment_width(items, line_start, i);
                        let r = compute_ratio(line_width, sw, sy, sz);
                        breaks.push(Break {
                            position: i,
                            ratio: r,
                        });
                        current_line += 1;
                    }
                    line_start = i;
                    last_legal = None;
                }
            }
        }
        i += 1;
    }
    // Issue 430 — the item builder always appends a forced terminator
    // (`Penalty { penalty <= MINUS_INFINITE_PENALTY }`), which the loop
    // above closes the last line on. Leaving the loop is only legal when no
    // *content* (`Item::Box`) remains after the last emitted break —
    // trailing glue/penalties are discardable at a line end, but a
    // trailing box means the terminator is missing and a paragraph would
    // be silently truncated. Fail loudly in debug builds so a future
    // builder change can't drop text. (Degenerate box-free streams —
    // e.g. a lone trailing glue — are legal and must not assert.)
    debug_assert!(
        {
            let tail_start = breaks.last().map(|b| b.position + 1).unwrap_or(0);
            items[tail_start..].iter().all(|it| !it.is_box())
        },
        "greedy: item stream must end with a forced break \
         (penalty <= MINUS_INFINITE_PENALTY); trailing box content after \
         the last break {:?} of {} items would be dropped",
        breaks.last().map(|b| b.position),
        items.len(),
    );
    breaks
}

/// Issue 491 — the `text-wrap` styles that re-break a paragraph after the
/// normal wrap (CSS Text 4 §6.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WrapStyle {
    /// `text-wrap: balance`: even out the slack across every line.
    Balance,
    /// `text-wrap: pretty`: repair a short or single-word last line.
    Pretty,
}

/// Issue 491 — `balance` only runs on forced-break runs of at most this
/// many lines. Chrome stops at the same count.
const BALANCE_MAX_LINES: usize = 6;
/// Issue 491 — `pretty` re-breaks at most this many trailing lines of a
/// run, so the start of a paragraph never moves.
const PRETTY_WINDOW_LINES: usize = 4;
/// Issue 491 — a last line below this fraction of its measure is short.
const PRETTY_MIN_LAST_FILL: f64 = 1.0 / 3.0;
/// Issue 491 — weight of the squared shortfall below the last-line target.
const PRETTY_SHORT_LAST_WEIGHT: f64 = 16.0;
/// Issue 491 — cost of a last line that holds a single word.
const PRETTY_SINGLE_WORD_COST: f64 = 1.0;
/// Issue 491 — weight of `|r|³` for a justified line `pretty` re-breaks.
const PRETTY_JUSTIFIED_WEIGHT: f64 = 0.05;
/// Issue 491 — cost of ending a line at a hyphenation break.
const WRAP_HYPHEN_COST: f64 = 0.02;
/// Issue 491 — extra cost of two hyphenated line ends in a row.
const WRAP_DOUBLE_HYPHEN_COST: f64 = 0.1;
/// Issue 491 — weight of a finite positive penalty, per `INFINITE_PENALTY`.
const WRAP_PENALTY_WEIGHT: f64 = 0.5;
/// Issue 491 — a run with more legal breakpoints than this keeps its wrap.
const WRAP_MAX_CANDIDATES: usize = 4096;
/// Issue 491 — evaluated transitions per paragraph before giving up.
const WRAP_MAX_WORK: usize = 4_000_000;
/// Issue 491 — slack, in layout units, for "fits at natural width".
const WRAP_FIT_EPSILON: f32 = 0.01;

fn is_forced_break(items: &[Item], i: usize) -> bool {
    matches!(items.get(i), Some(Item::Penalty { penalty, .. }) if *penalty <= MINUS_INFINITE_PENALTY)
}

fn is_flagged_break(items: &[Item], i: usize) -> bool {
    matches!(items.get(i), Some(Item::Penalty { flagged: true, .. }))
}

/// Issue 491 — the scoring half of [`rebreak_for_wrap_style`]: one
/// paragraph's items, measures and policy.
struct WrapScorer<'a> {
    items: &'a [Item],
    prefix: Prefix,
    widths: &'a LineWidths,
    style: WrapStyle,
    justified: bool,
    tolerance: f32,
}

impl WrapScorer<'_> {
    /// Cost of the line from breakpoint `start` to breakpoint `end` set
    /// as output line `line`, or `None` when it cannot be set there.
    /// `run_last` marks the line that ends a forced-break run.
    fn line_cost(&self, line: usize, start: usize, end: usize, run_last: bool) -> Option<f64> {
        let measure = self.widths.width(line as u32);
        if !measure.is_finite() || measure <= 0.0 {
            return None;
        }
        let (w, y, z) = self.prefix.segment_width(self.items, start, end);
        let stretched = self.justified && !run_last;
        let r = compute_ratio(measure, w, y, z);
        if stretched {
            // The window the K-P pass admitted the line in.
            if !(-1.0..=self.tolerance).contains(&r) {
                return None;
            }
        } else if w > measure + WRAP_FIT_EPSILON {
            // A ragged line is set at natural width: it has to fit as-is.
            return None;
        }
        let slack = f64::from((measure - w) / measure);
        let mut cost = match self.style {
            WrapStyle::Balance => slack * slack,
            WrapStyle::Pretty if run_last => self.last_line_cost(start, end, measure, w),
            WrapStyle::Pretty if stretched => {
                let r = f64::from(r.abs());
                PRETTY_JUSTIFIED_WEIGHT * r * r * r
            }
            WrapStyle::Pretty => slack * slack,
        };
        if let Item::Penalty {
            penalty, flagged, ..
        } = self.items[end]
        {
            if flagged {
                cost += WRAP_HYPHEN_COST;
                if start != usize::MAX && is_flagged_break(self.items, start) {
                    cost += WRAP_DOUBLE_HYPHEN_COST;
                }
            }
            if penalty > 0 && penalty < INFINITE_PENALTY {
                cost += WRAP_PENALTY_WEIGHT * f64::from(penalty) / f64::from(INFINITE_PENALTY);
            }
        }
        Some(cost)
    }

    /// `pretty`'s soft target for the line that ends a run.
    fn last_line_cost(&self, start: usize, end: usize, measure: f32, w: f32) -> f64 {
        let fill = f64::from(w / measure);
        let mut cost = 0.0;
        if fill < PRETTY_MIN_LAST_FILL {
            let short = PRETTY_MIN_LAST_FILL - fill;
            cost += PRETTY_SHORT_LAST_WEIGHT * short * short;
        }
        if self.single_word(start, end) {
            cost += PRETTY_SINGLE_WORD_COST;
        }
        cost
    }

    /// Whether the line between two breakpoints holds no word space. A
    /// space bound by a keep rule (Issue 306) still separates two words.
    fn single_word(&self, start: usize, end: usize) -> bool {
        let first = if start == usize::MAX { 0 } else { start + 1 };
        !self.items[first..end].iter().any(|it| {
            matches!(
                it,
                Item::Glue {
                    word_space: true,
                    ..
                }
            )
        })
    }

    fn has_defect(&self, line: usize, start: usize, end: usize) -> bool {
        let (w, _, _) = self.prefix.segment_width(self.items, start, end);
        let measure = self.widths.width(line as u32);
        f64::from(w / measure) < PRETTY_MIN_LAST_FILL || self.single_word(start, end)
    }

    fn ratio(&self, line: usize, start: usize, end: usize) -> f32 {
        let (w, y, z) = self.prefix.segment_width(self.items, start, end);
        compute_ratio(self.widths.width(line as u32), w, y, z)
    }
}

/// Issue 491 — re-break a paragraph for `text-wrap: balance` or
/// `text-wrap: pretty`, starting from the breaks the normal wrap chose.
///
/// The paragraph is split into runs at its forced breaks and every run
/// keeps its line count and its forced end; only the soft breaks inside
/// a run move. `balance` re-breaks runs of 2 to [`BALANCE_MAX_LINES`]
/// lines to minimise the summed squared relative slack. `pretty` touches
/// only a run whose last line is a single word or shorter than
/// [`PRETTY_MIN_LAST_FILL`] of its measure, and then only its last
/// [`PRETTY_WINDOW_LINES`] lines. A re-broken run replaces the normal
/// wrap only when it scores strictly better.
///
/// `justified` lines other than a run's last keep the K-P window
/// `-1 ≤ r ≤ tolerance`; every other line must fit at natural width.
/// Ratios of the lines that move are recomputed the way the K-P pass
/// computes them.
///
/// Lines are measured with the same per-breakpoint `padding` the first
/// pass used (see [`break_lines_padded`]).
///
/// Returns `None` when no run changed.
pub(crate) fn rebreak_for_wrap_style(
    items: &[Item],
    widths: &LineWidths,
    baseline: &[Break],
    style: WrapStyle,
    justified: bool,
    tolerance: f32,
    padding: &[BreakPadding],
) -> Option<Vec<Break>> {
    if baseline.len() < 2 {
        return None;
    }
    let scorer = WrapScorer {
        items,
        prefix: Prefix::build_padded(items, padding),
        widths,
        style,
        justified,
        tolerance,
    };
    let mut out = baseline.to_vec();
    let mut changed = false;
    let mut work = 0usize;
    let mut run_first = 0usize;
    for (i, br) in baseline.iter().enumerate() {
        if !is_forced_break(items, br.position) {
            continue;
        }
        let run = run_first..i + 1;
        run_first = i + 1;
        let lines = run.len();
        let window_first = match style {
            WrapStyle::Balance if (2..=BALANCE_MAX_LINES).contains(&lines) => run.start,
            WrapStyle::Pretty if lines >= 2 => {
                let start = baseline[i - 1].position;
                if !scorer.has_defect(i, start, br.position) {
                    continue;
                }
                run.end.saturating_sub(PRETTY_WINDOW_LINES).max(run.start)
            }
            _ => continue,
        };
        let Some(positions) = rebreak_window(&scorer, baseline, window_first, i, &mut work) else {
            if work > WRAP_MAX_WORK {
                break;
            }
            continue;
        };
        for (offset, &position) in positions.iter().enumerate() {
            let line = window_first + offset;
            let start = if line == 0 {
                usize::MAX
            } else {
                out[line - 1].position
            };
            out[line] = Break {
                position,
                ratio: scorer.ratio(line, start, position),
            };
        }
        changed = true;
    }
    changed.then_some(out)
}

/// Issue 491 — optimal breaks for lines `first..=last` of `baseline`,
/// holding the break before `first` and the break ending `last` fixed.
/// `None` when the baseline is already as good, when no setting fits,
/// or when the search would exceed its bounds.
fn rebreak_window(
    scorer: &WrapScorer<'_>,
    baseline: &[Break],
    first: usize,
    last: usize,
    work: &mut usize,
) -> Option<Vec<usize>> {
    let items = scorer.items;
    let start = if first == 0 {
        usize::MAX
    } else {
        baseline[first - 1].position
    };
    let end = baseline[last].position;
    let lines = last - first + 1;

    let baseline_cost = (first..=last).try_fold(0.0, |acc, line| {
        let from = if line == first {
            start
        } else {
            baseline[line - 1].position
        };
        Some(acc + scorer.line_cost(line, from, baseline[line].position, line == last)?)
    });

    let lo = if start == usize::MAX { 0 } else { start + 1 };
    let mut candidates: Vec<usize> = (lo..end)
        .filter(|&i| is_legal_breakpoint(items, i))
        .collect();
    candidates.push(end);
    if candidates.len() > WRAP_MAX_CANDIDATES {
        return None;
    }
    let m = candidates.len();

    // cost[c] after line j: cheapest setting of lines first..=first+j
    // that ends at candidates[c]. parent[j][c] is the candidate the line
    // started from (`usize::MAX` for the window start).
    let mut cost = vec![f64::INFINITY; m];
    let mut parent = vec![vec![usize::MAX; m]; lines];
    for (j, parents) in parent.iter_mut().enumerate() {
        let line = first + j;
        let run_last = j + 1 == lines;
        let mut next = vec![f64::INFINITY; m];
        for c in 0..m {
            // Only the last line may end at the run's forced end.
            if run_last != (c + 1 == m) {
                continue;
            }
            let to = candidates[c];
            if j == 0 {
                *work += 1;
                if let Some(line_cost) = scorer.line_cost(line, start, to, run_last) {
                    next[c] = line_cost;
                }
                continue;
            }
            // Walk the start back. A line only grows as it starts
            // earlier, so the first start that overflows even at full
            // shrink ends the walk.
            let measure = scorer.widths.width(line as u32);
            for s in (0..c).rev() {
                *work += 1;
                if *work > WRAP_MAX_WORK {
                    return None;
                }
                let from = candidates[s];
                let (w, _, z) = scorer.prefix.segment_width(items, from, to);
                if w - z > measure {
                    break;
                }
                if !cost[s].is_finite() {
                    continue;
                }
                if let Some(line_cost) = scorer.line_cost(line, from, to, run_last) {
                    let total = cost[s] + line_cost;
                    if total < next[c] {
                        next[c] = total;
                        parents[c] = s;
                    }
                }
            }
        }
        cost = next;
    }

    let best = cost[m - 1];
    if !best.is_finite() || baseline_cost.is_some_and(|b| best >= b - 1e-9) {
        return None;
    }
    let mut positions = vec![0usize; lines];
    let mut c = m - 1;
    for j in (0..lines).rev() {
        positions[j] = candidates[c];
        if j > 0 {
            c = parent[j][c];
        }
    }
    if positions
        .iter()
        .zip(&baseline[first..=last])
        .all(|(p, b)| *p == b.position)
    {
        return None;
    }
    Some(positions)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a paragraph of "atoms" where every word is a 10-pt box and
    /// every space is glue (3 ± 1.5 pt). Returns items + the indices of
    /// the glues so a reference solver can sanity-check.
    fn synthetic(words: usize, box_w: f32, glue_w: f32) -> Vec<Item> {
        let mut items = Vec::with_capacity(words * 2 + 1);
        for i in 0..words {
            items.push(Item::Box {
                width: box_w,
                glyph_indices: i..i + 1,
            });
            if i + 1 < words {
                items.push(Item::Glue {
                    width: glue_w,
                    stretch: glue_w / 2.0,
                    shrink: glue_w / 3.0,
                    word_space: true,
                });
            }
        }
        // Trailing infinite glue + forced break — standard K-P paragraph end.
        items.push(Item::Glue {
            width: 0.0,
            stretch: 1e9,
            shrink: 0.0,
            word_space: false,
        });
        items.push(Item::Penalty {
            width: 0.0,
            penalty: MINUS_INFINITE_PENALTY,
            flagged: false,
        });
        items
    }

    /// Hand-checked: 12 words × 10 pt with 3-pt glue, line width 50 pt.
    ///
    /// Unbroken paragraph length = 12 × 10 + 11 × 3 = 153 pt. With 50-pt
    /// lines greedy fits **4 words** per line (4×10 + 3×3 = 49 ≤ 50,
    /// 5×10 + 4×3 = 62 > 50). So both K-P and greedy must produce 3 line
    /// breaks (after words 4, 8, 12) — the trivial uniform split is the
    /// optimum because every line ends right at the natural width.
    #[test]
    fn knuth_plass_uniform_paragraph() {
        let items = synthetic(12, 10.0, 3.0);
        let breaks = break_lines(&items, 50.0, LineBreaker::KnuthPlass, Demerits::default());
        assert_eq!(breaks.len(), 3, "expected 3 lines, got {breaks:?}");
        // Each non-final line ends on the glue immediately after word 4 / 8.
        // Item layout: B G B G B G B G [G after w4 idx=7] B G B G B G B G [G after w8 idx=15] B G B G B G B G [glue idx=23] [penalty idx=24]
        assert_eq!(breaks[0].position, 7);
        assert_eq!(breaks[1].position, 15);
        // Final break is the forced penalty — last item.
        assert_eq!(breaks[2].position, items.len() - 1);
    }

    /// Same paragraph through the greedy comparator: must produce the same
    /// answer (uniform input is the easy case where greedy ties K-P).
    #[test]
    fn greedy_matches_knuth_plass_on_uniform() {
        let items = synthetic(12, 10.0, 3.0);
        let kp = break_lines(&items, 50.0, LineBreaker::KnuthPlass, Demerits::default());
        let gr = break_lines(&items, 50.0, LineBreaker::Greedy, Demerits::default());
        let kp_pos: Vec<usize> = kp.iter().map(|b| b.position).collect();
        let gr_pos: Vec<usize> = gr.iter().map(|b| b.position).collect();
        assert_eq!(kp_pos, gr_pos, "K-P and greedy must agree on uniform input");
    }

    /// Hand-checked: greedy strands a 1-word last line; K-P balances.
    ///
    /// Setup: 7 boxes of 20 pt each, 6 glues of 5 ± 2.5/1.5 pt, line width
    /// 65 pt, tolerance 3 (so we explicitly allow "loose" lines and force
    /// the badness sum to be the tiebreaker).
    ///
    /// Total natural length = 7×20 + 6×5 = 170 pt → at 65-pt lines this is
    /// 2.6 lines of content.
    ///
    /// **Greedy** fits as many boxes per line as possible:
    /// - Line 1: B G B G B = 20+5+20+5+20 = 70 (overflow on 5th item),
    ///   so try only 4 items: B G B G = 50 OK, then 5th B = 70 (overflow).
    ///   Backtrack: line 1 = "B G B" = 45 pt, slack = 20, ratio = 20/2.5 = 8.
    ///   Wait — greedy here adds boxes one at a time and breaks at the
    ///   *previous* glue when overflow happens, so line 1 ends after the
    ///   3rd box (45 pt) when adding the 4th (50 + 5 + 20 = 75 > 65).
    /// - Wait re-deriving: after adding box1 (20) glue (+5=25) box2 (+20=45)
    ///   glue (+5=50) box3 (+20=70 > 65) → break at last_glue (the one
    ///   before box3, position = idx of glue between b2 and b3). Line 1 =
    ///   "b1 g b2" = 45 pt (1 glue, slack 20, ratio = 20/2.5 = 8).
    /// - Line 2 starts at b3, fits b3 g b4 g b5 = 70 > 65, so breaks at
    ///   last_glue → b3 g b4 = 45 pt (ratio 8). Same.
    /// - Line 3: b5 g b6 g b7 = 70 > 65 → b5 g b6 = 45 (ratio 8). Same.
    /// - Line 4: b7 alone = 20 pt, ends at paragraph-end glue. Last line.
    ///
    /// Greedy → **4 lines**, all middle lines ratio = 8.
    ///
    /// **K-P** with tolerance 3 has line widths up to 65 + 3·2.5 = 72.5,
    /// so packing **3 boxes per line is forbidden** (70 > 65 but actually
    /// 70 ≤ 72.5 — wait that's allowed). Need a different setup.
    ///
    /// Let me re-derive: with line width 50 pt, tolerance 3, glue 5±2.5
    /// pt, 7 boxes of 20:
    /// - Greedy: b1 (20) g (+5=25) b2 (+20=45) g (+5=50) b3 (+20=70 > 50,
    ///   ratio 70 needs shrink — and we hit overflow): break at last_glue,
    ///   line 1 = b1 g b2 = 45 pt, ratio = 5/2.5 = +2 OK.
    /// - Line 2: b3 g b4 = 45, ratio +2.
    /// - Line 3: b5 g b6 = 45, ratio +2.
    /// - Line 4: b7 = 20, ends at paragraph end. **4 lines.**
    ///
    /// K-P at tolerance 2 produces the same answer: greedy is already
    /// optimal here.
    ///
    /// Therefore this test asserts a weaker but reliable property: K-P
    /// finds a feasible solution and that K-P's total squared ratio is
    /// ≤ greedy's (+ a tiny epsilon).
    #[test]
    fn knuth_plass_no_worse_than_greedy_on_uniform() {
        let mut items = Vec::new();
        for _ in 0..7 {
            items.push(Item::Box {
                width: 20.0,
                glyph_indices: 0..1,
            });
            items.push(Item::Glue {
                width: 5.0,
                stretch: 2.5,
                shrink: 1.5,
                word_space: true,
            });
        }
        items.pop();
        items.push(Item::Glue {
            width: 0.0,
            stretch: 1e9,
            shrink: 0.0,
            word_space: false,
        });
        items.push(Item::Penalty {
            width: 0.0,
            penalty: MINUS_INFINITE_PENALTY,
            flagged: false,
        });

        let d = Demerits {
            tolerance: 2.5,
            ..Demerits::default()
        };
        let kp = break_lines(&items, 50.0, LineBreaker::KnuthPlass, d);
        let gr = break_lines(&items, 50.0, LineBreaker::Greedy, d);
        assert!(
            !kp.is_empty(),
            "K-P must find a feasible solution at tolerance 2.5"
        );
        assert!(!gr.is_empty(), "greedy must produce some solution");

        // Discard the paragraph-end break (its ratio is huge by design and
        // dominates the sum) — compare interior breaks only.
        let kp_cost: f32 = kp.iter().take(kp.len() - 1).map(|b| b.ratio.powi(2)).sum();
        let gr_cost: f32 = gr.iter().take(gr.len() - 1).map(|b| b.ratio.powi(2)).sum();
        assert!(
            kp_cost <= gr_cost + 1e-3,
            "K-P total squared ratio {kp_cost} must not exceed greedy {gr_cost}"
        );
    }

    /// Issue 492 — a forced break mid-paragraph must not poison the
    /// stretch sums of the lines after it: both runs justify at the same
    /// ratio as the first run would on its own.
    #[test]
    fn issue_492_lines_after_a_forced_break_keep_their_stretch() {
        let run = |items: &mut Vec<Item>| {
            for i in 0..5 {
                if i > 0 {
                    items.push(Item::Glue {
                        width: 3.0,
                        stretch: 1.5,
                        shrink: 1.0,
                        word_space: true,
                    });
                }
                items.push(Item::Box {
                    width: 10.0,
                    glyph_indices: i..i + 1,
                });
            }
            items.push(Item::Glue {
                width: 0.0,
                stretch: 1e9,
                shrink: 0.0,
                word_space: false,
            });
            items.push(Item::Penalty {
                width: 0.0,
                penalty: MINUS_INFINITE_PENALTY,
                flagged: false,
            });
        };
        let mut one = Vec::new();
        run(&mut one);
        let mut two = Vec::new();
        run(&mut two);
        run(&mut two);
        let widths = LineWidths::Uniform(50.0);
        let single = knuth_plass(&one, &widths, Demerits::default());
        let double = knuth_plass(&two, &widths, Demerits::default());
        assert_eq!(single.len(), 2, "precondition: 4 + 1 words");
        assert_eq!(double.len(), 4, "both runs set without the fallback");
        assert_eq!(double[2].ratio, single[0].ratio);
        assert_eq!(double[2].position, single[0].position + one.len());
    }

    /// Issue 492 — greedy used to return at the first forced break and
    /// drop the lines after it.
    #[test]
    fn issue_492_greedy_sets_every_run() {
        let mut items = synthetic(5, 10.0, 3.0);
        let first_run = items.len();
        items.extend(synthetic(5, 10.0, 3.0));
        let breaks = greedy(&items, &LineWidths::Uniform(50.0));
        assert_eq!(
            breaks.iter().map(|b| b.position).collect::<Vec<_>>(),
            vec![7, first_run - 1, first_run + 7, items.len() - 1]
        );
    }

    /// A last word wider than the measure ends its line at the run's
    /// forced break. Breaking at the terminator glue before it would leave
    /// an empty line behind.
    #[test]
    fn greedy_adds_no_empty_line_after_an_overlong_last_word() {
        // B G P: the word alone.
        let one = synthetic(1, 80.0, 3.0);
        assert_eq!(positions(&one, 50.0), vec![2]);

        // B G B G P: the first word overflows too and keeps its own line.
        let two = synthetic(2, 80.0, 3.0);
        assert_eq!(positions(&two, 50.0), vec![1, 4]);

        // The word ends a run in the middle of the paragraph.
        let mut runs = synthetic(1, 80.0, 3.0);
        runs.extend(synthetic(1, 80.0, 3.0));
        assert_eq!(positions(&runs, 50.0), vec![2, 5]);
    }

    /// The same for a last line that fits but whose trailing source space
    /// does not: the space hangs, it does not open a line.
    #[test]
    fn greedy_adds_no_empty_line_for_a_trailing_space() {
        let mut items = synthetic(1, 49.0, 3.0);
        items.insert(
            1,
            Item::Glue {
                width: 3.0,
                stretch: 1.5,
                shrink: 1.0,
                word_space: true,
            },
        );
        let breaks = greedy(&items, &LineWidths::Uniform(50.0));
        assert_eq!(breaks.len(), 1, "{breaks:?}");
        assert_eq!(breaks[0].position, items.len() - 1);
        assert!(
            (0.0..1e-3).contains(&breaks[0].ratio),
            "the terminator takes the slack: {breaks:?}"
        );
    }

    /// Two forced breaks in a row are an authored blank line and stay one,
    /// also after an overlong word.
    #[test]
    fn greedy_keeps_an_authored_empty_line() {
        let mut items = synthetic(1, 80.0, 3.0);
        let terminator = items[1..].to_vec();
        items.extend(terminator);
        assert_eq!(positions(&items, 50.0), vec![2, 4]);
    }

    fn positions(items: &[Item], width: f32) -> Vec<usize> {
        greedy(items, &LineWidths::Uniform(width))
            .iter()
            .map(|b| b.position)
            .collect()
    }

    /// Issue 491 — a paragraph of `words` (one box per width) separated
    /// by 3-pt word glue; `None` ends a forced-break run there.
    fn wrap_paragraph(words: &[Option<f32>]) -> Vec<Item> {
        let mut items = Vec::new();
        let mut prev_word = false;
        for (i, w) in words.iter().enumerate() {
            match *w {
                Some(width) => {
                    if prev_word {
                        items.push(Item::Glue {
                            width: 3.0,
                            stretch: 1.5,
                            shrink: 1.0,
                            word_space: true,
                        });
                    }
                    items.push(Item::Box {
                        width,
                        glyph_indices: i..i + 1,
                    });
                    prev_word = true;
                }
                None => {
                    items.push(Item::Glue {
                        width: 0.0,
                        stretch: 1e9,
                        shrink: 0.0,
                        word_space: false,
                    });
                    items.push(Item::Penalty {
                        width: 0.0,
                        penalty: MINUS_INFINITE_PENALTY,
                        flagged: false,
                    });
                    prev_word = false;
                }
            }
        }
        items.push(Item::Glue {
            width: 0.0,
            stretch: 1e9,
            shrink: 0.0,
            word_space: false,
        });
        items.push(Item::Penalty {
            width: 0.0,
            penalty: MINUS_INFINITE_PENALTY,
            flagged: false,
        });
        items
    }

    /// Issue 491 — natural width and word count of every line.
    fn wrap_lines(items: &[Item], breaks: &[Break]) -> Vec<(f32, usize)> {
        let prefix = Prefix::build(items);
        let mut start = usize::MAX;
        breaks
            .iter()
            .map(|br| {
                let first = if start == usize::MAX { 0 } else { start + 1 };
                let words = items[first..br.position]
                    .iter()
                    .filter(|it| it.is_box())
                    .count();
                let w = prefix.segment_width(items, start, br.position).0;
                start = br.position;
                (w, words)
            })
            .collect()
    }

    fn ten_pt_words(n: usize) -> Vec<Option<f32>> {
        vec![Some(10.0); n]
    }

    #[test]
    fn issue_491_balance_evens_out_a_two_line_heading() {
        // Greedy at 50 pt: 4 words (49 pt) + 1 word (10 pt).
        let items = wrap_paragraph(&ten_pt_words(5));
        let widths = LineWidths::Uniform(50.0);
        let base = greedy(&items, &widths);
        assert_eq!(
            wrap_lines(&items, &base),
            vec![(49.0, 4), (10.0, 1)],
            "precondition"
        );
        let out =
            rebreak_for_wrap_style(&items, &widths, &base, WrapStyle::Balance, false, 2.0, &[])
                .expect("balance must re-break a 49/10 heading");
        let lines = wrap_lines(&items, &out);
        assert_eq!(lines.len(), 2, "balance keeps the line count");
        assert_eq!(
            lines.iter().map(|l| l.1).collect::<Vec<_>>(),
            vec![3, 2],
            "3 + 2 words: 36 / 23 pt"
        );
        assert_eq!(out.last().unwrap().position, base.last().unwrap().position);
    }

    #[test]
    fn issue_491_balance_leaves_long_runs_and_single_lines_alone() {
        let widths = LineWidths::Uniform(50.0);
        // 7 lines of 4 words.
        let items = wrap_paragraph(&ten_pt_words(27));
        let base = greedy(&items, &widths);
        assert_eq!(base.len(), 7, "precondition");
        assert!(rebreak_for_wrap_style(
            &items,
            &widths,
            &base,
            WrapStyle::Balance,
            false,
            2.0,
            &[]
        )
        .is_none());
        let items = wrap_paragraph(&ten_pt_words(3));
        let base = greedy(&items, &widths);
        assert_eq!(base.len(), 1, "precondition");
        assert!(rebreak_for_wrap_style(
            &items,
            &widths,
            &base,
            WrapStyle::Balance,
            false,
            2.0,
            &[]
        )
        .is_none());
    }

    #[test]
    fn issue_491_pretty_repairs_a_single_word_last_line() {
        // Greedy at 50 pt: 4 + 4 + 1 words.
        let items = wrap_paragraph(&ten_pt_words(9));
        let widths = LineWidths::Uniform(50.0);
        let base = greedy(&items, &widths);
        assert_eq!(
            wrap_lines(&items, &base)
                .iter()
                .map(|l| l.1)
                .collect::<Vec<_>>(),
            vec![4, 4, 1],
            "precondition"
        );
        let out =
            rebreak_for_wrap_style(&items, &widths, &base, WrapStyle::Pretty, false, 2.0, &[])
                .expect("pretty must repair a one-word last line");
        let lines = wrap_lines(&items, &out);
        assert_eq!(lines.len(), 3, "pretty keeps the line count");
        assert!(lines.last().unwrap().1 >= 2, "last line {lines:?}");
        assert!(
            lines.iter().all(|l| l.0 <= 50.0),
            "ragged lines fit at natural width: {lines:?}"
        );
    }

    #[test]
    fn issue_491_pretty_leaves_a_good_last_line_unchanged() {
        // 4 + 2 words: the last line is 23 / 50 pt, two words.
        let items = wrap_paragraph(&ten_pt_words(6));
        let widths = LineWidths::Uniform(50.0);
        let base = greedy(&items, &widths);
        assert_eq!(base.len(), 2, "precondition");
        assert!(
            rebreak_for_wrap_style(&items, &widths, &base, WrapStyle::Pretty, false, 2.0, &[])
                .is_none()
        );
    }

    #[test]
    fn issue_491_pretty_only_moves_the_last_four_lines() {
        // 6 full lines then a one-word last line.
        let items = wrap_paragraph(&ten_pt_words(25));
        let widths = LineWidths::Uniform(50.0);
        let base = greedy(&items, &widths);
        assert_eq!(base.len(), 7, "precondition");
        let out =
            rebreak_for_wrap_style(&items, &widths, &base, WrapStyle::Pretty, false, 2.0, &[])
                .expect("pretty must repair the last line");
        assert_eq!(out.len(), 7);
        assert_eq!(&out[..3], &base[..3], "lines before the window stay put");
        assert!(wrap_lines(&items, &out).last().unwrap().1 >= 2);
    }

    #[test]
    fn issue_491_forced_breaks_split_runs() {
        // Two headings lines separated by a forced break, each 4 + 1.
        let mut words = ten_pt_words(5);
        words.push(None);
        words.extend(ten_pt_words(5));
        let items = wrap_paragraph(&words);
        let widths = LineWidths::Uniform(50.0);
        // Greedy stops at the first forced break; K-P is what sets
        // paragraphs with `<br>`.
        let base = knuth_plass(&items, &widths, Demerits::default());
        assert_eq!(
            wrap_lines(&items, &base)
                .iter()
                .map(|l| l.1)
                .collect::<Vec<_>>(),
            vec![4, 1, 4, 1],
            "precondition"
        );
        let out =
            rebreak_for_wrap_style(&items, &widths, &base, WrapStyle::Balance, false, 2.0, &[])
                .expect("each run balances on its own");
        assert_eq!(out[1].position, base[1].position, "forced break kept");
        assert_eq!(
            wrap_lines(&items, &out)
                .iter()
                .map(|l| l.1)
                .collect::<Vec<_>>(),
            vec![3, 2, 3, 2]
        );
    }

    #[test]
    fn issue_491_justified_pretty_stays_in_tolerance() {
        // At 104 pt an 8-word line sits at r = 0.29 and a 7-word line at
        // r = 1.78, so K-P sets 8 + 8 + 1 and pretty can afford 8 + 7 + 2.
        let items = wrap_paragraph(&ten_pt_words(17));
        let widths = LineWidths::Uniform(104.0);
        let d = Demerits::default();
        let base = knuth_plass(&items, &widths, d);
        assert_eq!(
            wrap_lines(&items, &base)
                .iter()
                .map(|l| l.1)
                .collect::<Vec<_>>(),
            vec![8, 8, 1],
            "precondition"
        );
        let out = rebreak_for_wrap_style(
            &items,
            &widths,
            &base,
            WrapStyle::Pretty,
            true,
            d.tolerance,
            &[],
        )
        .expect("pretty must repair a justified one-word last line");
        assert!(wrap_lines(&items, &out).last().unwrap().1 >= 2);
        for br in &out[..out.len() - 1] {
            assert!(
                (-1.0..=d.tolerance).contains(&br.ratio),
                "justified line ratio {} outside the K-P window",
                br.ratio
            );
        }
        assert!(out[0].ratio > 0.0, "ratios are recomputed, not zeroed");
    }

    #[test]
    fn issue_491_justified_pretty_never_loosens_past_tolerance() {
        // At 50 pt a 3-word line needs r = 4.67: K-P's 4 + 4 + 1 is the
        // only justified setting, so pretty keeps it.
        let items = wrap_paragraph(&ten_pt_words(9));
        let widths = LineWidths::Uniform(50.0);
        let d = Demerits::default();
        let base = knuth_plass(&items, &widths, d);
        assert_eq!(
            wrap_lines(&items, &base).last().unwrap().1,
            1,
            "precondition"
        );
        assert!(rebreak_for_wrap_style(
            &items,
            &widths,
            &base,
            WrapStyle::Pretty,
            true,
            d.tolerance,
            &[]
        )
        .is_none());
    }

    #[test]
    fn issue_491_no_feasible_setting_keeps_the_wrap() {
        // A 60-pt word cannot fit a 50-pt measure in any setting.
        let items = wrap_paragraph(&[Some(10.0), Some(60.0), Some(10.0)]);
        let widths = LineWidths::Uniform(50.0);
        let base = greedy(&items, &widths);
        for style in [WrapStyle::Balance, WrapStyle::Pretty] {
            assert!(
                rebreak_for_wrap_style(&items, &widths, &base, style, false, 2.0, &[]).is_none()
            );
        }
    }

    /// A break inside a padded box costs the line before it `before` and
    /// the line after it `after`; a break outside costs nothing.
    #[test]
    fn break_padding_counts_on_both_sides_of_a_break() {
        // B20 G3 B20 G3 B20 + terminator; the padded box spans all three
        // words, so the two word glues (items 1 and 3) fall inside it.
        let items = wrap_paragraph(&[Some(20.0), Some(20.0), Some(20.0)]);
        let mut padding = vec![BreakPadding::default(); items.len()];
        for p in &mut padding[1..=3] {
            *p = BreakPadding {
                before: 2.0,
                after: 2.0,
            };
        }
        let prefix = Prefix::build_padded(&items, &padding);
        // First line, ending at the second glue: 20 + 3 + 20, then 2.
        assert_eq!(prefix.segment_width(&items, usize::MAX, 3).0, 45.0);
        // Middle line: 2, then 20, then 2.
        assert_eq!(prefix.segment_width(&items, 1, 3).0, 24.0);
        // Last line: 2, then 20; the terminator adds nothing.
        assert_eq!(prefix.segment_width(&items, 3, 6).0, 22.0);

        // 43 pt fit a 44 pt measure on their own; 45 do not, so the
        // padded paragraph needs a third line.
        let widths = LineWidths::Uniform(44.0);
        let plain = break_lines_padded(
            &items,
            &widths,
            &[],
            LineBreaker::Greedy,
            LineFit::Natural,
            Demerits::default(),
        );
        let padded = break_lines_padded(
            &items,
            &widths,
            &padding,
            LineBreaker::Greedy,
            LineFit::Natural,
            Demerits::default(),
        );
        let positions = |b: &[Break]| b.iter().map(|b| b.position).collect::<Vec<_>>();
        assert_eq!(positions(&plain), vec![3, 6]);
        assert_eq!(positions(&padded), vec![1, 3, 6]);
    }
}

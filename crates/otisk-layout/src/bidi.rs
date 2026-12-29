//! Issue 45 — Bidi-aware paragraph segmentation (UAX #9).
//!
//! Wraps the [`unicode_bidi`] crate so the inline-layout pipeline can:
//!
//! 1. Detect whether a paragraph contains right-to-left runs at all.
//!    Pure-LTR paragraphs short-circuit the whole bidi path so the
//!    five baseline WASM-parity fixtures (English-only) take a code
//!    path byte-identical to the pre-Issue-45 pipeline — the SHA-256
//!    gate in `tests/wasm_parity.rs` keys off this invariant.
//! 2. For mixed paragraphs, split the source into directional **runs**
//!    where each run is a maximal sub-string with a single bidi level
//!    (and therefore a single shaping direction).
//!
//! ## What this module *is*
//!
//! A thin, deterministic adapter. The [`unicode_bidi::BidiInfo::new`]
//! call is a pure function of the source string — no platform-dependent
//! tables, no allocation differences across hosts — so its output is
//! identical across native and `wasm32-unknown-unknown`. Issue 31's
//! parity gate is unaffected because the module is only consumed when
//! the paragraph has at least one RTL codepoint (the `has_rtl` guard
//! in [`segment_paragraph`]).
//!
//! ## What this module *isn't*
//!
//! It does not implement the L2 reordering step that turns a logical
//! sequence of glyphs into a visual sequence. The caller
//! (`crate::inline`) does that per-line after the K-P pipeline
//! picks break points — see the `reorder_line` helper at the bottom of
//! this module.

#![allow(clippy::cast_precision_loss)]

use unicode_bidi::{BidiInfo, Level};

/// One directional run inside a paragraph.
///
/// `start` / `end` are byte offsets into the *original* paragraph
/// string (UTF-8 safe — the bidi algorithm always honours codepoint
/// boundaries). `level` is the resolved embedding level: even levels
/// are LTR, odd levels are RTL. `is_rtl` is just `level.is_rtl()`
/// surfaced as a bool so callers don't need to import `unicode_bidi`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BidiRun {
    /// Byte offset into the paragraph where this run starts.
    pub start: usize,
    /// Byte offset (exclusive) where this run ends.
    pub end: usize,
    /// Resolved embedding level — even = LTR, odd = RTL.
    pub level: u8,
}

impl BidiRun {
    /// `true` iff this run is right-to-left.
    #[must_use]
    pub fn is_rtl(self) -> bool {
        self.level % 2 == 1
    }
}

/// Result of [`segment_paragraph`].
///
/// `pure_ltr` is the fast-path flag: when `true` the paragraph has no
/// RTL content and the caller can skip the bidi machinery entirely —
/// the returned `runs` vector contains a single LTR span covering the
/// whole input (preserved as a convenience so callers don't need a
/// separate branch). When `false`, `runs` is the segmentation in
/// **logical** order; the caller shapes each run with the matching
/// direction and reorders glyphs per-line via [`reorder_runs`].
#[derive(Clone, Debug)]
pub struct ParagraphSegments {
    /// `true` when no RTL run exists in the paragraph. The five
    /// baseline WASM-parity fixtures all have `pure_ltr == true`; the
    /// invariant is load-bearing for the SHA-256 gate.
    pub pure_ltr: bool,
    /// Directional runs in logical order — covers `[0, text.len())`
    /// with no gaps and no overlaps.
    pub runs: Vec<BidiRun>,
}

/// Run the Unicode Bidi Algorithm over `text` and produce a logical-
/// order run sequence.
///
/// The algorithm is invoked with `default_para_level = None`, which
/// makes it pick the paragraph direction from the first strong
/// character (UAX #9 P2 / P3). That choice is pure-deterministic
/// across hosts.
///
/// Empty input returns `pure_ltr = true` and an empty `runs` vector
/// (matches `has_rtl() == false`).
///
/// Callers that need the CSS cascade's `direction` property to
/// override UAX #9 P2 / P3 auto-detection (HTML/CSS Writing Modes 3
/// §2.1; the [unicode-bidi spec][unicode-bidi-html] requires the
/// containing block's `direction` to take precedence over the strong-
/// character heuristic) should call [`segment_paragraph_with_direction`]
/// instead. This function is preserved as the legacy entry-point used
/// by the in-module tests.
///
/// [unicode-bidi-html]: https://www.w3.org/TR/css-writing-modes-3/#text-direction
#[must_use]
pub fn segment_paragraph(text: &str) -> ParagraphSegments {
    segment_paragraph_with_direction(text, None)
}

/// Issue 137 — variant of [`segment_paragraph`] that consults the
/// containing block's cascaded `direction` to override UAX #9 P2 / P3
/// auto-detection.
///
/// `paragraph_direction` is the cascaded `direction` value of the
/// element that owns this inline-formatting context (the containing
/// block, typically `<p>` / `<div>`):
///
/// * `Some(Level::ltr())` (= `direction: ltr`) — forces the paragraph-
///   level to 0; embedded RTL runs (e.g. inline Hebrew / Arabic words
///   inside an English paragraph) still resolve to level 1 per UAX #9
///   X1–X10, so the run-list keeps the same logical / visual structure
///   the per-character algorithm would emit. The difference is only
///   visible when the body text *starts* with an RTL strong character:
///   the auto-detection path would pick that as the base direction,
///   while the explicit-LTR path keeps the paragraph LTR.
/// * `Some(Level::rtl())` (= `direction: rtl`) — forces the paragraph-
///   level to 1; embedded LTR runs resolve to level 2. The L2
///   reordering then places the whole paragraph in visual right-to-
///   left order even when the body text is pure-ASCII Latin.
/// * `None` — falls back to UAX #9 P2 / P3 first-strong-character
///   detection (the pre-Issue-137 behaviour). This is the path the
///   five baseline WASM-parity fixtures take; the SHA-256 gate in
///   `tests/wasm_parity.rs` keys off this invariant.
///
/// The `pure_ltr` fast-path now also keys off the resolved paragraph
/// level: an RTL-forced paragraph never short-circuits, even when the
/// body text has no RTL codepoints — otherwise the L2 reordering pass
/// downstream would never run and the visual-order assertion in the
/// `issue_137_paragraph_rtl_*` tests would fail.
#[must_use]
pub fn segment_paragraph_with_direction(
    text: &str,
    paragraph_direction: Option<Level>,
) -> ParagraphSegments {
    if text.is_empty() {
        return ParagraphSegments {
            pure_ltr: true,
            runs: Vec::new(),
        };
    }
    let info = BidiInfo::new(text, paragraph_direction);
    // Issue 137 — an explicit `direction: rtl` paragraph keeps a non-
    // pure-LTR result even when the body text has no RTL codepoints,
    // so the line builder runs the L2 reorder pass. The paragraph's
    // base level (read off the first `ParagraphInfo` — there is only
    // one because the engine never feeds U+2029 PARAGRAPH SEPARATORs
    // to this helper) is the trigger.
    let forced_rtl = info.paragraphs.first().is_some_and(|p| p.level.is_rtl());
    if !info.has_rtl() && !forced_rtl {
        // Fast path. The five baseline WASM-parity fixtures land here.
        return ParagraphSegments {
            pure_ltr: true,
            runs: vec![BidiRun {
                start: 0,
                end: text.len(),
                level: 0,
            }],
        };
    }
    // Walk `info.levels` and coalesce equal-level contiguous spans into
    // runs. `info.levels` has one entry per byte (UTF-8 continuation
    // bytes share the lead byte's level), so the run boundaries
    // we emit are always at codepoint boundaries.
    let mut runs: Vec<BidiRun> = Vec::new();
    let mut current_level: Option<u8> = None;
    let mut run_start = 0usize;
    for (i, &level) in info.levels.iter().enumerate() {
        // Skip non-codepoint boundaries (UTF-8 continuation bytes carry
        // the same level as their lead).
        if !text.is_char_boundary(i) {
            continue;
        }
        let lvl = level.number();
        match current_level {
            None => {
                current_level = Some(lvl);
                run_start = i;
            }
            Some(cur) if cur != lvl => {
                runs.push(BidiRun {
                    start: run_start,
                    end: i,
                    level: cur,
                });
                current_level = Some(lvl);
                run_start = i;
            }
            _ => {}
        }
    }
    if let Some(lvl) = current_level {
        runs.push(BidiRun {
            start: run_start,
            end: text.len(),
            level: lvl,
        });
    }
    ParagraphSegments {
        pure_ltr: false,
        runs,
    }
}

/// L2 reordering: given a set of `runs` (logical order) that together
/// cover one visual line and the maximum embedding level on that line,
/// reorder them into visual order per UAX #9 L2.
///
/// The classic O(N) algorithm: starting at the *maximum* level, reverse
/// every contiguous span at that level (and above), then drop the
/// level by one and repeat down to level 1. Even-level (LTR) spans at
/// the bottom of the recursion stay in source order.
///
/// We return the reordered run indices into `runs` (not the runs
/// themselves) so the caller can carry per-run glyph payloads alongside.
#[must_use]
pub fn reorder_runs(runs: &[BidiRun]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..runs.len()).collect();
    if runs.is_empty() {
        return order;
    }
    // Determine the maximum level on this line.
    let max_level = runs.iter().map(|r| r.level).max().unwrap_or(0);
    // For each level from max down to 1, reverse contiguous sub-ranges
    // of `order` where the corresponding run's level is >= that level.
    for lvl in (1..=max_level).rev() {
        let mut i = 0;
        while i < order.len() {
            if runs[order[i]].level >= lvl {
                let mut j = i + 1;
                while j < order.len() && runs[order[j]].level >= lvl {
                    j += 1;
                }
                order[i..j].reverse();
                i = j;
            } else {
                i += 1;
            }
        }
    }
    order
}

/// Dominant Unicode script group of a paragraph (Issue 45).
///
/// Used by the inline-layout pass to pick the K-P tolerance band per
/// the issue brief's "multi-language tolerance tuning" sub-feature.
/// We deliberately collapse the Unicode Script Property's ~150 values
/// onto the four script groups that have distinct tolerance defaults:
///
/// * **Latin** — Latin / Cyrillic / Greek / Armenian / Georgian (all
///   alphabetic scripts; tolerance 1.0).
/// * **CJK** — Han / Hiragana / Katakana / Hangul (per-character
///   variance is wider, line breaking is more permissive; tolerance 2.0).
/// * **Arabic** — Arabic / Hebrew RTL scripts; tolerance 1.0 (same as
///   Latin for now; per-script tuning lands in Phase 3).
/// * **Other** — every codepoint that doesn't classify into the above.
///   Tolerance 1.0 — the safe default.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScriptGroup {
    /// Latin / Cyrillic / Greek and the other major alphabetic scripts.
    Latin,
    /// CJK ideographs / kana / hangul.
    Cjk,
    /// Arabic / Hebrew RTL scripts.
    Arabic,
    /// Anything outside the above.
    Other,
}

impl ScriptGroup {
    /// K-P tolerance for this script group per the issue brief's
    /// per-script defaults table.
    ///
    /// CJK is the only group that gets a loose tolerance because the
    /// algorithm has to find feasible breaks in dense ideographic
    /// text where every character is a potential breakpoint and the
    /// per-character variance is wider than in alphabetic scripts.
    #[must_use]
    pub fn tolerance(self) -> f32 {
        match self {
            // Production K-P implementations (TeX, weasyprint) ship at
            // tolerance 2.0 for alphabetic scripts to keep the active
            // set populated through narrow columns. The Phase 1 K-P
            // already runs at 2.0 (see `Demerits::default` in
            // `knuth_plass.rs`); we preserve that for Latin/Arabic and
            // raise it to 3.0 for CJK so the K-P pipeline doesn't fall
            // through to greedy on dense ideographic text.
            ScriptGroup::Latin | ScriptGroup::Arabic | ScriptGroup::Other => 2.0,
            ScriptGroup::Cjk => 3.0,
        }
    }
}

/// Classify `text` by its majority Unicode block (Issue 45).
///
/// The algorithm counts codepoints per script group and returns the
/// group with the highest count, ties broken by enum order (`Latin`
/// wins on a tie). Whitespace and punctuation don't classify into any
/// alphabetic group — they're counted as `Other` but treated as
/// neutral when computing the majority. ASCII-only paragraphs always
/// return [`ScriptGroup::Latin`].
///
/// Pure function of the input; no platform-dependent choices.
#[must_use]
pub fn dominant_script(text: &str) -> ScriptGroup {
    let mut latin = 0usize;
    let mut cjk = 0usize;
    let mut arabic = 0usize;
    let mut other = 0usize;
    for ch in text.chars() {
        if ch.is_whitespace() || ch.is_ascii_punctuation() {
            continue;
        }
        match script_group_of(ch) {
            ScriptGroup::Latin => latin += 1,
            ScriptGroup::Cjk => cjk += 1,
            ScriptGroup::Arabic => arabic += 1,
            ScriptGroup::Other => other += 1,
        }
    }
    // Ties favour the alphabetic / RTL groups before falling back to
    // `Other`. The exhaustive comparison is more readable as an
    // explicit chain than as a `max_by_key` over a `[(group, count)]`
    // tuple slice.
    let mut best = (ScriptGroup::Latin, 0usize);
    for (g, c) in [
        (ScriptGroup::Latin, latin),
        (ScriptGroup::Cjk, cjk),
        (ScriptGroup::Arabic, arabic),
        (ScriptGroup::Other, other),
    ] {
        if c > best.1 {
            best = (g, c);
        }
    }
    best.0
}

/// Classify a single codepoint into one of the four script groups.
///
/// Ranges per Unicode 15.0 §22 ("Code Charts"); we deliberately bucket
/// related scripts (e.g. Greek + Cyrillic into Latin) instead of
/// distinguishing every Unicode block. The K-P tolerance dial only
/// has four levels and the broader buckets keep the lookup cheap.
fn script_group_of(ch: char) -> ScriptGroup {
    let cp = ch as u32;
    match cp {
        // Basic Latin + Latin-1 Supplement + Latin Extended A/B + IPA
        // Extensions. ASCII alphabetic falls here directly.
        0x0041..=0x007A | 0x00C0..=0x024F | 0x1E00..=0x1EFF => ScriptGroup::Latin,
        // Greek + Cyrillic + Armenian + Georgian — alphabetic non-Latin
        // scripts that share Latin's tolerance band per the issue brief.
        0x0370..=0x03FF | 0x0400..=0x04FF | 0x0500..=0x052F | 0x0530..=0x058F | 0x10A0..=0x10FF => {
            ScriptGroup::Latin
        }
        // Hebrew + Arabic + Arabic Supplement + Arabic Extended-A.
        0x0590..=0x05FF | 0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF => {
            ScriptGroup::Arabic
        }
        // CJK Unified Ideographs (BMP) + Hiragana + Katakana + Hangul
        // Syllables + CJK Compatibility + CJK Extension A.
        0x4E00..=0x9FFF
        | 0x3040..=0x309F
        | 0x30A0..=0x30FF
        | 0xAC00..=0xD7AF
        | 0x3400..=0x4DBF
        | 0xF900..=0xFAFF => ScriptGroup::Cjk,
        // CJK Extension B+ in the supplementary planes.
        0x20000..=0x2FFFF => ScriptGroup::Cjk,
        _ => ScriptGroup::Other,
    }
}

/// Convert a `unicode_bidi::Level` into the engine's `u8` representation.
///
/// Kept as a top-level helper so consumers can write `level_u8(lvl)`
/// without having to import `Level` themselves — the bidi crate is
/// otherwise an implementation detail.
#[must_use]
#[allow(dead_code)] // Convenience helper; kept for downstream consumers.
pub fn level_u8(level: Level) -> u8 {
    level.number()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pure_ltr_short_circuits() {
        let segs = segment_paragraph("Hello, world!");
        assert!(segs.pure_ltr);
        assert_eq!(segs.runs.len(), 1);
        assert_eq!(segs.runs[0].start, 0);
        assert_eq!(segs.runs[0].end, "Hello, world!".len());
        assert!(!segs.runs[0].is_rtl());
    }

    #[test]
    fn empty_paragraph_is_pure_ltr() {
        let segs = segment_paragraph("");
        assert!(segs.pure_ltr);
        assert!(segs.runs.is_empty());
    }

    #[test]
    fn mixed_en_ar_produces_multiple_runs() {
        // "Hello " (LTR) + "العالم" (RTL Arabic).
        let text = "Hello العالم";
        let segs = segment_paragraph(text);
        assert!(!segs.pure_ltr, "mixed EN+AR must trigger the bidi path");
        assert!(
            segs.runs.len() >= 2,
            "expected at least 2 runs, got {:?}",
            segs.runs
        );
        // First run is LTR ("Hello ").
        assert!(!segs.runs[0].is_rtl());
        // Some later run is RTL (Arabic).
        assert!(segs.runs.iter().any(|r| r.is_rtl()));
        // Runs cover the entire source.
        assert_eq!(segs.runs.first().unwrap().start, 0);
        assert_eq!(segs.runs.last().unwrap().end, text.len());
    }

    #[test]
    fn runs_are_contiguous_and_non_overlapping() {
        let text = "Hello العالم world";
        let segs = segment_paragraph(text);
        for w in segs.runs.windows(2) {
            assert_eq!(w[0].end, w[1].start, "runs must be contiguous");
        }
    }

    #[test]
    fn reorder_runs_pure_ltr_is_identity() {
        let runs = vec![
            BidiRun {
                start: 0,
                end: 5,
                level: 0,
            },
            BidiRun {
                start: 5,
                end: 10,
                level: 0,
            },
        ];
        assert_eq!(reorder_runs(&runs), vec![0, 1]);
    }

    #[test]
    fn reorder_runs_mixed_reverses_rtl_spans() {
        // LTR + RTL + LTR — the RTL run sits between two LTR runs.
        // Visual order: LTR, RTL (reversed in itself), LTR.
        let runs = vec![
            BidiRun {
                start: 0,
                end: 5,
                level: 0,
            },
            BidiRun {
                start: 5,
                end: 10,
                level: 1,
            },
            BidiRun {
                start: 10,
                end: 15,
                level: 0,
            },
        ];
        let order = reorder_runs(&runs);
        // The RTL run remains between the two LTR runs in visual
        // order (the L2 algorithm only reverses *contiguous* spans at
        // the given level; a single RTL run between two LTR runs
        // visually stays in place — only its internal glyphs reverse).
        assert_eq!(order, vec![0, 1, 2]);
    }

    #[test]
    fn dominant_script_ascii_is_latin() {
        assert_eq!(dominant_script("Hello, world!"), ScriptGroup::Latin);
    }

    #[test]
    fn dominant_script_cjk_majority() {
        // 5 CJK ideographs + 2 ASCII letters → CJK wins.
        assert_eq!(dominant_script("こんにちは ab"), ScriptGroup::Cjk);
    }

    #[test]
    fn dominant_script_arabic_majority() {
        // Pure Arabic letters → Arabic.
        assert_eq!(dominant_script("السلام عليكم"), ScriptGroup::Arabic);
    }

    #[test]
    fn tolerance_per_group() {
        // CJK gets the loose tolerance; everything else stays at 2.0
        // (the Phase 1 K-P default, which keeps the existing fixtures
        // byte-identical).
        assert!((ScriptGroup::Latin.tolerance() - 2.0).abs() < f32::EPSILON);
        assert!((ScriptGroup::Arabic.tolerance() - 2.0).abs() < f32::EPSILON);
        assert!((ScriptGroup::Other.tolerance() - 2.0).abs() < f32::EPSILON);
        assert!((ScriptGroup::Cjk.tolerance() - 3.0).abs() < f32::EPSILON);
    }

    /// Issue 137 — `direction: rtl` (passed as `Some(Level::rtl())`)
    /// forces the paragraph base level to 1 (RTL) even when the body
    /// text contains no RTL codepoints. The pre-Issue-137 path
    /// (`default_para_level = None`) would auto-detect LTR for
    /// pure-Latin input; the override path must keep the paragraph
    /// RTL so the L2 reorder pass downstream renders the line in
    /// visual right-to-left order.
    #[test]
    fn issue_137_paragraph_rtl_direction_overrides_uax9_detection() {
        // Pure-Latin body text — UAX #9 first-strong-character P2 / P3
        // would resolve this paragraph to LTR. The cascade override
        // pins it to RTL. UAX #9 X1–X10 then push the Latin
        // codepoints to level 2 (an even level — LTR within an RTL
        // paragraph), so the *run* level is 2 while the *paragraph*
        // base level remains 1 (odd — RTL).
        let text = "Hello world";
        let segs = segment_paragraph_with_direction(text, Some(Level::rtl()));
        assert!(
            !segs.pure_ltr,
            "direction: rtl must defeat the pure-LTR fast path even \
             with Latin-only body text — got pure_ltr=true, runs={:?}",
            segs.runs
        );
        assert_eq!(segs.runs.first().unwrap().start, 0);
        assert_eq!(segs.runs.last().unwrap().end, text.len());
        // The paragraph base level read off `BidiInfo::paragraphs[0]`
        // is the load-bearing assertion: it pins the line builder's
        // "RTL-first" placement (line origin at the right margin).
        // The run-level check above only tests UAX #9 X1–X10's local
        // resolution; the *paragraph* level is what the override
        // controls.
        let info = BidiInfo::new(text, Some(Level::rtl()));
        assert!(
            info.paragraphs.first().is_some_and(|p| p.level.is_rtl()),
            "RTL override must pin the paragraph base level to RTL — \
             got paragraphs={:?}",
            info.paragraphs
        );
        // Sanity: feeding the same text through the original
        // `segment_paragraph` (auto-detection) still resolves to LTR;
        // this confirms the override is the only thing flipping the
        // base direction.
        let auto = segment_paragraph(text);
        assert!(
            auto.pure_ltr,
            "auto-detection on pure-Latin text must still resolve to LTR"
        );
    }

    /// Issue 137 — `direction: ltr` (passed as `Some(Level::ltr())`)
    /// keeps the paragraph base level at 0 even when the body text
    /// starts with RTL strong characters. UAX #9 X1–X10 still
    /// resolves the embedded Hebrew / Arabic codepoints to level 1
    /// (per-run RTL handling inside an LTR paragraph), so the run
    /// list contains an LTR-base paragraph with embedded level-1
    /// runs.
    #[test]
    fn issue_137_paragraph_ltr_with_rtl_text_obeys_cascade() {
        // Pure-Hebrew body text — UAX #9 first-strong-character P2 /
        // P3 would resolve this paragraph to RTL (paragraph level 1).
        // The cascade override pins it to LTR (paragraph level 0); the
        // embedded Hebrew run still gets level 1 from X1–X10 so the
        // run is shaped right-to-left, but the *paragraph* origin sits
        // at the left margin (the line builder reads the paragraph
        // level off the bidi run-list to position the visual line).
        let hebrew = "\u{05E9}\u{05DC}\u{05D5}\u{05DD}"; // "שלום" (peace)
        let segs = segment_paragraph_with_direction(hebrew, Some(Level::ltr()));
        assert!(
            !segs.pure_ltr,
            "Hebrew body text must produce a non-pure-LTR segmentation \
             so the run-list carries the RTL embedded run — got \
             pure_ltr=true, runs={:?}",
            segs.runs
        );
        // The embedded Hebrew run is at level 1 (per UAX #9 X1–X10
        // applied on top of a level-0 paragraph). The auto-detection
        // path would put it at level 1 too — but the difference is
        // that here the *paragraph* level is 0 (the line builder
        // places the line's left edge at the paragraph origin).
        assert!(
            segs.runs.iter().any(|r| r.is_rtl()),
            "the Hebrew run must carry an RTL embedding level even \
             inside an LTR-forced paragraph — got {:?}",
            segs.runs
        );
        // Sanity comparison against UAX #9 auto-detection: with no
        // override, the same body text resolves the paragraph base to
        // RTL — proving the override path is what's keeping the
        // paragraph LTR in the test above.
        let auto = BidiInfo::new(hebrew, None);
        assert!(
            auto.paragraphs.first().is_some_and(|p| p.level.is_rtl()),
            "UAX #9 auto-detection on pure-Hebrew text must resolve \
             paragraph level to RTL — the override path is what \
             keeps it LTR in the assertion above"
        );
        // And with the LTR override, the paragraph base level is 0.
        let forced = BidiInfo::new(hebrew, Some(Level::ltr()));
        assert!(
            forced.paragraphs.first().is_some_and(|p| !p.level.is_rtl()),
            "explicit LTR override must keep the paragraph base \
             level at 0 — got {:?}",
            forced.paragraphs
        );
    }

    #[test]
    fn reorder_runs_two_adjacent_rtl_runs_swap() {
        // Two adjacent RTL runs followed by an LTR run — L2 reverses
        // the contiguous level-1 span.
        let runs = vec![
            BidiRun {
                start: 0,
                end: 5,
                level: 1,
            },
            BidiRun {
                start: 5,
                end: 10,
                level: 1,
            },
            BidiRun {
                start: 10,
                end: 15,
                level: 0,
            },
        ];
        let order = reorder_runs(&runs);
        assert_eq!(order, vec![1, 0, 2]);
    }
}

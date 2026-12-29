//! Issue 352 — ČSN 01 6910 §C smart-dash + ellipsis substitution.
//!
//! Opt-in substitution of a handful of ASCII punctuation patterns to
//! their typographically-correct Unicode forms, applied to text content
//! **before** shaping / line-breaking so the substituted glyphs shape and
//! break exactly like the characters an author typed by hand. Companion
//! to the Issue 351 smart-quote pass ([`crate::smart_quotes`]) — the
//! two run from the same flatten post-pass and compose freely.
//!
//! # Substitutions
//!
//! Per ČSN 01 6910 (*Úprava dokumentů zpracovaných textovými procesory*)
//! §C and the Unicode names:
//!
//! | Pattern                          | Result              | Codepoint(s)        | Note |
//! |----------------------------------|---------------------|---------------------|------|
//! | `...` (three ASCII dots)         | `…`                 | U+2026              | HORIZONTAL ELLIPSIS — universal |
//! | ` - ` (space hyphen space)       | ` – `               | U+2013 (spaces kept)| EN DASH — the Czech *pomlčka* (parenthetical / dialogue) |
//! | `<digit>-<digit>` (`5-10`)       | `<digit>–<digit>`   | U+2013 (no spaces)  | EN DASH — numeric range |
//! | `<num> x <num>` (`3 x 4`)        | `<num> × <num>`     | U+00D7              | MULTIPLICATION SIGN (low priority) |
//!
//! # What is left alone
//!
//! * **Compound-word hyphens** (`Praha-východ`, `bude-li`) — a hyphen
//!   between two *letters* is a *spojovník* (U+002D HYPHEN-MINUS), not a
//!   dash, so it stays verbatim. Only a *spaced* hyphen and a hyphen
//!   between two *digits* convert.
//! * A bare `x` not flanked by digits (multiplication only fires between
//!   numbers).
//!
//! # Cross-run state (Issue 405)
//!
//! Like the smart-quote pass, the dash pass threads a [`SmartDashState`]
//! across the text runs of one paragraph so a hyphen's *left* context
//! survives inline-element boundaries: in `text <em>- bar</em>` the
//! hyphen opens the `<em>` run, but the threaded `prev` (the space ending
//! the previous run) still qualifies it as a spaced *pomlčka*. Paragraph
//! start (`prev == None`) also counts as a dash-permitting left context,
//! so the ČSN dialogue dash opening a speech line (`<p>- Ano,</p>`) →
//! `– Ano,`. The *right* edge stays run-local: a hyphen that ends a run
//! (`text -</em> more`) sees no lookahead into the following run and is
//! deliberately left as an ASCII hyphen (left-context-only threading,
//! mirroring the smart-quote loop's scope).
//!
//! # Idempotence / parity
//!
//! The pass only ever rewrites the ASCII bytes that form a trigger
//! pattern; a `–` (U+2013) or `…` (U+2026) already present in the source
//! is never matched, so re-running the pass — or running it over text
//! that already uses real dashes / ellipses — never double-converts. When
//! the caller leaves the feature off (the default) the run is not touched
//! at all and output stays byte-identical to the pre-Issue-352 baseline
//! (the WASM-parity fixtures rely on this).

/// U+2026 HORIZONTAL ELLIPSIS — replaces three ASCII dots.
const ELLIPSIS: char = '\u{2026}';
/// U+2013 EN DASH — the Czech *pomlčka* (spaced parenthetical + ranges).
const EN_DASH: char = '\u{2013}';
/// U+00D7 MULTIPLICATION SIGN — `<num> x <num>`.
const TIMES: char = '\u{00D7}';

/// `true` when this run contains at least one byte that could begin a
/// trigger pattern: an ASCII dot, an ASCII hyphen, or an ASCII `x`. The
/// fast path returns the run untouched otherwise so a dash-free paragraph
/// pays only one scan.
fn has_trigger(text: &str) -> bool {
    text.bytes().any(|b| b == b'.' || b == b'-' || b == b'x')
}

/// Left-context state threaded across the text runs of one paragraph so
/// a hyphen that opens a [`crate::box_tree::Box::Text`] run still sees
/// the character that ended the previous run (Issue 405). Mirrors
/// [`crate::smart_quotes::SmartQuoteState`], which the same flatten
/// post-pass loop threads for the quote substitution.
///
/// `Default` (the start-of-paragraph state) reports "previous character
/// was nothing" — which the spaced-dash rule treats as a dash-permitting
/// left context, so the ČSN dialogue dash opening a paragraph (`- Ano,`)
/// converts.
#[derive(Clone, Copy, Debug, Default)]
pub struct SmartDashState {
    /// The last character emitted by the previous run of the paragraph,
    /// or `None` at the very start of the paragraph. The hyphen rules'
    /// `prev` context falls back to this at a run's first character.
    prev: Option<char>,
}

impl SmartDashState {
    /// A fresh start-of-paragraph state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

/// Apply the Issue 352 smart-dash + ellipsis substitutions to `text`,
/// threading `state` so a hyphen's left context survives run boundaries
/// (Issue 405).
///
/// Returns the rewritten string. With no trigger byte present the input
/// is returned unchanged (`state` still advances its `prev` character so
/// a following run sees the right context). Only the ASCII bytes forming
/// a recognised pattern are rewritten; everything else — including dashes
/// / ellipses already present — passes through verbatim, so the pass is
/// idempotent.
#[must_use]
pub fn substitute_run(text: &str, state: &mut SmartDashState) -> String {
    if !has_trigger(text) {
        // Fast path: still advance `prev` to the run's last char so a
        // following run's hyphen sees the right left context (exactly
        // like the smart-quote fast path).
        if let Some(last) = text.chars().last() {
            state.prev = Some(last);
        }
        return text.to_string();
    }

    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;

    while i < chars.len() {
        let c = chars[i];

        // --- Ellipsis: exactly three (or more) consecutive ASCII dots.
        // A run of `.` collapses in groups of three to one ellipsis each;
        // leftover one or two dots stay literal (`..` is not an ellipsis).
        if c == '.' {
            let mut dots = 0;
            while i + dots < chars.len() && chars[i + dots] == '.' {
                dots += 1;
            }
            if dots >= 3 {
                for _ in 0..(dots / 3) {
                    out.push(ELLIPSIS);
                }
                for _ in 0..(dots % 3) {
                    out.push('.');
                }
                i += dots;
                continue;
            }
            // Fewer than three: emit verbatim, fall through.
            out.push(c);
            i += 1;
            continue;
        }

        // --- Hyphen handling.
        if c == '-' {
            // The char preceding this hyphen is the last one already
            // emitted (every input char is pushed verbatim or substituted,
            // so `out`'s tail tracks the source position). At the very
            // start of the run fall back to the threaded cross-run state
            // (Issue 405); `None` therefore means start of *paragraph*.
            let prev = out.chars().last().or(state.prev);
            // Right edge stays run-local: `None` at the end of the run —
            // a hyphen split off its right context (`text -</em> more`)
            // is deliberately left unconverted (left-context-only scope).
            let next = chars.get(i + 1).copied();

            // Numeric range: `<digit>-<digit>` → en dash, no spaces.
            if prev.is_some_and(|p| p.is_ascii_digit()) && next.is_some_and(|n| n.is_ascii_digit())
            {
                out.push(EN_DASH);
                i += 1;
                continue;
            }

            // Parenthetical pomlčka: ` - ` (space, hyphen, space) → ` – `.
            // The flanking spaces are kept; only the hyphen converts.
            // Paragraph start (`prev == None`) counts as a dash-permitting
            // left context: the ČSN 01 6910 dialogue convention opens a
            // speech line with a dash, so a paragraph-initial `- ` →
            // `– ` (Issue 405).
            if prev.is_none_or(|p| p.is_ascii_whitespace())
                && next.is_some_and(|n| n.is_ascii_whitespace())
            {
                out.push(EN_DASH);
                i += 1;
                continue;
            }

            // Otherwise a spojovník (compound hyphen `Praha-východ`,
            // `bude-li`) or any other hyphen: leave verbatim.
            out.push(c);
            i += 1;
            continue;
        }

        // --- Multiplication sign: `<num> x <num>` → `<num> × <num>`.
        // Fire only on an isolated lowercase `x` flanked by ` ` with a
        // digit on the far side of each space (`3 x 4`). Keep the spaces.
        if c == 'x' && chars.get(i + 1).copied() == Some(' ') && i >= 2 && chars[i - 1] == ' ' {
            let left_digit = chars
                .get(i - 2)
                .copied()
                .is_some_and(|d| d.is_ascii_digit());
            let right_digit = chars
                .get(i + 2)
                .copied()
                .is_some_and(|d| d.is_ascii_digit());
            if left_digit && right_digit {
                out.push(TIMES);
                i += 1;
                continue;
            }
        }

        out.push(c);
        i += 1;
    }

    // Advance the cross-run context to this run's last emitted char so the
    // next run of the paragraph sees the right left context (Issue 405).
    if let Some(last) = out.chars().last() {
        state.prev = Some(last);
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One-shot helper: substitute a single run with a fresh
    /// (start-of-paragraph) state — the pre-Issue-405 call shape.
    fn sd(text: &str) -> String {
        let mut st = SmartDashState::new();
        substitute_run(text, &mut st)
    }

    #[test]
    fn ellipsis_three_dots() {
        // `...` → U+2026.
        let got = sd("Wait...");
        assert_eq!(got, "Wait\u{2026}", "got {got:?}");
        assert!(got.contains(ELLIPSIS));
        assert!(!got.contains('.'));
    }

    #[test]
    fn ellipsis_two_dots_unchanged() {
        // Fewer than three dots stays literal.
        let got = sd("a..b");
        assert_eq!(got, "a..b");
    }

    #[test]
    fn spaced_hyphen_to_en_dash_keeps_spaces() {
        // ` - ` → ` – ` (U+2013), the surrounding spaces preserved.
        let got = sd("slovo - slovo");
        let want: String = "slovo "
            .chars()
            .chain([EN_DASH])
            .chain(" slovo".chars())
            .collect();
        assert_eq!(got, want, "got {got:?}");
        assert!(got.contains(EN_DASH));
        // Spaces on both sides of the dash are kept.
        let bytes: Vec<char> = got.chars().collect();
        let dash_pos = bytes.iter().position(|&c| c == EN_DASH).unwrap();
        assert_eq!(bytes[dash_pos - 1], ' ');
        assert_eq!(bytes[dash_pos + 1], ' ');
    }

    #[test]
    fn numeric_range_to_en_dash_no_spaces() {
        // `5-10` → `5–10` (U+2013), no spaces introduced.
        let got = sd("5-10");
        let want: String = "5".chars().chain([EN_DASH]).chain("10".chars()).collect();
        assert_eq!(got, want, "got {got:?}");
        assert!(!got.contains(' '));
        // Year range too.
        assert_eq!(
            sd("1995-1996"),
            "1995"
                .chars()
                .chain([EN_DASH])
                .chain("1996".chars())
                .collect::<String>()
        );
    }

    #[test]
    fn compound_word_hyphen_unchanged() {
        // `<letter>-<letter>` is a spojovník (U+002D) — left verbatim.
        assert_eq!(sd("Praha-východ"), "Praha-východ");
        assert_eq!(sd("bude-li"), "bude-li");
        // No en dash leaked in.
        assert!(!sd("Praha-východ").contains(EN_DASH));
    }

    #[test]
    fn multiplication_sign_between_numbers() {
        // `3 x 4` → `3 × 4` (U+00D7), spaces kept.
        let got = sd("3 x 4");
        let want: String = "3 ".chars().chain([TIMES]).chain(" 4".chars()).collect();
        assert_eq!(got, want, "got {got:?}");
        // A bare ` x ` not flanked by digits is untouched.
        assert_eq!(sd("a x b"), "a x b");
    }

    #[test]
    fn idempotent_second_pass() {
        // Running the substitution twice equals running it once: the
        // already-converted en dash / ellipsis is never re-matched.
        let once = sd("od 5-10 km - tak... 3 x 4");
        let twice = sd(&once);
        assert_eq!(once, twice, "once {once:?}");
    }

    #[test]
    fn already_unicode_not_double_converted() {
        // Source that already uses real dashes / ellipsis passes through.
        let input: String = "5"
            .chars()
            .chain([EN_DASH])
            .chain("10 a".chars())
            .chain([ELLIPSIS])
            .collect();
        assert_eq!(sd(&input), input);
    }

    // ---- Issue 405 -----------------------------------------------------

    #[test]
    fn issue_405_paragraph_initial_dialogue_dash() {
        // (a) ČSN 01 6910 dialogue convention: a paragraph opening with
        // `- ` (hyphen + space) is the dialogue *pomlčka* — `prev == None`
        // at paragraph start counts as the left flanking space.
        let got = sd("- Ano, řekl.");
        let want: String = [EN_DASH]
            .iter()
            .copied()
            .chain(" Ano, řekl.".chars())
            .collect();
        assert_eq!(got, want, "got {got:?}");
        assert!(got.starts_with(EN_DASH), "got {got:?}");
        assert!(!got.contains('-'), "got {got:?}");
    }

    #[test]
    fn issue_405_spaced_hyphen_left_context_across_runs() {
        // (b) `text <em>- bar</em>` — the hyphen opens the second run; the
        // space ending the first run is threaded via `state.prev`, so the
        // spaced-dash rule fires. The first run here has no trigger byte,
        // so this also pins the fast path advancing `prev`.
        let mut st = SmartDashState::new();
        let r1 = substitute_run("foo ", &mut st);
        let r2 = substitute_run("- bar", &mut st);
        assert_eq!(r1, "foo ");
        let want2: String = [EN_DASH].iter().copied().chain(" bar".chars()).collect();
        assert_eq!(r2, want2, "got {r2:?}");
    }

    #[test]
    fn issue_405_numeric_range_left_context_across_runs() {
        // (b, range flavour) `5</em>-10` — the left digit lives in the
        // previous run (which DOES take the substitution loop, pinning the
        // slow path advancing `prev` too).
        let mut st = SmartDashState::new();
        let r1 = substitute_run("od 5", &mut st);
        let r2 = substitute_run("-10", &mut st);
        assert_eq!(r1, "od 5");
        let want2: String = [EN_DASH].iter().copied().chain("10".chars()).collect();
        assert_eq!(r2, want2, "got {r2:?}");
    }

    #[test]
    fn issue_405_right_edge_split_pinned_unconverted() {
        // (c) Chosen scope: left-context-only threading (mirroring the
        // smart-quote loop). A hyphen that ENDS a run (`text -</em> more`)
        // has no lookahead into the following run and deliberately stays
        // an ASCII hyphen.
        let mut st = SmartDashState::new();
        let r1 = substitute_run("text -", &mut st);
        let r2 = substitute_run(" more", &mut st);
        assert_eq!(r1, "text -", "right-edge hyphen is pinned unconverted");
        assert_eq!(r2, " more");
        assert!(!r1.contains(EN_DASH));
    }

    #[test]
    fn issue_405_run_initial_compound_hyphen_unchanged() {
        // (d) A run-initial hyphen followed by a word char is still a
        // spojovník: paragraph-initial `-li` and a `bude</em>-li` split
        // both keep the ASCII hyphen (the letter on the right blocks the
        // spaced-dash rule; the letter / paragraph start on the left
        // blocks the range rule).
        assert_eq!(sd("-li"), "-li");

        let mut st = SmartDashState::new();
        let r1 = substitute_run("bude", &mut st);
        let r2 = substitute_run("-li", &mut st);
        assert_eq!(r1, "bude");
        assert_eq!(r2, "-li");
        assert!(!r2.contains(EN_DASH));
    }

    #[test]
    fn issue_405_idempotent_converted_output() {
        // (e) Converted output through a second pass — single-run AND
        // split across runs — is byte-identical (WASM-parity baseline).
        let once = sd("- Ano, řekl.");
        let twice = sd(&once);
        assert_eq!(once, twice, "once {once:?}");

        let mut st = SmartDashState::new();
        let r1 = substitute_run("foo ", &mut st);
        let r2 = substitute_run("- bar", &mut st);
        let mut st2 = SmartDashState::new();
        let r1b = substitute_run(&r1, &mut st2);
        let r2b = substitute_run(&r2, &mut st2);
        assert_eq!(r1, r1b);
        assert_eq!(r2, r2b);
    }
}

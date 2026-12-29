//! Issue 351 — ČSN 01 6910 smart-quote substitution.
//!
//! Opt-in, locale-aware substitution of straight ASCII quotes (`"` and
//! `'`) to their typographically-correct Unicode forms, applied to text
//! content **before** shaping / line-breaking so the substituted glyphs
//! shape and hang (Issue 308 hanging-punctuation) exactly like quotes the
//! author typed by hand.
//!
//! # Czech forms (the priority locale)
//!
//! Per ČSN 01 6910 (*Úprava dokumentů zpracovaných textovými procesory*)
//! and the Unicode names:
//!
//! | Role                       | Glyph | Codepoint | Unicode name                      |
//! |----------------------------|-------|-----------|-----------------------------------|
//! | Double opening (low)       | „     | U+201E    | DOUBLE LOW-9 QUOTATION MARK        |
//! | Double closing (high-left) | “     | U+201C    | LEFT DOUBLE QUOTATION MARK         |
//! | Single/inner opening (low) | ‚     | U+201A    | SINGLE LOW-9 QUOTATION MARK        |
//! | Single/inner closing       | ‘     | U+2018    | LEFT SINGLE QUOTATION MARK         |
//! | Apostrophe (contraction)   | ’     | U+2019    | RIGHT SINGLE QUOTATION MARK        |
//!
//! Czech double quotes are therefore `„…“` (low-open, high-LEFT-close) and
//! inner single quotes `‚…‘`. A straight `'` between two word characters
//! is an apostrophe (`’`, U+2019), not a quote.
//!
//! # English forms (low priority, per the plan's optional `en` design)
//!
//! `"…"` (U+201C … U+201D) and `'…'` (U+2018 … U+2019).
//!
//! # Open vs. close detection
//!
//! An *opening* quote is one that follows the start of text, whitespace,
//! or an opening bracket / dash; a *closing* quote follows a letter,
//! digit, or other "word-trailing" punctuation. The decision is made on
//! the character immediately *preceding* the straight quote, which is why
//! the transform threads a [`SmartQuoteState`] across segment boundaries —
//! a quote that opens a `<p>"<em>word</em>"</p>` paragraph sits in a
//! different [`crate::box_tree::Box::Text`] run than the word it precedes.
//!
//! # Idempotence / parity
//!
//! The transform only ever rewrites the ASCII `"` / `'` bytes; real Czech
//! quotes (`„` / `“` / `‚` / `‘` / `’`) that a document already contains
//! pass through untouched, so re-running the pass — or running it over
//! czech-book.html's hand-typed `„…“` — never double-converts. When the
//! caller leaves the feature off (the default) the segment text is not
//! touched at all and output stays byte-identical to the pre-Issue-351
//! baseline (the WASM-parity fixtures rely on this).

use crate::Lang;

/// The four quote glyphs + apostrophe a locale substitutes straight
/// quotes to. `None` for a locale we don't smart-quote (the run is left
/// verbatim).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct QuoteSet {
    /// Double opening quote.
    double_open: char,
    /// Double closing quote.
    double_close: char,
    /// Single / inner opening quote.
    single_open: char,
    /// Single / inner closing quote.
    single_close: char,
    /// Apostrophe used for in-word contractions.
    apostrophe: char,
}

impl QuoteSet {
    /// Czech (ČSN 01 6910): `„…“` / `‚…‘`, apostrophe `’`.
    const CZECH: QuoteSet = QuoteSet {
        double_open: '\u{201E}',  // „
        double_close: '\u{201C}', // “
        single_open: '\u{201A}',  // ‚
        single_close: '\u{2018}', // ‘
        apostrophe: '\u{2019}',   // ’
    };

    /// English: `“…”` / `‘…’`, apostrophe `’`.
    const ENGLISH: QuoteSet = QuoteSet {
        double_open: '\u{201C}',  // “
        double_close: '\u{201D}', // ”
        single_open: '\u{2018}',  // ‘
        single_close: '\u{2019}', // ’
        apostrophe: '\u{2019}',   // ’
    };

    /// The substitution set for `lang`, or `None` for a locale we leave
    /// verbatim. Czech is the only ČSN priority; English is the optional
    /// extra from the plan. German / French use guillemets / other
    /// conventions we deliberately don't auto-apply yet, so they return
    /// `None` (their text is left exactly as authored — parity-safe).
    fn for_lang(lang: Option<Lang>) -> Option<QuoteSet> {
        match lang {
            Some(Lang::Czech) => Some(QuoteSet::CZECH),
            Some(Lang::EnglishUS | Lang::EnglishGB) => Some(QuoteSet::ENGLISH),
            _ => None,
        }
    }
}

/// Running open/close + nesting context threaded across the text runs of
/// one paragraph so a quote that straddles a [`crate::box_tree::Box::Text`]
/// boundary still resolves to the correct opening / closing form.
///
/// `Default` (the start-of-paragraph state) reports "previous character was
/// nothing" — the first quote in a paragraph is therefore an *opening*
/// quote — and "no quote currently open".
#[derive(Clone, Copy, Debug, Default)]
pub struct SmartQuoteState {
    /// The last non-substituted character emitted so far, or `None` at
    /// the very start of the paragraph. Open/close detection keys off
    /// this.
    prev: Option<char>,
    /// How many double quotes are currently open (0 or 1 in practice —
    /// Czech doesn't nest doubles, but a malformed source could).
    double_depth: u32,
    /// How many single/inner quotes are currently open.
    single_depth: u32,
}

impl SmartQuoteState {
    /// A fresh start-of-paragraph state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

/// `true` when a straight quote sitting after `prev` should be treated as
/// an *opening* quote. Opening context = start of text, whitespace, or an
/// opening bracket / dash; everything else (letters, digits, closing
/// brackets, sentence punctuation) is a closing context.
///
/// Issue 400: the "opening quote already present (nested)" test is
/// locale-aware. The glyphs that count as *opening* differ per locale —
/// Czech closes with U+201C / U+2018, the very codepoints English *opens*
/// with — so the check consults the active [`QuoteSet`] instead of a
/// hardcoded list. After an opening quote of the active set the context is
/// opening; after a closing quote of the active set it is closing.
fn is_opening_context(prev: Option<char>, set: QuoteSet) -> bool {
    match prev {
        None => true,
        Some(c) => {
            c.is_whitespace()
                // opening quotes of the active locale already present (nested)
                || c == set.double_open
                || c == set.single_open
                || matches!(
                    c,
                    // opening brackets / braces
                    '(' | '[' | '{' | '<'
                    // locale-independent opening guillemet
                    | '\u{00AB}'
                    // dashes that introduce quoted speech
                    | '\u{2013}' | '\u{2014}' | '\u{2012}'
                )
        }
    }
}

/// `true` when `c` is a "word" character — a letter or digit. A straight
/// `'` flanked by word characters on *both* sides is an apostrophe
/// (contraction), not a quote.
fn is_word_char(c: char) -> bool {
    c.is_alphanumeric()
}

/// Apply locale-aware smart-quote substitution to `text`, threading
/// `state` so multi-run paragraphs resolve open/close across boundaries.
///
/// Returns the rewritten string. When `lang` has no substitution set the
/// input is returned unchanged (and `state` only advances its `prev`
/// character so a following run in a smart-quoted language still sees the
/// right context). The straight quotes are the *only* bytes ever rewritten;
/// all other text — including any Czech quotes already present — passes
/// through verbatim, so the pass is idempotent.
#[must_use]
pub fn substitute_run(text: &str, lang: Option<Lang>, state: &mut SmartQuoteState) -> String {
    // Fast path: nothing to do for a locale we don't smart-quote. Still
    // advance `prev` to the last char so a following run in a smart-quoted
    // language sees the right context.
    //
    // A smart-quoted run *without* straight quotes still goes through the
    // loop below (Issue 400): hand-typed quotes of the active set must bump
    // the nesting depths so a straight quote in a *later* run of the same
    // paragraph closes correctly. The loop leaves such text byte-identical.
    let Some(set) = QuoteSet::for_lang(lang) else {
        if let Some(last) = text.chars().last() {
            state.prev = Some(last);
        }
        return text.to_string();
    };

    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());

    for (i, &c) in chars.iter().enumerate() {
        match c {
            '"' => {
                // Record the chosen glyph as `prev` so the next char sees
                // the right context: opening context follows an opening
                // quote, closing context follows a closing quote.
                let chosen = if is_opening_context(state.prev, set) {
                    state.double_depth = state.double_depth.saturating_add(1);
                    set.double_open
                } else {
                    state.double_depth = state.double_depth.saturating_sub(1);
                    set.double_close
                };
                out.push(chosen);
                state.prev = Some(chosen);
            }
            '\'' => {
                // Apostrophe test: a straight `'` with a word char on both
                // sides (`it's`, `O'Brien`) is a contraction apostrophe,
                // never an opening/closing quote.
                let prev_is_word = state.prev.is_some_and(is_word_char);
                let next = chars.get(i + 1).copied();
                let next_is_word = next.is_some_and(is_word_char);
                if prev_is_word && next_is_word {
                    out.push(set.apostrophe);
                    state.prev = Some(set.apostrophe);
                } else if next.is_some_and(|n| n.is_ascii_digit()) {
                    // Issue 400 — leading-elision apostrophe: a straight
                    // `'` directly before a digit (`'90`, `'68ers`) is an
                    // elision apostrophe, never an opening quote, even in
                    // an opening context.
                    out.push(set.apostrophe);
                    state.prev = Some(set.apostrophe);
                } else if is_opening_context(state.prev, set) {
                    out.push(set.single_open);
                    state.single_depth = state.single_depth.saturating_add(1);
                    state.prev = Some(set.single_open);
                } else {
                    // Closing context. A trailing `'` right after a word
                    // with no open single quote is most likely a
                    // contraction at a word end (`rockin'`) — but ČSN's
                    // closing single quote and the apostrophe share the
                    // same `’` glyph in English and differ in Czech.
                    // Prefer the closing single quote only when one is
                    // actually open; otherwise fall back to the
                    // apostrophe so a stray trailing `'` doesn't render a
                    // Czech low/left mark out of nowhere.
                    if state.single_depth > 0 {
                        out.push(set.single_close);
                        state.single_depth = state.single_depth.saturating_sub(1);
                        state.prev = Some(set.single_close);
                    } else {
                        out.push(set.apostrophe);
                        state.prev = Some(set.apostrophe);
                    }
                }
            }
            other => {
                // Issue 400 — hand-typed quotes of the active locale
                // participate in nesting depth so a later straight quote
                // in a partially converted manuscript closes with the
                // correct glyph. The glyph itself passes through verbatim
                // (idempotence: depth tracking never rewrites non-ASCII).
                if other == set.double_open {
                    state.double_depth = state.double_depth.saturating_add(1);
                } else if other == set.double_close {
                    state.double_depth = state.double_depth.saturating_sub(1);
                } else if other == set.single_open {
                    state.single_depth = state.single_depth.saturating_add(1);
                } else if other == set.single_close {
                    state.single_depth = state.single_depth.saturating_sub(1);
                }
                out.push(other);
                state.prev = Some(other);
            }
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Lang;

    // The five ČSN / Czech codepoints, named for readable assertions.
    const CZ_DOUBLE_OPEN: char = '\u{201E}'; // „
    const CZ_DOUBLE_CLOSE: char = '\u{201C}'; // “
    const CZ_SINGLE_OPEN: char = '\u{201A}'; // ‚
    const CZ_SINGLE_CLOSE: char = '\u{2018}'; // ‘
    const APOSTROPHE: char = '\u{2019}'; // ’

    /// One-shot helper: substitute a single run with a fresh state.
    fn cz(text: &str) -> String {
        let mut st = SmartQuoteState::new();
        substitute_run(text, Some(Lang::Czech), &mut st)
    }

    #[test]
    fn cz_double_quotes_word() {
        // `"slovo"` → `„slovo“` (U+201E … U+201C).
        let got = cz("\"slovo\"");
        let want: String = [CZ_DOUBLE_OPEN]
            .iter()
            .copied()
            .chain("slovo".chars())
            .chain([CZ_DOUBLE_CLOSE])
            .collect();
        assert_eq!(got, want, "got {got:?}");
        assert!(got.starts_with(CZ_DOUBLE_OPEN));
        assert!(got.ends_with(CZ_DOUBLE_CLOSE));
    }

    #[test]
    fn cz_nested_double_and_single() {
        // `"a 'b' c"` → `„a ‚b‘ c“` (outer double low/high, inner single
        // low/high — ČSN nesting).
        let got = cz("\"a 'b' c\"");
        let want: String = [CZ_DOUBLE_OPEN]
            .iter()
            .copied()
            .chain("a ".chars())
            .chain([CZ_SINGLE_OPEN])
            .chain("b".chars())
            .chain([CZ_SINGLE_CLOSE])
            .chain(" c".chars())
            .chain([CZ_DOUBLE_CLOSE])
            .collect();
        assert_eq!(got, want, "got {got:?}");
    }

    #[test]
    fn cz_apostrophe_in_contraction() {
        // A straight `'` flanked by word chars is an apostrophe U+2019,
        // not a quote.
        let got = cz("it's");
        let want: String = "it"
            .chars()
            .chain([APOSTROPHE])
            .chain("s".chars())
            .collect();
        assert_eq!(got, want, "got {got:?}");
        assert!(got.contains(APOSTROPHE));
        // No Czech single-quote marks leaked in.
        assert!(!got.contains(CZ_SINGLE_OPEN) && !got.contains(CZ_SINGLE_CLOSE));
    }

    #[test]
    fn off_by_lang_none_unchanged() {
        // A run with no recognised language is left verbatim (straight
        // quotes preserved) — this is what an `en`-less / `cs`-less run
        // hits, and is the parity-safe default at the locale layer.
        let mut st = SmartQuoteState::new();
        let got = substitute_run("\"x\" it's", None, &mut st);
        assert_eq!(got, "\"x\" it's");
    }

    #[test]
    fn already_czech_not_double_converted() {
        // Hand-typed Czech quotes pass through untouched (idempotent):
        // re-running the pass over `„slovo“` yields the same string, no
        // ASCII quotes to convert.
        let input: String = [CZ_DOUBLE_OPEN]
            .iter()
            .copied()
            .chain("slovo".chars())
            .chain([CZ_DOUBLE_CLOSE])
            .collect();
        let got = cz(&input);
        assert_eq!(got, input, "got {got:?}");
    }

    #[test]
    fn idempotent_second_pass() {
        // Running the substitution twice equals running it once.
        let once = cz("\"a 'b' c\" it's");
        let twice = cz(&once);
        assert_eq!(once, twice);
    }

    #[test]
    fn open_close_by_context_across_runs() {
        // The opening `"` and the word it precedes live in *different*
        // runs (as they would for `<p>"<em>x</em>"</p>`). The threaded
        // state must still open on the first run and close on the last.
        let mut st = SmartQuoteState::new();
        let r1 = substitute_run("\"", Some(Lang::Czech), &mut st);
        let r2 = substitute_run("slovo", Some(Lang::Czech), &mut st);
        let r3 = substitute_run("\"", Some(Lang::Czech), &mut st);
        assert_eq!(r1.chars().next(), Some(CZ_DOUBLE_OPEN));
        assert_eq!(r2, "slovo");
        assert_eq!(r3.chars().next(), Some(CZ_DOUBLE_CLOSE));
    }

    // ---- Issue 400 -----------------------------------------------------

    #[test]
    fn issue_400_cz_close_after_inner_close_is_closing() {
        // (a) The review repro — the canonical ČSN 01 6910 nested pattern.
        // The final `"` sits right after the just-emitted inner close `‘`
        // (U+2018). In Czech that is a *closing* glyph, so the context is
        // closing and the output must end with `“`, not open a new `„`.
        let got = cz("\"Řekl: 'ne'\"");
        let want: String = [CZ_DOUBLE_OPEN]
            .iter()
            .copied()
            .chain("Řekl: ".chars())
            .chain([CZ_SINGLE_OPEN])
            .chain("ne".chars())
            .chain([CZ_SINGLE_CLOSE])
            .chain([CZ_DOUBLE_CLOSE])
            .collect();
        assert_eq!(got, want, "got {got:?}");
        assert!(got.ends_with(CZ_DOUBLE_CLOSE), "got {got:?}");
        assert!(!got.ends_with(CZ_DOUBLE_OPEN), "got {got:?}");
    }

    #[test]
    fn issue_400_cz_close_after_inner_close_across_runs() {
        // (b) Same ČSN pattern split across two runs at the inner close —
        // the threaded `prev` / depth state must resolve the second run's
        // `'` as the inner close and the final `"` as the outer close.
        let mut st = SmartQuoteState::new();
        let r1 = substitute_run("\"Řekl: 'ne", Some(Lang::Czech), &mut st);
        let r2 = substitute_run("'\"", Some(Lang::Czech), &mut st);
        let want1: String = [CZ_DOUBLE_OPEN]
            .iter()
            .copied()
            .chain("Řekl: ".chars())
            .chain([CZ_SINGLE_OPEN])
            .chain("ne".chars())
            .collect();
        let want2: String = [CZ_SINGLE_CLOSE, CZ_DOUBLE_CLOSE].iter().collect();
        assert_eq!(r1, want1, "got {r1:?}");
        assert_eq!(r2, want2, "got {r2:?}");
    }

    #[test]
    fn issue_400_cz_digit_elision_apostrophe() {
        // (c) A straight `'` directly before a digit is an elision
        // apostrophe (`’`, U+2019), never the Czech opening `‚`.
        let got = cz("'90");
        let want: String = [APOSTROPHE].iter().copied().chain("90".chars()).collect();
        assert_eq!(got, want, "got {got:?}");

        let got = cz("v '90. letech");
        let want: String = "v "
            .chars()
            .chain([APOSTROPHE])
            .chain("90. letech".chars())
            .collect();
        assert_eq!(got, want, "got {got:?}");
        assert!(!got.contains(CZ_SINGLE_OPEN), "got {got:?}");
    }

    #[test]
    fn issue_400_cz_hand_typed_open_participates_in_nesting() {
        // (d) Mixed manuscript: hand-typed `„` with straight inner quotes
        // and a straight outer close. The hand-typed `„` must bump the
        // double depth and count as an opening context, so the inner
        // `'…'` nests as `‚ne‘` and the final `"` closes as `“`.
        let input: String = [CZ_DOUBLE_OPEN]
            .iter()
            .copied()
            .chain("Řekl: 'ne'\"".chars())
            .collect();
        let got = cz(&input);
        let want: String = [CZ_DOUBLE_OPEN]
            .iter()
            .copied()
            .chain("Řekl: ".chars())
            .chain([CZ_SINGLE_OPEN])
            .chain("ne".chars())
            .chain([CZ_SINGLE_CLOSE])
            .chain([CZ_DOUBLE_CLOSE])
            .collect();
        assert_eq!(got, want, "got {got:?}");
    }

    #[test]
    fn issue_400_cz_hand_typed_quotes_split_across_runs() {
        // (d, cross-run flavour) The hand-typed `„` lives in a run with no
        // straight quote at all; the depth bookkeeping must still happen
        // so the straight quotes in the *next* run nest and close right.
        let mut st = SmartQuoteState::new();
        let r1_in: String = [CZ_DOUBLE_OPEN]
            .iter()
            .copied()
            .chain("Řekl: ".chars())
            .collect();
        let r1 = substitute_run(&r1_in, Some(Lang::Czech), &mut st);
        let r2 = substitute_run("'ne'\"", Some(Lang::Czech), &mut st);
        assert_eq!(r1, r1_in, "hand-typed run must pass through verbatim");
        let want2: String = [CZ_SINGLE_OPEN]
            .iter()
            .copied()
            .chain("ne".chars())
            .chain([CZ_SINGLE_CLOSE])
            .chain([CZ_DOUBLE_CLOSE])
            .collect();
        assert_eq!(r2, want2, "got {r2:?}");
    }

    #[test]
    fn issue_400_idempotent_converted_output() {
        // (e) Fully converted output through a second (and third) pass is
        // byte-identical — depth tracking of the now-curly quotes must not
        // rewrite anything.
        for src in ["\"Řekl: 'ne'\"", "v '90. letech", "\"a 'b' c\" it's", "'90"] {
            let once = cz(src);
            let twice = cz(&once);
            assert_eq!(once, twice, "src {src:?}");
            let thrice = cz(&twice);
            assert_eq!(twice, thrice, "src {src:?}");
        }
    }

    #[test]
    fn issue_400_english_nested_unchanged() {
        // (f) English nested quotes keep today's behaviour: U+201C is an
        // *opening* glyph in English, so `"He said 'no'"` → `“He said
        // ‘no’”` with the final `"` closing as `”`.
        let mut st = SmartQuoteState::new();
        let got = substitute_run("\"He said 'no'\"", Some(Lang::EnglishUS), &mut st);
        let want: String = ['\u{201C}']
            .iter()
            .copied()
            .chain("He said ".chars())
            .chain(['\u{2018}'])
            .chain("no".chars())
            .chain(['\u{2019}'])
            .chain(['\u{201D}'])
            .collect();
        assert_eq!(got, want, "got {got:?}");
    }

    #[test]
    fn issue_400_english_digit_elision() {
        // (c, English flavour) `'90s` in English also takes the
        // apostrophe (which is the same U+2019 glyph as the English
        // closing single quote, but must not open a `‘`).
        let mut st = SmartQuoteState::new();
        let got = substitute_run("the '90s", Some(Lang::EnglishUS), &mut st);
        let want: String = "the "
            .chars()
            .chain(['\u{2019}'])
            .chain("90s".chars())
            .collect();
        assert_eq!(got, want, "got {got:?}");
    }

    #[test]
    fn english_curly_quotes() {
        // Optional `en` design: `"word"` → `“word”` (U+201C … U+201D).
        let mut st = SmartQuoteState::new();
        let got = substitute_run("\"word\"", Some(Lang::EnglishUS), &mut st);
        let want: String = ['\u{201C}']
            .iter()
            .copied()
            .chain("word".chars())
            .chain(['\u{201D}'])
            .collect();
        assert_eq!(got, want, "got {got:?}");
    }
}

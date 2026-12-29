//! Issue 354 — ČSN 01 6910 thin-space thousands rendering.
//!
//! Opt-in substitution that rewrites the regular space (U+0020) used as a
//! thousands separator inside a number to a U+202F NARROW NO-BREAK SPACE,
//! applied to text content **before** shaping / line-breaking so the
//! substituted glyph shapes and breaks exactly like a real narrow space an
//! author typed by hand. The visual companion to Issue 353's non-breaking
//! thousands: Issue 353 made the separator *non-breaking* (a line-breaker
//! penalty), this makes it both non-breaking **and** *narrow* by swapping
//! the actual space character. Runs from the same flatten post-pass as the
//! Issue 351 smart-quote ([`crate::smart_quotes`]) and Issue 352
//! smart-dash ([`crate::smart_dashes`]) passes, and composes freely
//! with both.
//!
//! # Substitution
//!
//! Per ČSN 01 6910 (*Úprava dokumentů zpracovaných textovými procesory*),
//! the thousands separator in a number is a thin (narrow) space, e.g.
//! `1 234 567`. A regular space that separates digit groups — where the
//! **leading** group is 1–3 digits and **every following** group is
//! *exactly* 3 digits — is rewritten:
//!
//! | Pattern                       | Result                          | Codepoint |
//! |-------------------------------|---------------------------------|-----------|
//! | `1 234` / `12 345 678`        | groups joined by narrow no-break| U+202F    |
//!
//! # What is left alone
//!
//! * **Bare numbers** without separators (`1234567`) — the pass never
//!   *inserts* separators, only converts spaces that are already there.
//! * **Non-thousands spaces** (`12 cats`, `12 34`, `1 2345`) — a following
//!   group that is not exactly three digits is not a thousands separator,
//!   so its space stays a regular U+0020.
//! * **Already-narrow** separators (`1\u{202F}234`) — a U+202F is not a
//!   U+0020 trigger, so it is never re-touched (idempotent).
//!
//! # Locale
//!
//! Numbers are language-neutral, so the pass applies generally whenever the
//! flag is on (no `lang=cs` gate) — a digit-grouped number renders with a
//! thin separator regardless of the surrounding run's language.
//!
//! # Idempotence / parity
//!
//! The pass only ever rewrites a U+0020 that sits between qualifying digit
//! groups; a U+202F already present is never matched, so re-running the
//! pass — or running it over text that already uses narrow separators —
//! never double-converts. When the caller leaves the feature off (the
//! default) the run is not touched at all and output stays byte-identical
//! to the pre-Issue-354 baseline (the WASM-parity fixtures rely on this).

/// U+202F NARROW NO-BREAK SPACE — the ČSN thousands separator. Both
/// non-breaking and visually narrow.
const NARROW_NBSP: char = '\u{202F}';

/// `true` when this run contains at least one ASCII space that could be a
/// thousands separator (a space with an ASCII digit on each side). The fast
/// path returns the run untouched otherwise so a number-free paragraph pays
/// only one scan.
fn has_trigger(text: &str) -> bool {
    let bytes = text.as_bytes();
    for i in 1..bytes.len() {
        if bytes[i] == b' '
            && bytes[i - 1].is_ascii_digit()
            && bytes.get(i + 1).is_some_and(u8::is_ascii_digit)
        {
            return true;
        }
    }
    false
}

/// Apply the Issue 354 thin-space thousands substitution to `text`.
///
/// Returns the rewritten string. With no candidate space present the input
/// is returned unchanged. Only a U+0020 that separates qualifying digit
/// groups (leading group 1–3 digits, every following group exactly 3
/// digits) is rewritten to U+202F; everything else passes through verbatim,
/// so the pass is idempotent and never inserts a separator into a bare
/// number.
#[must_use]
pub fn substitute_run(text: &str) -> String {
    if !has_trigger(text) {
        return text.to_string();
    }

    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;

    while i < chars.len() {
        // A thousands-grouped number starts at a digit that is not preceded
        // by a digit (so we anchor on the leading group's first digit) and
        // is not part of an identifier-ish run. We treat any digit as a
        // potential start; the group-shape check below decides whether the
        // spaces qualify.
        if chars[i].is_ascii_digit() && (i == 0 || !is_number_char(chars[i - 1])) {
            // Leading group: 1–3 digits.
            let lead_start = i;
            let mut j = i;
            while j < chars.len() && chars[j].is_ascii_digit() {
                j += 1;
            }
            let lead_len = j - lead_start;

            // Only a 1–3 digit leading group can begin a separated number
            // (`1 234`, `12 345`, `123 456`). A 4+ digit leading group
            // (`1234 567`) is malformed grouping — leave it alone.
            if (1..=3).contains(&lead_len) {
                // Try to extend through ` ` + exactly-3-digit groups.
                let mut groups: Vec<(usize, usize)> = vec![(lead_start, j)];
                let mut k = j;
                loop {
                    // Need: space, then exactly 3 digits, then a boundary
                    // that is not a 4th digit.
                    if chars.get(k).copied() != Some(' ') {
                        break;
                    }
                    let g_start = k + 1;
                    let mut g = g_start;
                    while g < chars.len() && chars[g].is_ascii_digit() {
                        g += 1;
                    }
                    if g - g_start != 3 {
                        break;
                    }
                    groups.push((g_start, g));
                    k = g;
                }

                if groups.len() >= 2 {
                    // Emit the leading group, then a narrow no-break space
                    // before each following group, then the group's digits.
                    out.extend(chars[groups[0].0..groups[0].1].iter());
                    for grp in &groups[1..] {
                        out.push(NARROW_NBSP);
                        out.extend(chars[grp.0..grp.1].iter());
                    }
                    i = k;
                    continue;
                }
            }

            // Not a separated thousands number: emit the whole digit run
            // verbatim and move past it (so a trailing space after a bare
            // number is never misread as a separator on the next pass).
            out.extend(chars[lead_start..j].iter());
            i = j;
            continue;
        }

        out.push(chars[i]);
        i += 1;
    }

    out
}

/// `true` for a character that is "part of a number token" for the purpose
/// of anchoring the leading group — a digit or the narrow no-break space we
/// emit. We deliberately do *not* count a regular space here: a regular
/// space before a digit is exactly the separator candidate we want to
/// evaluate, not a reason to skip the digit as a non-leading group.
fn is_number_char(c: char) -> bool {
    c.is_ascii_digit() || c == NARROW_NBSP
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thousands_groups_joined_by_narrow_nbsp() {
        // `1 234 567` → groups joined by U+202F; the ASCII spaces between
        // digits are gone.
        let got = substitute_run("1 234 567");
        let want: String = "1"
            .chars()
            .chain([NARROW_NBSP])
            .chain("234".chars())
            .chain([NARROW_NBSP])
            .chain("567".chars())
            .collect();
        assert_eq!(got, want, "got {got:?}");
        assert!(got.contains(NARROW_NBSP), "must contain U+202F");
        // No ASCII space remains between the digit groups.
        assert!(!got.contains(' '), "ASCII space must be gone; got {got:?}");
    }

    #[test]
    fn bare_number_unchanged() {
        // `1234567` (no spaces) — never get separators inserted.
        assert_eq!(substitute_run("1234567"), "1234567");
        assert!(!substitute_run("1234567").contains(NARROW_NBSP));
    }

    #[test]
    fn non_thousands_space_not_converted() {
        // `12 cats` — a space before a non-digit is not a separator.
        assert_eq!(substitute_run("12 cats"), "12 cats");
        // `12 34` — following group is 2 digits, not 3.
        assert_eq!(substitute_run("12 34"), "12 34");
        // `1 2345` — following group is 4 digits, not 3.
        assert_eq!(substitute_run("1 2345"), "1 2345");
        // `1234 567` — leading group is 4 digits (malformed grouping).
        assert_eq!(substitute_run("1234 567"), "1234 567");
        assert!(!substitute_run("12 cats").contains(NARROW_NBSP));
    }

    #[test]
    fn two_group_number_in_sentence() {
        // `Mám 1 234 korun.` — the `1 234` converts, the surrounding text
        // (including the space before `korun`) is untouched.
        let got = substitute_run("Mám 1 234 korun.");
        let want: String = "Mám 1"
            .chars()
            .chain([NARROW_NBSP])
            .chain("234 korun.".chars())
            .collect();
        assert_eq!(got, want, "got {got:?}");
    }

    #[test]
    fn idempotent_second_pass() {
        // Running the substitution twice equals running it once: the
        // already-narrow separator is never re-matched.
        let once = substitute_run("1 234 567 a 12 cats");
        let twice = substitute_run(&once);
        assert_eq!(once, twice, "once {once:?}");
        // And the narrow space already in the source is preserved.
        let pre: String = "1"
            .chars()
            .chain([NARROW_NBSP])
            .chain("234".chars())
            .collect();
        assert_eq!(substitute_run(&pre), pre);
    }
}

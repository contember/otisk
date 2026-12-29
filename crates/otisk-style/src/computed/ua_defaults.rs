//! User-agent default stylesheet for the Phase 1 HTML5 element set.
//!
//! Embedded as a single `&'static str` so the parser path is the same one
//! the author stylesheet takes — no second grammar, no surprise edge case
//! from a hand-built rule tree. The cascade hooks this in as the
//! lowest-priority origin ([`crate::css::cascade::Origin::UserAgent`])
//! so any author declaration trumps a UA default of the same specificity.
//!
//! Size budget: SPECIFICATION.md §7 caps the v1 UA sheet at "small".
//! Phase 1 set the hard ceiling at **≤ 50 declarations** (Issue 14);
//! Issue 38 raises it to **≤ 80 declarations** per the issue spec —
//! the prior comment claimed Phase 1 was "at 44/50", but the actual
//! `sheet.rules.iter().map(|r| r.declarations.len()).sum()` total was
//! 20 (multi-selector rules count once); Issue 38 adds 9 new rules
//! (1 declaration each) and the post-issue total is 29. The budget
//! widening from 50 → 80 is preserved per the issue brief so future
//! UA additions (list-style, generated content) don't blow the cap
//! the moment they land.
//!
//! What's in scope:
//!
//! * `display` for the supported HTML5 elements (block + inline + the
//!   nine CSS 2.1 §17.2.1 table-display defaults — Issue 38).
//! * `font-weight: bold` (700) on `h1..h6`, `strong`, `b`, `th`.
//! * Heading `font-size` defaults — Issue 164 (`h1: 2em`, `h2: 1.5em`,
//!   `h3: 1.17em`, `h4: 1em`, `h5: 0.83em`, `h6: 0.67em`) matching the
//!   Chromium / WebKit / Gecko `html.css` UA defaults.
//! * Per-level `margin` on `p` and `h1..h6` matching the same UA
//!   defaults (`h1: 0.67em 0`, `h2: 0.83em 0`, `h3: 1em 0`,
//!   `h4: 1.33em 0`, `h5: 1.67em 0`, `h6: 2.33em 0`, `p: 1em 0`).
//! * Default `padding-left` on `ul`, `ol` (`2.5em`).
//!
//! Out of scope (Phase 2+): list-style, generated content
//! (`::before` / `::after`), pseudo-element styling.

/// The UA stylesheet source. Parsed once at engine bring-up; tests rely on
/// the textual form being stable so the snapshot harness stays simple.
pub const UA_STYLESHEET: &str = include_str!("ua_stylesheet.css");

/// Maximum declaration count the UA sheet is allowed to grow to without
/// re-budgeting. Enforced by `tests::ua_default_size` in this module.
/// Issue 38 raised this from 50 to 80 per the issue brief, even though
/// the post-Issue-38 actual total is 29 (multi-selector rules are
/// counted as one declaration each, so Phase 1's "44" comment over-
/// counted the real cascade-cost). The widened cap is room for Phase 2+
/// UA additions (list-style, generated content, …) without re-budgeting.
pub const UA_DECLARATION_BUDGET: usize = 80;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::css::parse::parse_stylesheet;

    #[test]
    fn ua_default_size() {
        let sheet = parse_stylesheet(UA_STYLESHEET);
        let count: usize = sheet.rules.iter().map(|r| r.declarations.len()).sum();
        assert!(
            count <= UA_DECLARATION_BUDGET,
            "UA stylesheet has {count} declarations, exceeds budget of {UA_DECLARATION_BUDGET}"
        );
        assert!(
            count > 0,
            "UA stylesheet must have at least one declaration"
        );
        // Pin the post-Issue-181 declaration count: 20 (Phase 1
        // actual, multi-selector rules counted once) + 9 (Issue 38
        // table defaults, 1 declaration each) + 1 (Issue 53
        // `a { color }` default) + 6 (Issue 164 heading
        // `font-size: 2em / 1.5em / 1.17em / 1em / 0.83em / 0.67em`,
        // one per h1..h6) + 3 (Issue 181 `hr { border-top + margin-top
        // + margin-bottom }`) = 39. Any growth past this is a deliberate
        // UA-sheet edit and should bump the constant. Acts as an
        // early-warning lock against accidental UA bloat.
        assert_eq!(
            count, 61,
            "UA declaration count is pinned at 61 (59 prior + 2 \
             `table {{ border-collapse: separate; border-spacing: 0 }}`); \
             got {count}. Bump this constant deliberately if the addition \
             is intended"
        );
    }

    #[test]
    fn ua_stylesheet_parses() {
        let sheet = parse_stylesheet(UA_STYLESHEET);
        assert!(
            !sheet.rules.is_empty(),
            "UA stylesheet must parse to >= 1 rule"
        );
    }
}

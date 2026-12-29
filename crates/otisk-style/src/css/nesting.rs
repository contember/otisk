//! The limit on how deep CSS may nest.
//!
//! The parser recurses once per level of nested parentheses (the arguments
//! of `:is()` and its relatives, `calc()` and the other functions) and once
//! per level of nested at-rule blocks (`@media` in `@media`), and matching
//! recurses over nested selectors again. A few kilobytes of CSS can nest
//! thousands of levels and overflow the stack, which aborts a native process
//! and leaves a wasm instance unusable. So every text is checked before the
//! parser proper sees it.

use cssparser::{Parser, ParserInput, Token};
use selectors::parser::{Combinator, Component, Selector, SelectorList};

use crate::selectors::GsSelectorImpl;

/// Levels CSS may nest: of parentheses within each other, and of at-rule
/// blocks within each other. Hand-written stylesheets nest a handful.
///
/// The smallest stack the engine runs on bounds it: a level takes about
/// 20 KiB in an unoptimised build, and a spawned thread has 2 MiB, so the
/// limit leaves room for the frames beneath. The wasm build holds more than
/// 750 nested `:is()` in Node.
///
/// The length of a selector has a limit of its own,
/// [`MAX_SELECTOR_COMBINATORS`].
pub const MAX_CSS_NESTING: usize = 64;

/// Combinators (` `, `>`, `+`, `~`) a selector may have, the ones of the
/// longest selector nested in its `:is()`, `:not()`, `:where()` and
/// `:nth-child(… of …)` included. Hand-written selectors have a handful.
///
/// Matching recurses once per combinator, on top of the levels
/// [`MAX_CSS_NESTING`] allows.
pub const MAX_SELECTOR_COMBINATORS: usize = 256;

/// Whether a selector of the list has more combinators than
/// [`MAX_SELECTOR_COMBINATORS`]. It must not be matched then.
#[must_use]
pub fn has_too_many_combinators(selectors: &SelectorList<GsSelectorImpl>) -> bool {
    longest(selectors.slice()) > MAX_SELECTOR_COMBINATORS
}

/// The combinators of the longest of `selectors`. Recurses once per nested
/// list, which [`MAX_CSS_NESTING`] bounds.
fn longest(selectors: &[Selector<GsSelectorImpl>]) -> usize {
    let length = |selector: &Selector<GsSelectorImpl>| {
        let mut combinators = 0;
        let mut nested = 0;
        for component in selector.iter_raw_match_order() {
            match component {
                // The parser puts a combinator of its own before a
                // pseudo-element, which nobody wrote.
                Component::Combinator(
                    Combinator::Child
                    | Combinator::Descendant
                    | Combinator::NextSibling
                    | Combinator::LaterSibling,
                ) => combinators += 1,
                Component::Is(list) | Component::Where(list) | Component::Negation(list) => {
                    nested = nested.max(longest(list.slice()));
                }
                Component::NthOf(nth) => nested = nested.max(longest(nth.selectors())),
                _ => {}
            }
        }
        combinators + nested
    };
    selectors.iter().map(length).max().unwrap_or(0)
}

/// Whether `css`, a stylesheet or a part of one, nests deeper than
/// [`MAX_CSS_NESTING`]. The parser must not be given such a text.
#[must_use]
pub fn nests_too_deep(css: &str) -> bool {
    // Every level takes a byte to open, so most texts need no tokenizing.
    let openers = css.bytes().filter(|b| matches!(b, b'(' | b'{')).count();
    if openers <= MAX_CSS_NESTING {
        return false;
    }
    let mut input = ParserInput::new(css);
    statements_nest_too_deep(&mut Parser::new(&mut input), 0)
}

/// Check what may hold rules: a stylesheet, or the body of an at-rule at
/// `level`. Recursion stops at the limit.
///
/// Within a style rule's block only parentheses count: the parser reads
/// declarations there and skips any further block.
fn statements_nest_too_deep(parser: &mut Parser<'_, '_>, level: usize) -> bool {
    let mut at_rule = false;
    while let Ok(token) = parser.next() {
        let too_deep = match token {
            Token::AtKeyword(_) => {
                at_rule = true;
                false
            }
            Token::Semicolon => {
                at_rule = false;
                false
            }
            Token::Function(_) | Token::ParenthesisBlock => {
                level_of(parser, |p| parentheses_nest_too_deep(p, 1))
            }
            Token::CurlyBracketBlock if std::mem::take(&mut at_rule) => {
                level == MAX_CSS_NESTING
                    || level_of(parser, |p| statements_nest_too_deep(p, level + 1))
            }
            Token::CurlyBracketBlock => level_of(parser, |p| parentheses_nest_too_deep(p, 0)),
            _ => false,
        };
        if too_deep {
            return true;
        }
    }
    false
}

/// Check text `level` parentheses deep. Blocks in brackets or braces are
/// skipped: no grammar the engine parses reads into them from here.
fn parentheses_nest_too_deep(parser: &mut Parser<'_, '_>, level: usize) -> bool {
    while let Ok(token) = parser.next() {
        if matches!(token, Token::Function(_) | Token::ParenthesisBlock)
            && (level == MAX_CSS_NESTING
                || level_of(parser, |p| parentheses_nest_too_deep(p, level + 1)))
        {
            return true;
        }
    }
    false
}

/// Run `check` over the block the parser has just entered.
fn level_of(parser: &mut Parser<'_, '_>, check: impl FnOnce(&mut Parser<'_, '_>) -> bool) -> bool {
    parser
        .parse_nested_block(|p| Ok::<_, cssparser::ParseError<'_, ()>>(check(p)))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nested(open: &str, inner: &str, close: &str, levels: usize) -> String {
        format!("{}{inner}{}", open.repeat(levels), close.repeat(levels))
    }

    #[test]
    fn the_limit_is_the_last_depth_allowed() {
        for (open, close, wrap) in [
            (":is(", ")", ("", " { color: red }")),
            ("calc(", ")", ("p { width: ", " }")),
            ("(", ")", ("p { width: calc", " }")),
            ("@media print {", "}", ("", "")),
        ] {
            let css = |levels| format!("{}{}{}", wrap.0, nested(open, "p", close, levels), wrap.1);
            assert!(
                !nests_too_deep(&css(MAX_CSS_NESTING)),
                "{open} at the limit"
            );
            assert!(nests_too_deep(&css(MAX_CSS_NESTING + 1)), "{open} past it");
        }
    }

    #[test]
    fn nesting_inside_at_rules_counts() {
        let deep = format!(
            "@media print {{ p {{ width: {} }} }}",
            nested("min(", "1px", ")", MAX_CSS_NESTING + 1)
        );
        assert!(nests_too_deep(&deep));
        let page = format!(
            "@page {{ @top-left {{ width: {} }} }}",
            nested("calc(", "1px", ")", MAX_CSS_NESTING + 1)
        );
        assert!(nests_too_deep(&page));
    }

    #[test]
    fn many_shallow_levels_side_by_side_are_fine() {
        let css = "@media print { a:not(.b) { width: calc((1px + 2px) * 3) } }".repeat(1000);
        assert!(!nests_too_deep(&css));
    }

    #[test]
    fn what_a_string_comment_or_url_holds_does_not_nest() {
        let parens = "(".repeat(MAX_CSS_NESTING * 2);
        assert!(!nests_too_deep(&format!(
            "p::before {{ content: \"{parens}\" }}"
        )));
        assert!(!nests_too_deep(&format!(
            "/* {parens} */ p {{ color: red }}"
        )));
    }

    #[test]
    fn a_disguised_url_does_not_hide_nesting() {
        // The quote sits in an unquoted URL, spelled with an escape: read as
        // a string it would hide everything after it.
        let css = format!(
            "p {{ background: u\\72l(a'b) }} {} {{ color: red }}",
            nested(":is(", "p", ")", MAX_CSS_NESTING + 1)
        );
        assert!(nests_too_deep(&css));
    }

    #[test]
    fn combinators_count_with_the_nested_ones_beneath() {
        use crate::selectors::parse_selector_list;
        let chain = |link: &str, combinators: usize| format!("{}p", link.repeat(combinators));
        for link in ["p + ", "p ~ ", "p > ", "p "] {
            assert!(parse_selector_list(&chain(link, MAX_SELECTOR_COMBINATORS)).is_ok());
            assert!(parse_selector_list(&chain(link, MAX_SELECTOR_COMBINATORS + 1)).is_err());
            // A pseudo-element is no combinator.
            let before = |combinators| format!("{}::before", chain(link, combinators));
            assert!(parse_selector_list(&before(MAX_SELECTOR_COMBINATORS)).is_ok());
            assert!(parse_selector_list(&before(MAX_SELECTOR_COMBINATORS + 1)).is_err());
        }
        let half = chain("p + ", MAX_SELECTOR_COMBINATORS / 2);
        for nested in ["is", "not", "where", "nth-child"] {
            let of = if nested == "nth-child" { "1 of " } else { "" };
            let selector = |last: &str| format!("a:{nested}({of}{half}) {last}{half}");
            // `half`, the space, and `half` again is one too many.
            assert!(parse_selector_list(&selector("")).is_err(), "{nested}");
        }
        // Selectors side by side do not add up.
        let list = [half.as_str(); 10].join(", ");
        assert!(parse_selector_list(&format!("a:is({list}), {list}")).is_ok());
    }

    #[test]
    fn rules_that_never_close_do_not_add_up() {
        // Broken, and skipped by the parser from the first rule on, but it
        // has always rendered.
        assert!(!nests_too_deep(&".a { color: red; ".repeat(1000)));
        assert!(!nests_too_deep(&".a { width: calc(1px; } ".repeat(1000)));
    }
}

//! CSS parsing + cascade (Issue 13).
//!
//! Two-layer split:
//!
//! * [`parse`] turns a `&str` into a [`Stylesheet`] using
//!   `cssparser`'s `StyleSheetParser`. Selectors share the Issue 12
//!   `GsSelectorImpl` matcher.
//! * [`cascade()`] walks every rule against every element in a
//!   [`otisk_dom::Document`] and produces a [`MatchedRules`] map
//!   sorted by the CSS Cascade Level 4 §6 four-tuple
//!   `(origin, importance, specificity, source-order)`.
//!
//! Declared values only — see [`value`] for why. Computed values land
//! in Issue 14.

pub mod cascade;
pub mod nesting;
pub mod parse;
pub mod property;
pub mod value;

#[cfg(test)]
mod tests;

pub use cascade::{
    cascade, format_matched, MatchKey, MatchedDeclaration, MatchedRules, Origin, Specificity,
};
pub use parse::{
    fold_bare_page_geometry, parse_stylesheet, parse_stylesheet_with_resolver, EndnotesRange,
    FontFaceRule, FontSrc, MarginBoxSlot, PageSelector, ParsedColorProfile, ParsedDeclaration,
    ParsedEndnotesAtRule, ParsedFootnoteAtRule, ParsedMarginBox, ParsedPageRule, ParsedSpotColor,
    Rule, Stylesheet,
};
pub use property::{DisplayValue, Property};
pub use value::{CssValue, CssWideKeyword, KeywordValue, LengthUnit, LengthValue, Rgb};

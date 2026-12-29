//! The CSS engine: stylesheet parsing, selector matching, the cascade and
//! computed style.
//!
//! * [`css`]: the value / property AST, [`parse_stylesheet`], and the
//!   [`cascade()`] (with rightmost-key rule bucketing).
//! * [`mod@selectors`]: the Servo [`selectors`] crate bound to the
//!   otisk-dom tree.
//! * [`computed`]: computed-style resolution into a [`ComputedStyle`] per
//!   element ([`StyleMap`]).
//! * [`font`], [`running`], [`atom`]: font matching keys, running
//!   elements for page margin boxes, and the interned [`AtomString`].
//!
//! # Selector surface
//!
//! [`parse_selector_list`] / [`matches()`] / [`matches_for_pseudo_element`]
//! are the three selector entry points consumers need. [`SelectorList`],
//! [`GsSelectorImpl`], [`PseudoElement`] and [`NonTSPseudoClass`] are
//! re-exported so callers can name a selector list type without depending
//! on the `selectors` crate directly. That keeps `selectors` an
//! *implementation* dependency rather than part of the engine's public
//! API surface, which matters if the matcher is ever swapped.
//!
//! [`selectors`]: ../../selectors/index.html

pub mod atom;
pub mod computed;
pub mod css;
pub mod font;
mod property_table;
pub mod running;
pub mod selectors;

#[cfg(test)]
mod selectors_tests;

pub use self::atom::AtomString;
pub use self::computed::{
    cascade_with_ua, compute, compute_tree, format_computed, format_style_map, Border, BorderSide,
    BorderStyle, ComputeOptions, ComputedStyle, Display, Edges, PercentEdges, SharedStyle,
    SizeValue, StyleMap, DEFAULT_FONT_SIZE_PT, PX_TO_PT, UA_DECLARATION_BUDGET, UA_STYLESHEET,
};
pub use self::css::{
    cascade, format_matched, parse_stylesheet, CssValue, CssWideKeyword, DisplayValue,
    FontFaceRule, FontSrc, KeywordValue, LengthUnit, LengthValue, MatchKey, MatchedDeclaration,
    MatchedRules, Origin, ParsedDeclaration, Property, Rgb, Rule, Specificity, Stylesheet,
};
pub use self::selectors::{
    all_elements, matches, matches_for_pseudo_element, parse_selector_list, ElementRef, GsParser,
    GsSelectorImpl, NonTSPseudoClass, PseudoElement,
};

// Re-export `SelectorList` from the upstream `selectors` crate so callers
// can write `style::SelectorList<style::GsSelectorImpl>` without a
// `selectors` dependency. We intentionally do NOT re-export every type from
// `selectors` — only the ones that appear in this module's public signatures.
pub use ::selectors::parser::SelectorList;

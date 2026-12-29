//! Issue 14: computed-style resolver + inheritance + UA defaults.
//!
//! Pipeline: cascade output ([`crate::css::cascade::MatchedRules`])
//! plus the embedded UA stylesheet (see [`ua_defaults`]) plus a parent
//! [`ComputedStyle`] → resolved [`ComputedStyle`] per element. Drives the
//! whole-tree walker [`compute_tree`].
//!
//! ## Module layout
//!
//! * [`mod@style`] — the [`ComputedStyle`] value type plus its small
//!   sub-enums ([`Display`], [`Edges`], [`SizeValue`], [`Border`]).
//! * [`mod@compute`] — per-element resolver. Length / colour / inheritance.
//! * [`mod@tree`] — document-order walk that produces [`StyleMap`] plus the
//!   [`cascade_with_ua`] helper that layers UA defaults under author CSS.
//! * [`ua_defaults`] — embedded UA stylesheet source (≤ 50 declarations).
//!
//! ## Phase 1 limitations (documented per SPECIFICATION.md §7 / §4.6)
//!
//! * CSS-wide keywords: only `inherit` is fully wired. `initial` resets
//!   to the property's initial value; `unset` is treated as `initial`
//!   (technically wrong for inherited properties — there it should mean
//!   `inherit` — but the diagnostic surface to report the difference
//!   doesn't ship until Issue 26). `revert` is unsupported.
//! * Percent on `font-size` resolves against parent; percent on
//!   `width`/`height`/`padding`/`margin` stays as [`SizeValue::Percent`]
//!   and is resolved by layout (Issue 16).
//! * Negative margins parse but are clamped to 0 by `resolve_pt`.
//!   TODO(Issue 16) once block layout exists.
//! * `var()` / custom properties: out of scope (Phase 2+).

pub mod compute;
pub mod counters;
pub mod style;
pub mod tree;
pub mod ua_defaults;

#[cfg(test)]
mod tests;

pub use compute::{compute, PX_TO_PT};
pub use style::{
    format_computed, Border, BorderSide, BorderStyle, ComputedStyle, Display, Edges, PercentEdges,
    SharedStyle, SizeValue, DEFAULT_FONT_SIZE_PT,
};
pub use tree::{cascade_with_ua, compute_tree, format_style_map, ComputeOptions, StyleMap};
pub use ua_defaults::{UA_DECLARATION_BUDGET, UA_STYLESHEET};

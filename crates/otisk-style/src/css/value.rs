//! Declared-value types for the Phase 1 CSS subset.
//!
//! Every value here is a **declared** value (CSS Cascade Level 4 §4.2):
//! exactly what the author wrote, untouched by inheritance, defaulting, or
//! unit resolution. Specifically:
//!
//! * `em` / `rem` keep their unitless coefficient — no font-size resolution.
//! * `%` keeps its unitless coefficient — no container resolution.
//! * Idents and keywords are not normalised into a canonical token set.
//! * No `inherit` / `initial` / `unset` propagation; those keywords parse
//!   into [`KeywordValue`] variants and Issue 14 is what reacts to them.
//!
//! Issue 14 (computed-style resolution) walks the cascade output and
//! produces the resolved values — that is where unit conversion happens.
//! Keeping the two passes apart means Issue 13 stays a pure
//! string-to-typed-AST transform, fully deterministic and side-effect
//! free, and Issue 14 can be re-run cheaply per element.

use crate::atom::AtomString;

// The `<color>` value types live in `otisk-color`, next to the ICC
// conversions that read them. Re-exported here so the parser and the
// `crate::css::value::{Color, Rgb, CmykMode}` references across the engine
// name them alongside the other CSS values.
pub use otisk_color::{CmykMode, Color, Rgb};

/// Length unit per CSS Values 3 §5 / §6.
///
/// `Pt` (`1pt = 1.333…px` at 96 DPI) is the canonical print unit so we
/// keep it as a first-class variant; `Em`/`Rem`/`Percent` are *relative*
/// units that Issue 14 resolves later. Issue 33 added the remaining
/// absolute print units (`mm`, `cm`, `in`, `pc`) so margin / size
/// authoring can use familiar print-shop units; they all resolve
/// directly to points via fixed ratios.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LengthUnit {
    /// Absolute device pixel (1/96 in).
    Px,
    /// Typographic point (1/72 in ≈ 1.333 px).
    Pt,
    /// Millimeter — `1 mm = 72 / 25.4 pt`.
    Mm,
    /// Centimeter — `1 cm = 10 mm`.
    Cm,
    /// Inch — `1 in = 72 pt`.
    In,
    /// Pica — `1 pc = 12 pt`.
    Pc,
    /// Font-relative `em` (multiplier of the element's `font-size`).
    Em,
    /// Root-font-relative `rem` (multiplier of root `font-size`).
    Rem,
    /// Percentage (containing-block / font-size relative depending on
    /// property — Issue 14 owns the per-property semantics).
    Percent,
}

impl LengthUnit {
    /// CSS unit suffix as written, for debug and snapshot output.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            LengthUnit::Px => "px",
            LengthUnit::Pt => "pt",
            LengthUnit::Mm => "mm",
            LengthUnit::Cm => "cm",
            LengthUnit::In => "in",
            LengthUnit::Pc => "pc",
            LengthUnit::Em => "em",
            LengthUnit::Rem => "rem",
            LengthUnit::Percent => "%",
        }
    }
}

/// A length-or-percentage declared value (`12pt`, `1.5em`, `50%`, …).
///
/// We use `f32` because CSS quantities never need more than `f32`
/// precision for typesetting work; the rest of the layout pipeline (Issue
/// 15+) is also `f32`-based. We do *not* normalise units here — see the
/// module-level note.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LengthValue {
    pub value: f32,
    pub unit: LengthUnit,
}

impl LengthValue {
    /// Convenience for tests and debug printing.
    #[must_use]
    pub fn new(value: f32, unit: LengthUnit) -> Self {
        Self { value, unit }
    }
}

/// Issue 368 — canonicalized `calc()` expression in linear form.
///
/// CSS Values 3 §10 / §10.6: a `calc()` of `+ - * /` over lengths,
/// percentages and numbers simplifies to a single sum of dimensioned
/// terms — `A·pt + B·% + C·em + D·rem`. Most real-world calc is
/// `percent ± length` (e.g. `calc(100% - 20pt)`), which this captures
/// exactly. We keep four coefficients:
///
/// * `pt` — every **absolute** length term (`px`/`pt`/`mm`/`cm`/`in`/`pc`)
///   folded into points **at parse time** (they are compile-time
///   convertible; CSS Values 3 §6.1 ratios).
/// * `percent` — the raw percent coefficient (`100.0` for `100%`); stays
///   symbolic until layout knows the containing block (extends the
///   Issue 357 percent plumbing).
/// * `em` / `rem` — font-relative coefficients folded into `pt` at
///   **compute** time once the font context is known.
///
/// The carrier is deliberately a flat linear sum so the deferred
/// `min()` / `max()` / `clamp()` (Issue 368 scope note) can compose later
/// by carrying a small tree of these — for now only `+ - * /` produce a
/// single `CalcLength`.
///
/// **Determinism:** folding uses `f64` accumulation with a fixed term
/// order (left-to-right as written, multiplication distributed at parse),
/// then narrows to `f32` once — identical native↔WASM.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CalcLength {
    /// Sum of all absolute length terms, in points.
    pub pt: f32,
    /// Raw percent coefficient (`50.0` for `50%`).
    pub percent: f32,
    /// `em` coefficient (multiplier of the element's `font-size`).
    pub em: f32,
    /// `rem` coefficient (multiplier of the root `font-size`).
    pub rem: f32,
}

impl CalcLength {
    /// A pure-points calc (no relative term). Used when an expression
    /// folds to a single absolute value at parse time.
    #[must_use]
    pub fn from_pt(pt: f32) -> Self {
        Self {
            pt,
            percent: 0.0,
            em: 0.0,
            rem: 0.0,
        }
    }

    /// `true` when every relative coefficient is zero — the calc is a
    /// plain absolute length and can be represented as a single
    /// [`LengthValue`] in points.
    #[must_use]
    pub fn is_absolute(&self) -> bool {
        self.percent == 0.0 && self.em == 0.0 && self.rem == 0.0
    }

    /// `true` when the expression carries no percent term — it can be
    /// fully resolved at compute time (em/rem folded) without a
    /// containing block.
    #[must_use]
    pub fn has_percent(&self) -> bool {
        self.percent != 0.0
    }

    /// Fold the font-relative terms into the points coefficient using the
    /// given `em` / `rem` font sizes (compute time). Returns a calc whose
    /// only remaining symbolic term is `percent`.
    #[must_use]
    pub fn fold_font(&self, em_pt: f32, rem_pt: f32) -> Self {
        Self {
            pt: self.pt + self.em * em_pt + self.rem * rem_pt,
            percent: self.percent,
            em: 0.0,
            rem: 0.0,
        }
    }
}

/// CSS-wide keyword values per CSS Cascade Level 4 §7.2.
///
/// Parsing keeps these intact; Issue 14 turns them into the appropriate
/// inherited / initial value at compute time.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KeywordValue {
    /// `inherit`
    Inherit,
    /// `initial`
    Initial,
    /// `unset`
    Unset,
    /// `auto` — used by `width` / `height` / `margin` shorthands.
    Auto,
    /// `none` — used by `border-style`.
    None,
}

impl KeywordValue {
    /// CSS spelling for snapshot output.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            KeywordValue::Inherit => "inherit",
            KeywordValue::Initial => "initial",
            KeywordValue::Unset => "unset",
            KeywordValue::Auto => "auto",
            KeywordValue::None => "none",
        }
    }
}

/// A CSS-wide keyword written as the whole value of a declaration
/// (CSS Cascade 4 §7.3), carried by [`crate::css::Property::CssWide`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CssWideKeyword {
    /// `inherit`: the parent's computed value.
    Inherit,
    /// `initial`: the property's initial value.
    Initial,
    /// `unset`: `inherit` for an inherited property, `initial` for any
    /// other.
    Unset,
}

impl CssWideKeyword {
    /// CSS spelling for snapshot output.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            CssWideKeyword::Inherit => "inherit",
            CssWideKeyword::Initial => "initial",
            CssWideKeyword::Unset => "unset",
        }
    }
}

/// Raw declared value carried by every Phase 1 property variant.
///
/// `CssValue` is intentionally a thin sum: parsing produces *one* of these
/// per declaration and the cascade transports them verbatim. Per-property
/// validity (e.g. "`font-weight` may not be a `Color`") is enforced by
/// the parser by only emitting the variant that matches the property's
/// grammar; Issue 14 does **not** need to re-validate.
#[derive(Clone, Debug, PartialEq)]
pub enum CssValue {
    /// `12pt`, `1.5em`, `50%`, …
    Length(LengthValue),
    /// Issue 368 — a `calc()` expression in canonicalized linear form.
    /// Only emitted when the expression cannot reduce to a single
    /// [`LengthValue`] (i.e. it mixes dimension classes, e.g.
    /// `calc(100% - 20pt)` or `calc(1em + 2pt)`); a pure-absolute
    /// `calc()` reduces to [`CssValue::Length`] at parse so the
    /// downstream compute / layout plumbing is untouched for it.
    Calc(CalcLength),
    /// `#rrggbb`, `rgb(…)`, named colour, `cmyk(…)`, `device-cmyk(…)`.
    /// Carries the [`Color`] enum so CMYK-vs-sRGB intent flows through
    /// the cascade; the rasteriser / PDF emitter reads through
    /// [`Color::to_rgb_fallback`] until Issue 73 / 74 land managed
    /// conversion.
    Color(Color),
    /// Bare number — currently only `font-weight: 400`.
    Number(f32),
    /// Identifier — e.g. `serif`, `bold`, `solid`. We keep idents *as
    /// written* (no canonicalisation) so Issue 14 can decide what to do
    /// with values it doesn't otherwise understand.
    Ident(AtomString),
    /// CSS-wide keyword (`inherit`, `initial`, `unset`, `auto`, `none`).
    Keyword(KeywordValue),
}

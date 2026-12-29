//! Page geometry: [`PageSize`], [`Orientation`], [`Margins`], and the
//! print-production [`MarksSpec`], [`Bleed`] and [`Insets`].
//!
//! All dimensions live in **points** (1/72 inch), matching the layout
//! pipeline and the PDF emit pass. The named-size constants stay as
//! `const` constructors so they participate in `const` contexts and the
//! snapshot tests.
//!
//! [`PageSize`] covers the named print sizes a designer is likely to ask
//! for (A3, A4, A5, Letter, Legal, Tabloid) plus a `Custom` escape hatch
//! for everything else. Width / height are reached via methods so a new
//! variant does not touch every call site.

/// Page orientation.
///
/// [`Orientation::Portrait`] is the default and matches the
/// canonical-width / canonical-height of each named [`PageSize`].
/// [`Orientation::Landscape`] swaps the two — the effective MediaBox
/// becomes (height, width). The pipeline applies the swap inside
/// [`PageSize::dimensions_for_orientation`] so every downstream stage
/// sees a single `(width, height)` pair without further branching.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Orientation {
    /// Width is the page's canonical short side, height the long side.
    #[default]
    Portrait,
    /// Width is the page's canonical long side, height the short side
    /// — i.e. the page is rotated 90° relative to portrait.
    Landscape,
}

impl Orientation {
    /// The names [`Orientation::parse_lenient`] accepts, one per variant,
    /// for the error messages of the surfaces that call it.
    pub const NAMES: &'static [&'static str] = &["portrait", "landscape"];

    /// Parse an orientation name leniently (ASCII case-insensitive).
    ///
    /// The single source of truth for the `portrait` / `landscape`
    /// vocabulary. Request surfaces that accept an orientation string —
    /// today only the HTTP server's `POST /render` body — call through
    /// here rather than hand-rolling the match, so the accepted spellings
    /// live in exactly one place (review consolidation: this table lived
    /// in `otisk-server/src/routes/render.rs` before this).
    ///
    /// | input (any case) | maps to                    |
    /// |------------------|----------------------------|
    /// | `"portrait"`     | [`Orientation::Portrait`]   |
    /// | `"landscape"`    | [`Orientation::Landscape`]  |
    /// | anything else    | `None`                      |
    ///
    /// Returns `None` for an unknown name; the caller owns the error
    /// contract (the server turns `None` into a `400` carrying the
    /// offending input).
    #[must_use]
    pub fn parse_lenient(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "portrait" => Some(Self::Portrait),
            "landscape" => Some(Self::Landscape),
            _ => None,
        }
    }
}

/// Trim-box dimensions of one page in points.
///
/// Issue 33 expanded the Phase-1 single-variant struct into an enum so
/// designers can pick from the common named sizes or a fully custom
/// width/height pair. Width / height are reached via [`PageSize::width`]
/// / [`PageSize::height`] (or [`PageSize::dimensions_for_orientation`]
/// when an [`Orientation`] is in play).
///
/// All named-size dimensions are derived from the canonical mm / inch
/// definitions and rounded to four decimal places — the precision PDF
/// readers use in `/MediaBox` annotations. Custom sizes carry whatever
/// the caller passed in.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum PageSize {
    /// ISO 216 A3 — 297 × 420 mm → 841.8898 × 1190.5512 pt.
    A3,
    /// ISO 216 A4 — 210 × 297 mm → 595.2756 × 841.8898 pt. The Phase 1
    /// default and the one every existing snapshot test pins.
    A4,
    /// ISO 216 A5 — 148 × 210 mm → 419.5276 × 595.2756 pt.
    A5,
    /// US Letter — 8.5 × 11 in → 612 × 792 pt.
    Letter,
    /// US Legal — 8.5 × 14 in → 612 × 1008 pt.
    Legal,
    /// US Tabloid (a.k.a. Ledger landscape) — 11 × 17 in → 792 × 1224 pt.
    Tabloid,
    /// Caller-supplied custom width × height in points.
    Custom {
        /// Trim-box width in points.
        width_pt: f32,
        /// Trim-box height in points.
        height_pt: f32,
    },
}

impl PageSize {
    /// Portrait width in points.
    ///
    /// For the named ISO / US sizes this is the canonical short side;
    /// for [`PageSize::Custom`] it is whatever the caller passed.
    /// Composes with [`PageSize::dimensions_for_orientation`] when an
    /// [`Orientation`] is in play.
    #[must_use]
    pub fn width(&self) -> f32 {
        match *self {
            // 297 mm × 72 / 25.4 = 841.8898 pt.
            PageSize::A3 => 841.8898,
            // 210 mm × 72 / 25.4 = 595.2756 pt. Pinned by every Phase 1
            // snapshot test — do not drift this without updating those
            // tests AND running the WASM parity gate.
            PageSize::A4 => 595.2756,
            // 148 mm × 72 / 25.4 = 419.5276 pt.
            PageSize::A5 => 419.5276,
            // 8.5 in × 72 = 612 pt.
            PageSize::Letter => 612.0,
            // 8.5 in × 72 = 612 pt.
            PageSize::Legal => 612.0,
            // 11 in × 72 = 792 pt.
            PageSize::Tabloid => 792.0,
            PageSize::Custom { width_pt, .. } => width_pt,
        }
    }

    /// Portrait height in points. See [`PageSize::width`] for the
    /// orientation contract.
    #[must_use]
    pub fn height(&self) -> f32 {
        match *self {
            // 420 mm × 72 / 25.4 = 1190.5512 pt.
            PageSize::A3 => 1190.5512,
            // 297 mm × 72 / 25.4 = 841.8898 pt.
            PageSize::A4 => 841.8898,
            // 210 mm × 72 / 25.4 = 595.2756 pt.
            PageSize::A5 => 595.2756,
            // 11 in × 72 = 792 pt.
            PageSize::Letter => 792.0,
            // 14 in × 72 = 1008 pt.
            PageSize::Legal => 1008.0,
            // 17 in × 72 = 1224 pt.
            PageSize::Tabloid => 1224.0,
            PageSize::Custom { height_pt, .. } => height_pt,
        }
    }

    /// Effective `(width, height)` after applying `orientation`.
    ///
    /// [`Orientation::Portrait`] returns the canonical pair as-is;
    /// [`Orientation::Landscape`] swaps them so the pipeline only ever
    /// reads a single `(width, height)` and never has to branch on
    /// orientation downstream. Composes with [`PageSize::Custom`] too:
    /// a `Custom { width_pt: 100, height_pt: 200 }` rotated landscape
    /// becomes `(200, 100)`.
    #[must_use]
    pub fn dimensions_for_orientation(&self, orientation: Orientation) -> (f32, f32) {
        let (w, h) = (self.width(), self.height());
        match orientation {
            Orientation::Portrait => (w, h),
            Orientation::Landscape => (h, w),
        }
    }

    /// Construct a custom page size. Both arguments are in points.
    ///
    /// Convenience wrapper around [`PageSize::Custom`] — the enum
    /// variant is the preferred spelling for pattern matches; this
    /// function is for fluent builder chains.
    #[must_use]
    pub const fn custom(width_pt: f32, height_pt: f32) -> Self {
        Self::Custom {
            width_pt,
            height_pt,
        }
    }

    /// The names [`PageSize::parse_lenient`] accepts, one per named
    /// variant, for the error messages of the surfaces that call it.
    pub const NAMES: &'static [&'static str] = &["A3", "A4", "A5", "Letter", "Legal", "Tabloid"];

    /// Parse a **named** page size leniently (ASCII case-insensitive so
    /// `"a4"` and `"A4"` both work).
    ///
    /// The single source of truth for the named-size vocabulary. Request
    /// surfaces that turn a size string into a [`PageSize`] — today the
    /// HTTP server's `POST /render` body — call through here rather than
    /// hand-rolling the match, so the accepted names live in exactly one
    /// place (review consolidation: this table lived in
    /// `otisk-server/src/routes/render.rs` before this).
    ///
    /// | input (any case) | maps to             |
    /// |------------------|---------------------|
    /// | `"a3"`           | [`PageSize::A3`]     |
    /// | `"a4"`           | [`PageSize::A4`]     |
    /// | `"a5"`           | [`PageSize::A5`]     |
    /// | `"letter"`       | [`PageSize::Letter`] |
    /// | `"legal"`        | [`PageSize::Legal`]  |
    /// | `"tabloid"`      | [`PageSize::Tabloid`]|
    /// | anything else    | `None`              |
    ///
    /// Only the *named* variants are reachable this way — [`PageSize::Custom`]
    /// has no name and is built from an explicit `{ w_mm, h_mm }` pair by
    /// the caller. Returns `None` for an unknown name; the caller owns the
    /// error contract (the server turns `None` into a `400` carrying the
    /// offending input and the list of valid names).
    #[must_use]
    pub fn parse_lenient(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "a3" => Some(Self::A3),
            "a4" => Some(Self::A4),
            "a5" => Some(Self::A5),
            "letter" => Some(Self::Letter),
            "legal" => Some(Self::Legal),
            "tabloid" => Some(Self::Tabloid),
            _ => None,
        }
    }
}

/// Per-side margins in points. `+y` is downward, so `top` is at the page
/// top and `bottom` is at the page bottom.
///
/// Phase 1 only used [`Margins::uniform`] but the struct has always been
/// per-side; Issue 33 (Phase 2) is when the public builder surface
/// exposes the non-uniform form via
/// [`crate::EngineBuilder::with_margins`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Margins {
    /// Top inset in points (distance from the page top to the content
    /// area).
    pub top: f32,
    /// Right inset in points.
    pub right: f32,
    /// Bottom inset in points.
    pub bottom: f32,
    /// Left inset in points.
    pub left: f32,
}

impl Margins {
    /// 25 mm on every side: the Phase 1 default, equivalent to
    /// `Margins::uniform(25.0 * 72.0 / 25.4)`.
    ///
    /// The literal `70.86614` is the f32 rounding of `25.0 * 72.0 /
    /// 25.4`; matching that exact bit pattern is what keeps the
    /// `RenderOptions::default()` flow byte-identical to the Phase 1
    /// pipeline, which computed the value inline.
    pub const DEFAULT: Margins = Margins::uniform(70.86614);

    /// Construct uniform margins (`top == right == bottom == left`).
    #[must_use]
    pub const fn uniform(value: f32) -> Self {
        Self {
            top: value,
            right: value,
            bottom: value,
            left: value,
        }
    }

    /// Construct per-side margins.
    #[must_use]
    pub const fn new(top: f32, right: f32, bottom: f32, left: f32) -> Self {
        Self {
            top,
            right,
            bottom,
            left,
        }
    }

    /// Construct uniform margins from a millimeter value.
    ///
    /// `mm × 72 / 25.4` is the canonical mm-to-pt conversion the rest
    /// of the engine uses; the [`crate::EngineBuilder::with_margins_mm`]
    /// convenience setter goes through this same path so the Phase 1
    /// CLI flag (`otisk render --margins …`) keeps working.
    #[must_use]
    pub fn uniform_mm(mm: f32) -> Self {
        Self::uniform(mm * 72.0 / 25.4)
    }
}

impl Default for Margins {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Issue 55 + Issue 81 — printer's-mark toggles for a single page.
///
/// CSS Paged Media 3 §3.2 defines `marks` as a space-separated list of
/// the keywords `crop`, `cross` and `registration` (or `none`). Issue 55
/// shipped `crop` + `cross` (both painted in DeviceRGB black); Issue 81
/// adds `registration`, which upgrades the register-cross marks to the
/// PDF DeviceN "All" plates colour space so they print on every ink
/// plate (CMYK + every spot) — the standard print-shop alignment cue.
///
/// `MarksSpec::NONE` is the all-off initial value and the byte-pinned
/// short-circuit the WASM-parity baseline keys off — when no flag is
/// set the PDF emit pass skips every mark-related write.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MarksSpec {
    /// `marks: crop` — emit four L-shaped trim-corner marks.
    pub crop: bool,
    /// `marks: cross` — emit register-cross marks at the midpoints of
    /// every TrimBox edge (painted in DeviceRGB black by default).
    pub cross: bool,
    /// Issue 81 — `marks: registration`. When set, the register-cross
    /// marks are emitted in a DeviceN "All" plates colour space so they
    /// print on every CMYK plate + every spot ink (the standard
    /// alignment cue print shops use). Implies cross marks: the
    /// emission path always lays down a register cross whenever this
    /// flag is set, even if `cross` is `false`.
    pub registration: bool,
}

impl MarksSpec {
    /// All flags off. Initial value for the `marks` descriptor per CSS
    /// Paged Media 3 §3.2; pin-stable across the WASM parity gate
    /// because the 5 baseline fixtures don't declare `marks`.
    pub const NONE: MarksSpec = MarksSpec {
        crop: false,
        cross: false,
        registration: false,
    };

    /// `true` when at least one mark is enabled — the PDF emit pass
    /// uses this as the single short-circuit predicate for the
    /// mark-emission walk. `registration` counts here because it
    /// implies a register-cross painted in the All-plates colour space.
    #[must_use]
    pub const fn any(&self) -> bool {
        self.crop || self.cross || self.registration
    }

    /// Issue 81 — `true` when the page must emit a register-cross
    /// (either in black, when `cross` alone is set, or in the
    /// All-plates DeviceN colour space, when `registration` is set).
    /// `registration` implies a cross even if `cross == false`.
    #[must_use]
    pub const fn any_cross(&self) -> bool {
        self.cross || self.registration
    }
}

/// Issue 55 — per-side bleed amounts in points.
///
/// CSS Paged Media 3 §3.2 allows a single `<length>` (uniform on every
/// side) or four per-side longhands (`bleed-top` etc.). Phase 3 ships
/// the uniform form only; per-side bleed is a Phase 4 follow-up
/// (Issue 55.1). Storing four sides keeps the type forward-compatible.
///
/// The values are in PDF points (1/72 inch) — the same coordinate
/// system every other geometry struct uses, so the PDF emit pass can
/// add them to MediaBox edges without a unit conversion.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Bleed {
    /// Bleed past the top edge of the TrimBox, in points.
    pub top: f32,
    /// Bleed past the right edge of the TrimBox, in points.
    pub right: f32,
    /// Bleed past the bottom edge of the TrimBox, in points.
    pub bottom: f32,
    /// Bleed past the left edge of the TrimBox, in points.
    pub left: f32,
}

impl Bleed {
    /// All-zero bleed — the initial value per CSS Paged Media 3 §3.2
    /// when `marks` is absent. The PDF emit pass keeps `MediaBox ==
    /// TrimBox` in this case, which is the pre-Issue-55 byte
    /// invariant the WASM-parity baseline pins.
    pub const ZERO: Bleed = Bleed {
        top: 0.0,
        right: 0.0,
        bottom: 0.0,
        left: 0.0,
    };

    /// Uniform bleed on every side. The `value_pt` is in PDF points.
    #[must_use]
    pub const fn uniform(value_pt: f32) -> Self {
        Self {
            top: value_pt,
            right: value_pt,
            bottom: value_pt,
            left: value_pt,
        }
    }

    /// Uniform bleed expressed in millimetres — convenience wrapper
    /// matching [`Margins::uniform_mm`].
    #[must_use]
    pub fn uniform_mm(mm: f32) -> Self {
        Self::uniform(mm * 72.0 / 25.4)
    }

    /// `true` when every side is exactly zero. Pure equality on the
    /// `f32` bit pattern — the resolver only ever writes `0.0` or a
    /// declared value, so a `Bleed::ZERO` instance always trips this.
    #[must_use]
    pub fn is_zero(&self) -> bool {
        self.top == 0.0 && self.right == 0.0 && self.bottom == 0.0 && self.left == 0.0
    }
}

/// Issue 100 / 126 — per-side ArtBox insets in points.
///
/// PDF 1.7 §14.11.2 / PDF/X-4 §6.3 require `TrimBox ⊇ ArtBox`. The
/// engine derives the ArtBox by shrinking the TrimBox inward by these
/// per-side amounts; the initial value is [`Insets::ZERO`] which keeps
/// `ArtBox == TrimBox` (the pre-Issue-100 byte invariant the
/// WASM-parity baseline pins).
///
/// Issue 100 shipped a single `f32` (uniform inset) under the
/// `art-box: <length>` shorthand. Issue 126 widens to four per-side
/// values mirroring [`Bleed`] so the four `art-box-top` /
/// `art-box-right` / `art-box-bottom` / `art-box-left` longhands map
/// 1:1 onto the struct. The uniform shorthand path is preserved by
/// writing the same value to all four sides — the WASM-parity
/// fixtures (none of which declare `art-box`) hit the
/// [`Insets::ZERO`] arm and stay byte-identical.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Insets {
    /// Inset from the top edge of the TrimBox, in points.
    pub top: f32,
    /// Inset from the right edge of the TrimBox, in points.
    pub right: f32,
    /// Inset from the bottom edge of the TrimBox, in points.
    pub bottom: f32,
    /// Inset from the left edge of the TrimBox, in points.
    pub left: f32,
}

impl Insets {
    /// All-zero insets — the initial value when no `art-box` is
    /// declared. `ArtBox == TrimBox` follows; the PDF emit pass still
    /// writes an explicit `/ArtBox` dict entry per PDF/X-4 §6.3.
    pub const ZERO: Insets = Insets {
        top: 0.0,
        right: 0.0,
        bottom: 0.0,
        left: 0.0,
    };

    /// Uniform inset on every side. The `value_pt` is in PDF points.
    /// The Issue 100 `art-box: <length>` shorthand routes through
    /// this constructor at parse time so the four sides receive the
    /// exact same `f32` bit pattern — preserving the byte-identical
    /// output the WASM-parity baseline pins.
    #[must_use]
    pub const fn uniform(value_pt: f32) -> Self {
        Self {
            top: value_pt,
            right: value_pt,
            bottom: value_pt,
            left: value_pt,
        }
    }

    /// `true` when every side is exactly zero. Pure equality on the
    /// `f32` bit pattern — the resolver only ever writes `0.0` or a
    /// declared value, so an [`Insets::ZERO`] instance always trips
    /// this.
    #[must_use]
    pub fn is_zero(&self) -> bool {
        self.top == 0.0 && self.right == 0.0 && self.bottom == 0.0 && self.left == 0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every listed name parses, to a different variant, in declaration
    /// order. The `match` is exhaustive so a new variant does not compile
    /// until it is placed here, which is the reminder to list its name.
    #[test]
    fn names_parse_to_every_variant_in_order() {
        for (i, name) in PageSize::NAMES.iter().enumerate() {
            let size = PageSize::parse_lenient(name).expect("listed name parses");
            let index = match size {
                PageSize::A3 => 0,
                PageSize::A4 => 1,
                PageSize::A5 => 2,
                PageSize::Letter => 3,
                PageSize::Legal => 4,
                PageSize::Tabloid => 5,
                PageSize::Custom { .. } => unreachable!("Custom has no name"),
            };
            assert_eq!(index, i, "{name}");
        }
        assert_eq!(PageSize::NAMES.len(), 6);
        for (i, name) in Orientation::NAMES.iter().enumerate() {
            let index = match Orientation::parse_lenient(name).expect("listed name parses") {
                Orientation::Portrait => 0,
                Orientation::Landscape => 1,
            };
            assert_eq!(index, i, "{name}");
        }
        assert_eq!(Orientation::NAMES.len(), 2);
    }

    /// Tolerance for the named-size dimensions. PDF readers round
    /// `/MediaBox` to four decimal places; anything tighter would just
    /// pin the literal in [`PageSize::width`] / [`PageSize::height`].
    const SIZE_EPS: f32 = 1e-3;

    /// One row of the named-size truth table — keeps the matrix
    /// readable and the per-row diff focused if a constant ever drifts.
    fn assert_size(size: PageSize, expected_w: f32, expected_h: f32) {
        let (w, h) = (size.width(), size.height());
        assert!(
            (w - expected_w).abs() < SIZE_EPS,
            "{size:?}.width() = {w}, expected ≈ {expected_w}",
        );
        assert!(
            (h - expected_h).abs() < SIZE_EPS,
            "{size:?}.height() = {h}, expected ≈ {expected_h}",
        );
    }

    // -------------------------------------------------------------------
    // PageSize::width / height for every named size (Issue 33 scope).
    // -------------------------------------------------------------------

    #[test]
    fn named_page_sizes_match_canonical_dimensions() {
        // ISO 216 metric series — converted from mm via `× 72 / 25.4`.
        assert_size(PageSize::A3, 841.8898, 1190.5512);
        assert_size(PageSize::A4, 595.2756, 841.8898);
        assert_size(PageSize::A5, 419.5276, 595.2756);
        // ANSI / US Letter series — `× 72` per inch, exact integers.
        assert_size(PageSize::Letter, 612.0, 792.0);
        assert_size(PageSize::Legal, 612.0, 1008.0);
        assert_size(PageSize::Tabloid, 792.0, 1224.0);
    }

    /// Phase 1 pinned A4 at this exact f32 bit pattern; every snapshot
    /// test and the WASM parity baseline (Issue 31) keys off it. A
    /// future spec edit that wants to drift the value must update those
    /// tests deliberately — this assertion makes the drift impossible
    /// to land accidentally.
    #[test]
    fn a4_dimensions_are_bit_pinned() {
        assert_eq!(PageSize::A4.width().to_bits(), 595.2756_f32.to_bits());
        assert_eq!(PageSize::A4.height().to_bits(), 841.8898_f32.to_bits());
    }

    #[test]
    fn custom_page_size_carries_dimensions_verbatim() {
        let custom = PageSize::custom(100.0, 250.0);
        assert_eq!(custom.width(), 100.0);
        assert_eq!(custom.height(), 250.0);
    }

    // -------------------------------------------------------------------
    // Orientation — landscape swaps (w, h).
    // -------------------------------------------------------------------

    #[test]
    fn portrait_orientation_keeps_canonical_dimensions() {
        let (w, h) = PageSize::A4.dimensions_for_orientation(Orientation::Portrait);
        assert_eq!(w, PageSize::A4.width());
        assert_eq!(h, PageSize::A4.height());
    }

    #[test]
    fn landscape_orientation_swaps_width_and_height() {
        let (w, h) = PageSize::A4.dimensions_for_orientation(Orientation::Landscape);
        // A4 landscape ≈ 841.89 × 595.28 pt. We use the original A4 in
        // both halves of the assertion so any future change to the A4
        // bit pattern propagates cleanly without re-baselining.
        assert_eq!(w, PageSize::A4.height());
        assert_eq!(h, PageSize::A4.width());
    }

    #[test]
    fn landscape_orientation_also_swaps_custom_sizes() {
        let custom = PageSize::custom(123.0, 456.0);
        let (w, h) = custom.dimensions_for_orientation(Orientation::Landscape);
        assert_eq!((w, h), (456.0, 123.0));
    }

    /// Default orientation is portrait — exercised implicitly by every
    /// snapshot test, pinned here so a deliberate flip needs a code
    /// change that this assertion will catch.
    #[test]
    fn orientation_default_is_portrait() {
        assert_eq!(Orientation::default(), Orientation::Portrait);
    }

    // -------------------------------------------------------------------
    // Margins — uniform, per-side, mm conversion.
    // -------------------------------------------------------------------

    #[test]
    fn margins_uniform_sets_all_four_sides() {
        let m = Margins::uniform(10.0);
        assert_eq!(m.top, 10.0);
        assert_eq!(m.right, 10.0);
        assert_eq!(m.bottom, 10.0);
        assert_eq!(m.left, 10.0);
    }

    #[test]
    fn margins_new_keeps_per_side_values_distinct() {
        // Non-uniform values pulled from the issue spec's 30/20/30/20
        // mm worked example — converted here to points so the math
        // matches the integration test in `pipeline_tests.rs`.
        let m = Margins::new(30.0, 20.0, 30.0, 20.0);
        assert_eq!(m.top, 30.0);
        assert_eq!(m.right, 20.0);
        assert_eq!(m.bottom, 30.0);
        assert_eq!(m.left, 20.0);
        // Crucially: top != right — the struct does not collapse the
        // distinct values into a single uniform inset.
        assert_ne!(m.top, m.right);
    }

    #[test]
    fn margins_uniform_mm_converts_to_points() {
        // 25 mm → 25 × 72 / 25.4 ≈ 70.866 pt.
        let m = Margins::uniform_mm(25.0);
        assert!((m.top - 70.8661).abs() < 1e-3);
        assert!((m.right - 70.8661).abs() < 1e-3);
        assert!((m.bottom - 70.8661).abs() < 1e-3);
        assert!((m.left - 70.8661).abs() < 1e-3);
    }

    /// The Phase 1 default margin lives in [`Margins::DEFAULT`]; its
    /// bit pattern is what makes the `RenderOptions::default()` flow
    /// byte-identical to the Phase-1 pipeline. If this test ever fails,
    /// the WASM parity SHA-256s in Issue 31 will fail too.
    #[test]
    fn margins_default_bit_pattern_matches_25mm_in_points() {
        let expected: f32 = 25.0_f32 * 72.0_f32 / 25.4_f32;
        assert_eq!(Margins::DEFAULT.top.to_bits(), expected.to_bits());
        assert_eq!(Margins::DEFAULT.right.to_bits(), expected.to_bits());
        assert_eq!(Margins::DEFAULT.bottom.to_bits(), expected.to_bits());
        assert_eq!(Margins::DEFAULT.left.to_bits(), expected.to_bits());
    }

    // -------------------------------------------------------------------
    // Issue 55 — `MarksSpec` + `Bleed`.
    // -------------------------------------------------------------------

    #[test]
    fn marks_none_has_no_flags() {
        let m = MarksSpec::NONE;
        assert!(!m.crop);
        assert!(!m.cross);
        assert!(!m.registration);
        assert!(!m.any());
        assert!(!m.any_cross());
    }

    #[test]
    fn marks_any_returns_true_when_either_flag_set() {
        assert!(MarksSpec {
            crop: true,
            cross: false,
            registration: false,
        }
        .any());
        assert!(MarksSpec {
            crop: false,
            cross: true,
            registration: false,
        }
        .any());
        assert!(MarksSpec {
            crop: true,
            cross: true,
            registration: false,
        }
        .any());
        // Issue 81 — `registration` alone implies a register-cross mark.
        assert!(MarksSpec {
            crop: false,
            cross: false,
            registration: true,
        }
        .any());
        assert!(MarksSpec {
            crop: false,
            cross: false,
            registration: true,
        }
        .any_cross());
    }

    #[test]
    fn bleed_zero_is_all_sides_zero() {
        let b = Bleed::ZERO;
        assert_eq!(b.top, 0.0);
        assert_eq!(b.right, 0.0);
        assert_eq!(b.bottom, 0.0);
        assert_eq!(b.left, 0.0);
        assert!(b.is_zero());
    }

    #[test]
    fn bleed_uniform_mm_matches_mm_to_pt_conversion() {
        let b = Bleed::uniform_mm(3.0);
        let expected = 3.0_f32 * 72.0 / 25.4;
        assert!((b.top - expected).abs() < 1e-6);
        assert!((b.right - expected).abs() < 1e-6);
        assert!((b.bottom - expected).abs() < 1e-6);
        assert!((b.left - expected).abs() < 1e-6);
        assert!(!b.is_zero());
    }
}

//! Extracted from `assemble.rs` — pure code motion (structural split).
//! See `mod.rs` for the pipeline entry point.

use super::*;

/// Issue 97 — debug-format the typed [`Color`] fill carrier on a rect
/// fragment. Mirrors the pre-Issue-97 sRGB hex form for `Color::Rgb` (so
/// determinism snapshots and existing tests don't churn) and falls back
/// to the parser-stable CMYK / Named / Spot representation for the wider
/// variants.
pub(crate) fn fmt_fill(fill: Option<&otisk_style::css::value::Color>) -> String {
    use otisk_style::css::value::Color;
    match fill {
        Some(Color::Rgb(c)) => format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b),
        Some(Color::Cmyk { c, m, y, k, mode }) => {
            format!("{:?}({:.3},{:.3},{:.3},{:.3})", mode, c, m, y, k)
        }
        Some(Color::Named { name, .. }) => format!("named({})", name),
        Some(Color::Spot { name, .. }) => format!("spot({})", name),
        // Issue 99 — `CurrentColor` is a parse-time sentinel; should be
        // resolved by the cascade before reaching the fragment debug
        // formatter. Emit a stable token so a leak is visible in
        // snapshot diffs without panicking.
        Some(Color::CurrentColor) => "currentColor".to_owned(),
        // Issue 99 — `color-mix(...)` carries the unresolved AST. The
        // cascade resolves it via `mix_colors` before fragments are
        // built; reaching here in the formatter means a leak. Emit a
        // stable, parseable token for snapshot diffs.
        Some(Color::Mix { space, .. }) => format!("color-mix(in {space})"),
        None => "none".to_owned(),
    }
}

pub(crate) fn fmt_edge(e: &BorderEdge) -> String {
    // Issue 98 — `BorderEdge` is no longer `Copy`; consume by reference
    // and collapse the typed `Color` via the naïve fallback for the
    // hex digest. (The PDF emit pass dispatches on the typed variant.)
    let rgb = e.color.to_rgb_fallback();
    format!(
        "({:.4} {:?} #{:02x}{:02x}{:02x})",
        e.width, e.style, rgb.r, rgb.g, rgb.b
    )
}

pub(crate) fn fmt_radii(r: BorderRadii) -> String {
    format!(
        "[tl={:.4}/{:.4} tr={:.4}/{:.4} br={:.4}/{:.4} bl={:.4}/{:.4}]",
        r.top_left.rx,
        r.top_left.ry,
        r.top_right.rx,
        r.top_right.ry,
        r.bottom_right.rx,
        r.bottom_right.ry,
        r.bottom_left.rx,
        r.bottom_left.ry,
    )
}

/// `Ord` wrapper around `f32` so the canonical fragment sort is
/// total. `f32` is only `PartialOrd`; NaN is impossible in the
/// fragment stream (coordinates come from taffy + the shaper, both of
/// which guarantee finite values), but the wrapper still treats NaN as
/// greater-than-everything for defensiveness.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FloatKey(pub(crate) f32);

impl Eq for FloatKey {}

impl PartialOrd for FloatKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for FloatKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.partial_cmp(&other.0).unwrap_or_else(|| {
            // NaN handling: sort NaN last. Should not occur in practice.
            match (self.0.is_nan(), other.0.is_nan()) {
                (true, true) => std::cmp::Ordering::Equal,
                (true, false) => std::cmp::Ordering::Greater,
                (false, true) => std::cmp::Ordering::Less,
                (false, false) => std::cmp::Ordering::Equal,
            }
        })
    }
}

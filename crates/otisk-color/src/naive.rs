//! Shared, determinism-sensitive colour math — the single source of
//! truth for the naïve sRGB → CMYK GCR formula and the byte-stability
//! rounding helper that used to be copy-pasted across the colour and
//! PDF-emit crates.
//!
//! ## Why this module exists
//!
//! A Phase-4 review found the naïve RGB→CMYK gray-component-replacement
//! (GCR) formula inlined verbatim in **six** places
//! ([`crate::icc::IccTransform::convert`], [`crate::mix`]'s
//! `fallback_cmyk_quad`, `otisk_pdf::pdf::content`,
//! `otisk_pdf::pdf::shadow`, `otisk_pdf::pdf::emit`'s gradient stops,
//! and `otisk::color_bridge`), plus the `round_milli` 0.001-step helper
//! in three (`crate::convert`, `crate::mix`, `otisk_pdf::pdf::content`).
//! The copies had drifted in **policy** — different pure-black guards,
//! some clamp K and some do not, some round and some only clamp — but
//! the underlying float **arithmetic** was byte-for-byte identical.
//!
//! This module owns the *arithmetic* in [`naive_rgb_to_cmyk`] (raw —
//! no clamp, no round, no guard) and, on top of it, **two canonical
//! policy-tier wrappers** that harmonise the black-guard / clamp /
//! rounding that used to be copy-pasted (and subtly drifted) at every
//! call site:
//!
//! * [`naive_rgb_to_cmyk_guarded`] — the **COMPUTE** tier: epsilon
//!   black-guard ([`F32_EPS`]), clamp all four channels to `[0, 1]`,
//!   **no** rounding. Used by the in-engine colour-conversion paths
//!   (`crate::icc`, `crate::mix`) whose outputs feed further math.
//! * [`naive_rgb_to_cmyk_pdf`] — the **EMIT** tier: exact black-guard
//!   (`k >= 1.0`) then [`round_milli`] on all four channels (which also
//!   clamps). Used by the PDF-emit paths (`otisk_pdf::pdf::content`,
//!   `::shadow`, `::emit` gradient stops, `otisk::color_bridge`) that
//!   serialise the quadruple into the byte stream.
//!
//! Consolidating the six drifted local policies into these two tiers is
//! an **intentional** byte change at some sites (see each wrapper's doc
//! for which sites gain rounding/clamping); the SHA-parity + visual-
//! regression goldens are re-baselined deliberately when it moves them.
//!
//! ## Determinism (native + WASM parity — Issue 31)
//!
//! Everything here is pure-Rust `f32` with no platform intrinsics and no
//! `fma`. Floating-point addition/subtraction is **not** associative, so
//! the SHA-parity contract (`tests/wasm_parity.rs`) is sensitive to the
//! exact operation order below. Do not reorder or reassociate.

/// Naïve sRGB → CMYK gray-component-replacement (GCR) — the pure-`f32`
/// approximation the engine uses on every target so the emitted PDF byte
/// stream is platform-independent.
///
/// The formula (ISO 12647-2 §B.2 print-side reference; the inverse of
/// [`crate::Color::to_rgb_fallback`]'s
/// `R = (1-C)·(1-K)` … reconstruction):
///
/// ```text
/// K = 1 - max(R, G, B)
/// C = (1 - R - K) / (1 - K)
/// M = (1 - G - K) / (1 - K)
/// Y = (1 - B - K) / (1 - K)
/// ```
///
/// Inputs are normalised components in `[0, 1]` (callers divide a `u8`
/// channel by `255.0`, or pass an already-clamped ICC sample). The
/// returned tuple is `(c, m, y, k)`, **raw** — unclamped, unrounded,
/// unguarded.
///
/// # Byte-stability contract — DO NOT REORDER
///
/// This replaces six call sites that each inlined this identical
/// operation sequence. Because `f32` add/sub is not associative, the
/// goldens are bit-sensitive to every operation below and its order:
///
/// * `r.max(g).max(b)` — left-to-right, exactly this chaining.
/// * `inv_k = 1.0 - k` — the single reciprocal factor, computed once.
///   (The former `crate::mix` copy divided by an inline `(1.0 - k)`;
///   binding it to `inv_k` is bit-identical because `1.0 - k` is one
///   deterministic `f32` op that yields the same bits every time.)
/// * `(1.0 - r - k)` — evaluated left-associatively as `((1.0 - r) - k)`.
///
/// No FMA, no fused reassociation, no `mul_add`.
///
/// # Pure black / `NaN` — the guard lives in the policy wrappers
///
/// When `max(r, g, b) == 0` (pure black) the factor `inv_k = 1 - K` is
/// `0` and the C/M/Y quotients are `0.0 / 0.0 = NaN`. This function does
/// **not** guard that case; the two canonical wrappers do, consolidating
/// the six drifted historical thresholds into two tiers:
///
/// * COMPUTE tier — [`naive_rgb_to_cmyk_guarded`], `k >= 1.0 - F32_EPS`.
/// * EMIT tier — [`naive_rgb_to_cmyk_pdf`], `k >= 1.0`.
///
/// Prefer a wrapper. If you call this raw fn directly you **must** guard
/// on the returned `k` and **discard the (possibly `NaN`) C/M/Y** for the
/// pure-black branch. For any input that survives a guard, `inv_k > 0`
/// and the quotients are finite, exactly as in the pre-refactor
/// `guard-then-divide` order.
#[must_use]
pub fn naive_rgb_to_cmyk(r: f32, g: f32, b: f32) -> (f32, f32, f32, f32) {
    let k = 1.0 - r.max(g).max(b);
    let inv_k = 1.0 - k;
    let c = (1.0 - r - k) / inv_k;
    let m = (1.0 - g - k) / inv_k;
    let y = (1.0 - b - k) / inv_k;
    (c, m, y, k)
}

/// Round a colour component to 3 decimal places (the `0.001` precision
/// policy from the Issue 73/74 brief) after clamping to `[0, 1]`.
///
/// # Byte-stability contract
///
/// This is the rounding step that makes the emitted PDF colour operands
/// platform-independent: `f32::round` is a pure-Rust intrinsic with no
/// FMA and no libm call, so `(v.clamp(0.0, 1.0) * 1000.0).round() /
/// 1000.0` produces identical bits on every Tier-1 target (native +
/// WASM). The SHA-parity goldens depend on this exact `* 1000.0` /
/// `.round()` / `/ 1000.0` scaling; do not swap it for a
/// `format!("{:.3}")`, a different multiplier, or a fused expression.
///
/// # Rounding is per-site policy
///
/// Not every call site rounds — `pdf::shadow`, `pdf::emit` gradient
/// stops, and `color_bridge` clamp (or pass through) only. Call this
/// **only** where the pre-refactor code rounded (`convert`, `mix`,
/// `pdf::content`).
#[must_use]
pub fn round_milli(v: f32) -> f32 {
    (v.clamp(0.0, 1.0) * 1000.0).round() / 1000.0
}

/// The `f32` pure-black epsilon (`1e-6`) for the COMPUTE-tier guard.
///
/// This is the **single source** for the value that used to live inline
/// in `crate::icc` (as `F32_EPS`) and `crate::mix` (as the literal
/// `1e-6`). It is the half-width of the near-black band that
/// [`naive_rgb_to_cmyk_guarded`] treats as pure black.
pub const F32_EPS: f32 = 1e-6;

/// Naïve sRGB → CMYK, **COMPUTE-tier** policy — for in-engine colour
/// conversions whose CMYK output feeds further math (not the direct PDF
/// byte serialisation).
///
/// Policy = [`naive_rgb_to_cmyk`] arithmetic, then:
///
/// 1. **Epsilon black-guard.** If `k >= 1.0 - F32_EPS`
///    ([`F32_EPS`] `= 1e-6`) treat the input as pure black and return
///    the deterministic sentinel `(0.0, 0.0, 0.0, 1.0)`, short-circuiting
///    the `0.0 / 0.0 = NaN` in the C/M/Y quotients.
/// 2. **Clamp** all four channels to `[0, 1]`.
/// 3. **No rounding** — the compute tier keeps full `f32` precision; the
///    0.001 quantisation is an EMIT-tier concern
///    ([`naive_rgb_to_cmyk_pdf`]).
///
/// # Harmonised guard boundary
///
/// This replaces two previously-drifted local guards:
///
/// * `crate::icc::IccTransform::convert` used `k >= 1.0 - F32_EPS` —
///   an **inclusive** near-black band. Adopted verbatim.
/// * `crate::mix::fallback_cmyk_quad` used `(1.0 - k).abs() < 1e-6` — a
///   **strict** `<` band. This wrapper uses icc's inclusive `>=`.
///
/// The two forms differ **only** for a `k` that lands *exactly* on the
/// `1.0 - 1e-6` boundary: `abs(1-k) < 1e-6` excludes it (falls through to
/// divide), while `k >= 1.0 - 1e-6` includes it (returns the sentinel).
/// For the mix path this can only bite an RGB input whose
/// `max(r,g,b)/255` reconstructs a `k` sitting on that exact float; the
/// canonical, harmonised choice here is the **inclusive** `>=` band.
///
/// # Byte-stability
///
/// Pure-Rust `f32`; the guard is a comparison and the clamp is
/// `f32::clamp` — no FMA, no libm. Native + WASM bit-identical.
#[must_use]
pub fn naive_rgb_to_cmyk_guarded(r: f32, g: f32, b: f32) -> (f32, f32, f32, f32) {
    let (c, m, y, k) = naive_rgb_to_cmyk(r, g, b);
    if k >= 1.0 - F32_EPS {
        return (0.0, 0.0, 0.0, 1.0);
    }
    (
        c.clamp(0.0, 1.0),
        m.clamp(0.0, 1.0),
        y.clamp(0.0, 1.0),
        k.clamp(0.0, 1.0),
    )
}

/// Naïve sRGB → CMYK, **EMIT-tier** policy — for the PDF-emit paths that
/// serialise the CMYK quadruple straight into the content/shading byte
/// stream (or quantise it to a `u8` image sample).
///
/// Policy = [`naive_rgb_to_cmyk`] arithmetic, then:
///
/// 1. **Exact black-guard.** If `k >= 1.0` return the sentinel
///    `(0.0, 0.0, 0.0, 1.0)` (avoids the `0.0 / 0.0 = NaN`). This is the
///    tighter of the two tiers — the guard only fires at an exact pure
///    black, matching the historical emit-path behaviour.
/// 2. **[`round_milli`] on all four channels** — the `0.001`-grid
///    quantisation that makes the emitted colour operands platform-
///    independent. `round_milli` also clamps to `[0, 1]`, so no separate
///    clamp is needed.
///
/// # Harmonises four emit sites onto one policy
///
/// This is the single owner of the emit-tier policy that used to be
/// (differently) inlined at four sites. Adopting it here means:
///
/// * `otisk_pdf::pdf::content::rgb_to_cmyk_naive` — already exactly this;
///   pure delegation, **zero** byte change.
/// * `otisk_pdf::pdf::shadow::rgb_to_cmyk_naive` — previously clamped
///   C/M/Y and passed **K raw**; now rounds+clamps K too. Downstream
///   `unit_to_byte` re-quantises to `u8`, so a pixel byte can flip by ±1
///   at a rounding boundary.
/// * `otisk_pdf::pdf::emit::gradient_stop_components` — previously
///   clamp-only with **raw K**; now rounds all four. Shading-dictionary
///   numbers move onto the 0.001 grid.
/// * `otisk::color_bridge::compile_spot` fallback — previously **fully
///   raw** (no clamp, no round); now clamps+rounds. Spot tint-transform
///   values move onto the 0.001 grid.
///
/// # Byte-stability
///
/// Pure-Rust `f32`; see [`round_milli`] for the exact `* 1000.0` /
/// `.round()` / `/ 1000.0` scaling the SHA-parity goldens depend on.
#[must_use]
pub fn naive_rgb_to_cmyk_pdf(r: f32, g: f32, b: f32) -> (f32, f32, f32, f32) {
    let (c, m, y, k) = naive_rgb_to_cmyk(r, g, b);
    if k >= 1.0 {
        return (0.0, 0.0, 0.0, 1.0);
    }
    (
        round_milli(c),
        round_milli(m),
        round_milli(y),
        round_milli(k),
    )
}

/// Naïve CMYK → sRGB, **EMIT-tier** policy — the inverse direction of
/// [`naive_rgb_to_cmyk_pdf`], for the PDF-emit paths that must serialise
/// an authored CMYK quadruple as an RGB triple because the document's
/// OutputIntent is not a CMYK one (Issue 451).
///
/// The arithmetic is the same reconstruction
/// [`crate::Color::to_rgb_fallback`] and the
/// `device-cmyk(…)`-under-sRGB arms of `otisk_pdf::pdf::content` already
/// use:
///
/// ```text
/// R = (1 - C) · (1 - K)
/// G = (1 - M) · (1 - K)
/// B = (1 - Y) · (1 - K)
/// ```
///
/// Policy on top of the arithmetic: [`round_milli`] on all three
/// channels (which also clamps to `[0, 1]`), matching the emit tier's
/// 0.001-grid quantisation. Unlike the forward direction there is no
/// black guard to apply — the formula has no division, so `K = 1` simply
/// yields `(0, 0, 0)`.
///
/// # Why it is not colorimetric
///
/// This is the same unmanaged inversion the rest of the engine falls
/// back to when no ICC transform is available; DEVIATIONS Issue 73 owns
/// replacing it. Issue 451 is about *which* device colour space the
/// emitter declares, not about conversion quality.
///
/// # Byte-stability contract — DO NOT REORDER
///
/// `f32` multiplication is deterministic but the source expression shape
/// is load-bearing for the SHA-parity goldens: each channel is
/// `(1.0 - x) * (1.0 - k)` with `inv_k` bound once, exactly as the
/// pre-Issue-451 inline copies computed it. No FMA, no `mul_add`.
#[must_use]
pub fn naive_cmyk_to_rgb_pdf(c: f32, m: f32, y: f32, k: f32) -> (f32, f32, f32) {
    // `round_milli` clamps first, so rounding the already-clamped
    // channels gives the same bits as rounding the raw products.
    let (r, g, b) = naive_cmyk_to_rgb(c, m, y, k);
    (round_milli(r), round_milli(g), round_milli(b))
}

/// Naïve CMYK → sRGB, **COMPUTE-tier** policy: the unmanaged inversion
/// `R = (1 - C) · (1 - K)` (and likewise for G and B), each channel
/// clamped to `[0, 1]` and not rounded.
///
/// This is the arithmetic every CMYK → RGB fallback in the engine uses
/// when no ICC transform applies: [`crate::Color::to_rgb_fallback`],
/// the device-CMYK arm of [`crate::convert_color`], the CMYK → RGB arm
/// of [`crate::IccTransform::convert`], and the `device-cmyk(…)` under
/// an sRGB intent arms of `otisk_pdf::pdf::content`.
///
/// # Byte-stability contract
///
/// Each channel is `((1.0 - x) * inv_k).clamp(0.0, 1.0)` with
/// `inv_k = 1.0 - k` bound once. `1.0 - k` is a single `f32` op, so
/// binding it gives the same bits as writing it inline. No FMA, no
/// `mul_add`.
#[must_use]
pub fn naive_cmyk_to_rgb(c: f32, m: f32, y: f32, k: f32) -> (f32, f32, f32) {
    let inv_k = 1.0 - k;
    (
        ((1.0 - c) * inv_k).clamp(0.0, 1.0),
        ((1.0 - m) * inv_k).clamp(0.0, 1.0),
        ((1.0 - y) * inv_k).clamp(0.0, 1.0),
    )
}

/// Quantise a unit-interval component to a byte: scale by `255`, round
/// half away from zero, clamp to `[0, 255]`.
///
/// Used for every `f32` channel or alpha in `[0, 1]` that ends up in an
/// [`crate::Rgb`] or an image sample. Out-of-range inputs saturate
/// (`< 0` gives `0`, `> 1` gives `255`) and `NaN` gives `0`, so it does
/// not matter whether a caller clamps before or after scaling: every
/// such ordering yields the same byte for every `f32` input.
#[must_use]
pub fn unit_to_byte(v: f32) -> u8 {
    (v * 255.0).round().clamp(0.0, 255.0) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Clamping before or after the scale gives the same byte, which is
    /// what lets every call site share [`unit_to_byte`]. Checked
    /// exhaustively over all `f32` bit patterns when it was introduced;
    /// this pins the edge cases.
    #[test]
    fn unit_to_byte_saturates_whichever_side_clamps() {
        for v in [
            f32::NEG_INFINITY,
            -1.0,
            -0.0,
            0.0,
            0.001_96,
            0.5,
            0.998_04,
            1.0,
            1.000_001,
            2.0,
            f32::INFINITY,
            f32::NAN,
        ] {
            let clamp_first = (v.clamp(0.0, 1.0) * 255.0).round() as u8;
            assert_eq!(unit_to_byte(v), clamp_first, "v = {v}");
        }
        assert_eq!(unit_to_byte(0.5), 128);
        assert_eq!(unit_to_byte(1.0), 255);
    }

    /// The EMIT tier rounds the COMPUTE tier's clamped channels; the
    /// pre-clamp must not move any bit.
    #[test]
    fn naive_cmyk_to_rgb_pdf_rounds_the_compute_tier() {
        for (c, m, y, k) in [
            (0.0, 0.0, 0.0, 0.0),
            (0.1, 0.7, 0.85, 0.11),
            (1.0, 1.0, 1.0, 1.0),
            (-0.5, 1.5, 0.3, 0.2),
        ] {
            let (r, g, b) = naive_cmyk_to_rgb_pdf(c, m, y, k);
            let inv_k: f32 = 1.0 - k;
            assert_eq!(r.to_bits(), round_milli((1.0 - c) * inv_k).to_bits());
            assert_eq!(g.to_bits(), round_milli((1.0 - m) * inv_k).to_bits());
            assert_eq!(b.to_bits(), round_milli((1.0 - y) * inv_k).to_bits());
        }
    }
}

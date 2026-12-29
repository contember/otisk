//! Issue 131 — CJK upright-in-vertical punctuation classifier.
//!
//! CSS Writing Modes 3 §5.2 requires certain CJK punctuation glyphs
//! (`「`, `」`, `、`, `。`, `・`, …) to remain **upright** in vertical
//! text rather than rotating with the body. After Issue 128's page-CTM
//! envelope (and Issue 129's per-subtree envelope) every glyph rotates
//! 90° with the parent CTM; this module's [`is_upright_in_vertical`]
//! gates the PDF emit pass into wrapping individual upright glyphs in
//! a per-glyph counter-rotation so they paint upright while the
//! surrounding text rotates.
//!
//! ## Narrow scope (Phase 6 → Phase 7 deferral)
//!
//! The complete CSS Writing Modes 3 §5.2 contract is "consult
//! Unicode's `Vertical_Orientation` property and the OpenType `vert`
//! feature for glyph substitution". Wiring up the full Unicode table
//! (≈ 150 entries today) + an OpenType `vert` feature lookup
//! through the existing `ttf-parser` shaping path is non-trivial and
//! out of scope for v1. Issue 131 instead hard-codes the smallest
//! useful set — the CJK paired-bracket family + comma/full-stop +
//! the middle-dot — that the acceptance fixture exercises.
//!
//! Codepoints in the curated set:
//!
//! | Codepoint | Char | Name |
//! |-----------|------|------|
//! | U+3001    | `、` | IDEOGRAPHIC COMMA |
//! | U+3002    | `。` | IDEOGRAPHIC FULL STOP |
//! | U+300C    | `「` | LEFT CORNER BRACKET |
//! | U+300D    | `」` | RIGHT CORNER BRACKET |
//! | U+300E    | `『` | LEFT WHITE CORNER BRACKET |
//! | U+300F    | `』` | RIGHT WHITE CORNER BRACKET |
//! | U+30FB    | `・` | KATAKANA MIDDLE DOT |
//! | U+FF0C    | `，` | FULLWIDTH COMMA |
//! | U+FF0E    | `．` | FULLWIDTH FULL STOP |
//! | U+FF61    | `｡`  | HALFWIDTH IDEOGRAPHIC FULL STOP |
//! | U+FF64    | `､`  | HALFWIDTH IDEOGRAPHIC COMMA |
//!
//! **ASCII comma / full-stop deliberately excluded.** Unicode classifies
//! `,` / `.` as `R` (rotate-with-body) in the `Vertical_Orientation`
//! table — only their fullwidth (U+FF0C, U+FF0E) and halfwidth-kana
//! (U+FF64, U+FF61) counterparts are `U`. Including ASCII `.` / `,`
//! would also break the Issue 128 `vertical-rl` content-stream
//! balance invariant for every horizontal-text-with-periods document
//! rendered in `vertical-rl` mode (e.g. the existing
//! `writing_mode_vertical_rl` visual fixture contains three sentences
//! ending in `.`). Authors with mixed-script text who want the
//! period upright should use the fullwidth `．` (U+FF0E) form.
//!
//! Authors needing the full Unicode `Vertical_Orientation` U-class can
//! work around by wrapping the run in a `text-orientation` declaration
//! (also Phase 7 — see DEVIATIONS 131.A).
//!
//! ## Determinism
//!
//! The classifier is a pure `match` over a `const` codepoint list —
//! no allocation, no state, no platform-specific paths. WASM ↔ native
//! parity is guaranteed by construction; the byte-identical fixture
//! gate keys off this property.

/// Returns `true` when `ch` is a CJK punctuation codepoint that the
/// engine paints **upright** in `writing-mode: vertical-*` (CSS
/// Writing Modes 3 §5.2). Returns `false` for every other codepoint
/// — including regular Latin letters, ideographs, and the rotating-
/// punctuation glyphs the same spec section flags as `R` (rotate-with-
/// body).
///
/// See module docs for the curated codepoint set and the deferral
/// rationale (full Unicode `Vertical_Orientation` table + OpenType
/// `vert` feature substitution are Phase 7).
#[must_use]
pub fn is_upright_in_vertical(ch: char) -> bool {
    matches!(
        ch,
        // CJK paired brackets + ideographic punctuation. ASCII
        // `,` / `.` are deliberately excluded — see module docs for
        // the Unicode rationale + Issue 128 invariant note.
        '\u{3001}' // 、 IDEOGRAPHIC COMMA
            | '\u{3002}' // 。 IDEOGRAPHIC FULL STOP
            | '\u{300C}' // 「 LEFT CORNER BRACKET
            | '\u{300D}' // 」 RIGHT CORNER BRACKET
            | '\u{300E}' // 『 LEFT WHITE CORNER BRACKET
            | '\u{300F}' // 』 RIGHT WHITE CORNER BRACKET
            | '\u{30FB}' // ・ KATAKANA MIDDLE DOT
            | '\u{FF0C}' // ， FULLWIDTH COMMA
            | '\u{FF0E}' // ． FULLWIDTH FULL STOP
            | '\u{FF61}' // ｡ HALFWIDTH IDEOGRAPHIC FULL STOP
            | '\u{FF64}' // ､ HALFWIDTH IDEOGRAPHIC COMMA
    )
}

/// Codepoint-keyed variant of [`is_upright_in_vertical`].
///
/// Convenience for call-sites that already hold the raw `u32`
/// (typically [`crate::layout::inline::GlyphFragment::codepoint`]
/// which is stored as a packed `u32`). Returns `false` for codepoints
/// outside the Unicode scalar range so the call-site doesn't have to
/// pre-validate.
#[must_use]
pub fn is_upright_in_vertical_codepoint(cp: u32) -> bool {
    char::from_u32(cp).is_some_and(is_upright_in_vertical)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issue_131_upright_punctuation_set_includes_common_glyphs() {
        // CJK paired brackets — the load-bearing acceptance glyphs.
        assert!(is_upright_in_vertical('\u{300C}')); // 「
        assert!(is_upright_in_vertical('\u{300D}')); // 」
        assert!(is_upright_in_vertical('\u{300E}')); // 『
        assert!(is_upright_in_vertical('\u{300F}')); // 』

        // Ideographic punctuation.
        assert!(is_upright_in_vertical('\u{3001}')); // 、
        assert!(is_upright_in_vertical('\u{3002}')); // 。
        assert!(is_upright_in_vertical('\u{30FB}')); // ・

        // Fullwidth + halfwidth variants.
        assert!(is_upright_in_vertical('\u{FF0C}')); // ，
        assert!(is_upright_in_vertical('\u{FF0E}')); // ．
        assert!(is_upright_in_vertical('\u{FF61}')); // ｡
        assert!(is_upright_in_vertical('\u{FF64}')); // ､

        // ASCII comma / full stop are NOT in the upright set — Unicode
        // flags them as `R` (rotate-with-body); using them upright is
        // a Phase 7 widening (DEVIATIONS 131.A). Pinning this here
        // prevents the Issue 128 `q`/`Q` balance regression from
        // sneaking back if a future change tries to widen the
        // classifier.
        assert!(!is_upright_in_vertical(','));
        assert!(!is_upright_in_vertical('.'));

        // Negative cases — Latin letters, ideographs, and rotating
        // punctuation must NOT match. The classifier is intentionally
        // narrow; widening to the full Unicode `Vertical_Orientation`
        // U-class is deferred to Phase 7 (see module docs).
        assert!(!is_upright_in_vertical('A'));
        assert!(!is_upright_in_vertical('z'));
        assert!(!is_upright_in_vertical('0'));
        assert!(!is_upright_in_vertical(' '));
        assert!(!is_upright_in_vertical('\u{4E2D}')); // 中 — rotates
        assert!(!is_upright_in_vertical('\u{3042}')); // あ — rotates
        assert!(!is_upright_in_vertical('!'));
        assert!(!is_upright_in_vertical('?'));
        assert!(!is_upright_in_vertical(';'));
        assert!(!is_upright_in_vertical(':'));
    }

    #[test]
    fn issue_131_codepoint_variant_matches_char_variant() {
        // The two surfaces must agree for every codepoint we care
        // about. Spot-check a few load-bearing entries.
        for cp in [
            0x3001u32, // 、
            0x3002,    // 。
            0x300C,    // 「
            0x300D,    // 」
            0x30FB,    // ・
            0xFF0C,    // ，
            0xFF0E,    // ．
            0x002C,    // , — negative (ASCII)
            0x002E,    // . — negative (ASCII)
            0x0041,    // A — negative
            0x4E2D,    // 中 — negative
        ] {
            let ch = char::from_u32(cp).expect("ascii / BMP scalar");
            assert_eq!(
                is_upright_in_vertical(ch),
                is_upright_in_vertical_codepoint(cp),
                "disagreement on U+{cp:04X}"
            );
        }
        // Out-of-range codepoint (above U+10FFFF or surrogate) returns
        // false without panicking.
        assert!(!is_upright_in_vertical_codepoint(0x11_0000));
        assert!(!is_upright_in_vertical_codepoint(0xD800));
    }
}

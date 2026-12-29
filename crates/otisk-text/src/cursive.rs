//! Issue 388 — cursive-joining script classifier for `word-break:
//! break-all` gating.
//!
//! CSS Text 3 §5.1 `break-all` is a CJK-oriented "break between any two
//! typographic character units" rule. Applied naively it injects a free
//! break opportunity between every adjacent cluster pair — which, for a
//! *cursive-joining* script (Arabic, Syriac, Mongolian, N'Ko, …), severs
//! a join mid-word and leaves a **medial** joining form stranded at a
//! line edge where a **final** / **isolated** form is required. The
//! shaped glyph stream is computed once for the whole run and is never
//! re-shaped at the chosen break, so the line-end / line-start glyphs
//! carry the wrong joining forms.
//!
//! CSS Text 3 itself requires that when a cursive script *is* broken, the
//! letters at the break must still be shaped as if the word were whole
//! (the final/initial forms must appear). The engine does not re-shape at
//! the break (that machinery is deferred — see Issue 388 ledger), so the
//! correctness floor is to **not break inside a cursive-joining run** at
//! all: no break is strictly better than a broken shape, and it matches
//! the conservative behaviour browsers fall back to for these scripts
//! under `break-all`.
//!
//! [`is_cursive_joining`] is the gate: the break-all injection in
//! `otisk-layout`'s inline item builder suppresses the free-break
//! penalty when **both** sides of the candidate boundary are
//! cursive-joining codepoints (a break between a cursive letter and a
//! non-cursive one, e.g. the Latin↔Arabic transition in mixed text, does
//! not sever a join and stays a legal break opportunity).
//!
//! ## Scope — pragmatic Joining_Type allowlist
//!
//! The Unicode-correct test is "the codepoint's `Joining_Type` is `D`
//! (dual-joining), `C` (join-causing), `L`, or `R` — i.e. it
//! participates in cursive joining". Wiring the full `ArabicShaping.txt`
//! table is unnecessary here: the property is *script-aligned* — the
//! scripts whose letters carry a non-`U`/non-`T` Joining_Type are a small
//! fixed set. We allowlist those scripts by codepoint block. This is a
//! deliberate over-approximation at block granularity (a handful of
//! non-joining symbols / punctuation inside these blocks are also caught),
//! which is safe: the only effect of a false positive is *suppressing a
//! break opportunity* under `break-all`, never corrupting a glyph. The
//! `normal` word-break path is unaffected — it never breaks mid-word
//! regardless.
//!
//! Allowlisted blocks (cursive-joining scripts):
//!
//! | Range                | Script(s) |
//! |----------------------|-----------|
//! | U+0600..=U+06FF      | Arabic |
//! | U+0750..=U+077F      | Arabic Supplement |
//! | U+0870..=U+089F      | Arabic Extended-B |
//! | U+08A0..=U+08FF      | Arabic Extended-A |
//! | U+FB50..=U+FDFF      | Arabic Presentation Forms-A |
//! | U+FE70..=U+FEFF      | Arabic Presentation Forms-B |
//! | U+0700..=U+074F      | Syriac |
//! | U+0860..=U+086F      | Syriac Supplement |
//! | U+0840..=U+085F      | Mandaic (cursive-joining) |
//! | U+07C0..=U+07FF      | N'Ko |
//! | U+1800..=U+18AF      | Mongolian |
//! | U+11AB0..=U+11ABF    | Mongolian Supplement |
//! | U+10AC0..=U+10AFF    | Manichaean (cursive-joining) |
//! | U+10D00..=U+10D3F    | Hanifi Rohingya (cursive-joining) |
//! | U+10EC0..=U+10EFF    | Arabic Extended-C |
//! | U+10F30..=U+10F6F    | Sogdian (cursive-joining) |
//! | U+1E900..=U+1E95F    | Adlam (cursive-joining) |
//!
//! ## Determinism
//!
//! Pure `match` over `const` codepoint ranges — no allocation, no state,
//! no platform paths. WASM ↔ native parity holds by construction; the
//! byte-identical fixture gate keys off this. The classifier returns
//! `false` for every non-cursive codepoint (all Latin, CJK, etc.), so the
//! Latin `break-all` fast path is byte-for-byte unchanged.

/// Returns `true` when `ch` belongs to a cursive-joining script
/// (Arabic, Syriac, Mandaic, N'Ko, Mongolian, Manichaean, Hanifi
/// Rohingya, Sogdian, Adlam — see module docs for the full block
/// allowlist).
///
/// Used by the `word-break: break-all` break-opportunity injection to
/// avoid severing a cursive join mid-word (Issue 388): a free break is
/// suppressed only when both sides of the boundary are cursive-joining.
/// Returns `false` for every other codepoint, so non-cursive scripts
/// (Latin, CJK, …) keep their unchanged break-all behaviour.
#[must_use]
pub fn is_cursive_joining(ch: char) -> bool {
    matches!(
        ch,
        // Arabic + its supplements / extensions / presentation forms.
        '\u{0600}'..='\u{06FF}' // Arabic
            | '\u{0750}'..='\u{077F}' // Arabic Supplement
            | '\u{0870}'..='\u{089F}' // Arabic Extended-B
            | '\u{08A0}'..='\u{08FF}' // Arabic Extended-A
            | '\u{FB50}'..='\u{FDFF}' // Arabic Presentation Forms-A
            | '\u{FE70}'..='\u{FEFF}' // Arabic Presentation Forms-B
            // Syriac.
            | '\u{0700}'..='\u{074F}' // Syriac
            | '\u{0860}'..='\u{086F}' // Syriac Supplement
            // Mandaic (cursive-joining Aramaic-derived script).
            | '\u{0840}'..='\u{085F}' // Mandaic
            // N'Ko.
            | '\u{07C0}'..='\u{07FF}' // N'Ko
            // Mongolian.
            | '\u{1800}'..='\u{18AF}' // Mongolian
            | '\u{11AB0}'..='\u{11ABF}' // Mongolian Supplement
            // Other cursive-joining historic / modern scripts.
            | '\u{10AC0}'..='\u{10AFF}' // Manichaean
            | '\u{10D00}'..='\u{10D3F}' // Hanifi Rohingya
            | '\u{10EC0}'..='\u{10EFF}' // Arabic Extended-C
            | '\u{10F30}'..='\u{10F6F}' // Sogdian
            | '\u{1E900}'..='\u{1E95F}' // Adlam
    )
}

/// Codepoint-keyed variant of [`is_cursive_joining`].
///
/// Convenience for call-sites that already hold the raw `u32` (the inline
/// builder stores each cluster's source codepoint as a packed `u32` on
/// [`crate::face`]-shaped glyph fragments). Returns `false` for
/// codepoints outside the Unicode scalar range so the call-site doesn't
/// have to pre-validate.
#[must_use]
pub fn is_cursive_joining_codepoint(cp: u32) -> bool {
    char::from_u32(cp).is_some_and(is_cursive_joining)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issue_388_arabic_letters_are_cursive_joining() {
        // الاستقلالية — the probe word's letters all classify cursive.
        for ch in "الاستقلالية".chars() {
            assert!(
                is_cursive_joining(ch),
                "U+{:04X} ({ch}) must be cursive-joining",
                ch as u32
            );
        }
        // Spot-check isolated Arabic letters across the base block:
        // ALEF (U+0627), LAM (U+0644), YEH (U+064A).
        assert!(is_cursive_joining('\u{0627}'));
        assert!(is_cursive_joining('\u{0644}'));
        assert!(is_cursive_joining('\u{064A}'));
        // Presentation forms (already-shaped joining forms) also
        // classify — LAM WITH ALEF FINAL FORM (U+FEFC).
        assert!(is_cursive_joining('\u{FEFC}'));
    }

    #[test]
    fn issue_388_other_cursive_scripts_classify() {
        assert!(is_cursive_joining('\u{0710}')); // ܐ Syriac ALAPH
        assert!(is_cursive_joining('\u{07CA}')); // ߊ N'Ko A
        assert!(is_cursive_joining('\u{1820}')); // ᠠ Mongolian A
        assert!(is_cursive_joining('\u{0840}')); // ࡀ Mandaic HALQA
        assert!(is_cursive_joining('\u{1E900}')); // 𞤀 Adlam ALIF
    }

    #[test]
    fn issue_388_non_cursive_scripts_do_not_classify() {
        // Latin / digits / CJK / Hebrew (non-joining) must stay false so
        // their `break-all` behaviour is unchanged.
        assert!(!is_cursive_joining('A'));
        assert!(!is_cursive_joining('z'));
        assert!(!is_cursive_joining('0'));
        assert!(!is_cursive_joining(' '));
        assert!(!is_cursive_joining('\u{4E2D}')); // 中 — CJK
        assert!(!is_cursive_joining('\u{3042}')); // あ — Hiragana
        assert!(!is_cursive_joining('\u{05D0}')); // א — Hebrew (non-joining)
        assert!(!is_cursive_joining('\u{0905}')); // अ — Devanagari
    }

    #[test]
    fn issue_388_codepoint_variant_matches_char_variant() {
        for cp in [
            0x0627u32, // ا — cursive
            0x0644,    // ل — cursive
            0x0710,    // Syriac — cursive
            0x1820,    // Mongolian — cursive
            0x0041,    // A — negative
            0x4E2D,    // 中 — negative
            0x05D0,    // Hebrew — negative
        ] {
            let ch = char::from_u32(cp).expect("scalar");
            assert_eq!(
                is_cursive_joining(ch),
                is_cursive_joining_codepoint(cp),
                "disagreement on U+{cp:04X}"
            );
        }
        // Out-of-range codepoint returns false without panicking.
        assert!(!is_cursive_joining_codepoint(0x11_0000));
        assert!(!is_cursive_joining_codepoint(0xD800));
    }
}

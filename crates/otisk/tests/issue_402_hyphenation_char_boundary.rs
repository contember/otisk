//! Issue 402 — hyphenation byte offsets must never split a multi-byte
//! codepoint.
//!
//! The upstream `hyphenation` crate lowercases a word before pattern
//! matching and remaps the resulting byte offsets back onto the
//! original string — but its remap only special-cases İ (U+0130).
//! Case-foldings that change UTF-8 byte length are NOT remapped:
//!
//! * U+212A KELVIN SIGN (3 bytes) lowercases to `k` (1 byte),
//! * U+1E9E LATIN CAPITAL LETTER SHARP S (3 bytes) lowercases to `ß`
//!   (2 bytes).
//!
//! So `"wor\u{212A}ing"` is matched as `"working"` and the raw break
//! offset 4 lands *inside* the Kelvin sign of the original string —
//! a panic (DoS) for any consumer that slices `&word[..offset]`.
//! `otisk_text::Hyphenator::hyphenate` now boundary-filters the
//! upstream offsets (unit tests in `otisk-text/src/hyphenation.rs`);
//! this file pins the end-to-end acceptance: a document containing
//! such words renders without panic under `hyphens: auto`.

use otisk::Engine;

/// Render `(html, css)` through the default engine.
fn render(html: &str, css: &str) -> Vec<u8> {
    let engine = Engine::builder().build().expect("default builder");
    engine.render(html, css).expect("render must succeed").bytes
}

/// Narrow-column CSS mirroring the `hyphenated_paragraph` visual
/// fixture — wide enough words + `hyphens: auto` force the K-P
/// pipeline through the dictionary lookup for every word.
const NARROW_HYPHENS_AUTO_CSS: &str = "\
body { font-size: 14pt; }\n\
p { width: 200pt; hyphens: auto; }\n";

#[test]
fn kelvin_sign_word_renders_without_panic() {
    // The review repro word, embedded in a paragraph long enough that
    // K-P actually wraps (and therefore consults the hyphenator for
    // each word). Pre-fix the wrapper returned raw offset 4 — inside
    // the 3-byte KELVIN SIGN.
    let html = "<!DOCTYPE html>\n<html lang=\"en-us\">\n<body>\n\
        <p>The wor\u{212A}ing pneumonoultramicroscopicsilicovolcanoconiosis \
        of wor\u{212A}ingwor\u{212A}ingwor\u{212A}ing antidisestablishmentarianism \
        is incomprehensibility in floccinaucinihilipilification studies.</p>\n\
        </body>\n</html>\n";
    let pdf = render(html, NARROW_HYPHENS_AUTO_CSS);
    assert!(pdf.starts_with(b"%PDF-"), "render produced a PDF header");
}

#[test]
fn capital_sharp_s_word_renders_without_panic() {
    // Same class of upstream drift via U+1E9E (3 bytes → 2-byte ß)
    // through the German dictionary.
    let html = "<!DOCTYPE html>\n<html lang=\"de\">\n<body>\n\
        <p>Die GRO\u{1E9E}ARTIGE FU\u{1E9E}BALLMANNSCHAFT der \
        STRA\u{1E9E}ENBAHNHALTESTELLE gewinnt die Weltmeisterschaft der \
        Donaudampfschifffahrtsgesellschaftskapit\u{E4}ne mit GRO\u{1E9E}EM \
        Vorsprung und ungebrochener Begeisterung.</p>\n\
        </body>\n</html>\n";
    let pdf = render(html, NARROW_HYPHENS_AUTO_CSS);
    assert!(pdf.starts_with(b"%PDF-"), "render produced a PDF header");
}

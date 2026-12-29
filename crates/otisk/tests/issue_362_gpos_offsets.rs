//! Issue 362 — GPOS `x_offset` / `y_offset` must survive from shaping
//! to the painted glyph position (mark attachment, cursive attachment,
//! GPOS-implemented sups/subs). Pre-fix the shape loop read ONLY
//! `pos.x_advance`, so a combining caron floated one full advance to
//! the right of its base and Arabic marks piled up at the baseline pen
//! position.
//!
//! HarfBuzz semantics pin the design: offsets are *paint-time deltas*
//! that never move the pen — they must not enter advance / cluster
//! width / justification math, and they surface only in the per-glyph
//! `Tm` operands of the content stream.
//!
//! `render` inflates the content streams, so `Tm` operator lines are
//! plain bytes and a raw line scan recovers the text matrices (same
//! technique as the Issue 330 ActualText test).

use otisk::Engine;

#[path = "support/pdf_streams.rs"]
mod pdf_streams;

/// Render `(html, css)` through the default engine, with every stream
/// inflated (see `support/pdf_streams.rs`).
fn render(html: &str, css: &str) -> Vec<u8> {
    let engine = Engine::builder().build().expect("default builder");
    pdf_streams::inflate_streams(&engine.render(html, css).expect("render must succeed").bytes)
}

/// Extract every glyph text matrix `1 0 0 1 <tx> <ty> Tm` from the raw
/// PDF bytes, in stream order. Filters on the exact translation-only
/// prefix the glyph emitter writes, so binary sections (embedded font
/// programs) can't produce false positives — their bytes won't parse
/// as the six-float pattern.
fn glyph_text_matrices(pdf: &[u8]) -> Vec<(f32, f32)> {
    let mut out = Vec::new();
    for line in pdf.split(|b| *b == b'\n') {
        let Ok(s) = std::str::from_utf8(line) else {
            continue;
        };
        let tokens: Vec<&str> = s.split_whitespace().collect();
        if tokens.len() != 7 || tokens[6] != "Tm" {
            continue;
        }
        if tokens[0] != "1" || tokens[1] != "0" || tokens[2] != "0" || tokens[3] != "1" {
            continue;
        }
        let (Ok(tx), Ok(ty)) = (tokens[4].parse::<f32>(), tokens[5].parse::<f32>()) else {
            continue;
        };
        out.push((tx, ty));
    }
    out
}

/// `q` + combining caron U+030C — the bundled Noto Sans has no
/// precomposed q-caron, so GPOS `mark` attachment positions the caron
/// with `x_offset = -307` font units (q's advance is 615; upem 1000).
/// At the default 12pt the caron's `Tm` x must sit `(615 - 307) ×
/// 12/1000 = 3.696pt` right of the base's — over the `q` — not the
/// pre-fix `615 × 12/1000 = 7.38pt` (floating past the letter).
#[test]
fn issue_362_caron_paints_over_its_base() {
    let pdf = render("<p>q\u{030C}</p>", "");
    let tms = glyph_text_matrices(&pdf);
    assert_eq!(
        tms.len(),
        2,
        "q + combining caron must emit exactly two glyph Tm ops, got {tms:?}"
    );
    let (base_x, base_y) = tms[0];
    let (mark_x, mark_y) = tms[1];
    assert!(
        (mark_y - base_y).abs() < 1e-3,
        "caron has no GPOS y offset in the bundled face: base_y={base_y} mark_y={mark_y}"
    );
    let dx = mark_x - base_x;
    let expected = (615.0 - 307.0) * 12.0 / 1000.0; // 3.696pt
    assert!(
        (dx - expected).abs() < 0.05,
        "caron Tm x must land over the base (dx≈{expected}); got dx={dx} \
         (pre-fix: 7.38 — one full q advance to the right)"
    );
}

/// Arabic lam + shadda + fatha (U+0644 U+0651 U+064E) — the bundled
/// Noto Sans Arabic attaches both marks via GPOS with *distinct*
/// raises: shadda `y_offset = 256` units, fatha `456` units (upem
/// 1000). At 12pt the content stream must carry three distinct `Tm` y
/// values: baseline, +3.072pt and +5.472pt. Pre-fix all three glyphs
/// shared one baseline y (the marks piled onto the pen position).
#[test]
fn issue_362_arabic_marks_carry_distinct_raised_tm_y() {
    let pdf = render("<p>\u{0644}\u{0651}\u{064E}</p>", "");
    let tms = glyph_text_matrices(&pdf);
    assert_eq!(
        tms.len(),
        3,
        "lam + shadda + fatha must emit exactly three glyph Tm ops, got {tms:?}"
    );
    let mut ys: Vec<f32> = tms.iter().map(|&(_, y)| y).collect();
    ys.sort_by(|a, b| a.partial_cmp(b).expect("finite"));
    let base = ys[0];
    let shadda_raise = ys[1] - base;
    let fatha_raise = ys[2] - base;
    let scale = 12.0 / 1000.0;
    assert!(
        (shadda_raise - 256.0 * scale).abs() < 0.05,
        "shadda must raise by 256 units ≈ {:.3}pt; got {shadda_raise} \
         (pre-fix: 0 — all marks at the baseline)",
        256.0 * scale
    );
    assert!(
        (fatha_raise - 456.0 * scale).abs() < 0.05,
        "fatha must raise by 456 units ≈ {:.3}pt; got {fatha_raise} \
         (pre-fix: 0 — all marks at the baseline)",
        456.0 * scale
    );
}

/// Control — precomposed Czech text never triggers GPOS attachment
/// with the bundled face: every glyph shares the single line baseline
/// (zero offsets → the emit math is bit-identical to the pre-Issue-362
/// path; the byte-identity itself is pinned by the wasm_parity
/// baseline sweep).
#[test]
fn issue_362_precomposed_czech_stays_on_one_baseline() {
    let pdf = render(
        "<p>P\u{159}\u{ED}li\u{161} \u{17E}lu\u{165}ou\u{10D}k\u{FD} k\u{16F}\u{148}</p>",
        "",
    );
    let tms = glyph_text_matrices(&pdf);
    assert!(
        tms.len() > 10,
        "control paragraph must emit glyph Tm ops, got {tms:?}"
    );
    let first_y = tms[0].1;
    for &(tx, ty) in &tms {
        assert!(
            (ty - first_y).abs() < 1e-3,
            "precomposed glyph at tx={tx} must stay on the shared baseline \
             y={first_y}; got {ty}"
        );
    }
}

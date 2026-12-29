//! Issue 158 — `border-image` × `border-collapse: collapse`
//! interaction.
//!
//! CSS 2.1 §17.6 and CSS Backgrounds 3 §6 don't specify what happens
//! when a table cell declares both `border-collapse: collapse` (on the
//! parent `<table>`) AND `border-image-source: url(...)`. Browsers
//! diverge:
//!
//! * **Chrome** — drops the `border-image` entirely; the cell falls
//!   back to the resolved solid `border-color` painted by the
//!   collapsed-edge post-pass.
//! * **Firefox** — paints the `border-image` only on the outer edges
//!   of the table; inner shared edges still fall back to the resolved
//!   `border-color`.
//!
//! The engine ships the **Chrome-aligned disposition** — the gate is
//! `cell_drops_border_image_for_collapsed_table` in
//! `crates/otisk/src/page/assemble.rs`. v1 has no `border-image` emit
//! pass yet (Issue 228 wired the parser + computed-style surface
//! only), so today the gate is decision-only: the PDF that comes out
//! looks identical to the `table_collapse` fixture (uniform solid
//! gray strokes from the collapsed-edge post-pass) regardless of the
//! `border-image: url(...)` declaration. This integration test pins
//! that disposition end-to-end:
//!
//! 1. The render must succeed (no panic, deterministic output).
//! 2. The PDF must NOT contain an XObject reference back to the
//!    `border-image-source` url (today the asset resolver is never
//!    even consulted, but the test pins the contract so future
//!    Phase 9+ border-image emit work cannot accidentally fire the
//!    image emit for collapsed cells).
//! 3. Two consecutive renders must be byte-identical (the gate is
//!    deterministic).
//!
//! See `docs/api-reference.md` § "Known limitations" entry "border-image
//! is ignored on cells of border-collapse:collapse tables" for the
//! user-facing description and DEVIATIONS.md 61.1 closure for the
//! historical trail.

use otisk::Engine;

#[path = "support/pdf_streams.rs"]
mod pdf_streams;

/// Repo-relative path to `tests/fixtures/visual/<name><suffix>`.
fn fixture_path(name: &str, suffix: &str) -> std::path::PathBuf {
    let mut p = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    p.push("tests");
    p.push("fixtures");
    p.push("visual");
    p.push(format!("{name}{suffix}"));
    p
}

/// Render the `table_collapse_border_image` fixture under the default
/// (sRGB) output intent and return the produced PDF bytes, with every
/// stream inflated (see `support/pdf_streams.rs`).
fn render_table_collapse_border_image() -> Vec<u8> {
    let html = std::fs::read_to_string(fixture_path("table_collapse_border_image", ".html"))
        .expect("read tests/fixtures/visual/table_collapse_border_image.html");
    let css = std::fs::read_to_string(fixture_path("table_collapse_border_image", ".css"))
        .expect("read tests/fixtures/visual/table_collapse_border_image.css");
    let engine = Engine::builder()
        .build()
        .expect("default engine builder must succeed");
    let pdf = engine
        .render(&html, &css)
        .expect("table_collapse_border_image must render")
        .bytes;
    pdf_streams::inflate_streams(&pdf)
}

/// Acceptance — the rendered PDF must NOT contain a reference to the
/// `border-image-source` url. Today the asset resolver is never even
/// asked for `border.png` (Issue 228 deferred emit), so this assertion
/// would already pass with the gate uninstalled — but it pins the
/// contract so a future Phase 9+ `border-image` emit pass cannot
/// accidentally regress and start emitting the image XObject for
/// cells inside a collapsed table.
///
/// The byte-grep checks for the literal `border.png` substring AND the
/// shorthand suffix `.png` adjacent to `Image` — neither should appear
/// because the asset is never loaded.
#[test]
fn issue_158_collapsed_cell_pdf_omits_border_image_xobject() {
    let pdf = render_table_collapse_border_image();
    assert!(!pdf.is_empty(), "render must produce non-empty PDF");

    // The `border.png` url must NOT appear anywhere in the PDF —
    // neither in a `/XObject` dictionary, nor in any annotation, nor
    // (most importantly) in a `/Subtype /Image` declaration. The Issue
    // 228 parser captures the url string into
    // `BorderImageSourceValue::Url(...)`, but the page assembler must
    // never emit it for collapsed cells (Issue 158 Chrome-aligned
    // disposition).
    assert!(
        !pdf.windows(b"border.png".len()).any(|w| w == b"border.png"),
        "Issue 158: collapsed-cell PDF must NOT reference \
         `border.png` (the Chrome-aligned disposition drops the \
         border-image entirely; the asset resolver must never be \
         consulted for collapsed cells)",
    );

    // Defence in depth — no `/Subtype /Image` entries at all (the
    // fixture has no `<img>` either). If a future Phase 9+ border-image
    // emit pass starts wiring image XObjects through the cell border
    // path, this assertion will fire and force the author to revisit
    // the gate.
    assert!(
        !pdf.windows(b"/Subtype /Image".len())
            .any(|w| w == b"/Subtype /Image"),
        "Issue 158: collapsed-cell PDF must NOT contain an Image \
         XObject (the fixture has no `<img>`; the only path that \
         could introduce one is a Phase 9+ border-image emit, which \
         must be gated for collapsed cells)",
    );
}

/// Acceptance — the rendered PDF must contain the solid-color emit
/// for the resolved `border-color: rgb(80, 80, 80)`. The
/// collapsed-edge post-pass (Issue 61) emits each shared edge as a
/// `Fragment::Rect` (filled gray strip) — under the default sRGB
/// intent that lands as the literal `0.314 0.314 0.314` triple
/// (80 / 255 ≈ 0.3137…). The exact PDF encoding rounds to a fixed
/// precision via the engine's number-emit helper; the test allows
/// either of the two common roundings the engine produces today
/// (`0.31372549` from `255_f32` ÷, or `0.3137255` trimmed) plus the
/// fallback `0.3137`. Any of them satisfies the gate's goal: the
/// solid-color fallback IS present in the PDF.
#[test]
fn issue_158_collapsed_cell_pdf_emits_solid_border_color_fallback() {
    let pdf = render_table_collapse_border_image();
    let contains = |needle: &str| {
        let bytes = needle.as_bytes();
        pdf.windows(bytes.len()).any(|w| w == bytes)
    };

    // The `rgb(80, 80, 80)` border-color resolves to floats in the
    // range [0.313..0.314] regardless of rounding. The collapsed-edge
    // post-pass either emits these as a fill triple (Issue 61's
    // `Fragment::Rect` path — `<r> <g> <b> rg`) or, when the cell is
    // inside a `Color::Cmyk` flow, as a stroke triple. The fixture
    // uses sRGB so the fill triple is the expected shape.
    //
    // Use a substring of the rounded form that is independent of the
    // engine's exact number-formatting precision. `0.3137` is the
    // four-digit truncation that every reasonable rounding produces.
    let saw_solid_gray = contains("0.3137") || contains("0.31372") || contains("0.31373");
    assert!(
        saw_solid_gray,
        "Issue 158: the collapsed-edge post-pass must emit the \
         resolved `rgb(80, 80, 80)` solid `border-color` as the \
         fallback paint (some rounding of 80/255 ≈ 0.3137… in the \
         content stream). PDF size: {} bytes.",
        pdf.len(),
    );
}

/// Determinism — two consecutive renders must produce byte-identical
/// PDFs. The gate is a pure function of the computed style and the
/// `suppress_borders` flag (which is itself a deterministic function
/// of `border-collapse: collapse`); no `HashMap` lookup, no `now()`,
/// no thread-local state. Issue 158's contract demands this property.
#[test]
fn issue_158_collapsed_cell_pdf_is_deterministic() {
    let a = render_table_collapse_border_image();
    let b = render_table_collapse_border_image();
    assert_eq!(
        a.len(),
        b.len(),
        "two consecutive renders must produce PDFs of identical length"
    );
    assert_eq!(
        a, b,
        "Issue 158 determinism — two consecutive renders of \
         `table_collapse_border_image` must be byte-identical. The \
         gate (`cell_drops_border_image_for_collapsed_table`) is a \
         pure function of the computed style; any non-determinism \
         here points at an upstream layout / emit bug."
    );
}

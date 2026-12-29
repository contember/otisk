//! Acceptance tests for [`super::build_content_stream`].
//!
//! Each test maps onto one bullet of Issue 21's acceptance list. We assert
//! on **byte substrings** rather than parsing the resulting stream — the
//! goal is "did we emit the right operators in the right places", not
//! "does a third-party parser accept the output". The latter is covered
//! end-to-end by Issue 22 when the content stream is wrapped in a full
//! PDF and round-tripped through `pdftotext`.

use std::sync::Arc;

use subsetter::GlyphRemapper;

use crate::pdf::emit::OutputIntent;
use otisk_layout::inline::{FontHandle, GlyphFragment};
use otisk_page::fragment::{
    BorderEdge, BorderEdges, BorderFragment, Fragment, PlacedGlyph, RectFragment, ShadowFragment,
};
use otisk_page::Page;
use otisk_style::computed::style::{BorderRadii, BorderStyle, CornerRadius};
use otisk_style::css::property::WritingModeValue;
use otisk_style::css::value::{CmykMode, Color, Rgb};
use otisk_text::cache::{DEFAULT_FAMILY, DEFAULT_FONT_BYTES};
use otisk_text::{FontCache, FontFace};

use super::{
    build_content_stream, collect_used_glyphs, stroke_color_for_edge, BorderSide,
    ContentStreamOptions,
};

/// Build a remapper that registers every glyph `page` references,
/// in sorted order. Mirrors what production does — collect, then
/// subset — but skips the actual font-byte work since these tests
/// only exercise the content-stream encoder.
fn remappers_for(page: &Page, fonts: &[Arc<FontFace>]) -> Vec<GlyphRemapper> {
    let collection = collect_used_glyphs(page, fonts);
    collection
        .used
        .iter()
        .map(|set| GlyphRemapper::new_from_glyphs_sorted(&set.iter().copied().collect::<Vec<_>>()))
        .collect()
}

/// Drive `build_content_stream` with the same collect → remap sequence
/// the production pipeline uses, so test output mirrors what
/// `Engine::render` would emit.
fn build_for(page: &Page, fonts: &[Arc<FontFace>]) -> Vec<u8> {
    let remappers = remappers_for(page, fonts);
    let refs: Vec<&GlyphRemapper> = remappers.iter().collect();
    build_content_stream(page, fonts, &refs, &ContentStreamOptions::default()).bytes
}

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

/// One Arc'd Noto Sans Regular face. Same construction as the Issue 20
/// tests use — keeps the fixtures in lock-step.
fn default_font_arc() -> Arc<FontFace> {
    let cache = FontCache::with_default();
    let family = otisk_style::atom::AtomString::from(DEFAULT_FAMILY);
    cache
        .lookup(&family, 400, otisk_layout::inline::FontStyle::Normal)
        .expect("default font present")
}

/// A second face, distinct from the default — for the font-change run-
/// splitting test. We re-parse the same Noto Sans bytes; what matters for
/// this module's coalescer is the [`FontHandle`] identity, which we
/// assign by index in `fonts_used`. The bytes are immaterial.
fn second_font_arc() -> Arc<FontFace> {
    Arc::new(FontFace::from_static(DEFAULT_FONT_BYTES).expect("bundled font parses"))
}

fn empty_page() -> Page {
    Page::default()
}

fn make_glyph(x: f32, y: f32, font: FontHandle, color: Rgb, size: f32, gid: u32) -> Fragment {
    // Issue 96 — `GlyphFragment.color: Color`. Existing tests pass an
    // `Rgb`; lift it into `Color::Rgb` so the call sites stay terse.
    Fragment::Glyph(PlacedGlyph {
        x,
        y,
        glyph: GlyphFragment {
            x,
            glyph_id: gid,
            advance: size * 0.5,
            font_handle: font,
            color: otisk_style::css::value::Color::Rgb(color),
            font_size_pt: size,
            codepoint: None,
            additional_codepoints: Vec::new(),
            page_counter: None,
            target_counter: None,
            link_box: None,
            baseline_shift_pt: 0.0,
            y_offset_pt: 0.0,
            text_decoration: otisk_style::computed::style::TextDecorationLine::None,
            text_decoration_color: None,
            text_decoration_style: otisk_style::css::property::TextDecorationStyleValue::Solid,
            text_decoration_thickness: None,
            text_underline_offset: None,
            is_break_hyphen: false,
            is_word_space: false,
            gpos_x_offset_pt: 0.0,
            gpos_y_offset_pt: 0.0,
            leader: None,
        },
        overprint_fill: None,
    })
}

fn red() -> Rgb {
    Rgb {
        r: 255,
        g: 0,
        b: 0,
        a: 255,
    }
}

fn blue() -> Rgb {
    Rgb {
        r: 0,
        g: 0,
        b: 255,
        a: 255,
    }
}

fn black() -> Rgb {
    Rgb {
        r: 0,
        g: 0,
        b: 0,
        a: 255,
    }
}

/// Issue 98 — typed-`Color` flavour of [`black`] for the widened
/// `BorderEdge` / `ShadowFragment` colour carriers. The fragment-level
/// types now hold a [`Color`] rather than an [`Rgb`]; callers that
/// historically passed `black()` for the edge / shadow colour now go
/// through this wrapper instead.
fn black_c() -> Color {
    Color::Rgb(Rgb {
        r: 0,
        g: 0,
        b: 0,
        a: 255,
    })
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    if needle.len() > haystack.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// Whether the rendered content stream contains a line whose
/// last whitespace-separated token equals `op` (the PDF operator name).
///
/// PDF content-stream operators come last on each line, prefixed by
/// their operands. `pdf-writer`'s `Content::finish()` trims the final
/// newline, so the closing operator of the whole stream may not have a
/// `\n` after it — we treat the trailing portion of the buffer as one
/// more virtual "line". We operate on raw bytes because hex/literal
/// strings inside `Tj` may contain non-UTF-8 bytes (NUL in particular,
/// for glyph IDs below 256).
fn has_op(haystack: &[u8], op: &str) -> bool {
    op_count(haystack, op) > 0
}

/// Count lines whose last whitespace-separated token equals `op`. Works
/// on raw bytes — see [`has_op`].
fn op_count(haystack: &[u8], op: &str) -> usize {
    let op_bytes = op.as_bytes();
    let mut count = 0;
    for line in haystack.split(|b| *b == b'\n') {
        // Trim trailing CRs / spaces from the line.
        let trimmed = {
            let mut end = line.len();
            while end > 0 && matches!(line[end - 1], b' ' | b'\t' | b'\r') {
                end -= 1;
            }
            &line[..end]
        };
        if trimmed.len() < op_bytes.len() {
            continue;
        }
        let token = &trimmed[trimmed.len() - op_bytes.len()..];
        if token != op_bytes {
            continue;
        }
        // Boundary check: either the operator is the whole line, or the
        // preceding byte is a space.
        let before = trimmed.len() - op_bytes.len();
        if before == 0 || trimmed[before - 1] == b' ' {
            count += 1;
        }
    }
    count
}

// ---------------------------------------------------------------------------
// Tests — one per Issue 21 acceptance bullet
// ---------------------------------------------------------------------------

/// Empty page → empty content stream. The emitter writes nothing when
/// there are no fragments; Issue 20's deflate wrapper happily accepts the
/// empty byte slice (proved by `emit_succeeds_on_default_page_with_empty_content_stream`).
#[test]
fn empty_page_produces_empty_stream() {
    let page = empty_page();
    let fonts = [default_font_arc()];
    let bytes = build_for(&page, &fonts);
    assert!(
        bytes.is_empty(),
        "empty page must produce zero-byte content stream, got {} bytes: {:?}",
        bytes.len(),
        std::str::from_utf8(&bytes).unwrap_or("<non-utf8>")
    );
}

/// One 100×50 pt red rectangle at engine (10, 10) on an A4 page (height
/// 841.89) → operators contain `1 0 0 rg`, `100`, `50`, `re`, `f`. The
/// PDF Y for a top-left engine origin (10, 10) with height 50 is
/// `841.89 - 10 - 50 = 781.89`.
#[test]
fn single_red_rect_emits_rg_re_and_fill() {
    let mut page = empty_page();
    // Issue 97 — `RectFragment.fill` is typed `Color`. Wrap the byte
    // triple in `Color::Rgb` so existing tests stay terse; the typed
    // CMYK / Named variants exercise the same dispatcher.
    page.fragments.push(Fragment::Rect(RectFragment {
        x: 10.0,
        y: 10.0,
        w: 100.0,
        h: 50.0,
        fill: Some(Color::Rgb(red())),
        spot: None,
        overprint_fill: None,
        radii: BorderRadii::default(),
    }));
    let fonts = [default_font_arc()];
    let bytes = build_for(&page, &fonts);

    // pdf-writer formats integral floats as ints (ryu drops the decimal),
    // and `255.0 / 255.0 = 1.0` round-trips through `f32` exactly to `1`.
    // So the fill colour `(1.0, 0.0, 0.0)` lands on the wire as `1 0 0 rg`.
    assert!(
        contains_bytes(&bytes, b"1 0 0 rg"),
        "expected red `rg` op, got:\n{}",
        String::from_utf8_lossy(&bytes)
    );
    assert!(contains_bytes(&bytes, b"10"), "x coordinate `10` missing");
    assert!(contains_bytes(&bytes, b"100"), "width `100` missing");
    assert!(contains_bytes(&bytes, b"50"), "height `50` missing");
    assert!(has_op(&bytes, "re"), "`re` operator missing");
    assert!(has_op(&bytes, "f"), "`f` (fill) operator missing");
    // Save / restore brackets the rect — keeps colour state local.
    assert!(has_op(&bytes, "q"), "`q` save_state missing");
    assert!(has_op(&bytes, "Q"), "`Q` restore_state missing");
}

/// `background-color` on a `border-radius: 8pt` div must paint with
/// rounded corners (CSS Backgrounds 3 §5.5) — the bug fixed by adding
/// `radii` to [`RectFragment`] and swapping the plain `re f` for a
/// traced rounded-rect path (`m` / `l` / `c` / `h` / `f`) when any
/// corner is positive.
///
/// Pins the dispatch by asserting that:
///   * the fill colour still lands (`1 0 0 rg` for red),
///   * the content stream emits cubic-Bézier `c` ops (the rounded
///     corner quarter-arcs) — none of which the pre-fix `re f` path
///     would produce,
///   * AND the byte sequence contains a `moveto` `m` and a
///     `close-path` `h` op (the rounded-rect tracer's bookends).
///
/// A symmetric assertion confirms the all-zero-radii path still emits
/// `re` (the WASM-parity SHA-256 baseline pins the byte-identical
/// `re f` sequence for every fixture without a `border-radius`).
#[test]
fn issue_background_color_honors_border_radius() {
    let mut page = empty_page();
    let radii = BorderRadii {
        top_left: CornerRadius::circular(8.0),
        top_right: CornerRadius::circular(8.0),
        bottom_right: CornerRadius::circular(8.0),
        bottom_left: CornerRadius::circular(8.0),
    };
    page.fragments.push(Fragment::Rect(RectFragment {
        x: 10.0,
        y: 10.0,
        w: 100.0,
        h: 50.0,
        fill: Some(Color::Rgb(red())),
        spot: None,
        overprint_fill: None,
        radii,
    }));
    let fonts = [default_font_arc()];
    let bytes = build_for(&page, &fonts);

    // Fill colour still dispatched through `set_fill_for_intent_color`.
    assert!(
        contains_bytes(&bytes, b"1 0 0 rg"),
        "expected red `rg` op, got:\n{}",
        String::from_utf8_lossy(&bytes)
    );
    // Cubic-Bézier `c` for the four rounded corners — the rounded-rect
    // tracer emits at least one `c` op per rounded corner (four here),
    // which the plain `re` path never produces.
    assert!(
        has_op(&bytes, "c"),
        "expected cubic-Bézier `c` op for the rounded corners, got:\n{}",
        String::from_utf8_lossy(&bytes)
    );
    // `m` (moveto) opens the traced path; `h` closes it.
    assert!(has_op(&bytes, "m"), "`m` (moveto) op missing");
    assert!(has_op(&bytes, "h"), "`h` (close-path) op missing");
    // `f` still fills.
    assert!(has_op(&bytes, "f"), "`f` (fill) op missing");
    // Plain rectangle op MUST be suppressed when any corner is rounded
    // — otherwise the sharp `re` rectangle would overpaint the traced
    // rounded path, defeating the fix.
    assert!(
        !has_op(&bytes, "re"),
        "`re` rectangle op leaked into the rounded-rect path:\n{}",
        String::from_utf8_lossy(&bytes)
    );

    // Symmetric assertion: empty radii preserves the original
    // `re f` byte sequence so the WASM-parity SHA-256 baseline holds
    // for every fixture without a `border-radius`.
    let mut page_no_radius = empty_page();
    page_no_radius.fragments.push(Fragment::Rect(RectFragment {
        x: 10.0,
        y: 10.0,
        w: 100.0,
        h: 50.0,
        fill: Some(Color::Rgb(red())),
        spot: None,
        overprint_fill: None,
        radii: BorderRadii::default(),
    }));
    let bytes_no_radius = build_for(&page_no_radius, &fonts);
    assert!(
        has_op(&bytes_no_radius, "re"),
        "empty radii must keep `re` rectangle path"
    );
    assert!(
        !has_op(&bytes_no_radius, "c"),
        "empty radii must NOT emit cubic-Bézier ops"
    );
}

/// One [`Fragment::Glyph`] at engine (50, 100) in font 0 at 12 pt black
/// → emit a `BT ... ET` block with `/F0 12 Tf`, `0 0 0 rg`, a `Tm`, and a
/// `Tj` showing two bytes (the glyph ID as big-endian u16).
#[test]
fn single_glyph_emits_text_object() {
    let mut page = empty_page();
    page.fragments.push(make_glyph(
        50.0,
        100.0,
        FontHandle(0),
        black(),
        12.0,
        0x0048, // 'H' as a stand-in glyph ID
    ));
    let fonts = [default_font_arc()];
    let bytes = build_for(&page, &fonts);

    for op in ["BT", "Tf", "rg", "Tm", "Tj", "ET"] {
        assert!(
            has_op(&bytes, op),
            "expected operator `{op}` in:\n{}",
            String::from_utf8_lossy(&bytes),
        );
    }
    // The Tf line carries the resource name and font size as operands.
    assert!(
        contains_bytes(&bytes, b"/F0 12 Tf"),
        "expected `/F0 12 Tf` in:\n{}",
        String::from_utf8_lossy(&bytes),
    );
    assert!(
        contains_bytes(&bytes, b"0 0 0 rg"),
        "expected black `rg` op in:\n{}",
        String::from_utf8_lossy(&bytes),
    );
}

/// Five same-font / same-colour / same-size glyphs → exactly **one**
/// `BT` block (not five). The coalescer scans forward until the triple
/// `(font_handle, color, font_size_pt)` changes.
#[test]
fn consecutive_glyphs_coalesce_into_one_text_object() {
    let mut page = empty_page();
    for i in 0..5 {
        page.fragments.push(make_glyph(
            50.0 + (i as f32) * 6.0,
            100.0,
            FontHandle(0),
            black(),
            12.0,
            0x0050 + i,
        ));
    }
    let fonts = [default_font_arc()];
    let bytes = build_for(&page, &fonts);

    let bt = op_count(&bytes, "BT");
    let et = op_count(&bytes, "ET");
    assert_eq!(
        bt,
        1,
        "5 same-style glyphs must coalesce into 1 BT block, got {bt}; output:\n{}",
        String::from_utf8_lossy(&bytes)
    );
    assert_eq!(et, 1, "matching ET count must equal BT count");
    // Five Tj's — one per glyph (we re-issue Tm + Tj per glyph for
    // pixel-perfect placement; see emit_glyph_run docs).
    let tj = op_count(&bytes, "Tj");
    assert_eq!(tj, 5, "expected 5 Tj operators, got {tj}");
}

/// "Hello" in red followed by "World" in blue (same font, same size) →
/// the colour change forces a new `BT` block. Two `BT` blocks total.
#[test]
fn color_change_splits_glyph_run() {
    let mut page = empty_page();
    for i in 0..5 {
        page.fragments.push(make_glyph(
            50.0 + (i as f32) * 6.0,
            100.0,
            FontHandle(0),
            red(),
            12.0,
            0x0048 + i,
        ));
    }
    for i in 0..5 {
        page.fragments.push(make_glyph(
            120.0 + (i as f32) * 6.0,
            100.0,
            FontHandle(0),
            blue(),
            12.0,
            0x0057 + i,
        ));
    }
    let fonts = [default_font_arc()];
    let bytes = build_for(&page, &fonts);

    let bt = op_count(&bytes, "BT");
    assert_eq!(
        bt,
        2,
        "colour change between glyphs must split the run; got {bt} BT block(s):\n{}",
        String::from_utf8_lossy(&bytes)
    );
    // Both colours appear.
    assert!(contains_bytes(&bytes, b"1 0 0 rg"), "red `rg` missing");
    assert!(contains_bytes(&bytes, b"0 0 1 rg"), "blue `rg` missing");
}

/// Two glyphs in different fonts (same colour, same size) → two `BT`
/// blocks. We register both handles in `fonts_used` so they get distinct
/// resource names (`/F0`, `/F1`).
#[test]
fn font_change_splits_glyph_run() {
    let mut page = empty_page();
    page.fragments.push(make_glyph(
        50.0,
        100.0,
        FontHandle(0),
        black(),
        12.0,
        0x0048,
    ));
    page.fragments.push(make_glyph(
        62.0,
        100.0,
        FontHandle(1),
        black(),
        12.0,
        0x0049,
    ));
    let fonts = [default_font_arc(), second_font_arc()];
    let bytes = build_for(&page, &fonts);

    let bt = op_count(&bytes, "BT");
    assert_eq!(
        bt,
        2,
        "font change must split the run; got {bt} BT block(s):\n{}",
        String::from_utf8_lossy(&bytes),
    );
    assert!(
        contains_bytes(&bytes, b"/F0 12 Tf"),
        "first font's Tf op missing"
    );
    assert!(
        contains_bytes(&bytes, b"/F1 12 Tf"),
        "second font's Tf op missing"
    );
}

/// A border with `top=2, right=0, bottom=2, left=0` → exactly two
/// FILLED edges (Issue 379 trapezoids). Zero-width edges are dropped by
/// [`BorderEdge::is_visible`] before any operator is emitted, and solid
/// edges fill rather than stroke — so the stream has 2 `f` fills and 0
/// `S` strokes.
#[test]
fn border_emits_only_visible_edges() {
    let mut page = empty_page();
    page.fragments.push(Fragment::Border(BorderFragment {
        x: 10.0,
        y: 10.0,
        w: 100.0,
        h: 50.0,
        edges: BorderEdges {
            top: BorderEdge {
                width: 2.0,
                style: BorderStyle::Solid,
                color: black_c(),
            },
            right: BorderEdge {
                width: 0.0,
                style: BorderStyle::None,
                color: black_c(),
            },
            bottom: BorderEdge {
                width: 2.0,
                style: BorderStyle::Solid,
                color: black_c(),
            },
            left: BorderEdge {
                width: 0.0,
                style: BorderStyle::None,
                color: black_c(),
            },
        },
        radii: BorderRadii::default(),
        overprint_stroke: None,
    }));
    let fonts = [default_font_arc()];
    let bytes = build_for(&page, &fonts);

    // Issue 379 — solid edges fill mitered trapezoids, not strokes. Two
    // visible edges → two `f` fills, zero `S` strokes.
    let fills = op_count(&bytes, "f");
    assert_eq!(
        fills,
        2,
        "expected 2 fill ops (top + bottom), got {fills}; output:\n{}",
        String::from_utf8_lossy(&bytes)
    );
    let strokes = op_count(&bytes, "S");
    assert_eq!(
        strokes, 0,
        "solid border must not stroke (Issue 379), got {strokes} `S` ops"
    );
    // Each trapezoid is a closed quad: one `m` + three `l` per edge.
    let moves = op_count(&bytes, "m");
    let lines = op_count(&bytes, "l");
    assert_eq!(moves, 2, "expected 2 m ops (one per edge), got {moves}");
    assert_eq!(lines, 6, "expected 6 l ops (3 per quad), got {lines}");
}

/// A glyph at engine y=100 on an A4 page (height 841.8898) → PDF baseline
/// y ≈ `841.8898 - 100 - ascent_pt`. The bundled Noto Sans declares
/// `ascender=1069, upem=1000`, so at 12 pt the ascent is `12 * 1069/1000
/// = 12.828` pt → expected PDF y ≈ `729.062`.
#[test]
fn glyph_y_flips_with_ascent_correction() {
    let mut page = empty_page();
    page.fragments.push(make_glyph(
        50.0,
        100.0,
        FontHandle(0),
        black(),
        12.0,
        0x0048,
    ));
    let fonts = [default_font_arc()];

    // Compute the expected baseline using the same formula the module
    // documents — keeps the test honest about *why* the number is what
    // it is, not just *what* it is.
    let face = &fonts[0].face;
    let upem = f32::from(face.units_per_em());
    let ascent_pt = f32::from(face.ascender()) * 12.0 / upem;
    let expected_pdf_y = 841.8898 - (100.0 + ascent_pt);

    let bytes = build_for(&page, &fonts);
    let text = String::from_utf8_lossy(&bytes);

    // The Tm op writes `1 0 0 1 tx ty Tm`. We assert the formatted ty is
    // present anywhere in the stream — pdf-writer's ryu emits the
    // shortest round-trip representation.
    let expected = format_number(expected_pdf_y);
    assert!(
        text.contains(&expected),
        "expected PDF y `{expected}` (= 841.8898 - 100 - {ascent_pt}) in stream:\n{text}"
    );
}

/// A rounded border (any positive radius on any corner) routes through
/// the rounded-rect path emit. The output must contain `c` (cubic
/// Bézier) operators — the straight-edge code path never emits them.
#[test]
fn rounded_border_emits_cubic_curves() {
    let mut page = empty_page();
    page.fragments.push(Fragment::Border(BorderFragment {
        x: 20.0,
        y: 20.0,
        w: 80.0,
        h: 30.0,
        edges: BorderEdges {
            top: BorderEdge {
                width: 2.0,
                style: BorderStyle::Solid,
                color: black_c(),
            },
            right: BorderEdge {
                width: 2.0,
                style: BorderStyle::Solid,
                color: black_c(),
            },
            bottom: BorderEdge {
                width: 2.0,
                style: BorderStyle::Solid,
                color: black_c(),
            },
            left: BorderEdge {
                width: 2.0,
                style: BorderStyle::Solid,
                color: black_c(),
            },
        },
        radii: BorderRadii {
            top_left: CornerRadius::circular(8.0),
            top_right: CornerRadius::circular(8.0),
            bottom_right: CornerRadius::circular(8.0),
            bottom_left: CornerRadius::circular(8.0),
        },
        overprint_stroke: None,
    }));
    let fonts = [default_font_arc()];
    let bytes = build_for(&page, &fonts);

    // Four corners ⇒ four cubic `c` operators.
    let curves = op_count(&bytes, "c");
    assert_eq!(
        curves,
        4,
        "expected 4 cubic-Bézier ops (one per corner), got {curves}; output:\n{}",
        String::from_utf8_lossy(&bytes),
    );
    // Single stroke for the whole closed path.
    let strokes = op_count(&bytes, "S");
    assert_eq!(
        strokes, 1,
        "rounded border emits exactly one stroke op, got {strokes}",
    );
    // The path must close — `h` op present.
    assert!(
        contains_bytes(&bytes, b"h\n") || contains_bytes(&bytes, b" h "),
        "rounded border path must close (h op missing)"
    );
}

/// Issue 395 — a UNIFORM rounded border (all four edges share width /
/// colour / style) keeps the single closed-path fast path: exactly one
/// stroke for the whole ring and a closing `h` op. This pins the byte-
/// identical fast path so the per-side split below can be told apart
/// from it — and so the existing `border_radius` golden / wasm_parity
/// baseline never shifts.
#[test]
fn uniform_rounded_border_emits_single_closed_path() {
    let mut page = empty_page();
    let edge = |c: Color| BorderEdge {
        width: 2.0,
        style: BorderStyle::Solid,
        color: c,
    };
    let blue_c = Color::Rgb(blue());
    page.fragments.push(Fragment::Border(BorderFragment {
        x: 20.0,
        y: 20.0,
        w: 80.0,
        h: 30.0,
        edges: BorderEdges {
            top: edge(blue_c.clone()),
            right: edge(blue_c.clone()),
            bottom: edge(blue_c.clone()),
            left: edge(blue_c),
        },
        radii: BorderRadii {
            top_left: CornerRadius::circular(8.0),
            top_right: CornerRadius::circular(8.0),
            bottom_right: CornerRadius::circular(8.0),
            bottom_left: CornerRadius::circular(8.0),
        },
        overprint_stroke: None,
    }));
    let fonts = [default_font_arc()];
    let bytes = build_for(&page, &fonts);

    // One closed ring → exactly one stroke and one close-path.
    let strokes = op_count(&bytes, "S");
    assert_eq!(
        strokes, 1,
        "uniform rounded border must take the single-closed-path fast path (1 `S`), got {strokes}; output:\n{}",
        String::from_utf8_lossy(&bytes),
    );
    assert!(
        contains_bytes(&bytes, b"h\n") || contains_bytes(&bytes, b" h "),
        "uniform rounded border path must close (h op); output:\n{}",
        String::from_utf8_lossy(&bytes),
    );
    // Only the one (blue) stroke colour appears.
    assert!(
        contains_bytes(&bytes, b"0 0 1 RG"),
        "expected blue stroke `0 0 1 RG`; output:\n{}",
        String::from_utf8_lossy(&bytes),
    );
}

/// Issue 395 — a rounded border with ONE differing side (e.g.
/// `border: 2pt solid red; border-bottom: 4pt solid blue;
/// border-radius: 8pt`) takes the per-side split path: each visible side
/// strokes its OWN open sub-path with its own width / colour, so the
/// content stream carries FOUR strokes (one per side, NOT the single
/// closed ring), both the red and the blue stroke colours, and both the
/// `2 w` and `4 w` line widths. This is the fast-path-vs-split-path
/// discriminator.
#[test]
fn per_side_rounded_border_emits_four_strokes_with_distinct_attrs() {
    let mut page = empty_page();
    let red_c = Color::Rgb(red());
    let blue_c = Color::Rgb(blue());
    let red_edge = BorderEdge {
        width: 2.0,
        style: BorderStyle::Solid,
        color: red_c,
    };
    page.fragments.push(Fragment::Border(BorderFragment {
        x: 20.0,
        y: 20.0,
        w: 80.0,
        h: 30.0,
        edges: BorderEdges {
            top: red_edge.clone(),
            right: red_edge.clone(),
            bottom: BorderEdge {
                width: 4.0,
                style: BorderStyle::Solid,
                color: blue_c,
            },
            left: red_edge,
        },
        radii: BorderRadii {
            top_left: CornerRadius::circular(8.0),
            top_right: CornerRadius::circular(8.0),
            bottom_right: CornerRadius::circular(8.0),
            bottom_left: CornerRadius::circular(8.0),
        },
        overprint_stroke: None,
    }));
    let fonts = [default_font_arc()];
    let bytes = build_for(&page, &fonts);
    let text = String::from_utf8_lossy(&bytes);

    // Four independent stroked sub-paths (one per visible side) — NOT the
    // single closed ring of the uniform fast path.
    let strokes = op_count(&bytes, "S");
    assert_eq!(
        strokes, 4,
        "per-side rounded border must stroke each side independently (4 `S`), got {strokes}; output:\n{text}",
    );
    // The per-side path is open — no closing `h`.
    assert!(
        !contains_bytes(&bytes, b"h\n") && !contains_bytes(&bytes, b" h "),
        "per-side rounded border sub-paths are open (no `h`); output:\n{text}",
    );
    // Both edge colours present.
    assert!(
        contains_bytes(&bytes, b"1 0 0 RG"),
        "expected red stroke `1 0 0 RG`; output:\n{text}",
    );
    assert!(
        contains_bytes(&bytes, b"0 0 1 RG"),
        "expected blue stroke `0 0 1 RG`; output:\n{text}",
    );
    // Both edge widths present (`2 w` for the red sides, `4 w` for blue).
    assert!(
        contains_bytes(&bytes, b"2 w"),
        "expected `2 w` line width for the 2pt red sides; output:\n{text}",
    );
    assert!(
        contains_bytes(&bytes, b"4 w"),
        "expected `4 w` line width for the 4pt blue bottom edge; output:\n{text}",
    );
    // Corner transitions are still curved — cubic `c` ops survive the
    // split (each side contributes two half-corner arcs).
    let curves = op_count(&bytes, "c");
    assert!(
        curves >= 4,
        "per-side rounded border must keep curved corners (≥4 `c` ops), got {curves}; output:\n{text}",
    );
}

/// A `border-style: dashed` straight border emits the `d` (set dash
/// pattern) operator. Pins the Phase 2 wiring of the previously-reserved
/// `Dashed` variant.
#[test]
fn dashed_border_emits_dash_pattern() {
    let mut page = empty_page();
    page.fragments.push(Fragment::Border(BorderFragment {
        x: 10.0,
        y: 10.0,
        w: 100.0,
        h: 50.0,
        edges: BorderEdges {
            top: BorderEdge {
                width: 2.0,
                style: BorderStyle::Dashed,
                color: black_c(),
            },
            right: BorderEdge {
                width: 2.0,
                style: BorderStyle::Dashed,
                color: black_c(),
            },
            bottom: BorderEdge {
                width: 2.0,
                style: BorderStyle::Dashed,
                color: black_c(),
            },
            left: BorderEdge {
                width: 2.0,
                style: BorderStyle::Dashed,
                color: black_c(),
            },
        },
        radii: BorderRadii::default(),
        overprint_stroke: None,
    }));
    let fonts = [default_font_arc()];
    let bytes = build_for(&page, &fonts);
    // `d` op is the set-dash-pattern operator (PDF 32000-1 §8.4.4).
    // pdf-writer formats as `[a b] phase d`; the trailing ` d ` with
    // operator + linebreak is the canonical form.
    let dash_ops = op_count(&bytes, "d");
    assert!(
        dash_ops >= 1,
        "expected ≥1 `d` op for dashed border, got {dash_ops}; output:\n{}",
        String::from_utf8_lossy(&bytes),
    );
}

/// A `border-style: double` straight border fills TWO parallel sub-band
/// trapezoids per edge (Issue 379) — pins the CSS 2.1 §8.5.3 two-line
/// behaviour as fills, not strokes.
#[test]
fn double_border_emits_two_strokes_per_edge() {
    let mut page = empty_page();
    page.fragments.push(Fragment::Border(BorderFragment {
        x: 10.0,
        y: 10.0,
        w: 100.0,
        h: 50.0,
        edges: BorderEdges {
            top: BorderEdge {
                width: 6.0,
                style: BorderStyle::Double,
                color: black_c(),
            },
            right: BorderEdge {
                width: 6.0,
                style: BorderStyle::Double,
                color: black_c(),
            },
            bottom: BorderEdge {
                width: 6.0,
                style: BorderStyle::Double,
                color: black_c(),
            },
            left: BorderEdge {
                width: 6.0,
                style: BorderStyle::Double,
                color: black_c(),
            },
        },
        radii: BorderRadii::default(),
        overprint_stroke: None,
    }));
    let fonts = [default_font_arc()];
    let bytes = build_for(&page, &fonts);
    // Issue 379 — each visible edge fills TWO sub-band trapezoids (inner
    // + outer third, blank middle third). Four sides × two fills = 8
    // `f` ops, zero strokes.
    let fills = op_count(&bytes, "f");
    assert_eq!(
        fills,
        8,
        "double border: 4 sides × 2 fills = 8 fill ops, got {fills}:\n{}",
        String::from_utf8_lossy(&bytes),
    );
    let strokes = op_count(&bytes, "S");
    assert_eq!(
        strokes, 0,
        "double border must not stroke (Issue 379), got {strokes} `S` ops"
    );
}

/// Issue 379 — a solid square-corner border fills exactly four mitered
/// trapezoids (no strokes) and the TOP edge's trapezoid carries the
/// pinned outer→inner miter coordinates. Geometry: border-box at
/// `(10, 10)` size `100 × 50`, uniform `4 pt` solid edges. PDF y-up
/// space (page height `H`):
///   outer top-left  = (10, H-10)        inner top-left  = (14, H-14)
///   outer top-right = (110, H-10)       inner top-right = (106, H-14)
/// The top trapezoid is `m 10 (H-10) / l 110 (H-10) / l 106 (H-14) /
/// l 14 (H-14) / h / f` — the two slanted sides are the corner miter
/// diagonals.
#[test]
fn solid_border_fills_four_mitered_trapezoids() {
    let mut page = empty_page();
    let h = page.size.height();
    page.fragments.push(Fragment::Border(BorderFragment {
        x: 10.0,
        y: 10.0,
        w: 100.0,
        h: 50.0,
        edges: BorderEdges {
            top: BorderEdge {
                width: 4.0,
                style: BorderStyle::Solid,
                color: black_c(),
            },
            right: BorderEdge {
                width: 4.0,
                style: BorderStyle::Solid,
                color: black_c(),
            },
            bottom: BorderEdge {
                width: 4.0,
                style: BorderStyle::Solid,
                color: black_c(),
            },
            left: BorderEdge {
                width: 4.0,
                style: BorderStyle::Solid,
                color: black_c(),
            },
        },
        radii: BorderRadii::default(),
        overprint_stroke: None,
    }));
    let fonts = [default_font_arc()];
    let bytes = build_for(&page, &fonts);

    // Four edges → four `f` fills, zero `S` strokes.
    let fills = op_count(&bytes, "f");
    assert_eq!(
        fills,
        4,
        "expected 4 trapezoid fills, got {fills}; output:\n{}",
        String::from_utf8_lossy(&bytes),
    );
    assert_eq!(
        op_count(&bytes, "S"),
        0,
        "solid border must emit zero strokes (Issue 379)"
    );

    // Pin the top trapezoid's outer→inner miter coordinates.
    let n = format_number;
    let top_y = n(h - 10.0); // outer top
    let in_y = n(h - 14.0); // inner top (inset by top width)
    let move_op = format!("{} {} m", n(10.0), top_y); // outer TL
    let outer_tr = format!("{} {} l", n(110.0), top_y); // outer TR
    let inner_tr = format!("{} {} l", n(106.0), in_y); // inner TR (miter)
    let inner_tl = format!("{} {} l", n(14.0), in_y); // inner TL (miter)
    for needle in [&move_op, &outer_tr, &inner_tr, &inner_tl] {
        assert!(
            contains_bytes(&bytes, needle.as_bytes()),
            "top trapezoid op `{needle}` missing; output:\n{}",
            String::from_utf8_lossy(&bytes),
        );
    }
}

/// Issue 379 task 3 — a uniform translucent solid border fills as ONE
/// even-odd ring (outer rect minus inner rect) under a single `/ca`
/// ExtGState, so it composites once instead of four overlapping corner
/// double-composites. The stream therefore has exactly one `f*`
/// (even-odd fill) and zero non-zero `f` fills.
#[test]
fn translucent_uniform_border_fills_one_even_odd_group() {
    let mut page = empty_page();
    let translucent = Color::Rgb(Rgb {
        r: 0,
        g: 0,
        b: 0,
        a: 128,
    });
    let edge = |c: &Color| BorderEdge {
        width: 4.0,
        style: BorderStyle::Solid,
        color: c.clone(),
    };
    page.fragments.push(Fragment::Border(BorderFragment {
        x: 10.0,
        y: 10.0,
        w: 100.0,
        h: 50.0,
        edges: BorderEdges {
            top: edge(&translucent),
            right: edge(&translucent),
            bottom: edge(&translucent),
            left: edge(&translucent),
        },
        radii: BorderRadii::default(),
        overprint_stroke: None,
    }));
    let fonts = [default_font_arc()];
    let bytes = build_for(&page, &fonts);

    let eo_fills = op_count(&bytes, "f*");
    assert_eq!(
        eo_fills,
        1,
        "translucent uniform border must fill one even-odd ring, got {eo_fills}; output:\n{}",
        String::from_utf8_lossy(&bytes),
    );
    assert_eq!(
        op_count(&bytes, "f"),
        0,
        "even-odd ring path must not also emit a non-zero `f` fill"
    );
    // Two subpaths (outer rect + inner rect) → two `m` ops.
    assert_eq!(
        op_count(&bytes, "m"),
        2,
        "even-odd ring is outer + inner rect = 2 moveto ops"
    );
    // The `/ca` alpha ExtGState is referenced exactly once (`gs` op).
    assert_eq!(
        op_count(&bytes, "gs"),
        1,
        "translucent border references its alpha ExtGState once"
    );
}

/// Issue 379 task 2 — a dashed square-corner border keeps the stroke
/// emit (the dash pattern needs a real stroke) but each segment runs the
/// full OUTER corner extent in its long axis so dashes reach the
/// corners. The top edge strokes from `x=10` to `x=110` (the outer
/// left/right rect extents), centred in the band at `y = H-10-2`.
#[test]
fn dashed_border_spans_outer_corner_extents() {
    let mut page = empty_page();
    let h = page.size.height();
    let edge = || BorderEdge {
        width: 4.0,
        style: BorderStyle::Dashed,
        color: black_c(),
    };
    page.fragments.push(Fragment::Border(BorderFragment {
        x: 10.0,
        y: 10.0,
        w: 100.0,
        h: 50.0,
        edges: BorderEdges {
            top: edge(),
            right: edge(),
            bottom: edge(),
            left: edge(),
        },
        radii: BorderRadii::default(),
        overprint_stroke: None,
    }));
    let fonts = [default_font_arc()];
    let bytes = build_for(&page, &fonts);

    // Still strokes (one per edge), still emits the dash pattern.
    assert_eq!(op_count(&bytes, "S"), 4, "dashed border strokes 4 edges");
    assert!(has_op(&bytes, "d") || op_count(&bytes, "d") >= 1);
    // Top segment: moveto at the outer-left extent, lineto the
    // outer-right extent, centred in the band (y = H - 10 - width/2).
    let cy = format_number(h - 10.0 - 2.0);
    let move_op = format!("{} {} m", format_number(10.0), cy);
    let line_op = format!("{} {} l", format_number(110.0), cy);
    assert!(
        contains_bytes(&bytes, move_op.as_bytes()),
        "dashed top moveto at outer-left extent `{move_op}` missing; output:\n{}",
        String::from_utf8_lossy(&bytes),
    );
    assert!(
        contains_bytes(&bytes, line_op.as_bytes()),
        "dashed top lineto at outer-right extent `{line_op}` missing; output:\n{}",
        String::from_utf8_lossy(&bytes),
    );
}

/// Determinism: two builds with bit-identical inputs produce bit-identical
/// outputs. The page mixes a rect, a border and a coalesced text run so
/// every emission path runs at least once.
#[test]
fn two_builds_are_byte_identical() {
    let mut page = empty_page();
    page.fragments.push(Fragment::Rect(RectFragment {
        x: 10.0,
        y: 10.0,
        w: 100.0,
        h: 50.0,
        fill: Some(Color::Rgb(red())),
        spot: None,
        overprint_fill: None,
        radii: BorderRadii::default(),
    }));
    page.fragments.push(Fragment::Border(BorderFragment {
        x: 20.0,
        y: 20.0,
        w: 80.0,
        h: 30.0,
        edges: BorderEdges {
            top: BorderEdge {
                width: 1.0,
                style: BorderStyle::Solid,
                color: black_c(),
            },
            right: BorderEdge {
                width: 1.0,
                style: BorderStyle::Solid,
                color: black_c(),
            },
            bottom: BorderEdge {
                width: 1.0,
                style: BorderStyle::Solid,
                color: black_c(),
            },
            left: BorderEdge {
                width: 1.0,
                style: BorderStyle::Solid,
                color: black_c(),
            },
        },
        radii: BorderRadii::default(),
        overprint_stroke: None,
    }));
    for i in 0..4 {
        page.fragments.push(make_glyph(
            50.0 + (i as f32) * 6.0,
            100.0,
            FontHandle(0),
            black(),
            12.0,
            0x0048 + i,
        ));
    }
    let fonts = [default_font_arc()];

    let a = build_for(&page, &fonts);
    let b = build_for(&page, &fonts);
    assert_eq!(a, b, "two builds must be byte-identical");
    assert!(!a.is_empty(), "stream must not be empty (smoke)");
}

// ---------------------------------------------------------------------------
// Issue 41 — box-shadow content-stream emit
// ---------------------------------------------------------------------------

/// A sharp `box-shadow` (`blur_radius == 0`) on a square-cornered box
/// emits a plain filled rectangle — `re` + `f` ops, no `Do` reference.
#[test]
fn sharp_shadow_emits_filled_rect() {
    let mut page = empty_page();
    page.fragments.push(Fragment::Shadow(ShadowFragment {
        x: 10.0,
        y: 10.0,
        w: 80.0,
        h: 40.0,
        blur_radius: 0.0,
        radii: BorderRadii::default(),
        color: Color::Rgb(Rgb::new(0, 0, 0)),
        inset: false,
        clip: None,
    }));
    let fonts = [default_font_arc()];
    let bytes = build_for(&page, &fonts);
    // A sharp square-cornered shadow uses the rect op, not a cubic
    // path. No `c` (cubic) ops should appear.
    let curves = op_count(&bytes, "c");
    assert_eq!(
        curves,
        0,
        "sharp square shadow must not emit cubic curves; got {curves}; output:\n{}",
        String::from_utf8_lossy(&bytes),
    );
    // No `Do` (XObject draw) op — blurred path is what triggers that.
    assert!(
        !contains_bytes(&bytes, b" Do\n") && !contains_bytes(&bytes, b" Do "),
        "sharp shadow must not reference an XObject"
    );
    // Confirm a filled-rect op is present (the `f` fill operator).
    assert!(
        op_count(&bytes, "f") >= 1,
        "sharp shadow must emit at least one fill op; output:\n{}",
        String::from_utf8_lossy(&bytes),
    );
}

/// A blurred `box-shadow` (`blur_radius > 0`) emits an XObject draw
/// — `Do /SX0` — wrapped in a `q ... cm ... Q` block so the cm matrix
/// scales the unit-sized image to the bitmap's pixel bounds.
#[test]
fn blurred_shadow_emits_xobject_draw() {
    let mut page = empty_page();
    page.fragments.push(Fragment::Shadow(ShadowFragment {
        x: 50.0,
        y: 50.0,
        w: 100.0,
        h: 40.0,
        blur_radius: 8.0,
        radii: BorderRadii::default(),
        color: Color::Rgb(Rgb::new(0, 0, 0)),
        inset: false,
        clip: None,
    }));
    let fonts = [default_font_arc()];
    let bytes = build_for(&page, &fonts);
    // The resource name is deterministic — `SX0` for the first blurred
    // shadow on the page.
    assert!(
        contains_bytes(&bytes, b"/SX0"),
        "blurred shadow must reference /SX0 in the content stream; output:\n{}",
        String::from_utf8_lossy(&bytes),
    );
    // The `cm` op (custom transformation matrix) sets up the
    // image-to-page scaling.
    assert!(
        op_count(&bytes, "cm") >= 1,
        "blurred shadow must emit a cm op; output:\n{}",
        String::from_utf8_lossy(&bytes),
    );
}

/// Issue 424 — an oversize blurred shadow (padded bitmap over
/// `SHADOW_MAX_DIM` = 4096 px) consumes no `SX{n}` slot: the content
/// stream emits no `Do` for it and the NEXT blurred shadow's reference
/// is `/SX0` with its own geometry. Pre-424 the emitter bumped the
/// index for every blurred fragment, so the second shadow referenced
/// the dangling `/SX1` while `/SX0` (the second shadow's bitmap) drew
/// at the first shadow's rect.
#[test]
fn issue_424_oversize_blurred_shadow_skips_slot_and_do() {
    let mut page = empty_page();
    // pad = blur.ceil() = 3000 → padded bitmap 6050×6030 px — over the
    // 4096 px per-axis cap, so `rasterise_one` refuses it.
    page.fragments.push(Fragment::Shadow(ShadowFragment {
        x: 10.0,
        y: 10.0,
        w: 50.0,
        h: 30.0,
        blur_radius: 3000.0,
        radii: BorderRadii::default(),
        color: Color::Rgb(Rgb::new(0, 0, 0)),
        inset: false,
        clip: None,
    }));
    // pad = 8 → 116×56 px at (42, 42) — rasterises fine.
    page.fragments.push(Fragment::Shadow(ShadowFragment {
        x: 50.0,
        y: 50.0,
        w: 100.0,
        h: 40.0,
        blur_radius: 8.0,
        radii: BorderRadii::default(),
        color: Color::Rgb(Rgb::new(0, 0, 0)),
        inset: false,
        clip: None,
    }));
    let fonts = [default_font_arc()];
    let bytes = build_for(&page, &fonts);
    // Exactly one XObject draw — the in-range shadow.
    assert_eq!(
        op_count(&bytes, "Do"),
        1,
        "exactly one blurred shadow must draw; output:\n{}",
        String::from_utf8_lossy(&bytes),
    );
    assert!(
        contains_bytes(&bytes, b"/SX0"),
        "the surviving shadow must reference the dense /SX0 slot; output:\n{}",
        String::from_utf8_lossy(&bytes),
    );
    assert!(
        !contains_bytes(&bytes, b"/SX1"),
        "no dangling /SX1 reference may be emitted (Issue 424); output:\n{}",
        String::from_utf8_lossy(&bytes),
    );
    // The cm placement must be the SECOND shadow's geometry: σ = 4 pt,
    // padded by 3σ = 12 pt: width 100+24 = 124, height 40+24 = 64,
    // x 50−12 = 38 (pdf-writer formats integral floats as ints).
    assert!(
        contains_bytes(&bytes, b"124 0 0 64 38 "),
        "/SX0 must draw at the second shadow's rect; output:\n{}",
        String::from_utf8_lossy(&bytes),
    );
}

/// A rounded sharp shadow (`blur_radius == 0` + rounded corners) emits
/// the rounded-rect filled path (four cubic Béziers + `h` + `f`).
#[test]
fn rounded_sharp_shadow_emits_filled_rounded_path() {
    let mut page = empty_page();
    page.fragments.push(Fragment::Shadow(ShadowFragment {
        x: 10.0,
        y: 10.0,
        w: 80.0,
        h: 40.0,
        blur_radius: 0.0,
        radii: BorderRadii {
            top_left: CornerRadius::circular(8.0),
            top_right: CornerRadius::circular(8.0),
            bottom_right: CornerRadius::circular(8.0),
            bottom_left: CornerRadius::circular(8.0),
        },
        color: Color::Rgb(Rgb::new(204, 0, 0)),
        inset: false,
        clip: None,
    }));
    let fonts = [default_font_arc()];
    let bytes = build_for(&page, &fonts);
    // Four corners ⇒ four cubic ops.
    assert_eq!(
        op_count(&bytes, "c"),
        4,
        "rounded sharp shadow must emit 4 cubic Bézier ops; output:\n{}",
        String::from_utf8_lossy(&bytes),
    );
    assert!(
        op_count(&bytes, "f") >= 1,
        "rounded sharp shadow must emit a fill op",
    );
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Re-emit `v` through pdf-writer's own `Content` formatter so the test
/// asserts on the **exact** byte sequence the production emitter would
/// have written. We construct a minimal `Tm` operation, run pdf-writer
/// over it, then extract the formatted number from the operand list.
///
/// Doing it this way means the test follows pdf-writer's float-formatting
/// rules (ryu shortest round-trip, integer fast path) without us having
/// to depend on `ryu` directly — that crate is a transitive dep of
/// pdf-writer and not part of the engine's public dependency set.
fn format_number(v: f32) -> String {
    let mut c = pdf_writer::Content::new();
    c.set_text_matrix([0.0, 0.0, 0.0, 0.0, 0.0, v]);
    let buf = c.finish().to_vec();
    let s = String::from_utf8_lossy(&buf).to_string();
    // Output looks like "0 0 0 0 0 <v> Tm\n". Split on whitespace and
    // grab the 6th operand.
    let parts: Vec<&str> = s.split_whitespace().collect();
    assert!(parts.len() >= 7, "unexpected pdf-writer output: {s:?}");
    parts[5].to_owned()
}

// ---------------------------------------------------------------------------
// Issue 96 — typed-`Color` end-to-end (DEVIATIONS 73.A + 74.A closed).
// ---------------------------------------------------------------------------
//
// These tests pin the spec's acceptance table: `cmyk(...)` /
// `device-cmyk(...)` declarations on `color:` must survive end-to-end
// down to the PDF content stream instead of being collapsed through
// sRGB at the cascade boundary. Each test drives
// `build_content_stream` directly
// (no full pipeline), constructs a one-glyph `PlacedGlyph` with the
// typed `Color` under test, and asserts on byte substrings of the
// emitted content stream.

/// Build a one-glyph page with a single typed-`Color` text fragment.
fn glyph_page_with_color(color: Color) -> Page {
    let mut page = Page::default();
    page.fragments.push(Fragment::Glyph(PlacedGlyph {
        x: 50.0,
        y: 100.0,
        glyph: GlyphFragment {
            x: 50.0,
            glyph_id: 0,
            advance: 6.0,
            font_handle: FontHandle::BUNDLED,
            color,
            font_size_pt: 12.0,
            codepoint: Some(b'A' as u32),
            additional_codepoints: Vec::new(),
            page_counter: None,
            target_counter: None,
            link_box: None,
            baseline_shift_pt: 0.0,
            y_offset_pt: 0.0,
            text_decoration: otisk_style::computed::style::TextDecorationLine::None,
            text_decoration_color: None,
            text_decoration_style: otisk_style::css::property::TextDecorationStyleValue::Solid,
            text_decoration_thickness: None,
            text_underline_offset: None,
            is_break_hyphen: false,
            is_word_space: false,
            gpos_x_offset_pt: 0.0,
            gpos_y_offset_pt: 0.0,
            leader: None,
        },
        overprint_fill: None,
    }));
    page
}

/// Drive the registry-aware content-stream builder for one page.
fn build_for_intent_color(
    color: Color,
    intent: OutputIntent,
    registry: Option<&otisk_color::IccProfileRegistry>,
) -> Vec<u8> {
    let fonts = [default_font_arc()];
    let page = glyph_page_with_color(color);
    let remappers = remappers_for(&page, &fonts);
    let refs: Vec<&GlyphRemapper> = remappers.iter().collect();
    build_content_stream(
        &page,
        &fonts,
        &refs,
        &ContentStreamOptions {
            output_intent: intent,
            icc_registry: registry,
            ..ContentStreamOptions::default()
        },
    )
    .bytes
}

/// Acceptance #1 — `color: cmyk(0.2, 0.4, 0.6, 0.0)` under
/// `OutputIntent::Fogra39` emits the literal `0.2 0.4 0.6 0.0 k`
/// four-component operator in the content stream — no drift through
/// sRGB. Pinned by byte-grep.
#[test]
fn issue96_cmyk_managed_under_fogra39_emits_verbatim_k_op() {
    let reg = otisk_color::IccProfileRegistry::default();
    let bytes = build_for_intent_color(
        Color::Cmyk {
            c: 0.2,
            m: 0.4,
            y: 0.6,
            k: 0.0,
            mode: CmykMode::Managed,
        },
        OutputIntent::Fogra39,
        Some(&reg),
    );
    assert!(
        contains_bytes(&bytes, b"0.2 0.4 0.6 0 k"),
        "issue96 acc#1: managed cmyk(0.2,0.4,0.6,0) under FOGRA39 must emit \
         literal `0.2 0.4 0.6 0 k`; content stream:\n{}",
        String::from_utf8_lossy(&bytes),
    );
}

/// Acceptance #2 — `color: device-cmyk(0.5, 0.3, 0.7, 0.0)` under
/// `OutputIntent::Fogra39` emits the literal `0.5 0.3 0.7 0 k`
/// regardless of which CMYK profile is registered — Device CMYK is
/// the author's opt-out from profile management.
#[test]
fn issue96_device_cmyk_under_fogra39_emits_verbatim_k_op() {
    let reg = otisk_color::IccProfileRegistry::default();
    let bytes = build_for_intent_color(
        Color::Cmyk {
            c: 0.5,
            m: 0.3,
            y: 0.7,
            k: 0.0,
            mode: CmykMode::Device,
        },
        OutputIntent::Fogra39,
        Some(&reg),
    );
    assert!(
        contains_bytes(&bytes, b"0.5 0.3 0.7 0 k"),
        "issue96 acc#2: device-cmyk(0.5,0.3,0.7,0) must emit literal `0.5 0.3 0.7 0 k`; \
         content stream:\n{}",
        String::from_utf8_lossy(&bytes),
    );
}

/// Acceptance #3 — `color: rgb(255, 0, 0)` with `OutputIntent::Fogra39`
/// still ICC-converts to CMYK (the pre-Issue-96 behaviour for sRGB
/// authors is preserved). The naïve GCR transform pins `(0, 1, 1, 0)`
/// on the red corner.
#[test]
fn issue96_rgb_red_under_fogra39_still_icc_converts_to_cmyk() {
    let reg = otisk_color::IccProfileRegistry::default();
    let bytes = build_for_intent_color(
        Color::Rgb(Rgb::new(255, 0, 0)),
        OutputIntent::Fogra39,
        Some(&reg),
    );
    // pdf-writer formats `1.0_f32` as `1`, `0.0_f32` as `0`. The naïve
    // GCR transform on pure red gives `(0, 1, 1, 0)` exactly.
    assert!(
        contains_bytes(&bytes, b"0 1 1 0 k"),
        "issue96 acc#3: rgb(255,0,0) under FOGRA39 must ICC-convert to `0 1 1 0 k`; \
         content stream:\n{}",
        String::from_utf8_lossy(&bytes),
    );
}

/// Pure-black bypass (Issue 75, widened in Issue 96) still fires on
/// text. `Color::Rgb(0,0,0)` under FOGRA39 must emit the literal
/// `0 0 0 1 k` (pure-K black) regardless of `BlackPolicy`.
#[test]
fn issue96_pure_black_rgb_text_takes_bypass_under_fogra39() {
    let reg = otisk_color::IccProfileRegistry::default();
    let bytes = build_for_intent_color(
        Color::Rgb(Rgb::new(0, 0, 0)),
        OutputIntent::Fogra39,
        Some(&reg),
    );
    assert!(
        contains_bytes(&bytes, b"0 0 0 1 k"),
        "issue96: Color::Rgb pure black on text must emit literal `0 0 0 1 k`; \
         content stream:\n{}",
        String::from_utf8_lossy(&bytes),
    );
}

/// Pure-black bypass widening — `Color::Cmyk { c=m=y=0, k=1, Managed }`
/// also takes the bypass on text under FOGRA39 (the widened form
/// of the Issue-75 pure-black detection).
#[test]
fn issue96_pure_black_cmyk_managed_text_takes_bypass_under_fogra39() {
    let reg = otisk_color::IccProfileRegistry::default();
    let bytes = build_for_intent_color(
        Color::Cmyk {
            c: 0.0,
            m: 0.0,
            y: 0.0,
            k: 1.0,
            mode: CmykMode::Managed,
        },
        OutputIntent::Fogra39,
        Some(&reg),
    );
    assert!(
        contains_bytes(&bytes, b"0 0 0 1 k"),
        "issue96: managed cmyk(0,0,0,1) on text must emit literal `0 0 0 1 k`; \
         content stream:\n{}",
        String::from_utf8_lossy(&bytes),
    );
}

/// Managed CMYK + sRGB intent — the source CMYK must ICC-convert to
/// sRGB and emit an `rg` operator (no `k`). The naïve transform's
/// inverse gives near-pure-red for `cmyk(0,1,1,0)`.
#[test]
fn issue96_managed_cmyk_red_under_srgb_intent_emits_rg() {
    let reg = otisk_color::IccProfileRegistry::default();
    let bytes = build_for_intent_color(
        Color::Cmyk {
            c: 0.0,
            m: 1.0,
            y: 1.0,
            k: 0.0,
            mode: CmykMode::Managed,
        },
        OutputIntent::Srgb,
        Some(&reg),
    );
    // sRGB intent must emit `rg` (not `k`). Body of value-test —
    // assertion is "no `k` operator" + "an `rg` operator landed".
    assert!(
        contains_bytes(&bytes, b" rg\n") || contains_bytes(&bytes, b" rg "),
        "issue96: managed CMYK under sRGB intent must emit an `rg` operator; \
         content stream:\n{}",
        String::from_utf8_lossy(&bytes),
    );
    // Pure-red corner round-trips to ≥ 0.99 on the red channel under
    // the naïve transform; we don't pin an exact byte sequence here
    // because the ryu shortest-form output depends on the exact f32
    // result. The presence of `rg` is the load-bearing acceptance.
}

/// `scan_glyph_run` must break a run when adjacent glyphs carry
/// different typed-`Color` variants. Adjacent `Color::Rgb` and
/// `Color::Cmyk { Device }` glyphs at the same font + size must produce
/// two `BT ... ET` text objects (one per colour), not one merged run.
#[test]
fn issue96_scan_glyph_run_breaks_on_color_variant_change() {
    let mut page = Page::default();
    // First glyph: managed CMYK black.
    page.fragments.push(Fragment::Glyph(PlacedGlyph {
        x: 50.0,
        y: 100.0,
        glyph: GlyphFragment {
            x: 50.0,
            glyph_id: 0,
            advance: 6.0,
            font_handle: FontHandle::BUNDLED,
            color: Color::Cmyk {
                c: 0.5,
                m: 0.5,
                y: 0.0,
                k: 0.0,
                mode: CmykMode::Device,
            },
            font_size_pt: 12.0,
            codepoint: Some(b'A' as u32),
            additional_codepoints: Vec::new(),
            page_counter: None,
            target_counter: None,
            link_box: None,
            baseline_shift_pt: 0.0,
            y_offset_pt: 0.0,
            text_decoration: otisk_style::computed::style::TextDecorationLine::None,
            text_decoration_color: None,
            text_decoration_style: otisk_style::css::property::TextDecorationStyleValue::Solid,
            text_decoration_thickness: None,
            text_underline_offset: None,
            is_break_hyphen: false,
            is_word_space: false,
            gpos_x_offset_pt: 0.0,
            gpos_y_offset_pt: 0.0,
            leader: None,
        },
        overprint_fill: None,
    }));
    // Second glyph: same font + size, but `Color::Rgb` instead. The
    // run-scanner must split here so each glyph gets its own `BT/ET`
    // pair with the correct fill operator.
    page.fragments.push(Fragment::Glyph(PlacedGlyph {
        x: 56.0,
        y: 100.0,
        glyph: GlyphFragment {
            x: 56.0,
            glyph_id: 0,
            advance: 6.0,
            font_handle: FontHandle::BUNDLED,
            color: Color::Rgb(Rgb::new(255, 0, 0)),
            font_size_pt: 12.0,
            codepoint: Some(b'A' as u32),
            additional_codepoints: Vec::new(),
            page_counter: None,
            target_counter: None,
            link_box: None,
            baseline_shift_pt: 0.0,
            y_offset_pt: 0.0,
            text_decoration: otisk_style::computed::style::TextDecorationLine::None,
            text_decoration_color: None,
            text_decoration_style: otisk_style::css::property::TextDecorationStyleValue::Solid,
            text_decoration_thickness: None,
            text_underline_offset: None,
            is_break_hyphen: false,
            is_word_space: false,
            gpos_x_offset_pt: 0.0,
            gpos_y_offset_pt: 0.0,
            leader: None,
        },
        overprint_fill: None,
    }));
    let fonts = [default_font_arc()];
    let bytes = build_for(&page, &fonts);
    // Two distinct text objects ⇒ two `BT` markers.
    let bt_count = op_count(&bytes, "BT");
    assert!(
        bt_count >= 2,
        "issue96: differing typed `Color` between adjacent glyphs must split the run; \
         got {bt_count} BT markers; content stream:\n{}",
        String::from_utf8_lossy(&bytes),
    );
}

/// Without an `IccProfileRegistry`, the typed-`Color` dispatcher falls
/// back to the naïve `(1-c)·(1-k)` transform for managed CMYK + sRGB
/// intent. Pins the `None` arm so legacy seams that haven't adopted the
/// registry still produce something rendered.
#[test]
fn issue96_no_registry_managed_cmyk_under_srgb_uses_naive_fallback() {
    let bytes = build_for_intent_color(
        Color::Cmyk {
            c: 0.0,
            m: 1.0,
            y: 1.0,
            k: 0.0,
            mode: CmykMode::Managed,
        },
        OutputIntent::Srgb,
        None,
    );
    // No registry — managed CMYK falls back to `to_rgb_fallback`. Pure
    // red maps to `(1.0, 0.0, 0.0)` → emitted as `1 0 0 rg`.
    assert!(
        contains_bytes(&bytes, b"1 0 0 rg"),
        "issue96 None-registry fallback: managed cmyk(0,1,1,0) under sRGB must emit \
         `1 0 0 rg`; content stream:\n{}",
        String::from_utf8_lossy(&bytes),
    );
}

// =============================================================================
// Issue 97 — typed-`Color` end-to-end for `background-color` (`RectFragment.fill`)
// =============================================================================
//
// Mirrors the Issue-96 glyph-emit tests above for the rectangle-fill
// path. The dispatch table is shared (`set_fill_for_intent_color`), so
// the per-variant rect tests pin that the rect emitter actually routes
// through the typed-`Color` helper (and not the legacy `set_fill_for_intent`
// `Rgb`-only shim).

/// Build a one-rect page for the typed-`Color` rect dispatcher.
fn build_rect_page_with_fill(
    fill: Color,
    intent: OutputIntent,
    registry: Option<&otisk_color::IccProfileRegistry>,
) -> Vec<u8> {
    let fonts = [default_font_arc()];
    let mut page = empty_page();
    page.fragments.push(Fragment::Rect(RectFragment {
        x: 10.0,
        y: 10.0,
        w: 100.0,
        h: 50.0,
        fill: Some(fill),
        spot: None,
        overprint_fill: None,
        radii: BorderRadii::default(),
    }));
    let remappers = remappers_for(&page, &fonts);
    let refs: Vec<&GlyphRemapper> = remappers.iter().collect();
    build_content_stream(
        &page,
        &fonts,
        &refs,
        &ContentStreamOptions {
            output_intent: intent,
            icc_registry: registry,
            ..ContentStreamOptions::default()
        },
    )
    .bytes
}

/// Acceptance bullet — managed CMYK background under FOGRA39 emits the
/// declared `c m y k k` operator verbatim. No sRGB round-trip.
#[test]
fn issue97_managed_cmyk_rect_fill_emits_verbatim_k_op_under_fogra39() {
    let reg = otisk_color::IccProfileRegistry::default();
    let bytes = build_rect_page_with_fill(
        Color::Cmyk {
            c: 0.0,
            m: 1.0,
            y: 1.0,
            k: 0.0,
            mode: CmykMode::Managed,
        },
        OutputIntent::Fogra39,
        Some(&reg),
    );
    assert!(
        contains_bytes(&bytes, b"0 1 1 0 k"),
        "issue97 acc#1: managed cmyk(0,1,1,0) rect fill under FOGRA39 must emit \
         literal `0 1 1 0 k`; content stream:\n{}",
        String::from_utf8_lossy(&bytes),
    );
}

/// Acceptance bullet — device CMYK background passes through verbatim
/// regardless of which CMYK profile is registered.
#[test]
fn issue97_device_cmyk_rect_fill_emits_verbatim_k_op_under_fogra39() {
    let reg = otisk_color::IccProfileRegistry::default();
    let bytes = build_rect_page_with_fill(
        Color::Cmyk {
            c: 0.3,
            m: 0.4,
            y: 0.5,
            k: 0.1,
            mode: CmykMode::Device,
        },
        OutputIntent::Fogra39,
        Some(&reg),
    );
    assert!(
        contains_bytes(&bytes, b"0.3 0.4 0.5 0.1 k"),
        "issue97 acc#2: device-cmyk(0.3,0.4,0.5,0.1) rect fill must emit literal \
         `0.3 0.4 0.5 0.1 k`; content stream:\n{}",
        String::from_utf8_lossy(&bytes),
    );
}

/// Acceptance bullet — sRGB rect fill under a CMYK intent still ICC-
/// converts via the naïve GCR transform (pre-Issue-97 behaviour
/// preserved for sRGB authors). Pure red → `0 1 1 0 k`.
#[test]
fn issue97_rgb_rect_fill_under_fogra39_still_icc_converts_to_cmyk() {
    let reg = otisk_color::IccProfileRegistry::default();
    let bytes = build_rect_page_with_fill(
        Color::Rgb(Rgb::new(255, 0, 0)),
        OutputIntent::Fogra39,
        Some(&reg),
    );
    assert!(
        contains_bytes(&bytes, b"0 1 1 0 k"),
        "issue97 acc#3: rgb(255,0,0) rect fill under FOGRA39 must ICC-convert to \
         `0 1 1 0 k`; content stream:\n{}",
        String::from_utf8_lossy(&bytes),
    );
}

/// Acceptance bullet — sRGB rect fill under sRGB intent emits the `rg`
/// fast path verbatim (no CMYK detour). Pins that the typed-`Color`
/// dispatcher hasn't unintentionally widened the sRGB → CMYK transform
/// onto sRGB-intent renders.
#[test]
fn issue97_rgb_rect_fill_under_srgb_intent_emits_rg() {
    let reg = otisk_color::IccProfileRegistry::default();
    let bytes = build_rect_page_with_fill(
        Color::Rgb(Rgb::new(0, 0, 255)),
        OutputIntent::Srgb,
        Some(&reg),
    );
    assert!(
        contains_bytes(&bytes, b"0 0 1 rg"),
        "issue97: rgb(0,0,255) rect fill under sRGB intent must emit `0 0 1 rg`; \
         content stream:\n{}",
        String::from_utf8_lossy(&bytes),
    );
}

/// Spot-colour rect fill is a separate `Color::Spot` path — the rect
/// emitter must still register the `/Separation` colour space and emit
/// `/CS_<name> cs <tint> scn` instead of the cascade-resolved `rg`/`k`
/// fill. Pins the Issue 76 invariant survives the Issue 97 widening.
#[test]
fn issue97_spot_rect_fill_still_emits_separation_operator_pair() {
    let mut page = empty_page();
    let spot = otisk_page::fragment::SpotPaint {
        // Bare CSS spot name (sans `--`).
        name: "pms185".to_owned(),
        // PDF `/Separation` ink name.
        ink_name: "PANTONE 185 C".to_owned(),
        tint: 1.0,
        fallback_cmyk: [0.0, 0.91, 0.76, 0.0],
    };
    page.fragments.push(Fragment::Rect(RectFragment {
        x: 10.0,
        y: 10.0,
        w: 50.0,
        h: 20.0,
        // Cascade-resolved sRGB fallback (the rasteriser-preview tint
        // the cascade computes); the spot path must bypass it and
        // route through the `/Separation` colour space instead.
        fill: Some(Color::Rgb(Rgb::new(228, 0, 43))),
        spot: Some(spot.clone()),
        overprint_fill: None,
        radii: BorderRadii::default(),
    }));
    let fonts = [default_font_arc()];
    let bytes = build_for(&page, &fonts);
    // `CS_pms185` is the resource name; the rect emit writes both the
    // `cs` (colour-space) and the `scn` (set-colour) operator.
    assert!(
        contains_bytes(&bytes, b"CS_pms185"),
        "issue97: spot rect fill must reference its registered colour space; \
         content stream:\n{}",
        String::from_utf8_lossy(&bytes),
    );
    assert!(
        contains_bytes(&bytes, b"scn"),
        "issue97: spot rect fill must emit `scn` for the named colour space",
    );
    // The naïve cascade-resolved fallback (`228/255 0/255 43/255 rg`)
    // must NOT land on the wire — the spot path bypasses it.
    assert!(
        !contains_bytes(&bytes, b"0.894118 0 0.168627 rg"),
        "issue97: spot rect fill must NOT emit its RGB fallback as a regular `rg` op",
    );
}

/// Pure-black bypass — `Color::Rgb(0,0,0)` rect fill under FOGRA39 with
/// `BlackPolicy::True` must take the bypass and emit `0 0 0 1 k`
/// (pure-K black). Pins the widened bypass works for non-text fragments.
#[test]
fn issue97_pure_black_rgb_rect_fill_takes_bypass_under_fogra39() {
    let reg = otisk_color::IccProfileRegistry::default();
    let bytes = build_rect_page_with_fill(
        Color::Rgb(Rgb::new(0, 0, 0)),
        OutputIntent::Fogra39,
        Some(&reg),
    );
    assert!(
        contains_bytes(&bytes, b"0 0 0 1 k"),
        "issue97: pure-black `Color::Rgb` rect fill under FOGRA39 + BlackPolicy::True \
         must emit `0 0 0 1 k` via the pure-K bypass; content stream:\n{}",
        String::from_utf8_lossy(&bytes),
    );
}

// ---------------------------------------------------------------------------
// Issue 98 — typed-`Color` end-to-end for `BorderEdge.color` (stroke) +
// `ShadowFragment.color` (sharp-shadow fill). Closes DEVIATIONS 73.C +
// 73.D. Mirrors the Issue 97 rect-fill harness — every test builds a
// one-fragment page through the registry-aware emit path and byte-greps
// the (uncompressed) content stream for the expected stroke / fill
// operator.
// ---------------------------------------------------------------------------

/// Build a one-border page (solid edges, all four visible) with the
/// given typed `Color`. Pages flow through the registry-aware emit so
/// the stroke dispatcher exercises the same code path the document
/// pipeline does.
fn build_border_page_with_color(
    color: &Color,
    style: BorderStyle,
    intent: OutputIntent,
    registry: Option<&otisk_color::IccProfileRegistry>,
) -> Vec<u8> {
    let fonts = [default_font_arc()];
    let mut page = empty_page();
    let edge = BorderEdge {
        width: 2.0,
        style,
        color: color.clone(),
    };
    page.fragments.push(Fragment::Border(BorderFragment {
        x: 10.0,
        y: 10.0,
        w: 100.0,
        h: 50.0,
        edges: BorderEdges {
            top: edge.clone(),
            right: edge.clone(),
            bottom: edge.clone(),
            left: edge,
        },
        radii: BorderRadii::default(),
        overprint_stroke: None,
    }));
    let remappers = remappers_for(&page, &fonts);
    let refs: Vec<&GlyphRemapper> = remappers.iter().collect();
    build_content_stream(
        &page,
        &fonts,
        &refs,
        &ContentStreamOptions {
            output_intent: intent,
            icc_registry: registry,
            ..ContentStreamOptions::default()
        },
    )
    .bytes
}

/// Build a one-shadow page (sharp, square corners) with the given
/// typed `Color`. The sharp-path emit routes through the typed-`Color`
/// fill dispatcher (`set_fill_for_intent_color`) — same helper the rect
/// fill consumes.
fn build_shadow_page_with_color(
    color: &Color,
    intent: OutputIntent,
    registry: Option<&otisk_color::IccProfileRegistry>,
) -> Vec<u8> {
    let fonts = [default_font_arc()];
    let mut page = empty_page();
    page.fragments.push(Fragment::Shadow(ShadowFragment {
        x: 10.0,
        y: 10.0,
        w: 80.0,
        h: 40.0,
        // blur_radius = 0 → sharp path (filled rect / rounded-rect path).
        // The blurred-path bitmap is intent-blind; the sharp-path emit
        // dispatches via `set_fill_for_intent_color`.
        blur_radius: 0.0,
        radii: BorderRadii::default(),
        color: color.clone(),
        inset: false,
        clip: None,
    }));
    let remappers = remappers_for(&page, &fonts);
    let refs: Vec<&GlyphRemapper> = remappers.iter().collect();
    build_content_stream(
        &page,
        &fonts,
        &refs,
        &ContentStreamOptions {
            output_intent: intent,
            icc_registry: registry,
            ..ContentStreamOptions::default()
        },
    )
    .bytes
}

/// Acceptance bullet — managed CMYK border under FOGRA39 emits the
/// declared `c m y k k` operator verbatim. No sRGB round-trip. Maps to
/// the headline `border: 2pt solid cmyk(...)` acceptance bullet on Issue
/// 98. Issue 379 — solid borders now FILL mitered trapezoids, so the
/// colour flows through the fill dispatcher (lowercase `k`) instead of
/// the stroke dispatcher (uppercase `K`); the verbatim-passthrough
/// guarantee is unchanged.
#[test]
fn issue98_managed_cmyk_border_stroke_emits_verbatim_uppercase_k_under_fogra39() {
    let reg = otisk_color::IccProfileRegistry::default();
    let bytes = build_border_page_with_color(
        &Color::Cmyk {
            c: 0.5,
            m: 0.5,
            y: 0.5,
            k: 1.0,
            mode: CmykMode::Managed,
        },
        BorderStyle::Solid,
        OutputIntent::Fogra39,
        Some(&reg),
    );
    assert!(
        contains_bytes(&bytes, b"0.5 0.5 0.5 1 k"),
        "issue98 acc#1: managed cmyk(0.5,0.5,0.5,1) solid border must emit verbatim \
         `0.5 0.5 0.5 1 k` (lowercase `k` = fill, Issue 379); content stream:\n{}",
        String::from_utf8_lossy(&bytes),
    );
}

/// Acceptance bullet — device-CMYK border passes through verbatim
/// regardless of which CMYK profile is registered. The author opted
/// out of profile-managed conversion via the `device-cmyk(...)`
/// function; the four components flow to the stroke operator as-is.
#[test]
fn issue98_device_cmyk_border_stroke_emits_verbatim_uppercase_k_under_fogra39() {
    let reg = otisk_color::IccProfileRegistry::default();
    let bytes = build_border_page_with_color(
        &Color::Cmyk {
            c: 0.7,
            m: 0.2,
            y: 0.1,
            k: 0.0,
            mode: CmykMode::Device,
        },
        BorderStyle::Solid,
        OutputIntent::Fogra39,
        Some(&reg),
    );
    assert!(
        contains_bytes(&bytes, b"0.7 0.2 0.1 0 k"),
        "issue98 acc#2: device-cmyk(0.7,0.2,0.1,0) solid border must emit verbatim \
         `0.7 0.2 0.1 0 k` (lowercase fill, Issue 379); content stream:\n{}",
        String::from_utf8_lossy(&bytes),
    );
}

/// Acceptance bullet — sRGB border under a CMYK intent still ICC-
/// converts via the naïve GCR transform. Pre-Issue-98 sRGB authors
/// see the same `K` operator they would have seen before.
#[test]
fn issue98_rgb_border_stroke_under_fogra39_still_icc_converts() {
    let reg = otisk_color::IccProfileRegistry::default();
    let bytes = build_border_page_with_color(
        &Color::Rgb(Rgb::new(0, 255, 0)),
        BorderStyle::Solid,
        OutputIntent::Fogra39,
        Some(&reg),
    );
    // Pure green → naïve GCR: K = 1 - max(0,1,0) = 0; C = 1; M = 0; Y = 1.
    // Issue 379 — solid border fills, so lowercase `k`.
    assert!(
        contains_bytes(&bytes, b"1 0 1 0 k"),
        "issue98: rgb(0,255,0) solid border under FOGRA39 must ICC-convert to \
         `1 0 1 0 k` via the naïve GCR (lowercase fill, Issue 379); content stream:\n{}",
        String::from_utf8_lossy(&bytes),
    );
}

/// Verify every border style routes the declared CMYK colour verbatim
/// under FOGRA39. Pins the spec requirement: "Verify all four border
/// styles take the widened color". Issue 379 — continuous styles
/// (`solid` / `double`) now FILL trapezoids (lowercase `k`) while
/// pattern styles (`dashed` / `dotted`) still STROKE (uppercase `K`);
/// the verbatim CMYK components are identical either way.
#[test]
fn issue98_all_border_styles_route_managed_cmyk_through_stroke_dispatcher() {
    let reg = otisk_color::IccProfileRegistry::default();
    let managed = Color::Cmyk {
        c: 0.25,
        m: 0.5,
        y: 0.75,
        k: 0.0,
        mode: CmykMode::Managed,
    };
    for style in [
        BorderStyle::Solid,
        BorderStyle::Dashed,
        BorderStyle::Dotted,
        BorderStyle::Double,
    ] {
        let bytes =
            build_border_page_with_color(&managed, style, OutputIntent::Fogra39, Some(&reg));
        // Continuous styles fill (lowercase), pattern styles stroke
        // (uppercase) — both carry the verbatim CMYK quadruple.
        let op = match style {
            BorderStyle::Dashed | BorderStyle::Dotted => b"0.25 0.5 0.75 0 K".as_slice(),
            _ => b"0.25 0.5 0.75 0 k".as_slice(),
        };
        assert!(
            contains_bytes(&bytes, op),
            "issue98: {style:?} border must emit verbatim `{}`; content stream:\n{}",
            String::from_utf8_lossy(op),
            String::from_utf8_lossy(&bytes),
        );
    }
}

/// Acceptance bullet — managed CMYK sharp shadow under FOGRA39 emits
/// the declared `c m y k k` operator verbatim (lowercase `k` = fill).
/// The sharp-shadow emit reuses the typed-`Color` fill dispatcher
/// (`set_fill_for_intent_color`) — the spec mandates this reuse
/// ("shadow paint usually uses fill operators … the existing
/// `set_fill_for_intent_color` should be reusable there").
#[test]
fn issue98_managed_cmyk_sharp_shadow_emits_verbatim_lowercase_k_under_fogra39() {
    let reg = otisk_color::IccProfileRegistry::default();
    let bytes = build_shadow_page_with_color(
        &Color::Cmyk {
            c: 0.0,
            m: 0.0,
            y: 0.0,
            k: 0.5,
            mode: CmykMode::Managed,
        },
        OutputIntent::Fogra39,
        Some(&reg),
    );
    assert!(
        contains_bytes(&bytes, b"0 0 0 0.5 k"),
        "issue98 acc#3: managed cmyk(0,0,0,0.5) sharp shadow must emit verbatim \
         `0 0 0 0.5 k` (lowercase `k` = fill); content stream:\n{}",
        String::from_utf8_lossy(&bytes),
    );
}

/// sRGB border under sRGB intent still emits the RGB fast path (no
/// CMYK detour). Pins that the typed-`Color` dispatcher hasn't
/// unintentionally widened the sRGB → CMYK transform onto sRGB-intent
/// renders. Mirror of Issue 97's analogous `rg` test for the rect path.
/// Issue 379 — solid border fills, so lowercase `rg` (was `RG` stroke).
#[test]
fn issue98_rgb_border_under_srgb_intent_emits_uppercase_rg() {
    let reg = otisk_color::IccProfileRegistry::default();
    let bytes = build_border_page_with_color(
        &Color::Rgb(Rgb::new(0, 0, 255)),
        BorderStyle::Solid,
        OutputIntent::Srgb,
        Some(&reg),
    );
    assert!(
        contains_bytes(&bytes, b"0 0 1 rg"),
        "issue98: rgb(0,0,255) solid border under sRGB intent must emit `0 0 1 rg` \
         (lowercase fill, Issue 379); content stream:\n{}",
        String::from_utf8_lossy(&bytes),
    );
}

// ---------------------------------------------------------------------------
// Issue 131 — CJK upright punctuation in vertical writing modes
// ---------------------------------------------------------------------------
//
// These tests pin the per-glyph counter-rotation envelope the PDF
// emit pass installs around individual upright CJK punctuation
// glyphs (`「`, `」`, `、`, `。`, …) when the parent writing-mode
// rotates the stream. Two regression guards ensure the path stays
// **inactive** for (a) `horizontal-tb` documents and (b) regular non-
// punctuation glyphs in vertical-rl — both critical for the byte-
// identical WASM-parity baseline.

/// Build a one-glyph page where the source codepoint is `cp`. Glyph ID
/// is irrelevant for the counter-rotation envelope assertion (the
/// upright-test is keyed on `GlyphFragment::codepoint`, not the GID).
fn glyph_page_with_codepoint(cp: u32) -> Page {
    let mut page = Page::default();
    page.fragments.push(Fragment::Glyph(PlacedGlyph {
        x: 100.0,
        y: 200.0,
        glyph: GlyphFragment {
            x: 100.0,
            glyph_id: 0,
            advance: 12.0,
            font_handle: FontHandle::BUNDLED,
            color: Color::Rgb(black()),
            font_size_pt: 16.0,
            codepoint: Some(cp),
            additional_codepoints: Vec::new(),
            page_counter: None,
            target_counter: None,
            link_box: None,
            baseline_shift_pt: 0.0,
            y_offset_pt: 0.0,
            text_decoration: otisk_style::computed::style::TextDecorationLine::None,
            text_decoration_color: None,
            text_decoration_style: otisk_style::css::property::TextDecorationStyleValue::Solid,
            text_decoration_thickness: None,
            text_underline_offset: None,
            is_break_hyphen: false,
            is_word_space: false,
            gpos_x_offset_pt: 0.0,
            gpos_y_offset_pt: 0.0,
            leader: None,
        },
        overprint_fill: None,
    }));
    page
}

/// Drive the parent-writing-mode-aware content-stream builder for one
/// page. Internal test seam — production renders go through the
/// `_subtrees_wm` variant, but for a one-fragment page the two are
/// equivalent (subtrees-empty fast path).
fn build_for_writing_mode(page: &Page, parent_writing_mode: WritingModeValue) -> Vec<u8> {
    let fonts = [default_font_arc()];
    let remappers = remappers_for(page, &fonts);
    let refs: Vec<&GlyphRemapper> = remappers.iter().collect();
    crate::pdf::content::build_content_stream(
        page,
        &fonts,
        &refs,
        &ContentStreamOptions {
            page_writing_mode: parent_writing_mode,
            ..ContentStreamOptions::default()
        },
    )
    .bytes
}

/// Issue 131 — acceptance #1. A glyph whose codepoint is in the
/// upright-punctuation set, emitted under `parent_writing_mode =
/// VerticalRl`, must be wrapped in a `q 0 1 -1 0 <gx> <gy> cm ... Q`
/// counter-rotation envelope. The CTM uses the glyph's pre-rotation
/// PDF pen position so the visual landing point matches the rotated-
/// run path.
#[test]
fn issue_131_vertical_rl_upright_glyphs_emit_counter_rotation() {
    // U+300C 「 LEFT CORNER BRACKET — load-bearing acceptance glyph.
    let page = glyph_page_with_codepoint(0x300C);
    let bytes = build_for_writing_mode(&page, WritingModeValue::VerticalRl);
    let stream = String::from_utf8_lossy(&bytes);
    assert!(
        has_op(&bytes, "cm"),
        "issue 131: vertical-rl upright glyph must emit a `cm` operator \
         (the counter-rotation CTM); stream:\n{stream}"
    );
    // The counter CTM operator prefix — exact rotation components.
    assert!(
        contains_bytes(&bytes, b"0 1 -1 0 "),
        "issue 131: vertical-rl upright glyph must emit the counter-\
         rotation CTM `0 1 -1 0 <gx> <gy> cm` (inverse of vertical-rl's \
         90° CW parent envelope); stream:\n{stream}"
    );
    // Wrapped in `q ... Q` for graphics-state isolation.
    assert!(
        has_op(&bytes, "q") && has_op(&bytes, "Q"),
        "issue 131: counter-rotation must be wrapped in a `q ... Q` pair; \
         stream:\n{stream}"
    );
}

/// Issue 131 — acceptance #2. The same glyph, emitted under
/// `parent_writing_mode = HorizontalTb`, must NOT trigger the
/// counter-rotation path. The byte output is identical to the pre-
/// Issue-131 emit (the 52-fixture WASM-parity baseline keys off this
/// invariant — none of the existing fixtures use CJK upright
/// punctuation, so the codepoint-set hit on its own is harmless; the
/// invariant we pin here is that the **emit path** doesn't fire for
/// horizontal documents regardless).
#[test]
fn issue_131_horizontal_tb_upright_punctuation_unchanged() {
    let page = glyph_page_with_codepoint(0x300C); // 「
    let bytes = build_for_writing_mode(&page, WritingModeValue::HorizontalTb);
    let stream = String::from_utf8_lossy(&bytes);
    assert!(
        !contains_bytes(&bytes, b"0 1 -1 0 "),
        "issue 131: horizontal-tb mode must not emit the upright \
         counter-rotation CTM `0 1 -1 0 …`; stream:\n{stream}"
    );
    assert!(
        !contains_bytes(&bytes, b"0 -1 1 0 "),
        "issue 131: horizontal-tb mode must not emit the vertical-lr \
         counter-rotation CTM `0 -1 1 0 …`; stream:\n{stream}"
    );
    // Sanity — the glyph itself paints. (`BT ... Tj ... ET`.)
    assert!(
        has_op(&bytes, "Tj"),
        "issue 131: horizontal-tb mode must still paint the glyph; \
         stream:\n{stream}"
    );
}

/// Issue 131 — acceptance #3. A regular (non-upright) codepoint in
/// `vertical-rl` mode must NOT trigger the counter-rotation envelope.
/// Pins that the upright-test predicate is tight; widening it would
/// break the 52-fixture WASM-parity SHA-256 baseline (since the
/// nested-vertical-table fixture's rotated cells would otherwise pick
/// up extraneous `q ... cm ... Q` triples around every glyph).
#[test]
fn issue_131_vertical_rl_non_punct_glyph_unchanged() {
    // U+0041 `A` — regular Latin letter, not in the upright set.
    let page = glyph_page_with_codepoint(0x0041);
    let bytes = build_for_writing_mode(&page, WritingModeValue::VerticalRl);
    let stream = String::from_utf8_lossy(&bytes);
    assert!(
        !contains_bytes(&bytes, b"0 1 -1 0 "),
        "issue 131: vertical-rl mode + non-upright glyph must NOT emit \
         the counter-rotation CTM; stream:\n{stream}"
    );
    // The glyph still paints — `BT ... Tj ... ET`.
    assert!(
        has_op(&bytes, "Tj"),
        "issue 131: non-upright glyph in vertical-rl must still paint \
         (no envelope, no skip); stream:\n{stream}"
    );
}

/// Issue 131 — acceptance #4. A vertical-lr document with an upright
/// punctuation glyph emits the **mirror** counter-rotation CTM
/// (`0 -1 1 0`), inverting the page envelope's 90° CCW rotation.
/// Confirms the `_lr` arm of the dispatcher is wired up symmetrically
/// to the `_rl` arm exercised by the corner-bracket test above.
#[test]
fn issue_131_vertical_lr_upright_glyph_emits_mirror_counter_rotation() {
    // U+3002 。 IDEOGRAPHIC FULL STOP — exercises a different upright
    // codepoint to broaden coverage.
    let page = glyph_page_with_codepoint(0x3002);
    let bytes = build_for_writing_mode(&page, WritingModeValue::VerticalLr);
    let stream = String::from_utf8_lossy(&bytes);
    assert!(
        contains_bytes(&bytes, b"0 -1 1 0 "),
        "issue 131: vertical-lr upright glyph must emit the mirror \
         counter-rotation CTM `0 -1 1 0 …`; stream:\n{stream}"
    );
    assert!(
        !contains_bytes(&bytes, b"0 1 -1 0 "),
        "issue 131: vertical-lr must NOT emit the vertical-rl \
         counter-rotation CTM; stream:\n{stream}"
    );
}

/// Issue 131 — acceptance #5. A multi-glyph run mixing upright +
/// rotating codepoints under `vertical-rl` must emit the counter-
/// rotation ONLY around the upright glyph, with the surrounding
/// regular-rotation path producing exactly one ordinary `BT ... ET`
/// per non-upright span. Pins that the run-splitting code re-opens a
/// fresh text object correctly.
#[test]
fn issue_131_vertical_rl_mixed_run_only_wraps_upright_glyphs() {
    let mut page = Page::default();
    // Regular `A` — rotates with body.
    page.fragments.push(Fragment::Glyph(PlacedGlyph {
        x: 50.0,
        y: 100.0,
        glyph: GlyphFragment {
            x: 50.0,
            glyph_id: 0,
            advance: 8.0,
            font_handle: FontHandle::BUNDLED,
            color: Color::Rgb(black()),
            font_size_pt: 16.0,
            codepoint: Some(b'A' as u32),
            additional_codepoints: Vec::new(),
            page_counter: None,
            target_counter: None,
            link_box: None,
            baseline_shift_pt: 0.0,
            y_offset_pt: 0.0,
            text_decoration: otisk_style::computed::style::TextDecorationLine::None,
            text_decoration_color: None,
            text_decoration_style: otisk_style::css::property::TextDecorationStyleValue::Solid,
            text_decoration_thickness: None,
            text_underline_offset: None,
            is_break_hyphen: false,
            is_word_space: false,
            gpos_x_offset_pt: 0.0,
            gpos_y_offset_pt: 0.0,
            leader: None,
        },
        overprint_fill: None,
    }));
    // 「 — upright in vertical, must be counter-rotated.
    page.fragments.push(Fragment::Glyph(PlacedGlyph {
        x: 58.0,
        y: 100.0,
        glyph: GlyphFragment {
            x: 58.0,
            glyph_id: 0,
            advance: 16.0,
            font_handle: FontHandle::BUNDLED,
            color: Color::Rgb(black()),
            font_size_pt: 16.0,
            codepoint: Some(0x300C),
            additional_codepoints: Vec::new(),
            page_counter: None,
            target_counter: None,
            link_box: None,
            baseline_shift_pt: 0.0,
            y_offset_pt: 0.0,
            text_decoration: otisk_style::computed::style::TextDecorationLine::None,
            text_decoration_color: None,
            text_decoration_style: otisk_style::css::property::TextDecorationStyleValue::Solid,
            text_decoration_thickness: None,
            text_underline_offset: None,
            is_break_hyphen: false,
            is_word_space: false,
            gpos_x_offset_pt: 0.0,
            gpos_y_offset_pt: 0.0,
            leader: None,
        },
        overprint_fill: None,
    }));
    // Regular `B` — rotates with body again.
    page.fragments.push(Fragment::Glyph(PlacedGlyph {
        x: 74.0,
        y: 100.0,
        glyph: GlyphFragment {
            x: 74.0,
            glyph_id: 0,
            advance: 8.0,
            font_handle: FontHandle::BUNDLED,
            color: Color::Rgb(black()),
            font_size_pt: 16.0,
            codepoint: Some(b'B' as u32),
            additional_codepoints: Vec::new(),
            page_counter: None,
            target_counter: None,
            link_box: None,
            baseline_shift_pt: 0.0,
            y_offset_pt: 0.0,
            text_decoration: otisk_style::computed::style::TextDecorationLine::None,
            text_decoration_color: None,
            text_decoration_style: otisk_style::css::property::TextDecorationStyleValue::Solid,
            text_decoration_thickness: None,
            text_underline_offset: None,
            is_break_hyphen: false,
            is_word_space: false,
            gpos_x_offset_pt: 0.0,
            gpos_y_offset_pt: 0.0,
            leader: None,
        },
        overprint_fill: None,
    }));
    let bytes = build_for_writing_mode(&page, WritingModeValue::VerticalRl);
    let stream = String::from_utf8_lossy(&bytes);
    // Exactly one counter-rotation envelope — exactly one `cm` line
    // matching the vertical-rl signature.
    let cm_lines: Vec<&str> = stream
        .lines()
        .filter(|line| line.trim_end().ends_with(" cm") && line.contains("0 1 -1 0 "))
        .collect();
    assert_eq!(
        cm_lines.len(),
        1,
        "issue 131: mixed run must emit exactly ONE counter-rotation \
         envelope (around `「` only); found {} on stream:\n{stream}",
        cm_lines.len()
    );
    // The mixed run is broken into multiple text objects — the
    // surrounding non-upright glyphs land in regular BT/ET blocks
    // (one before `「`, one after).
    assert!(
        op_count(&bytes, "BT") >= 2,
        "issue 131: mixed run must use ≥2 BT openings (surrounding the \
         counter-rotated singleton); BT count {} on stream:\n{stream}",
        op_count(&bytes, "BT")
    );
}

// ---------------------------------------------------------------------------
// Issue 330 — synthesized break hyphens carry an /ActualText soft-hyphen span
// ---------------------------------------------------------------------------

/// Build a hyphen glyph fragment (`-`, U+002D) with an explicit
/// `is_break_hyphen` flag. Shared by the Issue 330 wrap / no-wrap pair
/// so the ONLY difference between the positive and the control case is
/// the flag itself.
fn make_hyphen_glyph(x: f32, y: f32, is_break_hyphen: bool) -> Fragment {
    Fragment::Glyph(PlacedGlyph {
        x,
        y,
        glyph: GlyphFragment {
            x,
            glyph_id: 0,
            advance: 4.0,
            font_handle: FontHandle::BUNDLED,
            color: Color::Rgb(black()),
            font_size_pt: 12.0,
            codepoint: Some(u32::from(b'-')),
            additional_codepoints: Vec::new(),
            page_counter: None,
            target_counter: None,
            link_box: None,
            baseline_shift_pt: 0.0,
            y_offset_pt: 0.0,
            text_decoration: otisk_style::computed::style::TextDecorationLine::None,
            text_decoration_color: None,
            text_decoration_style: otisk_style::css::property::TextDecorationStyleValue::Solid,
            text_decoration_thickness: None,
            text_underline_offset: None,
            is_break_hyphen,
            is_word_space: false,
            gpos_x_offset_pt: 0.0,
            gpos_y_offset_pt: 0.0,
            leader: None,
        },
        overprint_fill: None,
    })
}

/// Byte offset of the first occurrence of `needle` in `haystack`.
fn offset_of(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Issue 330 acceptance — a glyph tagged `is_break_hyphen` is wrapped in
/// exactly one `/Span << /ActualText <FEFF00AD> >> BDC … EMC` marked-
/// content span; the span encloses exactly that glyph's `Tj` (the
/// surrounding run glyphs stay outside); and the BT/ET nesting stays
/// balanced.
#[test]
fn issue_330_break_hyphen_emits_actualtext_soft_hyphen_span() {
    let fonts = vec![default_font_arc()];
    let mut page = empty_page();
    // Run shape mirrors a real hyphenated line end: word glyphs, then
    // the synthesized break hyphen as the line's last glyph.
    page.fragments.push(make_glyph(
        10.0,
        20.0,
        FontHandle::BUNDLED,
        black(),
        12.0,
        5,
    ));
    page.fragments.push(make_glyph(
        16.0,
        20.0,
        FontHandle::BUNDLED,
        black(),
        12.0,
        6,
    ));
    page.fragments.push(make_hyphen_glyph(22.0, 20.0, true));
    let bytes = build_for(&page, &fonts);
    let stream = String::from_utf8_lossy(&bytes);

    // Exactly one BDC / EMC pair for exactly one break hyphen.
    assert_eq!(
        op_count(&bytes, "BDC"),
        1,
        "issue 330: exactly ONE BDC per break hyphen; stream:\n{stream}"
    );
    assert_eq!(
        op_count(&bytes, "EMC"),
        1,
        "issue 330: exactly ONE EMC per break hyphen; stream:\n{stream}"
    );
    // The span is a /Span with /ActualText = UTF-16BE soft hyphen
    // (deterministic hex string <FEFF00AD>).
    assert!(
        contains_bytes(&bytes, b"/Span"),
        "issue 330: marked-content tag must be /Span; stream:\n{stream}"
    );
    assert!(
        contains_bytes(&bytes, b"/ActualText <FEFF00AD>"),
        "issue 330: /ActualText must carry the UTF-16BE soft hyphen \
         <FEFF00AD>; stream:\n{stream}"
    );
    // Ordering: BDC strictly before the LAST Tj (the hyphen is the
    // final glyph in the run) and EMC strictly after it.
    let bdc_off = offset_of(&bytes, b"BDC").expect("BDC present");
    let emc_off = offset_of(&bytes, b"EMC").expect("EMC present");
    let last_tj_off = {
        let mut last = None;
        let mut i = 0;
        while let Some(rel) = offset_of(&bytes[i..], b" Tj") {
            last = Some(i + rel);
            i += rel + 1;
        }
        last.expect("at least one Tj")
    };
    assert!(
        bdc_off < last_tj_off && last_tj_off < emc_off,
        "issue 330: the BDC…EMC span must enclose the hyphen's Tj \
         (BDC@{bdc_off} Tj@{last_tj_off} EMC@{emc_off}); stream:\n{stream}"
    );
    // The wrap is minimal — the two word glyphs' Tjs sit BEFORE the BDC.
    let first_tj_off = offset_of(&bytes, b" Tj").expect("at least one Tj");
    assert!(
        first_tj_off < bdc_off,
        "issue 330: non-hyphen glyphs must stay OUTSIDE the span \
         (first Tj@{first_tj_off}, BDC@{bdc_off}); stream:\n{stream}"
    );
    // BT/ET balance is untouched by the wrap.
    assert_eq!(
        op_count(&bytes, "BT"),
        op_count(&bytes, "ET"),
        "issue 330: BT/ET must stay balanced around the marked-content \
         span; stream:\n{stream}"
    );
}

/// Issue 330 control — an author-typed hyphen (same `-` codepoint, same
/// GID, `is_break_hyphen == false`) is NOT wrapped: no marked-content
/// operators, no /ActualText. This also pins the WASM-parity guarantee
/// that non-hyphenating renders emit byte-identical streams to the
/// pre-Issue-330 baseline (no new operators on the default path).
#[test]
fn issue_330_author_hyphen_is_not_wrapped() {
    let fonts = vec![default_font_arc()];
    let mut page = empty_page();
    page.fragments.push(make_glyph(
        10.0,
        20.0,
        FontHandle::BUNDLED,
        black(),
        12.0,
        5,
    ));
    page.fragments.push(make_hyphen_glyph(16.0, 20.0, false));
    page.fragments.push(make_glyph(
        20.0,
        20.0,
        FontHandle::BUNDLED,
        black(),
        12.0,
        6,
    ));
    let bytes = build_for(&page, &fonts);
    let stream = String::from_utf8_lossy(&bytes);
    assert_eq!(
        op_count(&bytes, "BDC"),
        0,
        "issue 330 control: author-typed hyphen must NOT open a \
         marked-content span; stream:\n{stream}"
    );
    assert_eq!(
        op_count(&bytes, "EMC"),
        0,
        "issue 330 control: author-typed hyphen must NOT close a \
         marked-content span; stream:\n{stream}"
    );
    assert!(
        !contains_bytes(&bytes, b"/ActualText"),
        "issue 330 control: no /ActualText for author-typed hyphens; \
         stream:\n{stream}"
    );
}

/// Issue 330 — two break hyphens (two hyphenated line ends on one page)
/// produce two independent spans: per-hyphen wrap, not per-run.
#[test]
fn issue_330_two_break_hyphens_emit_two_spans() {
    let fonts = vec![default_font_arc()];
    let mut page = empty_page();
    page.fragments.push(make_glyph(
        10.0,
        20.0,
        FontHandle::BUNDLED,
        black(),
        12.0,
        5,
    ));
    page.fragments.push(make_hyphen_glyph(16.0, 20.0, true));
    page.fragments.push(make_glyph(
        10.0,
        40.0,
        FontHandle::BUNDLED,
        black(),
        12.0,
        6,
    ));
    page.fragments.push(make_hyphen_glyph(16.0, 40.0, true));
    let bytes = build_for(&page, &fonts);
    let stream = String::from_utf8_lossy(&bytes);
    assert_eq!(
        op_count(&bytes, "BDC"),
        2,
        "issue 330: two break hyphens → two BDC; stream:\n{stream}"
    );
    assert_eq!(
        op_count(&bytes, "EMC"),
        2,
        "issue 330: two break hyphens → two EMC; stream:\n{stream}"
    );
}

// ---------------------------------------------------------------------------
// Issue 332 — partial-edge rounded borders (box-decoration-break: slice)
// ---------------------------------------------------------------------------

/// Helper: a 3pt solid edge.
fn issue_332_edge(width: f32, style: BorderStyle) -> BorderEdge {
    BorderEdge {
        width,
        style,
        color: black_c(),
    }
}

/// Issue 332 — a rounded border fragment whose bottom edge is
/// suppressed (the page assembler's interior-break slice shape) must
/// stroke an OPEN path covering only the visible perimeter run:
/// left rail → top-left arc → top edge → top-right arc → right rail.
/// Exactly two cubic arcs (the surviving top corners), no `h` close —
/// the closed-path tracer would have stroked the suppressed bottom
/// edge straight across the page seam.
#[test]
fn issue_332_sliced_rounded_border_strokes_open_path() {
    let mut page = empty_page();
    page.fragments.push(Fragment::Border(BorderFragment {
        x: 20.0,
        y: 20.0,
        w: 80.0,
        h: 30.0,
        edges: BorderEdges {
            top: issue_332_edge(3.0, BorderStyle::Solid),
            right: issue_332_edge(3.0, BorderStyle::Solid),
            // Interior-break suppression: width 0 + style None.
            bottom: issue_332_edge(0.0, BorderStyle::None),
            left: issue_332_edge(3.0, BorderStyle::Solid),
        },
        radii: BorderRadii {
            top_left: CornerRadius::circular(8.0),
            top_right: CornerRadius::circular(8.0),
            bottom_right: CornerRadius::default(),
            bottom_left: CornerRadius::default(),
        },
        overprint_stroke: None,
    }));
    let fonts = [default_font_arc()];
    let bytes = build_for(&page, &fonts);
    let stream = String::from_utf8_lossy(&bytes);

    // Two surviving rounded corners ⇒ exactly two cubic ops.
    assert_eq!(
        op_count(&bytes, "c"),
        2,
        "expected 2 cubic arcs (top-left + top-right); stream:\n{stream}"
    );
    // One contiguous visible run ⇒ one subpath ⇒ one moveto.
    assert_eq!(
        op_count(&bytes, "m"),
        1,
        "expected a single open subpath; stream:\n{stream}"
    );
    // One stroke for the whole open path.
    assert_eq!(op_count(&bytes, "S"), 1, "stream:\n{stream}");
    // The path must NOT close — `h` would stroke the suppressed
    // bottom edge across the page seam.
    assert_eq!(
        op_count(&bytes, "h"),
        0,
        "sliced border path must stay open; stream:\n{stream}"
    );
}

/// Issue 332 — the continuation-fragment shape (top edge suppressed,
/// bottom corners rounded) is the mirror image: right rail → bottom-
/// right arc → bottom edge → bottom-left arc → left rail, still open.
#[test]
fn issue_332_continuation_rounded_border_strokes_open_path() {
    let mut page = empty_page();
    page.fragments.push(Fragment::Border(BorderFragment {
        x: 20.0,
        y: 20.0,
        w: 80.0,
        h: 30.0,
        edges: BorderEdges {
            top: issue_332_edge(0.0, BorderStyle::None),
            right: issue_332_edge(3.0, BorderStyle::Solid),
            bottom: issue_332_edge(3.0, BorderStyle::Solid),
            left: issue_332_edge(3.0, BorderStyle::Solid),
        },
        radii: BorderRadii {
            top_left: CornerRadius::default(),
            top_right: CornerRadius::default(),
            bottom_right: CornerRadius::circular(8.0),
            bottom_left: CornerRadius::circular(8.0),
        },
        overprint_stroke: None,
    }));
    let fonts = [default_font_arc()];
    let bytes = build_for(&page, &fonts);
    let stream = String::from_utf8_lossy(&bytes);

    assert_eq!(op_count(&bytes, "c"), 2, "stream:\n{stream}");
    assert_eq!(op_count(&bytes, "m"), 1, "stream:\n{stream}");
    assert_eq!(op_count(&bytes, "S"), 1, "stream:\n{stream}");
    assert_eq!(op_count(&bytes, "h"), 0, "stream:\n{stream}");
}

/// Issue 332 control — an all-edges-visible rounded border keeps the
/// pre-332 closed-path trace byte shape (4 arcs, closed path), so the
/// byte-identical baseline for every existing rounded-border fixture
/// holds.
#[test]
fn issue_332_full_rounded_border_still_closes() {
    let mut page = empty_page();
    page.fragments.push(Fragment::Border(BorderFragment {
        x: 20.0,
        y: 20.0,
        w: 80.0,
        h: 30.0,
        edges: BorderEdges {
            top: issue_332_edge(3.0, BorderStyle::Solid),
            right: issue_332_edge(3.0, BorderStyle::Solid),
            bottom: issue_332_edge(3.0, BorderStyle::Solid),
            left: issue_332_edge(3.0, BorderStyle::Solid),
        },
        radii: BorderRadii {
            top_left: CornerRadius::circular(8.0),
            top_right: CornerRadius::circular(8.0),
            bottom_right: CornerRadius::circular(8.0),
            bottom_left: CornerRadius::circular(8.0),
        },
        overprint_stroke: None,
    }));
    let fonts = [default_font_arc()];
    let bytes = build_for(&page, &fonts);
    let stream = String::from_utf8_lossy(&bytes);

    assert_eq!(op_count(&bytes, "c"), 4, "stream:\n{stream}");
    assert_eq!(op_count(&bytes, "h"), 1, "stream:\n{stream}");
    assert_eq!(op_count(&bytes, "S"), 1, "stream:\n{stream}");
}

/// Issue 332 — middle-fragment shape: rails only (top + bottom both
/// suppressed, square corners). Routed through the STRAIGHT-edge path
/// (radii all zero), which skips invisible edges. Issue 379 — the two
/// solid rails are now FILLED trapezoids (each degenerates to a
/// rectangle since the suppressed top/bottom leave those sides flush),
/// so the stream has two `f` fills and no strokes.
#[test]
fn issue_332_rails_only_border_emits_two_segments() {
    let mut page = empty_page();
    page.fragments.push(Fragment::Border(BorderFragment {
        x: 20.0,
        y: 20.0,
        w: 80.0,
        h: 30.0,
        edges: BorderEdges {
            top: issue_332_edge(0.0, BorderStyle::None),
            right: issue_332_edge(3.0, BorderStyle::Solid),
            bottom: issue_332_edge(0.0, BorderStyle::None),
            left: issue_332_edge(3.0, BorderStyle::Solid),
        },
        radii: BorderRadii::default(),
        overprint_stroke: None,
    }));
    let fonts = [default_font_arc()];
    let bytes = build_for(&page, &fonts);
    let stream = String::from_utf8_lossy(&bytes);

    assert_eq!(
        op_count(&bytes, "f"),
        2,
        "two rails → two filled trapezoids (Issue 379); stream:\n{stream}"
    );
    assert_eq!(
        op_count(&bytes, "S"),
        0,
        "rails fill, not stroke (Issue 379); stream:\n{stream}"
    );
    assert_eq!(op_count(&bytes, "c"), 0, "stream:\n{stream}");
}

// ---------------------------------------------------------------------------
// Issue 362 — GPOS x/y placement offsets apply at emit (paint-time
// deltas: `Tm` tx gains `gpos_x_offset_pt`, ty gains
// `gpos_y_offset_pt`; the pen position `g.x` is untouched).
// ---------------------------------------------------------------------------

/// A glyph carrying GPOS placement offsets must paint at
/// `(x + gpos_x, baseline_pdf_y + gpos_y)` — the offsets never moved
/// the pen, so they surface ONLY in the `Tm` operands.
#[test]
fn issue_362_gpos_offsets_shift_tm_operands() {
    let mut page = empty_page();
    let mut frag = make_glyph(50.0, 100.0, FontHandle(0), black(), 12.0, 0x0048);
    if let Fragment::Glyph(pg) = &mut frag {
        pg.glyph.gpos_x_offset_pt = 2.5;
        pg.glyph.gpos_y_offset_pt = 4.0;
    }
    page.fragments.push(frag);
    let fonts = [default_font_arc()];

    let face = &fonts[0].face;
    let upem = f32::from(face.units_per_em());
    let ascent_pt = f32::from(face.ascender()) * 12.0 / upem;
    let expected_tx = 50.0 + 2.5;
    let expected_ty = 841.8898 - (100.0 + ascent_pt) + 4.0;

    let bytes = build_for(&page, &fonts);
    let text = String::from_utf8_lossy(&bytes);

    let expected_tm = format!(
        "1 0 0 1 {} {} Tm",
        format_number(expected_tx),
        format_number(expected_ty)
    );
    assert!(
        text.contains(&expected_tm),
        "expected `{expected_tm}` (pen x + gpos_x, baseline pdf y + gpos_y) \
         in stream:\n{text}"
    );
}

/// Control — a glyph with zero GPOS offsets emits a byte-identical
/// stream to the pre-Issue-362 path (the WASM-parity baseline keys
/// off the `0.0` defaults).
#[test]
fn issue_362_zero_gpos_offsets_keep_tm_unchanged() {
    let mut page = empty_page();
    page.fragments.push(make_glyph(
        50.0,
        100.0,
        FontHandle(0),
        black(),
        12.0,
        0x0048,
    ));
    let fonts = [default_font_arc()];

    let face = &fonts[0].face;
    let upem = f32::from(face.units_per_em());
    let ascent_pt = f32::from(face.ascender()) * 12.0 / upem;
    let expected_ty = 841.8898 - (100.0 + ascent_pt);

    let bytes = build_for(&page, &fonts);
    let text = String::from_utf8_lossy(&bytes);
    let expected_tm = format!(
        "1 0 0 1 {} {} Tm",
        format_number(50.0),
        format_number(expected_ty)
    );
    assert!(
        text.contains(&expected_tm),
        "zero offsets must leave the Tm at the pen position; stream:\n{text}"
    );
}

/// Issue 367 — pin the eight `image-orientation` / EXIF placement
/// matrices `orientation_unit_cm` produces. These are the dihedral
/// symmetries of the unit square; the EXIF default reproduces the
/// canonical TIFF Orientation 1–8 matrices (verified against a
/// corner-mapping derivation). All entries are integral so the
/// placement is byte-exact (deterministic native↔WASM).
#[test]
fn issue_367_orientation_unit_cm_matrices() {
    use otisk_page::fragment::ImagePlacementOrientation;
    let cm = |qt, flip| {
        super::orientation_unit_cm(ImagePlacementOrientation {
            quarter_turns: qt,
            flip_horizontal: flip,
        })
    };
    // (quarter_turns, flip) -> expected [a b c d e f]; keyed by the
    // EXIF orientation each combo corresponds to (see from_exif).
    // EXIF 1: identity
    assert_eq!(cm(0, false), [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
    // EXIF 2: mirror-H
    assert_eq!(cm(0, true), [-1.0, 0.0, 0.0, 1.0, 1.0, 0.0]);
    // EXIF 3: 180°
    assert_eq!(cm(2, false), [-1.0, 0.0, 0.0, -1.0, 1.0, 1.0]);
    // EXIF 4: mirror-H + 180°
    assert_eq!(cm(2, true), [1.0, 0.0, 0.0, -1.0, 0.0, 1.0]);
    // EXIF 5: transpose (90° CW + mirror-H)
    assert_eq!(cm(1, true), [0.0, -1.0, -1.0, 0.0, 1.0, 1.0]);
    // EXIF 6: 90° CW
    assert_eq!(cm(1, false), [0.0, -1.0, 1.0, 0.0, 0.0, 1.0]);
    // EXIF 7: transverse (270° CW + mirror-H)
    assert_eq!(cm(3, true), [0.0, 1.0, 1.0, 0.0, 0.0, 0.0]);
    // EXIF 8: 270° CW
    assert_eq!(cm(3, false), [0.0, 1.0, -1.0, 0.0, 1.0, 0.0]);
}

/// Issue 367 — an EXIF orientation-6 `Fragment::Image` emits the 90°
/// placement `cm` in the content stream; the `image-orientation: none`
/// override (resolved to identity at assembly) emits the plain scale.
#[test]
fn issue_367_image_fragment_emits_orientation_cm() {
    use otisk_box_tree::tree::ImageId;
    use otisk_page::fragment::ImageFragment;
    use otisk_page::fragment::ImagePlacementOrientation;

    let oriented = ImageFragment {
        x: 10.0,
        y: 20.0,
        w: 30.0,
        h: 40.0,
        clip_box: None,
        image_idx: ImageId(0),
        orientation: ImagePlacementOrientation::from_exif(6),
    };
    let mut content = pdf_writer::Content::new();
    super::emit_image(&mut content, &oriented, 800.0);
    let bytes = content.finish();
    let text = String::from_utf8_lossy(&bytes);
    // pdf_y = 800 - 20 - 40 = 740. cm6 general =
    // [0, -h, w, 0, x, pdf_y + h] = [0 -40 30 0 10 780].
    let expected = format!(
        "{} {} {} {} {} {} cm",
        format_number(0.0),
        format_number(-40.0),
        format_number(30.0),
        format_number(0.0),
        format_number(10.0),
        format_number(780.0)
    );
    assert!(
        text.contains(&expected),
        "orientation-6 cm missing; stream:\n{text}"
    );

    // `image-orientation: none` resolves to identity → plain scale cm.
    let none = ImageFragment {
        orientation: ImagePlacementOrientation::default(),
        ..oriented
    };
    let mut content = pdf_writer::Content::new();
    super::emit_image(&mut content, &none, 800.0);
    let bytes = content.finish();
    let text = String::from_utf8_lossy(&bytes);
    let expected_identity = format!(
        "{} {} {} {} {} {} cm",
        format_number(30.0),
        format_number(0.0),
        format_number(0.0),
        format_number(40.0),
        format_number(10.0),
        format_number(740.0)
    );
    assert!(
        text.contains(&expected_identity),
        "identity (none) cm missing; stream:\n{text}"
    );
}

// ---------------------------------------------------------------------------
// Issue 380 — multi-line decorated span: per-baseline decoration strokes.
//
// A decorated `<span>` that wraps over several lines arrives at the PDF
// emit pass as a SINGLE glyph run (the run-grouper deliberately does not
// break on baseline change). Before Issue 380 the emit pass painted one
// stroke for the whole run at line 1's baseline, stretched from the
// first glyph's x to the LAST line's end-x — every wrapped line below
// the first lost its decoration and line 1's stroke ran off into the
// gutter. The fix splits the run into per-baseline sub-runs at emit time
// so every line carries its decoration at its own baseline and x-extent.
//
// These tests drive `build_content_stream`
// directly and assert on the emitted `m`/`l`/`S` path operators. A page
// with only glyph fragments emits stroke (`S`) ops solely from
// decorations, so `op_count(.., "S")` is an exact decoration-stroke
// count.
// ---------------------------------------------------------------------------

/// One decorated glyph at engine `(x, y)`, size 12pt, with the given
/// decoration line. All other decoration sub-fields take their initial
/// values so the run-grouper keeps the whole span in one run.
fn decorated_glyph(
    x: f32,
    y: f32,
    line: otisk_style::computed::style::TextDecorationLine,
) -> Fragment {
    let size = 12.0_f32;
    Fragment::Glyph(PlacedGlyph {
        x,
        y,
        glyph: GlyphFragment {
            x,
            glyph_id: 0,
            advance: 6.0,
            font_handle: FontHandle::BUNDLED,
            color: Color::Rgb(black()),
            font_size_pt: size,
            codepoint: Some(b'A' as u32),
            additional_codepoints: Vec::new(),
            page_counter: None,
            target_counter: None,
            link_box: None,
            baseline_shift_pt: 0.0,
            y_offset_pt: 0.0,
            text_decoration: line,
            text_decoration_color: None,
            text_decoration_style: otisk_style::css::property::TextDecorationStyleValue::Solid,
            text_decoration_thickness: None,
            text_underline_offset: None,
            is_break_hyphen: false,
            is_word_space: false,
            gpos_x_offset_pt: 0.0,
            gpos_y_offset_pt: 0.0,
            leader: None,
        },
        overprint_fill: None,
    })
}

/// Build a page whose only fragments are the supplied glyphs.
fn page_with_glyphs(glyphs: Vec<Fragment>) -> Page {
    Page {
        fragments: glyphs,
        ..Page::default()
    }
}

/// Drive the content-stream builder for a glyph-only page.
fn build_glyph_page(page: &Page) -> Vec<u8> {
    let fonts = [default_font_arc()];
    let remappers = remappers_for(page, &fonts);
    let refs: Vec<&GlyphRemapper> = remappers.iter().collect();
    build_content_stream(page, &fonts, &refs, &ContentStreamOptions::default()).bytes
}

/// Expected stroke y for an underline at engine baseline-top `y`,
/// computed the same way the emitter does (Issue 380 keeps the
/// per-line math identical to the single-line path).
fn expected_underline_pdf_y(page: &Page, y: f32) -> f32 {
    let fonts = [default_font_arc()];
    let ascent = super::font_ascent_pt(&fonts, 0, 12.0);
    let baseline = super::glyph_baseline_pdf_y(y, ascent, page.size.height());
    baseline - 12.0 * 0.1
}

/// Collect every `x y m` (move-to) operand pair in the stream, in order.
fn move_to_points(bytes: &[u8]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in bytes.split(|b| *b == b'\n') {
        let trimmed = String::from_utf8_lossy(line);
        let trimmed = trimmed.trim();
        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        if parts.len() == 3 && parts[2] == "m" {
            out.push((parts[0].to_string(), parts[1].to_string()));
        }
    }
    out
}

/// Collect every `x y l` (line-to) operand pair in the stream, in order.
fn line_to_points(bytes: &[u8]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in bytes.split(|b| *b == b'\n') {
        let trimmed = String::from_utf8_lossy(line);
        let trimmed = trimmed.trim();
        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        if parts.len() == 3 && parts[2] == "l" {
            out.push((parts[0].to_string(), parts[1].to_string()));
        }
    }
    out
}

/// Acceptance — a 4-line underlined span emits FOUR strokes, each at its
/// own line's baseline−offset, with x-extents pinned to that line's
/// glyphs only. This is the core Issue 380 acceptance: the pre-fix emit
/// produced ONE stroke at line 1's baseline stretched to line 4's end-x.
#[test]
fn issue380_four_line_underline_emits_four_strokes() {
    use otisk_style::computed::style::TextDecorationLine;
    // Four lines, each two glyphs. Line `n` sits at engine y = 100 + 20n;
    // line `n` spans x = [10, 10 + advance*2] = [10, 22] but with a
    // distinct x range per line so we can pin the per-line extent.
    let line_x0 = [10.0_f32, 30.0, 50.0, 70.0];
    let line_y = [100.0_f32, 120.0, 140.0, 160.0];
    let mut glyphs = Vec::new();
    for li in 0..4 {
        let x0 = line_x0[li];
        let y = line_y[li];
        glyphs.push(decorated_glyph(x0, y, TextDecorationLine::Underline));
        glyphs.push(decorated_glyph(x0 + 6.0, y, TextDecorationLine::Underline));
    }
    let page = page_with_glyphs(glyphs);
    let bytes = build_glyph_page(&page);

    // Exactly four decoration strokes (no borders/rects on this page).
    assert_eq!(
        op_count(&bytes, "S"),
        4,
        "4-line underline must emit one stroke per line (4 total); stream:\n{}",
        String::from_utf8_lossy(&bytes)
    );

    let moves = move_to_points(&bytes);
    let lines = line_to_points(&bytes);
    assert_eq!(moves.len(), 4, "expected 4 move-to ops, one per line");
    assert_eq!(lines.len(), 4, "expected 4 line-to ops, one per line");

    for li in 0..4 {
        let x_start = format_number(line_x0[li]);
        // Each line: two glyphs, last at x0 + 6 with advance 6 → end-x = x0 + 12.
        let x_end = format_number(line_x0[li] + 12.0);
        let y = format_number(expected_underline_pdf_y(&page, line_y[li]));
        assert_eq!(
            moves[li],
            (x_start.clone(), y.clone()),
            "line {li} underline must start at its own (x_start, baseline-offset)"
        );
        assert_eq!(
            lines[li],
            (x_end.clone(), y.clone()),
            "line {li} underline must end at its OWN line's end-x (not line 4's)"
        );
    }
}

/// Regression — a single-line underlined run must emit exactly one
/// stroke whose bytes are unchanged from the pre-Issue-380 emit. We pin
/// the stroke's start/end/y against the single-line math directly.
#[test]
fn issue380_single_line_underline_regression_stays_one_stroke() {
    use otisk_style::computed::style::TextDecorationLine;
    let y = 100.0_f32;
    let page = page_with_glyphs(vec![
        decorated_glyph(10.0, y, TextDecorationLine::Underline),
        decorated_glyph(16.0, y, TextDecorationLine::Underline),
        decorated_glyph(22.0, y, TextDecorationLine::Underline),
    ]);
    let bytes = build_glyph_page(&page);
    assert_eq!(
        op_count(&bytes, "S"),
        1,
        "single-line underline must emit exactly one stroke; stream:\n{}",
        String::from_utf8_lossy(&bytes)
    );
    let moves = move_to_points(&bytes);
    let lines = line_to_points(&bytes);
    let expect_y = format_number(expected_underline_pdf_y(&page, y));
    assert_eq!(moves, vec![(format_number(10.0), expect_y.clone())]);
    // Last glyph at x=22, advance 6 → end-x = 28.
    assert_eq!(lines, vec![(format_number(28.0), expect_y)]);
}

/// Acceptance — line-through gets the same per-baseline split: a 3-line
/// struck span emits three strokes, one per line.
#[test]
fn issue380_line_through_splits_per_line() {
    use otisk_style::computed::style::TextDecorationLine;
    let mut glyphs = Vec::new();
    for (li, y) in [100.0_f32, 120.0, 140.0].into_iter().enumerate() {
        let x0 = 10.0 + li as f32 * 5.0;
        glyphs.push(decorated_glyph(x0, y, TextDecorationLine::LineThrough));
        glyphs.push(decorated_glyph(
            x0 + 6.0,
            y,
            TextDecorationLine::LineThrough,
        ));
    }
    let page = page_with_glyphs(glyphs);
    let bytes = build_glyph_page(&page);
    assert_eq!(
        op_count(&bytes, "S"),
        3,
        "3-line line-through must emit three strokes; stream:\n{}",
        String::from_utf8_lossy(&bytes)
    );
    // Each line's strike y differs (distinct baselines) → 3 distinct move-to y's.
    let ys: std::collections::BTreeSet<String> =
        move_to_points(&bytes).into_iter().map(|(_, y)| y).collect();
    assert_eq!(
        ys.len(),
        3,
        "each line-through must sit at its own baseline"
    );
}

/// Acceptance — overline gets the same per-baseline split.
#[test]
fn issue380_overline_splits_per_line() {
    use otisk_style::computed::style::TextDecorationLine;
    let mut glyphs = Vec::new();
    for (li, y) in [100.0_f32, 120.0].into_iter().enumerate() {
        let x0 = 10.0 + li as f32 * 5.0;
        glyphs.push(decorated_glyph(x0, y, TextDecorationLine::Overline));
        glyphs.push(decorated_glyph(x0 + 6.0, y, TextDecorationLine::Overline));
    }
    let page = page_with_glyphs(glyphs);
    let bytes = build_glyph_page(&page);
    assert_eq!(
        op_count(&bytes, "S"),
        2,
        "2-line overline must emit two strokes; stream:\n{}",
        String::from_utf8_lossy(&bytes)
    );
    let ys: std::collections::BTreeSet<String> =
        move_to_points(&bytes).into_iter().map(|(_, y)| y).collect();
    assert_eq!(ys.len(), 2, "each overline must sit at its own baseline");
}

/// Acceptance — a decorated span that crosses a page break gets a stroke
/// on BOTH pages. The PDF emit pass runs per page (each page owns its
/// fragment list), so the wrapped span lands as a one-line run on each
/// page; both must paint their own underline.
#[test]
fn issue380_page_break_decoration_strokes_on_both_pages() {
    use otisk_style::computed::style::TextDecorationLine;
    // Page 1 — last line of the span.
    let page1 = page_with_glyphs(vec![
        decorated_glyph(40.0, 700.0, TextDecorationLine::Underline),
        decorated_glyph(46.0, 700.0, TextDecorationLine::Underline),
    ]);
    // Page 2 — continuation of the same span at the top.
    let page2 = page_with_glyphs(vec![
        decorated_glyph(40.0, 40.0, TextDecorationLine::Underline),
        decorated_glyph(46.0, 40.0, TextDecorationLine::Underline),
    ]);
    let b1 = build_glyph_page(&page1);
    let b2 = build_glyph_page(&page2);
    assert_eq!(
        op_count(&b1, "S"),
        1,
        "page 1 must carry the span's underline; stream:\n{}",
        String::from_utf8_lossy(&b1)
    );
    assert_eq!(
        op_count(&b2, "S"),
        1,
        "page 2 must carry the span's underline; stream:\n{}",
        String::from_utf8_lossy(&b2)
    );
    // The two strokes sit at different baselines (different engine y).
    let y1 = move_to_points(&b1)[0].1.clone();
    let y2 = move_to_points(&b2)[0].1.clone();
    assert_ne!(y1, y2, "each page's underline sits at its own baseline");
}

/// Interaction (Issues 307 / 308) — a hanging-punctuation / text-indent
/// line: the line's first glyph is hung into the margin (smaller `x`
/// than the rest of the run). The stroke must cover the line's ACTUAL
/// glyph extent, starting at the hung glyph's `x`, not at some
/// indent-relative origin. Per-glyph `x` already carries the hang, so
/// the per-line `x_start = first.x` picks it up.
#[test]
fn issue380_hanging_punctuation_stroke_covers_hung_glyph_extent() {
    use otisk_style::computed::style::TextDecorationLine;
    let y = 100.0_f32;
    // Hung opening quote at x=4 (in the margin), then indented body text
    // starting at x=20. Same baseline → one line, one stroke spanning the
    // full extent including the hung glyph.
    let page = page_with_glyphs(vec![
        decorated_glyph(4.0, y, TextDecorationLine::Underline),
        decorated_glyph(20.0, y, TextDecorationLine::Underline),
        decorated_glyph(26.0, y, TextDecorationLine::Underline),
    ]);
    let bytes = build_glyph_page(&page);
    assert_eq!(op_count(&bytes, "S"), 1, "single hung line → one stroke");
    let moves = move_to_points(&bytes);
    let lines = line_to_points(&bytes);
    // Stroke starts at the hung glyph's x=4, not at the indent origin.
    assert_eq!(
        moves[0].0,
        format_number(4.0),
        "stroke must start at hung glyph x"
    );
    // Ends at last glyph x=26 + advance 6 = 32.
    assert_eq!(
        lines[0].0,
        format_number(32.0),
        "stroke must reach last glyph's end-x"
    );
}

// ---------------------------------------------------------------------------
// Issue 381 — text-decoration never paints across an atomic inline.
//
// An inline `<svg>` / `<img>` is emitted as a `Fragment::Image` BEFORE the
// line's glyphs, so the before- and after-gap glyphs reach the decoration
// emitter as one contiguous same-baseline run. The emitter splits the
// underline at the atomic inline's edges (two strokes whose x-extents
// exclude the image's advance), using the actual image rect — not a bare
// x-gap — so a hanging-punctuation gap (no image) still paints one stroke.
// ---------------------------------------------------------------------------

/// Build an inline atomic-SVG `Fragment::Image` at engine `(x, y)` with
/// the given size. Mirrors the assembler's `atomic_svg_placements` emit
/// (the image is pushed before the line's glyphs).
fn atomic_image(x: f32, y: f32, w: f32, h: f32) -> Fragment {
    use otisk_box_tree::tree::ImageId;
    use otisk_page::fragment::{ImageFragment, ImagePlacementOrientation};
    Fragment::Image(ImageFragment {
        x,
        y,
        w,
        h,
        clip_box: None,
        image_idx: ImageId(0),
        orientation: ImagePlacementOrientation::default(),
    })
}

/// Acceptance — an underline stops before and resumes after an inline
/// SVG: TWO strokes, with x-extents that exclude the SVG's advance.
#[test]
fn issue381_underline_breaks_at_inline_svg_two_strokes() {
    use otisk_style::computed::style::TextDecorationLine;
    let y = 100.0_f32;
    // Layout: glyphs at x=10,16 (end 22) | SVG at x=24 w=20 (ends 44) |
    // glyphs at x=46,52 (end 58). All on baseline-top y=100 (12pt font →
    // band [88,112]); the SVG box y=92 h=14 overlaps the band.
    let page = page_with_glyphs(vec![
        // Image pushed first, exactly as the assembler does.
        atomic_image(24.0, 92.0, 20.0, 14.0),
        decorated_glyph(10.0, y, TextDecorationLine::Underline),
        decorated_glyph(16.0, y, TextDecorationLine::Underline),
        decorated_glyph(46.0, y, TextDecorationLine::Underline),
        decorated_glyph(52.0, y, TextDecorationLine::Underline),
    ]);
    let bytes = build_glyph_page(&page);

    assert_eq!(
        op_count(&bytes, "S"),
        2,
        "underline must break into two strokes at the inline SVG; stream:\n{}",
        String::from_utf8_lossy(&bytes)
    );
    let moves = move_to_points(&bytes);
    let lines = line_to_points(&bytes);
    assert_eq!(moves.len(), 2, "two move-to ops (one per segment)");
    assert_eq!(lines.len(), 2, "two line-to ops (one per segment)");

    let expect_y = format_number(expected_underline_pdf_y(&page, y));
    // Segment 1: x = [10, 22] — stops BEFORE the SVG's left edge (x=24).
    assert_eq!(moves[0], (format_number(10.0), expect_y.clone()));
    assert_eq!(lines[0], (format_number(22.0), expect_y.clone()));
    // Segment 2: x = [46, 58] — resumes AFTER the SVG's right edge (x=44).
    assert_eq!(moves[1], (format_number(46.0), expect_y.clone()));
    assert_eq!(lines[1], (format_number(58.0), expect_y));
    // The SVG advance [22,46] carries NO stroke — neither segment covers it.
}

/// A block image on a DIFFERENT line must NOT split an underline — its
/// rect does not overlap the text run's baseline band. The hung-quote
/// gap (Issue 380) stays one stroke for the same reason (no image in it).
#[test]
fn issue381_block_image_off_baseline_does_not_break_underline() {
    use otisk_style::computed::style::TextDecorationLine;
    let y = 100.0_f32;
    // Same before/after-gap glyph layout as above, but the image sits far
    // above the text line (y=10 h=20 → band [10,30], no overlap with the
    // text band [88,112]). The gap between x=22 and x=46 must NOT break.
    let page = page_with_glyphs(vec![
        atomic_image(24.0, 10.0, 20.0, 20.0),
        decorated_glyph(10.0, y, TextDecorationLine::Underline),
        decorated_glyph(16.0, y, TextDecorationLine::Underline),
        decorated_glyph(46.0, y, TextDecorationLine::Underline),
        decorated_glyph(52.0, y, TextDecorationLine::Underline),
    ]);
    let bytes = build_glyph_page(&page);
    assert_eq!(
        op_count(&bytes, "S"),
        1,
        "an off-baseline block image must not split the underline; stream:\n{}",
        String::from_utf8_lossy(&bytes)
    );
    let moves = move_to_points(&bytes);
    let lines = line_to_points(&bytes);
    let expect_y = format_number(expected_underline_pdf_y(&page, y));
    // One stroke spanning the full extent [10, 58].
    assert_eq!(moves, vec![(format_number(10.0), expect_y.clone())]);
    assert_eq!(lines, vec![(format_number(58.0), expect_y)]);
}

/// Line-through and overline get the same atomic-inline break (the split
/// is line-kind-agnostic).
#[test]
fn issue381_line_through_breaks_at_inline_svg() {
    use otisk_style::computed::style::TextDecorationLine;
    let y = 100.0_f32;
    let page = page_with_glyphs(vec![
        atomic_image(24.0, 92.0, 20.0, 14.0),
        decorated_glyph(10.0, y, TextDecorationLine::LineThrough),
        decorated_glyph(16.0, y, TextDecorationLine::LineThrough),
        decorated_glyph(46.0, y, TextDecorationLine::LineThrough),
        decorated_glyph(52.0, y, TextDecorationLine::LineThrough),
    ]);
    let bytes = build_glyph_page(&page);
    assert_eq!(
        op_count(&bytes, "S"),
        2,
        "line-through must break into two strokes at the inline SVG; stream:\n{}",
        String::from_utf8_lossy(&bytes)
    );
}

// ---------------------------------------------------------------------------
// Issue 396 — directional 3D-bevel border shading (groove/ridge/inset/outset)
// ---------------------------------------------------------------------------

/// `#888` mid grey — the fixture's border colour. Splits into a clean
/// darken/lighten pair so the per-edge bevel assertions read obviously.
fn gray888() -> Color {
    Color::rgb(136, 136, 136)
}

/// Pull the resolved sRGB triple out of a [`Color`], panicking on any
/// non-RGB variant (these tests only ever feed sRGB borders).
fn rgb_of(c: &Color) -> (u8, u8, u8) {
    match c {
        Color::Rgb(rgb) => (rgb.r, rgb.g, rgb.b),
        other => panic!("expected Color::Rgb, got {other:?}"),
    }
}

fn edge_with(style: BorderStyle, color: Color) -> BorderEdge {
    BorderEdge {
        width: 6.0,
        style,
        color,
    }
}

/// `#888` (136) darkened to ~70% intensity → 95; lightened 30% toward
/// white → 172. Pins the exact [`shade_channel`] arithmetic so a future
/// tweak to `BORDER_3D_SHADE` is a deliberate, visible change.
#[test]
fn issue_396_shade_channel_constants() {
    let inset = edge_with(BorderStyle::Inset, gray888());
    // Upper-left (top) darkens.
    assert_eq!(
        rgb_of(&stroke_color_for_edge(&inset, Some(BorderSide::Top))),
        (95, 95, 95),
        "inset top edge must darken #888 (136) to 95"
    );
    // Bottom lightens.
    assert_eq!(
        rgb_of(&stroke_color_for_edge(&inset, Some(BorderSide::Bottom))),
        (172, 172, 172),
        "inset bottom edge must lighten #888 (136) to 172"
    );
}

/// CSS 2.1 §8.5.3: `inset` looks pressed-in — top/left edges darken,
/// bottom/right edges lighten.
#[test]
fn issue_396_inset_top_left_darken_bottom_right_lighten() {
    let inset = edge_with(BorderStyle::Inset, gray888());
    let top = rgb_of(&stroke_color_for_edge(&inset, Some(BorderSide::Top)));
    let left = rgb_of(&stroke_color_for_edge(&inset, Some(BorderSide::Left)));
    let bottom = rgb_of(&stroke_color_for_edge(&inset, Some(BorderSide::Bottom)));
    let right = rgb_of(&stroke_color_for_edge(&inset, Some(BorderSide::Right)));
    assert!(top.0 < 136 && left.0 < 136, "inset top/left must darken");
    assert!(
        bottom.0 > 136 && right.0 > 136,
        "inset bottom/right must lighten"
    );
    // Top == left (both shadowed), bottom == right (both lit).
    assert_eq!(top, left);
    assert_eq!(bottom, right);
}

/// `inset` is the per-edge inverse of `outset`: each side of `inset`
/// matches the OPPOSITE side of `outset`, and `outset`'s own top/left
/// lighten while bottom/right darken (raised look).
#[test]
fn issue_396_inset_is_per_edge_inverse_of_outset() {
    let inset = edge_with(BorderStyle::Inset, gray888());
    let outset = edge_with(BorderStyle::Outset, gray888());
    for (a, b) in [
        (BorderSide::Top, BorderSide::Bottom),
        (BorderSide::Left, BorderSide::Right),
    ] {
        assert_eq!(
            rgb_of(&stroke_color_for_edge(&inset, Some(a))),
            rgb_of(&stroke_color_for_edge(&outset, Some(b))),
            "inset {a:?} must equal outset {b:?} (per-edge inverse)"
        );
    }
    // Outset's own directionality: top/left lit, bottom/right shadowed.
    let o_top = rgb_of(&stroke_color_for_edge(&outset, Some(BorderSide::Top)));
    let o_bottom = rgb_of(&stroke_color_for_edge(&outset, Some(BorderSide::Bottom)));
    assert!(o_top.0 > 136, "outset top must lighten (raised)");
    assert!(o_bottom.0 < 136, "outset bottom must darken (raised)");
}

/// `ridge` is the per-edge inverse of `groove` (CSS 2.1 §8.5.3). `groove`
/// darkens top/left (carved); `ridge` darkens bottom/right (raised) — so
/// each `ridge` side equals the opposite `groove` side. `groove` shares
/// `inset`'s lit/shadow assignment; `ridge` shares `outset`'s.
#[test]
fn issue_396_ridge_is_per_edge_inverse_of_groove() {
    let groove = edge_with(BorderStyle::Groove, gray888());
    let ridge = edge_with(BorderStyle::Ridge, gray888());
    for (a, b) in [
        (BorderSide::Top, BorderSide::Bottom),
        (BorderSide::Left, BorderSide::Right),
    ] {
        assert_eq!(
            rgb_of(&stroke_color_for_edge(&ridge, Some(a))),
            rgb_of(&stroke_color_for_edge(&groove, Some(b))),
            "ridge {a:?} must equal groove {b:?} (per-edge inverse)"
        );
    }
    // groove == inset per edge (same carved/pressed shadow direction).
    let inset = edge_with(BorderStyle::Inset, gray888());
    for side in [
        BorderSide::Top,
        BorderSide::Right,
        BorderSide::Bottom,
        BorderSide::Left,
    ] {
        assert_eq!(
            rgb_of(&stroke_color_for_edge(&groove, Some(side))),
            rgb_of(&stroke_color_for_edge(&inset, Some(side))),
            "groove must shade {side:?} the same way inset does"
        );
    }
}

/// Non-bevel styles (solid/dashed/dotted/double) and the `None`-side
/// rounded-tracer path must return the verbatim colour — directional
/// shading only fires for the four 3D styles with a known side.
#[test]
fn issue_396_non_bevel_and_no_side_pass_through_verbatim() {
    for style in [
        BorderStyle::Solid,
        BorderStyle::Dashed,
        BorderStyle::Dotted,
        BorderStyle::Double,
    ] {
        let e = edge_with(style, gray888());
        assert_eq!(
            rgb_of(&stroke_color_for_edge(&e, Some(BorderSide::Top))),
            (136, 136, 136),
            "{style:?} must not shade (verbatim)"
        );
    }
    // A bevel style with no side (closed-path rounded tracer) stays
    // verbatim so existing rounded goldens never shift.
    let inset = edge_with(BorderStyle::Inset, gray888());
    assert_eq!(
        rgb_of(&stroke_color_for_edge(&inset, None)),
        (136, 136, 136),
        "inset with no side must pass through verbatim"
    );
}

/// CMYK / non-sRGB borders pass through verbatim (documented reduction —
/// directional shading runs on `Color::Rgb` only).
#[test]
fn issue_396_cmyk_border_passes_through_verbatim() {
    let cmyk = Color::Cmyk {
        c: 0.1,
        m: 0.2,
        y: 0.3,
        k: 0.4,
        mode: CmykMode::Managed,
    };
    let inset = edge_with(BorderStyle::Inset, cmyk.clone());
    let out = stroke_color_for_edge(&inset, Some(BorderSide::Top));
    assert_eq!(out, cmyk, "CMYK inset border must stay verbatim CMYK");
}

/// Issue 397 — CSS 2.1 §8.5.3: `outset` looks raised — top/left edges
/// lighten, bottom/right edges darken. Pins the per-edge directional
/// shade for `outset` in its own right (the shared
/// `stroke_color_for_edge` hook landed in Issue 396).
#[test]
fn issue_397_outset_top_left_lighten_bottom_right_darken() {
    let outset = edge_with(BorderStyle::Outset, gray888());
    let top = rgb_of(&stroke_color_for_edge(&outset, Some(BorderSide::Top)));
    let left = rgb_of(&stroke_color_for_edge(&outset, Some(BorderSide::Left)));
    let bottom = rgb_of(&stroke_color_for_edge(&outset, Some(BorderSide::Bottom)));
    let right = rgb_of(&stroke_color_for_edge(&outset, Some(BorderSide::Right)));
    // #888 (136) lightens to 172 (lit), darkens to 95 (shadowed).
    assert_eq!(top, (172, 172, 172), "outset top must lighten #888 to 172");
    assert_eq!(
        left,
        (172, 172, 172),
        "outset left must lighten #888 to 172"
    );
    assert_eq!(bottom, (95, 95, 95), "outset bottom must darken #888 to 95");
    assert_eq!(right, (95, 95, 95), "outset right must darken #888 to 95");
    // Top == left (both lit), bottom == right (both shadowed).
    assert_eq!(top, left);
    assert_eq!(bottom, right);
}

/// Issue 397 — `groove` is the per-edge inverse of `outset` (CSS 2.1
/// §8.5.3): `groove` darkens top/left (carved into the canvas) while
/// `outset` lightens them (raised), so each `groove` side equals the
/// OPPOSITE `outset` side. `groove`'s own directionality is the carved
/// look: top/left shadowed, bottom/right lit.
#[test]
fn issue_397_groove_is_per_edge_inverse_of_outset() {
    let groove = edge_with(BorderStyle::Groove, gray888());
    let outset = edge_with(BorderStyle::Outset, gray888());
    for (a, b) in [
        (BorderSide::Top, BorderSide::Bottom),
        (BorderSide::Left, BorderSide::Right),
    ] {
        assert_eq!(
            rgb_of(&stroke_color_for_edge(&groove, Some(a))),
            rgb_of(&stroke_color_for_edge(&outset, Some(b))),
            "groove {a:?} must equal outset {b:?} (per-edge inverse)"
        );
    }
    // groove's own directionality: top/left shadowed, bottom/right lit.
    let g_top = rgb_of(&stroke_color_for_edge(&groove, Some(BorderSide::Top)));
    let g_bottom = rgb_of(&stroke_color_for_edge(&groove, Some(BorderSide::Bottom)));
    assert!(g_top.0 < 136, "groove top must darken (carved)");
    assert!(g_bottom.0 > 136, "groove bottom must lighten (carved)");
}

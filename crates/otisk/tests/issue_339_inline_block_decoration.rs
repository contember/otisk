//! Issue 339 — inline-block padding/border insets + background/border
//! decoration, end-to-end.
//!
//! Pre-339 an inline-block with padding/border rendered its interior
//! flush to the box edge, reserved only the bare `width` as line
//! advance, and painted NO decoration at all (zero Rect/Border
//! fragments — badges, buttons, and inline labels all lost their
//! background and border). The fragment-level geometry is pinned by
//! unit tests in `otisk-layout` (`inline_tests::issue_339_*`: 90pt
//! border-box advance, 15pt interior inset, placement rect, Issue 338
//! `vertical-align: middle` composition) and `otisk-page`
//! (`tests::issue_339_*`: one Rect + one Border at the outer rect,
//! painter-order, independent gating). This file pins the END-TO-END
//! byte stream: the badge's distinctive fill / stroke colour operators
//! must appear in the final PDF exactly once, and the undecorated
//! control must keep a decoration-free stream.
//!
//! `render` inflates the content streams, so operator bytes are plain
//! bytes in its output and subslice scans find them.

use std::path::PathBuf;

#[path = "support/pdf_streams.rs"]
mod pdf_streams;

use otisk::Engine;

// -----------------------------------------------------------------------------
// Helpers
// -----------------------------------------------------------------------------

/// Render `(html, css)` through the default engine, with every stream
/// inflated (see `support/pdf_streams.rs`).
fn render(html: &str, css: &str) -> Vec<u8> {
    let engine = Engine::builder().build().expect("default builder");
    pdf_streams::inflate_streams(&engine.render(html, css).expect("render must succeed").bytes)
}

/// Count non-overlapping occurrences of `needle` in `haystack`.
fn count_occurrences(haystack: &[u8], needle: &[u8]) -> usize {
    assert!(!needle.is_empty());
    let mut count = 0;
    let mut i = 0;
    while i + needle.len() <= haystack.len() {
        if &haystack[i..i + needle.len()] == needle {
            count += 1;
            i += needle.len();
        } else {
            i += 1;
        }
    }
    count
}

/// Path to a fixture file under `tests/fixtures/visual/`.
fn fixture(name: &str) -> PathBuf {
    let mut p = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    p.push("tests");
    p.push("fixtures");
    p.push("visual");
    p.push(name);
    p
}

fn read(path: &PathBuf) -> String {
    std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("failed to read fixture {}: {e}", path.display()))
}

/// The audit probe (Prince 16 parity evidence): explicit-width
/// inline-block, `padding: 12pt`, `border: 3pt`.
const PROBE_HTML: &str = r#"<p>mm <span class="ib">xq</span> tail</p>"#;
const PROBE_CSS: &str = "p { font-size: 12pt; } \
     .ib { display: inline-block; width: 60pt; padding: 12pt; \
           border: 3pt solid #40c040; background-color: #e0ffe0; }";

/// `background-color: #e0ffe0` as the emitted non-stroking colour
/// operator (224/255, 255/255, 224/255).
const BADGE_FILL_OP: &[u8] = b"0.8784314 1 0.8784314 rg";
/// `border: 3pt solid #40c040` as the emitted border colour operator
/// (64/255, 192/255, 64/255). Issue 379 — solid borders FILL mitered
/// trapezoids, so the colour lands on the non-stroking `rg` operator
/// (once per edge), not the stroking `RG` operator.
const BADGE_STROKE_OP: &[u8] = b"0.2509804 0.7529412 0.2509804 rg";

// -----------------------------------------------------------------------------
// Tests
// -----------------------------------------------------------------------------

/// The decorated probe paints its background fill and border — the
/// background fill operator appears exactly once (one badge, one Rect)
/// and the border colour operator exactly four times. Issue 379 — the
/// straight-edge border path now FILLS a mitered trapezoid per edge
/// (setting the border colour per edge), so the border colour lands on
/// the non-stroking `rg` operator four times rather than the stroking
/// `RG` operator.
#[test]
fn issue_339_badge_emits_background_fill_and_border_stroke_ops() {
    let pdf = render(PROBE_HTML, PROBE_CSS);
    assert_eq!(
        count_occurrences(&pdf, BADGE_FILL_OP),
        1,
        "the badge's background fill operator must appear exactly once"
    );
    assert_eq!(
        count_occurrences(&pdf, BADGE_STROKE_OP),
        4,
        "the badge's border colour operator must appear once per edge fill"
    );
}

/// Undecorated control: stripping the background/border/padding from
/// the same inline-block produces a stream with NO badge colour
/// operators (the decoration emit is gated on the box's own style).
#[test]
fn issue_339_undecorated_control_has_no_decoration_ops() {
    let css = "p { font-size: 12pt; } .ib { display: inline-block; width: 60pt; }";
    let pdf = render(PROBE_HTML, css);
    assert_eq!(count_occurrences(&pdf, BADGE_FILL_OP), 0);
    assert_eq!(count_occurrences(&pdf, BADGE_STROKE_OP), 0);
}

/// Determinism — the decorated render is byte-identical across two
/// engine instances (the decoration walk iterates per-line placement
/// vectors, no map-iteration nondeterminism).
#[test]
fn issue_339_decorated_render_is_deterministic() {
    let a = render(PROBE_HTML, PROBE_CSS);
    let b = render(PROBE_HTML, PROBE_CSS);
    assert_eq!(
        a, b,
        "two renders of the decorated probe must be byte-identical"
    );
}

/// The committed `inline_block_badge` visual fixture renders with all
/// three badge palettes present: the probe badge (green), the Issue
/// 338 `vertical-align: middle` variant (blue), and the zero-inset
/// control (red, background-only — backgrounds paint even without
/// padding/border).
#[test]
fn issue_339_badge_fixture_paints_all_three_badges() {
    let html = read(&fixture("inline_block_badge.html"));
    let css = read(&fixture("inline_block_badge.css"));
    let pdf = render(&html, &css);

    // Probe badge: #e0ffe0 fill + #40c040 stroke (4 = one per edge).
    assert_eq!(count_occurrences(&pdf, BADGE_FILL_OP), 1);
    assert_eq!(count_occurrences(&pdf, BADGE_STROKE_OP), 4);
    // Middle variant: #f0f4f8 fill + #406080 border.
    assert_eq!(
        count_occurrences(&pdf, b"0.9411765 0.95686275 0.972549 rg"),
        1,
        "the middle-aligned badge's background must paint"
    );
    // Issue 379 — border fills (one trapezoid per edge), so the border
    // colour lands on the `rg` operator four times.
    assert_eq!(
        count_occurrences(&pdf, b"0.2509804 0.3764706 0.5019608 rg"),
        4,
        "the middle-aligned badge's border must paint (one fill per edge)"
    );
    // Zero-inset control: #ffe0e0 background-only chip.
    assert_eq!(
        count_occurrences(&pdf, b"1 0.8784314 0.8784314 rg"),
        1,
        "the zero-inset control's background must paint"
    );
}

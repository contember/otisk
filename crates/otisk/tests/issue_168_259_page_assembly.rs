//! Issue 168 + Issue 259 — fragment emission verified through full page
//! assembly.
//!
//! Both cases build a `BoxArena` and then run `page::assemble::layout_page`
//! over it, asserting on the emitted fragments. They lived in
//! `layout/tests.rs` while layout was an engine module, but layout is now
//! the `otisk-layout` crate, which sits *below* page — a layout unit test
//! cannot reach `otisk::page`. They belong here, at the engine level,
//! where both `otisk::layout` and `otisk::page` are visible.

use otisk::box_tree::build;
use otisk::dom::parse_html;
use otisk::layout::fragment::Fragment;
use otisk::layout::inline::BundledFontProvider;
use otisk::page::assemble::layout_page;
use otisk::page::geometry::{Margins, PageSize};
use otisk::style::computed::tree::{cascade_with_ua, compute_tree, ComputeOptions};
use otisk::style::css::parse::parse_stylesheet;
use otisk::style::css::value::{Color, Rgb};

/// Build a box-tree arena from raw HTML + author CSS via the public engine
/// pipeline (mirrors the old `layout/tests.rs` helpers).
fn build_arena(html: &str, css: &str) -> otisk::box_tree::BoxArena {
    let doc = parse_html(html);
    let author = parse_stylesheet(css);
    let matched = cascade_with_ua(&doc, &author);
    let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
    build(&doc, &styles)
}

/// Issue 168 — a `<td>` with padding emits its glyphs offset down into the
/// content box, not flush against the cell's top border. Pinned via the
/// assembled page: the glyph y must be no smaller than `pad_top +
/// border_top` relative to the cell's outer top.
#[test]
fn issue_168_glyph_baseline_offset_by_padding() {
    let html = "<html><body><table><tr><td>X</td></tr></table></body></html>";
    let css = "\
        table { border-collapse: separate; border-spacing: 0; }
        td { padding: 7pt; border: 2pt solid black; font-size: 12pt; }
    ";
    let arena = build_arena(html, css);
    let provider = BundledFontProvider::new();
    let page = layout_page(&arena, PageSize::A4, Margins::DEFAULT, &provider);
    // Find the cell border rect.
    let cell_border = page
        .fragments
        .iter()
        .find_map(|f| match f {
            Fragment::Border(b) => Some(b),
            _ => None,
        })
        .expect("expected at least one cell border");
    let cell_top = cell_border.y;
    // First glyph emit.
    let glyph = page
        .fragments
        .iter()
        .find_map(|f| match f {
            Fragment::Glyph(g) => Some(g),
            _ => None,
        })
        .expect("expected the cell's glyph to emit");
    // The glyph's baseline must sit BELOW the cell's outer top by at least
    // `pad_top + border_top.width = 7 + 2 = 9pt` (the strict baseline is
    // even lower due to the font ascent; we only check the lower bound).
    let want_min_offset = 9.0_f32;
    let actual_offset = glyph.y - cell_top;
    assert!(
        actual_offset >= want_min_offset - 0.5,
        "Issue 168: cell glyph baseline must sit >= padding.top + border.top.width = 9pt below the cell's outer top (glyph.y - cell_top = {}, want >= {})",
        actual_offset,
        want_min_offset,
    );
}

/// Issue 259 — a `<td>` with one red-background `<div>` block child must
/// emit a `Fragment::Rect` painted at the child's position inside the
/// cell's content box.
#[test]
fn issue_259_block_bearing_cell_paints_child_backgrounds() {
    let html = "<html><body><table><tr><td>\
        <div class='red'>x</div>\
        </td></tr></table></body></html>";
    let css = "\
        table { border-collapse: separate; border-spacing: 0; width: 200pt; }
        td { padding: 0; border: 0; }
        .red { background-color: rgb(255,0,0); height: 30pt; }
    ";
    let arena = build_arena(html, css);
    let provider = BundledFontProvider::new();
    let page = layout_page(&arena, PageSize::A4, Margins::default(), &provider);
    let mut found_red = false;
    for f in &page.fragments {
        if let Fragment::Rect(r) = f {
            if let Some(Color::Rgb(Rgb { r: rr, g, b, .. })) = &r.fill {
                // Red background on the child block — distinguish from the
                // cell's own (unset) background-color.
                if *rr >= 250 && *g <= 5 && *b <= 5 {
                    found_red = true;
                    // Sanity: rect height is the child's declared 30pt
                    // (within the inline-measure rounding tolerance).
                    assert!(
                        (r.h - 30.0).abs() < 1.5,
                        "child block rect height should be ~30pt; got {}",
                        r.h
                    );
                }
            }
        }
    }
    assert!(
        found_red,
        "Issue 259: block-bearing cell must paint its child <div>'s red background"
    );
}

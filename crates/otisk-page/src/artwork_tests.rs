//! Absolutely positioned artwork over a page edge, fragment by fragment.
//!
//! The same artwork is laid out twice: on a sheet the size of the page, so
//! that it hangs over the page above and below, and on a page tall enough
//! that no page boundary is near. Everything it paints must come out the
//! same, moved by the same distance.

use crate::assemble::layout_document_with_links;
use crate::{Document, Fragment, Margins, Page, PageSize};
use otisk_layout::inline::BundledFontProvider;
use otisk_style::computed::tree::{cascade_with_ua, compute_tree, ComputeOptions};
use otisk_style::css::parse_stylesheet;

const PAGE_W: f32 = 200.0;
const PAGE_H: f32 = 100.0;
/// The room above the sheet on the tall page.
const ABOVE: f32 = 300.0;

struct NoFiles;

impl otisk_asset::AssetResolver for NoFiles {
    fn fetch(&self, _url: &str) -> Result<Vec<u8>, otisk_asset::FetchError> {
        Err(otisk_asset::FetchError::NotPermitted)
    }
}

fn lay_out(html: &str, css: &str, page_h: f32) -> Document {
    let css = format!(
        "* {{ box-sizing: border-box }} body {{ margin: 0; font-size: 8pt; line-height: 10pt }} \
         p {{ margin: 0 }} .sheet {{ position: relative; width: 200pt; height: 100pt }} \
         .sheet + .sheet {{ break-before: page }} {css}"
    );
    let doc = otisk_dom::parse_html(html);
    let author = parse_stylesheet(&css);
    let matched = cascade_with_ua(&doc, &author);
    let (styles, _) = compute_tree(&doc, &matched, &ComputeOptions::default());
    let built = otisk_box_tree::build_with_resolver(&doc, &styles, &NoFiles);
    assert!(built.image_errors.is_empty(), "{:?}", built.image_errors);
    layout_document_with_links(
        &built.arena,
        PageSize::custom(PAGE_W, page_h),
        Margins::uniform(0.0),
        &BundledFontProvider::new(),
        crate::assemble::DEFAULT_MAX_PAGES,
        &built.link_targets,
        &built.element_ids,
        &built.heading_outline,
        &built.footnotes,
        &built.endnotes,
        &built.floats,
        &author.page_rules,
        author.endnotes_at_rule.as_ref(),
        false,
        false,
        false,
    )
}

/// What a fragment is and the page coordinates it carries, y first moved up
/// by `above`.
fn traced(page: &Page, above: f32) -> Vec<(&'static str, Vec<f32>)> {
    let page_h = page.size.height();
    let mut out: Vec<(&'static str, Vec<f32>)> = page
        .fragments
        .iter()
        .map(|f| match f {
            Fragment::Glyph(g) => ("glyph", vec![g.x, g.y - above]),
            Fragment::Rect(r) => (
                "rect",
                vec![
                    r.x,
                    r.y - above,
                    r.w,
                    r.h,
                    r.radii.top_left.rx,
                    r.radii.bottom_right.rx,
                ],
            ),
            Fragment::Border(b) => (
                "border",
                vec![
                    b.x,
                    b.y - above,
                    b.w,
                    b.h,
                    b.edges.top.width,
                    b.edges.bottom.width,
                    b.radii.top_left.rx,
                    b.radii.bottom_right.rx,
                ],
            ),
            Fragment::Shadow(s) => {
                let clip = s.clip.expect("a box shadow is cut against its box");
                (
                    "shadow",
                    vec![
                        s.x,
                        s.y - above,
                        s.w,
                        s.h,
                        clip.x,
                        clip.y - above,
                        clip.w,
                        clip.h,
                    ],
                )
            }
            Fragment::Image(i) => ("image", vec![i.x, i.y - above, i.w, i.h]),
            Fragment::BackgroundImage(b) => (
                "background-image",
                vec![
                    b.tile_x,
                    b.tile_y - above,
                    b.clip_x,
                    b.clip_y - above,
                    b.clip_w,
                    b.clip_h,
                ],
            ),
            Fragment::Gradient(g) => (
                "gradient",
                vec![g.clip_x, g.clip_y - above, g.clip_w, g.clip_h],
            ),
            Fragment::Link(l) => ("link", vec![l.x, l.y - above, l.w, l.h]),
            Fragment::ClipBegin { x, y, w, h } => ("clip", vec![*x, *y - above, *w, *h]),
            Fragment::ClipBeginInset { x, y, w, h, .. } => {
                ("clip-inset", vec![*x, *y - above, *w, *h])
            }
            Fragment::ClipBeginPolygon { points, .. } => (
                "clip-polygon",
                points.iter().flat_map(|&(x, y)| [x, y - above]).collect(),
            ),
            Fragment::ClipEnd | Fragment::ClipPathEnd => ("clip-end", Vec::new()),
            // The matrix works in PDF space, y up from the page's bottom:
            // compare where it takes two points of the sheet.
            Fragment::TransformBegin { matrix: m } => (
                "transform",
                [(0.0, 0.0), (100.0, 50.0)]
                    .iter()
                    .flat_map(|&(x, y)| {
                        let y = page_h - (y + above);
                        [
                            m[0] * x + m[2] * y + m[4],
                            page_h - (m[1] * x + m[3] * y + m[5]) - above,
                        ]
                    })
                    .collect(),
            ),
            Fragment::TransformEnd => ("transform-end", Vec::new()),
            _ => ("other", Vec::new()),
        })
        .collect();
    for owner in &page.fragment_blend_owners {
        out.push((
            if owner.is_some() {
                "in a group"
            } else {
                "in no group"
            },
            Vec::new(),
        ));
    }
    for mask in &page.soft_masks {
        out.push(("mask", vec![mask.clip_x, mask.clip_y - above]));
    }
    for _ in &page.blend_groups {
        out.push(("group", Vec::new()));
    }
    out
}

/// Lay `inside` out on the middle one of three sheets and return the tall
/// page's drawing, after checking the middle page repeats it exactly and
/// the pages around it stay empty.
#[track_caller]
fn assert_whole_on_its_sheet(name: &str, inside: &str, css: &str) -> Vec<&'static str> {
    let cut = lay_out(
        &format!(
            "<div class='sheet'></div><div class='sheet'>{inside}</div><div class='sheet'></div>"
        ),
        css,
        PAGE_H,
    );
    let tall = lay_out(
        &format!("<div style='height:{ABOVE}pt'></div><div class='sheet'>{inside}</div>"),
        css,
        ABOVE + PAGE_H + ABOVE,
    );
    assert_eq!(
        tall.pages.len(),
        1,
        "{name}: the tall page holds everything"
    );
    assert_eq!(cut.pages.len(), 3, "{name}: one page per sheet");
    for other in [0, 2] {
        // The markers of a clip or transform around nothing draw nothing.
        let drawn: Vec<_> = cut.pages[other]
            .fragments
            .iter()
            .filter(|f| {
                !matches!(
                    f,
                    Fragment::ClipBegin { .. }
                        | Fragment::ClipBeginInset { .. }
                        | Fragment::ClipBeginPolygon { .. }
                        | Fragment::ClipEnd
                        | Fragment::ClipPathEnd
                        | Fragment::TransformBegin { .. }
                        | Fragment::TransformEnd
                )
            })
            .collect();
        assert!(
            drawn.is_empty(),
            "{name}: page {} must stay empty, got {drawn:?}",
            other + 1
        );
    }
    let got = traced(&cut.pages[1], 0.0);
    let want = traced(&tall.pages[0], ABOVE);
    assert!(!want.is_empty(), "{name}: something is painted");
    assert_eq!(
        got.len(),
        want.len(),
        "{name}:\n got {got:?}\nwant {want:?}"
    );
    for (i, (g, w)) in got.iter().zip(&want).enumerate() {
        assert!(
            g.0 == w.0
                && g.1.len() == w.1.len()
                && g.1.iter().zip(&w.1).all(|(a, b)| (a - b).abs() < 0.03),
            "{name}: fragment {i}: got {g:?}, want {w:?}"
        );
    }
    want.into_iter().map(|(kind, _)| kind).collect()
}

/// 220 × 120 pt over a 200 × 100 pt sheet: 10 pt on every side.
const ART: &str = ".art { position: absolute; left: -10pt; top: -10pt; width: 220pt; \
                   height: 120pt } .low { position: absolute; left: 20pt; bottom: 1pt }";
const PIXEL: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAA\
                     DUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

#[track_caller]
fn assert_paints(name: &str, inside: &str, css: &str, kinds: &[&str]) {
    let painted = assert_whole_on_its_sheet(name, inside, &format!("{ART} {css}"));
    for kind in kinds {
        assert!(painted.contains(kind), "{name}: no {kind} in {painted:?}");
    }
}

#[test]
fn decorations_stay_whole() {
    assert_paints(
        "background, border, radius, outline, shadow",
        "<div class='art'></div>",
        ".art { background: teal; border: 2pt solid navy; border-radius: 6pt; \
         outline: 1pt solid red; box-shadow: 0 3pt 4pt 2pt gray }",
        &["rect", "border", "shadow"],
    );
    assert_paints(
        "cloned decorations",
        "<div class='art'></div>",
        ".art { background: teal; border: 2pt solid navy; box-decoration-break: clone }",
        &["rect", "border"],
    );
    assert_paints(
        "inset shadow",
        "<div class='art'></div>",
        ".art { background: teal; box-shadow: inset 0 0 3pt 2pt gray }",
        &["shadow"],
    );
    assert_paints(
        "gradient and background picture",
        "<div class='art'></div>",
        &format!(
            ".art {{ background-image: url('{PIXEL}'), linear-gradient(red, blue); \
             background-size: 30pt 30pt, auto }}"
        ),
        &["background-image", "gradient"],
    );
}

#[test]
fn clips_and_transforms_stay_whole() {
    let text = "<p>first line</p><p class='low'>last line</p>";
    assert_paints(
        "overflow",
        &format!("<div class='art'>{text}<div class='wide'></div></div>"),
        ".art { overflow: hidden } .wide { margin-top: 90pt; height: 40pt; background: teal }",
        &["clip", "rect", "glyph"],
    );
    assert_paints(
        "rounded overflow",
        &format!("<div class='art'>{text}</div>"),
        ".art { overflow: hidden; border-radius: 9pt; background: teal }",
        &["clip-inset", "glyph"],
    );
    assert_paints(
        "clip-path inset",
        &format!("<div class='art'>{text}</div>"),
        ".art { clip-path: inset(2pt 3pt); background: teal }",
        &["clip-inset"],
    );
    assert_paints(
        "clip-path polygon",
        &format!("<div class='art'>{text}</div>"),
        ".art { clip-path: polygon(0 0, 100% 0, 50% 100%) }",
        &["clip-polygon"],
    );
    assert_paints(
        "transform",
        &format!("<div class='art'>{text}<div class='turned'>x</div></div>"),
        ".art { transform: rotate(5deg); background: teal } \
         .turned { transform: scale(2); width: 20pt }",
        &["transform", "rect", "glyph"],
    );
}

#[test]
fn groups_and_masks_stay_whole() {
    let inside = "<div class='art'><p>first line</p><p class='low'>last line</p></div>";
    for (name, css) in [
        ("opacity", "opacity: 0.5"),
        ("blend mode", "mix-blend-mode: multiply"),
        ("blur", "filter: blur(2pt)"),
    ] {
        assert_paints(
            name,
            inside,
            &format!(".art {{ {css}; background: teal }}"),
            &["group", "in a group"],
        );
    }
    assert_paints(
        "mask",
        inside,
        &format!(".art {{ mask-image: url('{PIXEL}'); background: teal }}"),
        &["mask", "group"],
    );
    // The sheet itself is the group, the artwork only paints in it.
    assert_paints(
        "group around the sheet",
        &format!("<div class='faded'>{inside}</div>"),
        ".faded { opacity: 0.5 } .art { background: teal }",
        &["group", "in a group"],
    );
}

#[test]
fn content_goes_with_the_artwork() {
    assert_paints(
        "text, link, inline block, text shadow",
        "<div class='art'><p><a href='https://example.com/'>first line</a> <b class='tag'>tag</b>\
         </p><p class='low'><a href='https://example.com/'>last line</a></p></div>",
        ".tag { display: inline-block; background: gold; padding: 1pt } \
         .art { text-shadow: 1pt 1pt gray }",
        &["glyph", "link", "rect"],
    );
    assert_paints(
        "a paragraph over the page edge",
        "<div class='art'><p>one two three four five six seven eight nine ten eleven twelve \
         thirteen fourteen fifteen sixteen seventeen eighteen nineteen twenty</p></div>",
        ".art { width: 40pt; padding-top: 5pt }",
        &["glyph"],
    );
    assert_paints(
        "pictures",
        &format!(
            "<div class='art'><img class='pic' src='{PIXEL}'><img class='low pic' src='{PIXEL}'>\
             <p><svg width='20' height='20'><rect width='20' height='20'/></svg></p></div>"
        ),
        ".pic { display: block; width: 30pt; height: 8pt }",
        &["image"],
    );
    assert_paints(
        "nested boxes",
        "<div class='art'><div class='in'>a<div class='deep'>b</div></div>\
         <div class='side'>c</div><p>beside the float</p><div class='low flex'><i>d</i><i>e</i>\
         </div></div>",
        ".in { position: relative; background: gold } \
         .deep { position: absolute; top: -9pt; left: 60pt; background: red } \
         .side { float: right; width: 30pt; height: 115pt; background: green } \
         .flex { display: flex; background: plum }",
        &["rect", "glyph"],
    );
    assert_paints(
        "columns",
        "<div class='art'><div class='cols'><p>one two three four five six seven eight nine ten \
         eleven twelve thirteen fourteen fifteen sixteen seventeen eighteen</p></div></div>",
        ".cols { columns: 3; padding-top: 2pt }",
        &["glyph"],
    );
}

#[test]
fn a_table_in_the_artwork_keeps_its_rows_together() {
    let rows: String = (0..11)
        .map(|i| format!("<tr><td>row {i}</td><td>x</td></tr>"))
        .collect();
    let table = |class: &str| {
        format!(
            "<table class='{class}'><caption>cap</caption><thead><tr><th>h</th><th>h</th></tr>\
             </thead><tfoot><tr><td>f</td><td>f</td></tr></tfoot><tbody>{rows}</tbody></table>"
        )
    };
    let cells = "td, th { padding: 0; background: gold; border: 1pt solid navy }";
    assert_paints(
        "table",
        &format!("<div class='art'>{}</div>", table("t")),
        cells,
        &["rect", "border", "glyph"],
    );
    assert_paints(
        "collapsed table",
        &format!("<div class='art'>{}</div>", table("t")),
        &format!("{cells} .t {{ border-collapse: collapse; z-index: 1; position: relative }}"),
        &["rect", "glyph"],
    );
    assert_paints(
        "table in a float",
        &format!("<div class='art'><div class='f'>{}</div></div>", table("t")),
        &format!("{cells} .f {{ float: right; width: 90pt }}"),
        &["rect", "glyph"],
    );
}

#[test]
fn artwork_in_a_table_cell_stays_on_the_page_of_its_container() {
    let css = "table { border-spacing: 0 } td { padding: 0 } \
               .cell { position: relative; height: 100pt; width: 200pt }";
    let kinds = assert_whole_on_its_sheet(
        "cell",
        "<table><tr><td><div class='cell'><div class='art'><p>first line</p></div></div></td>\
         </tr></table>",
        &format!("{ART} {css} .art {{ background: teal; border: 1pt solid navy }}"),
    );
    assert!(kinds.contains(&"rect") && kinds.contains(&"glyph"));
}

#[test]
fn positions_are_recorded_on_the_page_that_shows_them() {
    let doc = lay_out(
        "<div class='sheet'></div><div class='sheet'><div class='art' id='art'>\
         <h2 id='title'>Title</h2></div></div>",
        &format!("{ART} h2 {{ margin: 0; font-size: 8pt; string-set: section content() }}"),
        PAGE_H,
    );
    assert_eq!(doc.pages.len(), 2);
    for id in ["art", "title"] {
        let at = doc.element_positions[id];
        assert_eq!(at.page_idx, 1, "{id}");
        assert!(
            (at.y + 10.0).abs() < 0.03 && (at.x + 10.0).abs() < 0.03,
            "{at:?}"
        );
    }
    assert_eq!(
        doc.string_set_node_pages
            .values()
            .copied()
            .collect::<Vec<_>>(),
        [1]
    );
    assert_eq!(doc.outline.len(), 1);
    assert_eq!(doc.outline[0].page_idx, 1);
}

#[test]
fn a_footnote_called_in_the_artwork_lands_on_the_same_page() {
    let doc = lay_out(
        "<div class='sheet'></div><div class='sheet'><div class='art'><p>call<span class='fn'>\
         the note</span></p></div></div>",
        &format!("{ART} .fn {{ float: footnote }}"),
        PAGE_H,
    );
    assert_eq!(doc.pages.len(), 2);
    assert!(doc.pages[0].fragments.is_empty());
    let lowest = doc.pages[1]
        .fragments
        .iter()
        .filter_map(|f| match f {
            Fragment::Glyph(g) => Some(g.y),
            _ => None,
        })
        .fold(f32::MIN, f32::max);
    assert!(lowest > 80.0, "the note is at the foot of page 2: {lowest}");
}

/// The page is that of the place the container is painted at, after a
/// float's `clear` moved it.
#[test]
fn a_container_moved_by_clearance_takes_its_artwork_along() {
    let doc = lay_out(
        "<div class='f'></div><div class='c'><div class='band'></div></div>",
        ".f { float: left; width: 50pt; height: 100pt } \
         .c { clear: both; position: relative; height: 60pt; background: gold } \
         .band { position: absolute; left: 0; top: -8pt; width: 90pt; height: 20pt; \
         background: teal }",
        PAGE_H,
    );
    let bands: Vec<(usize, f32, f32)> = doc
        .pages
        .iter()
        .enumerate()
        .flat_map(|(i, p)| {
            p.fragments.iter().filter_map(move |f| match f {
                Fragment::Rect(r) if (r.w - 90.0).abs() < 0.01 => Some((i, r.y, r.h)),
                _ => None,
            })
        })
        .collect();
    let gold = doc
        .pages
        .iter()
        .enumerate()
        .find_map(|(i, p)| {
            p.fragments.iter().find_map(|f| match f {
                Fragment::Rect(r) if (r.h - 60.0).abs() < 0.01 => Some((i, r.y)),
                _ => None,
            })
        })
        .expect("the container");
    assert_eq!(bands.len(), 1, "{bands:?}");
    assert_eq!(bands[0].0, gold.0);
    assert!(
        (bands[0].1 - (gold.1 - 8.0)).abs() < 0.03,
        "{bands:?} vs {gold:?}"
    );
    assert!((bands[0].2 - 20.0).abs() < 0.01);
}

/// No line of divided artwork is cut: in columns, before a table and inside
/// padding, every line ends on the page it starts on, and none is lost.
#[test]
fn every_line_of_divided_artwork_ends_on_its_page() {
    let words = "one two three four five six seven eight nine ten eleven twelve ".repeat(6);
    let cases = [
        ("plain", format!("<p>{words}</p>"), ""),
        (
            "columns",
            format!("<div class='cols'><p>{words}{words}</p></div>"),
            ".cols { columns: 2; column-gap: 10pt }",
        ),
        (
            "padding and link",
            format!("<p class='pad'><a href='https://example.com/'>{words}</a></p>"),
            ".pad { padding: 3pt; background: gold }",
        ),
        (
            "lines, then a table",
            format!("<p>{words}</p><table><tr><td>row</td></tr><tr><td>row</td></tr></table>"),
            "td { padding: 0 } table { border-spacing: 0 }",
        ),
    ];
    for (name, inside, css) in cases {
        let html = format!("<div class='c'><div class='col'>{inside}</div></div>");
        let css = format!(
            ".c {{ position: relative; height: 150pt }} .col {{ position: absolute; top: 3pt; \
             left: 0; width: 120pt; line-height: 13pt }} {css}"
        );
        let cut = lay_out(&html, &css, PAGE_H);
        let tall = lay_out(&html, &css, 4000.0);
        let glyphs = |doc: &Document| -> Vec<(f32, f32)> {
            doc.pages
                .iter()
                .flat_map(|p| &p.fragments)
                .filter_map(|f| match f {
                    Fragment::Glyph(g) => Some((g.x, g.y)),
                    _ => None,
                })
                .collect()
        };
        assert!(cut.pages.len() > 1, "{name}");
        assert_eq!(glyphs(&cut).len(), glyphs(&tall).len(), "{name}");
        // A glyph fragment carries the top of its line.
        for (_, y) in glyphs(&cut) {
            assert!(y >= 0.0 && y + 13.0 < PAGE_H + 0.1, "{name}: {y}");
        }
        assert_eq!(
            cut.pages
                .iter()
                .flat_map(|p| &p.fragments)
                .filter(|f| matches!(f, Fragment::Link(_)))
                .count(),
            tall.pages[0]
                .fragments
                .iter()
                .filter(|f| matches!(f, Fragment::Link(_)))
                .count(),
            "{name}"
        );
    }
}

/// A clip around divided artwork goes on over the page boundary with it, so
/// the text in its blocks shows on the pages after the first one. The fourth
/// line would be cut at 100 pt; it and the fifth one start page 2.
#[test]
fn a_clip_around_divided_artwork_shows_its_text_on_every_page() {
    let html = "<div class='c'><div class='art'><p>a<br>b<br>c<br>d</p><p>e</p></div></div>";
    for clip in [
        "overflow: hidden",
        "overflow: hidden; border-radius: 1pt",
        "clip-path: inset(0)",
        "clip-path: polygon(0 0, 100% 0, 100% 100%, 0 100%)",
    ] {
        for paint in ["", "background: gold"] {
            let css = format!(
                ".c {{ position: relative; height: 190pt }} .art {{ position: absolute; left: 0; \
                 top: 55pt; width: 80pt; height: 65pt; line-height: 13pt; {clip}; {paint} }}"
            );
            let doc = lay_out(html, &css, PAGE_H);
            let mut shown = Vec::new();
            for (page_idx, page) in doc.pages.iter().enumerate() {
                let mut clips: Vec<(f32, f32)> = Vec::new();
                for f in &page.fragments {
                    match f {
                        Fragment::ClipBegin { y, h, .. }
                        | Fragment::ClipBeginInset { y, h, .. } => clips.push((*y, y + h)),
                        Fragment::ClipBeginPolygon { points, .. } => clips.push((
                            points.iter().map(|p| p.1).fold(f32::MAX, f32::min),
                            points.iter().map(|p| p.1).fold(f32::MIN, f32::max),
                        )),
                        Fragment::ClipEnd | Fragment::ClipPathEnd => {
                            clips.pop();
                        }
                        Fragment::Glyph(g) => {
                            assert!(!clips.is_empty(), "{clip}; {paint}: not clipped");
                            for (top, bottom) in &clips {
                                assert!(
                                    g.y > top - 0.05 && g.y + 13.0 < bottom + 0.05,
                                    "{clip}; {paint}: page {page_idx}, line at {} in {top}..{bottom}",
                                    g.y
                                );
                            }
                            shown.push((page_idx, g.y.round()));
                        }
                        _ => {}
                    }
                }
            }
            assert_eq!(
                shown,
                [(0, 55.0), (0, 68.0), (0, 81.0), (1, 0.0), (1, 13.0)],
                "{clip}; {paint}"
            );
        }
    }
}

/// The eighth of nine 13 pt lines would be cut at 100 pt and moves 9 pt down.
/// What is placed against the bottom of the artwork goes with that bottom,
/// what stands under the text goes with the text, the rest stays.
#[test]
fn boxes_follow_the_moved_lines_of_their_own_flow() {
    let lines = ["x"; 9].join("<br>");
    let html = format!(
        "<div class='c'><div class='art'><div class='back'></div><div class='top'></div>\
         <div class='foot'></div><p>{lines}</p><div class='after'></div></div></div>"
    );
    let css = ".c { position: relative; height: 180pt } \
               .art { position: absolute; left: 0; top: 0; width: 100pt; line-height: 13pt } \
               .art div { background: teal } \
               .back { position: absolute; inset: 0 } \
               .top { position: absolute; top: 60pt; left: 0; width: 41pt; height: 60pt } \
               .foot { position: absolute; bottom: 0; left: 0; width: 42pt; height: 5pt } \
               .after { width: 43pt; height: 6pt }";
    let doc = lay_out(&html, css, PAGE_H);
    let rects = |w: f32| -> Vec<(usize, f32, f32)> {
        doc.pages
            .iter()
            .enumerate()
            .flat_map(|(i, p)| {
                p.fragments.iter().filter_map(move |f| match f {
                    Fragment::Rect(r) if (r.w - w).abs() < 0.01 => {
                        Some((i, r.y.round(), r.h.round()))
                    }
                    _ => None,
                })
            })
            .collect()
    };
    assert_eq!(rects(100.0), [(0, 0.0, 100.0), (1, 0.0, 32.0)]);
    assert_eq!(rects(41.0), [(0, 60.0, 40.0), (1, 0.0, 20.0)]);
    assert_eq!(rects(42.0), [(1, 27.0, 5.0)]);
    assert_eq!(rects(43.0), [(1, 26.0, 6.0)]);
}

/// Divided artwork opens the pages it reaches, and shares them with the
/// flow where the flow has them too.
#[test]
fn a_part_below_the_container_shows_on_every_page_it_reaches() {
    let band = "<div class='c'><div class='band'></div></div>";
    let css = ".c { position: relative; height: 150pt } .band { position: absolute; left: 0; \
               top: 140pt; width: 90pt; height: 100pt; background: teal } .after { height: 90pt; \
               background: gold }";
    assert_eq!(lay_out(band, css, PAGE_H).pages.len(), 3);
    let doc = lay_out(&format!("{band}<div class='after'></div>"), css, PAGE_H);
    let teal: Vec<(f32, f32)> = doc
        .pages
        .iter()
        .flat_map(|p| {
            p.fragments.iter().filter_map(|f| match f {
                Fragment::Rect(r) if (r.w - 90.0).abs() < 0.01 => Some((r.y, r.h)),
                _ => None,
            })
        })
        .collect();
    assert_eq!(teal, [(40.0, 60.0), (0.0, 40.0)]);
}

//! Absolutely positioned artwork stays on the page of its containing block.
//!
//! An absolutely positioned box is out of flow (CSS 2.1 §9.3.1) and is
//! placed against its containing block (§10.1), so a band that hangs a few
//! millimetres over the page edge into the bleed is painted whole on the
//! page of that block, not cut at the page boundary.
//!
//! The assertions read the **emitted PDF**: a small interpreter follows the
//! graphics state of every page's content stream and reports each painted
//! area in millimetres from the top left corner of the trimmed page.

use otisk::{ColorProfile, Engine, LayoutQuery};

const PT_PER_MM: f32 = 72.0 / 25.4;

/// The page and sheet rules the examples share.
const SHEETS: &str = "
    * { box-sizing: border-box }
    body { margin: 0 }
    .sheet { position: relative; width: 120mm; height: 80mm }
    .sheet + .sheet { break-before: page }
";
const BLEED_4: &str = "@page { size: 120mm 80mm; margin: 0; bleed: 4mm }";
const NO_BLEED: &str = "@page { size: 120mm 80mm; margin: 0 }";

const TEAL: &str = "0 0.5019608 0.5019608 rg";
const NAVY: &str = "0 0 0.5019608 rg";
const OLIVE: &str = "0.5019608 0.5019608 0 rg";
const GOLD: &str = "1 0.84313726 0 rg";
const CRIMSON: &str = "0.8627451 0.078431375 0.23529412 rg";
const GRAY: &str = "0.5019608 0.5019608 0.5019608 rg";
const PLUM: &str = "0.8666667 0.627451 0.8666667 rg";

/// `x, y, width, height` in millimetres, y down from the top of the trim.
type Area = (f32, f32, f32, f32);

#[derive(Debug)]
enum Ink {
    /// A filled path with the colour operator that was in force.
    Fill(String),
    /// A named XObject (`/Im0 Do`).
    Image,
    /// One glyph; its area is a point on the baseline.
    Glyph,
}

#[derive(Debug)]
struct Painted {
    ink: Ink,
    area: Area,
}

#[derive(Debug)]
struct PdfPage {
    /// `[x0, y0, x1, y1]` in points.
    trim: [f32; 4],
    bleed: [f32; 4],
    painted: Vec<Painted>,
    /// Link rectangles, converted like the painted areas.
    links: Vec<Area>,
    content: String,
}

impl PdfPage {
    /// The areas filled with `colour`, in paint order.
    fn fills(&self, colour: &str) -> Vec<Area> {
        self.painted
            .iter()
            .filter(|p| matches!(&p.ink, Ink::Fill(c) if c == colour))
            .map(|p| p.area)
            .collect()
    }

    fn images(&self) -> Vec<Area> {
        self.painted
            .iter()
            .filter(|p| matches!(p.ink, Ink::Image))
            .map(|p| p.area)
            .collect()
    }

    fn glyphs(&self) -> Vec<Area> {
        self.painted
            .iter()
            .filter(|p| matches!(p.ink, Ink::Glyph))
            .map(|p| p.area)
            .collect()
    }
}

fn numbers(text: &str) -> Vec<f32> {
    text.split_whitespace()
        .map(|v| v.parse().expect("a number"))
        .collect()
}

/// The numbers of `/<key> [...]` in `dict`.
fn array(dict: &str, key: &str) -> Vec<f32> {
    let start = dict
        .find(&format!("/{key} ["))
        .unwrap_or_else(|| panic!("/{key} in {dict}"))
        + key.len()
        + 3;
    let len = dict[start..].find(']').expect("a closed array");
    numbers(&dict[start..start + len])
}

/// The bytes of indirect object `id`, up to its `endobj`.
fn object(pdf: &[u8], id: &str) -> Vec<u8> {
    let head = format!("\n{id} 0 obj\n").into_bytes();
    let start = pdf
        .windows(head.len())
        .position(|w| w == head)
        .unwrap_or_else(|| panic!("object {id}"))
        + head.len();
    let len = pdf[start..]
        .windows(7)
        .position(|w| w == b"\nendobj")
        .expect("endobj");
    pdf[start..start + len].to_vec()
}

fn inflated_stream(object: &[u8]) -> String {
    let start = object
        .windows(7)
        .position(|w| w == b"stream\n")
        .expect("a stream")
        + 7;
    let end = object
        .windows(10)
        .rposition(|w| w == b"\nendstream")
        .expect("endstream");
    let bytes = miniz_oxide::inflate::decompress_to_vec_zlib(&object[start..end])
        .expect("a zlib content stream");
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The object numbers in `/<key> [1 0 R 2 0 R]`, empty when absent.
fn references(dict: &str, key: &str) -> Vec<String> {
    let Some(at) = dict.find(&format!("/{key} [")) else {
        return Vec::new();
    };
    let list = &dict[at + key.len() + 3..];
    let list = &list[..list.find(']').expect("a closed array")];
    list.split(" 0 R")
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .collect()
}

fn pages(pdf: &[u8]) -> Vec<PdfPage> {
    let tree = String::from_utf8_lossy(&object(pdf, "2")).into_owned();
    references(&tree, "Kids")
        .iter()
        .map(|id| {
            let dict = String::from_utf8_lossy(&object(pdf, id)).into_owned();
            let box_of = |key: &str| -> [f32; 4] { array(&dict, key).try_into().expect("a box") };
            let trim = box_of("TrimBox");
            let bleed = if dict.contains("/BleedBox [") {
                box_of("BleedBox")
            } else {
                trim
            };
            let at = dict.find("/Contents ").expect("/Contents") + "/Contents ".len();
            let contents = dict[at..].split(' ').next().expect("a reference");
            let content = inflated_stream(&object(pdf, contents));
            let links = references(&dict, "Annots")
                .iter()
                .map(|annot| {
                    let annot = String::from_utf8_lossy(&object(pdf, annot)).into_owned();
                    let r = array(&annot, "Rect");
                    from_top_left(&trim, [r[0], r[1], r[2], r[3]])
                })
                .collect();
            PdfPage {
                painted: interpret(&content, &trim),
                trim,
                bleed,
                links,
                content,
            }
        })
        .collect()
}

/// `[x0, y0, x1, y1]` in PDF space as an [`Area`].
fn from_top_left(trim: &[f32; 4], b: [f32; 4]) -> Area {
    (
        (b[0] - trim[0]) / PT_PER_MM,
        (trim[3] - b[3]) / PT_PER_MM,
        (b[2] - b[0]) / PT_PER_MM,
        (b[3] - b[1]) / PT_PER_MM,
    )
}

type Matrix = [f32; 6];

fn concat(m: Matrix, ctm: Matrix) -> Matrix {
    [
        m[0] * ctm[0] + m[1] * ctm[2],
        m[0] * ctm[1] + m[1] * ctm[3],
        m[2] * ctm[0] + m[3] * ctm[2],
        m[2] * ctm[1] + m[3] * ctm[3],
        m[4] * ctm[0] + m[5] * ctm[2] + ctm[4],
        m[4] * ctm[1] + m[5] * ctm[3] + ctm[5],
    ]
}

fn bounds(points: &[(f32, f32)], ctm: Matrix) -> [f32; 4] {
    let mut b = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
    for &(x, y) in points {
        let px = x * ctm[0] + y * ctm[2] + ctm[4];
        let py = x * ctm[1] + y * ctm[3] + ctm[5];
        b = [b[0].min(px), b[1].min(py), b[2].max(px), b[3].max(py)];
    }
    b
}

/// Everything a content stream paints: filled paths, XObjects and glyphs.
fn interpret(content: &str, trim: &[f32; 4]) -> Vec<Painted> {
    let mut out = Vec::new();
    let mut ctm: Matrix = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    let mut colour = String::from("0 g");
    let mut space = String::new();
    let mut saved = Vec::new();
    let mut path: Vec<(f32, f32)> = Vec::new();
    for line in content.lines() {
        let line = line.trim();
        let Some((op, args)) = line.split_whitespace().next_back().map(|op| {
            let args = line[..line.len() - op.len()].trim();
            (op, args)
        }) else {
            continue;
        };
        match op {
            "q" => saved.push((ctm, colour.clone(), space.clone())),
            "Q" => (ctm, colour, space) = saved.pop().expect("balanced q/Q"),
            "cm" => ctm = concat(numbers(args).try_into().expect("a matrix"), ctm),
            "rg" | "g" | "k" => colour = line.to_owned(),
            "cs" => space = args.to_owned(),
            "scn" => colour = format!("{space} {line}"),
            "m" | "l" | "c" => {
                path.extend(
                    numbers(args)
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|&[x, y]| (x, y)),
                );
            }
            "re" => {
                let r = numbers(args);
                path.push((r[0], r[1]));
                path.push((r[0] + r[2], r[1] + r[3]));
            }
            "f" | "f*" => {
                out.push(Painted {
                    ink: Ink::Fill(colour.clone()),
                    area: from_top_left(trim, bounds(&path, ctm)),
                });
                path.clear();
            }
            "n" | "S" => path.clear(),
            "Do" => out.push(Painted {
                ink: Ink::Image,
                area: from_top_left(trim, bounds(&[(0.0, 0.0), (1.0, 1.0)], ctm)),
            }),
            "Tm" => {
                let m = numbers(args);
                out.push(Painted {
                    ink: Ink::Glyph,
                    area: from_top_left(trim, bounds(&[(m[4], m[5])], ctm)),
                });
            }
            _ => {}
        }
    }
    out
}

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.02
}

#[track_caller]
fn assert_area(got: Area, want: Area) {
    assert!(
        near(got.0, want.0) && near(got.1, want.1) && near(got.2, want.2) && near(got.3, want.3),
        "expected (x, y, w, h) = {want:?} mm, got {got:?}"
    );
}

/// `colour` is filled exactly once in the document, on `page`, over `want`.
#[track_caller]
fn assert_filled_once(pages: &[PdfPage], page: usize, colour: &str, want: Area) {
    for (i, p) in pages.iter().enumerate() {
        let fills = p.fills(colour);
        assert_eq!(
            fills.len(),
            usize::from(i == page),
            "page {}: fills of `{colour}`: {fills:?}",
            i + 1
        );
        if i == page {
            assert_area(fills[0], want);
        }
    }
}

/// The bounding box of the four navy border edges, all of them on `page`.
#[track_caller]
fn assert_border(pages: &[PdfPage], page: usize, want: Area) {
    for (i, p) in pages.iter().enumerate() {
        let edges = p.fills(NAVY);
        if i != page {
            assert!(edges.is_empty(), "page {}: {edges:?}", i + 1);
            continue;
        }
        assert_eq!(edges.len(), 4, "all four sides: {edges:?}");
        let x0 = edges.iter().map(|e| e.0).fold(f32::MAX, f32::min);
        let y0 = edges.iter().map(|e| e.1).fold(f32::MAX, f32::min);
        let x1 = edges.iter().map(|e| e.0 + e.2).fold(f32::MIN, f32::max);
        let y1 = edges.iter().map(|e| e.1 + e.3).fold(f32::MIN, f32::max);
        assert_area((x0, y0, x1 - x0, y1 - y0), want);
    }
}

fn render_with(engine: &Engine, html: &str, css: &str) -> Vec<PdfPage> {
    pages(&engine.render(html, css).expect("render").bytes)
}

fn render(html: &str, page_rule: &str) -> Vec<PdfPage> {
    let engine = Engine::builder().build().expect("engine");
    render_with(&engine, html, &format!("{SHEETS}{page_rule}"))
}

/// Where the layout report puts element `id`: one `(page, area)` per
/// fragment.
fn reported(html: &str, page_rule: &str, id: &str) -> Vec<(usize, Area)> {
    let report = Engine::builder()
        .build()
        .expect("engine")
        .layout_report(
            html,
            &format!("{SHEETS}{page_rule}"),
            &LayoutQuery::ids([id]),
        )
        .expect("report");
    report
        .element(id)
        .expect("the element")
        .fragments
        .iter()
        .map(|f| {
            let b = f.border_box;
            (
                f.page,
                (
                    b.x / PT_PER_MM,
                    b.y / PT_PER_MM,
                    b.width / PT_PER_MM,
                    b.height / PT_PER_MM,
                ),
            )
        })
        .collect()
}

/// The report puts `#art` on `page` only, over `want`.
#[track_caller]
fn assert_reported_once(html: &str, page_rule: &str, page: usize, want: Area) {
    let fragments = reported(html, page_rule, "art");
    assert_eq!(fragments.len(), 1, "one fragment: {fragments:?}");
    assert_eq!(fragments[0].0, page);
    assert_area(fragments[0].1, want);
}

const COVER: &str = "position:absolute; left:-4mm; top:-4mm; width:128mm; height:88mm; \
                     background:teal; border:2pt solid navy";

#[test]
fn a_cover_on_the_second_sheet_bleeds_on_all_sides_of_that_page() {
    let html = format!(
        r#"<section class="sheet"></section>
           <section class="sheet"><div id="art" style="{COVER}"></div></section>"#
    );
    let doc = render(&html, BLEED_4);
    assert_eq!(doc.len(), 2);
    let want = (-4.0, -4.0, 128.0, 88.0);
    assert_filled_once(&doc, 1, TEAL, want);
    assert_border(&doc, 1, want);
    assert_reported_once(&html, BLEED_4, 1, want);
}

#[test]
fn a_cover_on_a_single_sheet_adds_no_page() {
    let html = format!(r#"<section class="sheet"><div style="{COVER}"></div></section>"#);
    let doc = render(&html, BLEED_4);
    assert_eq!(doc.len(), 1);
    assert_filled_once(&doc, 0, TEAL, (-4.0, -4.0, 128.0, 88.0));
    assert_border(&doc, 0, (-4.0, -4.0, 128.0, 88.0));
}

#[test]
fn a_band_over_the_top_edge_is_not_moved_down_to_it() {
    let html = r#"<section class="sheet"></section>
        <section class="sheet"><div id="art" style="position:absolute; left:-4mm; top:-4mm;
        width:128mm; height:18mm; background:teal; border:2pt solid navy"></div></section>"#;
    let doc = render(html, BLEED_4);
    assert_eq!(doc.len(), 2);
    let want = (-4.0, -4.0, 128.0, 18.0);
    assert_filled_once(&doc, 1, TEAL, want);
    assert_border(&doc, 1, want);
    assert_reported_once(html, BLEED_4, 1, want);
}

#[test]
fn a_band_over_the_bottom_edge_leaves_the_next_page_alone() {
    let html = r#"<section class="sheet"><div id="art" style="position:absolute; left:-4mm;
        bottom:-4mm; width:128mm; height:22mm; background:olive"></div></section>
        <section class="sheet"></section>"#;
    let doc = render(html, BLEED_4);
    assert_eq!(doc.len(), 2);
    let want = (-4.0, 62.0, 128.0, 22.0);
    assert_filled_once(&doc, 0, OLIVE, want);
    assert_reported_once(html, BLEED_4, 0, want);
}

#[test]
fn a_child_with_text_and_a_link_goes_with_the_artwork() {
    let html = format!(
        r#"<section class="sheet"></section>
           <section class="sheet"><div style="{COVER}; border:0"><p id="art" style="margin:0;
           width:50mm; height:12mm; background:gold"><a href="https://example.com/">Spring
           list</a></p></div></section>"#
    );
    let doc = render(&html, BLEED_4);
    assert_eq!(doc.len(), 2);
    let want = (-4.0, -4.0, 50.0, 12.0);
    assert_filled_once(&doc, 1, GOLD, want);
    assert_reported_once(&html, BLEED_4, 1, want);

    assert!(doc[0].glyphs().is_empty(), "no text on page 1");
    let glyphs = doc[1].glyphs();
    assert!(glyphs.len() >= 10, "the text is set: {glyphs:?}");
    assert!(
        glyphs.iter().all(|g| g.1 > -4.0 && g.1 < 8.0),
        "every baseline is inside the gold block: {glyphs:?}"
    );
    assert!(doc[0].links.is_empty(), "no link on page 1");
    assert_eq!(doc[1].links.len(), 1);
    let link = doc[1].links[0];
    assert!(link.1 >= -4.1 && link.1 + link.3 <= 8.0, "{link:?}");
}

#[test]
fn artwork_larger_than_the_bleed_is_still_painted_once() {
    let html = format!(
        r#"<section class="sheet"></section>
           <section class="sheet"><div id="art" style="{COVER}; height:91mm"></div></section>"#
    );
    let doc = render(&html, BLEED_4);
    assert_eq!(doc.len(), 2);
    let want = (-4.0, -4.0, 128.0, 91.0);
    assert_filled_once(&doc, 1, TEAL, want);
    assert_border(&doc, 1, want);
    assert_reported_once(&html, BLEED_4, 1, want);
}

#[test]
fn one_inset_and_a_negative_margin_place_the_same_cover() {
    let html = r#"<section class="sheet"></section>
        <section class="sheet"><div id="art" style="position:absolute; top:-4mm;
        margin-left:-4mm; width:128mm; height:88mm; background:teal;
        border:2pt solid navy"></div></section>"#;
    let doc = render(html, BLEED_4);
    assert_eq!(doc.len(), 2);
    let want = (-4.0, -4.0, 128.0, 88.0);
    assert_filled_once(&doc, 1, TEAL, want);
    assert_border(&doc, 1, want);
    assert_reported_once(html, BLEED_4, 1, want);
}

#[test]
fn a_page_without_bleed_keeps_the_band_too() {
    let html = r#"<section class="sheet"></section>
        <section class="sheet"><div id="art" style="position:absolute; left:0; top:-6mm;
        width:120mm; height:20mm; background:teal"></div></section>"#;
    let doc = render(html, NO_BLEED);
    assert_eq!(doc.len(), 2);
    let want = (0.0, -6.0, 120.0, 20.0);
    assert_filled_once(&doc, 1, TEAL, want);
    assert_reported_once(html, NO_BLEED, 1, want);
}

#[test]
fn an_unpositioned_wrapper_changes_nothing() {
    let html = format!(
        r#"<section class="sheet"></section>
           <section class="sheet"><div style="height:15mm"><div id="art"
           style="{COVER}"></div></div></section>"#
    );
    let doc = render(&html, BLEED_4);
    assert_eq!(doc.len(), 2);
    let want = (-4.0, -4.0, 128.0, 88.0);
    assert_filled_once(&doc, 1, TEAL, want);
    assert_border(&doc, 1, want);
    assert_reported_once(&html, BLEED_4, 1, want);
}

#[test]
fn every_side_may_have_its_own_bleed() {
    let html = r#"<section class="sheet"><div style="position:absolute; left:-4mm; top:-3mm;
        width:126mm; height:88mm; background:teal"></div></section>"#;
    let doc = render(
        html,
        "@page { size: 120mm 80mm; margin: 0; bleed-top: 3mm; bleed-right: 2mm; \
         bleed-bottom: 5mm; bleed-left: 4mm }",
    );
    assert_eq!(doc.len(), 1);
    assert_filled_once(&doc, 0, TEAL, (-4.0, -3.0, 126.0, 88.0));
    let bleed = from_top_left(&doc[0].trim, doc[0].bleed);
    assert_area(bleed, (-4.0, -3.0, 126.0, 88.0));
}

/// A 1 × 1 px PNG.
const PIXEL: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAA\
                     DUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
const MARKED: &str = "@page { size: 120mm 80mm; margin: 0; bleed: 4mm; marks: crop cross }";

#[test]
fn a_picture_fills_the_bleed_inside_the_printers_marks() {
    let picture = format!(
        r#"<img src="{PIXEL}" style="position:absolute; left:-4mm; top:-4mm; width:128mm;
           height:88mm; object-fit:cover">"#
    );
    // `cover` scales the square pixel to the longer side and centres it.
    let want = (-4.0, -24.0, 128.0, 128.0);

    let doc = render(
        &format!(r#"<section class="sheet">{picture}</section>"#),
        MARKED,
    );
    assert_eq!(doc.len(), 1);
    assert_eq!(doc[0].images().len(), 1);
    assert_area(doc[0].images()[0], want);

    // The page boxes and everything the marks draw are those of an empty page.
    let empty = render(r#"<section class="sheet"></section>"#, MARKED);
    assert_eq!(empty[0].trim, doc[0].trim);
    assert_eq!(empty[0].bleed, doc[0].bleed);
    assert_area(
        from_top_left(&doc[0].trim, doc[0].bleed),
        (-4.0, -4.0, 128.0, 88.0),
    );
    let strokes = |p: &PdfPage| p.content.lines().filter(|l| l.trim() == "S").count();
    assert!(strokes(&empty[0]) > 0, "marks are drawn");
    assert_eq!(strokes(&empty[0]), strokes(&doc[0]));

    // The same picture on a second sheet stays off the first one.
    let doc = render(
        &format!(r#"<section class="sheet"></section><section class="sheet">{picture}</section>"#),
        MARKED,
    );
    assert_eq!(doc.len(), 2);
    assert!(doc[0].images().is_empty());
    assert_eq!(doc[1].images().len(), 1);
    assert_area(doc[1].images()[0], want);
}

#[test]
fn print_colours_reach_the_bleed_unconverted() {
    let engine = Engine::builder()
        .with_color_profile(ColorProfile::Fogra39)
        .build()
        .expect("engine");
    let sheet = |background: &str| {
        format!(
            r#"<section class="sheet"><div style="{COVER}; border:0;
               background-color:{background}"></div></section>"#
        )
    };
    let want = (-4.0, -4.0, 128.0, 88.0);

    let css = format!("{SHEETS}{BLEED_4}");
    let doc = render_with(&engine, &sheet("device-cmyk(0.7 0 0.4 0.1)"), &css);
    assert_eq!(doc.len(), 1);
    assert_filled_once(&doc, 0, "0.7 0 0.4 0.1 k", want);

    let css = format!(
        "@spot-color --orchard {{ ink-name: \"ORCHARD 7\"; tint: 1; \
         fallback: device-cmyk(0.2 0.9 0 0) }} {css}"
    );
    let bytes = engine
        .render(&sheet("spot-color(--orchard)"), &css)
        .expect("render")
        .bytes;
    let doc = pages(&bytes);
    assert_eq!(doc.len(), 1);
    let spot: Vec<Area> = doc[0]
        .painted
        .iter()
        .filter(|p| matches!(&p.ink, Ink::Fill(c) if c.ends_with("scn")))
        .map(|p| p.area)
        .collect();
    assert_eq!(spot.len(), 1, "one spot fill: {spot:?}");
    assert_area(spot[0], want);
    assert!(
        String::from_utf8_lossy(&bytes).contains("/ORCHARD#207"),
        "the ink keeps its name"
    );
}

const ARTICLE: &str = "position:relative; height:200mm";

#[test]
fn artwork_that_fits_the_bleed_stays_whole_in_a_container_over_several_pages() {
    let html = format!(
        r#"<article style="{ARTICLE}"><div id="art" style="position:absolute; left:10mm;
           top:76mm; width:30mm; height:7mm; background:crimson"></div></article>"#
    );
    let doc = render(&html, BLEED_4);
    let want = (10.0, 76.0, 30.0, 7.0);
    assert_filled_once(&doc, 0, CRIMSON, want);
    assert_reported_once(&html, BLEED_4, 0, want);
}

#[test]
fn artwork_that_fits_no_bleed_is_divided_like_the_content_around_it() {
    for (height, page_rule, below) in [(10.0, BLEED_4, 6.0), (7.0, NO_BLEED, 3.0)] {
        let html = format!(
            r#"<article style="{ARTICLE}"><div id="art" style="position:absolute; left:10mm;
               top:76mm; width:30mm; height:{height}mm; background:crimson"></div></article>"#
        );
        let doc = render(&html, page_rule);
        assert_eq!(doc.len(), 2);
        assert_eq!(doc[0].fills(CRIMSON).len(), 1);
        assert_eq!(doc[1].fills(CRIMSON).len(), 1);
        let (first, second) = ((10.0, 76.0, 30.0, 4.0), (10.0, 0.0, 30.0, below));
        assert_area(doc[0].fills(CRIMSON)[0], first);
        assert_area(doc[1].fills(CRIMSON)[0], second);

        let fragments = reported(&html, page_rule, "art");
        assert_eq!(fragments.len(), 2, "{fragments:?}");
        assert_eq!((fragments[0].0, fragments[1].0), (0, 1));
        assert_area(fragments[0].1, first);
        assert_area(fragments[1].1, second);
    }
}

#[test]
fn artwork_above_a_tall_container_goes_to_the_page_the_container_starts_on() {
    let html = format!(
        r#"<section class="sheet"></section>
           <article style="{ARTICLE}; break-before:page"><div id="art" style="position:absolute;
           left:-4mm; top:-4mm; width:128mm; height:20mm; background:teal"></div></article>"#
    );
    let doc = render(&html, BLEED_4);
    let want = (-4.0, -4.0, 128.0, 20.0);
    assert_filled_once(&doc, 1, TEAL, want);
    assert_reported_once(&html, BLEED_4, 1, want);
}

#[test]
fn the_top_edge_picks_the_page_even_where_the_margin_before_has_room() {
    let rule = "@page { size: 120mm 80mm; margin: 12mm; bleed: 3mm }";
    let html = r#"<article style="position:relative; height:100mm"><div id="art"
        style="position:absolute; left:0; top:58mm; width:25mm; height:6mm;
        background:crimson"></div></article>"#;
    let doc = render(html, rule);
    assert_eq!(doc.len(), 2);
    let want = (12.0, 14.0, 25.0, 6.0);
    assert_filled_once(&doc, 1, CRIMSON, want);
    assert_reported_once(html, rule, 1, want);
}

#[test]
fn content_after_the_container_stands_where_it_would_without_the_artwork() {
    let gray = |art: &str| {
        let html = format!(
            r#"<article style="{ARTICLE}">{art}</article>
               <div style="height:9mm; background:gray"></div>"#
        );
        let doc = render(&html, BLEED_4);
        let fills: Vec<Vec<Area>> = doc.iter().map(|p| p.fills(GRAY)).collect();
        (doc.len(), fills)
    };
    let with = gray(
        r#"<div style="position:absolute; left:10mm; top:76mm; width:30mm; height:10mm;
           background:crimson"></div>"#,
    );
    assert_eq!(with, gray(""));
    assert_eq!(with.0, 3);
    assert_area(with.1[2][0], (0.0, 40.0, 120.0, 9.0));
}

#[test]
fn a_tall_block_in_the_flow_still_breaks_over_pages() {
    let doc = render(
        r#"<div style="height:190mm; background:plum"></div>"#,
        BLEED_4,
    );
    let areas: Vec<Vec<Area>> = doc.iter().map(|p| p.fills(PLUM)).collect();
    assert_eq!(areas.len(), 3);
    for (page, height) in areas.iter().zip([80.0, 80.0, 30.0]) {
        assert_eq!(page.len(), 1);
        assert_area(page[0], (0.0, 0.0, 120.0, height));
    }
}

/// A forced break leaves a container a hair below the page top (the
/// engine's own offset, not the author's), so a cover that touches the
/// bleed edge on all four sides still fits it.
#[test]
fn a_cover_on_a_chapter_over_several_pages_touches_the_bleed_edge() {
    let html = format!(
        r#"<section class="sheet"></section>
           <article style="{ARTICLE}; break-before:page"><div id="art"
           style="{COVER}"></div></article>"#
    );
    let doc = render(&html, BLEED_4);
    let want = (-4.0, -4.0, 128.0, 88.0);
    assert_filled_once(&doc, 1, TEAL, want);
    assert_border(&doc, 1, want);
    assert_reported_once(&html, BLEED_4, 1, want);
}

/// The bleed, size and margins that count are those of the page itself.
#[test]
fn the_fit_is_measured_on_the_page_the_artwork_lands_on() {
    let html = |page: &str| {
        format!(
            r#"<section class="sheet"></section>
               <article style="{ARTICLE}; break-before:page; {page}"><div style="position:absolute;
               left:10mm; top:76mm; width:30mm; height:7mm; background:crimson"></div></article>"#
        )
    };
    // Bleed on the first page only: page 2 has none, so the box is divided.
    let first_only = format!("{NO_BLEED} @page :first {{ bleed: 4mm }}");
    let doc = render(&html(""), &first_only);
    assert_eq!(doc[1].fills(CRIMSON).len(), 1);
    assert_area(doc[1].fills(CRIMSON)[0], (10.0, 76.0, 30.0, 4.0));
    assert_eq!(doc[2].fills(CRIMSON).len(), 1);

    // Bleed on the named page the container is on.
    let named = format!("{NO_BLEED} @page chapter {{ bleed: 4mm }}");
    let doc = render(&html("page: chapter"), &named);
    assert_filled_once(&doc, 1, CRIMSON, (10.0, 76.0, 30.0, 7.0));

    // Page 1 has a wider top margin, so its content sits 5 mm lower and the
    // same box ends past the bleed there.
    let html = format!(
        r#"<article style="{ARTICLE}"><div style="position:absolute; left:10mm; top:76mm;
           width:30mm; height:7mm; background:crimson"></div></article>"#
    );
    let lower_first = format!("{BLEED_4} @page :first {{ margin-top: 5mm }}");
    let doc = render(&html, &lower_first);
    assert_eq!(doc[0].fills(CRIMSON).len(), 1);
    assert_area(doc[0].fills(CRIMSON)[0], (10.0, 81.0, 30.0, 4.0));
    assert_eq!(doc[1].fills(CRIMSON).len(), 1);
}

/// Artwork that runs past the end of its container is divided and opens
/// every page it reaches.
#[test]
fn divided_artwork_opens_the_pages_below_its_container() {
    let html = format!(
        r#"<article style="{ARTICLE}"><div style="position:absolute; left:10mm; top:190mm;
           width:30mm; height:70mm; background:crimson"></div></article>"#
    );
    let doc = render(&html, BLEED_4);
    assert_eq!(doc.len(), 4);
    assert_area(doc[2].fills(CRIMSON)[0], (10.0, 30.0, 30.0, 50.0));
    assert_area(doc[3].fills(CRIMSON)[0], (10.0, 0.0, 30.0, 20.0));
}

#[test]
fn divided_artwork_leaves_the_flow_after_its_container_in_place() {
    let page = |art: &str| {
        let html = format!(
            r#"<article style="position:relative; height:150mm">{art}</article>
               <div style="height:40mm; background:gray"></div>"#
        );
        render(&html, NO_BLEED)
    };
    let doc = page(
        r#"<div style="position:absolute; left:10mm; top:140mm; width:30mm; height:200mm;
           background:crimson"></div>"#,
    );
    assert_eq!(doc.len(), 5);
    let heights: Vec<Vec<f32>> = doc
        .iter()
        .map(|p| p.fills(CRIMSON).iter().map(|a| a.3.round()).collect())
        .collect();
    assert_eq!(
        heights,
        [vec![], vec![20.0], vec![80.0], vec![80.0], vec![20.0]]
    );
    // 40 mm do not fit under the container, so the block starts page 3,
    // with the artwork as without it.
    let alone = page("");
    assert_eq!(alone.len(), 3);
    let want = (0.0, 0.0, 120.0, 40.0);
    assert_filled_once(&alone, 2, GRAY, want);
    assert_filled_once(&doc, 2, GRAY, want);
}

/// `count` text rows, one letter each.
fn rows(count: usize) -> String {
    vec!["x"; count].join("<br>")
}

/// The baselines of the rows on every page, in millimetres. Each row of
/// `line` mm lies on the page with its whole height.
#[track_caller]
fn row_baselines(doc: &[PdfPage], line: f32) -> Vec<Vec<f32>> {
    doc.iter()
        .map(|p| {
            let ys: Vec<f32> = p.glyphs().iter().map(|g| g.1).collect();
            for y in &ys {
                // The engine sets the baseline one ascent of the 12 pt font
                // below the top of the line.
                let top = y - 4.525;
                assert!(
                    top > -0.02 && top + line < 80.02,
                    "a row is cut by the page edge: {ys:?}"
                );
            }
            assert!(
                ys.windows(2).all(|w| near(w[1] - w[0], line)),
                "rows keep their distance: {ys:?}"
            );
            ys
        })
        .collect()
}

#[test]
fn a_column_without_a_positioned_ancestor_is_readable_to_its_last_row() {
    let html = format!(
        r#"<div style="height:100mm"></div><div style="position:absolute; left:10mm; top:0;
           width:30mm; line-height:10mm">{}</div>"#,
        rows(20)
    );
    let doc = render(&html, NO_BLEED);
    let counts: Vec<usize> = row_baselines(&doc, 10.0).iter().map(Vec::len).collect();
    assert_eq!(counts, [8, 8, 4]);
}

#[test]
fn a_column_past_the_end_of_its_container_is_readable_to_its_last_row() {
    let html = format!(
        r#"<div style="position:relative; height:100mm"><div style="position:absolute; left:10mm;
           top:90mm; width:30mm; line-height:10mm">{}</div></div>"#,
        rows(15)
    );
    let doc = render(&html, NO_BLEED);
    let counts: Vec<usize> = row_baselines(&doc, 10.0).iter().map(Vec::len).collect();
    assert_eq!(counts, [0, 7, 8]);
}

/// A row that a page boundary would cut starts the next page, and the rows
/// and backgrounds below it follow; the flow beside the column does not.
#[test]
fn no_row_of_divided_artwork_is_cut_by_the_page_edge() {
    let paragraphs = format!(
        r#"<p style="margin:0; background:gold">{}</p><p style="margin:0; background:olive">x</p>"#,
        rows(12)
    );
    let html = format!(
        r#"<div style="position:relative; height:100mm; background:gray"><div
           style="position:absolute; left:10mm; top:0; width:30mm;
           line-height:7mm">{paragraphs}</div></div>"#
    );
    let doc = render(&html, NO_BLEED);
    let counts: Vec<usize> = row_baselines(&doc, 7.0).iter().map(Vec::len).collect();
    assert_eq!(counts, [11, 2]);
    // The gold block reaches over the page edge to its moved last row.
    assert_area(doc[0].fills(GOLD)[0], (10.0, 0.0, 30.0, 80.0));
    assert_area(doc[1].fills(GOLD)[0], (10.0, 0.0, 30.0, 7.0));
    assert_area(doc[1].fills(OLIVE)[0], (10.0, 7.0, 30.0, 7.0));
    assert_area(doc[1].fills(GRAY)[0], (0.0, 0.0, 120.0, 20.0));
}

/// The author gave the height, so a moved row uses the room the column has
/// left and opens no page.
#[test]
fn a_moved_row_does_not_lengthen_a_column_of_a_given_height() {
    for height in ["bottom:0", "height:160mm"] {
        let html = format!(
            r#"<div style="position:relative; height:160mm"><div style="position:absolute;
               left:0; top:0; {height}; width:30mm; line-height:7mm;
               background:gold">{}</div></div>"#,
            rows(22)
        );
        let doc = render(&html, NO_BLEED);
        let counts: Vec<usize> = row_baselines(&doc, 7.0).iter().map(Vec::len).collect();
        assert_eq!(counts, [11, 11], "{height}");
        for page in &doc {
            assert_eq!(page.fills(GOLD).len(), 1);
            assert_area(page.fills(GOLD)[0], (0.0, 0.0, 30.0, 80.0));
        }
    }
}

/// A box that hides what runs over it would hide the moved row, which it
/// showed before: it grows by what the row needs.
#[test]
fn a_moved_row_stays_visible_in_a_box_that_clips() {
    let html = format!(
        r#"<div style="position:relative; height:100mm"><div style="position:absolute; left:0;
           top:0; height:84mm; overflow:hidden; width:30mm; line-height:7mm;
           background:gold">{}</div></div>"#,
        rows(12)
    );
    let doc = render(&html, NO_BLEED);
    let counts: Vec<usize> = row_baselines(&doc, 7.0).iter().map(Vec::len).collect();
    assert_eq!(counts, [11, 1]);
    assert_area(doc[1].fills(GOLD)[0], (0.0, 0.0, 30.0, 7.0));
}

/// Only the text's own boxes follow a moved row: a picture and a disc beside
/// it keep their size and place.
#[test]
fn what_stands_beside_a_moved_row_keeps_its_size_and_place() {
    let disc = "width:30mm; height:30mm; border-radius:15mm; background:crimson";
    let text = rows(6);
    let beside = [
        format!(
            r#"<div style="display:flex"><img src="{PIXEL}" style="width:30mm; height:30mm;
               flex:none"><div style="{disc}; flex:none"></div><div style="background:gold;
               flex:1; align-self:flex-start">{text}</div></div>"#
        ),
        format!(
            r#"<div style="float:left; width:30mm"><img src="{PIXEL}" style="display:block;
               width:30mm; height:30mm"></div><div style="float:left; {disc}"></div><div
               style="margin-left:60mm; background:gold">{text}</div>"#
        ),
    ];
    for inside in beside {
        let html = format!(
            r#"<div style="position:relative; height:160mm"><div style="position:absolute; left:0;
               top:48mm; width:100mm; line-height:7mm">{inside}</div></div>"#
        );
        let doc = render(&html, NO_BLEED);
        assert_eq!(doc.len(), 2);
        let counts: Vec<usize> = row_baselines(&doc, 7.0).iter().map(Vec::len).collect();
        assert_eq!(counts, [4, 2], "the fifth row starts at 76 mm: {inside}");
        assert_eq!(doc[0].images().len(), 1);
        assert_area(doc[0].images()[0], (0.0, 48.0, 30.0, 30.0));
        assert!(doc[1].images().is_empty());
        assert_filled_once(&doc, 0, CRIMSON, (30.0, 48.0, 30.0, 30.0));
        assert_area(doc[1].fills(GOLD)[0], (60.0, 0.0, 40.0, 14.0));
    }
}

/// A row over the end of the content area shows whole in the page margin;
/// only the edge of the sheet would cut it.
#[test]
fn a_row_that_shows_whole_in_the_page_margin_stays() {
    let baseline = |margin: f32, top: f32| {
        let html = format!(
            r#"<div style="position:relative; height:100mm; background:gray"><div
               style="position:absolute; left:0; top:{top}mm; line-height:7mm">x</div></div>"#
        );
        let rule = format!("@page {{ size: 120mm 80mm; margin: {margin}mm }}");
        let doc = render(&html, &rule);
        assert_eq!(doc.len(), 2);
        doc.iter()
            .map(|p| p.glyphs().iter().map(|g| g.1 - 4.525).collect::<Vec<_>>())
            .collect::<Vec<_>>()
    };
    let shown = baseline(12.0, 53.0);
    assert!(near(shown[0][0], 65.0) && shown[1].is_empty(), "{shown:?}");
    let moved = baseline(2.0, 74.0);
    assert!(moved[0].is_empty() && near(moved[1][0], 2.0), "{moved:?}");
}

/// The note stands at the foot of the page its call is painted on.
#[test]
fn a_footnote_called_in_kept_artwork_is_on_the_page_of_its_call() {
    let rule = "@page { size: 120mm 80mm; margin: 12mm; bleed: 3mm }";
    let note = r#"<p style="margin:0">x<span style="float:footnote">y</span></p>"#;
    // The second row starts below the content area of page 1, in its margin.
    let html = format!(
        r#"<div style="position:relative; height:100mm; background:gray"><div
           style="position:absolute; left:0; top:53mm; line-height:7mm"><p
           style="margin:0">x</p>{note}</div></div>"#
    );
    let doc = render(&html, rule);
    assert_eq!(doc.len(), 2);
    assert!(doc[0].glyphs().len() >= 4, "{:?}", doc[0].glyphs());
    assert!(doc[1].glyphs().is_empty(), "{:?}", doc[1].glyphs());

    // The artwork hangs over the top of the page its container starts on.
    let html = format!(
        r#"<div style="height:20mm"></div><div style="position:relative; height:100mm;
           break-before:page"><div style="position:absolute; left:0; top:-10mm;
           line-height:7mm">{note}</div></div>"#
    );
    let doc = render(&html, rule);
    assert!(doc[0].glyphs().is_empty(), "{:?}", doc[0].glyphs());
    assert!(doc[1].glyphs().len() >= 3, "{:?}", doc[1].glyphs());
}

/// In a table cell on one page the artwork stays there, and the text that
/// runs past the page goes on to the next one.
#[test]
fn a_column_in_a_table_cell_goes_on_to_the_next_page() {
    let table = |text: &str, style: &str| {
        format!(
            r#"<table style="border-spacing:0"><tr><td style="position:relative; padding:0;
               width:100mm; height:30mm"><p style="margin:0">cell</p><div
               style="position:absolute; left:10mm; top:0; width:30mm;
               background:gold; {style}">{text}</div></td></tr></table>"#
        )
    };
    for page_rule in [NO_BLEED, BLEED_4] {
        let doc = render(
            &table(&rows(15), "line-height:10mm; height:150mm"),
            page_rule,
        );
        assert_eq!(doc.len(), 2);
        let rows_on = |p: &PdfPage| p.glyphs().iter().filter(|g| g.0 >= 9.9).count();
        assert_eq!([rows_on(&doc[0]), rows_on(&doc[1])], [8, 7]);
        assert_filled_once(&doc, 0, GOLD, (10.0, 0.0, 30.0, 150.0));

        // 7 mm rows: the twelfth would be cut at 80 mm.
        let doc = render(&table(&rows(15), "line-height:7mm"), page_rule);
        assert_eq!(doc.len(), 2);
        assert_eq!([rows_on(&doc[0]), rows_on(&doc[1])], [11, 4]);
        let first = doc[1].glyphs()[0].1;
        assert!(
            first > 3.5 && first < 7.0,
            "a whole row at the top: {first}"
        );
    }
    // Artwork that only hangs over the edges stays whole with its text.
    let doc = render(
        &table(
            "x",
            "line-height:10mm; top:-4mm; left:-4mm; width:128mm; height:88mm",
        ),
        BLEED_4,
    );
    assert_eq!(doc.len(), 1);
    assert_filled_once(&doc, 0, GOLD, (-4.0, -4.0, 128.0, 88.0));
}

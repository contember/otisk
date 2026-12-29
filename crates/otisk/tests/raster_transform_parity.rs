//! The raster preview and the PDF agree on transformed content.
//!
//! Every fixture in `tests/fixtures/raster_transform/` is rendered twice:
//! by the raster preview, and to PDF, which pdfium reads back at the same
//! scale. Both rasters are classified by colour (see [`Class`]) and, per
//! class, the test compares the envelope (bounding box), the centroid and
//! the pixel count. The two rasterisers anti-alias differently, so the bar
//! is a small tolerance on each, not pixel identity.
//!
//! ```sh
//! DYLD_LIBRARY_PATH=$HOME/.cache/pdfium/lib \
//!   cargo test -p otisk --features raster-preview,visual_regression \
//!   --test raster_transform_parity -- --nocapture
//! ```
//!
//! Without pdfium the comparison is skipped with a warning (the
//! `visual_regression` harness's policy); the analytic tests at the bottom
//! still run, checking the preview against geometry computed from the CSS.
//!
//! Set `OTISK_PARITY_DUMP=<dir>` to write each fixture's two rasters there
//! as `<name>.preview.png` and `<name>.pdf.png`.

#![cfg(feature = "raster-preview")]

use std::path::PathBuf;

use otisk::{Engine, InMemoryResolver};

/// Pixels per point. 2 px/pt (144 dpi) is a typical on-screen preview.
const SCALE: f32 = 2.0;

const FIXTURES: &[&str] = &[
    "rotate_box",
    "rotate_photo_clip",
    "rotate_text",
    "nested_rotate_scale",
    "opacity_rotate",
    "opacity_nested",
    "mask_rotate",
    "blend_rotate",
    "skew_matrix",
    "rounded_shadow_rotate",
    "gradient_rotate",
    "tiled_background_rotate",
    "clip_path_rotate",
    "transform_back_into_clip",
];

fn fixture_source(name: &str, ext: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/raster_transform")
        .join(format!("{name}.{ext}"));
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

fn engine() -> Engine {
    let mut resolver = InMemoryResolver::new();
    resolver.add("photo.png", photo_png());
    resolver.add("halves.png", halves_png());
    Engine::builder()
        .with_asset_resolver(Box::new(resolver))
        .build()
        .expect("engine builds")
}

/// One straight-RGBA raster.
struct Raster {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

fn preview(engine: &Engine, name: &str) -> Raster {
    let html = fixture_source(name, "html");
    let css = fixture_source(name, "css");
    let page = engine
        .render_page_rgba_bounded_with_failure_diagnostics(&html, &css, 0, SCALE, u64::MAX)
        .map(|p| p.page)
        .unwrap_or_else(|e| panic!("{name}: preview fails: {:?}", e.error));
    Raster {
        width: page.width_px,
        height: page.height_px,
        rgba: page.rgba,
    }
}

// ---------------------------------------------------------------------------
// Colour classes and their geometry
// ---------------------------------------------------------------------------

/// What a pixel is, by its dominant channel. Wide margins, so a colour
/// that went through either rasteriser (or a 50 % opacity) still lands in
/// its class, and anti-aliased edge pixels mostly fall out of all of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    Red,
    Green,
    Blue,
    Dark,
}

#[cfg(feature = "visual_regression")]
const CLASSES: [Class; 4] = [Class::Red, Class::Green, Class::Blue, Class::Dark];

fn classify(p: &[u8]) -> Option<Class> {
    let (r, g, b) = (i32::from(p[0]), i32::from(p[1]), i32::from(p[2]));
    if r.max(g).max(b) < 90 {
        Some(Class::Dark)
    } else if r - g.max(b) > 60 {
        Some(Class::Red)
    } else if b - r.max(g) > 60 {
        Some(Class::Blue)
    } else if g - r.max(b) > 50 {
        Some(Class::Green)
    } else {
        None
    }
}

/// Envelope, centroid and area of one class, in device pixels.
#[derive(Clone, Copy, Debug)]
struct Geometry {
    count: usize,
    min_x: u32,
    min_y: u32,
    max_x: u32,
    max_y: u32,
    cx: f64,
    cy: f64,
}

fn geometry(r: &Raster, class: Class) -> Option<Geometry> {
    let mut g = Geometry {
        count: 0,
        min_x: u32::MAX,
        min_y: u32::MAX,
        max_x: 0,
        max_y: 0,
        cx: 0.0,
        cy: 0.0,
    };
    for y in 0..r.height {
        for x in 0..r.width {
            let i = ((y * r.width + x) * 4) as usize;
            if classify(&r.rgba[i..i + 4]) != Some(class) {
                continue;
            }
            g.count += 1;
            g.min_x = g.min_x.min(x);
            g.min_y = g.min_y.min(y);
            g.max_x = g.max_x.max(x);
            g.max_y = g.max_y.max(y);
            g.cx += f64::from(x);
            g.cy += f64::from(y);
        }
    }
    // A handful of stray anti-aliasing pixels is not a shape.
    if g.count < 40 {
        return None;
    }
    g.cx /= g.count as f64;
    g.cy /= g.count as f64;
    Some(g)
}

/// How far apart two measurements of one class are.
#[derive(Debug)]
#[cfg(feature = "visual_regression")]
struct Delta {
    /// Largest difference of any envelope edge, px.
    edge: f64,
    /// Distance between the centroids, px.
    centroid: f64,
    /// `|count_a - count_b| / max(count)`.
    area: f64,
}

#[cfg(feature = "visual_regression")]
fn delta(a: &Geometry, b: &Geometry) -> Delta {
    let edge = [
        f64::from(a.min_x) - f64::from(b.min_x),
        f64::from(a.min_y) - f64::from(b.min_y),
        f64::from(a.max_x) - f64::from(b.max_x),
        f64::from(a.max_y) - f64::from(b.max_y),
    ]
    .into_iter()
    .map(f64::abs)
    .fold(0.0, f64::max);
    let centroid = ((a.cx - b.cx).powi(2) + (a.cy - b.cy).powi(2)).sqrt();
    let area = (a.count as f64 - b.count as f64).abs() / a.count.max(b.count) as f64;
    Delta {
        edge,
        centroid,
        area,
    }
}

/// The tolerances, at [`SCALE`] = 2 px/pt. An envelope edge is decided by
/// the outermost pixel of a class, which is where the two anti-aliasers
/// differ most, so it gets the widest margin.
const MAX_EDGE_PX: f64 = 3.0;
const MAX_CENTROID_PX: f64 = 1.5;
const MAX_AREA_RATIO: f64 = 0.04;

// ---------------------------------------------------------------------------
// The comparison against pdfium
// ---------------------------------------------------------------------------

#[cfg(feature = "visual_regression")]
fn pdf_raster(pdfium: &pdfium_render::prelude::Pdfium, engine: &Engine, name: &str) -> Raster {
    use pdfium_render::prelude::*;
    let html = fixture_source(name, "html");
    let css = fixture_source(name, "css");
    let pdf = engine
        .render(&html, &css)
        .unwrap_or_else(|e| panic!("{name}: PDF render fails: {e}"))
        .bytes;
    let doc = pdfium
        .load_pdf_from_byte_slice(&pdf, None)
        .unwrap_or_else(|e| panic!("{name}: pdfium cannot load the PDF: {e:?}"));
    let image = doc
        .pages()
        .get(0)
        .expect("page 0")
        .render_with_config(&PdfRenderConfig::new().scale_page_by_factor(SCALE))
        .expect("pdfium renders page 0")
        .as_image()
        .expect("pdfium bitmap to image")
        .into_rgba8();
    Raster {
        width: image.width(),
        height: image.height(),
        rgba: image.into_raw(),
    }
}

/// The preview and the PDF put every colour class in the same place.
///
/// One `#[test]` for the whole corpus because pdfium binds once per
/// process. Prints one line per fixture and class, so a run shows the
/// measured parity, not just a pass.
#[cfg(feature = "visual_regression")]
#[test]
fn preview_matches_pdf_for_every_transform_fixture() {
    use pdfium_render::prelude::*;

    let pdfium = match Pdfium::bind_to_library(Pdfium::pdfium_platform_library_name_at_path("./"))
        .or_else(|_| Pdfium::bind_to_system_library())
        .map(Pdfium::new)
    {
        Ok(p) => p,
        Err(e) => {
            eprintln!("pdfium unavailable ({e:?}); skipping the PDF comparison");
            return;
        }
    };
    let engine = engine();
    let dump = std::env::var_os("OTISK_PARITY_DUMP").map(PathBuf::from);
    let mut failures = Vec::new();
    for name in FIXTURES {
        let ours = preview(&engine, name);
        let theirs = pdf_raster(&pdfium, &engine, name);
        if let Some(dir) = &dump {
            std::fs::create_dir_all(dir).expect("create dump dir");
            write_png(&dir.join(format!("{name}.preview.png")), &ours);
            write_png(&dir.join(format!("{name}.pdf.png")), &theirs);
        }
        assert_eq!(
            (ours.width, ours.height),
            (theirs.width, theirs.height),
            "{name}: the two rasters must be the same page",
        );
        for class in CLASSES {
            match (geometry(&ours, class), geometry(&theirs, class)) {
                (None, None) => {}
                (Some(a), Some(b)) => {
                    let d = delta(&a, &b);
                    println!(
                        "[parity] {name:<22} {class:<5?} edge {:>4.1} px  centroid {:>5.2} px  \
                         area {:>5.2} %  ({} px)",
                        d.edge,
                        d.centroid,
                        d.area * 100.0,
                        b.count,
                    );
                    if d.edge > MAX_EDGE_PX
                        || d.centroid > MAX_CENTROID_PX
                        || d.area > MAX_AREA_RATIO
                    {
                        failures.push(format!(
                            "{name} {class:?}: {d:?}\n  preview {a:?}\n  pdf     {b:?}"
                        ));
                    }
                }
                (a, b) => failures.push(format!(
                    "{name} {class:?}: present in only one raster\n  preview {a:?}\n  pdf     {b:?}"
                )),
            }
        }
    }
    assert!(
        failures.is_empty(),
        "the preview and the PDF disagree:\n{}",
        failures.join("\n")
    );
}

// ---------------------------------------------------------------------------
// Analytic checks (no pdfium needed)
// ---------------------------------------------------------------------------

/// The envelope of a `w` x `h` box rotated by `deg` about its centre
/// `(cx, cy)`, in points: `(min_x, min_y, max_x, max_y)`.
fn rotated_envelope(cx: f64, cy: f64, w: f64, h: f64, deg: f64) -> (f64, f64, f64, f64) {
    let (s, c) = deg.to_radians().sin_cos();
    let hw = (w / 2.0 * c).abs() + (h / 2.0 * s).abs();
    let hh = (w / 2.0 * s).abs() + (h / 2.0 * c).abs();
    (cx - hw, cy - hh, cx + hw, cy + hh)
}

fn assert_envelope(
    name: &str,
    g: &Geometry,
    expected_pt: (f64, f64, f64, f64),
    centre_pt: (f64, f64),
) {
    let s = f64::from(SCALE);
    let (x0, y0, x1, y1) = expected_pt;
    let edges = [
        (f64::from(g.min_x), x0 * s),
        (f64::from(g.min_y), y0 * s),
        (f64::from(g.max_x) + 1.0, x1 * s),
        (f64::from(g.max_y) + 1.0, y1 * s),
    ];
    for (got, want) in edges {
        assert!(
            (got - want).abs() <= MAX_EDGE_PX,
            "{name}: envelope edge at {got} px, expected {want:.1} px ({g:?})",
        );
    }
    let (cx, cy) = (centre_pt.0 * s, centre_pt.1 * s);
    let off = ((g.cx + 0.5 - cx).powi(2) + (g.cy + 0.5 - cy).powi(2)).sqrt();
    assert!(
        off <= MAX_CENTROID_PX,
        "{name}: centroid {:.1},{:.1} px, expected {cx:.1},{cy:.1} px",
        g.cx,
        g.cy
    );
}

/// A rotated box lands where `rotate(30deg)` about its centre puts it, and
/// the unrotated reference box beside it is untouched.
#[test]
fn rotated_box_lands_on_its_rotated_envelope() {
    let r = preview(&engine(), "rotate_box");
    let red = geometry(&r, Class::Red).expect("the rotated box paints");
    assert_envelope(
        "rotate_box red",
        &red,
        rotated_envelope(230.0, 140.0, 160.0, 80.0, 30.0),
        (230.0, 140.0),
    );
    // A rotated rectangle keeps its area.
    let area = red.count as f64 / f64::from(SCALE).powi(2);
    assert!(
        (area - 160.0 * 80.0).abs() / (160.0 * 80.0) < MAX_AREA_RATIO,
        "rotate_box: {area:.0} pt² painted, expected 12800",
    );
    let blue = geometry(&r, Class::Blue).expect("the reference box paints");
    assert_envelope(
        "rotate_box blue",
        &blue,
        (20.0, 20.0, 80.0, 60.0),
        (50.0, 40.0),
    );
}

/// A child's own transform composes with its parent's: the blue child is
/// translated and scaled inside the frame its rotated parent establishes.
#[test]
fn nested_transforms_compose() {
    let r = preview(&engine(), "nested_rotate_scale");
    let blue = geometry(&r, Class::Blue).expect("the child paints");
    // Child, untransformed: content box of .outer starts at (100, 70); the
    // child's margin puts it at (120, 90), 80 x 40. Its own transform
    // (origin at its top-left) maps a local point p to
    // (120, 90) + (20, 10) + 1.5 p. The parent then rotates by 20deg about
    // its centre (200, 145).
    let (s, c) = 20f64.to_radians().sin_cos();
    let rot = |x: f64, y: f64| {
        let (dx, dy) = (x - 200.0, y - 145.0);
        (200.0 + dx * c - dy * s, 145.0 + dx * s + dy * c)
    };
    let corners = [(0.0, 0.0), (80.0, 0.0), (0.0, 40.0), (80.0, 40.0)]
        .map(|(x, y)| rot(140.0 + 1.5 * x, 100.0 + 1.5 * y));
    let env = corners.iter().fold(
        (f64::MAX, f64::MAX, f64::MIN, f64::MIN),
        |(a, b, cc, d), &(x, y)| (a.min(x), b.min(y), cc.max(x), d.max(y)),
    );
    let centre = rot(140.0 + 60.0, 100.0 + 30.0);
    assert_envelope("nested_rotate_scale blue", &blue, env, centre);
}

/// `skewX()` and `matrix()` map the box as CSS defines them: in y-down
/// space, with `matrix()`'s `e` / `f` in CSS pixels.
#[test]
fn skew_and_matrix_follow_css() {
    let r = preview(&engine(), "skew_matrix");
    // .skew: border box 132 x 92 at (40, 40), centre (106, 86). skewX(20deg)
    // shifts each row by tan(20deg) times its distance below the centre.
    let shear = 46.0 * 20f64.to_radians().tan();
    let red = geometry(&r, Class::Red).expect("the skewed box paints");
    let blue = geometry(&r, Class::Blue).expect("its border paints");
    let union = Geometry {
        count: red.count + blue.count,
        min_x: red.min_x.min(blue.min_x),
        min_y: red.min_y.min(blue.min_y),
        max_x: red.max_x.max(blue.max_x),
        max_y: red.max_y.max(blue.max_y),
        cx: (red.cx * red.count as f64 + blue.cx * blue.count as f64)
            / (red.count + blue.count) as f64,
        cy: (red.cy * red.count as f64 + blue.cy * blue.count as f64)
            / (red.count + blue.count) as f64,
    };
    assert_envelope(
        "skew_matrix skewX",
        &union,
        (40.0 - shear, 40.0, 172.0 + shear, 132.0),
        (106.0, 86.0),
    );
    // .mat: 120 x 90 at (220, 140), centre (280, 185). A corner offset
    // (dx, dy) maps to (0.9 dx - 0.2 dy + 7.5, 0.3 dx + 1.1 dy - 11.25):
    // `e = 10px = 7.5pt`, `f = -15px = -11.25pt`.
    let green = geometry(&r, Class::Green).expect("the matrix box paints");
    assert_envelope(
        "skew_matrix matrix()",
        &green,
        (224.5, 106.25, 350.5, 241.25),
        (287.5, 173.75),
    );
}

/// CSS `opacity` composites the element as one group (CSS Color 4 §3.2):
/// in `opacity_nested`, a half-opaque red box holds a half-opaque blue box
/// and an `rgba()` blue at half alpha. Each of those mixes with the red
/// inside the group first, to (128, 0, 128), and the group then fades to
/// half over white: (191, 128, 191). The PDF's per-paint `/ca` model gave
/// blue at half over pink instead, (128, 64, 191), for both.
#[test]
fn opacity_composites_the_element_as_a_group() {
    let r = preview(&engine(), "opacity_nested");
    let s = f64::from(SCALE);
    let px = |x_pt: f64, y_pt: f64| {
        let (x, y) = ((x_pt * s) as u32, (y_pt * s) as u32);
        let i = ((y * r.width + x) * 4) as usize;
        [r.rgba[i], r.rgba[i + 1], r.rgba[i + 2]]
    };
    let near = |got: [u8; 3], want: [u8; 3], what: &str| {
        assert!(
            got.iter()
                .zip(want)
                .all(|(&g, w)| (i32::from(g) - i32::from(w)).abs() <= 6),
            "{what}: {got:?}, expected about {want:?}"
        );
    };
    near(px(60.0, 60.0), [255, 128, 128], "the faded red box");
    near(px(120.0, 100.0), [191, 128, 191], "opacity inside opacity");
    near(
        px(270.0, 180.0),
        [191, 128, 191],
        "an rgba() fill inside opacity",
    );
}

/// Content laid out below an `overflow: hidden` frame's bottom edge and
/// moved back inside by a transform paints: one 30 x 30pt square at the
/// top-left of each frame, at (0, 0) and (200, 100).
#[test]
fn content_moved_back_into_a_clip_is_not_culled() {
    let r = preview(&engine(), "transform_back_into_clip");
    let red = geometry(&r, Class::Red).expect("the squares paint");
    assert_envelope(
        "transform_back_into_clip red",
        &red,
        (0.0, 0.0, 230.0, 130.0),
        (115.0, 65.0),
    );
    let area = red.count as f64 / f64::from(SCALE).powi(2);
    assert!(
        (area - 2.0 * 900.0).abs() / 1800.0 < MAX_AREA_RATIO,
        "{area:.0} pt² of red, expected two 30pt squares"
    );
}

/// Only the frame's rotated rectangle shows the photo: nothing of the photo
/// spills past the crop, and the crop turned with the frame.
#[test]
fn rotated_crop_clips_the_photo_to_the_rotated_frame() {
    let r = preview(&engine(), "rotate_photo_clip");
    let env = rotated_envelope(190.0, 140.0, 180.0, 120.0, -15.0);
    let s = f64::from(SCALE);
    let mut union = (u32::MAX, u32::MAX, 0, 0);
    for class in [Class::Red, Class::Blue] {
        let g = geometry(&r, class).expect("the photo paints both colours");
        union = (
            union.0.min(g.min_x),
            union.1.min(g.min_y),
            union.2.max(g.max_x),
            union.3.max(g.max_y),
        );
    }
    let got = [union.0, union.1, union.2 + 1, union.3 + 1].map(f64::from);
    let want = [env.0 * s, env.1 * s, env.2 * s, env.3 * s];
    for (g, w) in got.iter().zip(want) {
        assert!(
            (g - w).abs() <= MAX_EDGE_PX,
            "rotate_photo_clip: photo envelope {got:?} px, frame envelope {want:?} px",
        );
    }
}

/// Rasterise-only timing: lay each document out once, then time
/// `RasterDocument::render_page` alone, so the number is the paint
/// backend's and not layout's. Prints; asserts nothing (timing is
/// machine-dependent). Run in release:
///
/// ```sh
/// cargo test --release -p otisk --features raster-preview \
///   --test raster_transform_parity timing -- --ignored --nocapture
/// ```
#[test]
#[ignore = "prints timings; run on demand in release"]
fn timing_raster_only() {
    let engine = engine();
    let visual = |name: &str, ext: &str| {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/visual")
            .join(format!("{name}{ext}"));
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
    };
    let mut docs: Vec<(String, String, String)> = vec![(
        "visual/text_only".into(),
        visual("text_only", ".html"),
        visual("text_only", ".css"),
    )];
    for name in FIXTURES {
        docs.push((
            (*name).to_string(),
            fixture_source(name, "html"),
            fixture_source(name, "css"),
        ));
    }
    for (name, html, css) in docs {
        let doc = match engine.raster_document_with_failure_diagnostics(&html, &css) {
            Ok(d) => d,
            Err(e) => panic!("{name}: layout fails: {:?}", e.error),
        };
        for scale in [96.0_f32 / 72.0, 2.0] {
            let _ = doc.render_page(0, scale, u64::MAX).expect("warm-up render");
            let mut samples: Vec<f64> = (0..25)
                .map(|_| {
                    let t = std::time::Instant::now();
                    let _ = doc.render_page(0, scale, u64::MAX).expect("render");
                    t.elapsed().as_secs_f64() * 1000.0
                })
                .collect();
            samples.sort_by(f64::total_cmp);
            println!(
                "[raster timing] {name:<24} scale {scale:.2}: median {:.2} ms",
                samples[samples.len() / 2]
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Test assets: a PNG encoder small enough to keep binary files out of tree
// ---------------------------------------------------------------------------

/// 64 x 64, red top-left and bottom-right, blue top-right and bottom-left.
fn photo_png() -> Vec<u8> {
    let n = 64_u32;
    let mut rgba = Vec::with_capacity((n * n * 4) as usize);
    for y in 0..n {
        for x in 0..n {
            let red = (x < n / 2) == (y < n / 2);
            rgba.extend_from_slice(if red {
                &[255, 0, 0, 255]
            } else {
                &[0, 0, 255, 255]
            });
        }
    }
    encode_png(n, n, &rgba)
}

/// 64 x 8, black on the left half and white on the right: as a luminance
/// mask, it hides the left half of what it masks.
fn halves_png() -> Vec<u8> {
    let (w, h) = (64_u32, 8_u32);
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for _ in 0..h {
        for x in 0..w {
            let v = if x < w / 2 { 0 } else { 255 };
            rgba.extend_from_slice(&[v, v, v, 255]);
        }
    }
    encode_png(w, h, &rgba)
}

#[cfg_attr(not(feature = "visual_regression"), allow(dead_code))]
fn write_png(path: &std::path::Path, r: &Raster) {
    std::fs::write(path, encode_png(r.width, r.height, &r.rgba))
        .unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
}

/// RGBA8 PNG with stored (uncompressed) deflate blocks.
fn encode_png(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let mut raw = Vec::with_capacity(rgba.len() + height as usize);
    for row in rgba.chunks_exact(width as usize * 4) {
        raw.push(0); // filter: none
        raw.extend_from_slice(row);
    }
    let mut zlib = vec![0x78, 0x01];
    let mut blocks = raw.chunks(65_535).peekable();
    while let Some(block) = blocks.next() {
        zlib.push(u8::from(blocks.peek().is_none()));
        let len = block.len() as u16;
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(block);
    }
    let (mut a, mut b) = (1_u32, 0_u32);
    for &byte in &raw {
        a = (a + u32::from(byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    zlib.extend_from_slice(&((b << 16) | a).to_be_bytes());

    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);

    let mut out = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    for (kind, data) in [
        (b"IHDR", &ihdr[..]),
        (b"IDAT", &zlib[..]),
        (b"IEND", &[][..]),
    ] {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        let crc = crc32(&out[start..]);
        out.extend_from_slice(&crc.to_be_bytes());
    }
    out
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffff_u32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

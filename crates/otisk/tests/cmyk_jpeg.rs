//! CMYK and YCCK JPEGs keep their colours, as an `<img>` and as an `<image>`
//! of an SVG, in the preview and in the PDF.
//!
//! The preview is measured in the middle of each of the four bands of a
//! made-up picture. The PDF keeps the file as it is, so what decides its
//! colours is the image dictionary: a four-component ICC profile, and a
//! `/Decode` that turns the samples back when the file stores them inverted.

use otisk::color::IccProfile;
use otisk::{ColorProfile, Engine, InMemoryResolver};

#[path = "support/cmyk_jpeg.rs"]
mod cmyk_jpeg;
#[path = "support/pdf_streams.rs"]
mod pdf_streams;

use cmyk_jpeg::{cmyk_jpeg, Stored, ALL};

/// Every way to put `photo.jpg` on the page at its size of 128 x 128 px.
const PLACEMENTS: [(&str, &str); 3] = [
    ("<img>", "<img src='photo.jpg'>"),
    (
        "inline SVG",
        "<svg xmlns='http://www.w3.org/2000/svg' width='128' height='128'>\
         <image href='photo.jpg' width='128' height='128'/></svg>",
    ),
    ("SVG file", "<img src='drawing.svg'>"),
];

const DRAWING: &str = "<svg xmlns='http://www.w3.org/2000/svg' width='128' height='128'>\
    <image href='photo.jpg' width='128' height='128'/></svg>";

const CSS: &str = "@page { size: 256px 256px; margin: 0 } body { margin: 0 } \
    img, svg { display: block; width: 128px; height: 128px }";

const INVERTED: &str = "/Decode [1 0 1 0 1 0 1 0]";

fn engine(photo: &[u8], profile: ColorProfile) -> Engine {
    let mut assets = InMemoryResolver::new();
    assets.add("photo.jpg", photo.to_vec());
    assets.add("drawing.svg", DRAWING.as_bytes().to_vec());
    Engine::builder()
        .with_asset_resolver(Box::new(assets))
        .with_color_profile(profile)
        .build()
        .expect("engine")
}

fn pdf(photo: &[u8], html: &str, profile: ColorProfile) -> Vec<u8> {
    engine(photo, profile)
        .render(html, CSS)
        .expect("render")
        .bytes
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn count(haystack: &[u8], needle: &[u8]) -> usize {
    haystack
        .windows(needle.len())
        .filter(|w| *w == needle)
        .count()
}

/// The dictionary in front of the stream that holds `photo` byte for byte,
/// with its white space collapsed.
fn image_dictionary(pdf: &[u8], photo: &[u8]) -> String {
    let stream = find(pdf, photo).expect("the JPEG is embedded unchanged");
    let head = String::from_utf8_lossy(&pdf[..stream]);
    let object = head.rfind(" obj").expect("an object before the stream");
    head[object..]
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// The object number of the `/ICCBased` profile in `dictionary`, and the
/// dictionary of that profile.
fn profile_of(pdf: &[u8], dictionary: &str) -> (String, String) {
    let (_, rest) = dictionary
        .split_once("/ICCBased ")
        .unwrap_or_else(|| panic!("no ICC profile in {dictionary}"));
    let number = rest.split(' ').next().expect("a reference").to_owned();
    let at = find(pdf, format!("\n{number} 0 obj").as_bytes()).expect("the profile is written");
    let text = String::from_utf8_lossy(&pdf[at..]);
    let end = text.find("stream").expect("the profile is a stream");
    (number, text[..end].to_owned())
}

fn holds_profile(pdf: &[u8], profile: &IccProfile) -> usize {
    pdf_streams::zlib_streams(pdf)
        .iter()
        .filter(|(_, inflated)| inflated == profile.bytes())
        .count()
}

#[test]
fn the_pdf_keeps_the_ink_and_says_how_it_is_stored() {
    for stored in ALL {
        let photo = cmyk_jpeg(stored, None);
        for (placement, html) in PLACEMENTS {
            for intent in [ColorProfile::SrgbOnly, ColorProfile::Fogra39] {
                let pdf = pdf(&photo, html, intent);
                let dictionary = image_dictionary(&pdf, &photo);
                let case = format!("{stored:?}, {placement}, {intent:?}: {dictionary}");
                assert_eq!(
                    dictionary.contains(INVERTED),
                    stored != Stored::Plain,
                    "{case}"
                );
                let (_, profile) = profile_of(&pdf, &dictionary);
                assert!(profile.contains("/N 4"), "{case}: {profile}");
            }
        }
    }
}

#[test]
fn an_embedded_profile_is_kept_when_it_fits_the_samples() {
    let (own, wrong, fallback) = (
        IccProfile::swop_v2(),
        IccProfile::srgb(),
        IccProfile::fogra39(),
    );
    for stored in ALL {
        for (placement, html) in PLACEMENTS {
            let photo = cmyk_jpeg(stored, Some(own.bytes()));
            let with_own = pdf(&photo, html, ColorProfile::SrgbOnly);
            assert_eq!(holds_profile(&with_own, &own), 1, "{stored:?}, {placement}");
            assert_eq!(holds_profile(&with_own, &fallback), 0);

            // A three-component profile cannot describe four components.
            let photo = cmyk_jpeg(stored, Some(wrong.bytes()));
            let with_wrong = pdf(&photo, html, ColorProfile::SrgbOnly);
            assert_eq!(
                holds_profile(&with_wrong, &fallback),
                1,
                "{stored:?}, {placement}"
            );
            let dictionary = image_dictionary(&with_wrong, &photo);
            assert!(profile_of(&with_wrong, &dictionary).1.contains("/N 4"));
        }
    }
}

#[test]
fn all_placements_share_one_profile() {
    let photo = cmyk_jpeg(Stored::AdobeYcck, None);
    let html: String = PLACEMENTS.iter().map(|(_, html)| *html).collect();
    let pdf = pdf(&photo, &html, ColorProfile::SrgbOnly);
    assert_eq!(holds_profile(&pdf, &IccProfile::fogra39()), 1);
    assert_eq!(count(&pdf, INVERTED.as_bytes()), count(&pdf, &photo));
}

/// Different profiles in one SVG, one of them in two files and one file drawn
/// twice: each image has its own, and each profile is written once.
#[test]
fn images_of_one_svg_have_their_own_profiles() {
    let own = IccProfile::swop_v2();
    // The reserved end of the header: another profile of the same length.
    let mut other = own.bytes().to_vec();
    other[127] = 1;
    let other = IccProfile::load(&other).expect("still a profile");
    let fallback = IccProfile::fogra39();
    let files = [
        (cmyk_jpeg(Stored::AdobeYcck, None), &fallback),
        (cmyk_jpeg(Stored::AdobeYcck, Some(own.bytes())), &own),
        (cmyk_jpeg(Stored::AdobeYcck, Some(other.bytes())), &other),
        (cmyk_jpeg(Stored::Plain, Some(own.bytes())), &own),
        (cmyk_jpeg(Stored::Plain, None), &fallback),
    ];
    let mut assets = InMemoryResolver::new();
    let mut images = String::new();
    for (i, (photo, _)) in files.iter().enumerate() {
        assets.add(format!("{i}.jpg"), photo.clone());
        images += &format!("<image id='i{i}' href='{i}.jpg' width='64' height='64'/>");
    }
    let html = format!(
        "<svg xmlns='http://www.w3.org/2000/svg' width='128' height='128'>{images}\
         <use href='#i1' x='64'/></svg>"
    );
    let pdf = Engine::builder()
        .with_asset_resolver(Box::new(assets))
        .build()
        .expect("engine")
        .render(&html, CSS)
        .expect("render")
        .bytes;
    for profile in [&own, &other, &fallback] {
        assert_eq!(holds_profile(&pdf, profile), 1);
    }
    let numbers = files
        .each_ref()
        .map(|(photo, _)| profile_of(&pdf, &image_dictionary(&pdf, photo)).0);
    for (a, (_, profile_a)) in numbers.iter().zip(&files) {
        for (b, (_, profile_b)) in numbers.iter().zip(&files) {
            assert_eq!(a == b, profile_a.bytes() == profile_b.bytes());
        }
    }
}

/// An image deep in a chain of masks is found like any other.
#[test]
fn a_chain_of_masks_is_followed_to_its_end() {
    let photo = cmyk_jpeg(Stored::AdobeYcck, None);
    let html = "<svg xmlns='http://www.w3.org/2000/svg' width='128' height='128'>\
        <mask id='m4'><image href='photo.jpg' width='128' height='128'/></mask>\
        <mask id='m3' mask='url(#m4)'><rect width='128' height='128' fill='white'/></mask>\
        <mask id='m2' mask='url(#m3)'><rect width='128' height='128' fill='white'/></mask>\
        <mask id='m1' mask='url(#m2)'><rect width='128' height='128' fill='white'/></mask>\
        <rect width='128' height='128' fill='red' mask='url(#m1)'/></svg>";
    let pdf = pdf(&photo, html, ColorProfile::SrgbOnly);
    let dictionary = image_dictionary(&pdf, &photo);
    assert!(profile_of(&pdf, &dictionary).1.contains("/N 4"));
}

/// A cut or broken file is an error or a picture, never a panic.
#[test]
fn damaged_files_render_or_fail() {
    for stored in ALL {
        let whole = cmyk_jpeg(stored, None);
        let scan = find(&whole, &[0xFF, 0xDA]).expect("a scan");
        let mut broken = whole.clone();
        broken[scan + 20..].fill(0xFF);
        let damaged = [
            whole[..scan / 2].to_vec(),
            whole[..scan].to_vec(),
            whole[..scan + 14].to_vec(),
            whole[..whole.len() / 2].to_vec(),
            whole[..whole.len() - 2].to_vec(),
            broken,
        ];
        for photo in damaged {
            let engine = engine(&photo, ColorProfile::SrgbOnly);
            for (_, html) in PLACEMENTS {
                let _ = engine.render(html, CSS);
                #[cfg(feature = "raster-preview")]
                let _ = engine.render_page_rgba_bounded_with_failure_diagnostics(
                    html,
                    CSS,
                    0,
                    1.0,
                    u64::MAX,
                );
            }
        }
    }
}

#[cfg(feature = "raster-preview")]
mod preview {
    use super::*;
    use cmyk_jpeg::{rgb_of, BAND, BANDS};

    /// One device pixel per CSS pixel.
    const FULL: f32 = 4.0 / 3.0;

    /// Checks the middle of each band, near the top and near the bottom.
    fn check_bands(photo: &[u8], html: &str, scale: f32, case: &str) {
        let page = engine(photo, ColorProfile::SrgbOnly)
            .render_page_rgba_bounded_with_failure_diagnostics(html, CSS, 0, scale, u64::MAX)
            .expect("preview")
            .page;
        let to_device = |css_px: usize| (css_px as f32 * scale / FULL) as usize;
        for band in 0..BANDS.len() {
            for y in [16, 64, 112] {
                let x = to_device(band * BAND + BAND / 2);
                let at = (to_device(y) * page.width_px as usize + x) * 4;
                let (got, want) = (&page.rgba[at..at + 3], rgb_of(band));
                assert!(
                    (0..3).all(|c| got[c].abs_diff(want[c]) <= 3),
                    "{case}, band {band}, y {y}: {got:?}, expected {want:?}"
                );
            }
        }
    }

    #[test]
    fn every_band_has_its_colour() {
        let own = IccProfile::swop_v2();
        for stored in ALL {
            for icc in [None, Some(own.bytes())] {
                let photo = cmyk_jpeg(stored, icc);
                for (placement, html) in PLACEMENTS {
                    // A quarter of the size takes the reduced decode where
                    // there is one.
                    for scale in [FULL, FULL / 4.0] {
                        let case = format!(
                            "{stored:?}, {placement}, profile {}, scale {scale}",
                            icc.is_some()
                        );
                        check_bands(&photo, html, scale, &case);
                    }
                }
            }
        }
    }
}

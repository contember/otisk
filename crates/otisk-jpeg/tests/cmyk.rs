//! Four-component JPEGs, every way they are stored, whole and damaged.

use otisk_jpeg::{cmyk_samples, decode_cmyk, CmykSamples};

#[path = "../../otisk/tests/support/cmyk_jpeg.rs"]
mod cmyk_jpeg;
use cmyk_jpeg::{cmyk_jpeg, rgb_of, Stored, ALL, BAND, BANDS};

#[test]
fn the_adobe_segment_decides_how_the_ink_is_stored() {
    let samples = |stored| cmyk_samples(&cmyk_jpeg(stored, None));
    assert_eq!(samples(Stored::Plain), Some(CmykSamples::Plain));
    assert_eq!(samples(Stored::AdobeCmyk), Some(CmykSamples::Inverted));
    assert_eq!(samples(Stored::AdobeYcck), Some(CmykSamples::Inverted));
}

#[test]
fn an_icc_profile_does_not_hide_the_segments_behind_it() {
    let icc = vec![0xFF; 150_000];
    for stored in ALL {
        assert_eq!(
            cmyk_samples(&cmyk_jpeg(stored, Some(&icc))),
            cmyk_samples(&cmyk_jpeg(stored, None)),
        );
    }
}

#[test]
fn stray_bytes_between_segments_are_skipped() {
    let mut jpeg = cmyk_jpeg(Stored::AdobeCmyk, None);
    jpeg.splice(2..2, [0x00, 0x12, 0xFF, 0xFF]);
    assert_eq!(cmyk_samples(&jpeg), Some(CmykSamples::Inverted));
}

#[test]
fn other_files_are_not_cmyk() {
    // A three-component frame header, with and without an Adobe segment.
    let rgb = [
        0xFF, 0xD8, 0xFF, 0xC0, 0, 17, 8, 0, 8, 0, 8, 3, 1, 17, 0, 2, 17, 0, 3, 17, 0,
    ];
    assert_eq!(cmyk_samples(&rgb), None);
    assert_eq!(cmyk_samples(b""), None);
    assert_eq!(cmyk_samples(b"\x89PNG\r\n\x1a\n"), None);
    assert!(decode_cmyk(&rgb).is_none());
}

#[test]
fn every_band_decodes_to_its_colour() {
    for stored in ALL {
        let image = decode_cmyk(&cmyk_jpeg(stored, None)).expect("decodes");
        let side = BAND * BANDS.len();
        assert_eq!((image.width as usize, image.height as usize), (side, side));
        assert_eq!(image.rgba.len(), side * side * 4);
        for (i, pixel) in image.rgba.as_chunks::<4>().0.iter().enumerate() {
            let want = rgb_of(i % side / BAND);
            assert!(
                pixel[3] == 255 && (0..3).all(|c| pixel[c].abs_diff(want[c]) <= 2),
                "{stored:?} pixel {i}: {pixel:?}, expected {want:?}",
            );
        }
    }
}

/// A cut or broken file gives an image of the declared size or nothing.
#[test]
fn damaged_files_never_panic() {
    for stored in ALL {
        let whole = cmyk_jpeg(stored, None);
        let side = (BAND * BANDS.len()) as u32;
        // Neither the cuts nor the changes below touch the dimensions.
        let check = |bytes: &[u8]| {
            let _ = cmyk_samples(bytes);
            if let Some(image) = decode_cmyk(bytes) {
                assert_eq!((image.width, image.height), (side, side));
                assert_eq!(image.rgba.len() as u32, side * side * 4);
            }
        };
        // Every cut in the segments, every eighth one in the scan.
        let scan = whole.windows(2).position(|w| w == [0xFF, 0xDA]).unwrap() + 14;
        for cut in (0..scan).chain((scan..whole.len()).step_by(8)) {
            check(&whole[..cut]);
        }
        for at in 2..whole.len().min(400) {
            // The dimensions stay: a file may declare up to 16384 x 16384, and
            // allocating that for each of them only makes the test slow.
            let sof = whole.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
            if (sof + 5..sof + 9).contains(&at) {
                continue;
            }
            for value in [0x00, 0x01, 0x7F, 0xFF] {
                let mut broken = whole.clone();
                broken[at] = value;
                check(&broken);
            }
        }
    }
}

/// The header alone must not make the decoder allocate for 65535 x 65535.
#[test]
fn a_huge_declared_size_is_refused() {
    let mut jpeg = cmyk_jpeg(Stored::Plain, None);
    let sof = jpeg.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
    jpeg[sof + 5..sof + 9].fill(0xFF);
    assert_eq!(cmyk_samples(&jpeg), Some(CmykSamples::Plain));
    assert!(decode_cmyk(&jpeg).is_none());
}

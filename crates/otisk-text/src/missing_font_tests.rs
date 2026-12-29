//! What [`super`] knows about the bundled fonts without having their files,
//! checked against the files.

use super::*;

const FONTS: [(DataItem, &str, &[u8]); 5] = [
    (DataItem::Regular, DEFAULT_FAMILY, DEFAULT_FONT_BYTES),
    (DataItem::Bold, DEFAULT_FAMILY, BOLD_FONT_BYTES),
    (DataItem::Hebrew, HEBREW_FAMILY, HEBREW_FONT_BYTES),
    (DataItem::Arabic, ARABIC_FAMILY, ARABIC_FONT_BYTES),
    (DataItem::Variable, VARIABLE_FAMILY, VARIABLE_FONT_BYTES),
];

/// An SVG picks a face by this metadata, so a missing font has to be found
/// exactly where the real one would be.
#[test]
fn a_missing_font_has_the_metadata_of_the_real_one() {
    let describe = |face: &fontdb::FaceInfo| {
        format!(
            "{:?} {} {:?} {:?} {:?} {} {}",
            face.families,
            face.post_script_name
                .trim_start_matches(data::STAND_IN_PREFIX),
            face.style,
            face.weight,
            face.stretch,
            face.monospaced,
            face.index,
        )
    };
    let mut wrong = Vec::new();
    for (item, _, bytes) in FONTS {
        let mut db = fontdb::Database::new();
        db.load_font_data(bytes.to_vec());
        let real = describe(db.faces().next().expect("one face"));
        let stand_in = Arc::new(FontFace::stand_in(item));
        let missing = describe(&missing_face_info(item, &stand_in).expect("a font"));
        if real != missing {
            wrong.push(format!("{item:?}\n  real    {real}\n  missing {missing}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn no_font_has_the_characters_it_is_passed_over_for() {
    let has = |bytes: &[u8], ranges: &[std::ops::RangeInclusive<u32>]| -> Vec<String> {
        let face = ttf_parser::Face::parse(bytes, 0).expect("parses");
        ranges
            .iter()
            .cloned()
            .flatten()
            .filter_map(char::from_u32)
            .filter(|c| face.glyph_index(*c).is_some())
            .map(|c| format!("U+{:04X}", c as u32))
            .collect()
    };
    let none: Vec<String> = Vec::new();
    assert_eq!(has(HEBREW_FONT_BYTES, &NOT_IN_RTL_FONTS), none);
    assert_eq!(has(ARABIC_FONT_BYTES, &NOT_IN_RTL_FONTS), none);
    assert_eq!(has(HEBREW_FONT_BYTES, &ARABIC_LETTERS), none);
}

#[test]
fn a_fallback_font_is_passed_over_only_when_it_cannot_matter() {
    use DataItem::{Arabic, Bold, Hebrew, Regular, Variable};
    let over = |item, text, failed| passes_over_missing(item, text, failed);
    // The render may still succeed: only a single character the font lacks.
    assert!(over(Hebrew, "漢", false) && over(Arabic, "漢", false));
    assert!(over(Hebrew, "ب", false));
    assert!(!over(Arabic, "ب", false));
    assert!(!over(Hebrew, "א", false));
    assert!(!over(Hebrew, "漢字", false));
    assert!(!over(Hebrew, "\u{2764}\u{FE0F}", false));
    assert!(!over(Arabic, "é", false));
    for font in [Regular, Bold, Variable] {
        assert!(!over(font, "漢", false) && !over(font, "漢", true));
    }
    // It has failed: only the text's own script counts.
    assert!(over(Hebrew, "a", true) && over(Arabic, "a", true));
    assert!(over(Hebrew, "ب", true) && !over(Arabic, "ب", true));
    assert!(!over(Hebrew, "א", true) && over(Arabic, "א", true));
}

/// A provider over fonts that are all missing.
fn all_missing() -> FontCache {
    let mut cache = FontCache::default();
    for (item, family, _) in FONTS {
        cache.register_ranked(
            AtomString::from(family),
            if item == DataItem::Bold { 700 } else { 400 },
            FontStyle::Normal,
            Arc::new(FontFace::stand_in(item)),
            RANK_BUNDLED,
        );
    }
    cache.fallback_chain = [DEFAULT_FAMILY, HEBREW_FAMILY, ARABIC_FAMILY]
        .map(AtomString::from)
        .to_vec();
    cache
}

/// The one test here that reads the process-wide record: any other would
/// race it.
#[test]
fn a_missing_font_is_recorded_when_it_is_read_and_not_before() {
    let cache = all_missing();
    let provider = FontCacheProvider::new(&cache);
    let (chain, none) =
        data::watch(|| provider.lookup_chain(&[AtomString::from("Brand")], 700, FontStyle::Normal));
    assert_eq!(chain.len(), 3);
    assert_eq!(none, []);
    let ((), read) = data::watch(|| {
        let _ = provider.face(chain[0]);
        let _ = provider.face(chain[2]);
    });
    assert_eq!(read, [DataItem::Bold, DataItem::Arabic]);

    // An SVG asks for a font by name and only then reads it.
    let db = cache.to_fontdb();
    assert_eq!(db.len(), FONTS.len());
    let find = |weight| {
        db.query(&fontdb::Query {
            families: &[fontdb::Family::Name("Noto Sans")],
            weight: fontdb::Weight(weight),
            ..fontdb::Query::default()
        })
        .expect("found by its own name")
    };
    let (bold, none) = data::watch(|| find(700));
    assert_eq!(none, []);
    let before = data::missing_reads();
    let (_, read) = data::watch(|| db.with_face_data(bold, |bytes, _| bytes.len()));
    assert_eq!(read, [DataItem::Bold]);
    assert_ne!(data::missing_reads(), before);
}

#[test]
fn stand_ins_have_distinct_bytes() {
    let mut seen: Vec<Vec<u8>> = vec![CJK_FONT_BYTES.to_vec()];
    for (item, ..) in FONTS {
        let bytes = FontFace::stand_in(item).bytes.to_vec();
        assert!(!seen.contains(&bytes));
        seen.push(bytes);
    }
}

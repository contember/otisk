//! GH #92: parsed SVG documents, kept across renders.
//!
//! An inline `<svg>` is parsed again on every render: usvg builds the tree,
//! lays out and flattens its text against the engine's fonts, and decodes
//! the `<image href>`s the asset resolver hands it. A live preview pays all
//! of that on every keystroke for an SVG that did not change. This cache
//! hands back the earlier [`otisk_svg::SvgDocument`] instead, which also
//! gives the raster preview a stable tree to key its rendered pixels on.
//!
//! ## What the key covers
//!
//! A parse reads four things: the markup, the [`otisk_svg::SvgCascade`],
//! the font database and whatever the resolver returns. The first three
//! are known before the parse and form the key:
//!
//! - the markup and cascade as bytes;
//! - each face as its metadata plus an id for its bytes from a font
//!   interner ([`FONTS`]), so the key compares fonts exactly without
//!   copying them into every entry. Every render projects the fonts into a
//!   fresh database (fresh allocations, same bytes), so the interner
//!   matches by content and remembers the last allocation it saw for a
//!   cheap pointer hit within one render.
//!
//! The resolver's answers are only known during the parse, so the entry
//! records every href it asked for and what came back. A hit re-resolves
//! those hrefs and is used only when every answer is unchanged; otherwise
//! the SVG is parsed again and the entry replaced. Parsing without a
//! resolver is not cached: there are no answers to record, and hrefs then
//! resolve to nothing.
//!
//! ## Memory
//!
//! A cached tree keeps its font database alive. The parse is therefore run
//! against a database whose face bytes are the interner's own copies, so
//! every cached tree shares one copy of each font instead of pinning the
//! copy of whichever render parsed it.

use std::sync::{Arc, Mutex, PoisonError, Weak};

use otisk_asset::data::{self, STAND_IN_PREFIX};
use otisk_asset::{AssetResolver, FetchError};
use otisk_svg::{SvgCascade, SvgDocument};

use crate::cache::DecodeCache;
use crate::{DecodeError, DecodedImage};

/// Budget of [`DOCUMENTS`]. An entry is charged an estimate (see
/// [`decode_cached`]); the parsed trees of a page of icons and diagrams
/// take a few MB.
const DOCUMENT_BUDGET: usize = 64 << 20;

/// Budget of [`FONTS`]: the bytes of the faces it keeps.
const FONT_BUDGET: usize = 64 << 20;

/// Tags a key of [`DOCUMENTS`].
const KEY_TAG: &[u8] = b"gh92-svg-doc";

/// A parsed SVG and the resolver answers it was parsed with.
struct Parsed {
    doc: SvgDocument,
    resolved: Vec<(String, Option<Vec<u8>>)>,
}

static DOCUMENTS: DecodeCache<Arc<Parsed>> = DecodeCache::new(DOCUMENT_BUDGET);

static FONTS: Mutex<FontInterner> = Mutex::new(FontInterner {
    entries: Vec::new(),
    used: 0,
    next_id: 0,
    tick: 0,
});

/// [`crate::decode_svg_with_resolver`] through [`DOCUMENTS`].
///
/// `parse` is the uncached decode; it is handed the database and resolver
/// to parse with.
pub(crate) fn decode_cached(
    bytes: &[u8],
    cascade: &SvgCascade,
    fontdb: fontdb::Database,
    resolver: &dyn AssetResolver,
    parse: impl FnOnce(fontdb::Database, &dyn AssetResolver) -> Result<DecodedImage, DecodeError>,
) -> Result<DecodedImage, DecodeError> {
    // A face that is not in memory (a system font file) has no bytes to
    // key on.
    let Some(fonts) = intern_fonts(&fontdb) else {
        return parse(fontdb, resolver);
    };
    let cascade_key = [
        cascade.font_family.as_bytes(),
        b"\0",
        &cascade.font_size.to_le_bytes(),
        &cascade.current_color,
    ]
    .concat();
    let key: [&[u8]; 4] = [KEY_TAG, bytes, &cascade_key, &fonts.key];

    if let Some(hit) = DOCUMENTS.get(&key) {
        let unchanged = hit
            .resolved
            .iter()
            .all(|(href, bytes)| resolver.resolve(href).ok().as_ref() == bytes.as_ref());
        if unchanged {
            return Ok(DecodedImage::Svg(hit.doc.clone()));
        }
    }

    let recording = Recording {
        inner: resolver,
        resolved: Mutex::new(Vec::new()),
    };
    let missing_reads = data::missing_reads();
    let decoded = parse(fonts.database(&fontdb), &recording)?;
    let DecodedImage::Svg(doc) = &decoded else {
        return Ok(decoded);
    };
    if data::missing_reads() != missing_reads {
        // Its text was laid out with a stand-in font. A cache hit would hand
        // that to a later render without recording that the font is missing.
        return Ok(decoded);
    }
    let resolved = recording
        .resolved
        .into_inner()
        .unwrap_or_else(PoisonError::into_inner);
    // An estimate: the tree's nodes and any `data:` images scale with the
    // markup, and a resolved image is held twice (in the tree and in
    // `resolved`). The fonts are charged to [`FONTS`].
    let resolved_bytes: usize = resolved
        .iter()
        .filter_map(|(_, b)| b.as_ref())
        .map(Vec::len)
        .sum();
    let weight = bytes.len().saturating_mul(4) + resolved_bytes.saturating_mul(2);
    let parsed = Parsed {
        doc: doc.clone(),
        resolved,
    };
    DOCUMENTS.insert(&key, Arc::new(parsed), weight);
    Ok(decoded)
}

/// A resolver that remembers every href it was asked for and the answer.
struct Recording<'a> {
    inner: &'a dyn AssetResolver,
    resolved: Mutex<Vec<(String, Option<Vec<u8>>)>>,
}

impl AssetResolver for Recording<'_> {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, FetchError> {
        self.inner.fetch(url)
    }

    fn resolve(&self, url: &str) -> Result<Vec<u8>, FetchError> {
        let result = self.inner.resolve(url);
        let mut resolved = self.resolved.lock().unwrap_or_else(PoisonError::into_inner);
        if !resolved.iter().any(|(href, _)| href == url) {
            resolved.push((url.to_owned(), result.as_ref().ok().cloned()));
        }
        result
    }
}

type FontData = Arc<dyn AsRef<[u8]> + Send + Sync>;

/// The faces of one font database, interned.
struct InternedFonts {
    /// Every face's metadata and interned id, plus the generic families.
    key: Vec<u8>,
    /// The interner's copy of every face's bytes, in face order.
    canonical: Vec<FontData>,
}

impl InternedFonts {
    /// `db` with every face's bytes swapped for the interner's copy. Same
    /// faces, same order, same generic families, so usvg resolves text
    /// exactly as it would against `db`.
    fn database(&self, db: &fontdb::Database) -> fontdb::Database {
        let mut out = fontdb::Database::new();
        for (face, data) in db.faces().zip(&self.canonical) {
            let mut info = face.clone();
            info.source = fontdb::Source::Binary(data.clone());
            out.push_face_info(info);
        }
        out.set_serif_family(db.family_name(&fontdb::Family::Serif));
        out.set_sans_serif_family(db.family_name(&fontdb::Family::SansSerif));
        out.set_cursive_family(db.family_name(&fontdb::Family::Cursive));
        out.set_fantasy_family(db.family_name(&fontdb::Family::Fantasy));
        out.set_monospace_family(db.family_name(&fontdb::Family::Monospace));
        out
    }
}

/// The key and canonical bytes of `db`'s faces, or `None` when a face is
/// not held in memory.
fn intern_fonts(db: &fontdb::Database) -> Option<InternedFonts> {
    let mut interner = FONTS.lock().unwrap_or_else(PoisonError::into_inner);
    let mut key = Vec::new();
    let mut canonical = Vec::new();
    for face in db.faces() {
        let fontdb::Source::Binary(data) = &face.source else {
            return None;
        };
        // A font whose file is missing is keyed by its metadata, which says
        // so: reading its bytes would count as needing it.
        let data = if face.post_script_name.starts_with(STAND_IN_PREFIX) {
            data.clone()
        } else {
            let (id, data) = interner.intern(data);
            key.extend_from_slice(&id.to_le_bytes());
            data
        };
        key.extend_from_slice(
            format!(
                "{}\0{:?}\0{}\0{:?}\0{:?}\0{:?}\0{}\n",
                face.index,
                face.families,
                face.post_script_name,
                face.style,
                face.weight,
                face.stretch,
                face.monospaced,
            )
            .as_bytes(),
        );
        canonical.push(data);
    }
    for family in [
        fontdb::Family::Serif,
        fontdb::Family::SansSerif,
        fontdb::Family::Cursive,
        fontdb::Family::Fantasy,
        fontdb::Family::Monospace,
    ] {
        key.extend_from_slice(db.family_name(&family).as_bytes());
        key.push(0);
    }
    Some(InternedFonts { key, canonical })
}

/// Font bytes, each stored once and named by an id that is never reused.
struct FontInterner {
    entries: Vec<InternedFont>,
    used: usize,
    next_id: u64,
    tick: u64,
}

struct InternedFont {
    id: u64,
    data: FontData,
    /// The last allocation seen with these bytes. A `Weak` keeps the
    /// allocation itself alive (not the bytes), so its address cannot be
    /// reused by another font while this is held, and an address match is
    /// a match.
    seen: Weak<dyn AsRef<[u8]> + Send + Sync>,
    last_used: u64,
}

impl FontInterner {
    /// The id and stored copy of `data`'s bytes, interning them on first
    /// sight. Bytes heavier than the whole budget get a fresh id and are
    /// not stored, so their SVGs simply never hit.
    fn intern(&mut self, data: &FontData) -> (u64, FontData) {
        self.tick += 1;
        let tick = self.tick;
        let address = Arc::as_ptr(data).cast::<()>();
        let bytes = (**data).as_ref();
        let found = self
            .entries
            .iter()
            .position(|e| {
                Arc::as_ptr(&e.data).cast::<()>() == address
                    || e.seen.as_ptr().cast::<()>() == address
            })
            .or_else(|| {
                self.entries
                    .iter()
                    .position(|e| (*e.data).as_ref() == bytes)
            });
        if let Some(i) = found {
            let entry = &mut self.entries[i];
            entry.last_used = tick;
            entry.seen = Arc::downgrade(data);
            return (entry.id, entry.data.clone());
        }
        let id = self.next_id;
        self.next_id += 1;
        if bytes.len() > FONT_BUDGET {
            return (id, data.clone());
        }
        while self.used + bytes.len() > FONT_BUDGET {
            let Some(oldest) = self
                .entries
                .iter()
                .enumerate()
                .min_by_key(|(_, e)| e.last_used)
                .map(|(i, _)| i)
            else {
                break;
            };
            self.used -= (*self.entries.swap_remove(oldest).data).as_ref().len();
        }
        self.used += bytes.len();
        self.entries.push(InternedFont {
            id,
            data: data.clone(),
            seen: Arc::downgrade(data),
            last_used: tick,
        });
        (id, data.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn font(bytes: &[u8]) -> FontData {
        Arc::new(bytes.to_vec())
    }

    #[test]
    fn equal_font_bytes_share_an_id_and_a_copy() {
        let mut interner = FontInterner {
            entries: Vec::new(),
            used: 0,
            next_id: 0,
            tick: 0,
        };
        let first = font(b"font a");
        let (a, kept) = interner.intern(&first);
        let (again, _) = interner.intern(&first);
        assert_eq!(a, again);
        // A later render's fresh allocation of the same bytes.
        let (fresh, shared) = interner.intern(&font(b"font a"));
        assert_eq!(a, fresh);
        assert!(Arc::ptr_eq(&kept, &shared), "the stored copy is handed out");
        let (other, _) = interner.intern(&font(b"font b"));
        assert_ne!(a, other);
    }

    fn tree_of(
        markup: &str,
        cascade: &SvgCascade,
        resolver: Option<&dyn AssetResolver>,
    ) -> Arc<usvg::Tree> {
        match crate::decode_svg_with_resolver(
            markup.as_bytes(),
            cascade,
            fontdb::Database::new(),
            resolver,
        ) {
            Ok(DecodedImage::Svg(doc)) => doc.tree,
            other => panic!("svg decodes: {other:?}"),
        }
    }

    const MARKUP: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><image href="asset:mark" width="20" height="10"/><rect width="7" height="3" fill="currentColor"/></svg>"#;

    fn png(shade: u8) -> Vec<u8> {
        use image::ImageEncoder as _;
        let mut out = Vec::new();
        image::codecs::png::PngEncoder::new(&mut out)
            .write_image(&[shade; 4 * 3], 2, 2, image::ExtendedColorType::Rgb8)
            .expect("encode");
        out
    }

    #[test]
    fn an_unchanged_svg_is_parsed_once() {
        let mut resolver = otisk_asset::InMemoryResolver::new();
        resolver.add("asset:mark", png(10));
        let cascade = SvgCascade {
            font_size: 17.25,
            ..SvgCascade::default()
        };
        let first = tree_of(MARKUP, &cascade, Some(&resolver));
        let again = tree_of(MARKUP, &cascade, Some(&resolver));
        assert!(Arc::ptr_eq(&first, &again), "unchanged inputs hit");

        let red = SvgCascade {
            current_color: [255, 0, 0],
            ..cascade.clone()
        };
        assert!(!Arc::ptr_eq(
            &first,
            &tree_of(MARKUP, &red, Some(&resolver))
        ));

        // The same href now resolving to other bytes is a different SVG.
        let mut changed = otisk_asset::InMemoryResolver::new();
        changed.add("asset:mark", png(200));
        let other = tree_of(MARKUP, &cascade, Some(&changed));
        assert!(!Arc::ptr_eq(&first, &other), "a changed asset misses");
        assert!(Arc::ptr_eq(
            &other,
            &tree_of(MARKUP, &cascade, Some(&changed))
        ));

        // Without a resolver nothing is cached.
        let bare = tree_of(MARKUP, &cascade, None);
        assert!(!Arc::ptr_eq(&bare, &tree_of(MARKUP, &cascade, None)));
    }
}

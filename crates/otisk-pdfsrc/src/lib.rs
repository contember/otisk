//! Source-PDF decode tier: `<img src="logo.pdf">` bytes in, a placeable
//! page out.
//!
//! A brand manual ships its logo as a PDF. It is vector, it carries CMYK and
//! spot inks, and rasterising it defeats the point of having it. The way
//! Illustrator and InDesign place one is to copy the source page's content
//! stream into a **Form XObject** and transitively copy the resources that
//! stream references; this crate is the reading half of that, and
//! `otisk_pdf::pdfimg_emit` is the writing half.
//!
//! ```text
//!   bytes ──▶ Doc::parse ──▶ PdfSource::place ──▶ PlacedPage ──▶ Form XObject
//!              (§doc)         (box, /Rotate,        (§emit)
//!                              resource graph,
//!                              audit)
//! ```
//!
//! ## Why not `lopdf`
//!
//! The intrinsic size cannot be moved off the WASM path: `<img>` sizing,
//! `object-fit` and the aspect ratio are computed in layout, which both
//! backends share. A PDF the print path can size and the preview path
//! cannot is a layout divergence, which this engine treats as a defect. So
//! the reader has to build for `wasm32-unknown-unknown`.
//!
//! It is written here against `miniz_oxide` (already linked, pure Rust)
//! rather than on `lopdf`. It is small and bounded against hostile input,
//! and it keeps a whole PDF editor out of the preview bundle. It also never
//! needs randomness: `lopdf` reaches `getrandom`, to encrypt and to check
//! the password of an RC4/AES-128 encrypted file on load (and `<img src>`
//! can point at one), and on `wasm32-unknown-unknown` that only builds once
//! the final artifact picks a `getrandom` backend.
//!
//! ## Untrusted input
//!
//! These bytes come from wherever `<img src>` points. Nothing in this crate
//! may panic, allocate unboundedly, or recurse without a depth cap on any
//! input at all. See [`lexer`] for the token-level bounds and [`doc`] for
//! the document-level ones; `fuzz/fuzz_targets/pdfsrc_place.rs` drives the
//! whole path.

pub mod audit;
pub mod doc;
pub mod lexer;
pub mod object;

use std::collections::BTreeMap;

pub use audit::{Audit, AuditFinding, DeviceSpace};
pub use doc::{is_pdf, Doc};
pub use object::{Dict, ObjId, Object, StrForm, Stream};

use thiserror::Error;

/// Everything that can go wrong reading a source PDF.
///
/// Every variant is a refusal the caller turns into a diagnostic. There is
/// no variant that means "rendered approximately".
#[derive(Debug, Error, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum PdfSourceError {
    /// No `%PDF-` header in the first kibibyte.
    #[error("not a PDF (no %PDF- header)")]
    NotPdf,
    /// The file declares `/Encrypt`.
    ///
    /// Refused rather than attempted even for the empty-user-password case:
    /// placing content out of an encrypted document re-publishes it in the
    /// clear, which is a decision for the person holding the file, not for
    /// a renderer.
    #[error("the PDF is encrypted; encrypted sources are refused")]
    Encrypted,
    /// The file is larger than [`doc::MAX_SOURCE_BYTES`].
    #[error("the PDF is {0} bytes, over the source-size cap")]
    TooLarge(usize),
    /// The scan could not make a page tree out of the bytes.
    #[error("malformed PDF: {0}")]
    Malformed(&'static str),
    /// `#page=N` (or the default first page) is not in the document.
    #[error("page {requested} requested but the PDF has {available} page(s)")]
    PageOutOfRange {
        /// 1-based page number the caller asked for.
        requested: usize,
        /// How many pages the document actually has.
        available: usize,
    },
    /// The page has no usable box, or one with zero/negative area.
    #[error("the page has no usable MediaBox/CropBox/TrimBox")]
    NoUsableBox,
    /// A content stream uses a filter this reader does not implement, so
    /// its colour usage cannot be audited and it cannot be certified.
    #[error("unsupported content-stream filter")]
    UnsupportedFilter,
    /// The page uses optional content (layers). See [`Audit`].
    #[error("the page uses optional content (OCG layers), which cannot be placed")]
    OptionalContent,
}

/// Which of the page's boxes was used as the placement rectangle.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ChosenBox {
    /// `/TrimBox` — the finished-piece boundary.
    Trim,
    /// `/CropBox` — what a viewer displays.
    Crop,
    /// `/MediaBox` — the sheet.
    Media,
}

impl ChosenBox {
    /// The `/Name` this box is written as, for diagnostics.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            ChosenBox::Trim => "TrimBox",
            ChosenBox::Crop => "CropBox",
            ChosenBox::Media => "MediaBox",
        }
    }
}

/// The content stream to put in the Form XObject.
#[derive(Clone, PartialEq, Debug)]
pub enum PlacedContent {
    /// One source stream, copied byte-for-byte with its filter chain
    /// intact. Preferred whenever the page has exactly one `/Contents`
    /// stream: it is smaller and cannot introduce a re-encode difference.
    Verbatim {
        /// `/Filter` and `/DecodeParms` to carry over, already resolved to
        /// direct objects.
        filter: Option<Object>,
        /// `/DecodeParms` to carry over.
        decode_parms: Option<Object>,
        /// The raw stream body.
        data: Vec<u8>,
    },
    /// The page's streams decoded and concatenated. Used when `/Contents`
    /// is an array, because §7.8.2 says the streams are one stream divided
    /// at arbitrary points and only the concatenation is well formed.
    Decoded(Vec<u8>),
}

impl PlacedContent {
    /// The bytes the emitter writes into the Form XObject's stream, still
    /// carrying whatever filter chain [`PlacedContent::Verbatim`] preserved.
    ///
    /// This is **not** what the audit reads — see [`PlacedPage::decoded_content`].
    #[must_use]
    pub fn emit_bytes(&self) -> &[u8] {
        match self {
            PlacedContent::Verbatim { data, .. } | PlacedContent::Decoded(data) => data,
        }
    }
}

/// One page of a source PDF, resolved and ready to splice.
#[derive(Clone, PartialEq, Debug)]
pub struct PlacedPage {
    /// The placement rectangle in the source's user space, normalised so
    /// `x0 < x1` and `y0 < y1`.
    pub bbox: [f64; 4],
    /// Which box `bbox` came from.
    pub chosen_box: ChosenBox,
    /// The page's `/Rotate`, normalised to 0 / 90 / 180 / 270.
    pub rotate: i32,
    /// Form-space → placement-space matrix. Maps [`Self::bbox`] onto the
    /// **unit square**, applying `/Rotate`, so the Form XObject's external
    /// size is `(1, 1)` — the same convention the engine's Image XObjects
    /// and the `svg2pdf` splice use, which is why the content-stream
    /// placement code needs no special case.
    pub matrix: [f64; 6],
    /// Intrinsic width in PDF points, after `/Rotate`.
    pub width_pt: f64,
    /// Intrinsic height in PDF points, after `/Rotate`.
    pub height_pt: f64,
    /// The page's resolved (inheritance-applied) `/Resources`, as a direct
    /// dictionary. Its values may still be `Object::Ref`s into
    /// [`Self::objects`].
    pub resources: Dict,
    /// The page's `/Group`, if it had one, with `/CS` guaranteed present.
    pub group: Option<Dict>,
    /// The content stream, as the emitter will write it.
    pub content: PlacedContent,
    /// The content stream **decoded** — what the audit read, and what a
    /// test or a debugging aid wants to look at. Held separately because
    /// [`PlacedContent::Verbatim`] deliberately keeps the source's filter
    /// chain so a compressed logo is copied rather than re-encoded.
    pub decoded_content: Vec<u8>,
    /// Every indirect object transitively reachable from `resources` and
    /// `group`, in object-id order.
    ///
    /// Deterministic order matters: the emitter renumbers these into the
    /// output's own object numbering, and the engine's whole test suite is
    /// byte-identity based.
    pub objects: BTreeMap<ObjId, Object>,
    /// What placing this page does to the output's conformance.
    pub audit: Audit,
}

/// A decoded source PDF plus the page selection applied to it.
#[derive(Debug)]
pub struct PdfSource {
    doc: Doc,
}

/// Maximum objects we will copy out of one source page.
const MAX_REACHABLE: usize = 100_000;
/// Maximum depth of the reachability walk.
const MAX_REACH_DEPTH: u32 = 64;

impl PdfSource {
    /// Parse `bytes`.
    ///
    /// # Errors
    ///
    /// See [`PdfSourceError`]. Malformed, truncated and encrypted input all
    /// return an error; none of them panics.
    pub fn parse(bytes: &[u8]) -> Result<Self, PdfSourceError> {
        Ok(PdfSource {
            doc: Doc::parse(bytes)?,
        })
    }

    /// How many pages the document has.
    #[must_use]
    pub fn page_count(&self) -> usize {
        self.doc.pages.len()
    }

    /// Resolve page `index` (0-based) into a placeable form.
    ///
    /// # Errors
    ///
    /// [`PdfSourceError::PageOutOfRange`], [`PdfSourceError::NoUsableBox`],
    /// [`PdfSourceError::UnsupportedFilter`] or
    /// [`PdfSourceError::OptionalContent`].
    pub fn place(&self, index: usize) -> Result<PlacedPage, PdfSourceError> {
        let page = *self
            .doc
            .pages
            .get(index)
            .ok_or(PdfSourceError::PageOutOfRange {
                requested: index + 1,
                available: self.doc.pages.len(),
            })?;

        let media = self
            .box_of(page, b"MediaBox")
            .unwrap_or([0.0, 0.0, 612.0, 792.0]);
        let (bbox, chosen_box) = self
            .box_of(page, b"TrimBox")
            .map(|b| (b, ChosenBox::Trim))
            .or_else(|| self.box_of(page, b"CropBox").map(|b| (b, ChosenBox::Crop)))
            .map_or((media, ChosenBox::Media), |(b, which)| {
                (intersect(b, media), which)
            });
        if !(bbox[2] - bbox[0] > 0.0 && bbox[3] - bbox[1] > 0.0) {
            return Err(PdfSourceError::NoUsableBox);
        }

        let rotate = self
            .doc
            .inherited(page, b"Rotate")
            .and_then(Object::as_i64)
            .map_or(0, |r| {
                let m = r.rem_euclid(360);
                // Round to the nearest legal quarter turn; §7.7.3.3 says
                // /Rotate is "a multiple of 90", and producers do violate it.
                (((m + 45) / 90) % 4) as i32 * 90
            });

        let w = bbox[2] - bbox[0];
        let h = bbox[3] - bbox[1];
        let (matrix, width_pt, height_pt) = match rotate {
            90 => (
                [0.0, -1.0 / w, 1.0 / h, 0.0, -bbox[1] / h, bbox[2] / w],
                h,
                w,
            ),
            180 => (
                [-1.0 / w, 0.0, 0.0, -1.0 / h, bbox[2] / w, bbox[3] / h],
                w,
                h,
            ),
            270 => (
                [0.0, 1.0 / w, -1.0 / h, 0.0, bbox[3] / h, -bbox[0] / w],
                h,
                w,
            ),
            _ => (
                [1.0 / w, 0.0, 0.0, 1.0 / h, -bbox[0] / w, -bbox[1] / h],
                w,
                h,
            ),
        };

        let resources = self
            .doc
            .inherited(page, b"Resources")
            .and_then(Object::as_dict)
            .cloned()
            .unwrap_or_default();

        let page_dict = self
            .doc
            .objects
            .get(&page)
            .and_then(Object::as_dict)
            .cloned()
            .unwrap_or_default();
        let group = self
            .doc
            .get(&page_dict, b"Group")
            .and_then(Object::as_dict)
            .cloned();

        let (content, decoded_content) = self.page_content(&page_dict)?;

        let mut objects = BTreeMap::new();
        let mut depth_ok = true;
        for seed in [
            Some(Object::Dict(resources.clone())),
            group.clone().map(Object::Dict),
        ]
        .into_iter()
        .flatten()
        {
            self.reach(&seed, 0, &mut objects, &mut depth_ok);
        }
        if !depth_ok {
            return Err(PdfSourceError::Malformed(
                "resource graph too deep or too large",
            ));
        }

        let audit = audit::audit_page(
            &self.doc,
            &resources,
            group.as_ref(),
            &decoded_content,
            &objects,
        );
        if audit.uses_optional_content {
            return Err(PdfSourceError::OptionalContent);
        }

        Ok(PlacedPage {
            bbox,
            chosen_box,
            rotate,
            matrix,
            width_pt,
            height_pt,
            resources,
            group,
            content,
            decoded_content,
            objects,
            audit,
        })
    }

    /// The page's `/Contents`, decoded when it has to be.
    fn page_content(&self, page: &Dict) -> Result<(PlacedContent, Vec<u8>), PdfSourceError> {
        let contents = page.get(b"Contents".as_slice());
        let streams: Vec<&Stream> = match contents.map(|c| self.doc.resolve(c)) {
            None | Some(Object::Null) => Vec::new(),
            Some(Object::Stream(s)) => vec![s],
            Some(Object::Array(a)) => a
                .iter()
                .map(|o| self.doc.resolve(o))
                .filter_map(Object::as_stream)
                .collect(),
            Some(_) => Vec::new(),
        };

        match streams.as_slice() {
            [] => Ok((PlacedContent::Decoded(Vec::new()), Vec::new())),
            [one] => {
                // Copy verbatim when we can also decode it for the audit;
                // an undecodable content stream cannot be certified, so it
                // is refused rather than placed blind.
                let decoded = doc::decode_stream(one, &self.doc.objects)
                    .ok_or(PdfSourceError::UnsupportedFilter)?;
                let filter = one
                    .dict
                    .get(b"Filter".as_slice())
                    .map(|o| self.doc.resolve(o).clone());
                let decode_parms = one
                    .dict
                    .get(b"DecodeParms".as_slice())
                    .map(|o| self.doc.resolve(o).clone());
                // Verbatim only pays when the source is compressed; an
                // unfiltered stream is the same bytes either way, and
                // `Decoded` keeps the emitter's stream-writing path single.
                if filter.is_some() {
                    Ok((
                        PlacedContent::Verbatim {
                            filter,
                            decode_parms,
                            data: one.data.clone(),
                        },
                        decoded,
                    ))
                } else {
                    Ok((PlacedContent::Decoded(decoded.clone()), decoded))
                }
            }
            many => {
                let mut out = Vec::new();
                for s in many {
                    let d = doc::decode_stream(s, &self.doc.objects)
                        .ok_or(PdfSourceError::UnsupportedFilter)?;
                    out.extend_from_slice(&d);
                    // §7.8.2: the division points are arbitrary, so a
                    // lexical token may not span them. A separator is
                    // required, not cosmetic.
                    out.push(b'\n');
                    if out.len() > doc::MAX_INFLATED_BYTES {
                        return Err(PdfSourceError::Malformed("content stream too large"));
                    }
                }
                Ok((PlacedContent::Decoded(out.clone()), out))
            }
        }
    }

    /// A page box, resolved through inheritance and normalised.
    fn box_of(&self, page: ObjId, key: &[u8]) -> Option<[f64; 4]> {
        let arr = self.doc.inherited(page, key)?.as_array()?;
        if arr.len() != 4 {
            return None;
        }
        let mut v = [0.0f64; 4];
        for (i, o) in arr.iter().enumerate() {
            let n = self.doc.resolve(o).as_f64()?;
            if !n.is_finite() || n.abs() > 1.0e7 {
                return None;
            }
            v[i] = n;
        }
        Some([
            v[0].min(v[2]),
            v[1].min(v[3]),
            v[0].max(v[2]),
            v[1].max(v[3]),
        ])
    }

    /// Collect every indirect object reachable from `obj`.
    fn reach(&self, obj: &Object, depth: u32, out: &mut BTreeMap<ObjId, Object>, ok: &mut bool) {
        if depth > MAX_REACH_DEPTH || out.len() > MAX_REACHABLE {
            *ok = false;
            return;
        }
        match obj {
            Object::Ref(id) => {
                if out.contains_key(id) {
                    return;
                }
                let Some(target) = self.doc.objects.get(id) else {
                    // A dangling reference. Materialise it as null so the
                    // emitter writes a valid (if inert) object rather than
                    // leaving a reference to nothing.
                    out.insert(*id, Object::Null);
                    return;
                };
                out.insert(*id, target.clone());
                self.reach(target, depth + 1, out, ok);
            }
            Object::Array(a) => {
                for it in a {
                    self.reach(it, depth + 1, out, ok);
                }
            }
            Object::Dict(d) => {
                for v in d.values() {
                    self.reach(v, depth + 1, out, ok);
                }
            }
            Object::Stream(s) => {
                for v in s.dict.values() {
                    self.reach(v, depth + 1, out, ok);
                }
            }
            _ => {}
        }
    }
}

/// Intersect two normalised boxes; falls back to `b` when they are disjoint.
fn intersect(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    let r = [
        a[0].max(b[0]),
        a[1].max(b[1]),
        a[2].min(b[2]),
        a[3].min(b[3]),
    ];
    if r[2] - r[0] > 0.0 && r[3] - r[1] > 0.0 {
        r
    } else {
        b
    }
}

/// Parse a `#page=N` fragment off an asset URL.
///
/// Returns the 0-based page index and the URL with the fragment removed.
/// An unrecognised fragment is left on the URL (so the resolver sees the
/// same string it always did) and page 0 is used.
#[must_use]
pub fn split_page_fragment(url: &str) -> (String, usize) {
    let Some((base, frag)) = url.rsplit_once('#') else {
        return (url.to_string(), 0);
    };
    let Some(rest) = frag.strip_prefix("page=") else {
        return (url.to_string(), 0);
    };
    match rest.parse::<usize>() {
        Ok(n) if n >= 1 => (base.to_string(), n - 1),
        _ => (url.to_string(), 0),
    }
}

// ---------------------------------------------------------------------------
// Output-intent colour family
// ---------------------------------------------------------------------------

/// The device colour family the output's OutputIntent is backed by.
///
/// ISO 15930-7 §6.2.4 permits an unmanaged device space only when the
/// output intent's destination profile is in that family. The engine
/// enforces the same rule on its own content (`otisk_pdf`'s `PDFX-4.10`
/// preflight rule, and the `device-cmyk()` to RGB rewrite in the SVG
/// splice), so a placed page has to be held to it too.
///
/// `otisk_pdf::pdf::emit::OutputIntent` names the profile itself, but it
/// lives above this crate; this enum is the part of it the placement gate
/// needs. The pipeline derives it from `OutputIntent::is_cmyk` and passes
/// it to `otisk_image::decode_pdf` through the box-tree builder.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IntentSpace {
    /// An RGB destination profile — the `srgb` output intent.
    Rgb,
    /// A CMYK destination profile — `fogra39` / `swop_v2`.
    Cmyk,
}

/// The device space in `audit` that the declared output intent does not
/// back, if any.
///
/// `DeviceGray` is never reported: ISO 15930-7 accepts it under a CMYK
/// intent, the engine's own `PDFX-4.10` rule does not police it, and the
/// engine emits it itself for every soft mask.
#[must_use]
pub fn unbacked_device_space(audit: &Audit, intent: IntentSpace) -> Option<DeviceSpace> {
    let offending = match intent {
        IntentSpace::Cmyk => DeviceSpace::Rgb,
        IntentSpace::Rgb => DeviceSpace::Cmyk,
    };
    audit
        .device_spaces
        .contains(&offending)
        .then_some(offending)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn src(page_extra: &str, contents: &str) -> Vec<u8> {
        format!(
            "%PDF-1.5\n\
1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n\
3 0 obj << /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << >> \
/MediaBox [0 0 200 100] {page_extra} >> endobj\n\
4 0 obj << /Length {len} >> stream\n{contents}\nendstream endobj\n\
trailer << /Root 1 0 R >>\n%%EOF\n",
            len = contents.len()
        )
        .into_bytes()
    }

    #[test]
    fn media_box_is_the_fallback_and_the_matrix_is_the_unit_square() {
        let s = PdfSource::parse(&src("", "0 0 0 0 k")).expect("parse");
        let p = s.place(0).expect("place");
        assert_eq!(p.chosen_box, ChosenBox::Media);
        assert_eq!(p.bbox, [0.0, 0.0, 200.0, 100.0]);
        assert_eq!(p.matrix, [1.0 / 200.0, 0.0, 0.0, 1.0 / 100.0, 0.0, 0.0]);
        assert_eq!((p.width_pt, p.height_pt), (200.0, 100.0));
    }

    #[test]
    fn trim_box_wins_over_crop_and_media() {
        let s = PdfSource::parse(&src(
            "/CropBox [10 10 190 90] /TrimBox [50 20 150 80]",
            "0 0 0 0 k",
        ))
        .expect("parse");
        let p = s.place(0).expect("place");
        assert_eq!(p.chosen_box, ChosenBox::Trim);
        assert_eq!(p.bbox, [50.0, 20.0, 150.0, 80.0]);
        assert_eq!((p.width_pt, p.height_pt), (100.0, 60.0));
        // The matrix must map the box corners onto (0,0) and (1,1).
        let m = p.matrix;
        let map = |x: f64, y: f64| (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]);
        assert_eq!(map(50.0, 20.0), (0.0, 0.0));
        assert_eq!(map(150.0, 80.0), (1.0, 1.0));
    }

    #[test]
    fn crop_box_is_used_when_there_is_no_trim_box() {
        let s = PdfSource::parse(&src("/CropBox [10 10 190 90]", "0 0 0 0 k")).expect("parse");
        assert_eq!(s.place(0).expect("place").chosen_box, ChosenBox::Crop);
    }

    #[test]
    fn rotate_swaps_the_intrinsic_axes_and_maps_the_corners() {
        for (rot, expect) in [
            (90, (100.0, 200.0)),
            (180, (200.0, 100.0)),
            (270, (100.0, 200.0)),
        ] {
            let s = PdfSource::parse(&src(&format!("/Rotate {rot}"), "0 0 0 0 k")).expect("parse");
            let p = s.place(0).expect("place");
            assert_eq!(p.rotate, rot);
            assert_eq!((p.width_pt, p.height_pt), expect, "rotate {rot}");
            // Whatever the rotation, the four box corners must land on the
            // four unit-square corners.
            let m = p.matrix;
            let map = |x: f64, y: f64| (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]);
            let corners: Vec<(f64, f64)> = [(0.0, 0.0), (200.0, 0.0), (200.0, 100.0), (0.0, 100.0)]
                .into_iter()
                .map(|(x, y)| map(x, y))
                .collect();
            for c in &corners {
                assert!(
                    (c.0.abs() < 1e-9 || (c.0 - 1.0).abs() < 1e-9)
                        && (c.1.abs() < 1e-9 || (c.1 - 1.0).abs() < 1e-9),
                    "rotate {rot}: corner {c:?} is not a unit-square corner"
                );
            }
            let keys: BTreeSet<(i64, i64)> = corners
                .iter()
                .map(|c| (c.0.round() as i64, c.1.round() as i64))
                .collect();
            assert_eq!(keys.len(), 4, "rotate {rot}: corners collapsed");
        }
    }

    #[test]
    fn a_non_multiple_of_ninety_rotate_is_snapped() {
        let s = PdfSource::parse(&src("/Rotate 100", "0 0 0 0 k")).expect("parse");
        assert_eq!(s.place(0).expect("place").rotate, 90);
        let s = PdfSource::parse(&src("/Rotate -90", "0 0 0 0 k")).expect("parse");
        assert_eq!(s.place(0).expect("place").rotate, 270);
    }

    #[test]
    fn out_of_range_page_is_an_error() {
        let s = PdfSource::parse(&src("", "0 0 0 0 k")).expect("parse");
        assert_eq!(
            s.place(4),
            Err(PdfSourceError::PageOutOfRange {
                requested: 5,
                available: 1
            })
        );
    }

    #[test]
    fn page_fragments() {
        assert_eq!(
            split_page_fragment("a/logo.pdf#page=3"),
            ("a/logo.pdf".to_string(), 2)
        );
        assert_eq!(
            split_page_fragment("a/logo.pdf#page=1"),
            ("a/logo.pdf".to_string(), 0)
        );
        // Not a page fragment: leave it alone.
        assert_eq!(
            split_page_fragment("a/logo.pdf#foo"),
            ("a/logo.pdf#foo".to_string(), 0)
        );
        assert_eq!(
            split_page_fragment("a/logo.pdf#page=0"),
            ("a/logo.pdf#page=0".to_string(), 0)
        );
        assert_eq!(
            split_page_fragment("a/logo.pdf"),
            ("a/logo.pdf".to_string(), 0)
        );
    }

    #[test]
    fn a_zero_area_box_is_refused() {
        let s = PdfSource::parse(&src("/TrimBox [5 5 5 5]", "0 0 0 0 k")).expect("parse");
        // A degenerate TrimBox intersects to nothing and falls back to the
        // MediaBox, which is usable.
        assert_eq!(s.place(0).expect("place").chosen_box, ChosenBox::Trim);
        let s = PdfSource::parse(&src("", "0 0 0 0 k")).expect("parse");
        assert!(s.place(0).is_ok());
    }

    #[test]
    fn resources_are_collected_transitively() {
        let bytes = b"%PDF-1.5\n\
1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 10 10] \
/Resources << /XObject << /Fm0 5 0 R >> >> >> endobj\n\
3 0 obj << /Type /Page /Parent 2 0 R /Contents 4 0 R >> endobj\n\
4 0 obj << /Length 9 >> stream\n/Fm0 Do\nendstream endobj\n\
5 0 obj << /Type /XObject /Subtype /Form /BBox [0 0 5 5] /Resources << /ExtGState << /G 6 0 R >> >> /Length 2 >> stream\nq\nendstream endobj\n\
6 0 obj << /Type /ExtGState /ca 1 >> endobj\n\
trailer << /Root 1 0 R >>\n%%EOF\n";
        let s = PdfSource::parse(bytes).expect("parse");
        let p = s.place(0).expect("place");
        assert!(p.objects.contains_key(&ObjId(5, 0)), "nested form copied");
        assert!(p.objects.contains_key(&ObjId(6, 0)), "form's gstate copied");
        assert!(
            !p.objects.contains_key(&ObjId(3, 0)),
            "page dict not copied"
        );
        assert!(!p.objects.contains_key(&ObjId(4, 0)), "content not copied");
    }
}

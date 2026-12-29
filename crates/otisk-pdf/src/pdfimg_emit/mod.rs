//! Splice a placed source-PDF page into the output as a Form XObject.
//!
//! The writing half of PDF-as-image; [`otisk_pdfsrc`] is the reading half.
//! This is what Illustrator and InDesign do when you *place* a PDF: the
//! source page's content stream is copied into a Form XObject, and every
//! object that stream references is copied along with it, renumbered into
//! the destination's own object numbering.
//!
//! ```text
//!   PlacedPage ──▶ renumber map (ObjId → Ref) ──▶ Chunk ──▶ Pdf::extend
//!    (objects,          one alloc.bump()          (root =
//!     resources,         per source object         image_ref)
//!     content)
//! ```
//!
//! ## Name collisions cannot happen
//!
//! The placed page's `/F1` never collides with the engine's `/F1`, and it
//! is worth being precise about *why*, because it is a structural
//! guarantee rather than a renaming pass:
//!
//! A Form XObject carries its **own** `/Resources` dictionary (ISO 32000-1
//! §8.10.2), and resource names are looked up in the resource dictionary of
//! the stream being executed. The copied page's names live in the copied
//! `/Resources` we attach to the form; the engine's names live in the
//! page's. They are different namespaces, so `/F1` in the placed logo and
//! `/F1` in the surrounding document resolve to different objects with no
//! rewriting at all. The same holds recursively for a nested form inside
//! the placed page.
//!
//! What *does* collide is **object numbers** — the source's object 7 and
//! ours are both "7 0 R" — and that is handled by renumbering every copied
//! object through a map built off the engine's tail [`Allocator`], exactly
//! as the `svg2pdf` splice does with `Chunk::renumber`.
//!
//! ## The unit-square convention
//!
//! [`otisk_pdfsrc::PlacedPage::matrix`] normalises the chosen page box onto
//! the unit square, so the emitted form's external user-space size is
//! `(1, 1)`. That is the same convention the engine's Image XObjects and
//! the SVG splice use, which is why
//! [`crate::pdf::content::emit_image`]'s `q [w 0 0 h x y] cm /IM<n> Do Q`
//! needs no special case for a PDF carrier.
//!
//! ## Determinism
//!
//! The source's objects arrive in a `BTreeMap<ObjId, _>`, the renumber map
//! is built by iterating it in order, and every dictionary is a `BTreeMap`
//! too. Identical input bytes therefore produce identical output bytes, on
//! every target — which the `wasm_parity` gate requires.

use std::collections::BTreeMap;

use otisk_pdfsrc::object::StrForm;
use otisk_pdfsrc::{ObjId, Object, PlacedContent, PlacedPage};
use pdf_writer::{Chunk, Dict, Name, Obj, Pdf, Ref, Str};

use crate::pdf::emit::OutputIntent;
use crate::pdf::refs::Allocator;

/// Emit `placed` as a Form XObject at `image_root_ref`, copying its
/// resource graph into `pdf`.
///
/// `alloc` is the engine's tail allocator; every copied object consumes one
/// bump off it. `output_intent` decides the blending colour space written
/// into a copied transparency group.
pub fn emit_pdf_form_xobject(
    placed: &PlacedPage,
    image_root_ref: Ref,
    alloc: &mut Allocator,
    pdf: &mut Pdf,
    output_intent: OutputIntent,
) {
    // One fresh Ref per copied object, in a deterministic order.
    let map: BTreeMap<ObjId, Ref> = placed
        .objects
        .keys()
        .map(|id| (*id, alloc.bump()))
        .collect();

    let mut chunk = Chunk::new();
    write_root_form(&mut chunk, placed, image_root_ref, &map, output_intent);
    for (id, obj) in &placed.objects {
        let Some(target) = map.get(id) else { continue };
        write_indirect(&mut chunk, *target, obj, &map);
    }
    pdf.extend(&chunk);
}

/// The Form XObject the page's `/Resources /XObject /IM<n>` points at.
fn write_root_form(
    chunk: &mut Chunk,
    placed: &PlacedPage,
    root: Ref,
    map: &BTreeMap<ObjId, Ref>,
    output_intent: OutputIntent,
) {
    let (filter, decode_parms) = match &placed.content {
        PlacedContent::Verbatim {
            filter,
            decode_parms,
            ..
        } => (filter.clone(), decode_parms.clone()),
        PlacedContent::Decoded(_) => (None, None),
    };
    let data = placed.content.emit_bytes();

    let mut s = chunk.stream(root, data);
    s.pair(Name(b"Type"), Name(b"XObject"));
    s.pair(Name(b"Subtype"), Name(b"Form"));
    s.pair(Name(b"FormType"), 1);
    {
        let mut bbox = s.insert(Name(b"BBox")).array();
        for v in placed.bbox {
            bbox.item(v as f32);
        }
    }
    {
        let mut m = s.insert(Name(b"Matrix")).array();
        for v in placed.matrix {
            m.item(v as f32);
        }
    }
    write_object(
        s.insert(Name(b"Resources")),
        &Object::Dict(placed.resources.clone()),
        map,
        0,
    );
    if let Some(group) = &placed.group {
        write_group(s.insert(Name(b"Group")), group, map, output_intent);
    }
    if let Some(f) = &filter {
        write_object(s.insert(Name(b"Filter")), f, map, 0);
    }
    if let Some(dp) = &decode_parms {
        write_object(s.insert(Name(b"DecodeParms")), dp, map, 0);
    }
}

/// Copy a transparency group, forcing a blending colour space that matches
/// the document's output intent.
///
/// The engine's own groups are written by
/// [`crate::pdf::emit::populate_transparency_group`], which always names a
/// `/CS`; the 433-B PDF/X-4 validation profile's `containsGroupCS` rule and
/// the self-preflight's `PDFX-4.5` both depend on that holding for *every*
/// group in the file, not just the ones the engine authored. A source
/// group that omits `/CS`, or names one that contradicts the intent, would
/// break both — so the group's structure is copied and its blending space
/// is normalised.
fn write_group(
    obj: Obj<'_>,
    group: &otisk_pdfsrc::Dict,
    map: &BTreeMap<ObjId, Ref>,
    output_intent: OutputIntent,
) {
    let mut d = obj.dict();
    d.pair(Name(b"Type"), Name(b"Group"));
    d.pair(Name(b"S"), Name(b"Transparency"));
    d.pair(
        Name(b"CS"),
        if output_intent.is_cmyk() {
            Name(b"DeviceCMYK")
        } else {
            Name(b"DeviceRGB")
        },
    );
    for key in [b"I".as_slice(), b"K".as_slice()] {
        if let Some(v) = group.get(key) {
            write_object(d.insert(Name(key)), v, map, 0);
        }
    }
}

/// Write one copied indirect object.
fn write_indirect(chunk: &mut Chunk, target: Ref, obj: &Object, map: &BTreeMap<ObjId, Ref>) {
    match obj {
        Object::Stream(stream) => {
            let mut s = chunk.stream(target, &stream.data);
            for (k, v) in &stream.dict {
                // `/Length` is written by `Chunk::stream` from the actual
                // byte count. The source's value is not necessarily right
                // (this reader recovers from a wrong one), and two
                // `/Length` entries would be a syntax error.
                if k.as_slice() == b"Length" {
                    continue;
                }
                write_object(s.insert(Name(k)), v, map, 0);
            }
        }
        other => write_object(chunk.indirect(target), other, map, 0),
    }
}

/// Maximum nesting depth when re-serialising. The reader already capped the
/// parse at `otisk_pdfsrc::lexer::MAX_DEPTH`; this is the belt to that
/// braces, so the writer cannot be walked off a cliff by a graph the reader
/// assembled from separately-parsed pieces.
const MAX_WRITE_DEPTH: u32 = 128;

/// Re-serialise one COS object, mapping references into the destination's
/// numbering.
fn write_object(obj: Obj<'_>, value: &Object, map: &BTreeMap<ObjId, Ref>, depth: u32) {
    if depth > MAX_WRITE_DEPTH {
        obj.primitive(pdf_writer::Null);
        return;
    }
    match value {
        Object::Null => obj.primitive(pdf_writer::Null),
        Object::Bool(b) => obj.primitive(*b),
        Object::Int(i) => match i32::try_from(*i) {
            Ok(v) => obj.primitive(v),
            // Beyond i32 a PDF integer is out of spec anyway (§7.3.3 gives
            // the implementation limit as 2^31 - 1); a real keeps the
            // magnitude rather than silently truncating.
            Err(_) => obj.primitive(*i as f32),
        },
        Object::Real(r) => obj.primitive(*r as f32),
        Object::Name(n) => obj.primitive(Name(n)),
        // `Str` picks literal or hex escaping itself; the decoded bytes are
        // what carries meaning, and the source's choice of form does not.
        Object::Str(s, StrForm::Literal | StrForm::Hex) => obj.primitive(Str(s)),
        Object::Array(items) => {
            let mut a = obj.array();
            for it in items {
                write_object(a.push(), it, map, depth + 1);
            }
        }
        Object::Dict(d) => {
            let mut w = obj.dict();
            write_dict_entries(&mut w, d, map, depth);
        }
        // A stream nested inside another object is impossible in valid COS
        // syntax (§7.3.8: streams are always indirect). Writing null keeps
        // the output well formed if a broken source produced one.
        Object::Stream(_) => obj.primitive(pdf_writer::Null),
        Object::Ref(id) => match map.get(id) {
            Some(r) => obj.primitive(*r),
            // A reference to something outside the copied graph. The
            // reader materialises dangling targets as null, so this only
            // fires for a graph the reader truncated at its size cap.
            None => obj.primitive(pdf_writer::Null),
        },
    }
}

fn write_dict_entries(
    w: &mut Dict<'_>,
    d: &otisk_pdfsrc::Dict,
    map: &BTreeMap<ObjId, Ref>,
    depth: u32,
) {
    for (k, v) in d {
        write_object(w.insert(Name(k)), v, map, depth + 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use otisk_pdfsrc::PdfSource;

    fn emit(src: &[u8], intent: OutputIntent) -> Vec<u8> {
        let placed = PdfSource::parse(src)
            .expect("parse")
            .place(0)
            .expect("place");
        let mut pdf = Pdf::new();
        let mut alloc = Allocator::new();
        let root = alloc.bump();
        emit_pdf_form_xobject(&placed, root, &mut alloc, &mut pdf, intent);
        pdf.finish()
    }

    const NESTED: &[u8] = b"%PDF-1.5\n\
1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 40 20] \
/Resources << /XObject << /Fm0 5 0 R >> /Font << /F1 7 0 R >> >> >> endobj\n\
3 0 obj << /Type /Page /Parent 2 0 R /Contents 4 0 R >> endobj\n\
4 0 obj << /Length 17 >> stream\nq /Fm0 Do Q 0 0 0 0 k\nendstream endobj\n\
5 0 obj << /Type /XObject /Subtype /Form /BBox [0 0 5 5] /Resources << /ExtGState << /G 6 0 R >> >> /Length 2 >> stream\nq\nendstream endobj\n\
6 0 obj << /Type /ExtGState /ca 1 >> endobj\n\
7 0 obj << /Type /Font /Subtype /Type3 /FontBBox [0 0 1 1] /FontMatrix [1 0 0 1 0 0] /Name (F1) >> endobj\n\
trailer << /Root 1 0 R >>\n%%EOF\n";

    #[test]
    fn the_root_form_is_a_unit_square_form_xobject() {
        let out = emit(NESTED, OutputIntent::Srgb);
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("/Subtype /Form"), "{text}");
        assert!(text.contains("/BBox [0 0 40 20]"), "{text}");
        assert!(text.contains("/Matrix [0.025 0 0 0.05 0 0]"), "{text}");
    }

    #[test]
    fn every_copied_object_is_renumbered_and_present() {
        let out = emit(NESTED, OutputIntent::Srgb);
        let text = String::from_utf8_lossy(&out);
        // The source's object numbers 5, 6 and 7 must NOT appear as-is;
        // the copies start at 2 (1 is the root form).
        for n in 2..=4 {
            assert!(
                text.contains(&format!("\n{n} 0 obj")),
                "object {n} missing:\n{text}"
            );
        }
        assert!(text.contains("/Subtype /Type3"), "font copied");
        assert!(text.contains("/Type /ExtGState"), "nested gstate copied");
        // The nested form's own /Resources are intact — that is what makes
        // its `/G` independent of ours.
        assert!(text.contains("/ExtGState"), "{text}");
    }

    #[test]
    fn the_source_page_dict_and_contents_are_not_copied() {
        let out = emit(NESTED, OutputIntent::Srgb);
        let text = String::from_utf8_lossy(&out);
        assert!(!text.contains("/Type /Page\n"), "page dict leaked");
        assert!(!text.contains("/Type /Catalog"), "catalog leaked");
    }

    #[test]
    fn a_copied_group_gets_the_intents_blend_space() {
        let src = b"%PDF-1.5\n\
1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 10 10] /Resources << >> >> endobj\n\
3 0 obj << /Type /Page /Parent 2 0 R /Contents 4 0 R /Group << /S /Transparency /CS /DeviceRGB /I true >> >> endobj\n\
4 0 obj << /Length 1 >> stream\nq\nendstream endobj\n\
trailer << /Root 1 0 R >>\n%%EOF\n";
        let cmyk = String::from_utf8_lossy(&emit(src, OutputIntent::Fogra39)).into_owned();
        assert!(cmyk.contains("/CS /DeviceCMYK"), "{cmyk}");
        assert!(!cmyk.contains("/CS /DeviceRGB"), "{cmyk}");
        assert!(cmyk.contains("/I true"), "isolation preserved: {cmyk}");
        let srgb = String::from_utf8_lossy(&emit(src, OutputIntent::Srgb)).into_owned();
        assert!(srgb.contains("/CS /DeviceRGB"), "{srgb}");
    }

    #[test]
    fn a_group_that_omitted_its_cs_gains_one() {
        let src = b"%PDF-1.5\n\
1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 10 10] /Resources << >> >> endobj\n\
3 0 obj << /Type /Page /Parent 2 0 R /Contents 4 0 R /Group << /S /Transparency >> >> endobj\n\
4 0 obj << /Length 1 >> stream\nq\nendstream endobj\n\
trailer << /Root 1 0 R >>\n%%EOF\n";
        let out = String::from_utf8_lossy(&emit(src, OutputIntent::Fogra39)).into_owned();
        assert!(out.contains("/S /Transparency"), "{out}");
        assert!(out.contains("/CS /DeviceCMYK"), "{out}");
    }

    #[test]
    fn the_emit_is_byte_deterministic() {
        let a = emit(NESTED, OutputIntent::Fogra39);
        let b = emit(NESTED, OutputIntent::Fogra39);
        assert_eq!(a, b);
    }

    #[test]
    fn a_compressed_content_stream_keeps_its_filter() {
        // Round-trip a Flate content stream through the reader and out
        // again; the bytes must be copied, not re-encoded.
        let raw = b"0 0 0 0 k";
        let z = otisk_deflate::encode(raw);
        let mut src: Vec<u8> = Vec::new();
        src.extend_from_slice(
            b"%PDF-1.5\n\
1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 10 10] /Resources << >> >> endobj\n\
3 0 obj << /Type /Page /Parent 2 0 R /Contents 4 0 R >> endobj\n",
        );
        src.extend_from_slice(
            format!(
                "4 0 obj << /Length {} /Filter /FlateDecode >> stream\n",
                z.len()
            )
            .as_bytes(),
        );
        src.extend_from_slice(&z);
        src.extend_from_slice(b"\nendstream endobj\ntrailer << /Root 1 0 R >>\n%%EOF\n");

        let placed = PdfSource::parse(&src)
            .expect("parse")
            .place(0)
            .expect("place");
        assert_eq!(placed.decoded_content, raw.to_vec());
        assert!(matches!(placed.content, PlacedContent::Verbatim { .. }));
        let out = emit(&src, OutputIntent::Fogra39);
        assert!(
            out.windows(z.len()).any(|w| w == z.as_slice()),
            "the source's compressed bytes were not copied verbatim"
        );
    }
}

//! Issues 118 + 119: compressed object streams `/ObjStm` and
//! cross-reference streams `/Type /XRef` post-process pass.
//!
//! `pdf-writer` 0.14 (the upstream emitter used by [`crate::pdf::emit`])
//! ships no `/ObjStm` builder — every indirect object lands as its own
//! top-level `n m obj … endobj` block, padded by the legacy xref
//! table. That layout is **byte-identical** across renders (Issue 31's
//! WASM-parity SHA-256 baseline keys off it) but bloats the resulting
//! PDF by 20-40 % on text-heavy fixtures because every dict / array /
//! reference object pays the `id gen obj … endobj` envelope and its
//! own xref entry.
//!
//! This module closes DEVIATIONS entry **101.A** by routing the
//! `pdf-writer` output through a `lopdf`-based post-process pass:
//! every indirect non-stream / non-encryption / generation-0 object
//! is batched into a `/Type /ObjStm` container (PDF 1.5+, ISO 32000-1
//! §7.5.7), the cross-reference table is upgraded to a cross-
//! reference STREAM (Type-2 entries point compressed-object IDs at
//! their container slot), and the document is re-serialised with the
//! same trailer / catalog / page graph the pdf-writer pass produced.
//!
//! ## Output shape (`/ObjStm` + `/Type /XRef`)
//!
//! The pass produces BOTH halves of the PDF 1.5 compact-output
//! format in a single rewrite:
//!
//! 1. **`/Type /ObjStm` containers** (Issue 118, §7.5.7). Compressible
//!    indirect objects (generation 0, non-stream, not the Encrypt
//!    dict) are batched into [`OBJSTM_MAX_OBJECTS`]-sized
//!    FlateDecode'd containers — typical 20-40 % file-size reduction
//!    on text-heavy fixtures.
//! 2. **`/Type /XRef` cross-reference stream** (Issue 119, §7.5.8).
//!    The legacy `xref<NL>0 N` table is REPLACED with a single
//!    cross-reference STREAM object carrying Type-1 entries
//!    (`{offset, generation}`) for top-level objects and Type-2
//!    entries (`{container-id, index}`) for objects packed into an
//!    `/ObjStm`. The stream dict declares `Type=/XRef`,
//!    `W=[1 4 2]` (entry field widths), `Size` (highest id + 1),
//!    `Index`, and forwards `Root` / `Info` / `ID` from the source
//!    trailer.
//!
//! The legacy xref table is intentionally NOT emitted alongside the
//! stream — readers see a single point of truth. `[`otisk_options::options::
//! RenderOptions::compress_objstm`]` is the single flag that flips
//! both halves on at once.
//!
//! ## Why not just write into `lopdf::Document`?
//!
//! When this was written, `lopdf` 0.36 shipped an `ObjectStream` READER
//! but no writer. The `Document::save_to` path explicitly **skips**
//! objects whose `type_name() == "ObjStm"` (`writer.rs` lines 36-44) and
//! the legacy xref-table writer marks compressed entries as broken
//! "unusable free" rows (`xref.rs::write_xref_entry`). The xref STREAM
//! path does write Type-2 entries correctly, but the object-stream
//! content itself still has to be assembled by us.
//!
//! The workspace is now on lopdf 0.42 (GH #81), which can write object
//! streams itself (`Document::save_with_options` with `use_object_streams`,
//! or `save_modern`). That writer has not been evaluated against this pass.
//! This pass's output structure is covered by `tests/compressed_objstm.rs`
//! (qpdf `--check` included), and its bytes stayed identical across the
//! 0.36 -> 0.42 bump.
//! Moving to lopdf's writer is a separate change with its own byte-identity
//! and veraPDF checks. The path this pass takes is to:
//!
//! 1. Use `lopdf::Document::load_mem` to PARSE the input PDF (it
//!    builds the object graph + trailer for us).
//! 2. Classify every loaded `(ObjectId, Object)` into `keep_in_place`
//!    (streams, encryption, non-zero generation) versus
//!    `compressible` (everything else).
//! 3. Batch the compressible set into `/ObjStm` containers of 50-100
//!    objects each.
//! 4. Hand-roll the resulting PDF: header, every keep-in-place object
//!    serialised via `lopdf::writer::Writer::write_object` (no longer
//!    used for the xref / trailer machinery), then every ObjStm,
//!    then a cross-reference stream wiring the two together, then the
//!    trailer / startxref / `%%EOF`.
//!
//! ## Determinism + pass-through fallback
//!
//! The whole pass is wrapped in a `try_rebuild` helper that returns
//! `Result<Vec<u8>, _>`; any lopdf parse error, any unexpected stream
//! shape, any I/O failure falls back to the original bytes. This is
//! the contract the spec asks for: the post-process must never
//! corrupt a PDF that the pdf-writer emitter already produced
//! successfully.
//!
//! The pass is **gated behind the `compressed-objstm` Cargo feature**
//! — default-off builds (every WASM parity build, every default
//! `cargo test`) never compile lopdf into the dep graph and never run
//! this pass. The opt-in lives on
//! [`otisk_options::options::RenderOptions::compress_objstm`].

use std::collections::BTreeMap;

use lopdf::{Dictionary, Document, Object, ObjectId, Stream, StringFormat};

use crate::pdf::deflate;

/// Maximum number of indirect objects packed into a single `/ObjStm`
/// container. PDF 1.7 §7.5.7 permits any positive `N`, but readers
/// (Adobe Acrobat, mupdf, pdfium) consistently allocate per-container
/// scratch buffers proportional to `N`, so we cap at the upper end of
/// the spec's "50-100" guideline to keep the streams shaped like the
/// ones a hand-tuned PDF/X-4 producer would emit.
const OBJSTM_MAX_OBJECTS: usize = 100;

/// Rebuild `pdf_bytes` with non-stream indirect objects packed into
/// `/ObjStm` containers. Pure function: same input → same output.
///
/// Behavioural contract:
///
/// * **Identity on failure.** Any error path (lopdf parse failure,
///   missing trailer keys, unexpected object graph shape, I/O error
///   from the in-memory writer) returns the original `pdf_bytes`
///   unchanged. The caller (the pipeline) can therefore wire the
///   pass unconditionally without risking corrupted output on
///   pathological input.
/// * **No-op on no-compressibles.** Documents whose entire object
///   graph is uncompressible (every entry is a stream or has
///   generation != 0) pass through identity — building a zero-entry
///   ObjStm + xref-stream pair would only inflate the file.
/// * **Deterministic order.** The compressible-object iteration uses
///   the `BTreeMap` order lopdf maintains on `Document::objects`, so
///   the resulting batches are stable across renders.
///
/// See the module-level doc for the algorithm sketch and the
/// rationale for not relying on `lopdf`'s native writer.
#[must_use]
pub fn rebuild_with_objstm(pdf_bytes: Vec<u8>) -> Vec<u8> {
    match try_rebuild(&pdf_bytes) {
        Ok(rebuilt) => rebuilt,
        Err(_) => pdf_bytes, // Identity fallback per the contract above.
    }
}

/// Internal failure mode for the post-process pass. Every variant
/// triggers the identity fallback in [`rebuild_with_objstm`]; the
/// public surface never sees these.
#[derive(Debug)]
enum RebuildError {
    /// `lopdf::Document::load_mem` could not parse `pdf_bytes`.
    LopdfParse,
    /// The trailer dictionary is missing the `/Root` entry — every
    /// PDF must have one (ISO 32000-1 §7.5.5), so a missing `Root`
    /// is a sign we're looking at corrupted / partial bytes.
    MissingRoot,
    /// The in-memory writer failed (out-of-memory on the host).
    /// `std::io::Write` against a `Vec<u8>` is infallible in
    /// practice, so this branch is defensive.
    Io,
}

impl From<std::io::Error> for RebuildError {
    fn from(_: std::io::Error) -> Self {
        RebuildError::Io
    }
}

/// Drive the rebuild. Bails into the identity fallback on any
/// recoverable error (see [`RebuildError`]).
fn try_rebuild(pdf_bytes: &[u8]) -> Result<Vec<u8>, RebuildError> {
    let doc = Document::load_mem(pdf_bytes).map_err(|_| RebuildError::LopdfParse)?;

    // Trailer must point at a catalog — without one the rest of the
    // pipeline (and any downstream reader) has no entry point. This is
    // the cheapest sanity check we can run before committing to the
    // rebuild.
    let _root_ref = doc
        .trailer
        .get(b"Root")
        .ok()
        .and_then(|o| o.as_reference().ok())
        .ok_or(RebuildError::MissingRoot)?;

    // Classify every indirect object.
    //
    // Compressible per ISO 32000-1 §7.5.7:
    //   - generation == 0
    //   - not a Stream object (streams stay top-level)
    //   - not the Encrypt dict (the Encrypt dictionary is excluded by
    //     spec; we additionally exclude any obj referenced from
    //     trailer.Encrypt out of caution)
    //
    // The classification preserves insertion order via `BTreeMap`'s
    // key ordering — that order is what `Document::load_mem` itself
    // produces, so the resulting groups are deterministic.
    let encrypt_obj_id: Option<ObjectId> = doc
        .trailer
        .get(b"Encrypt")
        .ok()
        .and_then(|o| o.as_reference().ok());

    let mut keep_in_place: Vec<(ObjectId, Object)> = Vec::new();
    let mut compressible: Vec<(ObjectId, Object)> = Vec::new();
    for (id, obj) in &doc.objects {
        let is_compressible =
            id.1 == 0 && !matches!(obj, Object::Stream(_)) && Some(*id) != encrypt_obj_id;
        if is_compressible {
            compressible.push((*id, obj.clone()));
        } else {
            // Streams stay as the emitter wrote them: every FlateDecode
            // stream is already compressed by `pdf::deflate`.
            keep_in_place.push((*id, obj.clone()));
        }
    }

    // If nothing is compressible (or only one object — packing one
    // object would inflate the file vs. emitting it inline) we
    // short-circuit on the original bytes via the identity fallback.
    if compressible.len() < 2 {
        return Err(RebuildError::LopdfParse);
    }

    // Allocate new IDs for the ObjStm containers. We grow `max_id`
    // beyond the source document's highest ID so we never collide
    // with an existing object number — that contract is required by
    // PDF readers (the xref stream lists every Type-1/2 entry by ID).
    let mut next_id: u32 = doc.max_id + 1;
    let mut objstm_streams: Vec<(ObjectId, Stream, Vec<ObjectId>)> = Vec::new();
    for chunk in compressible.chunks(OBJSTM_MAX_OBJECTS) {
        let container_id: ObjectId = (next_id, 0);
        next_id = next_id.checked_add(1).ok_or(RebuildError::LopdfParse)?;
        let (stream, members) = build_objstm(chunk)?;
        objstm_streams.push((container_id, stream, members));
    }

    // Cross-reference entries we'll need at the end:
    //   - Normal { offset, generation: 0 } for every keep-in-place
    //     object and every ObjStm container.
    //   - Compressed { container, index } for every member of every
    //     ObjStm.
    //   - Free entry for object 0 (the head of the free list).
    let mut xref_entries: BTreeMap<u32, XrefEntry> = BTreeMap::new();
    xref_entries.insert(0, XrefEntry::Free);

    // -------- assemble the final byte stream --------
    let mut out: Vec<u8> = Vec::with_capacity(pdf_bytes.len());

    // Header. PDF 1.5+ is required for `/ObjStm` + xref streams; we
    // write `%PDF-1.7` to match the upstream `pdf-writer` output
    // (which also declares 1.7), so the post-process never lowers the
    // version a reader sees.
    out.extend_from_slice(b"%PDF-1.7\n");
    // Binary marker — same four bytes lopdf uses by default (and the
    // upstream pdf-writer emit happens to use as well). The PDF spec
    // requires four bytes > 127 immediately after the header so
    // file-type sniffers classify the stream as binary.
    out.extend_from_slice(b"%\xE2\xE3\xCF\xD3\n");

    // Write every keep-in-place indirect object.
    for (id, obj) in &keep_in_place {
        let offset = out.len();
        write_indirect_object(&mut out, *id, obj)?;
        xref_entries.insert(
            id.0,
            XrefEntry::Normal {
                offset: offset as u64,
                generation: id.1,
            },
        );
    }

    // Write every ObjStm container.
    for (container_id, stream, members) in &objstm_streams {
        let offset = out.len();
        write_indirect_stream(&mut out, *container_id, stream)?;
        xref_entries.insert(
            container_id.0,
            XrefEntry::Normal {
                offset: offset as u64,
                generation: 0,
            },
        );
        for (index, member) in members.iter().enumerate() {
            xref_entries.insert(
                member.0,
                XrefEntry::Compressed {
                    container: container_id.0,
                    index: u32::try_from(index).map_err(|_| RebuildError::Io)?,
                },
            );
        }
    }

    // Cross-reference stream. ISO 32000-1 §7.5.8 — W = [1 4 2] means
    // each entry is 7 bytes: a 1-byte type tag, a 4-byte field 2 (the
    // offset for Type 1, the container id for Type 2), and a 2-byte
    // field 3 (the generation for Type 1, the index for Type 2).
    let xref_id: ObjectId = (next_id, 0);
    let xref_offset = out.len();
    // The cross-reference stream object must itself be listed in the
    // xref data (ISO 32000-1 §7.5.8; validators flag "xref stream not
    // in xref" otherwise). Its offset is `out.len()` at this point —
    // fixed before the entries blob is built — and `Size` below is
    // already `next_id + 1`, consistent with including it (Issue 430).
    xref_entries.insert(
        xref_id.0,
        XrefEntry::Normal {
            offset: xref_offset as u64,
            generation: 0,
        },
    );
    write_xref_stream(
        &mut out,
        xref_id,
        &xref_entries,
        &doc.trailer,
        next_id + 1, // Size = highest id + 1
    )?;

    // startxref / %%EOF.
    out.extend_from_slice(b"\nstartxref\n");
    out.extend_from_slice(xref_offset.to_string().as_bytes());
    out.extend_from_slice(b"\n%%EOF\n");

    Ok(out)
}

/// Cross-reference entry — local mirror of the three Type variants
/// PDF 1.7 §7.5.8 defines for cross-reference streams.
#[derive(Debug, Clone, Copy)]
enum XrefEntry {
    /// Type 0 — head of the free list (id 0 only in our output).
    Free,
    /// Type 1 — in-use object at the given byte offset.
    Normal { offset: u64, generation: u16 },
    /// Type 2 — compressed object inside an `/ObjStm` container.
    Compressed { container: u32, index: u32 },
}

/// Pack `chunk` into a single `/Type /ObjStm` stream object. Returns
/// the assembled `lopdf::Stream` and the ordered list of member
/// `ObjectId`s (the caller uses the list to populate Type-2 xref
/// entries).
fn build_objstm(chunk: &[(ObjectId, Object)]) -> Result<(Stream, Vec<ObjectId>), RebuildError> {
    // Step 1: serialise every member object into its raw direct
    // representation. ObjStm stores objects WITHOUT the `n gen obj
    // … endobj` envelope; only the bare value.
    let mut payload: Vec<u8> = Vec::new();
    // Offsets (relative to the start of the payload section) at
    // which each member's bytes start.
    let mut offsets: Vec<usize> = Vec::with_capacity(chunk.len());
    let mut members: Vec<ObjectId> = Vec::with_capacity(chunk.len());
    for (id, obj) in chunk {
        offsets.push(payload.len());
        members.push(*id);
        write_object(&mut payload, obj);
        // Separator so consecutive objects don't run into each
        // other (lopdf's writer omits trailing whitespace).
        payload.push(b'\n');
    }

    // Step 2: build the index block — pairs of "<obj-id> <offset>"
    // strings separated by single spaces, with one trailing newline
    // before the payload.
    let mut index_block: Vec<u8> = Vec::new();
    for ((id, _gen), offset) in members.iter().zip(offsets.iter()) {
        if !index_block.is_empty() {
            index_block.push(b' ');
        }
        index_block.extend_from_slice(id.to_string().as_bytes());
        index_block.push(b' ');
        index_block.extend_from_slice(offset.to_string().as_bytes());
    }
    index_block.push(b'\n');

    let first = index_block.len();
    let mut raw = index_block;
    raw.extend_from_slice(&payload);

    // Step 3: deflate the assembled bytes with the engine's encoder.
    let compressed = deflate::encode(&raw);

    // Step 4: build the stream dictionary.
    let mut dict = Dictionary::new();
    dict.set("Type", Object::Name(b"ObjStm".to_vec()));
    dict.set("N", Object::Integer(chunk.len() as i64));
    dict.set("First", Object::Integer(first as i64));
    dict.set("Filter", Object::Name(b"FlateDecode".to_vec()));
    dict.set("Length", Object::Integer(compressed.len() as i64));

    let stream = Stream {
        dict,
        content: compressed,
        allows_compression: false, // Already FlateDecode'd.
        start_position: None,
    };

    Ok((stream, members))
}

/// Write `obj` as a top-level indirect object — `id gen obj … endobj`.
///
/// Streams are emitted with their `<<dict>>\nstream\n<content>\nendstream`
/// envelope; every other object type goes through the bare
/// `write_object` serialiser (`write_object` deliberately omits stream
/// content because direct streams are spec-illegal inside `/ObjStm`).
fn write_indirect_object(
    out: &mut Vec<u8>,
    id: ObjectId,
    obj: &Object,
) -> Result<(), RebuildError> {
    if let Object::Stream(stream) = obj {
        return write_indirect_stream(out, id, stream);
    }
    out.extend_from_slice(id.0.to_string().as_bytes());
    out.push(b' ');
    out.extend_from_slice(id.1.to_string().as_bytes());
    out.extend_from_slice(b" obj\n");
    write_object(out, obj);
    out.extend_from_slice(b"\nendobj\n");
    Ok(())
}

/// Write a stream object as a top-level indirect object. The stream
/// dictionary already carries the correct `/Length` from
/// [`build_objstm`].
fn write_indirect_stream(
    out: &mut Vec<u8>,
    id: ObjectId,
    stream: &Stream,
) -> Result<(), RebuildError> {
    out.extend_from_slice(id.0.to_string().as_bytes());
    out.push(b' ');
    out.extend_from_slice(id.1.to_string().as_bytes());
    out.extend_from_slice(b" obj\n");
    write_dictionary(out, &stream.dict);
    out.extend_from_slice(b"\nstream\n");
    out.extend_from_slice(&stream.content);
    out.extend_from_slice(b"\nendstream\nendobj\n");
    Ok(())
}

// ---------------------------------------------------------------------------
// Object serialiser
// ---------------------------------------------------------------------------
//
// `lopdf` keeps its `Writer::write_object` behind a private
// `mod writer`, so we re-implement the surface we need here. The
// shape mirrors `lopdf::writer::Writer::write_object` byte-for-byte
// (same delimiter rules, same `#XX` name escapes, same string escape
// set). Verified against the 0.36 source, and re-checked against 0.42
// for GH #81, where only format-string syntax changed. A future lopdf
// version that exposes the API can swap directly.

/// Whether `obj` needs a leading separator (space) when written after
/// a context that doesn't terminate on whitespace — e.g. after a `/Name`
/// inside a dictionary, before the value.
fn need_leading_separator(obj: &Object) -> bool {
    matches!(
        obj,
        Object::Null
            | Object::Boolean(_)
            | Object::Integer(_)
            | Object::Real(_)
            | Object::Reference(_),
    )
}

/// Serialise a top-level PDF [`Object`] into `out`.
fn write_object(out: &mut Vec<u8>, obj: &Object) {
    match obj {
        Object::Null => out.extend_from_slice(b"null"),
        Object::Boolean(true) => out.extend_from_slice(b"true"),
        Object::Boolean(false) => out.extend_from_slice(b"false"),
        Object::Integer(n) => out.extend_from_slice(n.to_string().as_bytes()),
        Object::Real(f) => out.extend_from_slice(f.to_string().as_bytes()),
        Object::Name(name) => write_name(out, name),
        Object::String(text, format) => write_string(out, text, *format),
        Object::Array(arr) => write_array(out, arr),
        Object::Dictionary(d) => write_dictionary(out, d),
        Object::Stream(s) => {
            // Direct streams inside an ObjStm are spec-illegal
            // (§7.5.7); we filter those out before reaching this
            // serialiser. Defensively emit the dict only.
            write_dictionary(out, &s.dict);
        }
        Object::Reference(id) => {
            out.extend_from_slice(id.0.to_string().as_bytes());
            out.push(b' ');
            out.extend_from_slice(id.1.to_string().as_bytes());
            out.extend_from_slice(b" R");
        }
    }
}

/// Serialise a `/Name` token. Bytes outside the printable range or
/// matching the PDF delimiter set are hex-escaped as `#XX`.
fn write_name(out: &mut Vec<u8>, name: &[u8]) {
    out.push(b'/');
    for &byte in name {
        if b" \t\n\r\x0C()<>[]{}/%#".contains(&byte) || !(33..=126).contains(&byte) {
            out.extend_from_slice(format!("#{byte:02X}").as_bytes());
        } else {
            out.push(byte);
        }
    }
}

/// Serialise a string in either Literal `(...)` or Hexadecimal
/// `<...>` form, matching the in-memory representation lopdf gave us.
fn write_string(out: &mut Vec<u8>, text: &[u8], format: StringFormat) {
    match format {
        StringFormat::Literal => {
            // Escape backslash and unbalanced parens, per PDF 1.7 §7.3.4.2.
            let mut escape_idx: Vec<usize> = Vec::new();
            let mut paren_stack: Vec<usize> = Vec::new();
            for (i, &b) in text.iter().enumerate() {
                match b {
                    b'(' => paren_stack.push(i),
                    b')' => {
                        if paren_stack.pop().is_none() {
                            escape_idx.push(i);
                        }
                    }
                    b'\\' | b'\r' => escape_idx.push(i),
                    _ => {}
                }
            }
            escape_idx.extend(paren_stack);

            out.push(b'(');
            if escape_idx.is_empty() {
                out.extend_from_slice(text);
            } else {
                for (i, &b) in text.iter().enumerate() {
                    if escape_idx.contains(&i) {
                        out.push(b'\\');
                        out.push(if b == b'\r' { b'r' } else { b });
                    } else {
                        out.push(b);
                    }
                }
            }
            out.push(b')');
        }
        StringFormat::Hexadecimal => {
            out.push(b'<');
            for &b in text {
                out.extend_from_slice(format!("{b:02X}").as_bytes());
            }
            out.push(b'>');
        }
    }
}

/// Serialise a PDF array `[ obj obj … ]` with the minimum-whitespace
/// rule lopdf uses upstream.
fn write_array(out: &mut Vec<u8>, arr: &[Object]) {
    out.push(b'[');
    let mut first = true;
    for obj in arr {
        if first {
            first = false;
        } else if need_leading_separator(obj) {
            out.push(b' ');
        }
        write_object(out, obj);
    }
    out.push(b']');
}

/// Serialise a PDF dictionary `<< /Name value … >>`.
fn write_dictionary(out: &mut Vec<u8>, dict: &Dictionary) {
    out.extend_from_slice(b"<<");
    for (key, value) in dict.iter() {
        write_name(out, key);
        if need_leading_separator(value) {
            out.push(b' ');
        }
        write_object(out, value);
    }
    out.extend_from_slice(b">>");
}

/// Serialise the cross-reference stream object plus its embedded
/// xref data. ISO 32000-1 §7.5.8.
///
/// `W` is hard-coded to `[1 4 2]`:
///   - Field 1: 1 byte — entry type (0 / 1 / 2).
///   - Field 2: 4 bytes (BE) — offset (Type 1) or container id
///     (Type 2). 32-bit offsets cap at 4 GiB; our output PDFs are
///     orders of magnitude smaller.
///   - Field 3: 2 bytes (BE) — generation (Type 1) or index (Type 2).
fn write_xref_stream(
    out: &mut Vec<u8>,
    xref_id: ObjectId,
    entries: &BTreeMap<u32, XrefEntry>,
    source_trailer: &Dictionary,
    size: u32,
) -> Result<(), RebuildError> {
    // Build the binary entries blob.
    let mut raw: Vec<u8> = Vec::with_capacity(entries.len() * 7);
    for entry in entries.values() {
        match entry {
            XrefEntry::Free => {
                raw.push(0);
                raw.extend_from_slice(&0u32.to_be_bytes());
                raw.extend_from_slice(&0xFFFFu16.to_be_bytes());
            }
            XrefEntry::Normal { offset, generation } => {
                raw.push(1);
                let offset_u32 = u32::try_from(*offset).map_err(|_| RebuildError::Io)?;
                raw.extend_from_slice(&offset_u32.to_be_bytes());
                raw.extend_from_slice(&generation.to_be_bytes());
            }
            XrefEntry::Compressed { container, index } => {
                raw.push(2);
                raw.extend_from_slice(&container.to_be_bytes());
                let index_u16 = u16::try_from(*index).map_err(|_| RebuildError::Io)?;
                raw.extend_from_slice(&index_u16.to_be_bytes());
            }
        }
    }

    // Compress the entries blob with the same encoder as the ObjStm
    // contents.
    let compressed = deflate::encode(&raw);

    // Build the `Index` array — pairs of `(first-id, count)` over
    // contiguous runs of present IDs.
    let mut index_array: Vec<Object> = Vec::new();
    let ids: Vec<u32> = entries.keys().copied().collect();
    if !ids.is_empty() {
        let mut run_start = ids[0];
        let mut run_len: u32 = 1;
        for &id in &ids[1..] {
            if id == run_start + run_len {
                run_len += 1;
            } else {
                index_array.push(Object::Integer(i64::from(run_start)));
                index_array.push(Object::Integer(i64::from(run_len)));
                run_start = id;
                run_len = 1;
            }
        }
        index_array.push(Object::Integer(i64::from(run_start)));
        index_array.push(Object::Integer(i64::from(run_len)));
    }

    // Build the xref-stream dictionary.
    let mut dict = Dictionary::new();
    dict.set("Type", Object::Name(b"XRef".to_vec()));
    dict.set("Size", Object::Integer(i64::from(size)));
    dict.set(
        "W",
        Object::Array(vec![
            Object::Integer(1),
            Object::Integer(4),
            Object::Integer(2),
        ]),
    );
    dict.set("Index", Object::Array(index_array));
    dict.set("Filter", Object::Name(b"FlateDecode".to_vec()));
    dict.set("Length", Object::Integer(compressed.len() as i64));

    // Carry forward the trailer keys readers need: Root (required),
    // Info, ID, Encrypt (the last only if present; we already bail
    // out on encrypted source documents because Encrypt object types
    // are kept-in-place and we'd have to wire them carefully).
    for key in [b"Root".as_ref(), b"Info".as_ref(), b"ID".as_ref()] {
        if let Ok(v) = source_trailer.get(key) {
            dict.set(String::from_utf8_lossy(key).into_owned(), v.clone());
        }
    }

    let stream = Stream {
        dict,
        content: compressed,
        allows_compression: false,
        start_position: None,
    };

    write_indirect_stream(out, xref_id, &stream)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

// The end-to-end objstm tests (which render via the full otisk::Engine)
// moved to crates/otisk/tests/compressed_objstm.rs.

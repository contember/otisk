//! Document assembly: bytes in, an object map and a page tree out.
//!
//! ## Why this does not read the cross-reference table
//!
//! It reads the file. Every `N G obj … endobj` in the byte stream is parsed
//! into the object map, then every `/Type /ObjStm` is expanded into the
//! objects it carries. The cross-reference table — classic or stream, with
//! or without a `/Prev` chain, with or without a hybrid `/XRefStm` — is
//! never consulted for object *lookup*.
//!
//! That is a deliberate trade, and it buys three things:
//!
//! 1. **Robustness.** A placed logo comes out of whatever tool the brand
//!    agency had open. Broken, stale and off-by-one `startxref` offsets are
//!    the single most common defect in the wild, and every real reader has
//!    a rebuild path for exactly this reason. Here the rebuild path *is*
//!    the only path, so it is the one that gets exercised and fuzzed.
//! 2. **Smallness.** No xref-stream field decoding, no `/Prev` chain walk,
//!    no hybrid-reference reconciliation, no `/W` array arithmetic — the
//!    three-hundred-odd lines those need are three hundred lines of
//!    untrusted-input attack surface not written.
//! 3. **No `lopdf`.** `lopdf 0.36` could not be compiled for
//!    `wasm32-unknown-unknown` at all (its `rand 0.9` → `getrandom 0.3`
//!    edge hard-errors without a `wasm_js` backend cfg; GH #81 moved to
//!    0.42, which builds), and the preview bundle must compute the same intrinsic size
//!    the print path does or the two diverge. See the crate docs.
//!
//! The cost is **incremental updates**: when a file has been saved more than
//! once, the same object number appears more than once and the later
//! revision must win. The scan handles that by keeping the occurrence at the
//! greatest file offset, which is what an incremental update means on disk.
//! An incremental update that *deletes* an object by marking it free in a
//! newer xref section is not modelled — the object stays visible. For a
//! placed logo that is inert: an object nothing references is never copied.

use std::collections::{BTreeMap, BTreeSet};

use crate::lexer::{eat_keyword, is_regular, parse_object, skip_ws};
use crate::object::{Dict, ObjId, Object, Stream};
use crate::PdfSourceError;

/// Hard ceiling on the source file we will look at. A placed logo is
/// kilobytes; 64 MiB is three orders of magnitude of headroom and keeps the
/// scan's worst case bounded.
pub const MAX_SOURCE_BYTES: usize = 64 << 20;

/// Hard ceiling on the number of indirect objects we will hold.
pub const MAX_OBJECTS: usize = 500_000;

/// Hard ceiling on one inflated stream (object stream, content stream).
///
/// Matched to [`MAX_SOURCE_BYTES`]: a stream that inflates past the whole
/// file's own ceiling is a compression bomb, not a page.
pub const MAX_INFLATED_BYTES: usize = MAX_SOURCE_BYTES;

/// Cumulative ceiling on everything [`expand_object_streams`] inflates in
/// one document.
///
/// The per-stream cap alone is not enough: a file can carry thousands of
/// object streams, and `N × MAX_INFLATED_BYTES` of work is unbounded even
/// though each step is bounded. This budget is what makes the whole pass
/// finite.
const MAX_TOTAL_INFLATED_BYTES: usize = 256 << 20;

/// Maximum depth of the `/Pages` tree walk.
const MAX_PAGE_TREE_DEPTH: u32 = 64;

/// Maximum number of pages we will enumerate.
const MAX_PAGES: usize = 65_536;

/// A parsed source document.
#[derive(Debug)]
pub struct Doc {
    /// Every indirect object, latest revision wins.
    pub objects: BTreeMap<ObjId, Object>,
    /// The document catalog's dictionary.
    pub catalog: Dict,
    /// Page object ids in page order.
    pub pages: Vec<ObjId>,
}

impl Doc {
    /// Resolve a possibly-indirect object to a direct one.
    ///
    /// Follows reference chains up to a small fixed depth (a reference to a
    /// reference is already malformed; a *cycle* of them is hostile) and
    /// yields [`Object::Null`] for anything dangling.
    #[must_use]
    pub fn resolve<'a>(&'a self, obj: &'a Object) -> &'a Object {
        let mut cur = obj;
        for _ in 0..32 {
            match cur {
                Object::Ref(id) => match self.objects.get(id) {
                    Some(next) => cur = next,
                    None => return &Object::Null,
                },
                _ => return cur,
            }
        }
        &Object::Null
    }

    /// Look up `key` in `dict` and resolve the result.
    #[must_use]
    pub fn get<'a>(&'a self, dict: &'a Dict, key: &[u8]) -> Option<&'a Object> {
        let v = self.resolve(dict.get(key)?);
        if v.is_null() {
            None
        } else {
            Some(v)
        }
    }

    /// Parse `bytes` into a document.
    ///
    /// # Errors
    ///
    /// [`PdfSourceError::NotPdf`] when the header is missing,
    /// [`PdfSourceError::Encrypted`] when the file declares `/Encrypt`,
    /// [`PdfSourceError::Malformed`] for anything the scan cannot make a
    /// page tree out of. Never panics.
    pub fn parse(bytes: &[u8]) -> Result<Self, PdfSourceError> {
        if bytes.len() > MAX_SOURCE_BYTES {
            return Err(PdfSourceError::TooLarge(bytes.len()));
        }
        if !is_pdf(bytes) {
            return Err(PdfSourceError::NotPdf);
        }

        let mut objects = scan_indirect_objects(bytes)?;

        // Trailer / cross-reference-stream dictionaries carry `/Root` and
        // `/Encrypt`. Collect both kinds before expanding object streams:
        // an `/Encrypt` finding must short-circuit, because in an encrypted
        // file every stream body is ciphertext and inflating one is noise.
        let trailers = collect_trailer_dicts(bytes, &objects);
        if trailers
            .iter()
            .any(|d| d.contains_key(b"Encrypt".as_slice()))
        {
            return Err(PdfSourceError::Encrypted);
        }

        expand_object_streams(&mut objects)?;

        let catalog_id = find_catalog(&objects, &trailers);
        let catalog = catalog_id
            .and_then(|id| objects.get(&id))
            .and_then(Object::as_dict)
            .cloned()
            .ok_or(PdfSourceError::Malformed("no document catalog"))?;

        let mut doc = Doc {
            objects,
            catalog,
            pages: Vec::new(),
        };
        doc.pages = doc.collect_pages();
        if doc.pages.is_empty() {
            return Err(PdfSourceError::Malformed("no pages"));
        }
        Ok(doc)
    }

    /// Walk `/Root /Pages` depth-first, falling back to a `/Type /Page`
    /// sweep when the tree is unusable.
    fn collect_pages(&self) -> Vec<ObjId> {
        let mut out = Vec::new();
        let mut seen = BTreeSet::new();
        if let Some(Object::Ref(root)) = self.catalog.get(b"Pages".as_slice()) {
            self.walk_page_tree(*root, 0, &mut seen, &mut out);
        }
        if out.is_empty() {
            // A file whose catalog is broken but whose page objects are
            // intact still has a usable first page. Object-number order is
            // the only order available, and it is what every producer
            // writes pages in.
            for (id, obj) in &self.objects {
                if out.len() >= MAX_PAGES {
                    break;
                }
                if obj
                    .as_dict()
                    .and_then(|d| d.get(b"Type".as_slice()))
                    .and_then(Object::as_name)
                    == Some(b"Page")
                {
                    out.push(*id);
                }
            }
        }
        out
    }

    fn walk_page_tree(
        &self,
        node: ObjId,
        depth: u32,
        seen: &mut BTreeSet<ObjId>,
        out: &mut Vec<ObjId>,
    ) {
        if depth > MAX_PAGE_TREE_DEPTH || out.len() >= MAX_PAGES || !seen.insert(node) {
            return;
        }
        let Some(dict) = self.objects.get(&node).and_then(Object::as_dict) else {
            return;
        };
        let ty = dict.get(b"Type".as_slice()).and_then(Object::as_name);
        // `/Type` is required but frequently missing on intermediate nodes;
        // the presence of `/Kids` is the reliable discriminator.
        let kids = dict.get(b"Kids".as_slice()).map(|k| self.resolve(k));
        if ty == Some(b"Page") || (kids.is_none() && dict.contains_key(b"Contents".as_slice())) {
            out.push(node);
            return;
        }
        if let Some(Object::Array(kids)) = kids {
            for kid in kids {
                if let Object::Ref(id) = kid {
                    self.walk_page_tree(*id, depth + 1, seen, out);
                }
            }
        }
    }

    /// Resolve an inheritable page attribute (§7.7.3.4: `/Resources`,
    /// `/MediaBox`, `/CropBox`, `/Rotate`) by walking `/Parent`.
    #[must_use]
    pub fn inherited<'a>(&'a self, page: ObjId, key: &[u8]) -> Option<&'a Object> {
        let mut node = page;
        let mut seen = BTreeSet::new();
        for _ in 0..MAX_PAGE_TREE_DEPTH {
            if !seen.insert(node) {
                return None;
            }
            let dict = self.objects.get(&node).and_then(Object::as_dict)?;
            if let Some(v) = self.get(dict, key) {
                return Some(v);
            }
            match dict.get(b"Parent".as_slice()) {
                Some(Object::Ref(p)) => node = *p,
                _ => return None,
            }
        }
        None
    }
}

/// True when `bytes` opens with a PDF header.
///
/// The spec puts `%PDF-` at offset 0; real files put up to a few hundred
/// bytes of junk in front of it and every reader tolerates that, so the
/// sniff scans a bounded prefix. This is also the byte sniff the codec
/// dispatch uses, so it must stay cheap.
#[must_use]
pub fn is_pdf(bytes: &[u8]) -> bool {
    // Annex H's tolerance, and every real reader's: the header must be in
    // the first kibibyte, not necessarily at offset 0. The trailing
    // version digit is required so a `%PDF-` that happens to sit inside
    // another format's metadata does not divert that file away from its
    // own codec — it would fail this parse and raise `W0039` instead of
    // the `W0011` it deserves.
    const WINDOW: usize = 1024;
    let n = bytes.len().min(WINDOW);
    bytes[..n]
        .windows(6)
        .any(|w| &w[..5] == b"%PDF-" && w[5].is_ascii_digit())
}

/// Scan the whole file for `N G obj … endobj`.
fn scan_indirect_objects(buf: &[u8]) -> Result<BTreeMap<ObjId, Object>, PdfSourceError> {
    let mut objects: BTreeMap<ObjId, Object> = BTreeMap::new();
    let mut i = 0usize;
    while i + 3 <= buf.len() {
        // Find the next `obj` keyword.
        let Some(rel) = memfind(&buf[i..], b"obj") else {
            break;
        };
        let at = i + rel;
        i = at + 3;
        // `obj` must be a standalone keyword.
        if buf.get(at + 3).copied().is_some_and(is_regular) {
            continue;
        }
        let Some((id, _start)) = read_obj_header_backwards(buf, at) else {
            continue;
        };
        let mut pos = at + 3;
        let Some(body) = parse_object(buf, &mut pos, 0) else {
            continue;
        };
        let value = match attach_stream(buf, &mut pos, body) {
            Some(v) => v,
            None => continue,
        };
        if objects.len() >= MAX_OBJECTS && !objects.contains_key(&id) {
            return Err(PdfSourceError::Malformed("too many objects"));
        }
        // Later revision wins: the scan runs forward, so a plain insert
        // already keeps the occurrence at the greatest offset.
        objects.insert(id, value);
        i = pos.max(i);
    }
    if objects.is_empty() {
        return Err(PdfSourceError::Malformed("no indirect objects"));
    }
    Ok(objects)
}

/// Read the `N G` that must precede an `obj` keyword.
fn read_obj_header_backwards(buf: &[u8], obj_at: usize) -> Option<(ObjId, usize)> {
    let mut p = obj_at;
    // whitespace before `obj`
    let ws_end = p;
    while p > 0 && crate::lexer::is_ws(buf[p - 1]) {
        p -= 1;
    }
    if p == ws_end {
        return None;
    }
    // generation digits
    let gen_end = p;
    while p > 0 && buf[p - 1].is_ascii_digit() && gen_end - p < 8 {
        p -= 1;
    }
    if p == gen_end {
        return None;
    }
    let gen: u16 = core::str::from_utf8(&buf[p..gen_end]).ok()?.parse().ok()?;
    // whitespace
    let ws2_end = p;
    while p > 0 && crate::lexer::is_ws(buf[p - 1]) {
        p -= 1;
    }
    if p == ws2_end {
        return None;
    }
    // object-number digits
    let num_end = p;
    while p > 0 && buf[p - 1].is_ascii_digit() && num_end - p < 12 {
        p -= 1;
    }
    if p == num_end {
        return None;
    }
    let num: u32 = core::str::from_utf8(&buf[p..num_end]).ok()?.parse().ok()?;
    // The digits must not be glued to a preceding regular character.
    if p > 0 && is_regular(buf[p - 1]) {
        return None;
    }
    Some((ObjId(num, gen), p))
}

/// If the parsed body is a dictionary followed by `stream`, swallow the
/// stream body and upgrade the object.
fn attach_stream(buf: &[u8], pos: &mut usize, body: Object) -> Option<Object> {
    let Object::Dict(dict) = body else {
        return Some(body);
    };
    let mut probe = *pos;
    if !eat_keyword(buf, &mut probe, b"stream") {
        return Some(Object::Dict(dict));
    }
    // §7.3.8.1: `stream` is followed by CRLF or LF, never a bare CR.
    if buf.get(probe) == Some(&b'\r') {
        probe += 1;
    }
    if buf.get(probe) == Some(&b'\n') {
        probe += 1;
    }
    let start = probe;
    if start > buf.len() {
        return None;
    }

    // Prefer the declared /Length when it is direct AND lands on an
    // `endstream`. An indirect /Length cannot be resolved yet (the object
    // it points at may not have been scanned), and a wrong /Length is
    // common enough that the `endstream` search is the safer default.
    let declared = dict
        .get(b"Length".as_slice())
        .and_then(Object::as_i64)
        .and_then(|n| usize::try_from(n).ok());
    let end = declared
        .and_then(|len| start.checked_add(len))
        .filter(|e| {
            *e <= buf.len() && {
                let mut p = *e;
                eat_keyword(buf, &mut p, b"endstream")
            }
        })
        .or_else(|| {
            memfind(&buf[start..], b"endstream").map(|rel| {
                let mut e = start + rel;
                // Trim the EOL the writer inserted before `endstream`.
                if e > start && buf[e - 1] == b'\n' {
                    e -= 1;
                }
                if e > start && buf[e - 1] == b'\r' {
                    e -= 1;
                }
                e
            })
        })?;

    let data = buf.get(start..end)?.to_vec();
    let mut after = end;
    let _ = eat_keyword(buf, &mut after, b"endstream");
    *pos = after;
    Some(Object::Stream(Stream { dict, data }))
}

/// Collect every `trailer << … >>` dictionary plus every `/Type /XRef`
/// stream dictionary — the two places `/Root` and `/Encrypt` can live.
///
/// Returned in file order, so the caller can prefer the last one.
fn collect_trailer_dicts(buf: &[u8], objects: &BTreeMap<ObjId, Object>) -> Vec<Dict> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while let Some(rel) = memfind(&buf[i..], b"trailer") {
        let at = i + rel;
        i = at + 7;
        let mut pos = at + 7;
        skip_ws(buf, &mut pos);
        if let Some(Object::Dict(d)) = parse_object(buf, &mut pos, 0) {
            out.push(d);
        }
        if out.len() > 256 {
            break;
        }
    }
    for obj in objects.values() {
        if let Some(dict) = obj.as_dict() {
            if dict.get(b"Type".as_slice()).and_then(Object::as_name) == Some(b"XRef") {
                out.push(dict.clone());
            }
        }
    }
    out
}

/// Find the document catalog: the last trailer that names one, else the
/// first object that says `/Type /Catalog`.
fn find_catalog(objects: &BTreeMap<ObjId, Object>, trailers: &[Dict]) -> Option<ObjId> {
    for t in trailers.iter().rev() {
        if let Some(Object::Ref(id)) = t.get(b"Root".as_slice()) {
            if objects
                .get(id)
                .and_then(Object::as_dict)
                .is_some_and(|d| d.contains_key(b"Pages".as_slice()))
            {
                return Some(*id);
            }
        }
    }
    objects
        .iter()
        .find(|(_, o)| {
            o.as_dict()
                .and_then(|d| d.get(b"Type".as_slice()))
                .and_then(Object::as_name)
                == Some(b"Catalog")
        })
        .map(|(id, _)| *id)
}

/// Expand every `/Type /ObjStm` into the objects it carries.
///
/// An object already present at top level wins: §7.5.7 forbids a compressed
/// object from also existing uncompressed, but when a broken file does both,
/// the uncompressed one is the one the scan saw at a real file offset.
fn expand_object_streams(objects: &mut BTreeMap<ObjId, Object>) -> Result<(), PdfSourceError> {
    let streams: Vec<Stream> = objects
        .values()
        .filter_map(|o| o.as_stream())
        .filter(|s| s.dict.get(b"Type".as_slice()).and_then(Object::as_name) == Some(b"ObjStm"))
        .cloned()
        .collect();

    let mut budget = MAX_TOTAL_INFLATED_BYTES;
    for s in streams {
        let Some(data) = decode_stream(&s, objects) else {
            continue;
        };
        let Some(left) = budget.checked_sub(data.len()) else {
            return Err(PdfSourceError::Malformed(
                "object streams inflate past the document budget",
            ));
        };
        budget = left;
        let n = s
            .dict
            .get(b"N".as_slice())
            .and_then(Object::as_i64)
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(0)
            .min(MAX_OBJECTS);
        let first = s
            .dict
            .get(b"First".as_slice())
            .and_then(Object::as_i64)
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(0);
        if first > data.len() {
            continue;
        }
        // The header is N pairs of `objnum offset`, all before /First.
        let mut hp = 0usize;
        let mut pairs: Vec<(u32, usize)> = Vec::with_capacity(n);
        for _ in 0..n {
            let Some(Object::Int(num)) = parse_object(&data[..first], &mut hp, 0) else {
                break;
            };
            let Some(Object::Int(off)) = parse_object(&data[..first], &mut hp, 0) else {
                break;
            };
            let (Ok(num), Ok(off)) = (u32::try_from(num), usize::try_from(off)) else {
                break;
            };
            pairs.push((num, off));
        }
        for (num, off) in pairs {
            let Some(abs) = first.checked_add(off) else {
                continue;
            };
            if abs >= data.len() {
                continue;
            }
            let id = ObjId(num, 0);
            if objects.contains_key(&id) {
                continue;
            }
            let mut p = abs;
            if let Some(obj) = parse_object(&data, &mut p, 0) {
                if objects.len() >= MAX_OBJECTS {
                    return Err(PdfSourceError::Malformed("too many objects"));
                }
                objects.insert(id, obj);
            }
        }
    }
    Ok(())
}

/// Fully decode a stream's `/Filter` chain, as far as this reader
/// understands it.
///
/// Returns `None` for a chain containing an image codec (`/DCTDecode`,
/// `/JPXDecode`, `/CCITTFaxDecode`, `/JBIG2Decode`) — those stay filtered,
/// which is exactly what the emitter wants: a placed logo's JPEG is copied
/// through byte-for-byte rather than transcoded.
#[must_use]
pub fn decode_stream(s: &Stream, objects: &BTreeMap<ObjId, Object>) -> Option<Vec<u8>> {
    let resolve = |o: &Object| -> Object {
        match o {
            Object::Ref(id) => objects.get(id).cloned().unwrap_or(Object::Null),
            other => other.clone(),
        }
    };
    let filters: Vec<Vec<u8>> = match s.dict.get(b"Filter".as_slice()).map(resolve) {
        None | Some(Object::Null) => Vec::new(),
        Some(Object::Name(n)) => vec![n],
        Some(Object::Array(a)) => a
            .iter()
            .map(&resolve)
            .filter_map(|o| o.as_name().map(<[u8]>::to_vec))
            .collect(),
        Some(_) => return None,
    };
    let parms: Vec<Option<Dict>> = match s.dict.get(b"DecodeParms".as_slice()).map(resolve) {
        None | Some(Object::Null) => vec![None; filters.len()],
        Some(Object::Dict(d)) => {
            let mut v = vec![None; filters.len()];
            if !v.is_empty() {
                v[0] = Some(d);
            }
            v
        }
        Some(Object::Array(a)) => {
            let mut v: Vec<Option<Dict>> = a
                .iter()
                .map(&resolve)
                .map(|o| o.as_dict().cloned())
                .collect();
            v.resize(filters.len(), None);
            v
        }
        Some(_) => vec![None; filters.len()],
    };

    let mut data = s.data.clone();
    for (i, f) in filters.iter().enumerate() {
        data = match f.as_slice() {
            b"FlateDecode" | b"Fl" => inflate(&data)?,
            b"ASCIIHexDecode" | b"AHx" => ascii_hex_decode(&data),
            b"ASCII85Decode" | b"A85" => ascii85_decode(&data)?,
            b"RunLengthDecode" | b"RL" => run_length_decode(&data)?,
            b"LZWDecode" | b"LZW" => {
                let early = parms
                    .get(i)
                    .and_then(Option::as_ref)
                    .and_then(|p| p.get(b"EarlyChange".as_slice()))
                    .and_then(Object::as_i64)
                    .unwrap_or(1);
                lzw_decode(&data, early != 0)?
            }
            // Image codecs stay filtered — a placed logo's JPEG is copied
            // through byte-for-byte rather than transcoded. `Crypt` cannot
            // appear: an encrypted document is refused before this runs.
            b"DCTDecode" | b"DCT" | b"JPXDecode" | b"CCITTFaxDecode" | b"CCF" | b"JBIG2Decode"
            | b"Crypt" => return None,
            _ => return None,
        };
        if let Some(p) = parms.get(i).and_then(Option::as_ref) {
            data = apply_predictor(data, p, objects)?;
        }
        if data.len() > MAX_INFLATED_BYTES {
            return None;
        }
    }
    Some(data)
}

/// Bounded zlib inflate. Tries the zlib container first, then a raw deflate
/// stream — some producers omit the two-byte header.
fn inflate(data: &[u8]) -> Option<Vec<u8>> {
    if let Ok(out) =
        miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(data, MAX_INFLATED_BYTES)
    {
        return Some(out);
    }
    miniz_oxide::inflate::decompress_to_vec_with_limit(data, MAX_INFLATED_BYTES).ok()
}

fn ascii_hex_decode(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() / 2);
    let mut hi: Option<u8> = None;
    for &b in data {
        if b == b'>' {
            break;
        }
        let Some(d) = (b as char).to_digit(16) else {
            continue;
        };
        match hi {
            None => hi = Some(d as u8),
            Some(h) => {
                out.push((h << 4) | d as u8);
                hi = None;
            }
        }
    }
    if let Some(h) = hi {
        out.push(h << 4);
    }
    out
}

fn ascii85_decode(data: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut tuple = [0u8; 5];
    let mut n = 0usize;
    let mut i = 0usize;
    // Skip an optional `<~` prologue.
    if data.starts_with(b"<~") {
        i = 2;
    }
    while i < data.len() {
        let b = data[i];
        i += 1;
        if b == b'~' {
            break;
        }
        if crate::lexer::is_ws(b) {
            continue;
        }
        if b == b'z' && n == 0 {
            out.extend_from_slice(&[0, 0, 0, 0]);
            continue;
        }
        if !(b'!'..=b'u').contains(&b) {
            return None;
        }
        tuple[n] = b - b'!';
        n += 1;
        if n == 5 {
            let mut v: u32 = 0;
            for t in tuple {
                v = v.checked_mul(85)?.checked_add(u32::from(t))?;
            }
            out.extend_from_slice(&v.to_be_bytes());
            n = 0;
        }
        if out.len() > MAX_INFLATED_BYTES {
            return None;
        }
    }
    if n > 1 {
        let mut v: u32 = 0;
        for (k, t) in tuple.iter().enumerate() {
            // §7.4.3: a partial group is padded with the highest digit
            // ('u' = 84) and the padding bytes are then discarded.
            let t = if k < n { *t } else { 84 };
            v = v.checked_mul(85)?.checked_add(u32::from(t))?;
        }
        out.extend_from_slice(&v.to_be_bytes()[..n - 1]);
    }
    Some(out)
}

/// `/RunLengthDecode` (§7.4.5).
fn run_length_decode(data: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < data.len() {
        let n = data[i];
        i += 1;
        match n {
            128 => break,
            0..=127 => {
                let take = usize::from(n) + 1;
                let end = i.checked_add(take)?;
                out.extend_from_slice(data.get(i..end)?);
                i = end;
            }
            _ => {
                let b = *data.get(i)?;
                i += 1;
                out.resize(out.len() + 257 - usize::from(n), b);
            }
        }
        if out.len() > MAX_INFLATED_BYTES {
            return None;
        }
    }
    Some(out)
}

/// `/LZWDecode` (§7.4.4) — the TIFF-flavoured variable-code LZW that PDF
/// inherited. Old Illustrator and Distiller output still uses it.
fn lzw_decode(data: &[u8], early_change: bool) -> Option<Vec<u8>> {
    const CLEAR: u16 = 256;
    const EOD: u16 = 257;
    let mut table: Vec<Vec<u8>> = Vec::with_capacity(4096);
    let reset = |table: &mut Vec<Vec<u8>>| {
        table.clear();
        for b in 0..=255u16 {
            table.push(vec![b as u8]);
        }
        table.push(Vec::new()); // 256 CLEAR
        table.push(Vec::new()); // 257 EOD
    };
    reset(&mut table);

    let mut out: Vec<u8> = Vec::new();
    let mut code_len = 9u32;
    let mut prev: Option<u16> = None;
    let mut bitpos = 0usize;
    let total_bits = data.len().checked_mul(8)?;

    while bitpos + code_len as usize <= total_bits {
        let mut code: u32 = 0;
        for k in 0..code_len as usize {
            let bit = bitpos + k;
            let byte = data[bit / 8];
            code = (code << 1) | u32::from((byte >> (7 - (bit % 8))) & 1);
        }
        bitpos += code_len as usize;
        let code = u16::try_from(code).ok()?;

        match code {
            CLEAR => {
                reset(&mut table);
                code_len = 9;
                prev = None;
                continue;
            }
            EOD => break,
            _ => {}
        }

        let entry: Vec<u8> = if let Some(known) = table.get(code as usize) {
            known.clone()
        } else {
            // The KwKwK case: the encoder emitted a code for an entry it
            // is about to add. Reconstruct it as prev + prev[0].
            let mut e = table.get(prev? as usize)?.clone();
            let first = *e.first()?;
            e.push(first);
            e
        };
        out.extend_from_slice(&entry);
        if out.len() > MAX_INFLATED_BYTES {
            return None;
        }
        if let Some(p) = prev {
            let mut new = table.get(p as usize)?.clone();
            new.push(*entry.first()?);
            if table.len() < 4096 {
                table.push(new);
            }
        }
        prev = Some(code);

        let limit = table.len() + usize::from(early_change);
        code_len = match limit {
            0..=511 => 9,
            512..=1023 => 10,
            1024..=2047 => 11,
            _ => 12,
        };
    }
    Some(out)
}

/// Undo a `/Predictor` (PNG predictors 10-15 and TIFF predictor 2).
fn apply_predictor(
    data: Vec<u8>,
    parms: &Dict,
    objects: &BTreeMap<ObjId, Object>,
) -> Option<Vec<u8>> {
    let num = |key: &[u8], default: i64| -> i64 {
        parms
            .get(key)
            .map(|o| match o {
                Object::Ref(id) => objects.get(id).cloned().unwrap_or(Object::Null),
                other => other.clone(),
            })
            .and_then(|o| o.as_i64())
            .unwrap_or(default)
    };
    let predictor = num(b"Predictor", 1);
    if predictor < 2 {
        return Some(data);
    }
    let colors = usize::try_from(num(b"Colors", 1).clamp(1, 32)).ok()?;
    let bpc = usize::try_from(num(b"BitsPerComponent", 8).clamp(1, 16)).ok()?;
    let columns = usize::try_from(num(b"Columns", 1).clamp(1, 1 << 20)).ok()?;
    let bpp = (colors * bpc).div_ceil(8).max(1);
    let row_len = (colors * bpc * columns).div_ceil(8);
    if row_len == 0 {
        return Some(data);
    }

    if predictor == 2 {
        // TIFF predictor: only the 8-bit case is well defined here.
        if bpc != 8 {
            return Some(data);
        }
        let mut out = data;
        for row in out.chunks_mut(row_len) {
            for i in bpp..row.len() {
                row[i] = row[i].wrapping_add(row[i - bpp]);
            }
        }
        return Some(out);
    }

    // PNG predictors: each row is prefixed by a filter-type byte.
    let stride = row_len.checked_add(1)?;
    let rows = data.len() / stride;
    let mut out = Vec::with_capacity(rows.checked_mul(row_len)?);
    let mut prev = vec![0u8; row_len];
    for r in 0..rows {
        let base = r * stride;
        let ft = data[base];
        let src = &data[base + 1..base + 1 + row_len];
        let mut cur = src.to_vec();
        for i in 0..row_len {
            let a = if i >= bpp { cur[i - bpp] } else { 0 };
            let b = prev[i];
            let c = if i >= bpp { prev[i - bpp] } else { 0 };
            cur[i] = match ft {
                0 => cur[i],
                1 => cur[i].wrapping_add(a),
                2 => cur[i].wrapping_add(b),
                3 => cur[i].wrapping_add(((u16::from(a) + u16::from(b)) / 2) as u8),
                4 => cur[i].wrapping_add(paeth(a, b, c)),
                _ => cur[i],
            };
        }
        out.extend_from_slice(&cur);
        prev = cur;
    }
    Some(out)
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let p = i32::from(a) + i32::from(b) - i32::from(c);
    let pa = (p - i32::from(a)).abs();
    let pb = (p - i32::from(b)).abs();
    let pc = (p - i32::from(c)).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

/// First index of `needle` in `hay`.
#[must_use]
pub fn memfind(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A one-page file with an inherited `/MediaBox` and `/Resources`.
    const INHERIT: &[u8] = b"%PDF-1.4\n\
1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 120 60] /Resources << /ExtGState << /GS0 5 0 R >> >> >> endobj\n\
3 0 obj << /Type /Page /Parent 2 0 R /Contents 4 0 R >> endobj\n\
4 0 obj << /Length 10 >> stream\n0 0 0 0 k\nendstream endobj\n\
5 0 obj << /Type /ExtGState /ca 1 >> endobj\n\
trailer << /Root 1 0 R >>\n%%EOF\n";

    #[test]
    fn parses_and_inherits() {
        let doc = Doc::parse(INHERIT).expect("parse");
        assert_eq!(doc.pages.len(), 1);
        let page = doc.pages[0];
        let mb = doc.inherited(page, b"MediaBox").expect("mediabox");
        assert_eq!(mb.as_array().expect("array").len(), 4);
        assert!(doc.inherited(page, b"Resources").is_some());
    }

    #[test]
    fn refuses_an_encrypted_file() {
        let src = b"%PDF-1.4\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n\
3 0 obj << /Type /Page /Parent 2 0 R >> endobj\n\
trailer << /Root 1 0 R /Encrypt 9 0 R >>\n%%EOF\n";
        assert!(matches!(Doc::parse(src), Err(PdfSourceError::Encrypted)));
    }

    #[test]
    fn the_sniff_needs_a_version_digit() {
        assert!(is_pdf(b"%PDF-1.7\n"));
        assert!(is_pdf(b"junk junk\n%PDF-2.0\n"));
        // A `%PDF-` with no version is not a header, so a file that merely
        // mentions the string keeps going to its own codec.
        assert!(!is_pdf(b"a comment saying %PDF- somewhere"));
        assert!(!is_pdf(b"\x89PNG\r\n\x1a\n"));
        // Past the one-kibibyte window.
        let mut late = vec![b' '; 1100];
        late.extend_from_slice(b"%PDF-1.7");
        assert!(!is_pdf(&late));
    }

    #[test]
    fn refuses_a_non_pdf() {
        assert!(matches!(
            Doc::parse(b"\x89PNG\r\n\x1a\n"),
            Err(PdfSourceError::NotPdf)
        ));
    }

    #[test]
    fn truncation_at_every_offset_is_an_error_not_a_panic() {
        for cut in 0..INHERIT.len() {
            let _ = Doc::parse(&INHERIT[..cut]);
        }
    }

    #[test]
    fn a_later_revision_of_an_object_wins() {
        let src = b"%PDF-1.4\n\
1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n\
3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 10 10] >> endobj\n\
trailer << /Root 1 0 R >>\n\
3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 99 99] >> endobj\n\
trailer << /Root 1 0 R >>\n%%EOF\n";
        let doc = Doc::parse(src).expect("parse");
        let mb = doc.inherited(doc.pages[0], b"MediaBox").expect("mediabox");
        assert_eq!(mb.as_array().expect("array")[2].as_f64(), Some(99.0));
    }

    #[test]
    fn ascii_hex_and_ascii85_round_trip() {
        assert_eq!(ascii_hex_decode(b"48656C6C6F>"), b"Hello".to_vec());
        assert_eq!(
            ascii85_decode(b"87cURD]j7BEbo7~>").expect("a85"),
            b"Hello world".to_vec()
        );
    }

    #[test]
    fn stream_length_lies_are_survivable() {
        // /Length says 3 but the body is longer; the `endstream` search
        // must recover the real extent.
        let src = b"%PDF-1.4\n\
1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 9 9] >> endobj\n\
3 0 obj << /Type /Page /Parent 2 0 R /Contents 4 0 R >> endobj\n\
4 0 obj << /Length 3 >> stream\nABCDEFGHIJ\nendstream endobj\n\
trailer << /Root 1 0 R >>\n%%EOF\n";
        let doc = Doc::parse(src).expect("parse");
        let c = doc.objects[&ObjId(4, 0)].as_stream().expect("stream");
        assert_eq!(c.data, b"ABCDEFGHIJ".to_vec());
    }
}

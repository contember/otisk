//! Inflate the FlateDecode streams of a rendered PDF in place.
//!
//! The engine compresses every stream it writes, so operators, CMap
//! entries and font tables are not visible as plain bytes in the file.
//! [`inflate_streams`] returns a copy of the PDF in which every stream
//! payload that is a zlib stream is replaced by its inflated bytes, so a
//! test can keep searching the document with plain subslice scans.
//! Payloads that do not inflate (JPEG, for example) are copied unchanged.
//! The result is a search target only: its `/Length` values no longer
//! match, so it is not a valid PDF.
//!
//! Shared by the integration tests and `src/pipeline_tests.rs` through
//! `#[path]`, so not every includer uses every item.
#![allow(dead_code)]

/// `pdf` with every zlib stream payload replaced by its inflated bytes.
pub fn inflate_streams(pdf: &[u8]) -> Vec<u8> {
    const START: &[u8] = b"stream\n";
    const END: &[u8] = b"\nendstream";
    let mut out = Vec::with_capacity(pdf.len() * 2);
    let mut i = 0;
    while let Some(rel) = find(&pdf[i..], START) {
        let start = i + rel + START.len();
        let Some(len) = find(&pdf[start..], END) else {
            break;
        };
        let payload = &pdf[start..start + len];
        out.extend_from_slice(&pdf[i..start]);
        match miniz_oxide::inflate::decompress_to_vec_zlib(payload) {
            Ok(inflated) => out.extend_from_slice(&inflated),
            Err(_) => out.extend_from_slice(payload),
        }
        out.extend_from_slice(END);
        i = start + len + END.len();
    }
    out.extend_from_slice(&pdf[i..]);
    out
}

/// Every zlib stream payload in `pdf`, in file order, as the bytes in the
/// file paired with what they inflate to.
pub fn zlib_streams(pdf: &[u8]) -> Vec<(&[u8], Vec<u8>)> {
    const START: &[u8] = b"stream\n";
    const END: &[u8] = b"\nendstream";
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(rel) = find(&pdf[i..], START) {
        let start = i + rel + START.len();
        let Some(len) = find(&pdf[start..], END) else {
            break;
        };
        let payload = &pdf[start..start + len];
        if let Ok(inflated) = miniz_oxide::inflate::decompress_to_vec_zlib(payload) {
            out.push((payload, inflated));
        }
        i = start + len + END.len();
    }
    out
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

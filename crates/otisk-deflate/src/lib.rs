//! The engine's one zlib (RFC 1950) encoder.
//!
//! Every FlateDecode stream the engine writes (page content, image
//! planes, ICC profiles, font programs, CMaps, object and
//! cross-reference streams) goes through [`encode`], so the compression
//! level is chosen in one place.
//!
//! The encoder is `miniz_oxide`, which is pure integer Rust, so the same
//! input gives the same bytes natively and on `wasm32`. `Cargo.lock`
//! pins its version; a bump that changes its output changes PDF bytes,
//! which `docs/versioning.md` §3 allows across releases as long as every
//! stream still inflates to the same content.

/// The `miniz_oxide` compression level for every stream: 1, the fast
/// greedy matcher. Measured on the render corpus (433 documents) and the
/// examples gallery: level 1 shrinks the corpus by 67 % against stored
/// blocks and adds about 7 % to one-shot render time. Level 6 (zlib's
/// default) is only 9 % smaller than level 1 but costs 8 times as much
/// per byte: about 40 ms for the 1 MiB FOGRA39 profile alone, which
/// more than tripled a one-shot `brand-brochure` render.
const LEVEL: u8 = 1;

/// Deflate `input` into a zlib stream at compression level 1.
///
/// The output carries the zlib header and Adler-32 trailer, so it is
/// exactly what a `/Filter /FlateDecode` stream holds. It is
/// deterministic: the same input always gives the same bytes.
#[must_use]
pub fn encode(input: &[u8]) -> Vec<u8> {
    miniz_oxide::deflate::compress_to_vec_zlib(input, LEVEL)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inflate(z: &[u8]) -> Vec<u8> {
        miniz_oxide::inflate::decompress_to_vec_zlib(z).expect("valid zlib stream")
    }

    #[test]
    fn round_trips_through_inflate() {
        let input = b"BT /F1 12 Tf 72 720 Td (hello) Tj ET\n".repeat(200);
        let z = encode(&input);
        assert_eq!(inflate(&z), input);
        assert!(z.len() < input.len() / 10, "repetitive input compresses");
    }

    #[test]
    fn empty_input_is_a_valid_stream() {
        assert_eq!(inflate(&encode(b"")), b"");
    }

    #[test]
    fn encode_is_byte_deterministic_across_calls() {
        let a = encode(b"the quick brown fox jumps over the lazy dog");
        let b = encode(b"the quick brown fox jumps over the lazy dog");
        assert_eq!(a, b);
    }
}

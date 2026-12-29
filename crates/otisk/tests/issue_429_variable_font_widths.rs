//! Issue 429 — CIDFont `/W` widths must match the **embedded**
//! (instanced) font program for variable-font subsets.
//!
//! For a variable font used at non-default axis coordinates the
//! embedded subset is *instanced* (`subset::subset_with_axes` bakes
//! the axis tuple into the emitted `hmtx` via skrifa), but pre-429
//! `write_one_font`'s `/W` loop read `face.face.glyph_hor_advance`
//! on the unvaried default instance. PDF 32000-1 §9.7.4.3: when `/W`
//! disagrees with the embedded program, selection rectangles drift,
//! text-extraction geometry is wrong, and Acrobat preflight reports
//! "glyph widths in font dictionary inconsistent with embedded font
//! program".
//!
//! The pins, per the Issue 429 spec:
//!
//! (a) a render of the bundled `Noto Sans Variable` face at a
//!     non-default `wght` has **every** `/W` entry equal to the
//!     advance in the embedded instanced subset's own `hmtx`
//!     (expected values are computed by parsing the recovered
//!     `FontFile2` bytes — no magic numbers), and at least one entry
//!     differs from the default-instance render of the same text
//!     (proving the fixture actually exercises axis-dependent
//!     advances);
//! (b) the non-variable bundled default face still produces `/W`
//!     values equal to the **original** face's default-instance
//!     advances — the legacy path is value-identical to pre-429
//!     (byte-identity over the whole corpus is separately enforced
//!     by the wasm_parity SHA comparison);
//! (c) wasm parity on the variable-font fixture is covered by the
//!     existing `variable_font_weight_stretch` entry in
//!     `tests/wasm_parity.rs` (native vs WASM byte-equality at run
//!     time — no baseline file to regenerate).

use std::collections::BTreeMap;

use otisk::Engine;

/// Original (un-instanced) bytes of the bundled variable face —
/// the same asset `otisk-text` registers as "Noto Sans Variable".
const VARIABLE_FONT_BYTES: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../otisk-text/assets/NotoSans-VariableFont_wdth_wght.ttf"
));

/// Original bytes of the bundled non-variable default face —
/// registered as "GsEngine Default" (Latin Noto Sans Regular).
const DEFAULT_FONT_BYTES: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../otisk-text/assets/font.ttf"
));

/// Plain-Latin sample with no ligature opportunities (no `fi`/`fl`
/// pairs), so the used-glyph set is exactly `{.notdef} ∪ cmap(chars)`
/// and test (b) can reconstruct the dense new-GID order without the
/// subsetter's remapper.
const SAMPLE_TEXT: &str = "moon cab";

fn html(body: &str) -> String {
    format!(r#"<!doctype html><html><body><p>{body}</p></body></html>"#)
}

/// Render `SAMPLE_TEXT` against the bundled variable face at the
/// given `wght`. `weight` lands in the per-face axes map and routes
/// the subset through `subsetter::subset_with_variations` (skrifa
/// instancing) — the Issue 155 plumbing under test here.
fn render_variable(weight: u32) -> Vec<u8> {
    let css = format!(
        r#"
        @page {{ size: A4; margin: 1cm; }}
        body {{
            font-family: "Noto Sans Variable";
            font-size: 12pt;
            font-weight: {weight};
            font-variation-settings: "wght" {weight};
        }}
        "#,
    );
    let engine = Engine::builder().build().expect("default builder");
    engine
        .render(&html(SAMPLE_TEXT), &css)
        .expect("variable-font render must succeed")
        .bytes
}

/// Render `SAMPLE_TEXT` against the variable face at its **default**
/// instance (no `font-weight` / `font-variation-settings` in scope →
/// empty axes map → legacy non-instanced subset path).
fn render_variable_default_instance() -> Vec<u8> {
    let css = r#"
        @page { size: A4; margin: 1cm; }
        body { font-family: "Noto Sans Variable"; font-size: 12pt; }
    "#;
    let engine = Engine::builder().build().expect("default builder");
    engine
        .render(&html(SAMPLE_TEXT), css)
        .expect("default-instance render must succeed")
        .bytes
}

/// Render `SAMPLE_TEXT` against the bundled NON-variable default face.
fn render_static() -> Vec<u8> {
    let css = r#"
        @page { size: A4; margin: 1cm; }
        body { font-family: "GsEngine Default"; font-size: 12pt; }
    "#;
    let engine = Engine::builder().build().expect("default builder");
    engine
        .render(&html(SAMPLE_TEXT), css)
        .expect("static-font render must succeed")
        .bytes
}

/// Scan `pdf` for the first `/Length1` marker — the canonical
/// identifier the emitter writes onto a FontFile2 stream object — then
/// walk forward to the enclosing `stream\n` ... `\nendstream` pair and
/// return the raw zlib payload between them. (Same recovery helper as
/// `tests/hello_world.rs`.)
fn extract_font_file_2_stream(pdf: &[u8]) -> Option<Vec<u8>> {
    let marker = b"/Length1";
    let mut search_from = 0;
    while let Some(pos) = pdf[search_from..]
        .windows(marker.len())
        .position(|w| w == marker)
    {
        let abs = search_from + pos;
        let after = &pdf[abs..];
        if let Some(s_rel) = after.windows(7).position(|w| w == b"stream\n") {
            let payload_start = abs + s_rel + 7;
            if let Some(e_rel) = pdf[payload_start..]
                .windows(10)
                .position(|w| w == b"\nendstream")
            {
                let payload_end = payload_start + e_rel;
                return Some(pdf[payload_start..payload_end].to_vec());
            }
        }
        search_from = abs + marker.len();
    }
    None
}

/// Recover the embedded font program (FontFile2 payload) from `pdf`.
fn embedded_font_program(pdf: &[u8]) -> Vec<u8> {
    let zlib = extract_font_file_2_stream(pdf)
        .expect("PDF must contain exactly one /Length1-marked FontFile2 stream");
    miniz_oxide::inflate::decompress_to_vec_zlib(&zlib).expect("FontFile2 payload is a zlib stream")
}

/// Parse the CID font dict's `/W` array out of the raw PDF bytes into
/// a (CID → width) map.
///
/// The emitter writes the descendant font dict uncompressed, so the
/// array is recoverable with a byte scan. To avoid false positives on
/// `/W[` byte coincidences inside compressed binary streams, the scan
/// anchors on the `/CIDFontType` subtype name that only the (textual)
/// descendant font dict contains, then takes the next `/W[`.
///
/// The emitter writes one `consecutive(start, [w])` per glyph, i.e.
/// the `c [w_c]` format of PDF 1.7 §9.7.4.3 — a start CID followed by
/// a bracketed width list assigning consecutive CIDs.
fn parse_w_array(pdf: &[u8]) -> BTreeMap<u16, f32> {
    let anchor = b"/CIDFontType";
    let a_pos = pdf
        .windows(anchor.len())
        .position(|w| w == anchor)
        .expect("PDF must contain a /CIDFontType descendant dict");
    assert!(
        pdf[a_pos + anchor.len()..]
            .windows(anchor.len())
            .position(|w| w == anchor)
            .is_none(),
        "test fixtures embed exactly one font — found a second /CIDFontType dict",
    );
    let w_marker = b"/W [";
    let w_rel = pdf[a_pos..]
        .windows(w_marker.len())
        .position(|w| w == w_marker)
        .expect("descendant font dict must carry a /W array");
    let mut i = a_pos + w_rel + w_marker.len();

    let mut out: BTreeMap<u16, f32> = BTreeMap::new();
    // Token loop over `start [w (w)*]` groups until the outer `]`.
    loop {
        // Skip whitespace.
        while i < pdf.len() && (pdf[i] == b' ' || pdf[i] == b'\n' || pdf[i] == b'\r') {
            i += 1;
        }
        assert!(i < pdf.len(), "unterminated /W array");
        if pdf[i] == b']' {
            break; // outer close — done
        }
        // Start CID (unsigned integer).
        let num_start = i;
        while i < pdf.len() && pdf[i].is_ascii_digit() {
            i += 1;
        }
        let start: u16 = std::str::from_utf8(&pdf[num_start..i])
            .unwrap()
            .parse()
            .expect("start CID must be an unsigned integer");
        while i < pdf.len() && (pdf[i] == b' ' || pdf[i] == b'\n' || pdf[i] == b'\r') {
            i += 1;
        }
        assert_eq!(pdf[i], b'[', "start CID must be followed by a width list");
        i += 1;
        // Width list: one or more numbers, then `]`.
        let mut cid = start;
        loop {
            while i < pdf.len() && (pdf[i] == b' ' || pdf[i] == b'\n' || pdf[i] == b'\r') {
                i += 1;
            }
            assert!(i < pdf.len(), "unterminated width list");
            if pdf[i] == b']' {
                i += 1;
                break;
            }
            let num_start = i;
            while i < pdf.len()
                && (pdf[i].is_ascii_digit() || pdf[i] == b'.' || pdf[i] == b'-' || pdf[i] == b'+')
            {
                i += 1;
            }
            let w: f32 = std::str::from_utf8(&pdf[num_start..i])
                .unwrap()
                .parse()
                .expect("width must be a number");
            let prev = out.insert(cid, w);
            assert!(prev.is_none(), "duplicate /W entry for CID {cid}");
            cid = cid.checked_add(1).expect("CID overflow in width list");
        }
    }
    out
}

/// Scale a font-unit advance into PDF glyph space (1000-unit grid) —
/// the same `f32` expression `write_one_font` uses.
fn scale(adv: u16, upem: u16) -> f32 {
    f32::from(adv) * 1000.0 / f32::from(upem)
}

/// pdf-writer trims floats to a finite decimal representation, so the
/// parsed-back value can differ from the engine's `f32` in the last
/// decimal place. Advances live in `[0, 1000+]` glyph-space units;
/// 0.01 is far below any real advance delta (the wght 400→700 deltas
/// asserted below are whole font units ≥ 1).
const EPS: f32 = 0.01;

/// (a) Every `/W` entry of an instanced variable-font subset equals
/// the advance in the embedded font program's own `hmtx`.
#[test]
fn issue429_variable_w_matches_instanced_subset_hmtx() {
    let pdf = render_variable(700);
    let program = embedded_font_program(&pdf);
    let face = ttf_parser::Face::parse(&program, 0)
        .expect("embedded instanced subset must parse via ttf-parser");
    let upem = face.units_per_em();
    let n = face.number_of_glyphs();
    let w = parse_w_array(&pdf);
    assert_eq!(
        w.len(),
        usize::from(n),
        "/W must carry exactly one entry per retained glyph",
    );
    for gid in 0..n {
        let adv = face
            .glyph_hor_advance(ttf_parser::GlyphId(gid))
            .expect("subset hmtx must cover every glyph");
        let expected = scale(adv, upem);
        let actual = *w
            .get(&gid)
            .unwrap_or_else(|| panic!("/W must contain CID {gid}"));
        assert!(
            (actual - expected).abs() < EPS,
            "/W[{gid}] = {actual} must equal the instanced subset's hmtx \
             advance {adv} (scaled: {expected})",
        );
    }
}

/// (a, continued) The wght=700 instance's `/W` actually differs from
/// the default instance's — proving the fixture exercises
/// axis-dependent advances (otherwise the test above would pass
/// vacuously on a face whose `wght` axis never moves an advance).
#[test]
fn issue429_instanced_w_differs_from_default_instance() {
    let bold = parse_w_array(&render_variable(700));
    let dflt = parse_w_array(&render_variable_default_instance());
    // Same text + same cmap (axes never change glyph mapping) → the
    // dense remap orders coincide, so the maps are key-aligned.
    assert_eq!(
        bold.keys().collect::<Vec<_>>(),
        dflt.keys().collect::<Vec<_>>(),
        "both renders retain the same glyph set in the same remap order",
    );
    let max_delta = bold
        .iter()
        .map(|(gid, w)| (w - dflt[gid]).abs())
        .fold(0.0f32, f32::max);
    assert!(
        max_delta > 1.0,
        "wght 400 → 700 must change at least one advance by more than \
         1 glyph-space unit (max observed delta: {max_delta}); the \
         fixture no longer exercises axis-dependent advances",
    );
    // And the original face must still be variable — guards against a
    // future asset swap silently de-fanging this test.
    let orig =
        ttf_parser::Face::parse(VARIABLE_FONT_BYTES, 0).expect("bundled variable font must parse");
    assert!(orig.is_variable(), "bundled face must carry fvar axes");
}

/// (b) The non-variable bundled face still produces `/W` values equal
/// to the ORIGINAL face's default-instance advances, reconstructed
/// independently of the subsetter: new GIDs are dense over the sorted
/// original-GID set `{.notdef} ∪ cmap(chars)` (ligature-free sample),
/// so the expected list needs no remapper. Value-identity here plus
/// the wasm-parity SHA corpus (byte-identity native↔WASM) pins the
/// legacy path unchanged.
#[test]
fn issue429_static_font_w_unchanged_from_default_instance() {
    let pdf = render_static();
    let face =
        ttf_parser::Face::parse(DEFAULT_FONT_BYTES, 0).expect("bundled default font must parse");
    assert!(
        !face.is_variable(),
        "the bundled default face must be non-variable for this pin",
    );
    let upem = face.units_per_em();

    // Reconstruct the retained original-GID set in remap (sorted)
    // order: .notdef + one cmap GID per distinct sample character.
    let mut orig_gids: Vec<u16> = vec![0];
    for ch in SAMPLE_TEXT.chars() {
        let gid = face
            .glyph_index(ch)
            .unwrap_or_else(|| panic!("default face must map {ch:?}"))
            .0;
        orig_gids.push(gid);
    }
    orig_gids.sort_unstable();
    orig_gids.dedup();

    let w = parse_w_array(&pdf);
    assert_eq!(
        w.len(),
        orig_gids.len(),
        "/W must carry one entry per retained glyph (ligature-free \
         sample: .notdef + one GID per distinct char)",
    );
    for (new_gid, orig_gid) in orig_gids.iter().enumerate() {
        let adv = face
            .glyph_hor_advance(ttf_parser::GlyphId(*orig_gid))
            .expect("default face hmtx must cover the sample glyphs");
        let expected = scale(adv, upem);
        let new_gid = u16::try_from(new_gid).unwrap();
        let actual = w[&new_gid];
        assert!(
            (actual - expected).abs() < EPS,
            "/W[{new_gid}] = {actual} must equal the original face's \
             default-instance advance {adv} (scaled: {expected}) for \
             original GID {orig_gid}",
        );
    }
}

/// (b, cross-check) For the static face the embedded subset's `hmtx`
/// and the original face's default instance agree — i.e. the Issue
/// 429 switch to subset-derived advances is value-neutral on the
/// non-variable path by construction, not by accident.
#[test]
fn issue429_static_subset_hmtx_equals_original_advances() {
    let pdf = render_static();
    let program = embedded_font_program(&pdf);
    let sub_face = ttf_parser::Face::parse(&program, 0).expect("embedded static subset must parse");
    let w = parse_w_array(&pdf);
    let upem = sub_face.units_per_em();
    for (gid, actual) in &w {
        let adv = sub_face
            .glyph_hor_advance(ttf_parser::GlyphId(*gid))
            .expect("subset hmtx must cover every retained glyph");
        let expected = scale(adv, upem);
        assert!(
            (actual - expected).abs() < EPS,
            "/W[{gid}] = {actual} must equal the static subset's hmtx \
             advance {adv} (scaled: {expected})",
        );
    }
}

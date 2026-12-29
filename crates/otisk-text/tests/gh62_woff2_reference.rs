//! GH #62 — the reconstruction gate: every table this decoder rebuilds
//! must match what a **reference WOFF2 decoder** rebuilds, byte for
//! byte.
//!
//! This is the test the issue asks for and the reason the feature is
//! shippable at all. An outline-reconstruction bug does not show up as
//! a crash or a wrong pixel; it shows up as a subtly wrong letterform
//! on a printed page, past the proof, with nothing in the pipeline
//! flagging it. "It rendered" is not evidence. "Every byte of `glyf`,
//! `loca` and `hmtx` agrees with `fontTools`" is.
//!
//! The reference is `fontTools`' `WOFF2Reader`, driven by
//! `gh62_woff2_reference.py` next to this file, which also *builds* the
//! containers — so nothing binary is committed and every container is a
//! pure function of a face the repo already carries. Four transform
//! variants are covered per face: `glyf`/`loca` transformed, the null
//! transform, the `hmtx` transform over a transformed `glyf`, and the
//! `hmtx` transform over an untransformed one.
//!
//! **Skipping.** `fontTools` and the python `brotli` module are not
//! part of a stock Rust toolchain, so a machine without them skips
//! rather than fails — with a loud note, because a silent skip is how a
//! gate stops being one. Set `OTISK_REQUIRE_WOFF2_REFERENCE=1` (CI
//! does) to turn the skip into a failure.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

/// A scratch directory under the system temp dir that no other process
/// can be using.
///
/// The fixed-path form (`temp_dir()/otisk-gh62-woff2-reference`) raced
/// two ways and was observed failing about one run in twenty-five on an
/// idle machine, with `create fixture dir: AlreadyExists`. Two
/// `cargo test` processes — the workspace run and an editor's, or two
/// CI jobs on one runner — shared the path; and *within* one process
/// the harness runs the three `#[test]`s in parallel, so one test's
/// `remove_dir_all` could land while another was inside `fixtures()`.
/// The pid plus a nanosecond nonce isolates the first;
/// [`reference_fixtures`]' `OnceLock` isolates the second by generating
/// exactly once per process. The path never feeds the bytes under test.
///
/// This is the pattern `archive/phase0-spikes/spike-pdfx4/tests/determinism.rs`
/// documents for the same lesson.
fn unique_scratch_dir(tag: &str) -> PathBuf {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "otisk-gh62-woff2-{tag}-{}-{nonce}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

/// The corpus. A deliberate spread rather than a Latin face and a hope:
/// composites and a large glyph count (CJK), a `gvar` variable font,
/// two complex scripts, a CFF/OTTO face where the `glyf` transform does
/// not apply at all, and an AAT face with a `morx` table that has to
/// survive as an unknown tag.
const CORPUS: &[&str] = &[
    "font.ttf",
    "font-bold.ttf",
    "NotoSans-VariableFont_wdth_wght.ttf",
    "NotoSansCJKjp-Regular-subset.ttf",
    "NotoSansArabic-Regular.ttf",
    "NotoSansHebrew-Regular.ttf",
    "CFFTest-Regular.otf",
    "MorxTest-Regular.ttf",
];

fn assets() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("assets")
}

/// The GH #62 coverage face, written where the generator can reach it.
///
/// `assets/` reaches none of three reconstruction branches — the
/// simple-glyph bounding-box bit, `OVERLAP_SIMPLE`, and the `hmtx`
/// transform's `leftSideBearing[]` array — so
/// `gh62_woff2_roundtrip.rs` synthesises a face that does. That gate
/// proves the *round trip*; this one is what makes it a
/// **reconstruction** gate: `fontTools` compresses the same face and
/// its reader's tables are compared byte for byte with ours, so a
/// branch these fixtures reach for the first time is also the first
/// time it is checked against something other than this crate.
///
/// It is written into the scratch directory rather than committed:
/// like every other container here it is a pure function of a face the
/// repo already carries.
fn write_coverage_face(dir: &Path) -> PathBuf {
    let source =
        std::fs::read(assets().join("NotoSansHebrew-Regular.ttf")).expect("read the source face");
    let path = dir.join("gh62-coverage.ttf");
    std::fs::write(&path, otisk_text::test_woff2::coverage_face(&source).sfnt)
        .expect("write the coverage face");
    path
}

/// Split an sfnt into `tag -> table bytes`, the same view the reference
/// script writes out.
fn tables_of(sfnt: &[u8]) -> BTreeMap<u32, Vec<u8>> {
    let num = u16::from_be_bytes([sfnt[4], sfnt[5]]);
    let mut out = BTreeMap::new();
    for i in 0..usize::from(num) {
        let rec = 12 + i * 16;
        let tag = u32::from_be_bytes(sfnt[rec..rec + 4].try_into().expect("tag"));
        let off = u32::from_be_bytes(sfnt[rec + 8..rec + 12].try_into().expect("offset")) as usize;
        let len = u32::from_be_bytes(sfnt[rec + 12..rec + 16].try_into().expect("length")) as usize;
        out.insert(tag, sfnt[off..off + len].to_vec());
    }
    out
}

fn tag_str(tag: u32) -> String {
    String::from_utf8_lossy(&tag.to_be_bytes()).into_owned()
}

/// The fixtures, generated **once per process**.
///
/// All three tests need the same set and the harness runs them in
/// parallel, so regenerating per test meant one test's
/// `remove_dir_all` + `create_dir_all` could run while another was
/// reading the directory. Generating once is both the fix and three
/// times less `fontTools`.
fn generate() -> Option<PathBuf> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(generate_once).clone()
}

/// Run the reference generator, or explain why the gate is being
/// skipped. Returns the directory the fixtures landed in.
fn generate_once() -> Option<PathBuf> {
    let probe = Command::new("python3")
        .args(["-c", "import fontTools, brotli"])
        .output();
    let usable = matches!(&probe, Ok(o) if o.status.success());
    if !usable {
        let why = match &probe {
            Err(e) => format!("python3 could not be run: {e}"),
            Ok(o) => format!(
                "python3 -c 'import fontTools, brotli' failed: {}",
                String::from_utf8_lossy(&o.stderr).trim()
            ),
        };
        assert!(
            std::env::var_os("OTISK_REQUIRE_WOFF2_REFERENCE").is_none(),
            "OTISK_REQUIRE_WOFF2_REFERENCE is set but the reference decoder is unavailable: {why}",
        );
        eprintln!(
            "SKIPPING the GH #62 WOFF2 reference gate: {why}\n\
             Install it with `python3 -m pip install fonttools brotli`. This gate is the \
             evidence that the glyf/loca/hmtx reconstruction is correct; without it the \
             remaining WOFF2 tests only prove self-consistency."
        );
        return None;
    }

    let dir = unique_scratch_dir("reference");
    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("gh62_woff2_reference.py");
    let mut cmd = Command::new("python3");
    cmd.arg(&script).arg(&dir);
    for face in CORPUS {
        cmd.arg(assets().join(face));
    }
    cmd.arg(write_coverage_face(&dir));
    let out = cmd.output().expect("run the reference generator");
    assert!(
        out.status.success(),
        "the reference generator failed:\n{}",
        String::from_utf8_lossy(&out.stderr),
    );
    Some(dir)
}

/// One generated container plus everything the reference decoder said
/// about it.
struct Fixture {
    label: String,
    woff2: Vec<u8>,
    /// `tag -> table bytes`, as `fontTools`' WOFF2 *reader*
    /// reconstructs them.
    reference: BTreeMap<u32, Vec<u8>>,
    /// `tag -> origLength`, straight off the container's directory.
    orig_len: BTreeMap<u32, usize>,
    transformed: Vec<String>,
}

/// Every fixture in `dir`.
fn fixtures(dir: &Path) -> Vec<Fixture> {
    let mut out = Vec::new();
    let mut names: Vec<PathBuf> = std::fs::read_dir(dir)
        .expect("read fixture dir")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "woff2"))
        .collect();
    names.sort();
    for path in names {
        let label = path
            .file_stem()
            .expect("stem")
            .to_string_lossy()
            .into_owned();
        let woff2 = std::fs::read(&path).expect("read woff2");
        let tdir = path.with_extension("tables");
        let mut reference = BTreeMap::new();
        for entry in std::fs::read_dir(&tdir).expect("read reference tables") {
            let p = entry.expect("dir entry").path();
            let hex = p.file_stem().expect("stem").to_string_lossy().into_owned();
            let tag = u32::from_str_radix(&hex, 16).expect("hex tag");
            reference.insert(tag, std::fs::read(&p).expect("read reference table"));
        }
        let transformed: Vec<String> = std::fs::read_to_string(path.with_extension("transformed"))
            .expect("read transformed list")
            .lines()
            .map(str::to_owned)
            .filter(|s| !s.is_empty())
            .collect();
        let orig_len: BTreeMap<u32, usize> =
            std::fs::read_to_string(path.with_extension("origlen"))
                .expect("read origlen")
                .lines()
                .filter(|l| !l.is_empty())
                .map(|l| {
                    let (hex, len) = l.split_once('\t').expect("origlen line");
                    (
                        u32::from_str_radix(hex, 16).expect("hex tag"),
                        len.parse().expect("length"),
                    )
                })
                .collect();
        out.push(Fixture {
            label,
            woff2,
            reference,
            orig_len,
            transformed,
        });
    }
    assert!(!out.is_empty(), "the generator produced no fixtures");
    out
}

/// Split a `glyf` table into one byte-string per glyph, using `loca`.
///
/// The comparison the reconstruction gate actually needs: the *records*
/// are what the transform encodes, and the space between them is not.
fn glyph_records(glyf: &[u8], loca: &[u8], index_format: u16) -> Vec<Vec<u8>> {
    let entry = if index_format == 0 { 2 } else { 4 };
    let at = |k: usize| -> usize {
        let o = k * entry;
        if index_format == 0 {
            usize::from(u16::from_be_bytes([loca[o], loca[o + 1]])) * 2
        } else {
            u32::from_be_bytes([loca[o], loca[o + 1], loca[o + 2], loca[o + 3]]) as usize
        }
    };
    (0..loca.len() / entry - 1)
        .map(|i| {
            let (s, e) = (at(i), at(i + 1));
            let slot = &glyf[s..e];
            // Trailing zeroes in a slot are inter-glyph padding, which
            // `loca` places and the transform does not record.
            let mut end = slot.len();
            while end > 0 && slot[end - 1] == 0 {
                end -= 1;
            }
            slot[..end].to_vec()
        })
        .collect()
}

/// GATE 1 — reconstruction equality against a reference decoder.
///
/// Byte-identity, table by table, with two documented exceptions and
/// nothing else. Both are properties of the *container*, and both are
/// pinned by their own assertions rather than waved through:
///
/// 1. **`head.checkSumAdjustment`.** WOFF2 stores no checksums, so the
///    stored value describes the file the encoder saw and is wrong for
///    the file a decoder produces. `fontTools`' reader passes it
///    through; this decoder recomputes it per the OpenType algorithm.
///    `gh62_head_checksum_adjustment_is_recomputed_correctly` proves
///    the recomputed value is the correct one.
///
/// 2. **`glyf` / `loca` inter-glyph padding.** The transform encodes
///    each glyph's *record* and says nothing about the space between
///    records; `loca` is not transmitted at all. `fontTools`' reader
///    packs glyphs with a fixed heuristic that contradicts
///    `fontTools`' own *writer* (which pads every glyph to four bytes
///    before compressing), so its reconstruction does not even match
///    the `origLength` its own container declares. This decoder fits
///    the declared `origLength` instead, which is what reproduces the
///    source font. The gate therefore compares **every glyph's record,
///    byte for byte** — which is everything the transform actually
///    encodes — and separately asserts the length agreement the
///    reference gives up on.
///
/// Nothing else is weakened: every other table, on every face, in every
/// transform variant, is compared as raw bytes.
#[test]
fn gh62_every_reconstructed_table_matches_the_reference_decoder_byte_for_byte() {
    let Some(dir) = generate() else { return };
    let (mut tables_checked, mut records_checked) = (0usize, 0usize);
    let mut transformed_seen: BTreeMap<String, usize> = BTreeMap::new();
    let glyf = u32::from_be_bytes(*b"glyf");
    let loca = u32::from_be_bytes(*b"loca");
    let head = u32::from_be_bytes(*b"head");

    for f in fixtures(&dir) {
        let label = &f.label;
        for t in &f.transformed {
            *transformed_seen.entry(t.clone()).or_default() += 1;
        }
        let sfnt = otisk_text::woff2::decode_woff2(&f.woff2)
            .unwrap_or_else(|e| panic!("{label}: decode_woff2 failed: {e}"));
        let ours = tables_of(&sfnt);

        let ours_tags: Vec<String> = ours.keys().copied().map(tag_str).collect();
        let ref_tags: Vec<String> = f.reference.keys().copied().map(tag_str).collect();
        assert_eq!(
            ours_tags, ref_tags,
            "{label}: the reconstructed font must hold exactly the reference decoder's tables",
        );

        let glyf_transformed = f.transformed.iter().any(|t| t == "glyf");
        for (&tag, want) in &f.reference {
            let got = &ours[&tag];
            if tag == head {
                assert_eq!(
                    got[..8],
                    want[..8],
                    "{label}: head before checkSumAdjustment must match the reference",
                );
                assert_eq!(
                    got[12..],
                    want[12..],
                    "{label}: head after checkSumAdjustment must match the reference",
                );
            } else if glyf_transformed && (tag == glyf || tag == loca) {
                // Compared below, per glyph record.
            } else {
                assert!(
                    got == want,
                    "{label}: table `{}` differs from the reference decoder \
                     ({} bytes vs {}), transformed tables were {:?}",
                    tag_str(tag),
                    got.len(),
                    want.len(),
                    f.transformed,
                );
            }
            tables_checked += 1;
        }

        if glyf_transformed {
            // `loca`'s length is fixed by the glyph count and the index
            // format, so it must agree exactly even though its contents
            // encode the padding this decoder and the reference choose
            // differently.
            assert_eq!(
                ours[&loca].len(),
                f.reference[&loca].len(),
                "{label}: the rebuilt `loca` must hold the reference's number of offsets",
            );
            assert_eq!(
                ours[&glyf].len(),
                f.orig_len[&glyf],
                "{label}: the rebuilt `glyf` must be exactly the length the container's \
                 directory declares for the original table",
            );
            let ours_records = glyph_records(
                &ours[&glyf],
                &ours[&loca],
                u16::from_be_bytes([ours[&head][50], ours[&head][51]]),
            );
            let ref_records = glyph_records(
                &f.reference[&glyf],
                &f.reference[&loca],
                u16::from_be_bytes([f.reference[&head][50], f.reference[&head][51]]),
            );
            assert_eq!(
                ours_records.len(),
                ref_records.len(),
                "{label}: glyph count",
            );
            for (gid, (a, b)) in ours_records.iter().zip(&ref_records).enumerate() {
                assert!(
                    a == b,
                    "{label}: glyph {gid}'s record differs from the reference decoder \
                     ({} bytes vs {})",
                    a.len(),
                    b.len(),
                );
                records_checked += 1;
            }
        }
    }
    assert!(
        tables_checked > 200,
        "only {tables_checked} tables compared"
    );
    assert!(
        records_checked > 10_000,
        "only {records_checked} glyph records compared — the transform was barely reached",
    );
    // The corpus has to actually exercise the transforms, or the gate
    // is green on the null path alone.
    for t in ["glyf", "loca", "hmtx"] {
        assert!(
            transformed_seen.get(t).copied().unwrap_or(0) > 0,
            "no fixture transformed `{t}` — the gate never reached the reconstruction; \
             saw {transformed_seen:?}",
        );
    }
    eprintln!(
        "GH #62 reference gate: {tables_checked} tables and {records_checked} glyph records \
         compared; transformed {transformed_seen:?}"
    );
}

/// The one *field* this decoder deliberately does not copy from the
/// reference: prove the value it writes instead is the correct one,
/// i.e. that the whole reconstructed file sums to `0xB1B0AFBA`.
///
/// Like the main gate this one carries a floor. A test that walks
/// whatever it finds in a directory passes just as loudly over a
/// partial set as over the whole one — and this one shared a directory
/// with two other tests that were rebuilding it, so a partial set was
/// not hypothetical.
#[test]
fn gh62_head_checksum_adjustment_is_recomputed_correctly() {
    let Some(dir) = generate() else { return };
    let mut checked = 0usize;
    let mut transformed_seen: BTreeMap<String, usize> = BTreeMap::new();
    for f in fixtures(&dir) {
        for t in &f.transformed {
            *transformed_seen.entry(t.clone()).or_default() += 1;
        }
        let sfnt = otisk_text::woff2::decode_woff2(&f.woff2).expect("decode");
        let mut sum: u32 = 0;
        for c in sfnt.chunks(4) {
            let mut w = [0u8; 4];
            w[..c.len()].copy_from_slice(c);
            sum = sum.wrapping_add(u32::from_be_bytes(w));
        }
        assert_eq!(
            sum, 0xB1B0_AFBA,
            "{}: the reconstructed file must satisfy the OpenType checkSumAdjustment identity",
            f.label,
        );
        checked += 1;
    }
    // Four variants per face, and a face may legitimately fail to
    // express one; three per face is the floor that still means "the
    // whole corpus was walked".
    assert!(
        checked >= 3 * (CORPUS.len() + 1),
        "only {checked} fixtures checked for {} faces — the fixture set was partial",
        CORPUS.len() + 1,
    );
    for t in ["glyf", "loca", "hmtx"] {
        assert!(
            transformed_seen.get(t).copied().unwrap_or(0) > 0,
            "no fixture transformed `{t}`, so the recomputation was never checked over a \
             rebuilt table; saw {transformed_seen:?}",
        );
    }
}

/// The reference decoder must also accept what *this* crate's test
/// encoder produces.
///
/// Without this the hermetic gate is a closed loop: an encoder and a
/// decoder written together can agree on a misreading of the format and
/// round-trip perfectly. Handing the synthesised containers to
/// `fontTools` breaks the loop — if the encoder writes a stream
/// `fontTools` cannot read, or reads differently, it says so here.
#[test]
fn gh62_the_reference_decoder_reads_this_crates_own_containers() {
    let Some(_) = generate() else { return };
    let dir = unique_scratch_dir("ours");

    let variants = [
        ("null", otisk_text::test_woff2::Woff2Options::null()),
        ("glyf", otisk_text::test_woff2::Woff2Options::transformed()),
        (
            "glyf+hmtx",
            otisk_text::test_woff2::Woff2Options::fully_transformed(),
        ),
    ];
    let mut written = Vec::new();
    let coverage = write_coverage_face(&dir);
    let sources: Vec<PathBuf> = CORPUS
        .iter()
        .map(|f| assets().join(f))
        .chain(std::iter::once(coverage))
        .collect();
    for source in &sources {
        let face = source
            .file_name()
            .expect("file name")
            .to_string_lossy()
            .into_owned();
        let ttf = std::fs::read(source).expect("read face");
        for (name, options) in variants {
            let path = dir.join(format!("{face}__{name}.woff2"));
            std::fs::write(&path, otisk_text::test_woff2::encode_woff2(&ttf, options))
                .expect("write container");
            written.push((format!("{face}__{name}"), source.clone(), path));
        }
    }

    // One python invocation: read every container back with
    // `fontTools` and compare its reconstruction with the source font.
    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("gh62_woff2_crosscheck.py");
    let mut cmd = Command::new("python3");
    cmd.arg(&script);
    for (label, src, container) in &written {
        cmd.arg(label).arg(src).arg(container);
    }
    let out = cmd.output().expect("run fontTools over our containers");
    assert!(
        out.status.success(),
        "fontTools disagreed with a container this crate synthesised:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}

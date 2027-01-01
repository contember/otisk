//! The `external-data` build of `otisk-wasm` (`@otisk/preview/slim`) against
//! the full one.
//!
//! The slim module leaves its fonts, hyphenation patterns and FOGRA39 profile
//! out, and the host supplies the files a document turns out to need. What
//! has to hold, for a PDF and for a page's pixels:
//!
//! - with the files it asked for, and only those, the slim module's output is
//!   byte-identical to the full module's;
//! - without one of them it fails and names the file, and never returns
//!   anything else;
//! - one attempt names every file the document needs, so there is at most one
//!   more;
//! - a file that is not the right one is refused.
//!
//! Every document starts on a fresh instance, so a file another document
//! needed cannot hide one that was not reported.
//!
//! ```text
//! cargo test -p otisk --features wasm_parity --locked --test wasm_slim
//! ```

#![cfg(all(feature = "wasm_parity", any(target_os = "linux", target_os = "macos")))]

#[path = "support/wasm_build.rs"]
mod wasm_build;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use otisk::asset::data::DataItem;
use wasmtime::{Engine as WasmEngine, Instance, Linker, Memory, Module, Store};

/// Room for one call's inputs in guest memory.
const INPUT_CAP: usize = 16 << 20;
/// Room for its output: the pixels of an A3 page at 144 dpi are 16 MB.
const OUTPUT_CAP: usize = 48 << 20;
/// `[status: i32][len: u32]` before the payload.
const HEADER_LEN: usize = 8;

struct Modules {
    full: Module,
    slim: Module,
}

fn modules() -> &'static Modules {
    static MODULES: OnceLock<Modules> = OnceLock::new();
    MODULES.get_or_init(|| {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        // About V8's native stack, as in `wasm_long_lived_instance.rs`.
        let mut config = wasmtime::Config::new();
        config.max_wasm_stack(1 << 20);
        let engine = WasmEngine::new(&config).expect("wasmtime engine");
        let load = |features| {
            let path = wasm_build::build_wasm(&root, features);
            let bytes = std::fs::read(&path).expect("read the module");
            Module::from_binary(&engine, &bytes).expect("wasmtime accepts otisk-wasm")
        };
        let full = load("parity_raster");
        let slim = load("parity_raster,external-data");
        Modules { full, slim }
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Output {
    Pdf,
    Pixels,
}

const OUTPUTS: [Output; 2] = [Output::Pdf, Output::Pixels];

struct Document {
    name: String,
    html: String,
    assets: Vec<(String, Vec<u8>)>,
}

impl Document {
    fn inline(name: &str, html: &str) -> Self {
        Self {
            name: name.to_owned(),
            html: format!("<style>@page {{ size: 90mm 60mm; margin: 5mm }}</style>{html}"),
            assets: Vec::new(),
        }
    }
}

/// One instance and a region of its memory the host owns: the guest's
/// allocator only takes pages it grows itself.
struct Guest {
    store: Store<()>,
    instance: Instance,
    memory: Memory,
    region: usize,
}

impl Guest {
    fn new(module: &Module) -> Self {
        let mut store = Store::new(module.engine(), ());
        let instance = Linker::new(module.engine())
            .instantiate(&mut store, module)
            .expect("instantiate otisk-wasm");
        let memory = instance
            .get_memory(&mut store, "memory")
            .expect("otisk-wasm exports its memory");
        let region = memory.data_size(&store);
        memory
            .grow(&mut store, (INPUT_CAP + OUTPUT_CAP).div_ceil(65_536) as u64)
            .expect("grow guest memory for the host region");
        Self {
            store,
            instance,
            memory,
            region,
        }
    }

    /// Write `input` at `*offset` of the region and move the offset past it.
    fn put(&mut self, offset: &mut usize, input: &[u8]) -> (i32, i32) {
        let at = self.region + *offset;
        *offset = (*offset + input.len()).next_multiple_of(16);
        assert!(*offset <= INPUT_CAP, "inputs do not fit the host region");
        self.memory
            .write(&mut self.store, at, input)
            .expect("in bounds");
        (at as i32, input.len() as i32)
    }

    fn out(&self) -> i32 {
        (self.region + INPUT_CAP) as i32
    }

    /// The payload of a call that returned `written`, or its message.
    fn answer(&self, written: i32) -> Result<Vec<u8>, String> {
        let written = usize::try_from(written).map_err(|_| format!("status {written}"))?;
        let packed = &self.memory.data(&self.store)[self.out() as usize..][..written];
        let (header, payload) = packed.split_at(HEADER_LEN);
        if header[..4] == [0; 4] {
            Ok(payload.to_vec())
        } else {
            Err(String::from_utf8_lossy(payload).into_owned())
        }
    }

    fn render(&mut self, document: &Document, output: Output) -> Result<Vec<u8>, String> {
        let mut offset = 0;
        let (html, html_len) = self.put(&mut offset, document.html.as_bytes());
        let (assets, assets_len) = self.put(&mut offset, &encode_assets(&document.assets));
        let (out, cap) = (self.out(), OUTPUT_CAP as i32);
        let written = match output {
            Output::Pdf => self
                .instance
                .get_typed_func::<(i32, i32, i32, i32, f32, i32, i32, i32, i32), i32>(
                    &mut self.store,
                    "render_pdf_raw_with_assets",
                )
                .expect("the PDF export")
                .call(
                    &mut self.store,
                    (html, html_len, html, 0, 5.0, assets, assets_len, out, cap),
                ),
            Output::Pixels => self
                .instance
                .get_typed_func::<(i32, i32, i32, i32, i32, f32, i32, i32), i32>(
                    &mut self.store,
                    "render_page_rgba_raw",
                )
                .expect("the raster export")
                .call(
                    &mut self.store,
                    (html, html_len, assets, assets_len, 0, 1.0, out, cap),
                ),
        }
        .map_err(|trap| format!("trap: {trap:#}"))?;
        self.answer(written)
    }

    /// A PDF with the FOGRA39 output intent, which the npm package cannot
    /// make and an `external-data` build with `pdf-export` can.
    fn render_fogra39(&mut self, document: &Document) -> Result<Vec<u8>, String> {
        let mut offset = 0;
        let (html, html_len) = self.put(&mut offset, document.html.as_bytes());
        let (out, cap) = (self.out(), OUTPUT_CAP as i32);
        let written = self
            .instance
            .get_typed_func::<(i32, i32, i32, i32, f32, i32, i32, u32, i32, i32), i32>(
                &mut self.store,
                "render_pdf_raw_with_assets_and_profile",
            )
            .expect("the PDF export with a profile")
            .call(
                &mut self.store,
                (html, html_len, html, 0, 5.0, html, 0, 1, out, cap),
            )
            .map_err(|trap| format!("trap: {trap:#}"))?;
        self.answer(written)
    }

    fn supply(&mut self, name: &str, bytes: &[u8]) -> Result<(), String> {
        let mut offset = 0;
        let (name, name_len) = self.put(&mut offset, name.as_bytes());
        let (data, data_len) = self.put(&mut offset, bytes);
        let out = self.out();
        let written = self
            .instance
            .get_typed_func::<(i32, i32, i32, i32, i32, i32), i32>(
                &mut self.store,
                "supply_data_raw",
            )
            .expect("the slim build's supply export")
            .call(
                &mut self.store,
                (name, name_len, data, data_len, out, OUTPUT_CAP as i32),
            )
            .map_err(|trap| format!("trap: {trap:#}"))?;
        self.answer(written).map(|_| ())
    }
}

/// The wire format of `render_pdf_raw_with_assets`.
fn encode_assets(assets: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut out = (assets.len() as u32).to_le_bytes().to_vec();
    for (url, bytes) in assets {
        for part in [url.as_bytes(), bytes] {
            out.extend_from_slice(&(part.len() as u32).to_le_bytes());
            out.extend_from_slice(part);
        }
    }
    out
}

/// The file behind each item, as the npm package ships it.
fn data_file(item: DataItem) -> &'static [u8] {
    use otisk::text::cache;
    static FILES: OnceLock<BTreeMap<DataItem, Vec<u8>>> = OnceLock::new();
    match item {
        DataItem::Regular => cache::DEFAULT_FONT_BYTES,
        DataItem::Bold => cache::BOLD_FONT_BYTES,
        DataItem::Hebrew => cache::HEBREW_FONT_BYTES,
        DataItem::Arabic => cache::ARABIC_FONT_BYTES,
        DataItem::Variable => cache::VARIABLE_FONT_BYTES,
        _ => &FILES.get_or_init(|| {
            [
                (DataItem::HyphenationCs, "text/assets/hyphenation/cs"),
                (DataItem::HyphenationDe, "text/assets/hyphenation/de-1996"),
                (DataItem::HyphenationEnGb, "text/assets/hyphenation/en-gb"),
                (DataItem::HyphenationEnUs, "text/assets/hyphenation/en-us"),
                (DataItem::HyphenationFr, "text/assets/hyphenation/fr"),
                (DataItem::Fogra39, "color/assets/icc/CoatedFOGRA39"),
            ]
            .map(|(item, path)| {
                let suffix = if item == DataItem::Fogra39 {
                    "icc"
                } else {
                    "standard.bincode"
                };
                let path = format!("{}/../otisk-{path}.{suffix}", env!("CARGO_MANIFEST_DIR"));
                let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("read {path}: {e}"));
                (item, bytes)
            })
            .into()
        })[&item],
    }
}

/// The files an error names, or `None` for any other error.
fn missing_in(error: &str) -> Option<Vec<DataItem>> {
    let (_, names) = error.split_once("data files that were not supplied: ")?;
    Some(
        names
            .split(", ")
            .map(|name| DataItem::from_name(name).expect("a known item"))
            .collect(),
    )
}

/// Render on a fresh slim instance, supplying what each attempt asks for.
/// Returns the output and what each failed attempt named.
fn render_slim(
    document: &Document,
    output: Output,
) -> (Result<Vec<u8>, String>, Vec<Vec<DataItem>>) {
    let mut guest = Guest::new(&modules().slim);
    let mut rounds = Vec::new();
    loop {
        let result = guest.render(document, output);
        let Some(missing) = result.as_ref().err().and_then(|e| missing_in(e)) else {
            return (result, rounds);
        };
        assert!(
            rounds.len() < DataItem::ALL.len(),
            "{}: asks for {missing:?} again and again",
            document.name
        );
        for item in &missing {
            guest
                .supply(item.name(), data_file(*item))
                .expect("the right file is accepted");
        }
        rounds.push(missing);
    }
}

/// What is wrong with `document` on the slim build, if anything, and what
/// its attempts named.
fn compare(document: &Document, output: Output) -> (Vec<String>, Vec<Vec<DataItem>>) {
    let full = Guest::new(&modules().full).render(document, output);
    let (slim, rounds) = render_slim(document, output);
    let mut wrong = Vec::new();
    if full != slim || full.is_err() {
        let describe = |r: &Result<Vec<u8>, String>| match r {
            Ok(bytes) => format!("{} bytes", bytes.len()),
            Err(e) => format!("error {e:?}"),
        };
        wrong.push(format!(
            "{} {output:?}: full gives {}, slim {} after {rounds:?}",
            document.name,
            describe(&full),
            describe(&slim),
        ));
    }
    if rounds.len() > 1 {
        wrong.push(format!(
            "{} {output:?}: needs more than one extra round: {rounds:?}",
            document.name
        ));
    }
    (wrong, rounds)
}

/// An 8 x 8 baseline JPEG in CMYK, without an ICC profile. Every coefficient
/// is zero.
fn cmyk_jpeg() -> Vec<u8> {
    let mut jpeg = vec![0xFF, 0xD8];
    let mut segment = |marker: u8, body: &[u8]| {
        jpeg.extend_from_slice(&[0xFF, marker]);
        jpeg.extend_from_slice(&(body.len() as u16 + 2).to_be_bytes());
        jpeg.extend_from_slice(body);
    };
    let mut quantisation = vec![0];
    quantisation.extend_from_slice(&[1; 64]);
    segment(0xDB, &quantisation);
    segment(
        0xC0,
        &[
            8, 0, 8, 0, 8, 4, 1, 0x11, 0, 2, 0x11, 0, 3, 0x11, 0, 4, 0x11, 0,
        ],
    );
    // One DC and one AC table, each with the single code `0` for "nothing".
    for class in [0x00, 0x10] {
        let mut table = vec![class, 1];
        table.extend_from_slice(&[0; 15]);
        table.push(0);
        segment(0xC4, &table);
    }
    segment(0xDA, &[4, 1, 0, 2, 0, 3, 0, 4, 0, 0, 63, 0]);
    jpeg.extend_from_slice(&[0x00, 0xFF, 0xD9]);
    jpeg
}

/// A document for each item, with what its PDF needs and what its preview
/// needs.
fn documents() -> Vec<(Document, Vec<DataItem>, Vec<DataItem>)> {
    use DataItem::{
        Arabic, Bold, Fogra39, Hebrew, HyphenationCs, HyphenationDe, HyphenationEnGb,
        HyphenationEnUs, HyphenationFr, Regular, Variable,
    };
    let same = |name: &str, html: &str, needs: &[DataItem]| {
        (Document::inline(name, html), needs.to_vec(), needs.to_vec())
    };
    let hyphenated = |lang: &str, text: &str, item| {
        same(
            lang,
            &format!("<p lang='{lang}' style='hyphens: auto; width: 14mm'>{text}</p>"),
            &[Regular, item],
        )
    };
    let mut own_font = same(
        "a font of its own",
        "<style>@font-face { font-family: Own; src: url(own.ttf) } \
         body { font-family: Own }</style><p>Příliš žluťoučký kůň</p>",
        &[],
    );
    own_font
        .0
        .assets
        .push(("own.ttf".to_owned(), data_file(Regular).to_vec()));
    let mut cmyk = (
        Document::inline("a CMYK image", "<p>Photo <img src='photo.jpg'></p>"),
        vec![Regular, Fogra39],
        vec![Regular],
    );
    cmyk.0.assets.push(("photo.jpg".to_owned(), cmyk_jpeg()));
    let mut cmyk_in_svg = (
        Document::inline(
            "a CMYK image in an SVG",
            "<svg width='40' height='40'><image href='photo.jpg' width='40' height='40'/></svg>",
        ),
        // The line the SVG stands on has a font.
        vec![Regular, Fogra39],
        vec![Regular],
    );
    cmyk_in_svg
        .0
        .assets
        .push(("photo.jpg".to_owned(), cmyk_jpeg()));
    let mut everything = (
        Document::inline(
            "everything at once",
            "<h1>Nadpis</h1><p>שלום مرحبا 漢字 ☃ <img src='photo.jpg'></p>\
             <p style='font-family: \"Noto Sans Variable\"'>Variable</p>\
             <p lang='cs' style='hyphens: auto; width: 14mm'>nejneobhospodařovávatelnější</p>\
             <p lang='de' style='hyphens: auto; width: 14mm'>Donaudampfschifffahrt</p>",
        ),
        vec![
            Regular,
            Bold,
            Hebrew,
            Arabic,
            Variable,
            HyphenationCs,
            HyphenationDe,
            Fogra39,
        ],
        vec![
            Regular,
            Bold,
            Hebrew,
            Arabic,
            Variable,
            HyphenationCs,
            HyphenationDe,
        ],
    );
    everything
        .0
        .assets
        .push(("photo.jpg".to_owned(), cmyk_jpeg()));
    vec![
        same("plain", "<p>Příliš žluťoučký kůň</p>", &[Regular]),
        same(
            "empty",
            "<div style='height: 5mm; background: red'></div>",
            &[],
        ),
        same("bold", "<h1>Nadpis</h1><p>Text</p>", &[Regular, Bold]),
        same("only bold", "<h1>Nadpis</h1>", &[Bold]),
        same("Hebrew", "<p>Text שלום</p>", &[Regular, Hebrew]),
        same("Arabic", "<p>Text مرحبا</p>", &[Regular, Arabic]),
        same("CJK and symbols", "<p>Text 漢字 ☃ ✓ → 😀</p>", &[Regular]),
        same(
            "the variable font",
            "<p style='font-family: \"Noto Sans Variable\"; font-weight: 550'>Variable</p>",
            &[Variable],
        ),
        hyphenated("cs", "nejneobhospodařovávatelnější", HyphenationCs),
        hyphenated("de", "Donaudampfschifffahrtsgesellschaft", HyphenationDe),
        hyphenated("en-GB", "internationalisation", HyphenationEnGb),
        hyphenated("en-US", "internationalization", HyphenationEnUs),
        hyphenated("fr", "anticonstitutionnellement", HyphenationFr),
        same(
            "SVG text",
            "<svg width='200' height='40'><text x='5' y='20' font-family='Noto Sans' \
             font-size='12'>Label</text></svg>",
            &[Regular],
        ),
        same(
            "bold SVG text",
            "<svg width='200' height='40'><text x='5' y='20' font-family='Noto Sans' \
             font-weight='bold' font-size='12'>Label</text></svg>",
            &[Bold],
        ),
        own_font,
        cmyk,
        cmyk_in_svg,
        everything,
    ]
}

/// What a document of [`documents`] asks for and could do without. A font
/// that is missing cannot say which characters it lacks, so the default
/// fonts that would stand in for them are named too, rather than risk
/// another round.
fn asked_in_vain(document: &str) -> &'static [DataItem] {
    match document {
        "SVG text" | "the variable font" => &[DataItem::Bold],
        "bold SVG text" => &[DataItem::Regular],
        _ => &[],
    }
}

#[test]
fn a_document_names_what_it_needs_and_then_matches_the_full_module() {
    let mut wrong = Vec::new();
    for (document, for_pdf, for_pixels) in documents() {
        for (output, needs) in [(Output::Pdf, for_pdf), (Output::Pixels, for_pixels)] {
            let (problems, rounds) = compare(&document, output);
            wrong.extend(problems);
            let asked: BTreeSet<DataItem> = rounds.into_iter().flatten().collect();
            let mut expected: BTreeSet<DataItem> = needs.iter().copied().collect();
            expected.extend(asked_in_vain(&document.name));
            if asked != expected {
                wrong.push(format!(
                    "{} {output:?}: asks for {asked:?}, not {expected:?}",
                    document.name
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Whichever file is the one missing, the render fails and names it.
#[test]
fn any_one_missing_file_is_an_error() {
    let mut wrong = Vec::new();
    for (document, for_pdf, for_pixels) in documents() {
        for (output, needs) in [(Output::Pdf, for_pdf), (Output::Pixels, for_pixels)] {
            for left_out in &needs {
                let mut guest = Guest::new(&modules().slim);
                for item in DataItem::ALL {
                    if item != *left_out {
                        guest
                            .supply(item.name(), data_file(item))
                            .expect("accepted");
                    }
                }
                let result = guest.render(&document, output);
                let named = result.as_ref().err().and_then(|e| missing_in(e));
                if named.as_deref() != Some(&[*left_out]) {
                    wrong.push(format!(
                        "{} {output:?} without {left_out:?}: {:?}",
                        document.name,
                        result.map(|bytes| bytes.len())
                    ));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_wrong_file_is_refused_and_the_instance_goes_on() {
    let mut guest = Guest::new(&modules().slim);
    let document = Document::inline("plain", "<p>Text</p>");
    let regular = data_file(DataItem::Regular);
    let name = DataItem::Regular.name();
    let mut damaged = regular.to_vec();
    damaged[1000] ^= 1;
    for (name, bytes, reason) in [
        ("noto-sans.ttf", regular, "unknown data file"),
        (name, &[][..], "has 0 bytes instead of"),
        (name, &regular[..regular.len() - 1], "it is incomplete"),
        (
            name,
            data_file(DataItem::Bold),
            "not the file from this version",
        ),
        (
            name,
            b"<!doctype html><title>404</title>",
            "bytes instead of",
        ),
        (name, &damaged, "unexpected content"),
    ] {
        let refused = guest.supply(name, bytes).expect_err(reason);
        assert!(refused.contains(reason), "{refused}");
        let error = guest.render(&document, Output::Pdf).expect_err("missing");
        assert_eq!(missing_in(&error), Some(vec![DataItem::Regular]));
    }
    guest.supply(name, regular).expect("the right file");
    guest.supply(name, regular).expect("and again");
    let pdf = guest.render(&document, Output::Pdf);
    assert_eq!(
        pdf,
        Guest::new(&modules().full).render(&document, Output::Pdf)
    );
}

/// A failed render must leave nothing made with a stand-in for a later one on
/// the same instance.
///
/// The first document records the default font as missing with its first SVG,
/// so what its second one reads is not recorded any more, and usvg finds that
/// text's glyphs in the document's own font. The second document is that SVG
/// alone.
#[test]
fn an_svg_laid_out_with_a_stand_in_is_not_reused() {
    let first = "<svg width='200' height='40'><text x='5' y='20' font-family='Noto Sans' \
                 font-size='12'>First</text></svg>";
    let second = "<svg width='200' height='40'><text x='5' y='20' \
                  font-family='Noto Sans Variable' font-size='12'>Second</text></svg>";
    let document = |name: &str, body: &str| {
        let font = "<style>@font-face { font-family: Brand; src: url(brand.ttf) } \
                    body { font-family: Brand }</style>";
        let mut document = Document::inline(name, &format!("{font}{body}"));
        let brand = data_file(DataItem::Bold).to_vec();
        document.assets.push(("brand.ttf".to_owned(), brand));
        document
    };
    let both = document("both", &format!("{first}{second}"));
    let alone = document("alone", second);
    for output in OUTPUTS {
        let mut guest = Guest::new(&modules().slim);
        let error = guest.render(&both, output).expect_err("missing");
        let missing = missing_in(&error).expect("names the files");
        assert!(missing.contains(&DataItem::Regular), "{missing:?}");

        let error = guest.render(&alone, output).map(|bytes| bytes.len());
        let missing = missing_in(&error.expect_err("the font is still missing"));
        let missing = missing.expect("names the files");
        assert!(missing.contains(&DataItem::Variable), "{missing:?}");
        for item in missing {
            guest
                .supply(item.name(), data_file(item))
                .expect("accepted");
        }
        let full = Guest::new(&modules().full).render(&alone, output);
        assert!(full.is_ok() && guest.render(&alone, output) == full);
    }
}

/// The output intent's profile is compressed once per process, so a render
/// that lacks it must not get that far.
#[test]
fn a_missing_output_intent_profile_is_not_kept() {
    let document = Document::inline("plain", "<p>Text</p>");
    let mut guest = Guest::new(&modules().slim);
    // All but the profile, so that nothing else stops the first attempt.
    let regular = DataItem::Regular;
    guest
        .supply(regular.name(), data_file(regular))
        .expect("accepted");
    let error = guest.render_fogra39(&document).expect_err("missing");
    assert_eq!(missing_in(&error), Some(vec![DataItem::Fogra39]));
    guest
        .supply(DataItem::Fogra39.name(), data_file(DataItem::Fogra39))
        .expect("accepted");
    let full = Guest::new(&modules().full).render_fogra39(&document);
    assert!(full.is_ok() && guest.render_fogra39(&document) == full);
}

/// Every HTML file under `dir`, with the stylesheet beside it and the files
/// it mentions by their path from `base`.
fn corpus(dir: &Path, base: &Path, into: &mut Vec<Document>) {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .expect("read the corpus")
        .map(|entry| entry.expect("entry").path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            corpus(&path, base, into);
        } else if path.extension().is_some_and(|e| e == "html") {
            let html = std::fs::read_to_string(&path).expect("UTF-8");
            let css = std::fs::read_to_string(path.with_extension("css")).unwrap_or_default();
            let html = format!("<style>{css}</style>{html}");
            let mut assets = vec![
                (
                    "seed-font.ttf".to_owned(),
                    data_file(DataItem::Regular).to_vec(),
                ),
                (
                    "CoatedFOGRA39.icc".to_owned(),
                    data_file(DataItem::Fogra39).to_vec(),
                ),
            ];
            assets.extend(files_under(&base.join("assets"), base));
            assets.retain(|(url, _)| html.contains(url.as_str()));
            into.push(Document {
                name: path.display().to_string(),
                html,
                assets,
            });
        }
    }
}

fn files_under(dir: &Path, base: &Path) -> Vec<(String, Vec<u8>)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files = Vec::new();
    for entry in entries {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            files.extend(files_under(&path, base));
        } else {
            let url = path.strip_prefix(base).expect("under base");
            files.push((
                url.to_str().expect("UTF-8").to_owned(),
                std::fs::read(&path).expect("read an asset"),
            ));
        }
    }
    files
}

/// The visual fixtures and the examples: documents written for other reasons
/// than this test.
#[test]
fn the_fixtures_and_examples_match_the_full_module() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut documents = Vec::new();
    let visual = root.join("tests/fixtures/visual");
    corpus(&visual, &visual, &mut documents);
    for entry in std::fs::read_dir(root.join("../../examples")).expect("examples") {
        let dir = entry.expect("entry").path();
        if dir.is_dir() {
            corpus(&dir, &dir, &mut documents);
        }
    }
    assert!(documents.len() > 100, "{} documents", documents.len());

    // Two threads: the documents are independent, and an instance needs a
    // good deal of memory.
    let (left, right) = documents.split_at(documents.len() / 2);
    let run = |documents: &[Document]| {
        let mut wrong = Vec::new();
        let mut rounds = [0_usize; 3];
        for document in documents {
            for output in OUTPUTS {
                let (problems, attempts) = compare(document, output);
                wrong.extend(problems);
                rounds[attempts.len().min(2)] += 1;
            }
        }
        (wrong, rounds)
    };
    modules();
    let (a, b) = std::thread::scope(|scope| {
        let left = scope.spawn(|| run(left));
        let right = run(right);
        (left.join().expect("no panic"), right)
    });
    let wrong = [a.0, b.0].concat();
    eprintln!(
        "{} documents, PDF and pixels: {} renders needed no file, {} one extra round, {} more",
        documents.len(),
        a.1[0] + b.1[0],
        a.1[1] + b.1[1],
        a.1[2] + b.1[2],
    );
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

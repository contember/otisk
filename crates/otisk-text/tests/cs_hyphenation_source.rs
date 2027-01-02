//! Provenance gate for the embedded Czech hyphenation dictionary.
//!
//! `assets/hyphenation/cs.standard.bincode` is the dictionary
//! `src/hyphenation.rs` embeds for `lang="cs"`. It is built from
//! `assets/hyphenation/cs-hyph-cs.pat`, a verbatim copy of `dist/hyph-cs.pat.txt`
//! from hyph-cs (<https://github.com/contember/hyph-cs>, commit
//! a9b157980698b8f555ddaa5124761b5cccdb2b38). Those patterns are generated from
//! Czech National Corpus word forms labelled by the rules of the ÚJČ Internet
//! Language Reference Book, and licensed CC BY 4.0. The licence text and the
//! project's NOTICE sit beside them as `cs-hyph-cs.LICENSE` and
//! `cs-hyph-cs.NOTICE`. tex-hyphen's `hyph-cs.tex`, which the `hyphenation`
//! crate's own Czech dictionary is compiled from, is GPL-2.0-or-later and
//! cannot ship inside an Apache-2.0 otisk.
//!
//! The blob is rebuilt here with the builder and serializer the
//! `hyphenation` crate's own `build.rs` uses, and compared byte for byte, so
//! the embedded dictionary cannot drift from the source whose licence the
//! notices name. To update: copy a newer `dist/hyph-cs.pat.txt` (and its
//! LICENSE-DATA and NOTICE, if they changed), update the commit above and in
//! the notices, then regenerate:
//!
//! ```text
//! UPDATE_HYPHENATION=1 cargo test -p otisk-text --test cs_hyphenation_source
//! ```

use std::path::PathBuf;

use hyphenation_commons::dictionary::{Builder, Exceptions, Locus, Patterns, Standard};
use hyphenation_commons::parse::Parse;
use hyphenation_commons::Language;

fn assets() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets/hyphenation")
}

fn read(name: &str) -> String {
    let path = assets().join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// The dictionary exactly as `hyphenation`'s build script would make it from
/// these patterns: Czech, the language's own minima (2, 3), no exceptions.
fn build_from_source() -> Vec<u8> {
    let mut pairs: Vec<(String, Vec<Locus>)> = read("cs-hyph-cs.pat")
        .lines()
        .map(str::trim)
        // `%` lines are the file's header: source, licence and attribution.
        .filter(|l| !l.is_empty() && !l.starts_with('%'))
        .map(|l| Patterns::pair(l, str::to_owned))
        .collect();
    // `fst` needs its keys in byte order.
    pairs.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    let before = pairs.len();
    pairs.dedup_by(|a, b| a.0 == b.0);
    assert_eq!(
        before,
        pairs.len(),
        "cs-hyph-cs.pat repeats a letter sequence; the generator never does, so the file is damaged"
    );
    let patterns = Patterns::from_iter(pairs).expect("sorted, unique pattern keys build a trie");
    let dict = Standard::from(Builder {
        language: Language::Czech,
        patterns,
        exceptions: Exceptions::default(),
    });
    assert_eq!(dict.minima, (2, 3), "Czech hyphenmins stay left 2, right 3");
    bincode::serialize(&dict).expect("a Standard dictionary serializes")
}

#[test]
fn cs_dictionary_is_built_from_the_vendored_hyph_cs_patterns() {
    let built = build_from_source();
    let path = assets().join("cs.standard.bincode");
    if std::env::var_os("UPDATE_HYPHENATION").is_some() {
        std::fs::write(&path, &built).unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
        return;
    }
    let committed = std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    assert!(
        committed == built,
        "{} ({} bytes) is not the dictionary built from cs-hyph-cs.pat ({} bytes). Regenerate it:\n\
         UPDATE_HYPHENATION=1 cargo test -p otisk-text --test cs_hyphenation_source",
        path.display(),
        committed.len(),
        built.len()
    );
}

/// CC BY 4.0 travels with the patterns: the licence text is vendored verbatim
/// and the notices are generated from it, so it must stay the full text.
#[test]
fn cs_licence_is_the_full_cc_by_text() {
    let text = read("cs-hyph-cs.LICENSE");
    for needle in [
        "Creative Commons Attribution 4.0 International Public License",
        "Section 3 -- License Conditions.",
        "Section 5 -- Disclaimer of Warranties and Limitation of Liability.",
    ] {
        assert!(text.contains(needle), "cs-hyph-cs.LICENSE lost `{needle}`");
    }
}

/// CC BY 4.0 §3(a) asks for the creator, a licence reference and the source in
/// every copy: the vendored header and NOTICE must keep them, including the
/// Czech National Corpus attribution the patterns inherit.
#[test]
fn cs_source_keeps_its_attribution() {
    let pat = read("cs-hyph-cs.pat");
    for needle in [
        "hyph-cs",
        "https://github.com/contember/hyph-cs",
        "CC BY 4.0",
        "https://creativecommons.org/licenses/by/4.0/",
        "Český národní korpus",
    ] {
        assert!(
            pat.contains(needle),
            "cs-hyph-cs.pat lost `{needle}` from its header"
        );
    }
    let notice = read("cs-hyph-cs.NOTICE");
    for needle in [
        "Český národní korpus: Srovnávací frekvenční seznamy.",
        "Creative Commons Attribution 4.0 International (CC BY 4.0)",
    ] {
        assert!(notice.contains(needle), "cs-hyph-cs.NOTICE lost `{needle}`");
    }
}

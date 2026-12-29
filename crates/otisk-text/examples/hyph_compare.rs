//! Compare the breaks two hyphenation dictionaries give on a word list.
//!
//! ```text
//! cargo run -p otisk-text --example hyph_compare -- OLD.bincode NEW.bincode WORDS.txt [DIFF.tsv]
//! ```
//!
//! `WORDS.txt` holds one word per line, optionally followed by whitespace and a
//! frequency (the `word count` shape of common frequency lists). Words that
//! are not purely alphabetic are skipped. The summary goes to stdout; with
//! `DIFF.tsv`, every word whose breaks differ is written there as
//! `word<TAB>frequency<TAB>old<TAB>new` with hyphens at the break points.
//!
//! Written for the Czech pattern swap (tex-hyphen `hyph-cs.tex` to the
//! CC BY patterns of contember/hyph-cs), and kept for the next time a
//! dictionary changes.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::{BufReader, Write};

use hyphenation::{Hyphenator, Load, Standard};

fn load(path: &str) -> Standard {
    let file = File::open(path).unwrap_or_else(|e| panic!("open {path}: {e}"));
    Standard::from_reader(hyphenation::Language::Czech, &mut BufReader::new(file))
        .unwrap_or_else(|e| panic!("load {path}: {e}"))
}

fn marked(word: &str, breaks: &[usize]) -> String {
    let mut out = String::with_capacity(word.len() + breaks.len());
    let mut last = 0;
    for &b in breaks {
        out.push_str(&word[last..b]);
        out.push('-');
        last = b;
    }
    out.push_str(&word[last..]);
    out
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 4 {
        eprintln!("usage: hyph_compare OLD.bincode NEW.bincode WORDS.txt [DIFF.tsv]");
        std::process::exit(2);
    }
    let (old, new) = (load(&args[1]), load(&args[2]));
    let words =
        std::fs::read_to_string(&args[3]).unwrap_or_else(|e| panic!("read {}: {e}", args[3]));
    let mut diff = args
        .get(4)
        .map(|p| File::create(p).unwrap_or_else(|e| panic!("create {p}: {e}")));

    let mut seen = BTreeSet::new();
    let (mut n_words, mut n_freq) = (0u64, 0u64);
    let (mut same, mut same_freq) = (0u64, 0u64);
    let (mut differ, mut differ_freq) = (0u64, 0u64);
    let (mut old_breaks, mut new_breaks) = (0u64, 0u64);
    let (mut only_old, mut only_new) = (0u64, 0u64);
    let (mut old_none_new_some, mut old_some_new_none) = (0u64, 0u64);
    let mut hyphenable = 0u64;

    for line in words.lines() {
        let mut parts = line.split_whitespace();
        let Some(raw) = parts.next() else { continue };
        let freq: u64 = parts.next().and_then(|f| f.parse().ok()).unwrap_or(1);
        let word = raw.to_lowercase();
        if !word.chars().all(char::is_alphabetic) || !seen.insert(word.clone()) {
            continue;
        }
        n_words += 1;
        n_freq += freq;
        let a = old.hyphenate(&word).breaks;
        let b = new.hyphenate(&word).breaks;
        old_breaks += a.len() as u64;
        new_breaks += b.len() as u64;
        if !a.is_empty() || !b.is_empty() {
            hyphenable += 1;
        }
        if a == b {
            same += 1;
            same_freq += freq;
            continue;
        }
        differ += 1;
        differ_freq += freq;
        only_old += a.iter().filter(|x| !b.contains(x)).count() as u64;
        only_new += b.iter().filter(|x| !a.contains(x)).count() as u64;
        match (a.is_empty(), b.is_empty()) {
            (true, false) => old_none_new_some += 1,
            (false, true) => old_some_new_none += 1,
            _ => {}
        }
        if let Some(f) = diff.as_mut() {
            writeln!(
                f,
                "{word}\t{freq}\t{}\t{}",
                marked(&word, &a),
                marked(&word, &b)
            )
            .expect("write diff");
        }
    }

    let pct = |x: u64, of: u64| {
        if of == 0 {
            0.0
        } else {
            100.0 * x as f64 / of as f64
        }
    };
    println!("words compared:              {n_words}");
    println!("words with a break (either): {hyphenable}");
    println!(
        "identical breaks:            {same} ({:.2} %), {:.2} % of occurrences",
        pct(same, n_words),
        pct(same_freq, n_freq)
    );
    println!(
        "different breaks:            {differ} ({:.2} %), {:.2} % of occurrences",
        pct(differ, n_words),
        pct(differ_freq, n_freq)
    );
    println!("break points, old / new:     {old_breaks} / {new_breaks}");
    println!("points only in old:          {only_old}");
    println!("points only in new:          {only_new}");
    println!("old none, new some:          {old_none_new_some}");
    println!("old some, new none:          {old_some_new_none}");
}

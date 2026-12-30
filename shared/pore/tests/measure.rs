// Copyright 2026 Costas Kirgoussios
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Source-available software. It is NOT open source.
// Licensed under the PolyForm Noncommercial License 1.0.0 (LICENSE) together
// with the additional terms in LICENSE-ADDENDUM (evaluation grant,
// anti-circumvention). See both files at the repository root.

//! On-demand measurements of the index cost and the regex cost (spec 11, items 2
//! and 5). Every test is `#[ignore]`: run them one at a time, on an idle machine,
//! with `cargo nextest run -p pore --test measure --run-ignored all --no-capture`
//! (add `--release` for release figures). Each prints machine-readable lines
//! `MEASURE <name> key=value ...` to stderr and asserts nothing about timing, only
//! that the operation succeeded.
//!
//! The tree: when `PORE_MEASURE_TREE` names an existing directory it is indexed
//! (read-only; the cache goes into a temporary directory), otherwise a generated
//! tree is used: `PORE_MEASURE_FILES` files (default 10 000) of about 4 KiB each of
//! deterministic pseudo-text, spread over 300 directories.
//!
//! Regex forms, as run by `measure_regex_cost`:
//! - `a_aa_plus_b`, `dotstar4_x`, `class_1_200_x`: the query text goes through
//!   `pore::query::parse_file_query` (the production parser, which refuses queries
//!   over `pore::query::MAX_QUERY_BYTES`), then `FileIndex::search`.
//! - `alt_<n>_parser`: an alternation of `n` distinct 6-letter words through
//!   `parse_file_query`, for `n` = 50, 100, 150, 200, 300, 400 and the largest count whose query
//!   text fits the 4096-byte cap (583).
//! - `alt_<n>_direct`: the same kind of alternation built with
//!   `tantivy::query::RegexQuery::from_pattern` on the `contents` field and run
//!   through the same `FileIndex::search`, for `n` = 583 and 10 000. It bypasses the
//!   byte cap of the parser, so the 10 000-word pattern, far over the cap, can be run.
//!   Tantivy itself refuses a compiled regex of more than 1000 automaton states
//!   (seen in the smoke run), so the large alternations are expected to report an
//!   `err:` result rather than a time.
//!
//! Each regex runs in its own thread under a 60 s watchdog that only reports
//! (`result=still_running_after_60s`) and never kills anything. A stuck thread
//! cannot be interrupted; the test then skips the remaining patterns (running them
//! next to it would measure contention) and returns, and the short-lived process
//! ends with the harness.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use pore::file::{
    CancelStyle, FileIndex, FileIndexOptions, FileSearchOptions, UpdateControl, UpdateReport,
};
use pore::language::LanguageRef;
use pore::query::parse_file_query;
use pore::Limits;
use tantivy::query::{Query, RegexQuery};
use tempfile::TempDir;

const DEFAULT_FILES: usize = 10_000;
const BYTES_PER_FILE: usize = 4096;
const DIRECTORIES: usize = 300;
const WATCHDOG: Duration = Duration::from_secs(60);

/// Minimal deterministic generator (an LCG), so the tree needs no `rand`.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next()).unwrap_or(0) % n
    }
}

/// A fixed vocabulary of a few hundred words, a good part of them `a`-heavy.
fn vocabulary() -> Vec<String> {
    let mut words: Vec<String> = [
        "banana",
        "bananas",
        "alabama",
        "abaca",
        "aab",
        "aaab",
        "aaaab",
        "aaaaaab",
        "baa",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "ab",
        "aba",
        "abba",
        "canal",
        "cabal",
        "dada",
        "mama",
        "papa",
        "taxa",
        "xanax",
        "lava",
        "saga",
        "plaza",
        "agenda",
    ]
    .iter()
    .map(|w| (*w).to_string())
    .collect();
    for c1 in "bcdfghklmnprstvz".chars() {
        for v1 in "aeiou".chars() {
            for c2 in "lmnrst".chars() {
                for v2 in ['a', 'a', 'e'] {
                    words.push(format!("{c1}{v1}{c2}{v2}"));
                }
            }
        }
    }
    words
}

/// One file's text: words from the vocabulary, about `bytes` long.
fn pseudo_text(rng: &mut Lcg, words: &[String], bytes: usize) -> String {
    let mut text = String::with_capacity(bytes + 64);
    let mut on_line = 0;
    while text.len() < bytes {
        text.push_str(&words[rng.below(words.len())]);
        on_line += 1;
        if on_line == 10 {
            text.push('\n');
            on_line = 0;
        } else {
            text.push(' ');
        }
    }
    text.push('\n');
    text
}

/// A deterministic tree of `files` files of about `bytes_per_file` bytes each,
/// under `<tmp>/src`, spread over 300 subdirectories.
fn generated_tree(files: usize, bytes_per_file: usize) -> TempDir {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("src");
    let words = vocabulary();
    let mut rng = Lcg(0x5eed_0001);
    let extensions = ["txt", "rs", "md"];
    for i in 0..files {
        let dir = root.join(format!("d{:03}", i % DIRECTORIES));
        if i < DIRECTORIES {
            fs::create_dir_all(&dir).unwrap();
        }
        let name = format!("f{i:06}.{}", extensions[i % extensions.len()]);
        fs::write(
            dir.join(name),
            pseudo_text(&mut rng, &words, bytes_per_file),
        )
        .unwrap();
    }
    tmp
}

/// Peak resident set size in KiB (`VmHWM`), Linux only.
fn peak_rss_kib() -> Option<u64> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let status = fs::read_to_string("/proc/self/status").ok()?;
    status
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

/// The tree to index and what keeps it alive.
struct Tree {
    root: PathBuf,
    _generated: Option<TempDir>,
}

fn pick_tree() -> Tree {
    if let Some(dir) = std::env::var_os("PORE_MEASURE_TREE") {
        let dir = PathBuf::from(dir);
        if dir.is_dir() {
            return Tree {
                root: fs::canonicalize(&dir).unwrap(),
                _generated: None,
            };
        }
    }
    let files = std::env::var("PORE_MEASURE_FILES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_FILES);
    let tmp = generated_tree(files, BYTES_PER_FILE);
    Tree {
        root: fs::canonicalize(tmp.path().join("src")).unwrap(),
        _generated: Some(tmp),
    }
}

/// Limits with nothing capped, so a measurement sees the whole tree.
fn unlimited() -> Limits {
    Limits {
        max_files: usize::MAX,
        max_file_bytes: u64::MAX / 4,
        deadline: Duration::from_secs(10 * 365 * 24 * 3600),
        cache_budget_bytes: u64::MAX,
        ..Limits::default()
    }
}

fn update(index: &mut FileIndex) -> UpdateReport {
    let cancel = AtomicBool::new(false);
    index
        .update(&UpdateControl {
            rebuild: false,
            deadline: Instant::now() + Duration::from_secs(10 * 365 * 24 * 3600),
            cancel: &cancel,
            on_file: None,
            cancel_style: CancelStyle::Spec,
        })
        .unwrap()
}

fn dir_bytes(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| match entry.metadata() {
            Ok(meta) if meta.is_dir() => dir_bytes(&entry.path()),
            Ok(meta) => meta.len(),
            Err(_) => 0,
        })
        .sum()
}

/// A freshly created cache directory; the temporary directory goes with it.
fn new_cache() -> (TempDir, PathBuf) {
    let tmp = TempDir::new().unwrap();
    let cache = tmp.path().join("cache");
    (tmp, cache)
}

/// Opens an index over `root` with unlimited limits and runs the first update.
fn build_index(root: &Path, cache: &Path) -> (FileIndex, UpdateReport, Duration) {
    let mut index = FileIndex::open(
        root,
        root,
        Some(cache),
        &FileIndexOptions::default(),
        &unlimited(),
    )
    .unwrap();
    let started = Instant::now();
    let report = update(&mut index);
    (index, report, started.elapsed())
}

fn search_options() -> FileSearchOptions {
    FileSearchOptions {
        limit: 1_000_000,
        filename_only: true,
        ..FileSearchOptions::default()
    }
}

#[test]
#[ignore = "on-demand measurement; run alone with --run-ignored all"]
fn measure_index_time_and_memory() {
    let tree = pick_tree();
    let (_cache_tmp, cache) = new_cache();

    let (mut index, report, took) = build_index(&tree.root, &cache);
    eprintln!(
        "MEASURE index files={} seconds={:.3} peak_rss_kib={} cache_bytes={} indexed={} skipped={}",
        report.files_seen,
        took.as_secs_f64(),
        peak_rss_kib().map_or_else(|| "n/a".to_string(), |v| v.to_string()),
        dir_bytes(&cache),
        report.indexed,
        report.skipped,
    );

    let started = Instant::now();
    let again = update(&mut index);
    eprintln!(
        "MEASURE reindex_noop seconds={:.3} indexed={}",
        started.elapsed().as_secs_f64(),
        again.indexed,
    );

    let query_text = std::env::var("PORE_MEASURE_QUERY").unwrap_or_else(|_| "banana".to_string());
    let query = parse_file_query(&LanguageRef::English, &query_text).unwrap();
    let started = Instant::now();
    let output = index.search(&*query, &search_options()).unwrap();
    eprintln!(
        "MEASURE search seconds={:.3} hits={}",
        started.elapsed().as_secs_f64(),
        output.hits.len(),
    );
}

/// How a pattern's query is built.
enum Form {
    /// The production parser, with the query text.
    Parser(String),
    /// `RegexQuery::from_pattern` on the `contents` field, with the bare pattern.
    Direct(String),
}

/// `count` distinct 6-letter words, deterministic.
fn six_letter_words(count: usize) -> Vec<String> {
    let mut rng = Lcg(0x00c0_ffee);
    let mut seen = std::collections::BTreeSet::new();
    while seen.len() < count {
        let word: String = (0..6)
            .map(|_| char::from(b'a' + u8::try_from(rng.below(26)).unwrap_or(0)))
            .collect();
        seen.insert(word);
    }
    seen.into_iter().collect()
}

/// The result text of one regex run.
type Outcome = (f64, usize, String);

fn run_form(index: &FileIndex, form: &Form) -> Outcome {
    let built: Result<Box<dyn Query>, String> = match form {
        Form::Parser(text) => parse_file_query(&LanguageRef::English, text)
            .map_err(|e| format!("err:{}", e.code.as_str())),
        Form::Direct(pattern) => RegexQuery::from_pattern(pattern, *index.contents())
            .map(|q| Box::new(q) as Box<dyn Query>)
            .map_err(|_| "err:regex_compile".to_string()),
    };
    let query = match built {
        Ok(query) => query,
        Err(result) => return (0.0, 0, result),
    };
    let started = Instant::now();
    let outcome = index.search(&*query, &search_options());
    let seconds = started.elapsed().as_secs_f64();
    match outcome {
        Ok(output) => (seconds, output.hits.len(), "ok".to_string()),
        Err(e) => (seconds, 0, format!("err:{}", e.code.as_str())),
    }
}

#[test]
#[ignore = "on-demand measurement; run alone with --run-ignored all"]
fn measure_regex_cost() {
    let tree = pick_tree();
    let (_cache_tmp, cache) = new_cache();
    let (index, _report, _took) = build_index(&tree.root, &cache);

    // The largest alternation of 6-letter words whose query text fits the cap:
    // `contents:/` (10) + words joined by `|` + `/` (1).
    let overhead = "contents:/".len() + "/".len();
    let fit = (pore::query::MAX_QUERY_BYTES - overhead + 1) / 7;
    let alternation = |count: usize| six_letter_words(count).join("|");

    let mut patterns: Vec<(String, Form)> = vec![
        (
            "a_aa_plus_b".to_string(),
            Form::Parser("contents:/(a|aa)+b/".into()),
        ),
        (
            "dotstar4_x".to_string(),
            Form::Parser("contents:/.*.*.*.*x/".into()),
        ),
        (
            "class_1_200_x".to_string(),
            Form::Parser("contents:/[a-z]{1,200}x/".into()),
        ),
    ];
    // Alternations of 6-letter words: tantivy refuses a compiled regex of more than
    // 1000 automaton states, so the sizes below show where that limit lies. The
    // parser forms stop at the 4096-byte cap (`fit` words); the direct forms bypass
    // the cap.
    for count in [50, 100, 150, 200, 300, 400, fit] {
        patterns.push((
            format!("alt_{count}_parser"),
            Form::Parser(format!("contents:/{}/", alternation(count))),
        ));
    }
    for count in [fit, 10_000] {
        patterns.push((
            format!("alt_{count}_direct"),
            Form::Direct(alternation(count)),
        ));
    }

    for (position, (name, form)) in patterns.iter().enumerate() {
        let (tx, rx) = mpsc::channel();
        let worker_index = index.clone();
        let worker_form = match form {
            Form::Parser(t) => Form::Parser(t.clone()),
            Form::Direct(p) => Form::Direct(p.clone()),
        };
        // A watchdog that only reports: a stuck thread is left running, never
        // killed, and the process ends with the harness.
        thread::spawn(move || {
            // reason: the receiver is gone only after the watchdog fired, and the process ends then
            let _ = tx.send(run_form(&worker_index, &worker_form));
        });
        match rx.recv_timeout(WATCHDOG) {
            Ok((seconds, hits, result)) => {
                eprintln!(
                    "MEASURE regex pattern={name} seconds={seconds:.3} hits={hits} result={result}"
                );
            }
            Err(_) => {
                eprintln!(
                    "MEASURE regex pattern={name} seconds={} hits=0 result=still_running_after_60s",
                    WATCHDOG.as_secs()
                );
                for (skipped, _) in patterns.iter().skip(position + 1) {
                    eprintln!(
                        "MEASURE regex pattern={skipped} seconds=0 hits=0 result=not_run_previous_pattern_still_running"
                    );
                }
                return;
            }
        }
    }
}

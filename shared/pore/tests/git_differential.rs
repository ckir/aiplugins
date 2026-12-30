// Copyright 2026 Costas Kirgoussios
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Source-available software. It is NOT open source.
// Licensed under the PolyForm Noncommercial License 1.0.0 (LICENSE) together
// with the additional terms in LICENSE-ADDENDUM (evaluation grant,
// anti-circumvention). See both files at the repository root.

//! Differential test of the walker against real git (capstone r7).
//!
//! Random layouts of `.gitignore` files, `info/exclude`, `!` lines, directory
//! rules and planted `.jj` markers are built under a real repository; the files
//! the walker yields are compared with `git ls-files --others --exclude-standard`.
//!
//! - UNSAFE divergence (the walker yields a file git ignores) fails the test for
//!   every walk root.
//! - A selected root below the repository is compared too, except under a planted
//!   `.jj`, which is a real marker there and makes that directory the repository root.
//! - From the repository root the sets must be equal: no over-exclusion is
//!   documented there.
//! - From a directory below the root, over-exclusion is allowed (README: a rule
//!   above the walk root cannot be undone from at or below it).
//!
//! Skipped (passes) when `git` is not installed. Hidden entries are removed from
//! both sides, because the walker never yields them by design.

#![cfg(unix)]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use pore::visibility::narrowed_walker;

/// xorshift64*: a small deterministic generator, so a failing seed reproduces.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }
}

const DIRS: &[&str] = &["a", "b", "c", "a/b", "a/c", "b/a", "a/b/c", "c/a"];
const FILES: &[&str] = &["x.txt", "y.txt", "z.log", "secret.txt", "w.rs"];
const RULES: &[&str] = &[
    "x.txt",
    "*.log",
    "a/",
    "b/",
    "/x.txt",
    "!x.txt",
    "!*.log",
    "!a/",
    "secret.txt",
    "!secret.txt",
    "c",
    "!b/",
    "y.txt",
    "*.txt",
    "!y.txt",
    "a/b/",
    "!a/b/",
    "**/c/",
    "/a/*.txt",
];

fn git(repo: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let out = Command::new("git")
        .args(args)
        .current_dir(repo)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("XDG_CONFIG_HOME", std::env::var("XDG_CONFIG_HOME").unwrap())
        .output()
        .ok()?;
    out.status.success().then_some(out.stdout)
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn rule_lines(rng: &mut Rng, negations: bool) -> String {
    let n = 1 + rng.below(3);
    let mut lines: Vec<&str> = Vec::new();
    while lines.len() < n {
        let rule = RULES[rng.below(RULES.len())];
        if negations || !rule.starts_with('!') {
            lines.push(rule);
        }
    }
    lines.join("\n") + "\n"
}

fn hidden(rel: &str) -> bool {
    rel.split('/').any(|c| c.starts_with('.'))
}

/// A layout under `repo` (already `git init`ed); returns a description for failures.
/// Also returns whether both a global gitignore and an `info/exclude` exist (then a
/// `.gitignore` `!` line can over-exclude at the root: documented).
fn build(rng: &mut Rng, repo: &Path) -> (String, Vec<String>, Vec<String>, bool) {
    let mut desc = String::new();
    let mut jj = Vec::new();
    let mut dirs = vec![String::new()];
    for d in DIRS {
        if rng.chance(70) {
            dirs.push((*d).to_string());
        }
    }
    for d in &dirs {
        for f in FILES {
            if rng.chance(35) {
                let rel = if d.is_empty() {
                    (*f).to_string()
                } else {
                    format!("{d}/{f}")
                };
                write(&repo.join(&rel), "x");
                desc += &format!("file {rel}\n");
            }
        }
        if rng.chance(55) {
            let text = rule_lines(rng, true);
            let rel = if d.is_empty() {
                ".gitignore".to_string()
            } else {
                format!("{d}/.gitignore")
            };
            write(&repo.join(&rel), &text);
            desc += &format!("{rel}: {text:?}\n");
        }
        if !d.is_empty() {
            fs::create_dir_all(repo.join(d)).unwrap();
            if rng.chance(25) {
                write(&repo.join(d).join(".jj"), "");
                jj.push(d.clone());
                desc += &format!("{d}/.jj (empty)\n");
            }
        }
    }
    // The global gitignore: `info/exclude` outranks it in git, so with a global file the
    // exclude carries no `!` line (a global rule that ignores what `info/exclude`
    // re-includes over-excludes at the root, documented).
    let global = rng.chance(35);
    let xdg = PathBuf::from(std::env::var("XDG_CONFIG_HOME").unwrap()).join("git/ignore");
    if global {
        let text = rule_lines(rng, true);
        write(&xdg, &text);
        desc += &format!("global ignore: {text:?}\n");
    } else {
        let _ = fs::remove_file(&xdg);
    }
    let mut both = false;
    if rng.chance(40) {
        both = global;
        let text = rule_lines(rng, !global);
        write(&repo.join(".git/info/exclude"), &text);
        desc += &format!("info/exclude: {text:?}\n");
    }
    (desc, dirs, jj, both)
}

fn expected(repo: &Path) -> BTreeSet<String> {
    let out = git(repo, &["ls-files", "-o", "--exclude-standard", "-z"]).expect("git ls-files");
    out.split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .filter(|rel| !hidden(rel))
        .collect()
}

fn walked(scope: &Path, walk: &Path) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for entry in narrowed_walker(scope, walk, 1, |_| true).build() {
        let entry = entry.unwrap();
        if entry.file_type().is_some_and(|t| t.is_file()) {
            let rel = entry.path().strip_prefix(scope).unwrap();
            out.insert(rel.to_string_lossy().into_owned());
        }
    }
    out
}

#[test]
fn the_walker_never_yields_a_file_git_ignores() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("git is not installed: differential test skipped");
        return;
    }
    // The walker reads the host user's global gitignore; git runs with none (see
    // `git`). Point the walker at an empty home too, so the comparison does not
    // depend on the host (capstone r8, CA-2). Safe: nothing else runs in this process.
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("HOME", home.path());
    std::env::set_var("XDG_CONFIG_HOME", home.path().join("xdg"));
    let layouts: usize = std::env::var("PORE_DIFF_LAYOUTS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(200);
    let mut unsafe_found = Vec::new();
    let mut over_excluded_at_root = Vec::new();
    let mut over_excluded_below = 0usize;
    for seed in 1..=layouts as u64 {
        let tmp = tempfile::tempdir().unwrap();
        let repo: PathBuf = fs::canonicalize(tmp.path()).unwrap();
        git(&repo, &["init", "-q"]).expect("git init");
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let (desc, dirs, jj, both) = build(&mut rng, &repo);
        let want = expected(&repo);
        for scope_dir in &dirs {
            // A `.jj` at or above a selected root below the repository makes that
            // directory the repository root (it is a real marker), which git does not
            // know: not comparable with git, so skip such roots.
            let marked = jj
                .iter()
                .any(|j| scope_dir == j || scope_dir.starts_with(&format!("{j}/")));
            if marked {
                continue;
            }
            let scope = if scope_dir.is_empty() {
                repo.clone()
            } else {
                repo.join(scope_dir)
            };
            for dir in &dirs {
                // The walk root is the scope or a directory inside it.
                let inside = scope_dir.is_empty()
                    || dir == scope_dir
                    || dir.starts_with(&format!("{scope_dir}/"));
                if !inside {
                    continue;
                }
                let walk = if dir.is_empty() {
                    repo.clone()
                } else {
                    repo.join(dir)
                };
                let prefix = if dir.is_empty() {
                    String::new()
                } else {
                    format!("{dir}/")
                };
                let got: BTreeSet<String> = walked(&scope, &walk)
                    .into_iter()
                    // `walked` is relative to `scope`; git's paths are relative to the repository.
                    .map(|p| {
                        if scope_dir.is_empty() {
                            p
                        } else {
                            format!("{scope_dir}/{p}")
                        }
                    })
                    .collect();
                let want_here: BTreeSet<&String> =
                    want.iter().filter(|p| p.starts_with(&prefix)).collect();
                for p in &got {
                    if !want_here.contains(p) {
                        unsafe_found.push(format!(
                            "seed {seed}, scope `{scope_dir}`, walk `{dir}`: yields {p}\n{desc}"
                        ));
                    }
                }
                let missing: Vec<&&String> =
                    want_here.iter().filter(|p| !got.contains(**p)).collect();
                if !missing.is_empty() {
                    if dir.is_empty() && !both {
                        over_excluded_at_root
                            .push(format!("seed {seed}: misses {missing:?}\n{desc}"));
                    } else {
                        over_excluded_below += 1;
                    }
                }
            }
        }
    }
    eprintln!("over-exclusion below the repository root in {over_excluded_below} walks (allowed)");
    assert!(
        unsafe_found.is_empty(),
        "{} unsafe divergences, first:\n{}",
        unsafe_found.len(),
        unsafe_found[0]
    );
    assert!(
        over_excluded_at_root.is_empty(),
        "{} over-exclusions at the repository root, first:\n{}",
        over_excluded_at_root.len(),
        over_excluded_at_root[0]
    );
}

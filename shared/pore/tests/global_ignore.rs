// Copyright 2026 Costas Kirgoussios
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Source-available software. It is NOT open source.
// Licensed under the PolyForm Noncommercial License 1.0.0 (LICENSE) together
// with the additional terms in LICENSE-ADDENDUM (evaluation grant,
// anti-circumvention). See both files at the repository root.

//! The user's global gitignore is applied (capstone r8, MG-1). One test in its own
//! binary (each test runs in its own process under `cargo nextest`, the repository gate): it points `HOME` and `XDG_CONFIG_HOME` at a temporary directory, which is
//! only safe before any other thread runs.

#![cfg(unix)]

use std::fs;
use std::path::Path;

use pore::visibility::walker;

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn walked(root: &Path) -> Vec<String> {
    let mut out: Vec<String> = walker(root, 1)
        .build()
        .flatten()
        .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
        .map(|e| {
            e.path()
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    out.sort();
    out
}

#[test]
fn the_global_gitignore_applies_and_a_repository_gitignore_outranks_it() {
    let tmp = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(tmp.path()).unwrap();
    let home = base.join("home");
    write(&home.join("xdg/git/ignore"), "*.log\n");
    std::env::set_var("HOME", &home);
    std::env::set_var("XDG_CONFIG_HOME", home.join("xdg"));
    std::env::remove_var("GIT_CONFIG_GLOBAL");

    let repo = base.join("repo");
    fs::create_dir_all(repo.join(".git/info")).unwrap();
    write(&repo.join("a.txt"), "a");
    write(&repo.join("b.log"), "b");
    write(&repo.join("sub/c.log"), "c");
    assert_eq!(walked(&repo), vec!["a.txt"]);

    // A repository `.gitignore` outranks the global file, as in git.
    write(&repo.join(".gitignore"), "!b.log\n");
    assert_eq!(walked(&repo), vec!["a.txt", "b.log"]);

    // A global `!` line does not bring back a file `info/exclude` ignores (git ranks
    // `info/exclude` above the global file).
    write(&home.join("xdg/git/ignore"), "!secret.txt\n!secrets/\n");
    write(&repo.join(".gitignore"), "");
    write(&repo.join(".git/info/exclude"), "secret.txt\nsecrets/\n");
    write(&repo.join("secret.txt"), "s");
    write(&repo.join("secrets/key.txt"), "k");
    assert_eq!(walked(&repo), vec!["a.txt", "b.log", "sub/c.log"]);

    // Known limitation (README): the converse over-excludes: a global rule that
    // ignores a file `info/exclude` re-includes (git yields it) wins here.
    write(&home.join("xdg/git/ignore"), "*.log\n");
    write(&repo.join(".git/info/exclude"), "!keep.log\n");
    write(&repo.join("keep.log"), "k");
    assert!(!walked(&repo).contains(&"keep.log".to_string()));

    // Capstone r9, MG-1: a global rule anchored at the repository root (`/x.txt`) does not
    // match `sub/x.txt` for a walk rooted at `sub`.
    write(&home.join("xdg/git/ignore"), "/x.txt\n");
    write(&repo.join(".git/info/exclude"), "");
    write(&repo.join("x.txt"), "x");
    write(&repo.join("sub/x.txt"), "x");
    assert!(!walked(&repo).contains(&"x.txt".to_string()));
    let mut below: Vec<String> =
        pore::visibility::narrowed_walker(&repo, &repo.join("sub"), 1, |_| true)
            .build()
            .flatten()
            .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
            .map(|e| {
                e.path()
                    .strip_prefix(repo.join("sub"))
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
    below.sort();
    assert!(below.contains(&"x.txt".to_string()), "{below:?}");
}

/// Capstone r9, CA-1: without a repository a global rule anchored at the selected root
/// means the same for a `dir` below it.
#[test]
fn without_a_repository_a_global_rule_is_anchored_at_the_selected_root() {
    let tmp = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(tmp.path()).unwrap();
    let home = base.join("home");
    write(&home.join("xdg/git/ignore"), "/sub/secret.txt\n");
    std::env::set_var("HOME", &home);
    std::env::set_var("XDG_CONFIG_HOME", home.join("xdg"));
    let ws = base.join("ws");
    write(&ws.join("sub/secret.txt"), "s");
    write(&ws.join("sub/ok.txt"), "o");
    let got: Vec<String> = pore::visibility::narrowed_walker(&ws, &ws.join("sub"), 1, |_| true)
        .build()
        .flatten()
        .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
        .map(|e| e.path().file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(got, vec!["ok.txt"]);
}

/// Capstone r10 test audit, MG-2: the root guard works through a symlinked root: a global
/// `!` line does not bring back a file `info/exclude` ignores.
#[test]
fn the_root_guard_works_through_a_symlinked_root() {
    let tmp = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(tmp.path()).unwrap();
    let home = base.join("home");
    write(&home.join("xdg/git/ignore"), "!secret.txt\n");
    std::env::set_var("HOME", &home);
    std::env::set_var("XDG_CONFIG_HOME", home.join("xdg"));
    let repo = base.join("repo");
    fs::create_dir_all(repo.join(".git/info")).unwrap();
    // Anchored: only a matcher rooted at the root as spelled matches `link/secret.txt`.
    write(&repo.join(".git/info/exclude"), "/secret.txt\n");
    write(&repo.join("secret.txt"), "s");
    write(&repo.join("ok.txt"), "o");
    std::os::unix::fs::symlink(&repo, base.join("link")).unwrap();
    assert_eq!(walked(&repo), vec!["ok.txt"]);
    assert_eq!(walked(&base.join("link")), vec!["ok.txt"]);
}

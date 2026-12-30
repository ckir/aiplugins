// Copyright 2026 Costas Kirgoussios
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Source-available software. It is NOT open source.
// Licensed under the PolyForm Noncommercial License 1.0.0 (LICENSE) together
// with the additional terms in LICENSE-ADDENDUM (evaluation grant,
// anti-circumvention). See both files at the repository root.

//! Walk rules, glob filter and root-chain visibility (spec 6.2).

use std::fs;
use std::path::{Path, PathBuf};

#[cfg(unix)]
use pore::visibility::has_vcs_marker_at_or_above;
use pore::visibility::{ensure_visible, narrowed_walker, walker, GlobFilter};
use pore::Code;
use tempfile::TempDir;

fn write(root: &Path, rel: &str, body: &str) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, body).unwrap();
}

fn mkdir(root: &Path, rel: &str) {
    fs::create_dir_all(root.join(rel)).unwrap();
}

/// Relative paths of every file the walker yields, sorted.
fn walked(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for entry in walker(root, 1).build() {
        let entry = entry.unwrap();
        if entry.file_type().is_some_and(|t| t.is_file()) {
            let rel = entry.path().strip_prefix(root).unwrap();
            out.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
    out.sort();
    out
}

fn globs(patterns: &[&str]) -> Vec<String> {
    patterns.iter().map(|s| s.to_string()).collect()
}

#[test]
fn glob_include_narrows_files() {
    let dir = TempDir::new().unwrap();
    let f = GlobFilter::new(dir.path(), &globs(&["*.rs"])).unwrap();
    assert!(f.passes(&dir.path().join("a.rs"), false));
    assert!(!f.passes(&dir.path().join("a.txt"), false));
    assert!(f.passes(&dir.path().join("src"), true));
}

#[test]
fn glob_exclude_only_passes_everything_else() {
    // Upstream's `.is_whitelist()` drops this case to zero files (spec 6.2);
    // the filter must pass everything that is not excluded.
    let dir = TempDir::new().unwrap();
    let f = GlobFilter::new(dir.path(), &globs(&["!*.log"])).unwrap();
    assert!(f.passes(&dir.path().join("a.rs"), false));
    assert!(!f.passes(&dir.path().join("a.log"), false));
}

#[test]
fn glob_exclude_prunes_a_directory() {
    let dir = TempDir::new().unwrap();
    write(dir.path(), "vendor/x.txt", "x");
    write(dir.path(), "src/y.txt", "y");
    let f = GlobFilter::new(dir.path(), &globs(&["!vendor/"])).unwrap();
    assert!(!f.passes(&dir.path().join("vendor"), true));
    let mut seen = Vec::new();
    let walk = narrowed_walker(dir.path(), dir.path(), 1, move |e| {
        f.passes(e.path(), e.file_type().is_some_and(|t| t.is_dir()))
    })
    .build();
    for entry in walk {
        let entry = entry.unwrap();
        if entry.file_type().is_some_and(|t| t.is_file()) {
            seen.push(
                entry
                    .path()
                    .strip_prefix(dir.path())
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
            );
        }
    }
    assert_eq!(
        seen,
        vec![PathBuf::from("src").join("y.txt").to_string_lossy()]
    );
}

#[test]
fn glob_dot_env_does_not_reinclude_a_hidden_file() {
    let dir = TempDir::new().unwrap();
    write(dir.path(), ".env", "SECRET=1");
    write(dir.path(), ".hidden/inner.txt", "h");
    write(dir.path(), "ok.txt", "ok");
    let f = GlobFilter::new(dir.path(), &globs(&[".env"])).unwrap();
    let mut seen = Vec::new();
    let walk = narrowed_walker(dir.path(), dir.path(), 1, move |e| {
        f.passes(e.path(), e.file_type().is_some_and(|t| t.is_dir()))
    })
    .build();
    for entry in walk {
        let entry = entry.unwrap();
        if entry.file_type().is_some_and(|t| t.is_file()) {
            seen.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    assert!(seen.is_empty(), "the glob filter can only narrow: {seen:?}");
}

#[test]
fn invalid_glob_is_bad_argument_naming_it() {
    let dir = TempDir::new().unwrap();
    let err = GlobFilter::new(dir.path(), &globs(&["[unclosed"])).unwrap_err();
    assert_eq!(err.code, Code::BadArgument);
    assert!(err.message.contains("[unclosed"), "{}", err.message);
}

#[cfg(unix)]
#[test]
fn walker_skips_hidden_gitignored_and_symlinked() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    mkdir(root, ".git");
    write(root, ".gitignore", "ignored.txt\n");
    write(root, "ignored.txt", "i");
    write(root, ".hidden.txt", "h");
    write(root, "real.txt", "r");
    write(root, "target/real_in_dir.txt", "d");
    std::os::unix::fs::symlink(root.join("real.txt"), root.join("link.txt")).unwrap();
    std::os::unix::fs::symlink(root.join("target"), root.join("linkdir")).unwrap();
    assert_eq!(walked(root), vec!["real.txt", "target/real_in_dir.txt"]);
}

#[test]
fn gitignore_is_honoured_without_a_git_dir() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    write(root, ".gitignore", "skip.txt\n");
    write(root, "skip.txt", "s");
    write(root, "keep.txt", "k");
    assert_eq!(walked(root), vec!["keep.txt"]);
}

#[test]
fn repo_under_a_catch_all_parent_gitignore_still_yields_files() {
    let dir = TempDir::new().unwrap();
    let h = dir.path().join("H");
    write(&h, ".gitignore", "*\n");
    mkdir(&h, "repo/.git");
    write(&h, "repo/a.txt", "a");
    assert_eq!(walked(&h.join("repo")), vec!["a.txt"]);
}

#[test]
fn repo_whose_git_is_a_file_still_yields_files() {
    let dir = TempDir::new().unwrap();
    let h = dir.path().join("H");
    write(&h, ".gitignore", "*\n");
    write(&h, "repo/.git", "gitdir: ../x\n");
    write(&h, "repo/a.txt", "a");
    assert_eq!(walked(&h.join("repo")), vec!["a.txt"]);
}

#[test]
fn jj_repo_under_a_catch_all_parent_gitignore_still_yields_files() {
    let dir = TempDir::new().unwrap();
    let h = dir.path().join("H");
    write(&h, ".gitignore", "*\n");
    mkdir(&h, "repo/.jj");
    write(&h, "repo/a.txt", "a");
    assert_eq!(walked(&h.join("repo")), vec!["a.txt"]);
}

#[test]
fn subdirectory_of_a_repo_honours_the_repo_gitignore() {
    let dir = TempDir::new().unwrap();
    let r = dir.path().join("R");
    mkdir(&r, ".git");
    write(&r, ".gitignore", "skip.txt\n");
    write(&r, "sub/skip.txt", "s");
    write(&r, "sub/keep.txt", "k");
    assert_eq!(walked(&r.join("sub")), vec!["keep.txt"]);
}

#[test]
fn plain_parent_gitignore_is_honoured_without_any_git() {
    let dir = TempDir::new().unwrap();
    let p = dir.path().join("P");
    write(&p, ".gitignore", "skip.txt\n");
    write(&p, "sub/skip.txt", "s");
    write(&p, "sub/keep.txt", "k");
    assert_eq!(walked(&p.join("sub")), vec!["keep.txt"]);
}

#[test]
fn non_git_root_over_excludes_inside_a_nested_repo_known_limitation() {
    // KNOWN LIMITATION of decision 9: with no VCS marker at or above the walk
    // root, `require_git(false)` makes the root's `.gitignore` apply to a
    // nested repo too, so `N/.gitignore` (`keep.txt`) hides `keep.txt` there
    // and the nested `.gitignore` (`skip.txt`) hides `skip.txt`: nothing is
    // yielded. Over-excluding is the safe direction; this pins it.
    let dir = TempDir::new().unwrap();
    let n = dir.path().join("N");
    write(&n, ".gitignore", "keep.txt\n");
    mkdir(&n, "inner/.git");
    write(&n, "inner/.gitignore", "skip.txt\n");
    write(&n, "inner/skip.txt", "s");
    write(&n, "inner/keep.txt", "k");
    assert_eq!(walked(&n), Vec::<String>::new());
}

#[test]
fn ensure_visible_accepts_a_normal_subdirectory() {
    let dir = TempDir::new().unwrap();
    mkdir(dir.path(), "src/deep");
    ensure_visible(dir.path(), &dir.path().join("src")).unwrap();
    ensure_visible(dir.path(), &dir.path().join("src/deep")).unwrap();
}

#[test]
fn ensure_visible_refuses_a_hidden_directory() {
    let dir = TempDir::new().unwrap();
    mkdir(dir.path(), ".secret");
    let err = ensure_visible(dir.path(), &dir.path().join(".secret")).unwrap_err();
    assert_eq!(err.code, Code::BadArgument);
    assert!(err.message.contains("hidden or ignored"), "{}", err.message);
}

#[test]
fn ensure_visible_refuses_a_gitignored_directory() {
    let dir = TempDir::new().unwrap();
    write(dir.path(), ".gitignore", "secrets/\n");
    mkdir(dir.path(), "secrets");
    let err = ensure_visible(dir.path(), &dir.path().join("secrets")).unwrap_err();
    assert_eq!(err.code, Code::BadArgument);
}

#[test]
fn ensure_visible_refuses_a_path_below_a_hidden_directory() {
    let dir = TempDir::new().unwrap();
    mkdir(dir.path(), ".secret/inner");
    let err = ensure_visible(dir.path(), &dir.path().join(".secret/inner")).unwrap_err();
    assert_eq!(err.code, Code::BadArgument);
}

#[test]
fn ensure_visible_accepts_the_root() {
    let dir = TempDir::new().unwrap();
    ensure_visible(dir.path(), dir.path()).unwrap();
}

#[cfg(unix)]
#[test]
fn symlinked_root_uses_the_canonical_ancestors_for_the_marker() {
    // `ignore` walks the canonical parents (ignore-0.4.34 src/dir.rs:213), so
    // `G/.git` is not an ancestor of the real directory behind `G/link`.
    let dir = TempDir::new().unwrap();
    let g = dir.path().join("G");
    mkdir(&g, ".git");
    let real = dir.path().join("real");
    write(&real, ".gitignore", "skip.txt\n");
    write(&real, "skip.txt", "s");
    write(&real, "keep.txt", "k");
    let link = g.join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert!(!has_vcs_marker_at_or_above(&link));
    assert_eq!(walked(&link), vec!["keep.txt"]);
}

// Unix only: the relative path climbs from the cwd to `/` and back down, which cannot
// be written on Windows when the cwd and the temporary directory are on different
// drives (the CI runner's are: `D:` and `C:`).
#[cfg(unix)]
#[test]
fn relative_root_does_not_stat_the_cwd_as_an_ancestor() {
    // A relative root such as `../X` has the lexical ancestor `""`, which
    // would stat `./.git` in the process cwd, and `..`, `../..` and so on,
    // which are the cwd's ancestors rather than the root's. The answer must
    // equal the answer for the canonical form. The cwd is not changed: the
    // relative path is built from the cwd up to `/` and back down to the
    // tempdir. (When the cwd is not inside a repository the two answers agree
    // trivially; in a checkout the lexical ancestors include the repository.)
    let dir = TempDir::new().unwrap();
    let x = dir.path().join("X");
    mkdir(&x, "sub");
    let canonical = fs::canonicalize(&x).unwrap();
    let cwd = std::env::current_dir().unwrap();
    let mut rel = PathBuf::new();
    for _ in cwd.components().skip(1) {
        rel.push("..");
    }
    for c in canonical.components().skip(1) {
        rel.push(c);
    }
    assert_eq!(fs::canonicalize(&rel).unwrap(), canonical);
    assert_eq!(
        has_vcs_marker_at_or_above(&rel),
        has_vcs_marker_at_or_above(&canonical)
    );
}

/// Capstone r5, BS-1: an ignore file in the tree can whitelist a hidden or an
/// ignored file (`!.env`, `!secret.txt`), and `ignore` then yields it. The
/// walker must not.
#[test]
fn whitelist_lines_do_not_reinclude_hidden_or_ignored_files() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    write(root, "ok.txt", "x");
    write(root, ".env", "SECRET=1");
    write(root, "secret.txt", "s");
    write(root, "sub/.hidden/key.txt", "k");
    write(root, ".gitignore", "secret.txt\n!.env\n!.hidden/\n");
    write(root, ".ignore", "!secret.txt\n!.env\n");
    assert_eq!(walked(root), vec!["ok.txt"]);
}

/// `.ignore` is not read at all: it neither whitelists nor excludes (capstone r5,
/// BS-1, owner ruling).
#[test]
fn ignore_files_are_not_read() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    write(root, "ok.txt", "x");
    write(root, "excluded-by-dot-ignore.txt", "y");
    write(root, ".ignore", "excluded-by-dot-ignore.txt\n");
    assert_eq!(walked(root), vec!["excluded-by-dot-ignore.txt", "ok.txt"]);
}

#[test]
fn ensure_visible_refuses_a_hidden_file_that_an_ignore_file_whitelists() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    write(&root, ".env", "SECRET=1");
    write(&root, ".gitignore", "!.env\n");
    let err = ensure_visible(&root, &root.join(".env")).unwrap_err();
    assert_eq!(err.code, Code::BadArgument);
}

/// Capstone r5, nested markers: an empty `.jj` or `.git` file below the root must
/// not end the scope of the parent ignore rules (`ignore` would stop them there
/// with `require_git(true)`).
#[test]
fn a_nested_marker_does_not_end_the_parent_ignore_scope() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    mkdir(&root, ".git/info");
    write(&root, ".git/info/exclude", "local_ex.txt\n");
    write(&root, ".gitignore", "secret.txt\n*.key\n");
    write(&root, "ok.txt", "x");
    write(&root, "sub/ok.txt", "x");
    for rel in ["sub/secret.txt", "sub/a.key", "sub/local_ex.txt"] {
        write(&root, rel, "s");
    }
    write(&root, "sub/.jj", "");
    write(&root, "sub2/ok2.txt", "x");
    write(&root, "sub2/secret.txt", "s");
    write(&root, "sub2/.git", "");
    assert_eq!(walked(&root), vec!["ok.txt", "sub/ok.txt", "sub2/ok2.txt"]);
    assert!(ensure_visible(&root, &root.join("sub/ok.txt")).is_ok());
    assert!(ensure_visible(&root, &root.join("sub/secret.txt")).is_err());
}

/// The same, with the walk rooted below the repository root: the ancestors'
/// `.gitignore` files and the repository's `info/exclude` apply, a catch-all rule
/// above the repository does not.
#[test]
fn a_walk_below_the_repository_root_applies_the_ancestor_rules() {
    let tmp = TempDir::new().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    write(&base, ".gitignore", "*\n");
    let repo = base.join("repo");
    mkdir(&repo, ".git/info");
    write(&repo, ".git/info/exclude", "ex.txt\n");
    write(&repo, ".gitignore", "skip.txt\n");
    write(&repo, "src/.gitignore", "inner.txt\n");
    for rel in [
        "src/keep.txt",
        "src/skip.txt",
        "src/ex.txt",
        "src/inner.txt",
        "src/nested/keep2.txt",
        "src/nested/skip.txt",
        "src/nested/.jj",
    ] {
        write(&repo, rel, "x");
    }
    assert_eq!(
        walked(&repo.join("src")),
        vec!["keep.txt", "nested/keep2.txt"]
    );
}

/// A symlinked walk root is still confined to the real repository's rules.
#[cfg(unix)]
#[test]
fn a_symlinked_walk_root_uses_the_rules_of_the_real_repository() {
    let tmp = TempDir::new().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let repo = base.join("repo");
    mkdir(&repo, ".git");
    write(&repo, ".gitignore", "skip.txt\n");
    write(&repo, "src/keep.txt", "x");
    write(&repo, "src/skip.txt", "x");
    std::os::unix::fs::symlink(repo.join("src"), base.join("link")).unwrap();
    assert_eq!(walked(&base.join("link")), vec!["keep.txt"]);
}

/// A worktree-style `.git` file: `info/exclude` comes from the common directory.
#[test]
fn a_git_file_with_a_commondir_supplies_info_exclude_below_the_root() {
    let tmp = TempDir::new().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let common = base.join("main.git");
    mkdir(&common, "info");
    write(&common, "info/exclude", "ex.txt\n");
    let gitdir = common.join("worktrees/wt");
    mkdir(&gitdir, "");
    write(&gitdir, "commondir", "../..\n");
    let repo = base.join("wt");
    write(
        &repo,
        ".git",
        &format!("gitdir: {}\n", gitdir.to_string_lossy()),
    );
    write(&repo, "src/keep.txt", "x");
    write(&repo, "src/ex.txt", "x");
    assert_eq!(walked(&repo.join("src")), vec!["keep.txt"]);
}

/// Capstone r6, BS-1: git does not let a deeper `!` line re-include a file inside a
/// directory that a shallower rule ignores (`a/` in the repository's `.gitignore`).
/// Walking from `repo/a/sub` must not yield it.
#[test]
fn a_whitelist_below_an_ignored_ancestor_directory_does_not_reinclude() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().canonicalize().unwrap();
    mkdir(&repo, ".git");
    write(&repo, ".gitignore", "a/\n");
    write(&repo, "a/.gitignore", "!secret.txt\n");
    write(&repo, "a/sub/secret.txt", "s");
    assert!(walked(&repo).is_empty());
    assert!(walked(&repo.join("a/sub")).is_empty());
    assert!(walked(&repo.join("a")).is_empty());
}

/// A `!` line of a deeper ancestor still undoes a shallower FILE rule when no
/// directory above the file is ignored, as in git.
#[test]
fn a_deeper_ancestor_whitelist_undoes_a_shallower_file_rule() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().canonicalize().unwrap();
    mkdir(&repo, ".git");
    write(&repo, ".gitignore", "secret.txt\n");
    write(&repo, "a/.gitignore", "!secret.txt\n");
    write(&repo, "a/b/secret.txt", "s");
    write(&repo, "a/b/other.txt", "o");
    assert_eq!(walked(&repo.join("a/b")), vec!["other.txt", "secret.txt"]);
}

/// A directory rule of the repository's `.gitignore` that names the walk root.
#[test]
fn a_walk_root_that_a_shallower_rule_ignores_yields_nothing() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().canonicalize().unwrap();
    mkdir(&repo, ".git");
    write(&repo, ".gitignore", "src/\n");
    write(&repo, "src/x.txt", "x");
    assert!(walked(&repo.join("src")).is_empty());
}

/// A relative `gitdir:` is taken relative to the repository root.
#[test]
fn a_relative_gitdir_supplies_info_exclude_below_the_root() {
    let tmp = TempDir::new().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let repo = base.join("wt");
    write(&repo, ".git", "gitdir: real.git\n");
    mkdir(&repo, "real.git/info");
    write(&repo, "real.git/commondir", ".\n");
    write(&repo, "real.git/info/exclude", "ex.txt\n");
    write(&repo, "src/keep.txt", "x");
    write(&repo, "src/ex.txt", "x");
    assert_eq!(walked(&repo.join("src")), vec!["keep.txt"]);
}

/// Relative paths of every file a walk rooted at `walk` yields, with the repository
/// found from `scope` (the selected root).
fn walked_in(scope: &Path, walk: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for entry in narrowed_walker(scope, walk, 1, |_| true).build() {
        let entry = entry.unwrap();
        if entry.file_type().is_some_and(|t| t.is_file()) {
            let rel = entry.path().strip_prefix(walk).unwrap();
            out.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
    out.sort();
    out
}

/// Capstone r7, CA-1: an empty `.jj` planted at the selected `dir` must not become
/// the repository root and drop the real repository's rules.
#[test]
fn a_marker_planted_at_the_selected_dir_does_not_drop_the_repository_rules() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().canonicalize().unwrap();
    mkdir(&repo, ".git/info");
    write(&repo, ".git/info/exclude", "local.txt\n");
    write(&repo, ".gitignore", "secret.txt\n");
    write(&repo, "nested/.jj", "");
    write(&repo, "nested/sub/secret.txt", "s");
    write(&repo, "nested/sub/local.txt", "l");
    write(&repo, "nested/sub/ok.txt", "o");
    for dir in ["nested", "nested/sub"] {
        let walk = repo.join(dir);
        let want = if dir == "nested" {
            vec!["sub/ok.txt"]
        } else {
            vec!["ok.txt"]
        };
        assert_eq!(walked_in(&repo, &walk), want, "{dir}");
    }
}

/// Capstone r7, BS-1: a planted `sub/.git/info/exclude` with a `!` line must not
/// undo the repository's own `info/exclude`.
#[test]
fn a_nested_info_exclude_does_not_undo_the_repository_one() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().canonicalize().unwrap();
    mkdir(&repo, ".git/info");
    write(&repo, ".git/info/exclude", "secret.txt\n");
    mkdir(&repo, "sub/.git/info");
    write(&repo, "sub/.git/info/exclude", "!secret.txt\n");
    write(&repo, "sub/secret.txt", "s");
    write(&repo, "sub/keep.txt", "k");
    assert_eq!(walked(&repo), vec!["sub/keep.txt"]);
}

/// Capstone r7, BS-2: a relative `gitdir:` is relative to the repository root, also
/// when the walk root is the repository root.
#[test]
fn a_relative_gitdir_supplies_info_exclude_at_the_repository_root() {
    let tmp = TempDir::new().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let repo = base.join("wt");
    write(&repo, ".git", "gitdir: ../real.git\n");
    mkdir(&base, "real.git/info");
    write(&base, "real.git/commondir", ".\n");
    write(&base, "real.git/info/exclude", "ex.txt\n");
    write(&repo, "ex.txt", "x");
    write(&repo, "keep.txt", "k");
    assert_eq!(walked(&repo), vec!["keep.txt"]);
}

/// Capstone r7, BS-3: a `.git` file without `commondir` (a submodule, a
/// `--separate-git-dir` repository) keeps `info/exclude` in the git directory.
#[test]
fn a_git_file_without_commondir_supplies_info_exclude() {
    let tmp = TempDir::new().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let repo = base.join("repo");
    write(&repo, ".git", "gitdir: ../sep.git\n");
    mkdir(&base, "sep.git/info");
    write(&base, "sep.git/info/exclude", "ex.txt\n");
    write(&repo, "ex.txt", "x");
    write(&repo, "src/ex.txt", "x");
    write(&repo, "src/keep.txt", "k");
    assert_eq!(walked(&repo), vec!["src/keep.txt"]);
    assert_eq!(walked(&repo.join("src")), vec!["keep.txt"]);
}

/// Capstone r7, MG-1: a directory-only rule of an ancestor must prune a directory
/// BELOW the walk root, and `.gitignore` outranks `info/exclude`.
#[test]
fn ancestor_directory_rules_prune_below_the_walk_root_and_gitignore_outranks_exclude() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().canonicalize().unwrap();
    mkdir(&repo, ".git/info");
    write(&repo, ".git/info/exclude", "ex.txt\nboth.txt\n");
    write(&repo, ".gitignore", "secrets/\n!both.txt\n");
    write(&repo, "src/ok.txt", "o");
    write(&repo, "src/secrets/key.txt", "k");
    write(&repo, "src/ex.txt", "x");
    write(&repo, "src/both.txt", "b");
    assert_eq!(walked(&repo.join("src")), vec!["both.txt", "ok.txt"]);
}

/// Capstone r8, BS-2: an anchored `info/exclude` rule applies through a symlinked root.
#[cfg(unix)]
#[test]
fn info_exclude_applies_through_a_symlinked_root() {
    let tmp = TempDir::new().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let repo = base.join("repo");
    mkdir(&repo, ".git/info");
    write(&repo, ".git/info/exclude", "/secret.txt\nsub/local.txt\n");
    write(&repo, "secret.txt", "s");
    write(&repo, "sub/local.txt", "l");
    write(&repo, "ok.txt", "o");
    std::os::unix::fs::symlink(&repo, base.join("link")).unwrap();
    assert_eq!(walked(&base.join("link")), vec!["ok.txt"]);
}

/// Capstone r8, CA-1: a FIFO planted as `commondir` must not block the walk.
#[cfg(unix)]
#[test]
fn a_fifo_commondir_does_not_block_the_walk() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().canonicalize().unwrap().join("repo");
    write(&repo, ".git", "gitdir: gd\n");
    mkdir(&repo, "gd");
    let fifo = repo.join("gd/commondir");
    let status = std::process::Command::new("mkfifo").arg(&fifo).status();
    if !status.is_ok_and(|s| s.success()) {
        return; // no mkfifo on this host
    }
    write(&repo, "ok.txt", "o");
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(walked(&repo));
    });
    let got = rx
        .recv_timeout(std::time::Duration::from_secs(20))
        .expect("the walk blocked on a FIFO commondir");
    assert!(got.contains(&"ok.txt".to_string()), "{got:?}");
}

/// A FIFO at `path`; `false` when `mkfifo` is not available.
#[cfg(unix)]
fn mkfifo(path: &Path) -> bool {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::process::Command::new("mkfifo")
        .arg(path)
        .status()
        .is_ok_and(|s| s.success())
}

/// `walked` on a thread: a walk that blocks on a FIFO fails the test instead of hanging.
#[cfg(unix)]
fn walked_or_hang(root: PathBuf) -> Vec<String> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(walked(&root));
    });
    rx.recv_timeout(std::time::Duration::from_secs(20))
        .expect("the walk blocked on a FIFO")
}

/// Capstone r10 test audit, MG-1: a FIFO planted as `.git` must not block the walk.
#[cfg(unix)]
#[test]
fn a_fifo_dot_git_does_not_block_the_walk() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().canonicalize().unwrap().join("repo");
    if !mkfifo(&repo.join(".git")) {
        return;
    }
    write(&repo, "ok.txt", "o");
    assert_eq!(walked_or_hang(repo), vec!["ok.txt"]);
}

/// Capstone r10 test audit, BS-1: a FIFO as `info/exclude` must not block the walk, at the
/// repository root or below it. (A FIFO `.gitignore` in an ancestor or in the walk blocks
/// the `ignore` crate itself, which opens the `.gitignore` of every ancestor of the walk
/// root: the documented FIFO limitation, README.)
#[cfg(unix)]
#[test]
fn a_fifo_info_exclude_does_not_block_the_walk() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().canonicalize().unwrap().join("repo");
    if !mkfifo(&repo.join(".git/info/exclude")) {
        return;
    }
    write(&repo, "ok.txt", "o");
    write(&repo, "sub/ok.txt", "o");
    assert_eq!(walked_or_hang(repo.clone()), vec!["ok.txt", "sub/ok.txt"]);
    assert_eq!(walked_or_hang(repo.join("sub")), vec!["ok.txt"]);
}

/// Capstone r10 test audit, MG-4: the walk root itself is never hidden, whatever its name
/// (a checkout in `.worktree`, a selected `dir` of `.config`). Defense in depth: the
/// `entry.depth() > 0` guard in `is_hidden_entry` is not alone, because the `ignore`
/// crate does not apply the entry filter to the root, so a mutant that drops the guard
/// stays green; this pins the behaviour for the day either layer changes.
#[test]
fn a_walk_root_with_a_hidden_name_is_walked() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().canonicalize().unwrap().join(".worktree");
    write(&root, "ok.txt", "o");
    write(&root, ".hidden.txt", "h");
    assert_eq!(walked(&root), vec!["ok.txt"]);
}

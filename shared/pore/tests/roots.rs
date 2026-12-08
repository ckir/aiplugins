// Copyright 2026 Costas Kirgoussios
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Source-available software. It is NOT open source.
// Licensed under the PolyForm Noncommercial License 1.0.0 (LICENSE) together
// with the additional terms in LICENSE-ADDENDUM (evaluation grant,
// anti-circumvention). See both files at the repository root.

//! Roots precedence and `dir` selection (spec 6.1).

use std::fs;
use std::path::{Path, PathBuf};

use pore::roots::{effective_roots, select, Host, RootsInput};
use pore::Code;
use tempfile::TempDir;

fn canon(p: &Path) -> PathBuf {
    fs::canonicalize(p).unwrap()
}

fn input(pore_dir: Option<&str>, client: &[&Path], cwd: Option<&Path>) -> RootsInput {
    RootsInput {
        pore_dir: pore_dir.map(str::to_string),
        client_roots: client.iter().map(|p| p.to_path_buf()).collect(),
        cwd: cwd.map(Path::to_path_buf),
    }
}

#[test]
fn pore_dir_wins_over_client_roots() {
    let over = TempDir::new().unwrap();
    let client = TempDir::new().unwrap();
    let i = input(over.path().to_str(), &[client.path()], None);
    let roots = effective_roots(Host::Claude, &i).unwrap();
    assert_eq!(roots, vec![canon(over.path())]);
}

#[test]
fn blank_pore_dir_is_ignored() {
    let client = TempDir::new().unwrap();
    let i = input(Some("   "), &[client.path()], None);
    let roots = effective_roots(Host::Claude, &i).unwrap();
    assert_eq!(roots, vec![canon(client.path())]);
}

#[test]
fn relative_pore_dir_is_bad_argument_naming_the_variable() {
    let i = input(Some("relative/dir"), &[], None);
    let e = effective_roots(Host::Claude, &i).unwrap_err();
    assert_eq!(e.code, Code::BadArgument);
    assert!(e.message.contains("PORE_DIR"), "{}", e.message);
}

#[test]
fn missing_pore_dir_is_bad_argument_not_a_fallback() {
    let tmp = TempDir::new().unwrap();
    let client = TempDir::new().unwrap();
    let missing = tmp.path().join("does-not-exist");
    let i = input(missing.to_str(), &[client.path()], Some(client.path()));
    let e = effective_roots(Host::Claude, &i).unwrap_err();
    assert_eq!(e.code, Code::BadArgument);
    assert!(e.message.contains("PORE_DIR"), "{}", e.message);
}

#[test]
fn client_roots_win_over_cwd() {
    let client = TempDir::new().unwrap();
    let cwd = TempDir::new().unwrap();
    let i = input(None, &[client.path()], Some(cwd.path()));
    let roots = effective_roots(Host::Claude, &i).unwrap();
    assert_eq!(roots, vec![canon(client.path())]);
}

#[test]
fn cwd_is_the_fallback_on_claude_qwen_opencode() {
    let cwd = TempDir::new().unwrap();
    for host in [Host::Claude, Host::Qwen, Host::Opencode] {
        let i = input(None, &[], Some(cwd.path()));
        let roots = effective_roots(host, &i).unwrap();
        assert_eq!(roots, vec![canon(cwd.path())], "{host:?}");
    }
}

#[test]
fn agy_without_roots_is_no_workspace_naming_pore_dir() {
    let cwd = TempDir::new().unwrap();
    let i = input(None, &[], Some(cwd.path()));
    let e = effective_roots(Host::Agy, &i).unwrap_err();
    assert_eq!(e.code, Code::NoWorkspace);
    assert!(e.message.contains("PORE_DIR"), "{}", e.message);
}

#[test]
fn dir_none_selects_first_root() {
    let a = TempDir::new().unwrap();
    let b = TempDir::new().unwrap();
    let roots = vec![canon(a.path()), canon(b.path())];
    let s = select(&roots, None).unwrap();
    assert_eq!(s.root, roots[0]);
    assert_eq!(s.dir, roots[0]);
}

#[test]
fn relative_dir_resolves_against_first_root_not_cwd() {
    let a = TempDir::new().unwrap();
    let b = TempDir::new().unwrap();
    fs::create_dir(a.path().join("sub")).unwrap();
    fs::create_dir(b.path().join("sub")).unwrap();
    let roots = vec![canon(a.path()), canon(b.path())];
    let s = select(&roots, Some("sub")).unwrap();
    assert_eq!(s.root, roots[0]);
    assert_eq!(s.dir, roots[0].join("sub"));
}

#[test]
fn absolute_dir_inside_second_root_selects_that_root() {
    let a = TempDir::new().unwrap();
    let b = TempDir::new().unwrap();
    fs::create_dir(b.path().join("pkg")).unwrap();
    let roots = vec![canon(a.path()), canon(b.path())];
    let want = roots[1].join("pkg");
    let s = select(&roots, want.to_str()).unwrap();
    assert_eq!(s.root, roots[1]);
    assert_eq!(s.dir, want);
}

#[test]
fn nested_roots_pick_the_deepest() {
    let outer = TempDir::new().unwrap();
    let inner = outer.path().join("inner");
    fs::create_dir_all(inner.join("src")).unwrap();
    let roots = vec![canon(outer.path()), canon(&inner)];
    let want = roots[1].join("src");
    let s = select(&roots, want.to_str()).unwrap();
    assert_eq!(s.root, roots[1]);
    assert_eq!(s.dir, want);
    // The order of the roots does not matter.
    let reversed = vec![roots[1].clone(), roots[0].clone()];
    let s = select(&reversed, want.to_str()).unwrap();
    assert_eq!(s.root, roots[1]);
}

#[test]
fn dir_outside_every_root_is_outside_roots() {
    let a = TempDir::new().unwrap();
    let other = TempDir::new().unwrap();
    let roots = vec![canon(a.path())];
    let e = select(&roots, other.path().to_str()).unwrap_err();
    assert_eq!(e.code, Code::OutsideRoots);
}

#[test]
fn dir_dotdot_escape_is_outside_roots() {
    let parent = TempDir::new().unwrap();
    let root = parent.path().join("root");
    fs::create_dir(&root).unwrap();
    fs::create_dir(parent.path().join("sibling")).unwrap();
    let roots = vec![canon(&root)];
    let e = select(&roots, Some("../sibling")).unwrap_err();
    assert_eq!(e.code, Code::OutsideRoots);
}

#[cfg(unix)]
#[test]
fn symlink_out_of_root_is_outside_roots() {
    let root = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    std::os::unix::fs::symlink(outside.path(), root.path().join("link")).unwrap();
    let roots = vec![canon(root.path())];
    let e = select(&roots, Some("link")).unwrap_err();
    assert_eq!(e.code, Code::OutsideRoots);
}

/// A link planted in the workspace must not tell whether its target exists:
/// both a link to an existing outside directory and a dangling one are outside
/// every root (capstone r1, B1).
#[cfg(unix)]
#[test]
fn dangling_and_outside_links_answer_alike() {
    let root = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    std::os::unix::fs::symlink(outside.path(), root.path().join("exists")).unwrap();
    std::os::unix::fs::symlink(
        outside.path().join("no-such-target"),
        root.path().join("dangling"),
    )
    .unwrap();
    let roots = vec![canon(root.path())];
    for dir in ["exists", "dangling", "dangling/sub"] {
        let e = select(&roots, Some(dir)).unwrap_err();
        assert_eq!(e.code, Code::OutsideRoots, "{dir}");
    }
}

#[test]
fn missing_dir_is_not_found() {
    let a = TempDir::new().unwrap();
    let roots = vec![canon(a.path())];
    let e = select(&roots, Some("no-such-dir")).unwrap_err();
    assert_eq!(e.code, Code::NotFound);
}

#[test]
fn missing_path_outside_roots_is_outside_roots() {
    let a = TempDir::new().unwrap();
    let other = TempDir::new().unwrap();
    let roots = vec![canon(a.path())];
    let missing = other.path().join("does-not-exist");
    let existing = select(&roots, other.path().to_str()).unwrap_err();
    let e = select(&roots, missing.to_str()).unwrap_err();
    assert_eq!(e.code, Code::OutsideRoots);
    assert_eq!(e.code, existing.code);
}

#[test]
fn missing_path_escaping_with_dotdot_is_outside_roots() {
    let parent = TempDir::new().unwrap();
    let root = parent.path().join("root");
    fs::create_dir(&root).unwrap();
    let roots = vec![canon(&root)];
    let dir = format!("{}/missing/../../no-such-name", roots[0].display());
    let e = select(&roots, Some(&dir)).unwrap_err();
    assert_eq!(e.code, Code::OutsideRoots);
}

#[test]
fn missing_path_inside_roots_is_not_found() {
    let a = TempDir::new().unwrap();
    let roots = vec![canon(a.path())];
    let abs = roots[0].join("missing").join("deeper");
    let e = select(&roots, abs.to_str()).unwrap_err();
    assert_eq!(e.code, Code::NotFound);
}

/// `..` is refused before the file system is touched, so the answer cannot say
/// whether a path outside the roots exists (capstone r2, B1:
/// `/etc/passwd/../../<root>` was Ok and `/etc/missing/../../<root>` NotFound).
#[test]
fn dotdot_is_refused_whatever_exists() {
    let parent = TempDir::new().unwrap();
    let root = parent.path().join("root");
    fs::create_dir(&root).unwrap();
    fs::write(parent.path().join("regular.txt"), "x").unwrap();
    fs::create_dir(root.join("sub")).unwrap();
    let roots = vec![canon(&root)];
    let base = canon(parent.path());
    let name = roots[0].file_name().unwrap().to_str().unwrap().to_string();
    // Built from text with the host's separator. Not `format!("{}/..")`: `base` is a `\\?\`
    // path on Windows, where `/` is not a separator. Not `join("..")` either: pushing `..`
    // onto a verbatim path pops the last component, so the text would hold no `..` at all.
    let sep = std::path::MAIN_SEPARATOR;
    let existing = format!("{}{sep}regular.txt{sep}..{sep}{name}", base.display());
    let missing = format!("{}{sep}no-such-file{sep}..{sep}{name}", base.display());
    let existing = existing.as_str();
    let missing = missing.as_str();
    let mut messages = Vec::new();
    for dir in [
        existing,
        missing,
        "../regular.txt/../root",
        "../no-such/../root",
        "sub/..",
        "missing/../also-missing",
        "sub/../sub",
    ] {
        let e = match select(&roots, Some(dir)) {
            Err(e) => e,
            Ok(selected) => panic!("`{dir}` was accepted as {selected:?}"),
        };
        assert_eq!(e.code, Code::OutsideRoots, "{dir}");
        messages.push(e.message.replace(dir, "<dir>"));
    }
    assert!(messages.windows(2).all(|w| w[0] == w[1]), "{messages:?}");
}

#[cfg(unix)]
#[test]
fn outside_roots_message_does_not_print_the_resolved_target() {
    let root = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    std::os::unix::fs::symlink(outside.path(), root.path().join("escape-link")).unwrap();
    let roots = vec![canon(root.path())];
    let e = select(&roots, Some("escape-link")).unwrap_err();
    assert_eq!(e.code, Code::OutsideRoots);
    assert!(e.message.contains("escape-link"), "{}", e.message);
    let target = canon(outside.path());
    assert!(
        !e.message.contains(target.to_str().unwrap()),
        "{}",
        e.message
    );
}

/// `C:foo` is drive-relative: it would resolve against the process directory of
/// drive C, not the first root (capstone r1, B2). Compile-checked on Linux; the
/// Windows run is the CI job.
#[cfg(windows)]
#[test]
fn drive_relative_dir_is_outside_roots() {
    let root = TempDir::new().unwrap();
    let roots = vec![canon(root.path())];
    for dir in ["C:foo", "Z:foo\\bar"] {
        let e = select(&roots, Some(dir)).unwrap_err();
        assert_eq!(e.code, Code::OutsideRoots, "{dir}");
    }
}

/// Capstone r3, BS-3: `\other` has a root and no drive, so joining it drops the
/// directories of the first root. Compile-checked on Linux; the Windows run is the
/// CI job.
#[cfg(windows)]
#[test]
fn root_relative_dir_is_refused() {
    let root = TempDir::new().unwrap();
    let roots = vec![canon(root.path())];
    for dir in ["\\other", "\\other\\sub"] {
        let e = select(&roots, Some(dir)).unwrap_err();
        assert_eq!(e.code, Code::OutsideRoots, "{dir}");
    }
}

/// A verbatim (`\\?\`) path does not treat `/` as a separator, so `std` parses
/// `\\?\C:\root\sub/..` as one odd component and `select`'s `..` refusal never sees a
/// `..`; `PathBuf::push` then folds the `..` lexically. This pins what that means for
/// the roots: such a `dir` can never leave them. A form that climbs out is
/// `outside_roots` whether or not anything exists, with the same message as every
/// other escape, and a form that stays inside resolves to the directory the text
/// names, without a lookup of the folded component. Windows only (a verbatim path
/// has no Unix form); compile-checked on Linux, the Windows run is the CI job.
#[cfg(windows)]
#[test]
fn verbatim_dir_with_forward_slash_dotdot_never_leaves_the_roots() {
    let root = TempDir::new().unwrap();
    fs::create_dir(root.path().join("sub")).unwrap();
    let roots = vec![canon(root.path())];
    let base = roots[0].display().to_string();
    assert!(
        base.starts_with(r"\\?\"),
        "canonical roots are verbatim: {base}"
    );

    // Inside: the folded `..` leaves the root itself, whether `sub` exists or not.
    for dir in [
        format!(r"{base}\sub/.."),
        format!(r"{base}\no-such-dir/.."),
        format!(r"{base}\sub/../sub/.."),
    ] {
        let selected = match select(&roots, Some(&dir)) {
            Ok(s) => s,
            Err(e) => panic!("`{dir}` was refused: {e}"),
        };
        assert_eq!(selected.root, roots[0], "{dir}");
        assert_eq!(selected.dir, roots[0], "{dir}");
    }

    // Outside: one `..` too many, onto something that exists (the temporary
    // directory holding the root) and onto something that does not.
    let mut messages = Vec::new();
    for dir in [
        format!(r"{base}\sub/../.."),
        format!(r"{base}\no-such-dir/../.."),
        format!(r"{base}\sub/../../no-such-sibling"),
        format!(r"{base}\sub/../../../../../.."),
    ] {
        let e = match select(&roots, Some(&dir)) {
            Err(e) => e,
            Ok(selected) => panic!("`{dir}` was accepted as {selected:?}"),
        };
        assert_eq!(e.code, Code::OutsideRoots, "{dir}");
        messages.push(e.message.replace(&dir, "<dir>"));
    }
    assert!(messages.windows(2).all(|w| w[0] == w[1]), "{messages:?}");
}

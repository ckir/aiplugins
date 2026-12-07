// Copyright 2026 Costas Kirgoussios
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Source-available software. It is NOT open source.
// Licensed under the PolyForm Noncommercial License 1.0.0 (LICENSE) together
// with the additional terms in LICENSE-ADDENDUM (evaluation grant,
// anti-circumvention). See both files at the repository root.

//! The beneath-root safe-open (spec 6.5): every file read goes through it.

use std::fs;
use std::path::{Path, PathBuf};

use pore::safe_open::{open_regular, passes, Refused};

/// A canonical temporary root with a sibling directory outside it.
struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    outside: PathBuf,
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(tmp.path()).unwrap();
    let root = base.join("root");
    let outside = base.join("outside");
    fs::create_dir_all(root.join("a")).unwrap();
    fs::create_dir_all(&outside).unwrap();
    Fixture {
        _tmp: tmp,
        root,
        outside,
    }
}

type Outcome = std::result::Result<u64, Refused>;

fn outcome(r: std::result::Result<pore::safe_open::SafeFile, Refused>) -> Outcome {
    r.map(|f| f.len)
}

#[test]
fn opens_a_regular_file_and_reports_its_size() {
    let fx = fixture();
    fs::write(fx.root.join("a/ok.txt"), "hello").unwrap();
    let got = open_regular(&fx.root, Path::new("a/ok.txt"), 1024).unwrap();
    assert_eq!(got.len, 5);
    let mut text = String::new();
    std::io::Read::read_to_string(&mut &got.file, &mut text).unwrap();
    assert_eq!(text, "hello");
}

#[test]
fn missing_file_is_missing() {
    let fx = fixture();
    assert_eq!(
        outcome(open_regular(&fx.root, Path::new("a/nope.txt"), 1024)),
        Err(Refused::Missing)
    );
    assert_eq!(
        outcome(open_regular(&fx.root, Path::new("nodir/nope.txt"), 1024)),
        Err(Refused::Missing)
    );
}

#[test]
fn refuses_dotdot_and_absolute_rel() {
    let fx = fixture();
    fs::write(fx.outside.join("secret.txt"), "s").unwrap();
    let mut cases = vec![
        "..".to_string(),
        "../outside/secret.txt".to_string(),
        "a/../../outside/secret.txt".to_string(),
        "a/../a/ok.txt".to_string(),
        fx.outside.join("secret.txt").to_string_lossy().into_owned(),
    ];
    if cfg!(windows) {
        cases.push(r"C:\Windows\win.ini".to_string());
        cases.push(r"\Windows\win.ini".to_string());
    } else {
        cases.push("/etc/passwd".to_string());
    }
    for rel in cases {
        assert_eq!(
            outcome(open_regular(&fx.root, Path::new(&rel), 1024)),
            Err(Refused::NotRegular),
            "rel {rel:?}"
        );
        assert!(!passes(&fx.root, Path::new(&rel), 1024), "rel {rel:?}");
    }
}

#[test]
fn refuses_empty_and_dot_rel() {
    let fx = fixture();
    for rel in ["", ".", "./a/ok.txt"] {
        assert_eq!(
            outcome(open_regular(&fx.root, Path::new(rel), 1024)),
            Err(Refused::NotRegular),
            "rel {rel:?}"
        );
    }
}

#[test]
fn refuses_a_file_over_the_size_cap() {
    let fx = fixture();
    fs::write(fx.root.join("big.txt"), vec![b'x'; 100]).unwrap();
    assert_eq!(
        outcome(open_regular(&fx.root, Path::new("big.txt"), 99)),
        Err(Refused::TooLarge(100))
    );
    assert_eq!(
        outcome(open_regular(&fx.root, Path::new("big.txt"), 100)),
        Ok(100)
    );
}

#[cfg(unix)]
mod unix {
    use super::*;
    use pore::safe_open::open_by_walk;
    use std::os::unix::fs::symlink;
    use std::process::Command;
    use std::sync::mpsc;
    use std::time::Duration;

    /// Create a FIFO with `mkfifo`; `false` (after saying so) when the tool is absent.
    fn make_fifo(path: &Path) -> bool {
        match Command::new("mkfifo").arg(path).status() {
            Ok(status) if status.success() => true,
            Ok(status) => panic!("mkfifo failed: {status}"),
            Err(err) => {
                eprintln!("skipping the FIFO case: mkfifo is not available ({err})");
                false
            }
        }
    }

    #[test]
    fn refuses_a_symlink_as_the_last_component() {
        let fx = fixture();
        fs::write(fx.outside.join("secret.txt"), "s").unwrap();
        symlink(fx.outside.join("secret.txt"), fx.root.join("link.txt")).unwrap();
        assert_eq!(
            outcome(open_regular(&fx.root, Path::new("link.txt"), 1024)),
            Err(Refused::Symlink)
        );
        // A symlink to a file inside the root is refused as well.
        fs::write(fx.root.join("real.txt"), "r").unwrap();
        symlink("real.txt", fx.root.join("inner.txt")).unwrap();
        assert_eq!(
            outcome(open_regular(&fx.root, Path::new("inner.txt"), 1024)),
            Err(Refused::Symlink)
        );
    }

    #[test]
    fn refuses_a_symlinked_parent_directory() {
        let fx = fixture();
        // `a` is swapped for a symlink to an outside directory holding the same name.
        fs::write(fx.root.join("a/ok.txt"), "inside").unwrap();
        fs::write(fx.outside.join("ok.txt"), "outside").unwrap();
        fs::remove_dir_all(fx.root.join("a")).unwrap();
        symlink(&fx.outside, fx.root.join("a")).unwrap();
        assert_eq!(
            outcome(open_regular(&fx.root, Path::new("a/ok.txt"), 1024)),
            Err(Refused::Symlink)
        );
    }

    #[test]
    fn unix_descriptors_are_cloexec() {
        let fx = fixture();
        fs::write(fx.root.join("a/ok.txt"), "hello").unwrap();
        let rel = Path::new("a/ok.txt");
        for (name, got) in [
            ("open_regular", open_regular(&fx.root, rel, 1024)),
            ("open_by_walk", open_by_walk(&fx.root, rel, 1024)),
        ] {
            let got = got.unwrap();
            let flags = rustix::io::fcntl_getfd(&got.file).unwrap();
            assert!(flags.contains(rustix::io::FdFlags::CLOEXEC), "{name}");
        }
    }

    #[test]
    fn refuses_a_fifo_without_blocking() {
        let fx = fixture();
        if !make_fifo(&fx.root.join("fifo")) {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let root = fx.root.clone();
        std::thread::spawn(move || {
            let result = outcome(open_regular(&root, Path::new("fifo"), 1024));
            let _ = tx.send(result);
        });
        let got = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("open_regular blocked on a FIFO");
        assert_eq!(got, Err(Refused::NotRegular));
    }

    /// The six cases of the brief, each with the answer both implementations owe.
    fn six_cases(fx: &Fixture) -> Vec<(&'static str, Outcome)> {
        let mut cases = Vec::new();

        fs::write(fx.root.join("a/ok.txt"), "hello").unwrap();
        cases.push(("a/ok.txt", Ok(5)));

        cases.push(("a/missing.txt", Err(Refused::Missing)));

        fs::write(fx.outside.join("secret.txt"), "s").unwrap();
        symlink(fx.outside.join("secret.txt"), fx.root.join("link.txt")).unwrap();
        cases.push(("link.txt", Err(Refused::Symlink)));

        fs::create_dir_all(fx.root.join("b")).unwrap();
        fs::remove_dir_all(fx.root.join("b")).unwrap();
        symlink(&fx.outside, fx.root.join("b")).unwrap();
        cases.push(("b/secret.txt", Err(Refused::Symlink)));

        if make_fifo(&fx.root.join("fifo")) {
            cases.push(("fifo", Err(Refused::NotRegular)));
        }

        fs::write(fx.root.join("big.txt"), vec![b'x'; 100]).unwrap();
        cases.push(("big.txt", Err(Refused::TooLarge(100))));

        cases
    }

    const CAP: u64 = 50;

    #[test]
    fn passes_matches_open_regular() {
        let fx = fixture();
        // The cap only bites on `big.txt`; `a/ok.txt` is 5 bytes.
        for (rel, expected) in six_cases(&fx) {
            let rel = Path::new(rel);
            assert_eq!(
                outcome(open_regular(&fx.root, rel, CAP)),
                expected,
                "{rel:?}"
            );
            assert_eq!(passes(&fx.root, rel, CAP), expected.is_ok(), "{rel:?}");
        }
    }

    #[test]
    fn component_walk_fallback_gives_the_same_answers() {
        let fx = fixture();
        for (rel, expected) in six_cases(&fx) {
            let rel = Path::new(rel);
            assert_eq!(
                outcome(open_by_walk(&fx.root, rel, CAP)),
                expected,
                "{rel:?}"
            );
            assert_eq!(
                outcome(open_by_walk(&fx.root, rel, CAP)),
                outcome(open_regular(&fx.root, rel, CAP)),
                "{rel:?}"
            );
        }
    }
}

#[cfg(windows)]
#[test]
fn windows_refuses_a_reparse_point() {
    let fx = fixture();
    fs::write(fx.outside.join("secret.txt"), "s").unwrap();
    let junction = fx.root.join("junc");
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&junction)
        .arg(&fx.outside)
        .status()
        .unwrap();
    assert!(status.success(), "mklink /J failed");
    assert_eq!(
        outcome(open_regular(&fx.root, Path::new("junc/secret.txt"), 1024)),
        Err(Refused::Symlink)
    );
}

#[cfg(windows)]
#[test]
fn windows_refuses_a_drive_relative_component() {
    let fx = fixture();
    for rel in ["a/C:foo", "C:foo/x.txt", "a/D:"] {
        assert_eq!(
            outcome(open_regular(&fx.root, Path::new(rel), 1024)),
            Err(Refused::NotRegular),
            "rel {rel:?}"
        );
    }
}

#[cfg(windows)]
#[test]
fn windows_refuses_an_alternate_data_stream() {
    let fx = fixture();
    fs::write(fx.root.join("a/ok.txt"), "hello").unwrap();
    for rel in ["a/ok.txt:stream", "a/ok.txt::$DATA"] {
        assert_eq!(
            outcome(open_regular(&fx.root, Path::new(rel), 1024)),
            Err(Refused::NotRegular),
            "rel {rel:?}"
        );
    }
}

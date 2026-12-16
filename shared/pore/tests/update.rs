// Copyright 2026 Costas Kirgoussios
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Source-available software. It is NOT open source.
// Licensed under the PolyForm Noncommercial License 1.0.0 (LICENSE) together
// with the additional terms in LICENSE-ADDENDUM (evaluation grant,
// anti-circumvention). See both files at the repository root.

//! `FileIndex::update`: replace, remove, caps, cancel (spec 6.2, 6.3, 6.5, 6.6, 7).

mod common;
use common::*;

use pore::common::METADATA_FILE;
use pore::file::{
    CancelStyle, FileIndex, FileIndexOptions, FileSearchOptions, UpdateControl, UpdateReport,
};
use pore::{Code, Limits};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};
use tempfile::TempDir;

/// A source tree under `<tmp>/src` and a dedicated cache directory `<tmp>/cache`.
struct Fixture {
    _tmp: TempDir,
    root: PathBuf,
    cache: PathBuf,
}

fn fixture(files: &[(&str, &str)]) -> Fixture {
    let tmp = TempDir::new().unwrap();
    let root = root_of(&tmp);
    create_test_files(&root, files);
    let cache = cache_of(&tmp);
    Fixture {
        _tmp: tmp,
        root,
        cache,
    }
}

impl Fixture {
    fn open_with(&self, opts: &FileIndexOptions, limits: &Limits) -> FileIndex {
        FileIndex::open(&self.root, &self.root, Some(&self.cache), opts, limits).unwrap()
    }

    fn open(&self) -> FileIndex {
        self.open_with(&FileIndexOptions::default(), &Limits::default())
    }
}

/// The paths (relative to the root, sorted) of the hits for `query`.
fn paths(index: &FileIndex, query: &str) -> Vec<String> {
    let opts = FileSearchOptions {
        limit: 100,
        filename_only: true,
        ..FileSearchOptions::default()
    };
    let mut found: Vec<String> = search_file_index(index, query, &opts)
        .into_iter()
        .map(|hit| hit.path)
        .collect();
    found.sort();
    found
}

fn set_mtime(path: &Path, when: SystemTime) {
    let file = fs::OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(when).unwrap();
}

fn later(secs: u64) -> SystemTime {
    SystemTime::now() + Duration::from_secs(secs)
}

fn update_with_control(index: &mut FileIndex, ctl: &UpdateControl) -> pore::Result<UpdateReport> {
    index.update(ctl)
}

/// Every regular file in `dir` (not recursive) with its bytes.
fn snapshot(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            (
                entry.file_name().to_string_lossy().into_owned(),
                fs::read(entry.path()).unwrap_or_default(),
            )
        })
        .collect()
}

fn mtime(path: &Path) -> SystemTime {
    fs::metadata(path).unwrap().modified().unwrap()
}

#[test]
fn create_and_update_index() {
    let (_tmp, mut index) = create_test_file_index(
        &[
            ("file1.txt", "hello world from pore"),
            ("file2.txt", "testing search engine"),
        ],
        &FileIndexOptions::default(),
    );
    let report = update_with(&mut index, false).unwrap();
    assert_eq!(report.indexed, 0, "nothing changed since the first update");
    assert_eq!(report.files_seen, 2);
    assert_eq!(paths(&index, "hello"), ["file1.txt"]);
    assert_eq!(paths(&index, "engine"), ["file2.txt"]);
}

#[test]
fn update_reindex_modified_files() {
    let (tmp, mut index) = create_test_file_index(
        &[("file.txt", "original content")],
        &FileIndexOptions::default(),
    );
    let file = root_of(&tmp).join("file.txt");
    fs::write(&file, "new content added").unwrap();
    set_mtime(&file, later(10));
    let report = update_with(&mut index, false).unwrap();
    assert_eq!(report.indexed, 1);
    assert_eq!(paths(&index, "new"), ["file.txt"]);
    assert!(paths(&index, "original").is_empty());
}

#[test]
fn update_rebuild_forces_full_reindex() {
    let (_tmp, mut index) = create_test_file_index(
        &[("file.txt", "searchable content")],
        &FileIndexOptions::default(),
    );
    let report = update_with(&mut index, true).unwrap();
    assert_eq!(report.indexed, 1, "rebuild indexes an unchanged file again");
    assert_eq!(paths(&index, "searchable"), ["file.txt"]);
}

#[test]
fn modified_file_does_not_appear_twice() {
    let fx = fixture(&[("a.txt", "needle first")]);
    let mut index = fx.open();
    update_index(&mut index);
    assert_eq!(paths(&index, "needle"), ["a.txt"]);

    let file = fx.root.join("a.txt");
    fs::write(&file, "needle second").unwrap();
    set_mtime(&file, later(10));
    update_index(&mut index);
    assert_eq!(paths(&index, "needle"), ["a.txt"], "one hit, not two");
    assert_eq!(paths(&index, "second"), ["a.txt"]);
    assert!(paths(&index, "first").is_empty());
}

#[test]
fn moved_or_deleted_file_leaves_the_index_on_update() {
    let fx = fixture(&[("a.txt", "needle one"), ("b.txt", "needle two")]);
    let mut index = fx.open();
    update_index(&mut index);
    assert_eq!(paths(&index, "needle"), ["a.txt", "b.txt"]);

    fs::remove_file(fx.root.join("a.txt")).unwrap();
    let report = update_index(&mut index);
    assert_eq!(report.removed, 1);
    assert_eq!(paths(&index, "needle"), ["b.txt"]);
    assert!(paths(&index, "one").is_empty());
}

#[test]
fn search_over_a_stale_index_does_not_fail() {
    let fx = fixture(&[("a.txt", "needle one")]);
    let mut index = fx.open();
    update_index(&mut index);
    fs::remove_file(fx.root.join("a.txt")).unwrap();
    let query = parse_query(&index, "needle");
    let out = index
        .search(&*query, &FileSearchOptions::default())
        .expect("a stale index is not an error");
    assert!(out.hits.is_empty());
}

#[test]
fn hidden_and_gitignored_files_are_never_indexed() {
    let fx = fixture(&[
        ("visible.txt", "needle visible"),
        (".hidden.txt", "needle hidden"),
        ("ignored.txt", "needle ignored"),
        (".gitignore", "ignored.txt\n"),
    ]);
    let mut index = fx.open();
    update_index(&mut index);
    assert_eq!(paths(&index, "needle"), ["visible.txt"]);
}

#[cfg(unix)]
#[test]
fn symlinks_are_never_indexed_or_followed() {
    use std::os::unix::fs::symlink;

    let outside = TempDir::new().unwrap();
    fs::write(outside.path().join("secret.txt"), "needle outside").unwrap();
    let fx = fixture(&[
        ("real.txt", "needle real"),
        ("sub/inner.txt", "needle inner"),
    ]);
    symlink(outside.path().join("secret.txt"), fx.root.join("link.txt")).unwrap();
    symlink(outside.path(), fx.root.join("linkdir")).unwrap();
    symlink(fx.root.join("sub"), fx.root.join("linksub")).unwrap();
    let mut index = fx.open();
    update_index(&mut index);
    assert_eq!(paths(&index, "needle"), ["real.txt", "sub/inner.txt"]);
}

#[cfg(unix)]
#[test]
fn fifo_in_the_tree_does_not_block_an_update() {
    let fx = fixture(&[("a.txt", "needle alpha"), ("b.txt", "needle beta")]);
    // `mkfifo` rather than rustix: `mkfifoat` is not in rustix's macOS API.
    match std::process::Command::new("mkfifo")
        .arg(fx.root.join("pipe"))
        .status()
    {
        Ok(status) if status.success() => {}
        Ok(status) => panic!("mkfifo failed: {status}"),
        Err(err) => {
            eprintln!("skipping: mkfifo is not available ({err})");
            return;
        }
    }
    let mut index = fx.open();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let result = update_with(&mut index, false);
        tx.send((result, index)).ok();
    });
    let (result, index) = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the update must return: a FIFO must never be opened for reading");
    result.unwrap();
    assert_eq!(paths(&index, "needle"), ["a.txt", "b.txt"]);
}

#[test]
fn huge_file_is_skipped_before_it_is_read() {
    let fx = fixture(&[("small.txt", "needle small")]);
    let big = fx.root.join("big.txt");
    let mut text = String::from("needle big\n");
    text.push_str(&"x".repeat(10 * 1024 * 1024));
    fs::write(&big, text).unwrap();
    let limits = Limits {
        max_file_bytes: 1024,
        ..Limits::default()
    };
    let mut index = fx.open_with(&FileIndexOptions::default(), &limits);
    let report = update_index(&mut index);
    assert!(report.skipped >= 1, "{report:?}");
    assert_eq!(paths(&index, "needle"), ["small.txt"]);
}

#[cfg(unix)]
#[test]
fn indexed_file_that_later_fails_the_check_is_removed_on_update() {
    use std::os::unix::fs::symlink;

    let fx = fixture(&[
        ("a.txt", "needle alpha"),
        ("b.txt", "needle beta"),
        ("c.txt", "needle gamma"),
    ]);
    let limits = Limits {
        max_file_bytes: 1024,
        ..Limits::default()
    };
    let mut index = fx.open_with(&FileIndexOptions::default(), &limits);
    update_index(&mut index);
    assert_eq!(paths(&index, "needle"), ["a.txt", "b.txt", "c.txt"]);

    // a.txt grows past the cap, b.txt becomes a symlink to a small file.
    let a = fx.root.join("a.txt");
    fs::write(&a, format!("needle {}", "y".repeat(4096))).unwrap();
    set_mtime(&a, later(10));
    fs::remove_file(fx.root.join("b.txt")).unwrap();
    symlink(fx.root.join("c.txt"), fx.root.join("b.txt")).unwrap();

    let report = update_index(&mut index);
    assert!(report.removed >= 2, "{report:?}");
    assert_eq!(paths(&index, "needle"), ["c.txt"]);
}

#[test]
fn file_over_the_count_cap_is_too_large() {
    let fx = fixture(&[("one.txt", "needle one"), ("two.txt", "needle two")]);
    let limits = Limits {
        max_files: 3,
        ..Limits::default()
    };
    let mut index = fx.open_with(&FileIndexOptions::default(), &limits);
    update_index(&mut index);
    assert_eq!(paths(&index, "needle"), ["one.txt", "two.txt"]);

    create_test_files(
        &fx.root,
        &[
            ("three.txt", "needle three"),
            ("four.txt", "needle four"),
            ("five.txt", "needle five"),
        ],
    );
    let err = update_with(&mut index, false).expect_err("5 files exceed the cap of 3");
    assert_eq!(err.code, Code::TooLarge, "{err}");
    assert_eq!(
        paths(&index, "needle"),
        ["one.txt", "two.txt"],
        "the committed index still answers its old query"
    );
}

#[test]
fn glob_include_and_exclude_filter_the_walk() {
    let run = |glob: &[&str], files: &[(&str, &str)]| -> Vec<String> {
        let fx = fixture(files);
        let opts = FileIndexOptions {
            glob: glob.iter().map(|g| (*g).to_string()).collect(),
            ..FileIndexOptions::default()
        };
        let mut index = fx.open_with(&opts, &Limits::default());
        update_index(&mut index);
        paths(&index, "needle")
    };

    let found = run(
        &["*.rs"],
        &[
            ("a.rs", "needle a"),
            ("b.txt", "needle b"),
            ("d/c.rs", "needle c"),
        ],
    );
    assert_eq!(found, ["a.rs", "d/c.rs"], "include");

    let found = run(&["!*.log"], &[("a.txt", "needle a"), ("b.log", "needle b")]);
    assert_eq!(found, ["a.txt"], "exclude");

    let found = run(
        &["!vendor/"],
        &[("vendor/x.txt", "needle x"), ("src/y.txt", "needle y")],
    );
    assert_eq!(found, ["src/y.txt"], "exclude a directory");

    let found = run(
        &[".env"],
        &[(".env", "needle secret"), ("other.txt", "needle other")],
    );
    assert!(
        found.is_empty(),
        "a glob can only narrow: a hidden .env stays out, and so does what it does not match: {found:?}"
    );
}

#[test]
fn binary_and_non_utf8_files_are_skipped() {
    let fx = fixture(&[("a.txt", "needle alpha"), ("b.txt", "needle beta")]);
    fs::write(fx.root.join("b.bin"), [0xFF, 0xFE, 0x00]).unwrap();
    let mut index = fx.open();
    let report = update_index(&mut index);
    assert!(report.skipped >= 1, "{report:?}");
    assert_eq!(paths(&index, "needle"), ["a.txt", "b.txt"]);
}

/// Test audit TA-SC-1: the incremental update compares, stores and deletes the `/`-joined
/// form for a name below the root as well as for one at the root. On a host whose native
/// separator is `\` a native-form comparison would re-index unchanged files, leave a
/// duplicate of an edited one, or drop a file that did not change.
#[test]
fn nested_files_update_incrementally_on_modify_and_delete() {
    let fx = fixture(&[("a/b/c.txt", "needle first"), ("a/d.txt", "needle other")]);
    let mut index = fx.open();
    update_index(&mut index);
    assert_eq!(paths(&index, "needle"), ["a/b/c.txt", "a/d.txt"]);

    let unchanged = update_index(&mut index);
    assert_eq!(
        (unchanged.indexed, unchanged.removed),
        (0, 0),
        "{unchanged:?}"
    );
    assert_eq!(paths(&index, "needle"), ["a/b/c.txt", "a/d.txt"]);

    let file = fx.root.join("a").join("b").join("c.txt");
    fs::write(&file, "needle second").unwrap();
    set_mtime(&file, later(10));
    let modified = update_index(&mut index);
    assert_eq!(modified.indexed, 1, "{modified:?}");
    assert_eq!(modified.removed, 0, "{modified:?}");
    assert_eq!(
        paths(&index, "needle"),
        ["a/b/c.txt", "a/d.txt"],
        "one hit each, no duplicate"
    );
    assert_eq!(paths(&index, "second"), ["a/b/c.txt"]);
    assert!(paths(&index, "first").is_empty());

    fs::remove_file(fx.root.join("a").join("d.txt")).unwrap();
    let deleted = update_index(&mut index);
    assert_eq!(deleted.removed, 1, "{deleted:?}");
    assert_eq!(paths(&index, "needle"), ["a/b/c.txt"]);
}

/// Test audit (root-relative filepath) TA-MG-2: under a `dir` below the root the stored path is
/// root-relative, so an update that finds a changed file deletes the old document by that same
/// string. A delete by the dir-relative path would leave the old document and add a second one.
#[test]
fn nested_files_under_a_dir_update_incrementally_on_modify_and_delete() {
    let fx = fixture(&[
        ("sub/deep/b.txt", "needle first"),
        ("sub/a.txt", "needle other"),
        ("outside.txt", "needle outside"),
    ]);
    let sub = fs::canonicalize(fx.root.join("sub")).unwrap();
    let mut index = FileIndex::open(
        &fx.root,
        &sub,
        Some(&fx.cache),
        &FileIndexOptions::default(),
        &Limits::default(),
    )
    .unwrap();
    update_index(&mut index);
    assert_eq!(paths(&index, "needle"), ["sub/a.txt", "sub/deep/b.txt"]);

    let unchanged = update_index(&mut index);
    assert_eq!(
        (unchanged.indexed, unchanged.removed),
        (0, 0),
        "{unchanged:?}"
    );

    let file = fx.root.join("sub").join("deep").join("b.txt");
    fs::write(&file, "needle second").unwrap();
    set_mtime(&file, later(10));
    let modified = update_index(&mut index);
    assert_eq!(modified.indexed, 1, "{modified:?}");
    assert_eq!(
        paths(&index, "needle"),
        ["sub/a.txt", "sub/deep/b.txt"],
        "one hit each, no duplicate"
    );
    assert!(
        paths(&index, "first").is_empty(),
        "the old document is gone"
    );
    assert_eq!(paths(&index, "second"), ["sub/deep/b.txt"]);

    fs::remove_file(fx.root.join("sub").join("a.txt")).unwrap();
    let deleted = update_index(&mut index);
    assert_eq!(deleted.removed, 1, "{deleted:?}");
    assert_eq!(paths(&index, "needle"), ["sub/deep/b.txt"]);
}

/// Test audit TA-CA-1: a name that is not UTF-8 is skipped, not indexed under a lossy name
/// (`bad\u{FFFD}.txt`) that no file has. Linux only: other file systems refuse such a name.
#[cfg(target_os = "linux")]
#[test]
fn a_file_name_that_is_not_utf8_is_skipped_by_the_update() {
    use std::os::unix::ffi::OsStrExt;
    let fx = fixture(&[("good.txt", "needle good")]);
    let bad = fx.root.join(std::ffi::OsStr::from_bytes(b"bad\xff.txt"));
    fs::write(&bad, "needle bad").unwrap();
    let mut index = fx.open();
    let report = update_index(&mut index);
    assert!(report.skipped >= 1, "{report:?}");
    assert_eq!(paths(&index, "needle"), ["good.txt"]);
}

/// Test audit TA-CA-1: a `dir` that is not UTF-8 is refused with `BadArgument`, not
/// accepted under a lossy name.
#[cfg(target_os = "linux")]
#[test]
fn a_dir_that_is_not_utf8_is_a_bad_argument() {
    use std::os::unix::ffi::OsStrExt;
    let fx = fixture(&[("good.txt", "needle good")]);
    let dir = fx.root.join(std::ffi::OsStr::from_bytes(b"bad\xff"));
    fs::create_dir(&dir).unwrap();
    let opened = FileIndex::open(
        &fx.root,
        &dir,
        Some(&fx.cache),
        &FileIndexOptions::default(),
        &Limits::default(),
    );
    assert_eq!(opened.err().map(|e| e.code), Some(Code::BadArgument));
}

#[cfg(unix)]
#[test]
fn unreadable_entries_do_not_fail_the_update() {
    use std::os::unix::fs::PermissionsExt;

    if rustix::process::geteuid().is_root() {
        eprintln!("skipped: root reads files whatever their mode");
        return;
    }
    let fx = fixture(&[
        ("ok.txt", "needle ok"),
        ("secret.txt", "needle secret"),
        ("locked/inner.txt", "needle inner"),
    ]);
    fs::set_permissions(
        fx.root.join("secret.txt"),
        fs::Permissions::from_mode(0o000),
    )
    .unwrap();
    fs::set_permissions(fx.root.join("locked"), fs::Permissions::from_mode(0o000)).unwrap();
    let mut index = fx.open();
    let result = update_with(&mut index, false);
    // Restore the modes so that the temporary directory can be removed.
    fs::set_permissions(fx.root.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(
        fx.root.join("secret.txt"),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    let report = result.expect("unreadable entries are skipped, not an error");
    assert!(report.skipped >= 1, "{report:?}");
    assert_eq!(paths(&index, "needle"), ["ok.txt"]);
}

/// A file whose mtime equals the last update is indexed once and then skipped; a
/// file whose mtime is in the future is indexed again at every update until the
/// clock reaches it (the incremental test is `modified <= last_update`; capstone
/// r5, MG-1: changing it to `<` left this test green because the reports were
/// discarded).
#[test]
fn equal_mtimes_index_once_and_future_mtimes_index_every_time() {
    let fx = fixture(&[
        ("future.txt", "needle future"),
        ("equal.txt", "needle equal"),
    ]);
    set_mtime(&fx.root.join("future.txt"), later(3600));
    let mut index = fx.open();
    let first = update_index(&mut index);
    assert_eq!(first.indexed, 2, "{first:?}");
    let last = index.last_update();
    set_mtime(&fx.root.join("equal.txt"), last.into());
    let second = update_index(&mut index);
    assert_eq!(second.indexed, 1, "only future.txt: {second:?}");
    let third = update_index(&mut index);
    assert_eq!(third.indexed, 1, "only future.txt: {third:?}");
    assert_eq!(paths(&index, "future"), ["future.txt"]);
    assert_eq!(paths(&index, "equal"), ["equal.txt"]);
    assert_eq!(paths(&index, "needle"), ["equal.txt", "future.txt"]);
}

#[test]
fn a_second_tantivy_writer_gives_busy_and_touches_nothing() {
    use tantivy::TantivyDocument;

    let fx = fixture(&[("a.txt", "needle alpha")]);
    let mut index = fx.open();
    update_index(&mut index);
    // A change the update would otherwise commit.
    create_test_files(&fx.root, &[("b.txt", "needle beta")]);

    let holder = index
        .index()
        .writer::<TantivyDocument>(15_000_000)
        .expect("a writer that bypasses the engine");
    let before = snapshot(&fx.cache);
    let err = update_with(&mut index, false).expect_err("the writer lock is held");
    assert_eq!(err.code, Code::Busy, "{err}");
    assert_eq!(snapshot(&fx.cache), before, "the cache must be untouched");
    drop(holder);

    update_index(&mut index);
    assert_eq!(paths(&index, "needle"), ["a.txt", "b.txt"]);
}

#[test]
fn file_edited_during_the_walk_is_indexed_by_the_next_update() {
    let fx = fixture(&[("one.txt", "original one"), ("two.txt", "original two")]);
    let limits = Limits {
        walk_threads: 1,
        ..Limits::default()
    };
    let mut index = fx.open_with(&FileIndexOptions::default(), &limits);
    let root = fx.root.clone();
    // With one walker thread the first file is fully handled when the hook runs
    // for the second one; both files are rewritten then.
    let hook = move |count: usize| {
        if count == 2 {
            for name in ["one.txt", "two.txt"] {
                let path = root.join(name);
                fs::write(&path, "edited text").unwrap();
                set_mtime(&path, later(10));
            }
        }
    };
    let cancel = AtomicBool::new(false);
    let ctl = UpdateControl {
        rebuild: false,
        deadline: Instant::now() + Duration::from_secs(60),
        cancel: &cancel,
        on_file: Some(&hook),
        cancel_style: CancelStyle::Spec,
    };
    update_with_control(&mut index, &ctl).unwrap();
    assert_eq!(
        paths(&index, "original").len(),
        1,
        "the file walked before the edit still has its old text"
    );
    assert_eq!(
        paths(&index, "edited").len(),
        1,
        "the file read after the edit already has the new text"
    );

    update_index(&mut index);
    assert_eq!(paths(&index, "edited"), ["one.txt", "two.txt"]);
    assert!(paths(&index, "original").is_empty());
}

#[test]
fn first_update_of_an_empty_tree_still_writes_metadata() {
    let fx = fixture(&[]);
    let meta = fx.cache.join(METADATA_FILE);
    let mut index = fx.open();
    assert!(!meta.exists());
    let report = update_index(&mut index);
    assert_eq!((report.indexed, report.removed), (0, 0));
    assert!(
        meta.exists(),
        "an empty first update must write the metadata"
    );
    drop(index);
    FileIndex::open_existing(
        &fx.root,
        &fx.root,
        &fx.cache,
        &FileIndexOptions::default(),
        &Limits::default(),
    )
    .expect("the cache opens for reading");

    // The same after RebuildOnFailure wiped a corrupt index in that cache.
    fs::write(fx.cache.join("meta.json"), "{ corrupt").unwrap();
    let mut index = fx.open();
    assert!(!meta.exists(), "the wipe removed the old metadata");
    update_index(&mut index);
    assert!(
        meta.exists(),
        "the update after a wipe must write the metadata"
    );
    drop(index);
    FileIndex::open_existing(
        &fx.root,
        &fx.root,
        &fx.cache,
        &FileIndexOptions::default(),
        &Limits::default(),
    )
    .expect("the rebuilt cache opens for reading");
}

#[test]
fn second_update_with_no_changes_writes_nothing() {
    let fx = fixture(&[("a.txt", "needle alpha"), ("b.txt", "needle beta")]);
    let mut index = fx.open();
    let first = update_index(&mut index);
    assert_eq!(first.indexed, 2);
    let meta = fx.cache.join(METADATA_FILE);
    let tantivy_meta = fx.cache.join("meta.json");
    let before = (snapshot(&fx.cache), mtime(&meta), mtime(&tantivy_meta));
    std::thread::sleep(Duration::from_millis(50));

    let second = update_index(&mut index);
    assert_eq!(second.indexed, 0);
    assert_eq!(second.removed, 0);
    let after = (snapshot(&fx.cache), mtime(&meta), mtime(&tantivy_meta));
    assert_eq!(before.0, after.0, "bytes and file names");
    assert_eq!(before.1, after.1, "pore_meta.json mtime");
    assert_eq!(before.2, after.2, "meta.json mtime");
}

/// Names of the live threads of this process whose name starts with `prefix`
/// (Linux `comm`, 15 characters).
#[cfg(target_os = "linux")]
fn threads_named(prefix: &str) -> Vec<String> {
    fs::read_dir("/proc/self/task")
        .unwrap()
        .filter_map(|entry| fs::read_to_string(entry.unwrap().path().join("comm")).ok())
        .map(|name| name.trim().to_string())
        .filter(|name| name.starts_with(prefix))
        .collect()
}

/// `comm` of a Tantivy indexing worker (`thrd-tantivy-index0`, cut to 15 characters).
#[cfg(target_os = "linux")]
const WORKER_PREFIX: &str = "thrd-tantivy-in";

#[cfg(target_os = "linux")]
fn wait_until_no_tantivy_worker() -> Vec<String> {
    let start = Instant::now();
    loop {
        let alive = threads_named(WORKER_PREFIX);
        if alive.is_empty() || start.elapsed() > Duration::from_secs(5) {
            return alive;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn too_large_exit_uses_the_same_teardown() {
    if !cfg!(target_os = "linux") {
        eprintln!("skipped: the thread check reads /proc/self/task and is Linux-only");
        return;
    }
    #[cfg(target_os = "linux")]
    {
        use tantivy::TantivyDocument;

        // The probe can see a worker: a live writer shows one.
        let control = fixture(&[]);
        let control_index = control.open();
        let held = control_index
            .index()
            .writer::<TantivyDocument>(15_000_000)
            .unwrap();
        // The thread names itself a moment after it starts.
        let start = Instant::now();
        while threads_named(WORKER_PREFIX).is_empty() && start.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            !threads_named(WORKER_PREFIX).is_empty(),
            "control: the probe must see the worker of a live writer"
        );
        drop(held);
        assert!(wait_until_no_tantivy_worker().is_empty());

        let fx = fixture(&[
            ("a.txt", "needle a"),
            ("b.txt", "needle b"),
            ("c.txt", "needle c"),
            ("d.txt", "needle d"),
            ("e.txt", "needle e"),
        ]);
        let limits = Limits {
            max_files: 3,
            ..Limits::default()
        };
        let mut index = fx.open_with(&FileIndexOptions::default(), &limits);
        let err = update_with(&mut index, false).expect_err("5 files exceed the cap of 3");
        assert_eq!(err.code, Code::TooLarge, "{err}");
        assert_eq!(
            wait_until_no_tantivy_worker(),
            Vec::<String>::new(),
            "no worker of the abandoned writer may be alive"
        );
        drop(index);

        let mut again = fx.open();
        let report = update_with(&mut again, false).expect("the writer lock was released");
        assert_eq!(report.indexed, 5);
    }
}

#[test]
fn deadline_in_the_past_returns_timeout_and_releases_the_writer() {
    let fx = fixture(&[("a.txt", "needle a"), ("b.txt", "needle b")]);
    let mut index = fx.open();
    let cancel = AtomicBool::new(false);
    let ctl = UpdateControl {
        rebuild: false,
        deadline: Instant::now() - Duration::from_secs(1),
        cancel: &cancel,
        on_file: None,
        cancel_style: CancelStyle::Spec,
    };
    let err = update_with_control(&mut index, &ctl).expect_err("the deadline has passed");
    assert_eq!(err.code, Code::Timeout, "{err}");
    drop(index);

    let mut again = fx.open();
    let report = update_with(&mut again, false).expect("the writer lock was released");
    assert_eq!(report.indexed, 2);
    assert_eq!(paths(&again, "needle"), ["a.txt", "b.txt"]);
}

#[test]
fn cancel_flag_returns_timeout() {
    let fx = fixture(&[("a.txt", "needle a"), ("b.txt", "needle b")]);
    let mut index = fx.open();
    let cancel = AtomicBool::new(true);
    let ctl = UpdateControl {
        rebuild: false,
        deadline: Instant::now() + Duration::from_secs(60),
        cancel: &cancel,
        on_file: None,
        cancel_style: CancelStyle::Spec,
    };
    let err = update_with_control(&mut index, &ctl).expect_err("cancelled");
    assert_eq!(err.code, Code::Timeout, "{err}");
    assert_eq!(index.doc_count(), 0, "nothing was committed");
}

/// Capstone r10 test audit, SC-1: cancelling an update of an index that already holds
/// documents, after it has staged new ones, commits nothing: the old documents stay
/// searchable and the staged ones are gone; the next update finishes the job.
#[test]
fn cancel_of_an_update_over_a_populated_index_commits_nothing() {
    let fx = fixture(&[("a.txt", "needle a"), ("b.txt", "needle b")]);
    let limits = Limits {
        walk_threads: 1,
        ..Limits::default()
    };
    let mut index = fx.open_with(&FileIndexOptions::default(), &limits);
    update_index(&mut index);
    assert_eq!(paths(&index, "needle"), ["a.txt", "b.txt"]);
    fs::write(fx.root.join("c1.txt"), "needle c1").unwrap();
    fs::write(fx.root.join("c2.txt"), "needle c2").unwrap();
    let cancel = AtomicBool::new(false);
    // `on_file` counts every file the walk handles (four here). Raised at the last one,
    // the walk finishes with both new files staged in the writer and the final check of
    // the update is the one that cancels.
    let hook = |count: usize| {
        if count >= 4 {
            cancel.store(true, Ordering::Release);
        }
    };
    let ctl = UpdateControl {
        rebuild: false,
        deadline: Instant::now() + Duration::from_secs(60),
        cancel: &cancel,
        on_file: Some(&hook),
        cancel_style: CancelStyle::Spec,
    };
    let err = update_with_control(&mut index, &ctl).expect_err("cancelled");
    assert_eq!(err.code, Code::Timeout, "{err}");
    drop(index);
    let mut again = fx.open_with(&FileIndexOptions::default(), &limits);
    assert_eq!(
        paths(&again, "needle"),
        ["a.txt", "b.txt"],
        "nothing of the cancelled run was committed"
    );
    assert_eq!(again.doc_count(), 2);
    let report = update_with(&mut again, false).expect("the writer lock was released");
    assert_eq!(report.indexed, 2);
    assert_eq!(
        paths(&again, "needle"),
        ["a.txt", "b.txt", "c1.txt", "c2.txt"]
    );
}

#[test]
fn metadata_is_written_atomically() {
    let fx = fixture(&[("a.txt", "needle a")]);
    let mut index = fx.open();
    update_index(&mut index);
    let meta = fx.cache.join(METADATA_FILE);
    let parsed: serde_json::Value = serde_json::from_slice(&fs::read(&meta).unwrap())
        .expect("pore_meta.json parses after an update");
    assert!(parsed.get("last_update").is_some());
    assert!(
        !fx.cache.join(format!("{METADATA_FILE}.tmp")).exists(),
        "no temporary file remains"
    );
}

// ---------------------------------------------------------------------------
// Cancel: no merge outlives the call and no new merge starts (spec 6.6, 11.12)
// ---------------------------------------------------------------------------

/// Distinct segment ids (the 32-hex-digit stems of the segment files) in `dir`.
fn segment_ids(dir: &Path) -> BTreeSet<String> {
    fs::read_dir(dir)
        .unwrap()
        .filter_map(|entry| {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            let stem = name.split('.').next()?.to_string();
            (stem.len() == 32 && stem.chars().all(|c| c.is_ascii_hexdigit())).then_some(stem)
        })
        .collect()
}

/// Deterministic pseudo-random words (a linear congruential generator): about
/// `bytes` bytes of mostly distinct 6-letter words, so that the text costs a lot
/// of indexing memory and a low `writer_bytes` flushes a segment per file.
fn random_words(seed: u64, bytes: usize) -> String {
    let mut state = seed
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    let mut text = String::with_capacity(bytes + 8);
    while text.len() < bytes {
        for _ in 0..6 {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            text.push(char::from(b'a' + u8::try_from((state >> 33) % 26).unwrap()));
        }
        text.push(' ');
    }
    text
}

/// How many threads of this process are named `merge_thread_*` (Tantivy's merge
/// pool); 0 where `/proc` does not exist.
fn merge_threads() -> usize {
    #[cfg(target_os = "linux")]
    {
        threads_named("merge_thread").len()
    }
    #[cfg(not(target_os = "linux"))]
    {
        0
    }
}

/// When the walk cancels the update.
#[derive(Debug, Clone, Copy)]
enum Cancel {
    /// When the walk reaches file `at` (the hook runs before that file is handled).
    AtFile(usize),
    /// When the walk reaches file `at`, once more than `ids` segment ids are in the
    /// cache directory, which means a merge of the flushed segments is under way.
    MergeInFlight { at: usize, ids: usize },
}

/// What one cancelled run left in the cache directory.
#[derive(Debug)]
struct CancelRun {
    err_code: Code,
    at_return: BTreeSet<String>,
    later: BTreeSet<String>,
    merge_threads_at_return: usize,
    /// Merge threads still alive 500 ms after the return.
    merge_threads_later: usize,
    /// The listing once no merge thread is alive any more.
    settled: BTreeSet<String>,
    /// How long after the return the last merge thread was gone.
    quiesce: Duration,
    live_docs: u64,
    hook_timed_out: bool,
}

/// Runs a cancelled update over `files` files of `file_bytes` bytes each (a
/// `writer_bytes` of 15 MB, the lowest Tantivy accepts, and one walker thread
/// make every file a segment of its own), and lists the segment ids at return and
/// 500 ms later. It returns only when no merge thread is alive any more, so the
/// directory can be removed.
fn cancelled_run(style: CancelStyle, files: usize, file_bytes: usize, when: Cancel) -> CancelRun {
    let tmp = TempDir::new().unwrap();
    let root = root_of(&tmp);
    for n in 0..files {
        fs::write(
            root.join(format!("f{n:02}.txt")),
            random_words(n as u64 + 1, file_bytes),
        )
        .unwrap();
    }
    let cache = cache_of(&tmp);
    let limits = Limits {
        max_file_bytes: u64::try_from(file_bytes).unwrap() * 2,
        writer_bytes: 15_000_000,
        walk_threads: 1,
        ..Limits::default()
    };
    let mut index = FileIndex::open(
        &root,
        &root,
        Some(&cache),
        &FileIndexOptions::default(),
        &limits,
    )
    .unwrap();
    let cancel = AtomicBool::new(false);
    let hook_timed_out = AtomicBool::new(false);
    let hook = |count: usize| match when {
        Cancel::AtFile(at) => {
            if count >= at {
                cancel.store(true, Ordering::Release);
            }
        }
        Cancel::MergeInFlight { at, ids } => {
            if count == at {
                let start = Instant::now();
                while segment_ids(&cache).len() <= ids {
                    if start.elapsed() > Duration::from_secs(240) {
                        hook_timed_out.store(true, Ordering::Release);
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                cancel.store(true, Ordering::Release);
            }
        }
    };
    let ctl = UpdateControl {
        rebuild: false,
        deadline: Instant::now() + Duration::from_secs(600),
        cancel: &cancel,
        on_file: Some(&hook),
        cancel_style: style,
    };
    let err = index.update(&ctl).expect_err("the update is cancelled");
    let returned = Instant::now();
    let at_return = segment_ids(&cache);
    let merge_threads_at_return = merge_threads();
    std::thread::sleep(Duration::from_millis(500));
    let later = segment_ids(&cache);
    let merge_threads_later = merge_threads();
    while merge_threads() > 0 && returned.elapsed() < Duration::from_secs(240) {
        std::thread::sleep(Duration::from_millis(20));
    }
    let quiesce = returned.elapsed();
    let settled = segment_ids(&cache);
    CancelRun {
        err_code: err.code,
        at_return,
        later,
        merge_threads_at_return,
        merge_threads_later,
        settled,
        quiesce,
        live_docs: index.doc_count(),
        hook_timed_out: hook_timed_out.load(Ordering::Acquire),
    }
}

const CANCEL_FILES: usize = 9;
const CANCEL_FILE_BYTES: usize = 250_000;

#[test]
#[ignore = "probe: prints what each cancel style leaves; run with --run-ignored all --no-capture"]
fn probe_cancel_merge_scenario() {
    let env = |name: &str, default: usize| {
        std::env::var(name)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(default)
    };
    let files = env("PROBE_FILES", CANCEL_FILES);
    let bytes = env("PROBE_BYTES", CANCEL_FILE_BYTES);
    let at = env("PROBE_CANCEL_AT", files);
    let in_flight_ids = env("PROBE_IDS", 8);
    let scenarios = match std::env::var("PROBE_SCENARIO").as_deref() {
        Ok("A") => vec![("A", Cancel::AtFile(at))],
        Ok("B") => vec![(
            "B",
            Cancel::MergeInFlight {
                at,
                ids: in_flight_ids,
            },
        )],
        _ => vec![
            ("A", Cancel::AtFile(at)),
            (
                "B",
                Cancel::MergeInFlight {
                    at,
                    ids: in_flight_ids,
                },
            ),
        ],
    };
    for (name, when) in scenarios {
        for style in [
            CancelStyle::Spec,
            CancelStyle::NoPolicyControl,
            CancelStyle::RollbackControl,
        ] {
            let started = Instant::now();
            let run = cancelled_run(style, files, bytes, when);
            eprintln!(
                "PROBE scenario={name} files={files} bytes={bytes} {when:?} {style:?}: code={:?} \
                 ids_at_return={} ids_500ms_later={} same={} merge_threads_at_return={} \
                 merge_threads_500ms_later={} ids_settled={} settled_same_as_return={} \
                 quiesce={:?} docs={} hook_timed_out={} took={:?}\n  at_return={:?}\n  later={:?}\n  settled={:?}",
                run.err_code,
                run.at_return.len(),
                run.later.len(),
                run.at_return == run.later,
                run.merge_threads_at_return,
                run.merge_threads_later,
                run.settled.len(),
                run.settled == run.at_return,
                run.quiesce,
                run.live_docs,
                run.hook_timed_out,
                started.elapsed(),
                run.at_return,
                run.later,
                run.settled,
            );
        }
    }
}

/// The merge-thread checks read `/proc/self/task`, which is per process: they hold
/// under `cargo nextest` (one process per test) and are skipped elsewhere.
fn linux_only(what: &str) -> bool {
    let linux = cfg!(target_os = "linux");
    if !linux {
        eprintln!("skipped {what}: it reads /proc/self/task and is Linux-only");
    }
    linux
}

/// The cancel starts no new merge (spec 6.6, 11 item 12).
///
/// Scenario: nine files, each large enough to fill the 15 MB writer budget and so
/// to flush a segment of its own, cancelled when the walk reaches the ninth. The
/// eighth segment is then flushed (or still being indexed) while the walker is
/// already cancelling, so ending the writer flushes it and schedules it, which
/// under Tantivy's default merge policy (eight segments) starts a merge that no
/// one waits for. `Spec` sets `NoMergePolicy` first and shows nine untouched
/// segments, stable. `NoPolicyControl` shows what happens without it (a merged
/// segment replaces them), which proves the probe sees a merge.
#[test]
fn cancel_starts_no_new_merge() {
    let spec = cancelled_run(
        CancelStyle::Spec,
        CANCEL_FILES,
        CANCEL_FILE_BYTES,
        Cancel::AtFile(CANCEL_FILES),
    );
    assert_eq!(spec.err_code, Code::Timeout);
    assert_eq!(spec.live_docs, 0, "a reader sees only the last commit");
    assert_eq!(
        spec.at_return.len(),
        CANCEL_FILES,
        "one flushed segment per file and no merged segment: {:?}",
        spec.at_return
    );
    assert_eq!(spec.at_return, spec.later, "stable 500 ms after the return");
    assert_eq!(spec.at_return, spec.settled, "stable once the pool is gone");
    if linux_only("the Spec merge-thread check") {
        assert_eq!(spec.merge_threads_later, 0, "no merge thread survives");
    }

    let control = cancelled_run(
        CancelStyle::NoPolicyControl,
        CANCEL_FILES,
        CANCEL_FILE_BYTES,
        Cancel::AtFile(CANCEL_FILES),
    );
    assert_eq!(control.err_code, Code::Timeout);
    assert!(
        control.at_return.len() < CANCEL_FILES,
        "control: without NoMergePolicy the flushed segments are merged, so the probe \
         must see fewer segments than files: {:?}",
        control.at_return
    );
}

/// A merge that is already running when the cancel arrives is waited for.
///
/// Scenario: the same files, cancelled once more than eight segment ids are in the
/// directory (the eight flushed segments and the output of their merge). `Spec`
/// ends the writer with `wait_merging_threads`, so the merge has finished when the
/// call returns: the listing is the same at the return, 500 ms later and when
/// the pool is gone, and no merge thread is alive. `RollbackControl` replaces the
/// writer first, so the wait that follows returns at once and the old merge
/// thread outlives the call (the probe saw it alive about nine seconds later).
#[test]
fn cancel_waits_for_a_merge_in_flight() {
    let when = Cancel::MergeInFlight {
        at: CANCEL_FILES,
        ids: 8,
    };
    let spec = cancelled_run(CancelStyle::Spec, CANCEL_FILES, CANCEL_FILE_BYTES, when);
    assert!(!spec.hook_timed_out, "the merge never started");
    assert_eq!(spec.err_code, Code::Timeout);
    assert_eq!(spec.live_docs, 0, "a reader sees only the last commit");
    assert!(
        spec.at_return.len() < CANCEL_FILES,
        "the merge in flight finished before the return: {:?}",
        spec.at_return
    );
    assert_eq!(spec.at_return, spec.later);
    assert_eq!(spec.at_return, spec.settled);
    if linux_only("the Spec merge-thread check") {
        assert_eq!(spec.merge_threads_later, 0, "no merge thread survives");
    }

    let control = cancelled_run(
        CancelStyle::RollbackControl,
        CANCEL_FILES,
        CANCEL_FILE_BYTES,
        when,
    );
    assert!(!control.hook_timed_out, "the merge never started");
    assert_eq!(control.err_code, Code::Timeout);
    assert!(
        control.at_return.len() >= CANCEL_FILES,
        "control: the unfinished merge leaves the segments and its partial output: {:?}",
        control.at_return
    );
    if linux_only("the RollbackControl merge-thread check") {
        assert!(
            control.merge_threads_later > 0,
            "control: after rollback the old merge thread outlives the call, so the \
             probe must see it 500 ms later"
        );
    }
}

#[test]
fn renamed_file_is_indexed_under_the_new_path() {
    // A rename keeps the mtime, so the new path looks unchanged by its mtime.
    let (tmp, mut index) = create_test_file_index(
        &[("a.rs", "renamedtoken content")],
        &FileIndexOptions::default(),
    );
    let root = root_of(&tmp);
    fs::rename(root.join("a.rs"), root.join("b.rs")).unwrap();
    update_with(&mut index, false).unwrap();
    assert_eq!(paths(&index, "renamedtoken"), ["b.rs"]);
}

#[test]
fn file_arriving_with_an_old_mtime_is_indexed() {
    // `cp -p`, `rsync -a`, `tar x` and a `mv` from outside the tree bring an old mtime.
    let (tmp, mut index) = create_test_file_index(
        &[("first.txt", "first content")],
        &FileIndexOptions::default(),
    );
    let copy = root_of(&tmp).join("copy.txt");
    fs::write(&copy, "arrivedtoken content").unwrap();
    set_mtime(&copy, SystemTime::now() - Duration::from_secs(86_400));
    update_with(&mut index, false).unwrap();
    assert_eq!(paths(&index, "arrivedtoken"), ["copy.txt"]);
    assert_eq!(paths(&index, "first"), ["first.txt"]);
}

/// Capstone r5, BS-1: a whitelist line in an ignore file must not bring a hidden
/// file or directory into the index.
#[test]
fn a_whitelist_line_does_not_index_hidden_files() {
    let fx = fixture(&[
        ("ok.txt", "needle ok"),
        (".env", "needle secret"),
        (".hidden/key.txt", "needle key"),
        (".gitignore", "!.env\n!.hidden/\n"),
    ]);
    let mut index = fx.open();
    update_index(&mut index);
    assert_eq!(paths(&index, "needle"), ["ok.txt"]);
}

#[test]
fn coarse_mtime_edit_in_boundary_window_is_reindexed() {
    let fx = fixture(&[
        ("same_sec.txt", "alpha old"),
        ("unchanged.txt", "beta stay"),
        ("older.txt", "gamma old"),
    ]);
    let mut index = fx.open();
    let first = update_index(&mut index);
    assert_eq!(first.indexed, 3, "{first:?}");
    let last: SystemTime = index.last_update().into();

    // Edit same_sec.txt with the same byte length and clamp its mtime to 1s
    // before last_update, simulating a coarse 1s/2s filesystem tick.
    let same_sec = fx.root.join("same_sec.txt");
    fs::write(&same_sec, "alpha new").unwrap();
    set_mtime(&same_sec, last - Duration::from_secs(1));

    // Unchanged file inside the 2s window must not be re-indexed.
    set_mtime(&fx.root.join("unchanged.txt"), last);

    // Older file outside the 2s window is skipped by mtime alone even if edited.
    let older = fx.root.join("older.txt");
    fs::write(&older, "gamma new").unwrap();
    set_mtime(&older, last - Duration::from_secs(5));

    let second = update_index(&mut index);
    assert_eq!(second.indexed, 1, "only same_sec.txt: {second:?}");
    assert_eq!(paths(&index, "new"), ["same_sec.txt"]);
    assert!(paths(&index, "old").contains(&"older.txt".to_string()));
    assert!(!paths(&index, "old").contains(&"same_sec.txt".to_string()));
}

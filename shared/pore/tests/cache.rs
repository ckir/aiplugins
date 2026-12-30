// Copyright 2026 Costas Kirgoussios
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Source-available software. It is NOT open source.
// Licensed under the PolyForm Noncommercial License 1.0.0 (LICENSE) together
// with the additional terms in LICENSE-ADDENDUM (evaluation grant,
// anti-circumvention). See both files at the repository root.

//! The storage layout and the cache lifecycle (spec 6.3 and 6.6): overlap
//! refusal, atomic creation, reuse, purge-and-rebuild, eviction, sweep, removal.

use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, ErrorKind};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Barrier;
use std::time::{Duration, Instant, SystemTime};

use pore::cache::{
    acquire_cache, clear, evict, list, remove_dir, remove_dir_with, sweep_at, touch,
};
use pore::common::SCHEMA_VERSION;
use pore::layout::{cache_key, Layout, Marker, MARKER_FILE};
use pore::lock::{acquire, lock_path, Guard, Mode};
use pore::Code;

const DAY: Duration = Duration::from_secs(86_400);

/// Two canonical temporary bases and the layout built over them.
struct Fixture {
    _tmp: tempfile::TempDir,
    layout: Layout,
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(tmp.path()).unwrap();
    let cache_base = base.join("cache");
    let data_base = base.join("data");
    fs::create_dir_all(&cache_base).unwrap();
    fs::create_dir_all(&data_base).unwrap();
    let layout = Layout::new(&cache_base, &data_base).unwrap();
    Fixture { _tmp: tmp, layout }
}

fn canonical_base() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(tmp.path()).unwrap();
    (tmp, base)
}

fn far() -> Instant {
    Instant::now() + Duration::from_secs(30)
}

fn soon(ms: u64) -> Instant {
    Instant::now() + Duration::from_millis(ms)
}

fn marker(language: &str, glob: &[&str]) -> Marker {
    Marker {
        schema_version: SCHEMA_VERSION,
        root: PathBuf::from("/repo"),
        dir: PathBuf::from("/repo/src"),
        language: language.to_owned(),
        glob: glob.iter().map(|g| (*g).to_owned()).collect(),
    }
}

fn key_of(m: &Marker) -> String {
    cache_key(&m.root, &m.dir, &m.language, &m.glob)
}

/// A 32-hex key made of one repeated digit, for hand-built cache directories.
fn k(c: char) -> String {
    c.to_string().repeat(32)
}

/// Run `acquire_cache`, counting how often `populate` ran; it writes one file.
fn create(fx: &Fixture, m: &Marker, runs: &AtomicUsize) -> (Guard, PathBuf, bool) {
    acquire_cache(&fx.layout, &key_of(m), m, far(), &mut |tmp| {
        runs.fetch_add(1, Ordering::SeqCst);
        fs::write(tmp.join("index.bin"), vec![7u8; 1000]).unwrap();
        Ok(())
    })
    .unwrap()
}

/// Build a hash directory by hand: a payload file and a marker, the marker
/// backdated by `age_secs`.
fn plant(layout: &Layout, key: &str, payload: usize, age_secs: u64) -> PathBuf {
    let dir = layout.caches.join(key);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("payload.bin"), vec![1u8; payload]).unwrap();
    let marker_path = dir.join(MARKER_FILE);
    fs::write(
        &marker_path,
        serde_json::to_vec(&marker("english", &[])).unwrap(),
    )
    .unwrap();
    OpenOptions::new()
        .write(true)
        .open(&marker_path)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(age_secs))
        .unwrap();
    dir
}

fn plant_size(payload: usize) -> u64 {
    (payload + serde_json::to_vec(&marker("english", &[])).unwrap().len()) as u64
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// A child process that holds a lock until it is killed or dropped.
struct Holder {
    child: Child,
}

impl Holder {
    fn spawn(locks: &Path, dir: &Path, mode: &str) -> Holder {
        let mut child = Command::new(env!("CARGO_BIN_EXE_pore-hold-lock"))
            .arg(locks)
            .arg(dir)
            .arg(mode)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        // The helper prints one line once it holds the lock; its own 5 s deadline
        // ends it (and so this read) if it never gets there.
        let mut line = String::new();
        BufReader::new(child.stdout.as_mut().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert_eq!(line.trim(), "locked", "the helper did not take the lock");
        Holder { child }
    }
}

impl Drop for Holder {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// ---------------------------------------------------------------- layout

#[test]
fn layout_refuses_caches_inside_collections() {
    let (_t, base) = canonical_base();
    let data_base = base.join("data");
    // caches = <data>/pore/collections/x/pore/caches
    let cache_base = data_base.join("pore").join("collections").join("x");
    let err = Layout::new(&cache_base, &data_base).unwrap_err();
    assert_eq!(err.code, Code::BadArgument);
}

#[test]
fn layout_refuses_collections_inside_caches() {
    let (_t, base) = canonical_base();
    let cache_base = base.join("cache");
    // collections = <cache>/pore/caches/x/pore/collections
    let data_base = cache_base.join("pore").join("caches").join("x");
    let err = Layout::new(&cache_base, &data_base).unwrap_err();
    assert_eq!(err.code, Code::BadArgument);
}

#[test]
fn layout_accepts_one_shared_base() {
    let (_t, base) = canonical_base();
    let layout = Layout::new(&base, &base).unwrap();
    assert_eq!(layout.caches, base.join("pore").join("caches"));
    assert_eq!(layout.collections, base.join("pore").join("collections"));
    assert_eq!(layout.locks, base.join("pore").join("locks"));
    assert_eq!(layout.caches.parent(), layout.collections.parent());
    assert!(layout.caches.is_dir() && layout.collections.is_dir() && layout.locks.is_dir());
}

#[test]
fn layout_error_names_both_paths() {
    let (_t, base) = canonical_base();
    let data_base = base.join("data");
    let cache_base = data_base.join("pore").join("collections").join("x");
    let err = Layout::new(&cache_base, &data_base).unwrap_err();
    assert_eq!(err.code, Code::BadArgument);
    let caches = cache_base.join("pore").join("caches");
    let collections = data_base.join("pore").join("collections");
    assert!(
        err.message.contains(caches.to_str().unwrap()),
        "{}",
        err.message
    );
    assert!(
        err.message.contains(collections.to_str().unwrap()),
        "{}",
        err.message
    );
    assert!(
        err.message.contains("storage configuration"),
        "the text must blame the storage configuration: {}",
        err.message
    );
}

#[test]
fn layout_refuses_caches_inside_locks_and_locks_inside_caches() {
    // caches inside locks: only the locks directory overlaps.
    let (_t, base) = canonical_base();
    let data_base = base.join("data");
    let cache_base = data_base.join("pore").join("locks").join("x");
    let err = Layout::new(&cache_base, &data_base).unwrap_err();
    assert_eq!(err.code, Code::BadArgument);
    let locks = data_base.join("pore").join("locks");
    assert!(
        err.message.contains(locks.to_str().unwrap()),
        "{}",
        err.message
    );

    // locks inside caches.
    let (_t2, base2) = canonical_base();
    let cache_base = base2.join("cache");
    let data_base = cache_base.join("pore").join("caches").join("x");
    let err = Layout::new(&cache_base, &data_base).unwrap_err();
    assert_eq!(err.code, Code::BadArgument);
}

#[cfg(unix)]
#[test]
fn layout_refuses_a_symlinked_overlap() {
    let (_t, base) = canonical_base();
    let cache_base = base.join("cache");
    let data_base = base.join("data");
    let target = cache_base.join("pore").join("caches").join("inner");
    fs::create_dir_all(&target).unwrap();
    fs::create_dir_all(data_base.join("pore")).unwrap();
    std::os::unix::fs::symlink(&target, data_base.join("pore").join("collections")).unwrap();
    let err = Layout::new(&cache_base, &data_base).unwrap_err();
    assert_eq!(err.code, Code::BadArgument);
    assert!(
        err.message.contains(target.to_str().unwrap()),
        "the message names the resolved path: {}",
        err.message
    );
}

#[test]
fn cache_key_depends_on_root_dir_language_and_glob_and_is_32_hex() {
    let root = Path::new("/repo");
    let dir = Path::new("/repo/src");
    let glob = vec!["*.rs".to_owned()];
    let base = cache_key(root, dir, "english", &glob);
    assert_eq!(base.len(), 32);
    assert!(base
        .chars()
        .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)));
    assert_eq!(base, cache_key(root, dir, "english", &glob), "stable");
    assert_ne!(base, cache_key(Path::new("/other"), dir, "english", &glob));
    assert_ne!(
        base,
        cache_key(root, Path::new("/repo/lib"), "english", &glob)
    );
    assert_ne!(base, cache_key(root, dir, "french", &glob));
    assert_ne!(base, cache_key(root, dir, "english", &["*.md".to_owned()]));
    assert_ne!(base, cache_key(root, dir, "english", &[]));
    // Field boundaries are part of the hash.
    assert_ne!(
        cache_key(root, dir, "english", &["a".to_owned(), "b".to_owned()]),
        cache_key(root, dir, "english", &["ab".to_owned()])
    );
    assert_ne!(
        cache_key(Path::new("/a"), Path::new("/b/c"), "x", &[]),
        cache_key(Path::new("/a/b"), Path::new("/c"), "x", &[])
    );
}

// ---------------------------------------------------------------- creation

#[test]
fn creates_a_cache_atomically() {
    let fx = fixture();
    let m = marker("english", &["*.rs"]);
    let key = key_of(&m);
    let seen = std::cell::RefCell::new(None::<PathBuf>);
    let (guard, dir, populated) = acquire_cache(&fx.layout, &key, &m, far(), &mut |tmp: &Path| {
        *seen.borrow_mut() = Some(tmp.to_path_buf());
        assert!(tmp.is_dir());
        assert!(!fx.layout.caches.join(&key).exists(), "nothing live yet");
        fs::write(tmp.join("index.bin"), b"x").unwrap();
        Ok(())
    })
    .unwrap();
    assert!(populated);
    let tmp = seen.into_inner().unwrap();
    assert_ne!(tmp, fx.layout.caches.join(&key));
    assert_eq!(tmp.parent().unwrap(), fx.layout.caches);
    assert!(
        tmp.file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with(&format!("{key}.tmp-")),
        "{}",
        tmp.display()
    );
    assert_eq!(dir, fx.layout.caches.join(&key));
    assert!(dir.join(MARKER_FILE).is_file());
    assert!(dir.join("index.bin").is_file());
    assert_eq!(
        names(&fx.layout.caches),
        vec![key.clone()],
        "no temp sibling"
    );
    // Only the final lock file is left in the locks directory.
    let final_lock = lock_path(&fx.layout.locks, &dir).unwrap();
    assert_eq!(guard.path(), final_lock);
    assert_eq!(
        names(&fx.layout.locks),
        vec![final_lock.file_name().unwrap().to_str().unwrap().to_owned()]
    );
}

#[test]
fn failed_populate_leaves_nothing_at_the_live_path() {
    let fx = fixture();
    let m = marker("english", &[]);
    let key = key_of(&m);
    let err = acquire_cache(&fx.layout, &key, &m, far(), &mut |tmp: &Path| {
        fs::write(tmp.join("half.bin"), b"x").unwrap();
        Err(pore::PoreError::new(
            Code::TooLarge,
            "the first write failed",
        ))
    })
    .unwrap_err();
    assert_eq!(err.code, Code::TooLarge);
    assert_eq!(err.message, "the first write failed");
    assert!(names(&fx.layout.caches).is_empty(), "no <key>, no temp dir");
    assert!(names(&fx.layout.locks).len() <= 1, "no temporary lock file");
    // The only lock file that may remain is the final name's.
    for name in names(&fx.layout.locks) {
        assert_eq!(
            fx.layout.locks.join(&name),
            lock_path(&fx.layout.locks, &fx.layout.caches.join(&key)).unwrap()
        );
    }
}

#[test]
fn a_panic_in_populate_leaves_only_a_temp_dir() {
    let fx = fixture();
    let m = marker("english", &[]);
    let key = key_of(&m);
    let live = fx.layout.caches.join(&key);
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        acquire_cache(&fx.layout, &key, &m, far(), &mut |tmp: &Path| {
            fs::write(tmp.join("half.bin"), b"x").unwrap();
            panic!("populate blew up");
        })
    }));
    assert!(outcome.is_err());
    assert!(!live.exists());
    // The final lock is free again.
    drop(acquire(&fx.layout.locks, &live, Mode::Exclusive, soon(500)).unwrap());
    let left = names(&fx.layout.caches);
    assert_eq!(left.len(), 1, "{left:?}");
    assert!(left[0].starts_with(&format!("{key}.tmp-")));
    let tmp = fx.layout.caches.join(&left[0]);
    let tmp_lock = lock_path(&fx.layout.locks, &tmp).unwrap();

    assert_eq!(sweep_at(&fx.layout, SystemTime::now()).unwrap(), 0, "fresh");
    assert!(tmp.exists());
    let removed = sweep_at(&fx.layout, SystemTime::now() + 2 * DAY).unwrap();
    assert_eq!(removed, 1);
    assert!(names(&fx.layout.caches).is_empty());
    assert!(
        !tmp_lock.exists(),
        "the sweep removes the lock file with it"
    );
}

#[test]
fn two_creators_race_one_populates_and_the_other_reuses() {
    for round in 0..20 {
        let fx = fixture();
        let m = marker("english", &[]);
        let runs = AtomicUsize::new(0);
        let barrier = Barrier::new(2);
        let results: Vec<bool> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..2)
                .map(|_| {
                    s.spawn(|| {
                        barrier.wait();
                        let (guard, dir, populated) = create(&fx, &m, &runs);
                        assert!(dir.join(MARKER_FILE).is_file());
                        drop(guard);
                        populated
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert_eq!(runs.load(Ordering::SeqCst), 1, "round {round}");
        assert_eq!(results.iter().filter(|p| **p).count(), 1, "round {round}");
        assert_eq!(names(&fx.layout.caches), vec![key_of(&m)], "round {round}");
    }
}

#[test]
fn reuse_branch_takes_one_lock_and_does_not_deadlock() {
    let fx = fixture();
    let m = marker("english", &[]);
    let runs = AtomicUsize::new(0);
    let (guard, _dir, populated) = create(&fx, &m, &runs);
    assert!(populated, "a created cache reports populated");
    drop(guard);

    let started = Instant::now();
    let (guard, dir, populated) = acquire_cache(
        &fx.layout,
        &key_of(&m),
        &m,
        Instant::now() + Duration::from_secs(2),
        &mut |_tmp: &Path| panic!("populate must not run for a valid cache"),
    )
    .unwrap();
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(!populated);
    assert_eq!(dir, fx.layout.caches.join(key_of(&m)));
    // One lock only: the final one; no temporary lock file was made.
    assert_eq!(names(&fx.layout.locks).len(), 1);
    drop(guard);
}

#[test]
fn reopen_reuses_a_current_cache() {
    let fx = fixture();
    let m = marker("english", &[]);
    let runs = AtomicUsize::new(0);
    let (guard, dir, _) = create(&fx, &m, &runs);
    fs::write(dir.join("keep.txt"), b"mine").unwrap();
    drop(guard);
    let (_guard, dir, populated) = create(&fx, &m, &runs);
    assert!(!populated);
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    assert_eq!(fs::read(dir.join("keep.txt")).unwrap(), b"mine");
}

#[test]
fn old_schema_version_is_purged_and_rebuilt_in_place() {
    let fx = fixture();
    let m = marker("english", &[]);
    let key = key_of(&m);
    let dir = fx.layout.caches.join(&key);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("stray.bin"), b"old").unwrap();
    let mut old = m.clone();
    old.schema_version = 0;
    fs::write(dir.join(MARKER_FILE), serde_json::to_vec(&old).unwrap()).unwrap();

    let runs = AtomicUsize::new(0);
    let (_guard, dir, populated) = create(&fx, &m, &runs);
    assert!(populated);
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    assert!(!dir.join("stray.bin").exists());
    assert!(dir.join("index.bin").is_file());
    let now: Marker = serde_json::from_slice(&fs::read(dir.join(MARKER_FILE)).unwrap()).unwrap();
    assert_eq!(now, m);
    assert_eq!(
        names(&fx.layout.caches),
        vec![key],
        "no second dir, no trash"
    );
}

#[test]
fn mismatched_marker_config_is_purged_and_rebuilt() {
    let wanted = marker("english", &["*.rs"]);
    let mut other_language = wanted.clone();
    other_language.language = "french".to_owned();
    let mut other_glob = wanted.clone();
    other_glob.glob = vec!["*.md".to_owned()];
    let mut newer_schema = wanted.clone();
    newer_schema.schema_version = SCHEMA_VERSION + 1;
    for recorded in [other_language, other_glob, newer_schema] {
        let fx = fixture();
        let key = key_of(&wanted);
        let dir = fx.layout.caches.join(&key);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("stray.bin"), b"old").unwrap();
        fs::write(
            dir.join(MARKER_FILE),
            serde_json::to_vec(&recorded).unwrap(),
        )
        .unwrap();

        let runs = AtomicUsize::new(0);
        let (_guard, dir, populated) = create(&fx, &wanted, &runs);
        assert!(populated, "{recorded:?}");
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        assert!(!dir.join("stray.bin").exists());
        let now: Marker =
            serde_json::from_slice(&fs::read(dir.join(MARKER_FILE)).unwrap()).unwrap();
        assert_eq!(now, wanted);
        assert_eq!(names(&fx.layout.caches), vec![key]);
    }
}

#[test]
fn marker_less_hash_dir_is_purged_on_open() {
    let fx = fixture();
    let m = marker("english", &[]);
    let key = key_of(&m);
    let dir = fx.layout.caches.join(&key);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("stray.bin"), b"not ours").unwrap();
    fs::write(fx.layout.caches.join("readme.txt"), b"unrelated").unwrap();

    let runs = AtomicUsize::new(0);
    let (_guard, dir, populated) = create(&fx, &m, &runs);
    assert!(populated);
    assert!(!dir.join("stray.bin").exists());
    assert!(dir.join(MARKER_FILE).is_file());
    assert_eq!(
        fs::read(fx.layout.caches.join("readme.txt")).unwrap(),
        b"unrelated"
    );
    assert_eq!(names(&fx.layout.caches), vec![key, "readme.txt".to_owned()]);
}

// ---------------------------------------------------------------- eviction

#[test]
fn eviction_removes_least_recently_used_over_budget() {
    let fx = fixture();
    let (a, b, c) = (k('a'), k('b'), k('c'));
    plant(&fx.layout, &a, 1000, 300);
    plant(&fx.layout, &b, 1000, 200);
    plant(&fx.layout, &c, 1000, 100);
    let each = plant_size(1000);
    let removed = evict(&fx.layout, 2 * each, "").unwrap();
    assert_eq!(removed, 1);
    assert!(!fx.layout.caches.join(&a).exists(), "the oldest went");
    assert!(fx.layout.caches.join(&b).exists());
    assert!(fx.layout.caches.join(&c).exists());
    // Under budget: nothing more.
    assert_eq!(evict(&fx.layout, 2 * each, "").unwrap(), 0);
    // Down to one: the next oldest goes.
    assert_eq!(evict(&fx.layout, each, "").unwrap(), 1);
    assert!(!fx.layout.caches.join(&b).exists());
    assert!(fx.layout.caches.join(&c).exists());
}

#[test]
fn eviction_skips_a_locked_directory() {
    let fx = fixture();
    let (a, b, c) = (k('a'), k('b'), k('c'));
    plant(&fx.layout, &a, 1000, 300);
    plant(&fx.layout, &b, 1000, 200);
    plant(&fx.layout, &c, 1000, 100);
    let holder = Holder::spawn(&fx.layout.locks, &fx.layout.caches.join(&a), "exclusive");
    let removed = evict(&fx.layout, 0, "").unwrap();
    assert_eq!(removed, 2, "the locked oldest is skipped, the rest go");
    assert!(fx.layout.caches.join(&a).exists());
    assert!(!fx.layout.caches.join(&b).exists());
    assert!(!fx.layout.caches.join(&c).exists());
    drop(holder);
}

/// Capstone r10 test audit, MG-3: a cache that a reader holds (a shared lock) is not
/// evicted: eviction takes the exclusive lock, which a shared holder refuses.
#[test]
fn eviction_skips_a_directory_a_reader_holds() {
    let fx = fixture();
    let (a, b) = (k('a'), k('b'));
    plant(&fx.layout, &a, 1000, 300);
    plant(&fx.layout, &b, 1000, 200);
    let holder = Holder::spawn(&fx.layout.locks, &fx.layout.caches.join(&a), "shared");
    let removed = evict(&fx.layout, 0, "").unwrap();
    assert_eq!(removed, 1, "the shared holder keeps its cache");
    assert!(fx.layout.caches.join(&a).exists());
    assert!(!fx.layout.caches.join(&b).exists());
    drop(holder);
}

#[test]
fn eviction_never_removes_the_keep_key_or_a_marker_less_dir() {
    let fx = fixture();
    let (a, b, d) = (k('a'), k('b'), k('d'));
    plant(&fx.layout, &a, 1000, 300);
    plant(&fx.layout, &b, 1000, 100);
    let bare = fx.layout.caches.join(&d);
    fs::create_dir_all(&bare).unwrap();
    fs::write(bare.join("big.bin"), vec![0u8; 100_000]).unwrap();
    fs::write(fx.layout.caches.join("note.txt"), b"unrelated").unwrap();
    let removed = evict(&fx.layout, 0, &b).unwrap();
    assert_eq!(removed, 1);
    assert!(!fx.layout.caches.join(&a).exists());
    assert!(fx.layout.caches.join(&b).exists(), "the keep key stays");
    assert!(
        bare.join("big.bin").exists(),
        "a marker-less dir is not ours"
    );
    assert!(fx.layout.caches.join("note.txt").exists());
}

#[test]
fn eviction_ignores_recency_exemptions() {
    let fx = fixture();
    let (a, b) = (k('a'), k('b'));
    let dir_a = plant(&fx.layout, &a, 1000, 300);
    plant(&fx.layout, &b, 1000, 200);
    touch(&dir_a); // a was used a second ago, so it is now the most recent
    let each = plant_size(1000);
    assert_eq!(evict(&fx.layout, each, "").unwrap(), 1);
    assert!(
        dir_a.exists(),
        "the touched one is the most recent and stays"
    );
    assert!(!fx.layout.caches.join(&b).exists());
    // Recent and unlocked still goes when the budget demands it.
    assert_eq!(evict(&fx.layout, 0, "").unwrap(), 1);
    assert!(!dir_a.exists());
}

// ---------------------------------------------------------------- sweep

#[test]
fn sweep_removes_stale_tmp_and_trash_and_spares_fresh_or_locked() {
    let fx = fixture();
    let tmp_dir = fx.layout.caches.join(format!("{}.tmp-1-2-3", k('a')));
    let trash_dir = fx.layout.caches.join(format!("{}.trash-4-5-6", k('b')));
    let locked_dir = fx.layout.caches.join(format!("{}.tmp-7-8-9", k('c')));
    let odd_dir = fx.layout.caches.join("notes.tmp-1");
    let odd_file = fx.layout.caches.join(format!("{}.tmp-2", k('d')));
    for dir in [&tmp_dir, &trash_dir, &locked_dir, &odd_dir] {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("f.bin"), b"x").unwrap();
    }
    fs::write(&odd_file, b"a file, not a directory").unwrap();
    let live = plant(&fx.layout, &k('e'), 10, 10);
    // Leave an empty lock file behind for the two sweepable directories.
    for dir in [&tmp_dir, &trash_dir] {
        drop(acquire(&fx.layout.locks, dir, Mode::Exclusive, far()).unwrap());
        assert!(lock_path(&fx.layout.locks, dir).unwrap().exists());
    }
    let holder = Holder::spawn(&fx.layout.locks, &locked_dir, "exclusive");

    // Fresh arm: nothing is old enough.
    assert_eq!(sweep_at(&fx.layout, SystemTime::now()).unwrap(), 0);
    for dir in [&tmp_dir, &trash_dir, &locked_dir, &odd_dir, &live] {
        assert!(dir.exists(), "{}", dir.display());
    }

    // Stale arm: two days on.
    let removed = sweep_at(&fx.layout, SystemTime::now() + 2 * DAY).unwrap();
    assert_eq!(removed, 2);
    assert!(!tmp_dir.exists());
    assert!(!trash_dir.exists());
    assert!(!lock_path(&fx.layout.locks, &tmp_dir).unwrap().exists());
    assert!(!lock_path(&fx.layout.locks, &trash_dir).unwrap().exists());
    assert!(locked_dir.exists(), "a held lock spares the directory");
    assert!(lock_path(&fx.layout.locks, &locked_dir).unwrap().exists());
    assert!(odd_dir.exists(), "not a hash name");
    assert!(odd_file.exists(), "not a directory");
    assert!(
        live.join(MARKER_FILE).exists(),
        "a live cache is never swept"
    );
    drop(holder);
}

// ---------------------------------------------------------------- removal

#[test]
fn remove_dir_leaves_nothing_and_removes_the_lock_file() {
    let fx = fixture();
    let m = marker("english", &[]);
    let runs = AtomicUsize::new(0);
    let (guard, dir, _) = create(&fx, &m, &runs);
    let lock = guard.path().to_path_buf();
    assert!(lock.exists());
    remove_dir(&fx.layout, &key_of(&m), guard).unwrap();
    assert!(!dir.exists());
    assert!(
        !lock.exists(),
        "the lock file is removed with the directory"
    );
    assert!(names(&fx.layout.caches).is_empty(), "no trash left either");
}

#[test]
fn remove_dir_retries_a_sharing_violation_then_succeeds() {
    let fx = fixture();
    let m = marker("english", &[]);
    let runs = AtomicUsize::new(0);
    let (guard, dir, _) = create(&fx, &m, &runs);
    let lock = guard.path().to_path_buf();
    let calls = AtomicUsize::new(0);
    remove_dir_with(&fx.layout, &key_of(&m), guard, &|from, to| {
        if calls.fetch_add(1, Ordering::SeqCst) < 2 {
            Err(std::io::Error::from(ErrorKind::PermissionDenied))
        } else {
            fs::rename(from, to)
        }
    })
    .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert!(!dir.exists());
    assert!(!lock.exists());
    assert!(names(&fx.layout.caches).is_empty());
}

#[test]
fn remove_dir_gives_busy_and_keeps_directory_and_lock_file_when_every_retry_fails() {
    let fx = fixture();
    let m = marker("english", &[]);
    let runs = AtomicUsize::new(0);
    let (guard, dir, _) = create(&fx, &m, &runs);
    let lock = guard.path().to_path_buf();
    let calls = AtomicUsize::new(0);
    let err = remove_dir_with(&fx.layout, &key_of(&m), guard, &|_, _| {
        calls.fetch_add(1, Ordering::SeqCst);
        Err(std::io::Error::from(ErrorKind::PermissionDenied))
    })
    .unwrap_err();
    assert_eq!(err.code, Code::Busy);
    assert_eq!(calls.load(Ordering::SeqCst), 5);
    assert!(dir.join(MARKER_FILE).exists(), "the directory stays");
    assert!(lock.exists(), "and so does its lock file");
    assert_eq!(names(&fx.layout.caches), vec![key_of(&m)]);
    // The lock was released with the guard.
    drop(acquire(&fx.layout.locks, &dir, Mode::Exclusive, soon(500)).unwrap());
}

// ---------------------------------------------------------------- clear, list

#[test]
fn clear_is_all_or_nothing_on_busy() {
    let fx = fixture();
    let (a, b) = (k('a'), k('b'));
    plant(&fx.layout, &a, 10, 10);
    plant(&fx.layout, &b, 10, 10);
    let keys = vec![a.clone(), b.clone()];
    let holder = Holder::spawn(&fx.layout.locks, &fx.layout.caches.join(&b), "exclusive");
    let err = clear(&fx.layout, &keys, soon(100)).unwrap_err();
    assert_eq!(err.code, Code::Busy);
    assert!(fx.layout.caches.join(&a).exists(), "nothing was removed");
    assert!(fx.layout.caches.join(&b).exists());
    drop(holder);
    assert_eq!(clear(&fx.layout, &keys, far()).unwrap(), 2);
    assert!(names(&fx.layout.caches).is_empty());
}

#[test]
fn list_skips_tmp_trash_and_marker_less_dirs() {
    let fx = fixture();
    let a = k('a');
    plant(&fx.layout, &a, 500, 10);
    fs::create_dir_all(fx.layout.caches.join(k('b'))).unwrap(); // marker-less
    for scratch in [format!("{}.tmp-1", k('c')), format!("{}.trash-2", k('d'))] {
        let dir = fx.layout.caches.join(scratch);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(MARKER_FILE), b"{}").unwrap();
    }
    fs::write(fx.layout.caches.join("note.txt"), b"x").unwrap();
    let infos = list(&fx.layout).unwrap();
    assert_eq!(infos.len(), 1);
    assert_eq!(infos[0].key, a);
    assert_eq!(infos[0].marker, marker("english", &[]));
    assert_eq!(infos[0].bytes, plant_size(500));
}

// ---------------------------------------------------------------- permissions

#[cfg(unix)]
#[test]
fn unix_directories_are_0700() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let (_t, base) = canonical_base();
    let layout = Layout::new(&base.join("c"), &base.join("d")).unwrap();
    for dir in [&layout.caches, &layout.collections, &layout.locks] {
        assert_eq!(mode(dir), 0o700, "{}", dir.display());
    }
    let m = marker("english", &[]);
    let temp_mode = std::cell::Cell::new(0);
    let (_guard, dir, _) = acquire_cache(&layout, &key_of(&m), &m, far(), &mut |tmp: &Path| {
        temp_mode.set(mode(tmp));
        Ok(())
    })
    .unwrap();
    assert_eq!(temp_mode.get(), 0o700, "temp directory");
    assert_eq!(mode(&dir), 0o700, "cache directory");
}

/// Capstone r4, SC-2: clearing a key that has no cache must not leave the lock
/// file `acquire_all` created for it.
#[test]
fn clear_of_a_missing_cache_leaves_no_lock_file() {
    let f = fixture();
    let before = fs::read_dir(&f.layout.locks).unwrap().count();
    let removed = clear(&f.layout, &[k('a')], far()).unwrap();
    assert_eq!(removed, 0);
    let after = fs::read_dir(&f.layout.locks).unwrap().count();
    assert_eq!(after, before, "a lock file was left behind");
}

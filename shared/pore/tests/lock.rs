// Copyright 2026 Costas Kirgoussios
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Source-available software. It is NOT open source.
// Licensed under the PolyForm Noncommercial License 1.0.0 (LICENSE) together
// with the additional terms in LICENSE-ADDENDUM (evaluation grant,
// anti-circumvention). See both files at the repository root.

//! The lock files (spec 6.3 creation and removal, 6.6): bounded try-locks, a
//! same-file check on Unix and sorted multi-lock.

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use pore::lock::{acquire, acquire_all, lock_path, Mode};
use pore::Code;

/// A canonical temporary base with a locks directory and two workspaces.
struct Fixture {
    _tmp: tempfile::TempDir,
    locks: PathBuf,
    ws1: PathBuf,
    ws2: PathBuf,
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(tmp.path()).unwrap();
    let locks = base.join("locks");
    let ws1 = base.join("ws1");
    let ws2 = base.join("ws2");
    fs::create_dir_all(&locks).unwrap();
    fs::create_dir_all(&ws1).unwrap();
    fs::create_dir_all(&ws2).unwrap();
    Fixture {
        _tmp: tmp,
        locks,
        ws1,
        ws2,
    }
}

fn soon(ms: u64) -> Instant {
    Instant::now() + Duration::from_millis(ms)
}

fn far() -> Instant {
    Instant::now() + Duration::from_secs(30)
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

#[test]
fn lock_name_is_stable_and_computable_before_the_dir_exists() {
    let fx = fixture();
    let dir = fx.ws1.join("default");
    assert!(!dir.exists());
    let before = lock_path(&fx.locks, &dir).unwrap();
    assert_eq!(before.parent().unwrap(), fx.locks);
    let name = before.file_name().unwrap().to_str().unwrap().to_owned();
    let stem = name.strip_suffix(".lock").expect("a .lock name");
    assert_eq!(stem.len(), 64);
    assert!(stem
        .chars()
        .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)));
    assert_eq!(lock_path(&fx.locks, &dir).unwrap(), before);
    // A different spelling of the same parent gives the same name.
    let spelled = fx.ws1.join("..").join("ws1").join("default");
    assert_eq!(lock_path(&fx.locks, &spelled).unwrap(), before);
    // Creating the directory changes nothing.
    fs::create_dir(&dir).unwrap();
    assert_eq!(lock_path(&fx.locks, &dir).unwrap(), before);
}

#[test]
fn same_name_in_two_workspaces_gets_two_lock_names() {
    let fx = fixture();
    let a = lock_path(&fx.locks, &fx.ws1.join("default")).unwrap();
    let b = lock_path(&fx.locks, &fx.ws2.join("default")).unwrap();
    assert_ne!(a, b);
}

#[test]
fn exclusive_excludes_exclusive_and_shared_until_the_deadline() {
    let fx = fixture();
    let dir = fx.ws1.join("default");
    for (held, wanted) in [
        (Mode::Exclusive, Mode::Exclusive),
        (Mode::Exclusive, Mode::Shared),
        (Mode::Shared, Mode::Exclusive),
    ] {
        let guard = acquire(&fx.locks, &dir, held, far()).unwrap();
        let start = Instant::now();
        let deadline = start + Duration::from_millis(500);
        let err = acquire(&fx.locks, &dir, wanted, deadline).unwrap_err();
        let elapsed = start.elapsed();
        assert_eq!(err.code, Code::Busy);
        assert!(
            elapsed >= Duration::from_millis(500),
            "returned early: {elapsed:?}"
        );
        assert!(
            elapsed <= Duration::from_millis(1500),
            "returned late: {elapsed:?}"
        );
        drop(guard);
    }
}

#[test]
fn shared_locks_coexist() {
    let fx = fixture();
    let dir = fx.ws1.join("default");
    let one = acquire(&fx.locks, &dir, Mode::Shared, far()).unwrap();
    let two = acquire(&fx.locks, &dir, Mode::Shared, far()).unwrap();
    assert_eq!(one.path(), two.path());
    assert_eq!(
        acquire(&fx.locks, &dir, Mode::Exclusive, soon(100))
            .unwrap_err()
            .code,
        Code::Busy
    );
    drop(one);
    assert_eq!(
        acquire(&fx.locks, &dir, Mode::Exclusive, soon(100))
            .unwrap_err()
            .code,
        Code::Busy
    );
    drop(two);
    acquire(&fx.locks, &dir, Mode::Exclusive, far()).unwrap();
}

#[test]
fn drop_releases() {
    let fx = fixture();
    let dir = fx.ws1.join("default");
    let guard = acquire(&fx.locks, &dir, Mode::Exclusive, far()).unwrap();
    drop(guard);
    acquire(&fx.locks, &dir, Mode::Exclusive, far()).unwrap();
}

#[test]
fn acquire_all_takes_a_repeated_name_once_and_is_sorted_and_all_or_nothing() {
    let fx = fixture();
    let a = fx.ws1.join("a");
    let b = fx.ws1.join("b");
    let c = fx.ws1.join("c");
    let mut expected: Vec<PathBuf> = [&a, &b, &c]
        .iter()
        .map(|d| lock_path(&fx.locks, d).unwrap())
        .collect();
    expected.sort();

    // A repeated name is taken once, in any input order, and the result is sorted.
    let started = Instant::now();
    let guards = acquire_all(
        &fx.locks,
        &[&c, &a, &b, &a, &c],
        Mode::Exclusive,
        Instant::now() + Duration::from_secs(10),
    )
    .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "waited out the deadline"
    );
    let got: Vec<PathBuf> = guards.iter().map(|g| g.path().to_path_buf()).collect();
    assert_eq!(got, expected);
    drop(guards);

    // All or nothing: hold the lock that sorts last, so the others are taken first.
    let last_dir = [&a, &b, &c]
        .into_iter()
        .find(|d| lock_path(&fx.locks, d).unwrap() == *expected.last().unwrap())
        .unwrap();
    let held = acquire(&fx.locks, last_dir, Mode::Exclusive, far()).unwrap();
    let err = acquire_all(&fx.locks, &[&a, &b, &c], Mode::Exclusive, soon(300)).unwrap_err();
    assert_eq!(err.code, Code::Busy);
    for d in [&a, &b, &c] {
        if d != last_dir {
            acquire(&fx.locks, d, Mode::Exclusive, soon(2000)).unwrap();
        }
    }
    drop(held);
}

#[test]
fn crashed_holder_leaves_a_harmless_file() {
    let fx = fixture();
    let dir = fx.ws1.join("default");
    let mut holder = Holder::spawn(&fx.locks, &dir, "exclusive");
    // Held by another process: bounded Busy.
    assert_eq!(
        acquire(&fx.locks, &dir, Mode::Exclusive, soon(200))
            .unwrap_err()
            .code,
        Code::Busy
    );
    holder.child.kill().unwrap();
    holder.child.wait().unwrap();
    let guard = acquire(&fx.locks, &dir, Mode::Exclusive, far()).unwrap();
    assert!(guard.path().exists());
}

#[cfg(unix)]
mod unlink {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    #[cfg(target_os = "linux")]
    use std::sync::mpsc;
    use std::sync::Arc;

    /// The number of this process's open file descriptors that name `path`.
    #[cfg(target_os = "linux")]
    fn open_count(path: &Path) -> usize {
        fs::read_dir("/proc/self/fd")
            .unwrap()
            .filter_map(|e| fs::read_link(e.ok()?.path()).ok())
            .filter(|target| target == path)
            .count()
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn unlink_under_lock_makes_waiters_retry() {
        let fx = fixture();
        let dir = fx.ws1.join("default");
        let a = acquire(&fx.locks, &dir, Mode::Exclusive, far()).unwrap();
        let path = a.path().to_path_buf();
        assert_eq!(open_count(&path), 1);

        // C starts waiting on the file A holds; the condition is a second open.
        let (c_tx, c_rx) = mpsc::channel();
        let c = {
            let (locks, dir) = (fx.locks.clone(), dir.clone());
            std::thread::spawn(move || {
                let guard = acquire(
                    &locks,
                    &dir,
                    Mode::Exclusive,
                    Instant::now() + Duration::from_secs(10),
                )
                .unwrap();
                let at = Instant::now();
                c_tx.send(()).unwrap();
                (guard, at)
            })
        };
        let seen = Instant::now();
        while open_count(&path) < 2 {
            assert!(
                seen.elapsed() < Duration::from_secs(10),
                "C never opened the file"
            );
            std::thread::yield_now();
        }
        assert!(c_rx.try_recv().is_err(), "C returned while A held the lock");

        // A unlinks the file while still holding the lock, then D creates a new one.
        fs::remove_file(a.path()).unwrap();
        let (ready_tx, ready_rx) = mpsc::channel();
        let d = {
            let (locks, dir) = (fx.locks.clone(), dir.clone());
            std::thread::spawn(move || {
                let guard = acquire(
                    &locks,
                    &dir,
                    Mode::Exclusive,
                    Instant::now() + Duration::from_secs(10),
                )
                .unwrap();
                ready_tx.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(700));
                let released = Instant::now();
                drop(guard);
                released
            })
        };
        ready_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        drop(a);

        let d_released = d.join().unwrap();
        let (c_guard, c_acquired) = c.join().unwrap();
        assert!(
            c_acquired >= d_released,
            "C got a lock on the unlinked file while D held the new one"
        );
        // C holds the file now at the path, so no one else can take it.
        assert_eq!(c_guard.path(), path);
        assert!(path.exists());
        assert_eq!(
            acquire(&fx.locks, &dir, Mode::Exclusive, soon(200))
                .unwrap_err()
                .code,
            Code::Busy
        );
    }

    #[test]
    fn removers_under_lock_never_overlap() {
        let fx = fixture();
        let dir = fx.ws1.join("default");
        let inside = Arc::new(AtomicUsize::new(0));
        let threads: Vec<_> = (0..3)
            .map(|_| {
                let (locks, dir, inside) = (fx.locks.clone(), dir.clone(), Arc::clone(&inside));
                std::thread::spawn(move || {
                    for _ in 0..200 {
                        let guard = acquire(&locks, &dir, Mode::Exclusive, far()).unwrap();
                        assert_eq!(
                            inside.fetch_add(1, Ordering::SeqCst),
                            0,
                            "two holders at once"
                        );
                        std::thread::sleep(Duration::from_millis(1));
                        inside.fetch_sub(1, Ordering::SeqCst);
                        guard.remove_file();
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
    }
}

#[test]
fn remove_file_deletes_the_file_under_the_lock() {
    let fx = fixture();
    let dir = fx.ws1.join("default");
    let guard = acquire(&fx.locks, &dir, Mode::Exclusive, far()).unwrap();
    let path = guard.path().to_path_buf();
    assert!(path.exists());
    guard.remove_file();
    assert!(!path.exists());
    // The next acquirer creates it afresh.
    let again = acquire(&fx.locks, &dir, Mode::Exclusive, far()).unwrap();
    assert!(again.path().exists());
}

#[cfg(unix)]
#[test]
fn mode_is_0600() {
    use std::os::unix::fs::PermissionsExt;
    let fx = fixture();
    let guard = acquire(&fx.locks, &fx.ws1.join("default"), Mode::Shared, far()).unwrap();
    let mode = fs::metadata(guard.path()).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[cfg(windows)]
#[test]
fn windows_open_lock_file_cannot_be_deleted() {
    let fx = fixture();
    let dir = fx.ws1.join("default");
    let guard = acquire(&fx.locks, &dir, Mode::Exclusive, far()).unwrap();
    assert!(fs::remove_file(guard.path()).is_err());
    assert!(guard.path().exists());
    drop(guard);

    let one = acquire(&fx.locks, &dir, Mode::Shared, far()).unwrap();
    let two = acquire(&fx.locks, &dir, Mode::Shared, far()).unwrap();
    let path = two.path().to_path_buf();
    // The first closes its handle and fails to delete, which is ignored.
    one.remove_file();
    assert!(path.exists());
    assert_eq!(
        acquire(&fx.locks, &dir, Mode::Exclusive, soon(200))
            .unwrap_err()
            .code,
        Code::Busy
    );
    drop(two);
}

/// Capstone r4, SC-1: a shared guard that is asked to remove the file must not
/// unlink it, or an exclusive acquirer creates a new file and enters beside the
/// other shared holder.
#[test]
fn removing_through_a_shared_guard_keeps_the_exclusion() {
    let f = fixture();
    let s1 = acquire(&f.locks, &f.ws1, Mode::Shared, far()).unwrap();
    let s2 = acquire(&f.locks, &f.ws1, Mode::Shared, far()).unwrap();
    let path = s1.path().to_path_buf();
    s1.remove_file();
    assert!(path.exists(), "a shared guard must leave the file in place");
    let err = acquire(&f.locks, &f.ws1, Mode::Exclusive, soon(100)).unwrap_err();
    assert_eq!(err.code, Code::Busy, "{err}");
    drop(s2);
    acquire(&f.locks, &f.ws1, Mode::Exclusive, far()).unwrap();
}

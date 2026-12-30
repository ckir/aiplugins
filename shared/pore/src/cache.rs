// Copyright 2026 Costas Kirgoussios
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Source-available software. It is NOT open source.
// Licensed under the PolyForm Noncommercial License 1.0.0 (LICENSE) together
// with the additional terms in LICENSE-ADDENDUM (evaluation grant,
// anti-circumvention). See both files at the repository root.

//! The life of a file-index cache directory (spec 6.3 and 6.6): atomic
//! creation, purge-and-rebuild on a configuration change, least-recently-used
//! eviction, sweeping of stale temporary and trash directories, and removal.
//!
//! Everything here acts only on direct children of `caches/` whose name is a
//! 32-character hash and that hold the marker file (the one exception is
//! opening a key whose directory lacks it, which rebuilds it) or, for the
//! sweep, on `<hash>.tmp-<nonce>` and `<hash>.trash-<nonce>` directories.

use std::collections::{BTreeSet, HashMap};
use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::common::write_atomic;
use crate::error::{Code, PoreError, Result};
use crate::layout::{Layout, Marker, MARKER_FILE};
use crate::lock::{acquire, acquire_all, lock_path, Guard, Mode};

/// How often a rename or removal that fails with a sharing violation is tried.
const ATTEMPTS: u32 = 5;
/// The pause after the first failed attempt; it doubles after each further one.
const BACKOFF: Duration = Duration::from_millis(20);
/// A temporary or trash directory younger than this is never swept.
const STALE_AFTER: Duration = Duration::from_secs(86_400);

/// What [`list`] reports for one cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheInfo {
    pub key: String,
    pub marker: Marker,
    pub bytes: u64,
}

/// A unique suffix for `<key>.tmp-<nonce>` and `<key>.trash-<nonce>`: the process
/// id, a nanosecond clock and a process-wide counter.
fn nonce() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("{:x}-{nanos:x}-{n:x}", std::process::id())
}

fn is_key(name: &str) -> bool {
    name.len() == 32 && name.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn check_key(key: &str) -> Result<()> {
    if is_key(key) {
        Ok(())
    } else {
        Err(PoreError::new(
            Code::BadArgument,
            format!("{key:?} is not a cache key"),
        ))
    }
}

/// `<hash>.tmp-<nonce>` or `<hash>.trash-<nonce>`.
fn is_scratch_name(name: &str) -> bool {
    let Some((stem, rest)) = name.split_once('.') else {
        return false;
    };
    is_key(stem)
        && rest
            .strip_prefix("tmp-")
            .or_else(|| rest.strip_prefix("trash-"))
            .is_some_and(|n| !n.is_empty())
}

pub(crate) fn read_marker(dir: &Path) -> Option<Marker> {
    let bytes = fs::read(dir.join(MARKER_FILE)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn has_marker(dir: &Path) -> bool {
    fs::symlink_metadata(dir.join(MARKER_FILE)).is_ok_and(|m| m.is_file())
}

/// The sum of the file lengths below `dir`; symlinks are not followed.
pub(crate) fn dir_size(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0;
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            total += dir_size(&entry.path());
        } else if let Ok(meta) = entry.metadata() {
            total += meta.len();
        }
    }
    total
}

fn is_transient(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::PermissionDenied | io::ErrorKind::ResourceBusy
    ) || (cfg!(windows) && e.raw_os_error() == Some(32))
}

/// Run `op`, retrying a sharing violation with a doubling back-off.
fn retry<T>(mut op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let mut delay = BACKOFF;
    let mut attempt = 1;
    loop {
        match op() {
            Err(e) if is_transient(&e) && attempt < ATTEMPTS => {
                std::thread::sleep(delay);
                delay *= 2;
                attempt += 1;
            }
            other => return other,
        }
    }
}

fn rename_error(e: &io::Error, from: &Path, to: &Path) -> PoreError {
    let code = if is_transient(e) {
        Code::Busy
    } else {
        Code::Internal
    };
    PoreError::new(
        code,
        format!("cannot rename {} to {}: {e}", from.display(), to.display()),
    )
}

/// Remove a directory (or a stray file) where it is, retrying a sharing violation.
fn remove_any(path: &Path) -> io::Result<()> {
    retry(|| match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    })
}

fn create_private_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(path)
    }
    #[cfg(not(unix))]
    {
        fs::DirBuilder::new().create(path)
    }
}

/// Take the exclusive lock of cache `key` and return it with the live directory,
/// which holds a valid marker equal to `marker`, and whether this call built it.
///
/// The lock is taken first, with the call's `deadline`, so the look at the
/// directory cannot race another creator. A directory whose marker equals
/// `marker` exactly is returned as it is. Anything else (missing, no marker, an
/// unreadable marker, any other schema version, any differing field) is rebuilt:
/// `populate` fills `<key>.tmp-<nonce>`, whose own lock is taken after the
/// final one, the marker is written there, the old directory (if any) is
/// renamed to `<key>.trash-<nonce>` and removed, and the temporary directory is
/// renamed to `<key>`. If `populate` or any step before the rename fails, the
/// temporary directory and its lock file are removed and the old directory, if
/// there was one, is left as it was; if the process dies, or `populate` panics,
/// only the temporary directory is left, for [`sweep`]. The caller must open the
/// live path afresh: an index handle opened inside the temporary directory keeps
/// the old path.
pub fn acquire_cache(
    layout: &Layout,
    key: &str,
    marker: &Marker,
    deadline: Instant,
    populate: &mut dyn FnMut(&Path) -> Result<()>,
) -> Result<(Guard, PathBuf, bool)> {
    check_key(key)?;
    let live = layout.caches.join(key);
    let guard = acquire(&layout.locks, &live, Mode::Exclusive, deadline)?;
    if read_marker(&live).as_ref() == Some(marker) {
        return Ok((guard, live, false));
    }

    let tmp = layout.caches.join(format!("{key}.tmp-{}", nonce()));
    let tmp_guard = acquire(&layout.locks, &tmp, Mode::Exclusive, deadline)?;
    let built = (|| -> Result<()> {
        create_private_dir(&tmp)
            .map_err(|e| PoreError::new(Code::Internal, format!("{}: {e}", tmp.display())))?;
        populate(&tmp)?;
        let bytes = serde_json::to_vec(marker)
            .map_err(|e| PoreError::new(Code::Internal, format!("cannot write the marker: {e}")))?;
        write_atomic(&tmp.join(MARKER_FILE), &bytes).map_err(|e| {
            PoreError::new(
                Code::Internal,
                format!("{}: {e}", tmp.join(MARKER_FILE).display()),
            )
        })?;
        if fs::symlink_metadata(&live).is_ok() {
            let trash = layout.caches.join(format!("{key}.trash-{}", nonce()));
            retry(|| fs::rename(&live, &trash)).map_err(|e| rename_error(&e, &live, &trash))?;
            // Best effort: what stays is swept like any stale trash.
            let _ = remove_any(&trash);
        }
        retry(|| fs::rename(&tmp, &live)).map_err(|e| rename_error(&e, &tmp, &live))
    })();
    match built {
        Ok(()) => {
            tmp_guard.remove_file();
            Ok((guard, live, true))
        }
        Err(e) => {
            let _ = fs::remove_dir_all(&tmp);
            tmp_guard.remove_file();
            Err(e)
        }
    }
}

/// Mark the cache in `dir` as just used: sets its marker file's modified time
/// to now, which is the recency that eviction orders by.
pub fn touch(dir: &Path) {
    if let Ok(file) = OpenOptions::new().write(true).open(dir.join(MARKER_FILE)) {
        let _ = file.set_modified(SystemTime::now());
    }
}

/// Remove cache `key` under its held exclusive `guard` and remove its lock file.
pub fn remove_dir(layout: &Layout, key: &str, guard: Guard) -> Result<()> {
    remove_dir_with(layout, key, guard, &|from, to| fs::rename(from, to))
}

/// [`remove_dir`] with the rename injected, so a test can simulate a Windows
/// sharing violation. Not part of the engine's interface.
///
/// Renames `<key>` to `<key>.trash-<nonce>` (5 attempts, a 20 ms back-off that
/// doubles; a sharing violation that outlasts them is `busy`, and the directory,
/// its lock file and the lock's release are all that is left), removes the trash
/// and then the lock file. A trash directory that cannot be removed is left for
/// the sweep; the live path is already gone.
#[doc(hidden)]
pub fn remove_dir_with(
    layout: &Layout,
    key: &str,
    guard: Guard,
    rename: &dyn Fn(&Path, &Path) -> io::Result<()>,
) -> Result<()> {
    check_key(key)?;
    let dir = layout.caches.join(key);
    if guard.path() != lock_path(&layout.locks, &dir)? {
        return Err(PoreError::new(
            Code::BadArgument,
            format!(
                "the lock {} does not guard cache {key}",
                guard.path().display()
            ),
        ));
    }
    let trash = layout.caches.join(format!("{key}.trash-{}", nonce()));
    match retry(|| rename(&dir, &trash)) {
        Ok(()) => {}
        // Already gone: only the lock file is left to remove.
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            guard.remove_file();
            return Ok(());
        }
        Err(e) => return Err(rename_error(&e, &dir, &trash)),
    }
    let _ = remove_any(&trash);
    guard.remove_file();
    Ok(())
}

/// A cache directory seen by [`scan`].
struct Seen {
    key: String,
    modified: SystemTime,
    bytes: u64,
}

/// Every direct child of `caches/` that is a real directory named by a hash and
/// holds a marker.
fn scan(layout: &Layout) -> Result<Vec<Seen>> {
    let entries = match fs::read_dir(&layout.caches) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(PoreError::new(
                Code::Internal,
                format!("{}: {e}", layout.caches.display()),
            ))
        }
    };
    let mut seen = Vec::new();
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !is_key(&name) || !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let path = entry.path();
        let Ok(modified) = fs::metadata(path.join(MARKER_FILE)).and_then(|m| m.modified()) else {
            continue;
        };
        let bytes = dir_size(&path);
        seen.push(Seen {
            key: name,
            modified,
            bytes,
        });
    }
    Ok(seen)
}

/// Remove least recently used caches (by marker modified time) until the total
/// size is within `budget`, never `keep` and never a directory whose lock is
/// held: each exclusive lock is tried once and a busy one skipped. A directory
/// is not exempt for being recent. Returns the number removed.
pub fn evict(layout: &Layout, budget: u64, keep: &str) -> Result<usize> {
    let mut seen = scan(layout)?;
    let mut total: u64 = seen.iter().map(|s| s.bytes).sum();
    seen.sort_by(|a, b| a.modified.cmp(&b.modified).then_with(|| a.key.cmp(&b.key)));
    let mut removed = 0;
    for entry in seen {
        if total <= budget {
            break;
        }
        if entry.key == keep {
            continue;
        }
        let dir = layout.caches.join(&entry.key);
        let guard = match acquire(&layout.locks, &dir, Mode::Exclusive, Instant::now()) {
            Ok(guard) => guard,
            Err(e) if e.code == Code::Busy => continue,
            Err(e) => return Err(e),
        };
        if !has_marker(&dir) {
            // Gone or replaced between the scan and the lock. The exclusive
            // lock is held, so its file goes too (it was created by `acquire`
            // if the cache had vanished), and a vanished cache no longer counts
            // against the budget (capstone r4, SC-2).
            guard.remove_file();
            if !dir.exists() {
                total = total.saturating_sub(entry.bytes);
            }
            continue;
        }
        match remove_dir(layout, &entry.key, guard) {
            Ok(()) => {
                total = total.saturating_sub(entry.bytes);
                removed += 1;
            }
            Err(e) if e.code == Code::Busy => {}
            Err(e) => return Err(e),
        }
    }
    Ok(removed)
}

/// Remove stale `<hash>.tmp-<nonce>` and `<hash>.trash-<nonce>` directories and
/// their lock files; see [`sweep_at`].
pub fn sweep(layout: &Layout) -> Result<usize> {
    sweep_at(layout, SystemTime::now())
}

/// [`sweep`] as of `now`, so a test can age directories without backdating them.
/// Not part of the engine's interface.
///
/// A directory is swept when it is older than a day at `now` and the exclusive
/// lock named by its own path can be taken (tried once); its lock file goes with
/// it. Nothing else in `caches/` is touched. Returns the number removed.
#[doc(hidden)]
pub fn sweep_at(layout: &Layout, now: SystemTime) -> Result<usize> {
    let entries = match fs::read_dir(&layout.caches) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => {
            return Err(PoreError::new(
                Code::Internal,
                format!("{}: {e}", layout.caches.display()),
            ))
        }
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !is_scratch_name(&name) || !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let Ok(modified) = entry.metadata().and_then(|m| m.modified()) else {
            continue;
        };
        if now.duration_since(modified).unwrap_or(Duration::ZERO) <= STALE_AFTER {
            continue;
        }
        let path = entry.path();
        let guard = match acquire(&layout.locks, &path, Mode::Exclusive, Instant::now()) {
            Ok(guard) => guard,
            Err(e) if e.code == Code::Busy => continue,
            Err(e) => return Err(e),
        };
        if remove_any(&path).is_ok() {
            guard.remove_file();
            removed += 1;
        }
    }
    Ok(removed)
}

/// Every cache (marker-bearing hash directory) with its marker and size, by key.
/// Temporary and trash directories and marker-less directories are skipped.
pub fn list(layout: &Layout) -> Result<Vec<CacheInfo>> {
    let mut infos: Vec<CacheInfo> = scan(layout)?
        .into_iter()
        .filter_map(|seen| {
            let marker = read_marker(&layout.caches.join(&seen.key))?;
            Some(CacheInfo {
                key: seen.key,
                marker,
                bytes: seen.bytes,
            })
        })
        .collect();
    infos.sort_by(|a, b| a.key.cmp(&b.key));
    Ok(infos)
}

/// Remove the caches `keys` under their exclusive locks, taken together in
/// sorted lock-name order: if any is busy by `deadline`, none is removed.
/// A key with no marker-bearing directory is skipped. Returns the number removed.
pub fn clear(layout: &Layout, keys: &[String], deadline: Instant) -> Result<usize> {
    for key in keys {
        check_key(key)?;
    }
    let unique: BTreeSet<&str> = keys.iter().map(String::as_str).collect();
    let dirs: Vec<PathBuf> = unique.iter().map(|key| layout.caches.join(key)).collect();
    let dir_refs: Vec<&Path> = dirs.iter().map(PathBuf::as_path).collect();
    let guards = acquire_all(&layout.locks, &dir_refs, Mode::Exclusive, deadline)?;
    let mut key_of_lock: HashMap<PathBuf, &str> = HashMap::new();
    for (key, dir) in unique.iter().zip(&dirs) {
        key_of_lock.insert(lock_path(&layout.locks, dir)?, key);
    }
    let mut removed = 0;
    for guard in guards {
        let Some(key) = key_of_lock.get(guard.path()) else {
            continue;
        };
        if !has_marker(&layout.caches.join(key)) {
            // Nothing to clear; do not leave the lock file `acquire_all` created.
            guard.remove_file();
            continue;
        }
        remove_dir(layout, key, guard)?;
        removed += 1;
    }
    Ok(removed)
}

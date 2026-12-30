// Copyright 2026 Costas Kirgoussios
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Source-available software. It is NOT open source.
// Licensed under the PolyForm Noncommercial License 1.0.0 (LICENSE) together
// with the additional terms in LICENSE-ADDENDUM (evaluation grant,
// anti-circumvention). See both files at the repository root.

//! Lock files (spec 6.3 creation and removal, 6.6).
//!
//! Every cache directory and collection has a lock file in a separate tree,
//! named by a hash of the directory's canonical parent and its own name, so
//! the name exists before the directory does. Every acquisition is a try-lock
//! retried until a deadline and then fails with `busy`; nothing blocks without
//! a bound. A crashed holder's lock is released by the operating system and
//! leaves only an empty file.
//!
//! A lock file is removed only by a holder, while it holds the lock. On Unix
//! every acquirer compares the file it holds with the file now at the path and
//! starts again if they differ, so an unlinked lock never grants exclusion. On
//! Windows the file is opened without `FILE_SHARE_DELETE`, so an open lock
//! file cannot be deleted at all and no such check is needed.

use std::ffi::OsStr;
use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::error::{Code, PoreError, Result};

/// How long to sleep between two attempts to take a held lock.
const POLL: Duration = Duration::from_millis(5);

/// `FILE_SHARE_READ | FILE_SHARE_WRITE`; deliberately no `FILE_SHARE_DELETE`.
#[cfg(windows)]
const SHARE_READ_WRITE: u32 = 0x1 | 0x2;

/// Whether a lock admits other holders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Shared,
    Exclusive,
}

/// A held lock. Dropping it closes the file, which releases the lock.
#[derive(Debug)]
pub struct Guard {
    file: File,
    path: PathBuf,
    mode: Mode,
}

impl Guard {
    /// The lock file this guard holds.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Remove the lock file while the lock is held, then release the lock.
    ///
    /// On Unix the file is unlinked first and closed after, so no other
    /// acquirer can slip in between; one that already holds the old file
    /// notices the difference and starts again. On Windows the handle is
    /// closed first, because an open file cannot be deleted, and a failed
    /// delete (another process has it open) is ignored and leaves an empty
    /// file. Any failure to delete leaves an empty file, which is harmless.
    ///
    /// A shared guard only releases its lock and never deletes the file: other
    /// shared holders keep their lock on the old inode, and a deleted file lets
    /// an exclusive acquirer create a new one and enter beside them (capstone r4,
    /// SC-1).
    pub fn remove_file(self) {
        let Guard { file, path, mode } = self;
        if mode == Mode::Shared {
            return;
        }
        if cfg!(windows) {
            drop(file);
            let _ = std::fs::remove_file(&path);
        } else {
            let _ = std::fs::remove_file(&path);
            drop(file);
        }
    }
}

fn busy(path: &Path) -> PoreError {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    PoreError::new(Code::Busy, format!("lock {name} is held by another call"))
}

/// The bytes of an OS string, for hashing.
fn os_bytes(s: &OsStr) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        s.as_bytes().to_vec()
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        s.encode_wide().flat_map(u16::to_le_bytes).collect()
    }
}

/// The lock file of `dir`: `<locks_dir>/<hex sha256 of (canonical parent of dir,
/// then dir's file name)>.lock`. The parent must exist; `dir` itself need not.
pub fn lock_path(locks_dir: &Path, dir: &Path) -> Result<PathBuf> {
    let name = dir.file_name().ok_or_else(|| {
        PoreError::new(
            Code::BadArgument,
            format!("{} has no final component to lock", dir.display()),
        )
    })?;
    let parent = match dir.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let parent = std::fs::canonicalize(parent).map_err(|e| {
        let code = if e.kind() == std::io::ErrorKind::NotFound {
            Code::NotFound
        } else {
            Code::Internal
        };
        PoreError::new(code, format!("{}: {e}", parent.display()))
    })?;
    let mut hasher = Sha256::new();
    hasher.update(os_bytes(parent.as_os_str()));
    // A separator no path component can contain, so (a/b, c) and (a, b/c) differ.
    hasher.update([0u8]);
    hasher.update(os_bytes(name));
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64 + 5);
    for byte in digest.iter() {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex.push_str(".lock");
    Ok(locks_dir.join(hex))
}

fn ensure_locks_dir(locks_dir: &Path) -> Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(locks_dir)
        .map_err(|e| PoreError::new(Code::Internal, format!("{}: {e}", locks_dir.display())))
}

fn open_lock_file(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(SHARE_READ_WRITE);
    }
    options.open(path)
}

/// Whether an open failed only because another party is deleting the file.
///
/// On Windows a remover opens the file with DELETE access, so an opener whose
/// share mode omits `FILE_SHARE_DELETE` (ours, by design) can get
/// `ERROR_SHARING_VIOLATION` (32) while the delete runs, and a file in the
/// delete-pending state answers `ERROR_ACCESS_DENIED` (5). Both pass once the
/// remover is done, so they are waited out like a held lock. Never true elsewhere.
fn is_transient_open_error(e: &std::io::Error) -> bool {
    cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 5))
}

/// Whether the held file is the file now at `path`. A path that is gone counts
/// as a difference, never as an error.
#[cfg(unix)]
fn same_file(file: &File, path: &Path) -> Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let held = file.metadata()?;
    match std::fs::metadata(path) {
        Ok(now) => Ok(now.dev() == held.dev() && now.ino() == held.ino()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(PoreError::new(
            Code::Internal,
            format!("{}: {e}", path.display()),
        )),
    }
}

fn acquire_path(locks_dir: &Path, path: &Path, mode: Mode, deadline: Instant) -> Result<Guard> {
    ensure_locks_dir(locks_dir)?;
    loop {
        let file = match open_lock_file(path) {
            Ok(file) => file,
            Err(e) if is_transient_open_error(&e) => {
                let now = Instant::now();
                if now >= deadline {
                    return Err(busy(path));
                }
                std::thread::sleep(POLL.min(deadline - now));
                continue;
            }
            Err(e) => {
                return Err(PoreError::new(
                    Code::Internal,
                    format!("{}: {e}", path.display()),
                ));
            }
        };
        loop {
            let attempt = match mode {
                Mode::Shared => file.try_lock_shared(),
                Mode::Exclusive => file.try_lock(),
            };
            match attempt {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) => {
                    let now = Instant::now();
                    if now >= deadline {
                        return Err(busy(path));
                    }
                    std::thread::sleep(POLL.min(deadline - now));
                }
                Err(TryLockError::Error(e)) => {
                    return Err(PoreError::new(
                        Code::Internal,
                        format!("{}: {e}", path.display()),
                    ));
                }
            }
        }
        #[cfg(unix)]
        if !same_file(&file, path)? {
            // Unlinked (or replaced) while we waited: the lock we hold guards
            // nothing. Release it and start again from the open.
            drop(file);
            if Instant::now() >= deadline {
                return Err(busy(path));
            }
            continue;
        }
        return Ok(Guard {
            file,
            path: path.to_path_buf(),
            mode,
        });
    }
}

/// Take the lock of `dir`, creating its lock file, retrying until `deadline`
/// and then failing with `busy`. At least one attempt is made even when the
/// deadline has passed.
pub fn acquire(locks_dir: &Path, dir: &Path, mode: Mode, deadline: Instant) -> Result<Guard> {
    let path = lock_path(locks_dir, dir)?;
    acquire_path(locks_dir, &path, mode, deadline)
}

/// Take the locks of several directories in sorted lock-name order, a name that
/// occurs twice only once. If any is busy (or fails), every lock already taken
/// is released and the error is returned. The result holds one guard per
/// distinct lock name, in sorted lock-name order; callers never rely on the
/// order of `dirs`.
pub fn acquire_all(
    locks_dir: &Path,
    dirs: &[&Path],
    mode: Mode,
    deadline: Instant,
) -> Result<Vec<Guard>> {
    let mut paths = dirs
        .iter()
        .map(|dir| lock_path(locks_dir, dir))
        .collect::<Result<Vec<_>>>()?;
    // Every name is `<hex>.lock` in one directory, so path order is name order.
    paths.sort();
    paths.dedup();
    let mut guards = Vec::with_capacity(paths.len());
    for path in &paths {
        // On an error `guards` is dropped, which releases what was taken.
        guards.push(acquire_path(locks_dir, path, mode, deadline)?);
    }
    Ok(guards)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn sharing_violation_and_access_denied_are_transient_opens() {
        assert!(is_transient_open_error(&std::io::Error::from_raw_os_error(
            32
        )));
        assert!(is_transient_open_error(&std::io::Error::from_raw_os_error(
            5
        )));
        assert!(!is_transient_open_error(
            &std::io::Error::from_raw_os_error(2)
        ));
    }

    #[cfg(not(windows))]
    #[test]
    fn no_open_error_is_transient_off_windows() {
        for code in [32, 5, 2] {
            assert!(!is_transient_open_error(
                &std::io::Error::from_raw_os_error(code)
            ));
        }
    }
}

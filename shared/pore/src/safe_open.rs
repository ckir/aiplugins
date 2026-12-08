// Copyright 2026 Costas Kirgoussios
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Source-available software. It is NOT open source.
// Licensed under the PolyForm Noncommercial License 1.0.0 (LICENSE) together
// with the additional terms in LICENSE-ADDENDUM (evaluation grant,
// anti-circumvention). See both files at the repository root.

//! The beneath-root safe-open (spec 6.5): every file read goes through it.
//!
//! The path is resolved beneath a canonical root so that no component of it, not
//! only the last, can be a symlink, and the opened handle is checked itself
//! (regular file, size within the cap) before it is returned. The open never
//! blocks on a FIFO.
//!
//! Strategy by platform: Linux uses `openat2` with `RESOLVE_BENEATH |
//! RESOLVE_NO_SYMLINKS` and falls back to the component walk when the call
//! answers `ENOSYS` or `EPERM`; other Unix systems use the component walk with
//! no-follow `openat` calls. Those two close the symlink race. Windows uses std
//! only (no safe API opens relative to a directory handle) and refuses reparse
//! points by checking the chain of prefixes before and after the open; this
//! narrows the window and does not close it: a parent replaced by a junction
//! after the second check is not detected.

use std::ffi::OsStr;
use std::fs::File;
use std::path::{Component, Path};

/// Why a path did not pass the safe-open. Every variant means "treat as gone".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// Nothing is at the path.
    Missing,
    /// Not a regular file, or `rel` is not a plain relative path of normal components.
    NotRegular,
    /// A component of the path is a symlink (or, on Windows, a reparse point).
    Symlink,
    /// The file is longer than the cap; carries its real length.
    TooLarge(u64),
    /// Any other I/O failure.
    Io(std::io::ErrorKind),
}

/// An opened regular file whose length was read from the handle itself.
#[derive(Debug)]
pub struct SafeFile {
    pub file: File,
    pub len: u64,
}

/// Open `rel` beneath `root` for reading.
///
/// `root` is canonical. `rel` must be non-empty and made only of normal
/// components: an empty path, a leading `.`, `..`, a root or a drive prefix is
/// refused with [`Refused::NotRegular`] (`Path::components` itself drops an
/// interior `.` and a trailing separator, and `rel` is always one the indexer
/// built, so neither occurs); on Windows so is a component that names a drive,
/// stream or DOS device (see `windows_component_ok`). No component of `rel` may be
/// a symlink, the last one must be a regular file, and the handle is checked
/// (regular, `len <= max_bytes`) before it is returned. On Unix the symlink
/// check is race-free; on Windows it narrows the window and does not close it
/// (a parent replaced by a junction after the second check of the chain is not
/// detected).
pub fn open_regular(
    root: &Path,
    rel: &Path,
    max_bytes: u64,
) -> std::result::Result<SafeFile, Refused> {
    let components = plain_components(rel)?;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        match imp::open_beneath(root, rel, max_bytes) {
            imp::Beneath::Done(result) => return result,
            imp::Beneath::Unavailable => {}
        }
    }
    walk(root, &components, max_bytes)
}

/// Whether `rel` beneath `root` passes the safe-open: open and `fstat` only, no
/// read (the query-time existence check of spec 6.5).
pub fn passes(root: &Path, rel: &Path, max_bytes: u64) -> bool {
    open_regular(root, rel, max_bytes).is_ok()
}

/// The component walk on its own, exposed so a test can compare it with the
/// platform's primary strategy. Not part of the engine's API.
#[doc(hidden)]
pub fn open_by_walk(
    root: &Path,
    rel: &Path,
    max_bytes: u64,
) -> std::result::Result<SafeFile, Refused> {
    let components = plain_components(rel)?;
    walk(root, &components, max_bytes)
}

/// The components of `rel`, or `NotRegular` when `rel` is empty or holds
/// anything but `Normal` components.
fn plain_components(rel: &Path) -> std::result::Result<Vec<&OsStr>, Refused> {
    let mut out = Vec::new();
    for component in rel.components() {
        match component {
            Component::Normal(name) => {
                #[cfg(windows)]
                if !windows_component_ok(name) {
                    return Err(Refused::NotRegular);
                }
                out.push(name);
            }
            _ => return Err(Refused::NotRegular),
        }
    }
    if out.is_empty() {
        return Err(Refused::NotRegular);
    }
    Ok(out)
}

/// Whether a path component is safe to join onto a Windows path: not a drive
/// prefix (`C:foo`, which `PathBuf::push` would treat as replacing the base), not
/// an alternate data stream (`x.txt:s`, `x.txt::$DATA`), no wildcard or other
/// reserved character, no control character, no trailing space or dot, and not a
/// reserved DOS device name (`NUL`, `nul.txt`, `COM1`, ...). It is not
/// cfg-gated so that Unix hosts can test it; it is only applied on Windows,
/// because a Unix file name may legitimately contain these characters.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn windows_component_ok(name: &OsStr) -> bool {
    const RESERVED: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    // Superscript digits are also device names on current Windows.
    const RESERVED_SUPERSCRIPT: [&str; 6] = [
        "COM\u{b9}",
        "COM\u{b2}",
        "COM\u{b3}",
        "LPT\u{b9}",
        "LPT\u{b2}",
        "LPT\u{b3}",
    ];
    let name = name.to_string_lossy();
    if name
        .chars()
        .any(|c| (c as u32) < 0x20 || matches!(c, ':' | '<' | '>' | '"' | '|' | '?' | '*'))
    {
        return false;
    }
    if name.ends_with(' ') || name.ends_with('.') {
        return false;
    }
    let stem = name.split('.').next().unwrap_or("").trim_end_matches(' ');
    let upper = stem.to_uppercase();
    !(RESERVED.contains(&upper.as_str()) || RESERVED_SUPERSCRIPT.contains(&upper.as_str()))
}

/// The checks on the opened handle, shared by every strategy.
fn finish(file: File, max_bytes: u64) -> std::result::Result<SafeFile, Refused> {
    let meta = file.metadata().map_err(|e| Refused::Io(e.kind()))?;
    // Windows: the opened final file is checked for a reparse point (a cloud
    // placeholder, or a link swapped in for the file itself). This says nothing
    // about the parents; `imp::walk_open` checks those, before and after the open.
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & imp::FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(Refused::Symlink);
        }
    }
    if !meta.is_file() {
        return Err(Refused::NotRegular);
    }
    let len = meta.len();
    if len > max_bytes {
        return Err(Refused::TooLarge(len));
    }
    Ok(SafeFile { file, len })
}

fn walk(
    root: &Path,
    components: &[&OsStr],
    max_bytes: u64,
) -> std::result::Result<SafeFile, Refused> {
    let file = imp::walk_open(root, components)?;
    finish(file, max_bytes)
}

#[cfg(unix)]
mod imp {
    use super::Refused;
    use rustix::fs::{Mode, OFlags};
    use rustix::io::Errno;
    use std::ffi::OsStr;
    use std::fs::File;
    use std::path::Path;

    /// The answer of the primary strategy.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    pub(super) enum Beneath {
        Done(std::result::Result<super::SafeFile, Refused>),
        /// `openat2` answered `ENOSYS` or `EPERM`: use the component walk.
        Unavailable,
    }

    /// An errno met while resolving a component of the path.
    fn component_error(err: Errno) -> Refused {
        match err {
            Errno::NOENT => Refused::Missing,
            // A symlink met under `O_NOFOLLOW` (`ELOOP`; `EMLINK` on the BSDs), a
            // symlink opened with `O_DIRECTORY | O_NOFOLLOW` (`ENOTDIR`), or an
            // escape from `RESOLVE_BENEATH` (`EXDEV`).
            Errno::LOOP | Errno::NOTDIR | Errno::MLINK | Errno::XDEV => Refused::Symlink,
            other => Refused::Io(std::io::Error::from(other).kind()),
        }
    }

    fn root_error(err: Errno) -> Refused {
        match err {
            Errno::NOENT => Refused::Missing,
            other => Refused::Io(std::io::Error::from(other).kind()),
        }
    }

    /// Open the root directory (descriptor close-on-exec).
    fn open_root(root: &Path) -> std::result::Result<rustix::fd::OwnedFd, Refused> {
        rustix::fs::open(
            root,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(root_error)
    }

    /// Linux: one `openat2` call, `RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS`.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    pub(super) fn open_beneath(root: &Path, rel: &Path, max_bytes: u64) -> Beneath {
        use super::finish;
        use rustix::fs::ResolveFlags;
        let dir = match open_root(root) {
            Ok(dir) => dir,
            Err(refused) => return Beneath::Done(Err(refused)),
        };
        let opened = rustix::fs::openat2(
            &dir,
            rel,
            OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS,
        );
        match opened {
            Ok(fd) => Beneath::Done(finish(File::from(fd), max_bytes)),
            Err(Errno::NOSYS | Errno::PERM) => Beneath::Unavailable,
            Err(err) => Beneath::Done(Err(component_error(err))),
        }
    }

    /// The component walk: the root directory is opened once, then each
    /// component is opened relative to the previous one with no-follow flags
    /// (`DIRECTORY` for all but the last, `NONBLOCK` for the last), keeping only
    /// the current directory descriptor.
    pub(super) fn walk_open(
        root: &Path,
        components: &[&OsStr],
    ) -> std::result::Result<File, Refused> {
        let Some((last, parents)) = components.split_last() else {
            return Err(Refused::NotRegular);
        };
        let mut dir = open_root(root)?;
        for name in parents {
            dir = rustix::fs::openat(
                &dir,
                *name,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(component_error)?;
        }
        let fd = rustix::fs::openat(
            &dir,
            *last,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(component_error)?;
        Ok(File::from(fd))
    }
}

#[cfg(windows)]
mod imp {
    use super::Refused;
    use std::ffi::OsStr;
    use std::fs::{File, OpenOptions};
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::path::{Path, PathBuf};

    pub(super) const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

    fn io_error(err: std::io::Error) -> Refused {
        match err.kind() {
            std::io::ErrorKind::NotFound => Refused::Missing,
            kind => Refused::Io(kind),
        }
    }

    /// Check every prefix of the path (the first component under the root
    /// through the last) with `symlink_metadata`, refusing a reparse point (this
    /// includes cloud placeholders) and a last component that is not a file.
    fn check_chain(root: &Path, components: &[&OsStr]) -> std::result::Result<PathBuf, Refused> {
        let mut path = root.to_path_buf();
        for (index, name) in components.iter().enumerate() {
            path.push(name);
            let meta = std::fs::symlink_metadata(&path).map_err(io_error)?;
            if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return Err(Refused::Symlink);
            }
            if index + 1 == components.len() && !meta.is_file() {
                return Err(Refused::NotRegular);
            }
        }
        Ok(path)
    }

    /// Check the chain, open the last component without following a reparse
    /// point, then check the chain again (`finish` also checks the opened file).
    ///
    /// std has no safe way to open relative to a directory handle or to read the
    /// final path of a handle, so on Windows this narrows the window and does not
    /// close it. A parent replaced by a junction before the second check is
    /// detected; a parent replaced after the second check is not.
    pub(super) fn walk_open(
        root: &Path,
        components: &[&OsStr],
    ) -> std::result::Result<File, Refused> {
        let path = check_chain(root, components)?;
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&path)
            .map_err(io_error)?;
        check_chain(root, components)?;
        Ok(file)
    }
}

#[cfg(test)]
mod tests {
    use super::windows_component_ok;
    use std::ffi::OsStr;

    #[test]
    fn windows_component_rules_refuse_drive_prefix_stream_and_device_names() {
        for bad in [
            "C:foo",
            "x.txt:s",
            "x.txt::$DATA",
            "a?b",
            "a*",
            "trail.",
            "trail ",
            "NUL",
            "nul.txt",
            "COM1",
            "lpt9.log",
        ] {
            assert!(!windows_component_ok(OsStr::new(bad)), "{bad:?}");
        }
        for good in [
            "ok.txt",
            ".hidden",
            "file.name.rs",
            "console",
            "nullable.txt",
        ] {
            assert!(windows_component_ok(OsStr::new(good)), "{good:?}");
        }
    }
}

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
//! no-follow `openat` calls; Windows uses std only and refuses reparse points.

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
/// components: an empty path, `.`, `..`, a root or a drive prefix is refused with
/// [`Refused::NotRegular`]. No component of `rel` may be a symlink, the last one
/// must be a regular file, and the handle is checked (regular, `len <=
/// max_bytes`) before it is returned.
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
            Component::Normal(name) => out.push(name),
            _ => return Err(Refused::NotRegular),
        }
    }
    if out.is_empty() {
        return Err(Refused::NotRegular);
    }
    Ok(out)
}

/// The checks on the opened handle, shared by every strategy.
fn finish(file: File, max_bytes: u64) -> std::result::Result<SafeFile, Refused> {
    let meta = file.metadata().map_err(|e| Refused::Io(e.kind()))?;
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
    use std::path::Path;

    pub(super) const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

    fn io_error(err: std::io::Error) -> Refused {
        match err.kind() {
            std::io::ErrorKind::NotFound => Refused::Missing,
            kind => Refused::Io(kind),
        }
    }

    /// Check every prefix of the path with `symlink_metadata`, refusing a reparse
    /// point (this includes cloud placeholders), then open the last component
    /// without following a reparse point. `finish` checks the opened handle
    /// again, which catches a swap between the check and the open.
    pub(super) fn walk_open(
        root: &Path,
        components: &[&OsStr],
    ) -> std::result::Result<File, Refused> {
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
        OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&path)
            .map_err(io_error)
    }
}

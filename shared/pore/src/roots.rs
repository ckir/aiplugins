// Copyright 2026 Costas Kirgoussios
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Source-available software. It is NOT open source.
// Licensed under the PolyForm Noncommercial License 1.0.0 (LICENSE) together
// with the additional terms in LICENSE-ADDENDUM (evaluation grant,
// anti-circumvention). See both files at the repository root.

//! Effective roots and `dir` selection (spec 6.1).

use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use crate::error::{Code, PoreError, Result};

/// The host the server runs under; only Antigravity changes the roots rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Host {
    Claude,
    Qwen,
    Agy,
    Opencode,
}

/// The sources the effective roots are chosen from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootsInput {
    /// The value of `PORE_DIR`, if it is set.
    pub pore_dir: Option<String>,
    /// The roots the client sent.
    pub client_roots: Vec<PathBuf>,
    /// The server's working directory, if it has one.
    pub cwd: Option<PathBuf>,
}

/// A selected root and a directory inside it, both canonical.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selected {
    pub root: PathBuf,
    pub dir: PathBuf,
}

fn canonical(path: &Path, what: &str) -> Result<PathBuf> {
    fs::canonicalize(path).map_err(|e| {
        let code = if e.kind() == io::ErrorKind::NotFound {
            Code::NotFound
        } else {
            Code::Internal
        };
        PoreError::new(code, format!("{what} {}: {e}", path.display()))
    })
}

/// `PORE_DIR` when set and not blank; it must then be an absolute existing
/// directory and never falls back (the model is `repo-tasks` `variable_dir`).
fn variable_dir(value: Option<&str>) -> Result<Option<PathBuf>> {
    match value {
        Some(v) if !v.trim().is_empty() => {
            let p = Path::new(v);
            if p.is_absolute() && p.is_dir() {
                Ok(Some(canonical(p, "PORE_DIR")?))
            } else {
                Err(PoreError::new(
                    Code::BadArgument,
                    format!(
                        "PORE_DIR must be an absolute path to an existing directory, got `{v}`"
                    ),
                ))
            }
        }
        _ => Ok(None),
    }
}

/// The effective roots, in order: `PORE_DIR`; else the client's roots; else the
/// working directory, except on Antigravity (whose working directory is the
/// plugin's folder). Each returned root is canonical.
pub fn effective_roots(host: Host, input: &RootsInput) -> Result<Vec<PathBuf>> {
    if let Some(root) = variable_dir(input.pore_dir.as_deref())? {
        return Ok(vec![root]);
    }
    if !input.client_roots.is_empty() {
        return input
            .client_roots
            .iter()
            .map(|p| canonical(p, "root"))
            .collect();
    }
    if host == Host::Agy {
        return Err(PoreError::new(
            Code::NoWorkspace,
            "no workspace: the client sent no roots; set PORE_DIR to the repository to search",
        ));
    }
    match &input.cwd {
        Some(cwd) => Ok(vec![canonical(cwd, "working directory")?]),
        None => Err(PoreError::new(
            Code::NoWorkspace,
            "no workspace: the client sent no roots and the working directory is unknown; set PORE_DIR",
        )),
    }
}

/// Choose the root and the directory a call works on. `None` selects the first
/// root; a relative `dir` is joined to the first root, never to the process
/// directory; the deepest root that contains the canonical path is the root.
pub fn select(roots: &[PathBuf], dir: Option<&str>) -> Result<Selected> {
    let first = roots.first().ok_or_else(|| {
        PoreError::new(
            Code::NoWorkspace,
            "no workspace: there are no roots; set PORE_DIR",
        )
    })?;
    let first = canonical(first, "root")?;
    let Some(dir) = dir else {
        return Ok(Selected {
            root: first.clone(),
            dir: first,
        });
    };
    let given = Path::new(dir);
    // Two forms are refused before the file system is touched, so that the
    // answer cannot depend on what exists:
    // - `..`. Resolving it walks real directories, so `/etc/passwd/../../<root>`
    //   and `/etc/missing/../../<root>` would answer differently and tell whether
    //   a path outside the roots exists (capstone r2, B1). A caller names the
    //   directory directly.
    // - `C:foo`, which is neither absolute nor relative on Windows: joining it
    //   replaces the first root and canonicalizing it reads the process directory
    //   of drive C, not the first root.
    // - `\other`, a root without a drive: joining it keeps only the drive of the
    //   first root and drops its directories (`std` `PathBuf::push`, a path "has a
    //   root but no prefix"). `has_root` is true only for an absolute path on Unix,
    //   so this never fires there.
    let drive_relative = !given.is_absolute()
        && (given.has_root() || matches!(given.components().next(), Some(Component::Prefix(_))));
    if drive_relative
        || given
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(PoreError::new(
            Code::OutsideRoots,
            format!(
                "dir `{dir}` is not accepted: it has `..` or a drive-relative prefix; \
                 name the directory directly"
            ),
        ));
    }
    let joined = if given.is_absolute() {
        given.to_path_buf()
    } else {
        first.join(given)
    };
    let (target, exists) = resolve(&joined);
    // The roots are canonicalized again so containment compares like with like;
    // a root that no longer exists simply cannot contain anything. Containment
    // is decided first, so the answer never depends on whether the path exists
    // and the messages echo the caller's own text, never the resolved target.
    let root = std::iter::once(first)
        .chain(
            roots
                .iter()
                .skip(1)
                .filter_map(|r| fs::canonicalize(r).ok()),
        )
        .filter(|r| target.starts_with(r))
        .max_by_key(|r| r.components().count());
    match root {
        Some(root) if exists => Ok(Selected { root, dir: target }),
        Some(_) => Err(PoreError::new(
            Code::NotFound,
            format!("dir `{dir}` does not exist"),
        )),
        None => Err(PoreError::new(
            Code::OutsideRoots,
            format!("dir `{dir}` is outside every root"),
        )),
    }
}

/// Resolve an absolute path component by component without failing on a
/// missing one: an existing component is replaced by its canonical form (which
/// follows symlinks); once a component is missing the rest is appended
/// lexically, and a link that cannot be resolved makes the whole path
/// unplaceable. `select` has already refused `..`. Returns the resolved path and
/// whether every component existed.
fn resolve(path: &Path) -> (PathBuf, bool) {
    let mut prefix = PathBuf::new();
    let mut exists = true;
    for c in path.components() {
        match c {
            // The prefix (a drive or a UNC share) starts the path; the root
            // directory that follows it extends the prefix instead of replacing
            // it. On Unix the root directory is the first component and the
            // buffer is empty, so the push is the same as an assignment.
            Component::Prefix(_) => {
                prefix = PathBuf::from(c.as_os_str());
            }
            Component::RootDir => {
                prefix.push(c.as_os_str());
            }
            Component::CurDir => {}
            // `select` refuses `..` before it calls this function, so it cannot
            // happen here; if it ever does, the path cannot be placed in a root.
            Component::ParentDir => return (PathBuf::new(), false),
            Component::Normal(name) => {
                let next = prefix.join(name);
                if exists && fs::symlink_metadata(&next).is_ok() {
                    match fs::canonicalize(&next) {
                        Ok(real) => {
                            prefix = real;
                            continue;
                        }
                        // A link that cannot be resolved (dangling, a loop, no
                        // permission) has no known target, so it cannot be placed
                        // inside a root. Returning an empty path makes it fall
                        // outside every root whether or not its target exists;
                        // otherwise a missing target would answer NotFound and an
                        // existing one OutsideRoots, which probes paths outside
                        // the roots through a link planted in the workspace.
                        Err(_) => return (PathBuf::new(), false),
                    }
                } else {
                    exists = false;
                }
                prefix = next;
            }
        }
    }
    (prefix, exists)
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::resolve;
    use std::path::{Path, PathBuf};

    /// The drive or share is kept; a path on a drive or share that does not
    /// exist resolves lexically under it (the bug resolved it against the
    /// current drive).
    #[test]
    fn the_prefix_is_kept_when_the_root_directory_follows() {
        for text in [
            r"Z:\pore-no-such-dir\sub",
            r"\\?\Z:\pore-no-such-dir\sub",
            r"\\pore-no-such-server\share\sub",
            r"\\?\UNC\pore-no-such-server\share\sub",
        ] {
            let (resolved, exists) = resolve(Path::new(text));
            assert_eq!(resolved, PathBuf::from(text), "{text}");
            assert!(!exists, "{text}");
        }
    }
}

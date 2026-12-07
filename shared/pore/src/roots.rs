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
use std::path::{Path, PathBuf};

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
    let joined = if given.is_absolute() {
        given.to_path_buf()
    } else {
        first.join(given)
    };
    let target = canonical(&joined, "dir")?;
    // The roots are canonicalized again so containment compares like with like;
    // a root that no longer exists simply cannot contain anything.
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
        Some(root) => Ok(Selected { root, dir: target }),
        None => Err(PoreError::new(
            Code::OutsideRoots,
            format!("{} is outside every root", target.display()),
        )),
    }
}

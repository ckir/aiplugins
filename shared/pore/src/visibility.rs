// Copyright 2026 Costas Kirgoussios
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Source-available software. It is NOT open source.
// Licensed under the PolyForm Noncommercial License 1.0.0 (LICENSE) together
// with the additional terms in LICENSE-ADDENDUM (evaluation grant,
// anti-circumvention). See both files at the repository root.

//! Walk rules, glob filter and root-chain visibility (spec 6.2).
//!
//! What is never indexed or read is decided here: hidden files, ignore-file
//! matches and symlinks are skipped by the walker, and a glob can only narrow
//! what the walker yields, never widen it.

use std::path::Path;

use ignore::overrides::{Override, OverrideBuilder};
use ignore::WalkBuilder;

use crate::error::{Code, PoreError, Result};

/// A glob filter over paths, used only as a matcher and never installed in a
/// walker (`ignore-0.4.34 src/overrides.rs:97-110`): a path passes unless the
/// matcher says `is_ignore()`. With include patterns present `Override`
/// marks an unmatched file as ignored and leaves directories alone; with only
/// `!` patterns nothing but the excluded paths is ignored.
#[derive(Debug, Clone)]
pub struct GlobFilter {
    matcher: Override,
}

/// The most glob patterns a call may carry.
pub const MAX_GLOB_PATTERNS: usize = 32;

/// The longest glob pattern accepted, in bytes. Compiling is linear in the
/// pattern text (measured: 200 KB took 2.2 s, 5000 short patterns 0.6 s in a debug
/// build) and happens in the caller's thread before any deadline applies, so the
/// text is bounded before it is compiled (capstone r3, BS-1).
pub const MAX_GLOB_BYTES: usize = 512;

impl GlobFilter {
    /// Build a filter from `patterns`, matched relative to `base`. An invalid
    /// pattern is `BadArgument` and the message names it; so is a list longer
    /// than [`MAX_GLOB_PATTERNS`] or a pattern longer than [`MAX_GLOB_BYTES`],
    /// without echoing the text.
    pub fn new(base: &Path, patterns: &[String]) -> Result<GlobFilter> {
        if patterns.len() > MAX_GLOB_PATTERNS {
            return Err(PoreError::new(
                Code::BadArgument,
                format!("more than {MAX_GLOB_PATTERNS} glob patterns"),
            ));
        }
        if patterns.iter().any(|p| p.len() > MAX_GLOB_BYTES) {
            return Err(PoreError::new(
                Code::BadArgument,
                format!("a glob pattern is longer than {MAX_GLOB_BYTES} bytes"),
            ));
        }
        let mut builder = OverrideBuilder::new(base);
        for pattern in patterns {
            builder.add(pattern).map_err(|e| {
                PoreError::new(
                    Code::BadArgument,
                    format!("invalid glob pattern {pattern:?}: {e}"),
                )
            })?;
        }
        let matcher = builder.build().map_err(|e| {
            PoreError::new(Code::BadArgument, format!("invalid glob patterns: {e}"))
        })?;
        Ok(GlobFilter { matcher })
    }

    /// Whether `path` passes the filter.
    pub fn passes(&self, path: &Path, is_dir: bool) -> bool {
        !self.matcher.matched(path, is_dir).is_ignore()
    }
}

/// Whether `walk_root` or any of its ancestors contains a `.git` (file or
/// directory, as `ignore-0.4.34 src/dir.rs:379`) or a `.jj` (`:383-385`).
/// It reads only whether those two names exist; it opens no file.
///
/// The ancestors are those of the canonical path, because that is the chain
/// `ignore` itself walks (`add_parents` canonicalises the root,
/// `ignore-0.4.34 src/dir.rs:213`). The lexical ancestors of a symlinked or
/// relative root can name a repository that is not an ancestor of the real
/// directory, and a false `true` makes `ignore` drop every `.gitignore`
/// (`dir.rs:597-598`). A root that cannot be canonicalised gives `false`.
pub fn has_vcs_marker_at_or_above(walk_root: &Path) -> bool {
    let Ok(canonical) = std::fs::canonicalize(walk_root) else {
        return false;
    };
    canonical
        .ancestors()
        .any(|dir| dir.join(".git").metadata().is_ok() || dir.join(".jj").exists())
}

/// The walker every indexing and listing walk uses (decision 9). Hidden
/// files, ignore files (including parents') and symlinks are skipped. With a
/// VCS marker at or above the root, git rules are scoped to the repository
/// (`require_git(true)`, `dir.rs:590`); without one, ignore files still apply
/// (`require_git(false)`). No `overrides` and no `filter_entry` are installed:
/// the glob filter is applied by the caller, so it can only narrow.
pub fn walker(walk_root: &Path, threads: usize) -> WalkBuilder {
    let mut builder = WalkBuilder::new(walk_root);
    builder
        .hidden(true)
        .ignore(true)
        .git_global(true)
        .git_ignore(true)
        .git_exclude(true)
        .parents(true)
        .require_git(has_vcs_marker_at_or_above(walk_root))
        .follow_links(false)
        .threads(threads);
    builder
}

/// Require that `target` is visible to the same walker rules as the walk
/// from `selected_root`: every directory on the chain and the target itself
/// must be yielded. The root itself is never filtered (`walk.rs:1150-1152`),
/// so `target == selected_root` is `Ok`.
pub fn ensure_visible(selected_root: &Path, target: &Path) -> Result<()> {
    if target == selected_root {
        return Ok(());
    }
    let chain_target = target.to_path_buf();
    let walk = walker(selected_root, 1)
        .filter_entry(move |entry| chain_target.starts_with(entry.path()))
        .build();
    for entry in walk.flatten() {
        if entry.path() == target {
            return Ok(());
        }
    }
    Err(PoreError::new(
        Code::BadArgument,
        format!(
            "{} is hidden or ignored under {}",
            target.display(),
            selected_root.display()
        ),
    ))
}

// Copyright 2026 Costas Kirgoussios
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Source-available software. It is NOT open source.
// Licensed under the PolyForm Noncommercial License 1.0.0 (LICENSE) together
// with the additional terms in LICENSE-ADDENDUM (evaluation grant,
// anti-circumvention). See both files at the repository root.

//! Walk rules, glob filter and root-chain visibility (spec 6.2).
//!
//! What is never indexed or read is decided here: hidden files and git ignore-file
//! matches are skipped by the walker, and a glob can only narrow what the walker
//! yields, never widen it. The walker still YIELDS symlinks and special files (it
//! does not follow links into directories): the indexer keeps regular files only,
//! through the safe-open, and so must any other caller (capstone r5, finding 2).
//! `.ignore` files are not read: a whitelist line in one overrides a `.gitignore`
//! entry (capstone r5, BS-1).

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

/// Whether `entry` is a hidden entry below the walk root (a name that starts
/// with `.`). The walker refuses such an entry itself: `hidden(true)` alone is
/// overridden by a whitelist line in an ignore file (`!.env` in a `.gitignore` made
/// `ignore` yield `.env`, capstone r5 BS-1), and a file in the tree can carry that
/// line. The walk root itself is never hidden for this purpose.
fn is_hidden_entry(entry: &ignore::DirEntry) -> bool {
    entry.depth() > 0
        && (entry.file_name().as_encoded_bytes().first() == Some(&b'.')
            || has_hidden_attribute(entry))
}

/// The Windows hidden attribute, which `ignore` also treats as hidden
/// (`ignore-0.4.34 src/pathutil.rs:62-76`) and which a whitelist line overrides
/// just like a leading dot. Compile-checked only on this machine.
#[cfg(windows)]
fn has_hidden_attribute(entry: &ignore::DirEntry) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    entry
        .metadata()
        .is_ok_and(|m| m.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0)
}

#[cfg(not(windows))]
fn has_hidden_attribute(_entry: &ignore::DirEntry) -> bool {
    false
}

/// The walker every indexing and listing walk uses (decision 9). Hidden
/// files, ignore files (including parents') and symlinks are skipped. With a
/// VCS marker at or above the root, git rules are scoped to the repository
/// (`require_git(true)`, `dir.rs:590`); without one, ignore files still apply
/// (`require_git(false)`). No `overrides` are installed. The one `filter_entry` is
/// the hidden-name refusal; a caller that narrows further (the glob filter) uses
/// [`narrowed_walker`], never `filter_entry` on this builder, which would replace
/// the refusal.
pub fn walker(walk_root: &Path, threads: usize) -> WalkBuilder {
    narrowed_walker(walk_root, threads, |_| true)
}

/// [`walker`] whose entries must also pass `keep`, which can only narrow the set.
pub fn narrowed_walker(
    walk_root: &Path,
    threads: usize,
    keep: impl Fn(&ignore::DirEntry) -> bool + Send + Sync + 'static,
) -> WalkBuilder {
    let mut builder = WalkBuilder::new(walk_root);
    builder
        .hidden(true)
        // A `.ignore` whitelist line (`!secret.txt`) overrides `.gitignore`, so a file
        // in an untrusted tree could bring a gitignored file into the index.
        .ignore(false)
        .git_global(true)
        .git_ignore(true)
        .git_exclude(true)
        .parents(true)
        .require_git(has_vcs_marker_at_or_above(walk_root))
        .follow_links(false)
        .threads(threads)
        .filter_entry(move |entry| !is_hidden_entry(entry) && keep(entry));
    builder
}

/// Require that `target` is visible to the same walker rules as the walk
/// from `selected_root` (a symlink or special file passes too: the caller opens
/// through the safe-open): every directory on the chain and the target itself
/// must be yielded. The root itself is never filtered (`walk.rs:1150-1152`),
/// so `target == selected_root` is `Ok`.
pub fn ensure_visible(selected_root: &Path, target: &Path) -> Result<()> {
    if target == selected_root {
        return Ok(());
    }
    let chain_target = target.to_path_buf();
    let walk = narrowed_walker(selected_root, 1, move |entry| {
        chain_target.starts_with(entry.path())
    })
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

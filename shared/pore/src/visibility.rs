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

use std::path::{Path, PathBuf};

use ignore::gitignore::{Gitignore, GitignoreBuilder};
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

/// The nearest of `canonical` and its ancestors that contains a `.git` (file or
/// directory, as `ignore-0.4.34 src/dir.rs:379`) or a `.jj` (`:383-385`): the
/// root of the repository the walk is in. It reads only whether those two names
/// exist; it opens no file.
///
/// The ancestors are those of the canonical path, because that is the chain
/// `ignore` itself walks (`add_parents` canonicalises the root,
/// `ignore-0.4.34 src/dir.rs:213`). The lexical ancestors of a symlinked or
/// relative root can name a repository that is not an ancestor of the real
/// directory.
fn nearest_vcs_root(canonical: &Path) -> Option<&Path> {
    canonical
        .ancestors()
        .find(|dir| dir.join(".git").metadata().is_ok() || dir.join(".jj").exists())
}

/// Whether `walk_root` or any of its ancestors contains a `.git` or a `.jj`
/// (see [`nearest_vcs_root`]). A root that cannot be canonicalised gives `false`.
pub fn has_vcs_marker_at_or_above(walk_root: &Path) -> bool {
    std::fs::canonicalize(walk_root).is_ok_and(|canonical| nearest_vcs_root(&canonical).is_some())
}

/// The git ignore rules of the directories from the parent of the walk root up to
/// the repository root, and the repository's `info/exclude`, loaded once before
/// the walk (capstone r5, nested markers).
///
/// `ignore` would apply them itself with `parents(true)` and `require_git(true)`,
/// but then any `.git` or `.jj` entry below the root, even an empty file a tree
/// can ship, ends their scope (`ignore-0.4.34 src/dir.rs:374-386, 609-623`) and a
/// gitignored file below it is yielded. The walker therefore runs with
/// `require_git(false)`, which makes nested markers inert, and `parents(false)`,
/// which keeps the rules above the repository out; this struct stands in for the
/// parents inside the repository. Deeper rules win, then `info/exclude`, as in git.
struct AncestorIgnores {
    /// Canonical walk root; every path asked about is below it.
    root: PathBuf,
    /// Deepest first.
    matchers: Vec<Gitignore>,
    exclude: Option<Gitignore>,
    /// The user's global gitignore, rooted at the repository, lowest rank. The crate
    /// applies its own as well, anchored at the selected root (`current_dir`), but it
    /// does not know the directories above the walk root and ranks it below a `.gitignore`
    /// inside the walk; this one stands in for them (capstone r8, differential). A `!`
    /// line of a `.gitignore` inside the walk cannot undo it: over-exclusion.
    global: Gitignore,
    /// The walk root, or a directory between it and the repository root, is itself
    /// ignored by a shallower rule: git then ignores everything below it and no
    /// deeper `!` line can re-include a file (capstone r6, BS-1).
    blocked: bool,
}

impl AncestorIgnores {
    fn load(canonical_root: &Path, repo_root: &Path) -> AncestorIgnores {
        let mut matchers = Vec::new();
        if canonical_root != repo_root {
            for dir in canonical_root.ancestors().skip(1) {
                matchers.push(load_ignore_file(dir, &dir.join(".gitignore")));
                if dir == repo_root {
                    break;
                }
            }
        }
        let mut this = AncestorIgnores {
            root: canonical_root.to_path_buf(),
            matchers,
            exclude: git_exclude_file(repo_root).map(|file| load_ignore_file(repo_root, &file)),
            global: GitignoreBuilder::new(repo_root).build_global().0,
            blocked: false,
        };
        this.blocked = canonical_root
            .ancestors()
            .take_while(|dir| *dir != repo_root)
            .any(|dir| this.decide(dir, true) == Some(true));
        this
    }

    /// What the rules say about `path` itself: `Some(true)` ignored, `Some(false)`
    /// whitelisted, `None` silent. The deepest matcher that has an opinion wins,
    /// then `info/exclude`, then the global gitignore; a matcher rooted at `path` or below it has none.
    fn decide(&self, path: &Path, is_dir: bool) -> Option<bool> {
        for matcher in self
            .matchers
            .iter()
            .chain(self.exclude.iter())
            .chain(std::iter::once(&self.global))
        {
            if !path.starts_with(matcher.path()) || path == matcher.path() {
                continue;
            }
            let m = matcher.matched(path, is_dir);
            if m.is_ignore() {
                return Some(true);
            }
            if m.is_whitelist() {
                return Some(false);
            }
        }
        None
    }

    /// Whether git ignores `rel` (a path below the walk root). The directories
    /// between the walk root and `rel` were already refused by the walk itself, so
    /// only `rel`'s own level is decided here.
    fn ignores(&self, rel: &Path, is_dir: bool) -> bool {
        self.blocked || self.decide(&self.root.join(rel), is_dir) == Some(true)
    }
}

/// The patterns of `file` (a regular file only: a FIFO would block the open),
/// rooted at `dir`. A missing or unreadable file gives an empty matcher.
fn load_ignore_file(dir: &Path, file: &Path) -> Gitignore {
    let mut builder = GitignoreBuilder::new(dir);
    if file.metadata().is_ok_and(|m| m.is_file()) {
        let _ = builder.add(file);
    }
    builder.build().unwrap_or_else(|_| Gitignore::empty())
}

/// The `info/exclude` file of the repository at `repo_root`, resolved as
/// `ignore-0.4.34 src/dir.rs:1092-1136` does, except that a relative `gitdir:`
/// is taken relative to `repo_root` and a `.git` file without a `commondir` (a
/// submodule, `--separate-git-dir`) names the git directory itself, where git keeps
/// the file (capstone r7, BS-2 and BS-3).
fn git_exclude_file(repo_root: &Path) -> Option<PathBuf> {
    let dot_git = repo_root.join(".git");
    let meta = dot_git.metadata().ok()?;
    let common = if meta.is_dir() {
        dot_git
    } else {
        let text = read_regular(&dot_git)?;
        let gitdir = text.lines().next()?.strip_prefix("gitdir: ")?;
        let gitdir = repo_root.join(gitdir);
        // A linked worktree keeps `info/exclude` in its common directory; a
        // submodule or `--separate-git-dir` repository, which has no `commondir`,
        // keeps it in the git directory itself.
        match read_regular(&gitdir.join("commondir")) {
            Some(text) => gitdir.join(text.lines().next()?),
            None => gitdir,
        }
    };
    Some(common.join("info").join("exclude"))
}

/// The text of a regular file, `None` for anything else: a FIFO planted as `.git` or
/// `commondir` would block a plain read forever (capstone r8, CA-1).
fn read_regular(path: &Path) -> Option<String> {
    path.metadata().ok()?.is_file().then_some(())?;
    std::fs::read_to_string(path).ok()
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
/// files, git ignore files and symlinks are skipped. Git rules are scoped to the
/// repository the walk root is in (`nearest_vcs_root`) and nested `.git` or `.jj`
/// entries never end that scope: the builder uses `require_git(false)`, so the
/// crate treats them as inert, and `parents(false)` when a repository is found, so
/// rules above it stay out; the ancestors between the repository root and the walk
/// root are applied by [`AncestorIgnores`]. With no repository above the root,
/// `.gitignore` files of the parents apply as `parents(true)` does. No `overrides`
/// are installed. The one `filter_entry` is the hidden-name refusal; a caller that
/// narrows further (the glob filter) uses [`narrowed_walker`], never `filter_entry`
/// on this builder, which would replace the refusal.
pub fn walker(walk_root: &Path, threads: usize) -> WalkBuilder {
    narrowed_walker(walk_root, walk_root, threads, |_| true)
}

/// [`walker`] for a walk rooted at `walk_root` inside the selected root
/// `scope_root`, whose entries must also pass `keep`, which can only narrow the
/// set. The repository whose rules apply is found from `scope_root`, never from
/// `walk_root`: a `.git` or `.jj` that a tree plants at the directory a caller
/// selected would otherwise become the repository root and drop the real
/// repository's rules (capstone r7, CA-1).
pub fn narrowed_walker(
    scope_root: &Path,
    walk_root: &Path,
    threads: usize,
    keep: impl Fn(&ignore::DirEntry) -> bool + Send + Sync + 'static,
) -> WalkBuilder {
    let canonical = std::fs::canonicalize(walk_root).ok();
    let scope = std::fs::canonicalize(scope_root).ok();
    // The scope is the repository of `scope_root` when the walk is inside it, and
    // the walk root's own otherwise.
    let repo_root = match (&canonical, &scope) {
        (Some(walk), Some(scope)) if walk.starts_with(scope) => nearest_vcs_root(scope),
        (Some(walk), _) => nearest_vcs_root(walk),
        _ => None,
    };
    // `info/exclude` is read here, never by the crate (`git_exclude(false)`): the
    // crate reads the one of every `.git` below the root, resolves a relative
    // `gitdir:` against the process directory and misses a submodule's file. At the
    // repository root the file goes to the crate as an explicit ignore file, which
    // ranks below every `.gitignore` as git does, but also below the global
    // gitignore, which git ranks lower (the guard below drops what a global `!` line
    // would bring back; the converse over-excludes, README); below the root the ancestors'
    // `.gitignore` files and the file are applied by `AncestorIgnores`, in git's
    // order, and combined (AND) with the crate's walk of the subtree.
    let at_root = matches!((&canonical, repo_root), (Some(root), Some(repo)) if root == repo);
    let ancestors = match (&canonical, repo_root) {
        (Some(root), Some(repo)) if root != repo => Some(AncestorIgnores::load(root, repo)),
        _ => None,
    };
    // At the root, `info/exclude` is the crate's lowest-ranked explicit ignore file,
    // below the global gitignore (git ranks it above). The one case that is unsafe: a
    // global `!` line brings back a file `info/exclude` ignores. This guard drops it
    // (capstone r8, BS-1); the converse (a global rule that ignores a file `info/exclude`
    // re-includes) and a `.gitignore` `!` line in the same layout over-exclude, which is
    // the safe direction.
    let root_exclude = match (at_root, repo_root) {
        (true, Some(repo)) => git_exclude_file(repo).map(|file| {
            (
                load_ignore_file(walk_root, &file),
                GitignoreBuilder::new(walk_root).build_global().0,
                file,
            )
        }),
        _ => None,
    };
    let root_guard = root_exclude
        .as_ref()
        .map(|(exclude, global, _)| (exclude.clone(), global.clone()));
    let walk_root_owned = walk_root.to_path_buf();
    let mut builder = WalkBuilder::new(walk_root);
    // The crate's global matcher and explicit ignore files are anchored at its
    // current directory, which must be the root as the walker spells it (a symlinked
    // or relative root is not the canonical one, capstone r8, BS-2). A walk inside
    // the selected root is anchored at the selected root, so a global rule means the
    // same for `dir` and for no `dir` (capstone r9, CA-1).
    builder.current_dir(if walk_root.starts_with(scope_root) {
        scope_root
    } else {
        walk_root
    });
    builder
        .hidden(true)
        // A `.ignore` whitelist line (`!secret.txt`) overrides `.gitignore`, so a file
        // in an untrusted tree could bring a gitignored file into the index.
        .ignore(false)
        .git_global(true)
        .git_ignore(true)
        .git_exclude(false)
        .parents(repo_root.is_none())
        .require_git(false)
        .follow_links(false)
        .threads(threads)
        .filter_entry(move |entry| {
            !is_hidden_entry(entry)
                && keep(entry)
                && root_guard.as_ref().is_none_or(|(exclude, global)| {
                    let dir = entry.file_type().is_some_and(|t| t.is_dir());
                    entry.depth() == 0
                        || !(exclude.matched(entry.path(), dir).is_ignore()
                            && global.matched(entry.path(), dir).is_whitelist())
                })
                && ancestors.as_ref().is_none_or(|a| {
                    entry.depth() == 0
                        || entry
                            .path()
                            .strip_prefix(&walk_root_owned)
                            .is_ok_and(|rel| {
                                !a.ignores(rel, entry.file_type().is_some_and(|t| t.is_dir()))
                            })
                })
        });
    if let Some((_, _, file)) = root_exclude {
        if file.metadata().is_ok_and(|m| m.is_file()) {
            let _ = builder.add_ignore(file);
        }
    }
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
    let walk = narrowed_walker(selected_root, selected_root, 1, move |entry| {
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

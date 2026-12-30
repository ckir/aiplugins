// SPDX-License-Identifier: MIT

//! File-based full-text indexing.
//!
//! This module provides [`FileIndex`], which indexes the text contents of files
//! in a directory tree. Every read of a file at query time goes through the
//! beneath-root safe-open ([`crate::safe_open`]).
//!
//! # Key types
//! - [`FileIndex`] — the index handle, created via [`FileIndex::open`].
//! - [`FileIndexOptions`] — configuration for tokenization and the glob filter.
//! - [`FileSearchOptions`] — parameters controlling search result limits and format.
//! - [`FileMetadata`] — persisted metadata about when and how the index was built.
//! - [`FileHit`], [`SearchOutput`] and [`Line`] — search result structures.

use crate::common::create_index;
use crate::common::write_atomic;
use crate::common::IndexMetadata;
use crate::common::OpenMode;
use crate::common::METADATA_FILE;
use crate::common::{wipe, MetadataConfig};
use crate::error::{Code, PoreError, Result};
use crate::language::LanguageRef;
use crate::limits::Limits;
use crate::location;
use crate::location::DocResult;
use crate::safe_open;
use crate::visibility;

use chrono::DateTime;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::env;
use std::fmt::Display;
use std::fs;
use std::io::Read;
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Instant;
use tantivy::collector::DocSetCollector;
use tantivy::directory::error::LockError;
use tantivy::merge_policy::NoMergePolicy;
use tantivy::query::{AllQuery, Query};
use tantivy::snippet::{collapse_overlapped_ranges, Snippet};
use tantivy::{IndexWriter, ReloadPolicy, TantivyError, Term};

use tantivy::Index;

use tantivy::schema::{Document, Field, OwnedValue, Value};

/// Maps any displayable failure to `Code::Internal`.
pub(crate) fn internal(e: impl Display) -> PoreError {
    PoreError::new(Code::Internal, e.to_string())
}

/// Maps an I/O failure to `Code::NotFound` or `Code::Internal`.
fn io_error(e: &std::io::Error, what: &Path) -> PoreError {
    if e.kind() == std::io::ErrorKind::NotFound {
        PoreError::new(Code::NotFound, format!("{}: {e}", what.display()))
    } else {
        PoreError::new(Code::Internal, format!("{}: {e}", what.display()))
    }
}

#[derive(Debug)]
pub struct PoreFileEntry {
    filepath_field: Field,
    filepath_value: OwnedValue,
    contents_field: Field,
    contents_value: OwnedValue,
    modified_field: Field,
    modified_value: OwnedValue,
    ext_field: Field,
    ext_value: OwnedValue,
}

impl Document for PoreFileEntry {
    type Value<'a> = &'a OwnedValue;
    type FieldsValuesIter<'a> = std::array::IntoIter<(Field, &'a OwnedValue), 4>;

    fn iter_fields_and_values(&self) -> Self::FieldsValuesIter<'_> {
        [
            (self.filepath_field, &self.filepath_value),
            (self.contents_field, &self.contents_value),
            (self.modified_field, &self.modified_value),
            (self.ext_field, &self.ext_value),
        ]
        .into_iter()
    }
}

/// A file-based full-text index.
///
/// Holds a Tantivy [`Index`] along with the schema fields (`filepath`, `contents`)
/// and metadata about the indexed directory. Created via [`FileIndex::open`].
///
/// `root` is the canonical workspace root and `dir` the canonical directory
/// that is indexed, inside `root`. Stored `filepath` values and the `path` of a hit are
/// relative to `root`, also under a `dir`; a `glob` is relative to `dir`.
#[derive(Debug, Clone)]
pub struct FileIndex {
    meta: FileMetadata,
    /// Whether `pore_meta.json` of this configuration existed when the index was
    /// opened, or has been written since; an update that changes nothing writes
    /// nothing only when it did.
    meta_persisted: bool,
    cache_dir: Option<PathBuf>,
    root: PathBuf,
    /// `dir` relative to `root`; empty when they are the same directory.
    dir_rel: PathBuf,
    limits: Limits,
    index: Index,
    filepath: Field,
    contents: Field,
    modified: Field,
    ext: Field,
}

/// Configuration options for building a [`FileIndex`].
///
/// Part of the cache key and recorded in the index metadata: a change purges
/// and rebuilds the cache.
#[derive(Debug, Serialize, Deserialize, Clone, Eq, PartialEq)]
pub struct FileIndexOptions {
    /// Language used for stemming.
    pub language: LanguageRef,
    /// Include and `!` exclude patterns, applied as a filter at update time.
    pub glob: Vec<String>,
}

impl Default for FileIndexOptions {
    fn default() -> FileIndexOptions {
        FileIndexOptions {
            language: LanguageRef::English,
            glob: vec![],
        }
    }
}

/// Options that control search result formatting and limits.
#[derive(Debug, Clone)]
pub struct FileSearchOptions {
    /// Maximum number of results to return.
    pub limit: usize,
    /// Minimum score threshold (results at or below this are excluded).
    pub threshold: f32,
    /// When true, only file paths are returned without matching lines.
    pub filename_only: bool,
    /// When true, return a plain-text snippet instead of matching lines.
    pub snippets: bool,
    /// Group matching documents into buckets by this fast field instead of
    /// listing them. Only `ext` is accepted.
    pub aggregate: Option<String>,
}

impl Default for FileSearchOptions {
    fn default() -> Self {
        FileSearchOptions {
            limit: 20,
            threshold: 0.0,
            filename_only: false,
            snippets: false,
            aggregate: None,
        }
    }
}

/// Persisted metadata for a file index.
///
/// Tracks the index configuration, version, last update time, and the
/// directory that was indexed. Serialized to `pore_meta.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileMetadata {
    version: String,
    last_update: DateTime<Utc>,
    config: FileIndexOptions,
    for_dir: PathBuf,
    /// `for_dir` relative to the root the index was built for, `/`-joined (empty when they
    /// are the same). The stored `filepath` holds the path relative to that root, so an index
    /// is only valid for the root-relative position and the directory it was built at, which
    /// `open` and `open_existing` check against `for_dir` (absent in a cache that predates
    /// the field: read as empty).
    #[serde(default)]
    dir_rel: String,
}

impl MetadataConfig for FileIndexOptions {
    fn language(&self) -> LanguageRef {
        self.language
    }
}

impl FileMetadata {
    /// Creates new metadata for the given directory.
    ///
    /// The path is canonicalized to an absolute path.
    ///
    /// # Errors
    /// `Code::NotFound` when the directory does not exist, `Code::Internal` when a
    /// relative `for_dir` cannot be resolved because the current directory is
    /// unavailable or canonicalizing the path fails.
    pub fn new<P: AsRef<Path>>(config: FileIndexOptions, for_dir: P) -> Result<Self> {
        let path = for_dir.as_ref();
        let absolute = if path.is_absolute() {
            path.to_path_buf()
        } else {
            env::current_dir()
                .map_err(|e| io_error(&e, path))?
                .join(path)
        };
        Ok(FileMetadata {
            config,
            version: env!("CARGO_PKG_VERSION").to_string(),
            last_update: DateTime::<Utc>::from_naive_utc_and_offset(
                chrono::DateTime::<Utc>::UNIX_EPOCH.naive_utc(),
                Utc,
            ),
            for_dir: fs::canonicalize(&absolute).map_err(|e| io_error(&e, &absolute))?,
            dir_rel: String::new(),
        })
    }
}

/// A single matching line within a file.
#[derive(Debug, Clone, Serialize)]
pub struct Line {
    /// 1-based line number.
    pub number: u32,
    /// The line text (trailing newline stripped).
    pub text: String,
}

/// A relative path as `/`-joined components: the one form the index stores and a hit
/// returns, whatever the host separator. Only normal components are joined, so a Unix
/// name that holds a `\` keeps it. `None` for a name that is not UTF-8 or a path that is
/// not purely relative.
pub(crate) fn slash_join(path: &Path) -> Option<String> {
    let mut out = String::new();
    for component in path.components() {
        let std::path::Component::Normal(name) = component else {
            return None;
        };
        if !out.is_empty() {
            out.push('/');
        }
        out.push_str(name.to_str()?);
    }
    Some(out)
}

/// A single search result for a file.
///
/// Contains the path (relative to the workspace root), the relevance score, and
/// the match detail. By default the detail is [`Line`]s carrying 1-based line
/// numbers; when [`FileSearchOptions::snippets`] is set it is a plain-text
/// snippet with the match wrapped in `**` instead. Both are omitted when
/// [`FileSearchOptions::filename_only`] is true, and only one of the two is ever
/// populated. A regex or wildcard query has no terms, so such a hit has neither.
#[derive(Debug, Clone, Serialize)]
pub struct FileHit {
    /// Relative to the selected root, with `/` between components on every host, and
    /// the same string the index stores as `filepath`, under a `dir` too. A literal
    /// name, not a pattern: it is a `filepath:` value (with `"` and `\` escaped). It is
    /// not a safe `glob`: a `glob` is a gitignore-style pattern list relative to the
    /// `dir`, not to the root.
    pub path: String,
    pub score: f32,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lines: Vec<Line>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
}

/// The result of [`FileIndex::search`].
#[derive(Debug, Clone)]
pub struct SearchOutput {
    /// The hits, best first.
    pub hits: Vec<FileHit>,
    /// True when a surviving hit was left out for the `limit` or the output cap.
    pub truncated: bool,
}

/// One bucket of an aggregate result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Bucket {
    pub key: String,
    pub count: u64,
}

impl FileMetadata {
    /// Returns the directory that was indexed.
    #[must_use]
    pub fn for_dir(&self) -> &Path {
        &self.for_dir
    }
}

impl IndexMetadata<FileIndexOptions> for FileMetadata {
    fn config(&self) -> &FileIndexOptions {
        &self.config
    }
    fn version(&self) -> &str {
        &self.version
    }
    fn last_update(&self) -> &DateTime<Utc> {
        &self.last_update
    }
    fn set_last_update(&mut self, time: DateTime<Utc>) {
        self.last_update = time;
    }
}

/// The highlighted fragment of `snippet` as plain text, each match wrapped in `**`.
fn plain_snippet(snippet: &Snippet) -> String {
    let fragment = snippet.fragment();
    let mut out = String::with_capacity(fragment.len());
    let mut from = 0;
    for range in collapse_overlapped_ranges(snippet.highlighted()) {
        let (Some(before), Some(matched)) =
            (fragment.get(from..range.start), fragment.get(range.clone()))
        else {
            continue;
        };
        out.push_str(before);
        out.push_str("**");
        out.push_str(matched);
        out.push_str("**");
        from = range.end;
    }
    out.push_str(fragment.get(from..).unwrap_or_default());
    out
}

/// How [`FileIndex::update`] ends a writer it abandons. Only `Spec` is the
/// engine's behaviour; the two controls exist so a test can prove that its probe
/// sees what `Spec` prevents.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CancelStyle {
    /// `NoMergePolicy`, then `wait_merging_threads` on the same uncommitted writer.
    #[default]
    Spec,
    /// Control: no merge policy change, then `wait_merging_threads`.
    NoPolicyControl,
    /// Control: `rollback`, then `wait_merging_threads` on the replaced writer.
    RollbackControl,
}

/// What [`FileIndex::update`] needs from its caller.
pub struct UpdateControl<'a> {
    /// Re-index every file regardless of its modification time.
    pub rebuild: bool,
    /// The update fails with `Code::Timeout` once this instant has passed.
    pub deadline: Instant,
    /// The update fails with `Code::Timeout` once this flag is set.
    pub cancel: &'a AtomicBool,
    /// Called with the running count of files before each file is handled, from
    /// the walker threads. Test support.
    #[doc(hidden)]
    pub on_file: Option<&'a (dyn Fn(usize) + Sync)>,
    /// How an abandoned writer is ended. Test support.
    #[doc(hidden)]
    pub cancel_style: CancelStyle,
}

/// The outcome of [`FileIndex::update`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UpdateReport {
    /// Regular files the walk yielded (after hidden, ignore and glob rules).
    pub files_seen: usize,
    /// Documents added or replaced.
    pub indexed: usize,
    /// Documents deleted because their file is gone, refused or unreadable as text.
    pub removed: usize,
    /// Entries not indexed: refused by the safe-open, not valid UTF-8, unreadable
    /// or an unreadable directory.
    pub skipped: usize,
}

/// `Timeout` when the cancel flag is set or the deadline has passed.
fn interruption(ctl: &UpdateControl) -> Option<PoreError> {
    if ctl.cancel.load(Ordering::Acquire) {
        Some(PoreError::new(Code::Timeout, "the update was cancelled"))
    } else if Instant::now() >= ctl.deadline {
        Some(PoreError::new(
            Code::Timeout,
            "the update ran past its deadline",
        ))
    } else {
        None
    }
}

/// Ends a writer that will not be committed, the one teardown of every
/// uncommitted exit (spec 6.6).
///
/// Segments this writer already flushed have scheduled merges that a plain drop
/// would leave running (`index_writer.rs:807-815`), and ending the writer makes
/// each worker flush its buffered segment and schedule that too. `NoMergePolicy`
/// first stops any further merge; `wait_merging_threads` then joins the workers
/// and the merge threads of this same writer. The control styles exist for the
/// cancel probe only.
fn abandon(mut writer: IndexWriter<PoreFileEntry>, style: CancelStyle) {
    match style {
        CancelStyle::Spec => writer.set_merge_policy(Box::new(NoMergePolicy)),
        CancelStyle::NoPolicyControl => {}
        CancelStyle::RollbackControl => {
            // reason: the control arm only has to leave the old merges running; a failed rollback changes nothing the probe measures
            let _ = writer.rollback();
        }
    }
    // reason: the caller returns the error that made it abandon the writer; a second failure while joining adds nothing to report
    let _ = writer.wait_merging_threads();
}

impl FileIndex {
    /// Returns a reference to the underlying Tantivy index.
    #[must_use]
    pub fn index(&self) -> &Index {
        &self.index
    }
    /// Returns the schema field for file paths.
    #[must_use]
    pub fn filepath(&self) -> &Field {
        &self.filepath
    }
    /// Returns the schema field for file contents.
    #[must_use]
    pub fn contents(&self) -> &Field {
        &self.contents
    }
    /// Returns the schema field for file extensions.
    #[must_use]
    pub fn ext(&self) -> &Field {
        &self.ext
    }
    /// Returns the time of the last successful update (the epoch for a fresh index).
    #[must_use]
    pub fn last_update(&self) -> DateTime<Utc> {
        self.meta.last_update
    }
    /// Returns the number of documents in the last commit; 0 when the index
    /// cannot be read.
    #[must_use]
    pub fn doc_count(&self) -> u64 {
        self.manual_reader()
            .map(|reader| reader.searcher().num_docs())
            .unwrap_or(0)
    }

    /// A reader that never starts Tantivy's meta file watcher thread
    /// (`ReloadPolicy::Manual`): a handle must not leave a thread behind.
    fn manual_reader(&self) -> Result<tantivy::IndexReader> {
        self.index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()
            .map_err(internal)
    }

    /// Opens an existing index or creates a new one, for the update phase.
    ///
    /// If a persisted index exists at `cache_dir` with a matching config, it is
    /// reused. Otherwise a fresh index is created; an index that cannot be opened
    /// is wiped and rebuilt (`OpenMode::RebuildOnFailure`), so this is for
    /// file-index caches only. With `cache_dir` `None` the index lives in RAM.
    ///
    /// `root` and `dir` are canonical and `dir` is inside `root`.
    ///
    /// # Errors
    /// `Code::OutsideRoots` when `dir` is not inside `root`, `Code::NotFound`
    /// when `dir` is not a directory, otherwise `Code::Internal` or
    /// `Code::IndexIncompatible` when the index cannot be created or opened.
    pub fn open(
        root: &Path,
        dir: &Path,
        cache_dir: Option<&Path>,
        config: &FileIndexOptions,
        limits: &Limits,
    ) -> Result<Self> {
        Self::open_with(
            root,
            dir,
            cache_dir,
            config,
            limits,
            OpenMode::RebuildOnFailure,
        )
    }

    /// Opens an existing cache for reading and changes nothing on disk.
    ///
    /// A missing cache is `Code::NotFound`; a cache that cannot be opened, or
    /// whose metadata is missing, corrupt or written for another `config`, is
    /// `Code::IndexIncompatible`. Nothing is created, wiped or rewritten.
    ///
    /// # Errors
    /// As above, and `Code::OutsideRoots` when `dir` is not inside `root`.
    pub fn open_existing(
        root: &Path,
        dir: &Path,
        cache_dir: &Path,
        config: &FileIndexOptions,
        limits: &Limits,
    ) -> Result<Self> {
        Self::open_with(
            root,
            dir,
            Some(cache_dir),
            config,
            limits,
            OpenMode::ExistingOnly,
        )
    }

    fn open_with(
        root: &Path,
        dir: &Path,
        cache_dir: Option<&Path>,
        config: &FileIndexOptions,
        limits: &Limits,
        mode: OpenMode,
    ) -> Result<Self> {
        let dir_rel = dir
            .strip_prefix(root)
            .map_err(|_| {
                PoreError::new(
                    Code::OutsideRoots,
                    format!("{} is not inside {}", dir.display(), root.display()),
                )
            })?
            .to_path_buf();
        let dir_rel_slash = slash_join(&dir_rel).ok_or_else(|| {
            PoreError::new(
                Code::BadArgument,
                format!("dir {} is not valid UTF-8", dir.display()),
            )
        })?;
        if !dir.is_dir() {
            return Err(PoreError::new(
                Code::NotFound,
                format!("{} is not a directory", dir.display()),
            ));
        }
        // The stored `filepath` is the path relative to the root, so a cache built for another
        // root, or for another position of `dir` below it, holds paths that name other files.
        // The check reads the recorded position whatever the configuration (a cache whose
        // configuration differs has metadata `create_index` does not return, but documents of the
        // same form). An index with no readable metadata has no known position either. For both,
        // `open_existing` and a strict open refuse the cache; `open` empties it before anything
        // can be searched, and the next update indexes the tree again.
        let canonical_dir = fs::canonicalize(dir).map_err(|e| io_error(&e, dir))?;
        let recorded = cache_dir
            .and_then(|path| fs::read(path.join(METADATA_FILE)).ok())
            .and_then(|bytes| serde_json::from_slice::<FileMetadata>(&bytes).ok());
        let has_index = cache_dir.is_some_and(|path| path.join("meta.json").is_file());
        let not_for_this_position = match (&recorded, mode) {
            (Some(meta), _) => meta.dir_rel != dir_rel_slash || meta.for_dir != canonical_dir,
            // Reported below as an index with no usable metadata.
            (None, OpenMode::ExistingOnly) => false,
            (None, _) => has_index,
        };
        if not_for_this_position {
            match (mode, cache_dir) {
                (OpenMode::RebuildOnFailure, Some(path)) => wipe(path)?,
                _ => {
                    return Err(PoreError::new(
                        Code::IndexIncompatible,
                        format!(
                            "the index in {} was not built for this root and directory, or has no readable metadata",
                            cache_dir
                                .map(|p| p.display().to_string())
                                .unwrap_or_default()
                        ),
                    ));
                }
            }
        }
        let (meta_opt, index) = create_index::<FileMetadata, _, _, _, _>(
            cache_dir,
            config,
            "filepath",
            vec!["contents".to_string()],
            true,
            mode,
        )?;
        let meta_persisted = meta_opt.is_some();
        let meta = match (meta_opt, mode) {
            (Some(meta), _) => meta,
            (None, OpenMode::ExistingOnly) => {
                // Never fabricate metadata for an index that was not built for this
                // configuration: it would claim an update that never happened.
                return Err(PoreError::new(
                    Code::IndexIncompatible,
                    format!(
                        "the index in {} has no usable metadata for this configuration",
                        cache_dir
                            .map(|p| p.display().to_string())
                            .unwrap_or_default()
                    ),
                ));
            }
            (None, _) => {
                let mut meta = FileMetadata::new(config.clone(), dir)?;
                meta.dir_rel.clone_from(&dir_rel_slash);
                meta
            }
        };
        let field = |name: &str| {
            index
                .schema()
                .get_field(name)
                .map_err(|_| internal(format!("the index has no field named '{name}'")))
        };
        let filepath = field("filepath")?;
        let contents = field("contents")?;
        let modified = field("modified")?;
        let ext = field("ext")?;
        let cache_dir = match cache_dir {
            Some(path) => Some(fs::canonicalize(path).map_err(|e| io_error(&e, path))?),
            None => None,
        };
        Ok(Self {
            index,
            meta_persisted,
            cache_dir,
            root: root.to_path_buf(),
            dir_rel,
            limits: limits.clone(),
            meta,
            filepath,
            contents,
            modified,
            ext,
        })
    }

    /// Brings the index in line with the tree below `dir`.
    ///
    /// Walks with [`visibility::walker`] and the glob filter of the
    /// configuration, opens every regular file through the safe-open
    /// ([`safe_open::open_regular`]) and reads it as UTF-8 (a file that cannot
    /// be read as text is skipped). A file modified after the last update, or
    /// every file with `rebuild`, replaces its document (one writer, one commit).
    /// Afterwards the document of every indexed path that was not seen, or was
    /// refused by the safe-open, or could not be read as text, is deleted.
    ///
    /// The time taken before the walk becomes `last_update`, so a file edited
    /// during the walk is picked up by the next update. An update that finds
    /// nothing to index and nothing to remove, on an index whose metadata file
    /// exists, commits and writes nothing.
    ///
    /// Every exit that leaves the writer uncommitted (cancel, deadline, the
    /// file-count cap, an I/O error) first sets `NoMergePolicy` on the writer
    /// and then ends it with `wait_merging_threads`; `rollback` is never used
    /// (spec 6.6). A caller that gets `Code::Timeout` for a file cache purges
    /// the cache directory afterwards.
    ///
    /// # Errors
    /// `Code::Busy` when another Tantivy writer holds the index, `Code::Timeout`
    /// when the deadline passed or the cancel flag was set, `Code::TooLarge` when
    /// the walk found more than `max_files` files, `Code::Internal` otherwise.
    pub fn update(&mut self, ctl: &UpdateControl) -> Result<UpdateReport> {
        let walk_dir = self.root.join(&self.dir_rel);
        let filter = visibility::GlobFilter::new(&walk_dir, &self.meta.config.glob)?;
        let mut writer: IndexWriter<PoreFileEntry> = self
            .index
            .writer(self.limits.writer_bytes)
            .map_err(|e| match e {
                TantivyError::LockFailure(LockError::LockBusy, _) => PoreError::new(
                    Code::Busy,
                    "another process is writing to this index (its Tantivy writer lock is held)",
                ),
                other => internal(other),
            })?;
        let style = ctl.cancel_style;
        // Taken before the walk: a file edited during the walk has a later mtime
        // than this and is picked up by the next update.
        let started = Utc::now();

        // Read before the walk: a path with no document is changed whatever its
        // mtime says (a rename or a file that arrives with an old mtime).
        let (searcher, indexed_docs) = match self.indexed_docs() {
            Ok(docs) => docs,
            Err(e) => {
                abandon(writer, style);
                return Err(e);
            }
        };

        let outcome =
            self.walk_and_write(ctl, &walk_dir, filter, &writer, &searcher, &indexed_docs);
        let (live, mut report) = match outcome {
            Ok(done) => done,
            Err(e) => {
                abandon(writer, style);
                return Err(e);
            }
        };

        let removed = match self.remove_stale(&writer, &indexed_docs, &live) {
            Ok(removed) => removed,
            Err(e) => {
                abandon(writer, style);
                return Err(e);
            }
        };
        report.removed = removed;
        if let Some(e) = interruption(ctl) {
            abandon(writer, style);
            return Err(e);
        }

        if report.indexed == 0 && report.removed == 0 && !ctl.rebuild && self.meta_persisted {
            // Nothing changed: leave the cache byte-identical.
            return writer
                .wait_merging_threads()
                .map(|()| report)
                .map_err(internal);
        }
        if let Err(e) = writer.commit() {
            abandon(writer, style);
            return Err(internal(e));
        }
        if let Err(e) = writer.wait_merging_threads() {
            return Err(internal(e));
        }
        let mut meta = self.meta.clone();
        meta.last_update = started;
        if let Some(dir) = &self.cache_dir {
            let json = serde_json::to_vec(&meta).map_err(internal)?;
            let path = dir.join(METADATA_FILE);
            write_atomic(&path, &json).map_err(|e| io_error(&e, &path))?;
            self.meta_persisted = true;
        }
        self.meta = meta;
        Ok(report)
    }

    /// The parallel walk of [`FileIndex::update`]: adds the documents of the
    /// files that changed and returns the set of paths that are live (open and
    /// readable as text, or unchanged) together with the counts so far.
    fn walk_and_write(
        &self,
        ctl: &UpdateControl,
        walk_dir: &Path,
        filter: visibility::GlobFilter,
        writer: &IndexWriter<PoreFileEntry>,
        searcher: &tantivy::Searcher,
        indexed_docs: &HashMap<String, tantivy::DocAddress>,
    ) -> Result<(HashSet<String>, UpdateReport)> {
        let builder = visibility::narrowed_walker(
            &self.root,
            walk_dir,
            self.limits.walk_threads,
            move |entry| {
                // The walk root is never filtered.
                entry.depth() == 0
                    || filter.passes(
                        entry.path(),
                        entry.file_type().is_some_and(|ft| ft.is_dir()),
                    )
            },
        );
        let live: Mutex<HashSet<String>> = Mutex::new(HashSet::new());
        let first_error: Mutex<Option<PoreError>> = Mutex::new(None);
        let stop = AtomicBool::new(false);
        let files_seen = AtomicUsize::new(0);
        let indexed = AtomicUsize::new(0);
        let skipped = AtomicUsize::new(0);
        let fail = |e: PoreError| {
            if let Ok(mut slot) = first_error.lock() {
                slot.get_or_insert(e);
            }
            stop.store(true, Ordering::Release);
        };
        let last_update = self.meta.last_update;
        // A coarse-mtime filesystem (1s or 2s granularity) can truncate an edit made
        // right after `started` down to or before `last_update`. Skip strictly older
        // files by mtime alone, and verify stored contents inside the 2s boundary window.
        let skip_before = last_update
            .checked_sub_signed(chrono::Duration::seconds(2))
            .unwrap_or(DateTime::<Utc>::MIN_UTC);
        let max_files = self.limits.max_files;
        let max_bytes = self.limits.max_file_bytes;

        builder.build_parallel().run(|| {
            Box::new(|result| {
                use ignore::WalkState;
                if stop.load(Ordering::Acquire) {
                    return WalkState::Quit;
                }
                let Ok(entry) = result else {
                    // An unreadable directory or entry: skipped, not an error.
                    skipped.fetch_add(1, Ordering::Relaxed);
                    return WalkState::Continue;
                };
                if !entry.file_type().is_some_and(|ft| ft.is_file()) {
                    return WalkState::Continue;
                }
                if let Some(e) = interruption(ctl) {
                    fail(e);
                    return WalkState::Quit;
                }
                let count = files_seen.fetch_add(1, Ordering::AcqRel) + 1;
                if let Some(on_file) = ctl.on_file {
                    on_file(count);
                }
                if count > max_files {
                    fail(PoreError::new(
                        Code::TooLarge,
                        format!("the tree has more than {max_files} files"),
                    ));
                    return WalkState::Quit;
                }
                let Ok(rel_to_dir) = entry.path().strip_prefix(walk_dir) else {
                    skipped.fetch_add(1, Ordering::Relaxed);
                    return WalkState::Continue;
                };
                let rel_to_root = self.dir_rel.join(rel_to_dir);
                let Some(stored) = slash_join(&rel_to_root) else {
                    // A name that is not UTF-8 cannot be stored or opened again.
                    skipped.fetch_add(1, Ordering::Relaxed);
                    return WalkState::Continue;
                };
                let Ok(safe) = safe_open::open_regular(&self.root, &rel_to_root, max_bytes) else {
                    // Refused: treated as gone, so it stays out of the live set.
                    skipped.fetch_add(1, Ordering::Relaxed);
                    return WalkState::Continue;
                };
                let Ok(modified) = safe.file.metadata().and_then(|m| m.modified()) else {
                    skipped.fetch_add(1, Ordering::Relaxed);
                    return WalkState::Continue;
                };
                let modified: DateTime<Utc> = modified.into();
                let existing_addr = indexed_docs.get(&stored).copied();
                if !ctl.rebuild && modified < skip_before && existing_addr.is_some() {
                    if let Ok(mut set) = live.lock() {
                        set.insert(stored);
                    }
                    return WalkState::Continue;
                }
                let mut bytes = Vec::new();
                let read = safe
                    .file
                    .take(max_bytes.saturating_add(1))
                    .read_to_end(&mut bytes);
                let text = match (read, u64::try_from(bytes.len())) {
                    (Ok(_), Ok(len)) if len <= max_bytes => String::from_utf8(bytes).ok(),
                    _ => None,
                };
                let Some(text) = text else {
                    skipped.fetch_add(1, Ordering::Relaxed);
                    return WalkState::Continue;
                };
                if !ctl.rebuild && modified <= last_update {
                    if let Some(addr) = existing_addr {
                        if let Ok(stored_doc) = searcher.doc::<tantivy::TantivyDocument>(addr) {
                            if stored_doc.get_first(self.contents).and_then(|v| v.as_str())
                                == Some(text.as_str())
                            {
                                if let Ok(mut set) = live.lock() {
                                    set.insert(stored);
                                }
                                return WalkState::Continue;
                            }
                        }
                    }
                }
                let ext = rel_to_dir
                    .extension()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                let doc = PoreFileEntry {
                    filepath_field: self.filepath,
                    filepath_value: OwnedValue::Str(stored.clone()),
                    contents_field: self.contents,
                    contents_value: OwnedValue::Str(text),
                    modified_field: self.modified,
                    modified_value: OwnedValue::U64(
                        u64::try_from(modified.timestamp_millis()).unwrap_or(0),
                    ),
                    ext_field: self.ext,
                    ext_value: OwnedValue::Str(ext),
                };
                writer.delete_term(Term::from_field_text(self.filepath, &stored));
                if let Err(e) = writer.add_document(doc) {
                    fail(internal(e));
                    return WalkState::Quit;
                }
                indexed.fetch_add(1, Ordering::Relaxed);
                if let Ok(mut set) = live.lock() {
                    set.insert(stored);
                }
                WalkState::Continue
            })
        });

        if let Some(e) = first_error.into_inner().map_err(internal)? {
            return Err(e);
        }
        let live = live.into_inner().map_err(internal)?;
        Ok((
            live,
            UpdateReport {
                files_seen: files_seen.load(Ordering::Acquire),
                indexed: indexed.load(Ordering::Acquire),
                removed: 0,
                skipped: skipped.load(Ordering::Acquire),
            },
        ))
    }

    /// A searcher on the last commit and the document address of every indexed path.
    fn indexed_docs(&self) -> Result<(tantivy::Searcher, HashMap<String, tantivy::DocAddress>)> {
        let searcher = self.manual_reader()?.searcher();
        let addresses = searcher
            .search(&AllQuery, &DocSetCollector)
            .map_err(internal)?;
        let mut docs: HashMap<String, tantivy::DocAddress> = HashMap::new();
        for address in addresses {
            let doc: tantivy::TantivyDocument = searcher.doc(address).map_err(internal)?;
            if let Some(path) = doc.get_first(self.filepath).and_then(|v| v.as_str()) {
                docs.insert(path.to_string(), address);
            }
        }
        Ok((searcher, docs))
    }

    /// Deletes the document of every path in `indexed` that is not in `live` and
    /// returns how many there were.
    fn remove_stale(
        &self,
        writer: &IndexWriter<PoreFileEntry>,
        indexed: &HashMap<String, tantivy::DocAddress>,
        live: &HashSet<String>,
    ) -> Result<usize> {
        let stale: Vec<&String> = indexed.keys().filter(|p| !live.contains(*p)).collect();
        for path in &stale {
            writer.delete_term(Term::from_field_text(self.filepath, path));
        }
        Ok(stale.len())
    }

    /// Groups the documents matching `query` into buckets by file extension.
    ///
    /// Only `aggregate: Some("ext")` is accepted. Runs Tantivy's terms
    /// aggregation, shaped `{"ext": {"buckets": [{"key", "doc_count"}]}}`, and
    /// normalizes it into [`Bucket`]s.
    ///
    /// # Errors
    /// `Code::BadArgument` naming the field and `ext` when another field, or none,
    /// was requested; `Code::Internal` when the index cannot be read or the
    /// aggregation result has an unexpected shape.
    pub fn aggregate(&self, query: &dyn Query, opts: &FileSearchOptions) -> Result<Vec<Bucket>> {
        use tantivy::aggregation::agg_req::{Aggregation, AggregationVariants, Aggregations};
        use tantivy::aggregation::bucket::TermsAggregation;
        use tantivy::aggregation::{
            AggContextParams, AggregationCollector, AggregationLimitsGuard,
        };

        let field_name = match opts.aggregate.as_deref() {
            Some("ext") => "ext",
            Some(other) => {
                return Err(PoreError::new(
                    Code::BadArgument,
                    format!("cannot aggregate on '{other}': the only aggregate field is 'ext'"),
                ));
            }
            None => {
                return Err(PoreError::new(
                    Code::BadArgument,
                    "no aggregate field requested: the only aggregate field is 'ext'",
                ));
            }
        };

        let mut aggs = Aggregations::default();
        aggs.insert(
            field_name.to_string(),
            Aggregation {
                agg: AggregationVariants::Terms(TermsAggregation {
                    field: field_name.to_string(),
                    ..Default::default()
                }),
                sub_aggregation: Aggregations::default(),
            },
        );

        let searcher = self.manual_reader()?.searcher();
        let collector = AggregationCollector::from_aggs(
            aggs,
            AggContextParams::new(
                AggregationLimitsGuard::default(),
                self.index.tokenizers().clone(),
            ),
        );
        let result = searcher.search(query, &collector).map_err(internal)?;
        let value = serde_json::to_value(result).map_err(internal)?;
        let buckets = value[field_name]["buckets"]
            .as_array()
            .ok_or_else(|| internal(format!("unexpected aggregation result: {value}")))?;
        buckets
            .iter()
            .map(|bucket| {
                let key = match bucket["key"].as_str() {
                    Some(key) => key.to_string(),
                    None => bucket["key"].to_string(),
                };
                let count = bucket["doc_count"]
                    .as_u64()
                    .ok_or_else(|| internal(format!("unexpected bucket: {bucket}")))?;
                Ok(Bucket { key, count })
            })
            .collect()
    }

    /// Executes a search query against the file index.
    ///
    /// Returns hits best first. In score order a candidate is dropped when its
    /// score is at or below [`FileSearchOptions::threshold`] or when its file no
    /// longer passes the safe-open (spec 6.5, on every query path); then the
    /// [`FileSearchOptions::limit`] and the output byte cap of the limits apply,
    /// and `truncated` is set when a surviving hit was left out for either.
    /// Matching lines are read through the safe-open and capped per hit.
    ///
    /// # Errors
    /// Returns `Code::Internal` if the index cannot be read, the search fails or a
    /// snippet generator cannot be created. A hit whose file cannot be opened
    /// safely is skipped, not an error.
    pub fn search(&self, query: &dyn Query, opts: &FileSearchOptions) -> Result<SearchOutput> {
        let searcher = self.manual_reader()?.searcher();

        // Candidates beyond limit + 1 only matter when some are filtered out below.
        let candidates = opts.limit.saturating_add(1).saturating_mul(4).min(1000);
        let top_docs = searcher
            .search(
                query,
                &tantivy::collector::TopDocs::with_limit(candidates).order_by_score(),
            )
            .map_err(internal)?;

        // Survivors in score order, one more than the limit so that `truncated`
        // is decided after the threshold and the safe-open filtering.
        let mut survivors: Vec<(DocResult, tantivy::TantivyDocument, PathBuf, String)> = Vec::new();
        for (score, address) in top_docs {
            // A boost such as `a^<40 nines>` overflows to infinity, which
            // serializes as `null`. Made finite before the threshold test, so the
            // test and the hit see the same number.
            let score = if score.is_nan() {
                0.0
            } else {
                score.clamp(f32::MIN, f32::MAX)
            };
            if score <= opts.threshold {
                continue;
            }
            let doc: tantivy::TantivyDocument = searcher.doc(address).map_err(internal)?;
            let Some(stored) = doc.get_first(self.filepath).and_then(|v| v.as_str()) else {
                continue;
            };
            // `stored` is the path relative to the root, `/`-joined on every host: the native
            // path is rebuilt from its components for the file system, and the shown path is
            // the stored one.
            let rel = stored.split('/').collect::<PathBuf>();
            if !safe_open::passes(&self.root, &rel, self.limits.max_file_bytes) {
                continue;
            }
            let shown = stored.to_string();
            survivors.push((DocResult { score, address }, doc, rel, shown));
            if survivors.len() > opts.limit {
                break;
            }
        }
        let mut truncated = survivors.len() > opts.limit;
        survivors.truncate(opts.limit);

        let want_detail = !opts.filename_only;
        let snippet_generator = if want_detail && opts.snippets {
            Some(
                tantivy::snippet::SnippetGenerator::create(&searcher, query, self.contents)
                    .map_err(internal)?,
            )
        } else {
            None
        };
        let mut position_map = if want_detail && !opts.snippets {
            let doc_results: Vec<DocResult> = survivors
                .iter()
                .map(|(doc_result, _, _, _)| DocResult {
                    score: doc_result.score,
                    address: doc_result.address,
                })
                .collect();
            location::get_search_results(self, query, &searcher, &doc_results)?
        } else {
            HashMap::new()
        };

        // The serialized hits are a JSON array: two brackets and a comma between hits.
        let mut total_bytes = 2usize;
        let mut hits = Vec::new();
        for (doc_result, doc, rel, shown) in survivors {
            let mut lines = Vec::new();
            let mut snippet = None;
            if let Some(generator) = &snippet_generator {
                let found = generator.snippet_from_doc(&doc);
                if !found.fragment().is_empty() {
                    snippet = Some(plain_snippet(&found));
                }
            } else if let Some(position_data) = position_map.get_mut(&doc_result.address) {
                let readable = location::positions_to_lines(
                    self,
                    &self.root,
                    &rel,
                    &self.limits,
                    position_data,
                    &mut lines,
                )?;
                if !readable {
                    continue;
                }
            }
            let hit = FileHit {
                path: shown,
                score: doc_result.score,
                lines,
                snippet,
            };
            let size = serde_json::to_vec(&hit).map_err(internal)?.len();
            let separator = usize::from(!hits.is_empty());
            // The two brackets of the array count: a hit that cannot fit even as
            // the only one would otherwise reach the `break` below and blank the
            // result.
            if size.saturating_add(2) > self.limits.max_output_bytes {
                // Over the budget on its own: skipped, so that it cannot take the
                // smaller hits after it down with it.
                truncated = true;
                continue;
            }
            if total_bytes.saturating_add(size).saturating_add(separator)
                > self.limits.max_output_bytes
            {
                truncated = true;
                break;
            }
            total_bytes += size + separator;
            hits.push(hit);
        }
        Ok(SearchOutput { hits, truncated })
    }
}

#[cfg(test)]
mod tests {
    use super::slash_join;

    #[test]
    fn slash_join_joins_components_with_a_slash() {
        let p: PathBuf = ["a", "b", "c.txt"].iter().collect();
        assert_eq!(slash_join(&p).as_deref(), Some("a/b/c.txt"));
        assert_eq!(slash_join(Path::new("")).as_deref(), Some(""));
        assert_eq!(slash_join(Path::new("x")).as_deref(), Some("x"));
        // Not purely relative: refused, never silently rewritten.
        assert_eq!(slash_join(Path::new("a/../b")), None);
        assert_eq!(slash_join(Path::new("/abs")), None);
    }

    /// Unix only: a `\` is a legal name byte there and is kept; on Windows it is a separator
    /// and the walker never produces one inside a name.
    #[cfg(unix)]
    #[test]
    fn slash_join_keeps_a_backslash_in_a_unix_name() {
        assert_eq!(
            slash_join(Path::new("we\\ird/n")).as_deref(),
            Some("we\\ird/n")
        );
    }

    /// A name that is not UTF-8 cannot be stored or shown: it is refused, never turned into a
    /// lossy `U+FFFD` name that no file on disk has (test audit TA-CA-1).
    #[cfg(unix)]
    #[test]
    fn slash_join_refuses_a_name_that_is_not_utf8() {
        use std::os::unix::ffi::OsStrExt;
        let bad = Path::new(std::ffi::OsStr::from_bytes(b"ok/bad\xff.txt"));
        assert_eq!(slash_join(bad), None);
        assert_eq!(
            slash_join(Path::new("ok/fine.txt")).as_deref(),
            Some("ok/fine.txt")
        );
    }

    #[cfg(windows)]
    #[test]
    fn slash_join_turns_a_windows_separator_into_a_slash() {
        assert_eq!(
            slash_join(Path::new(r"a\b\c.txt")).as_deref(),
            Some("a/b/c.txt")
        );
        assert_eq!(slash_join(Path::new("a/b")).as_deref(), Some("a/b"));
    }

    use super::*;
    use tempfile::TempDir;

    #[test]
    fn file_index_options_default() {
        let opts = FileIndexOptions::default();
        assert_eq!(opts.language, LanguageRef::English);
        assert!(opts.glob.is_empty());
    }

    #[test]
    fn file_search_options_default() {
        let opts = FileSearchOptions::default();
        assert_eq!(opts.limit, 20);
        assert_eq!(opts.threshold, 0.0);
        assert!(!opts.filename_only);
        assert!(!opts.snippets);
        assert!(opts.aggregate.is_none());
    }

    #[test]
    fn file_metadata_new() {
        let tmp = TempDir::new().unwrap();
        let opts = FileIndexOptions::default();
        let meta = FileMetadata::new(opts.clone(), tmp.path()).unwrap();
        assert_eq!(meta.version(), env!("CARGO_PKG_VERSION"));
        assert_eq!(meta.for_dir(), fs::canonicalize(tmp.path()).unwrap());
    }

    #[test]
    fn file_metadata_serialization_round_trip() {
        let tmp = TempDir::new().unwrap();
        let opts = FileIndexOptions::default();
        let meta = FileMetadata::new(opts, tmp.path()).unwrap();
        let json = serde_json::to_string(&meta).unwrap();
        let restored: FileMetadata = serde_json::from_str(&json).unwrap();
        assert_eq!(meta.version, restored.version);
        assert_eq!(meta.config, restored.config);
    }
}

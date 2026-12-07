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
use crate::common::IndexMetadata;
use crate::common::MetadataConfig;
use crate::common::OpenMode;
use crate::error::{Code, PoreError, Result};
use crate::language::LanguageRef;
use crate::limits::Limits;
use crate::location;
use crate::location::DocResult;
use crate::safe_open;

use chrono::DateTime;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::env;
use std::fmt::Display;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use tantivy::query::Query;
use tantivy::snippet::{collapse_overlapped_ranges, Snippet};
use tantivy::ReloadPolicy;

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
/// that is indexed, inside `root`. Stored `filepath` values are relative to
/// `dir`; the `path` of a hit is relative to `root`.
#[derive(Debug, Clone)]
pub struct FileIndex {
    meta: FileMetadata,
    // reason: the update phase (Task 8b) writes the metadata file there; nothing reads it yet
    #[allow(dead_code)]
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
    pub path: PathBuf,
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
        if !dir.is_dir() {
            return Err(PoreError::new(
                Code::NotFound,
                format!("{} is not a directory", dir.display()),
            ));
        }
        let (meta_opt, index) = create_index::<FileMetadata, _, _, _, _>(
            cache_dir,
            config,
            "filepath",
            vec!["contents".to_string()],
            true,
            mode,
        )?;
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
            (None, _) => FileMetadata::new(config.clone(), dir)?,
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

    /// Adds `(path relative to dir, contents)` documents directly and commits.
    ///
    /// Test support only, so the search side can be exercised before the update
    /// phase exists; it reads no file.
    ///
    /// # Panics
    /// Panics if the index cannot be written.
    #[doc(hidden)]
    pub fn index_files_for_test(&mut self, files: &[(&str, &str)]) {
        let mut writer = self
            .index
            .writer_with_num_threads::<PoreFileEntry>(1, 15_000_000)
            .expect("a writer for the test index");
        let modified = Utc::now().timestamp_millis().cast_unsigned();
        for (rel, contents) in files {
            let ext = Path::new(rel)
                .extension()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let doc = PoreFileEntry {
                filepath_field: self.filepath,
                filepath_value: OwnedValue::Str((*rel).to_string()),
                contents_field: self.contents,
                contents_value: OwnedValue::Str((*contents).to_string()),
                modified_field: self.modified,
                modified_value: OwnedValue::U64(modified),
                ext_field: self.ext,
                ext_value: OwnedValue::Str(ext),
            };
            writer.add_document(doc).expect("add a test document");
        }
        writer.commit().expect("commit the test documents");
        writer.wait_merging_threads().expect("end the test writer");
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
        let mut survivors: Vec<(DocResult, tantivy::TantivyDocument, PathBuf)> = Vec::new();
        for (score, address) in top_docs {
            if score <= opts.threshold {
                continue;
            }
            let doc: tantivy::TantivyDocument = searcher.doc(address).map_err(internal)?;
            let Some(stored) = doc.get_first(self.filepath).and_then(|v| v.as_str()) else {
                continue;
            };
            let rel = self.dir_rel.join(stored);
            if !safe_open::passes(&self.root, &rel, self.limits.max_file_bytes) {
                continue;
            }
            survivors.push((DocResult { score, address }, doc, rel));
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
                .map(|(doc_result, _, _)| DocResult {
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
        for (doc_result, doc, rel) in survivors {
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
                path: rel,
                score: doc_result.score,
                lines,
                snippet,
            };
            let size = serde_json::to_vec(&hit).map_err(internal)?.len();
            let separator = usize::from(!hits.is_empty());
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

// SPDX-License-Identifier: MIT

//! Shared index infrastructure for the file and collection indexes.
//!
//! This module provides:
//! - [`IndexMetadata`] and [`Metadata`] — traits and structs for persisting
//!   index configuration, version, and last-update timestamps.
//! - [`MetadataConfig`] — a bound requiring index options to declare a stemming
//!   language.
//! - [`create_index`] — builds a Tantivy index with language-aware tokenizers,
//!   optionally loading an existing persisted index from disk, in one of three
//!   [`OpenMode`]s.
//! - [`write_atomic`] — replaces a file through a temporary sibling.

use chrono::DateTime;
use chrono::Utc;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use tantivy::directory::MmapDirectory;
use tantivy::schema::{
    IndexRecordOption, Schema, TextFieldIndexing, TextOptions, FAST, INDEXED, STORED, STRING,
};
use tantivy::tokenizer::{
    Language, LowerCaser, RemoveLongFilter, SimpleTokenizer, Stemmer, TextAnalyzer,
};
use tantivy::Index;

use crate::error::{Code, PoreError, Result};
use crate::language::LanguageRef;

/// Version of the index layout: the field set, the analyzer chain built by
/// [`create_index`] and the form of the stored `filepath` (`/`-joined since 2, relative to the root since 3). A
/// change to any of them must bump it.
pub const SCHEMA_VERSION: u32 = 3;

/// Files [`OpenMode::RebuildOnFailure`] never deletes when it wipes a directory.
///
/// `pore_cache.json` is the marker that tells eviction and `clear` that the
/// directory is a pore cache; a rebuilt cache without it would be refused.
pub const PRESERVED_FILES: &[&str] = &["pore_cache.json"];

/// What [`create_index`] does with an on-disk index it cannot open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenMode {
    /// Wipe the directory (except [`PRESERVED_FILES`]) and create a fresh index.
    /// The returned metadata is then `None`.
    RebuildOnFailure,
    /// Return `Code::IndexIncompatible` and leave every file untouched.
    FailOnFailure,
    /// Open an index that already exists and change nothing on disk: never
    /// creates the directory or the index. `Code::NotFound` when the directory
    /// or its `meta.json` is missing, `Code::IndexIncompatible` when the open fails.
    ExistingOnly,
}

/// Accessors for index metadata persisted to disk.
///
/// Implementations hold version, config, and last-update information.
/// The generic `T` is the options struct that must implement [`MetadataConfig`].
pub trait IndexMetadata<T: MetadataConfig + Eq> {
    /// Returns the stored configuration.
    fn config(&self) -> &T;
    /// Returns the pore version that created this index.
    // reason: nothing in the crate calls this outside a unit test; it is kept as the read accessor for the persisted `version` field
    #[allow(dead_code)]
    fn version(&self) -> &str;
    /// Returns the timestamp of the last successful index update.
    // reason: nothing in the crate reads this; only `set_last_update` is used. Kept as the read accessor for the persisted `last_update` field
    #[allow(dead_code)]
    fn last_update(&self) -> &DateTime<Utc>;
    /// Updates the last-update timestamp.
    fn set_last_update(&mut self, time: DateTime<Utc>);
}

/// Standard metadata holder for an index.
///
/// Stores the index configuration (`config`), the pore crate version that
/// created it (`version`), and the time of the last update (`last_update`).
/// Serialized to `pore_meta.json` alongside the Tantivy index files.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Metadata<T: MetadataConfig + Eq> {
    version: String,
    last_update: DateTime<Utc>,
    config: T,
}

impl<T: MetadataConfig + Eq> Metadata<T> {
    /// Creates new metadata with the current crate version and epoch timestamp.
    ///
    /// The epoch (1970-01-01) `last_update` forces the first incremental update
    /// to treat all files as modified.
    pub fn new(config: T) -> Self {
        Metadata {
            config,
            version: env!("CARGO_PKG_VERSION").to_string(),
            last_update: DateTime::<Utc>::from_naive_utc_and_offset(
                chrono::DateTime::<Utc>::UNIX_EPOCH.naive_utc(),
                Utc,
            ),
        }
    }
}

impl<T: MetadataConfig + Eq> IndexMetadata<T> for Metadata<T> {
    fn config(&self) -> &T {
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

/// Requires that an index options struct declares a stemming language.
///
/// This lets [`create_index`] build a language-appropriate tokenizer without
/// needing to know the concrete options type.
pub trait MetadataConfig {
    /// Returns the language used for stemming in this index.
    fn language(&self) -> LanguageRef;
}

/// Filename for the persisted metadata JSON file.
pub const METADATA_FILE: &str = "pore_meta.json";

/// Replaces `path` with `bytes` by writing `<path>.tmp` and renaming it over `path`.
///
/// A failure leaves the original file as it was.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    fs::write(&tmp, bytes)
        .and_then(|()| fs::rename(&tmp, path))
        .inspect_err(|_| {
            // Best effort: do not leave the temporary file behind, whether the
            // write ran out of space part way or the rename failed.
            fs::remove_file(&tmp).ok();
        })
}

fn internal(e: impl std::fmt::Display) -> PoreError {
    PoreError::new(Code::Internal, e.to_string())
}

fn incompatible(dir: &Path, e: impl std::fmt::Display) -> PoreError {
    PoreError::new(
        Code::IndexIncompatible,
        format!("the index in {} cannot be opened: {e}", dir.display()),
    )
}

/// Opens the index in `dir`, or creates it when none exists. The `Err` side is
/// the tantivy error; a directory that cannot be mapped at all is `Code::Internal`.
fn open_or_create(
    dir: &Path,
    schema: &Schema,
) -> Result<std::result::Result<Index, tantivy::TantivyError>> {
    let mmap = MmapDirectory::open(dir).map_err(internal)?;
    Ok(Index::open_or_create(mmap, schema.clone()))
}

/// Deletes every regular file in `dir` except [`PRESERVED_FILES`].
pub(crate) fn wipe(dir: &Path) -> Result<()> {
    for entry in fs::read_dir(dir)?.flatten() {
        let preserved = entry
            .file_name()
            .to_str()
            .is_some_and(|n| PRESERVED_FILES.contains(&n));
        if !preserved && entry.file_type().is_ok_and(|ft| ft.is_file()) {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

/// Opens the index in `dir` without changing anything on disk.
fn open_existing(dir: &Path) -> Result<Index> {
    if !dir.is_dir() || !dir.join("meta.json").is_file() {
        return Err(PoreError::new(
            Code::NotFound,
            format!("no index in {}", dir.display()),
        ));
    }
    let mmap = MmapDirectory::open(dir).map_err(|e| incompatible(dir, e))?;
    Index::open(mmap).map_err(|e| incompatible(dir, e))
}

/// Creates or opens a Tantivy index with language-aware text tokenizers.
///
/// If `cache_dir` is `Some`, the index is persisted to that directory using
/// memory-mapped files. An existing index is opened; if the stored config
/// matches the provided one, the previous [`Metadata`] is returned so the
/// caller can perform incremental updates. With `cache_dir` `None` the index
/// lives in RAM and `mode` is irrelevant.
///
/// If the on-disk index fails to load (schema mismatch or corruption), `mode`
/// decides: see [`OpenMode`]. A rebuild returns no metadata.
///
/// # Tokenization
/// Each text field gets a tokenizer chain: `SimpleTokenizer → RemoveLongFilter(40)
/// → LowerCaser → Stemmer(language)`. The tokenizer is registered under a
/// key like `"stemmer_English"`.
///
/// # Parameters
/// * `cache_dir` — optional directory for persisted index files.
/// * `config` — index configuration (must implement [`MetadataConfig`]).
/// * `id_field` — name of the stored identifier field.
/// * `text_fields` — names of the searchable text fields.
/// * `file_fields` — add the file-index-only fields (`modified`, `ext`).
/// * `mode` — what to do with an index that cannot be opened.
///
/// # Returns
/// A tuple of `(Option<Metadata>, Index)`. The metadata is `Some` only when
/// an existing persisted index with a matching config was found and opened.
pub fn create_index<
    T: IndexMetadata<U> + DeserializeOwned,
    U: MetadataConfig + Eq,
    P: AsRef<Path>,
    I: IntoIterator<Item = V>,
    V: Into<String>,
>(
    cache_dir: Option<P>,
    config: &U,
    id_field: &str,
    text_fields: I,
    file_fields: bool,
    mode: OpenMode,
) -> Result<(Option<T>, Index)> {
    let mut ret_meta: Option<T> = None;
    let metafile = cache_dir.as_ref().map(|p| p.as_ref().join(METADATA_FILE));
    if metafile.as_deref().is_some_and(Path::exists) {
        // Unreadable metadata (a read error, bytes that are not UTF-8) is treated
        // like corrupt JSON: no metadata, so the caller rebuilds or reports an
        // incompatible index instead of failing for good.
        let meta_res = fs::read(metafile.unwrap())
            .ok()
            .and_then(|bytes| serde_json::from_slice::<T>(&bytes).ok());
        if let Some(meta) = meta_res {
            // Only reuse existing metadata when the config hasn't changed.
            if meta.config() == config {
                ret_meta = Some(meta);
            }
        }
    }

    let mut tokenizers: HashMap<String, TextAnalyzer> = HashMap::new();
    // Build (or reuse) a tokenizer for the configured language.
    let mut get_tokenizer = |lang: Language| {
        let key = format!("stemmer_{lang:?}");
        if !tokenizers.contains_key(&key) {
            let tokenizer = TextAnalyzer::builder(SimpleTokenizer::default())
                .filter(RemoveLongFilter::limit(40))
                .filter(LowerCaser)
                .filter(Stemmer::new(lang))
                .build();
            tokenizers.insert(key.clone(), tokenizer);
        }
        key
    };
    let mut schema_builder = Schema::builder();
    schema_builder.add_text_field(id_field, STRING | STORED | FAST);
    if file_fields {
        schema_builder.add_u64_field("modified", INDEXED | FAST);
        schema_builder.add_text_field("ext", STRING | FAST);
    }
    for name in text_fields {
        let text_options = TextOptions::default()
            .set_indexing_options(
                TextFieldIndexing::default()
                    .set_tokenizer(&get_tokenizer(config.language().into()))
                    .set_index_option(IndexRecordOption::WithFreqsAndPositions),
            )
            .set_stored();
        schema_builder.add_text_field(&name.into(), text_options);
    }
    let schema = schema_builder.build();
    let index = match cache_dir {
        None => Index::create_in_ram(schema),
        Some(index_dir) => {
            let dir = index_dir.as_ref();
            match mode {
                OpenMode::ExistingOnly => open_existing(dir)?,
                OpenMode::FailOnFailure => {
                    fs::create_dir_all(dir)?;
                    open_or_create(dir, &schema)?.map_err(|e| incompatible(dir, e))?
                }
                OpenMode::RebuildOnFailure => {
                    fs::create_dir_all(dir)?;
                    match open_or_create(dir, &schema)? {
                        Ok(index) => index,
                        // The schema differs or the files are corrupt: start over. The
                        // metadata read above described the index that was just wiped.
                        Err(_) => {
                            wipe(dir)?;
                            ret_meta = None;
                            open_or_create(dir, &schema)?.map_err(internal)?
                        }
                    }
                }
            }
        }
    };
    for (name, tokenizer) in tokenizers {
        index.tokenizers().register(&name, tokenizer);
    }
    Ok((ret_meta, index))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use tempfile::TempDir;

    #[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
    struct TestConfig {
        language: LanguageRef,
    }
    impl MetadataConfig for TestConfig {
        fn language(&self) -> LanguageRef {
            self.language
        }
    }

    #[test]
    fn metadata_new_sets_version_and_epoch() {
        let config = TestConfig {
            language: LanguageRef::English,
        };
        let meta = Metadata::<TestConfig>::new(config.clone());
        assert_eq!(meta.version(), env!("CARGO_PKG_VERSION"));
        assert_eq!(meta.config().language, LanguageRef::English);
    }

    #[test]
    fn metadata_set_last_update() {
        let config = TestConfig {
            language: LanguageRef::English,
        };
        let mut meta = Metadata::<TestConfig>::new(config);
        let now = Utc::now();
        meta.set_last_update(now);
        assert_eq!(meta.last_update(), &now);
    }

    #[test]
    fn create_index_in_ram() {
        let config = TestConfig {
            language: LanguageRef::English,
        };
        let (meta_opt, index) = create_index::<Metadata<TestConfig>, _, _, Vec<String>, String>(
            None::<&Path>,
            &config,
            "id",
            vec!["text".to_string()],
            false,
            OpenMode::RebuildOnFailure,
        )
        .unwrap();
        assert!(meta_opt.is_none());
        assert!(index.schema().get_field("id").is_ok());
        assert!(index.schema().get_field("text").is_ok());
    }

    #[test]
    fn create_index_on_disk() {
        let tmp = TempDir::new().unwrap();
        let config = TestConfig {
            language: LanguageRef::English,
        };
        let (meta_opt, _index) = create_index::<Metadata<TestConfig>, _, _, Vec<String>, String>(
            Some(tmp.path()),
            &config,
            "id",
            vec!["text".to_string()],
            false,
            OpenMode::RebuildOnFailure,
        )
        .unwrap();
        assert!(meta_opt.is_none());
        // Verify index was created on disk (directory is non-empty)
        assert!(tmp.path().read_dir().unwrap().next().is_some());
    }

    #[test]
    fn create_index_reloads_existing_metadata() {
        let tmp = TempDir::new().unwrap();
        let config = TestConfig {
            language: LanguageRef::English,
        };
        // Write a metadata file manually to simulate a pre-existing index
        let meta = Metadata::<TestConfig>::new(config.clone());
        let meta_json = serde_json::to_string(&meta).unwrap();
        fs::write(tmp.path().join(METADATA_FILE), &meta_json).unwrap();
        // Now create_index should load the existing metadata
        let (meta_opt, _) = create_index::<Metadata<TestConfig>, _, _, Vec<String>, String>(
            Some(tmp.path()),
            &config,
            "id",
            vec!["text".to_string()],
            false,
            OpenMode::RebuildOnFailure,
        )
        .unwrap();
        assert!(meta_opt.is_some());
    }

    fn open_dir(
        dir: Option<&Path>,
        mode: OpenMode,
    ) -> Result<(Option<Metadata<TestConfig>>, Index)> {
        let config = TestConfig {
            language: LanguageRef::English,
        };
        create_index::<Metadata<TestConfig>, _, _, Vec<String>, String>(
            dir,
            &config,
            "id",
            vec!["text".to_string()],
            false,
            mode,
        )
    }

    /// Every regular file in `dir` with its bytes.
    fn snapshot(dir: &Path) -> BTreeMap<String, Vec<u8>> {
        fs::read_dir(dir)
            .unwrap()
            .map(|e| {
                let e = e.unwrap();
                (
                    e.file_name().to_string_lossy().into_owned(),
                    fs::read(e.path()).unwrap(),
                )
            })
            .collect()
    }

    fn corrupt_dir() -> TempDir {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("meta.json"), b"this is not json").unwrap();
        tmp
    }

    #[test]
    fn rebuild_on_failure_wipes_a_corrupt_directory() {
        let tmp = corrupt_dir();
        let (meta, _index) = open_dir(Some(tmp.path()), OpenMode::RebuildOnFailure).unwrap();
        assert!(meta.is_none());
        Index::open(MmapDirectory::open(tmp.path()).unwrap()).unwrap();
        assert_ne!(
            fs::read(tmp.path().join("meta.json")).unwrap(),
            b"this is not json"
        );
    }

    #[test]
    fn fail_on_failure_leaves_the_files_untouched_and_reports_index_incompatible() {
        let tmp = corrupt_dir();
        fs::write(tmp.path().join("other.bin"), b"keep me").unwrap();
        let before = snapshot(tmp.path());
        let err = open_dir(Some(tmp.path()), OpenMode::FailOnFailure)
            .err()
            .unwrap();
        assert_eq!(err.code, Code::IndexIncompatible);
        assert!(
            err.message.contains(&tmp.path().display().to_string()),
            "message must name the directory: {}",
            err.message
        );
        assert_eq!(snapshot(tmp.path()), before);
    }

    #[test]
    fn rebuild_on_failure_drops_stale_metadata() {
        let tmp = corrupt_dir();
        let config = TestConfig {
            language: LanguageRef::English,
        };
        let meta = Metadata::<TestConfig>::new(config);
        fs::write(
            tmp.path().join(METADATA_FILE),
            serde_json::to_string(&meta).unwrap(),
        )
        .unwrap();
        let (meta, _index) = open_dir(Some(tmp.path()), OpenMode::RebuildOnFailure).unwrap();
        assert!(meta.is_none());
        assert!(!tmp.path().join(METADATA_FILE).exists());
    }

    #[test]
    fn rebuild_keeps_the_cache_marker() {
        let tmp = corrupt_dir();
        let marker = b"{\"marker\": true}\n";
        fs::write(tmp.path().join("pore_cache.json"), marker).unwrap();
        open_dir(Some(tmp.path()), OpenMode::RebuildOnFailure).unwrap();
        assert_eq!(
            fs::read(tmp.path().join("pore_cache.json")).unwrap(),
            marker
        );
    }

    #[test]
    fn existing_only_never_creates_a_missing_directory() {
        let tmp = TempDir::new().unwrap();
        let missing = tmp.path().join("absent");
        let err = open_dir(Some(&missing), OpenMode::ExistingOnly)
            .err()
            .unwrap();
        assert_eq!(err.code, Code::NotFound);
        assert!(!missing.exists());
    }

    #[test]
    fn existing_only_leaves_a_corrupt_directory_untouched() {
        let tmp = corrupt_dir();
        let before = snapshot(tmp.path());
        let err = open_dir(Some(tmp.path()), OpenMode::ExistingOnly)
            .err()
            .unwrap();
        assert_eq!(err.code, Code::IndexIncompatible);
        assert_eq!(snapshot(tmp.path()), before);
    }

    #[test]
    fn write_atomic_replaces_the_file_and_leaves_no_tmp() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("state.json");
        fs::write(&path, b"old").unwrap();
        write_atomic(&path, b"new bytes").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new bytes");
        assert!(!tmp.path().join("state.json.tmp").exists());
    }

    #[test]
    fn write_atomic_failure_keeps_the_original() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("state.json");
        fs::write(&path, b"original").unwrap();
        fs::create_dir(tmp.path().join("state.json.tmp")).unwrap();
        assert!(write_atomic(&path, b"new bytes").is_err());
        assert_eq!(fs::read(&path).unwrap(), b"original");
    }

    #[test]
    fn schema_version_is_three() {
        assert_eq!(SCHEMA_VERSION, 3);
    }
}

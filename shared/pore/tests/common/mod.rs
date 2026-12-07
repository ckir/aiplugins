// SPDX-License-Identifier: MIT

// reason: this helper module is compiled into several integration-test binaries, and each one uses only some of the helpers
#![allow(dead_code)]
use pore::file::{FileHit, FileIndex, FileIndexOptions, FileSearchOptions};
use pore::Limits;
use std::fs;
use std::path::{Path, PathBuf};
use tantivy::query::{Query, QueryParser};
use tempfile::TempDir;

/// Create test files in a directory with given `(relative_path, content)` pairs.
///
/// # Panics
/// Panics if a file cannot be written.
pub fn create_test_files(dir: &Path, files: &[(&str, &str)]) {
    for (rel_path, content) in files {
        let full_path = dir.join(rel_path);
        if let Some(parent) = full_path.parent() {
            fs::create_dir_all(parent).ok();
        }
        fs::write(full_path, content).unwrap();
    }
}

/// The canonical source root of a test fixture: `<tmp>/src`.
///
/// # Panics
/// Panics if the directory cannot be created or canonicalized.
#[must_use]
pub fn root_of(tmp: &TempDir) -> PathBuf {
    let root = tmp.path().join("src");
    fs::create_dir_all(&root).unwrap();
    fs::canonicalize(root).unwrap()
}

/// The cache directory of a test fixture: `<tmp>/cache`, never the source directory.
#[must_use]
pub fn cache_of(tmp: &TempDir) -> PathBuf {
    tmp.path().join("cache")
}

/// Create a `FileIndex` for a test directory with the given options and limits.
///
/// The files are written under `<tmp>/src` and added to the index, whose cache is
/// `<tmp>/cache`.
///
/// # Panics
/// Panics if the temporary directory or the index cannot be created.
#[must_use]
pub fn create_test_file_index_with_limits(
    files: &[(&str, &str)],
    opts: &FileIndexOptions,
    limits: &Limits,
) -> (TempDir, FileIndex) {
    let tmp = TempDir::new().unwrap();
    let root = root_of(&tmp);
    create_test_files(&root, files);
    let cache = cache_of(&tmp);
    let mut index = FileIndex::open(&root, &root, Some(&cache), opts, limits).unwrap();
    index.index_files_for_test(files);
    (tmp, index)
}

/// Create a `FileIndex` for a test directory with the given options and default limits.
///
/// # Panics
/// Panics if the temporary directory or the index cannot be created.
#[must_use]
pub fn create_test_file_index(
    files: &[(&str, &str)],
    opts: &FileIndexOptions,
) -> (TempDir, FileIndex) {
    create_test_file_index_with_limits(files, opts, &Limits::default())
}

/// Parse a query string against the contents field, with regex queries enabled.
///
/// # Panics
/// Panics if the query cannot be parsed.
#[must_use]
pub fn parse_query(index: &FileIndex, query_str: &str) -> Box<dyn Query> {
    let mut parser = QueryParser::for_index(index.index(), vec![*index.contents()]);
    parser.allow_regexes();
    parser.parse_query(query_str).unwrap()
}

/// Parse a query string and run search on a `FileIndex`, returning the hits.
///
/// # Panics
/// Panics if the query cannot be parsed or the search fails.
#[must_use]
pub fn search_file_index(
    index: &FileIndex,
    query_str: &str,
    opts: &FileSearchOptions,
) -> Vec<FileHit> {
    let query = parse_query(index, query_str);
    index.search(&*query, opts).unwrap().hits
}

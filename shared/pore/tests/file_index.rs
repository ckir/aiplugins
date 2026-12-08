// SPDX-License-Identifier: MIT

mod common;
use common::*;

use pore::file::{Bucket, FileHit, FileIndex, FileIndexOptions, FileMetadata, FileSearchOptions};
use pore::{Code, Limits};
use std::fs;
use std::path::{Path, PathBuf};

#[test]
fn search_returns_matching_files() {
    let (_tmp, index) = create_test_file_index(
        &[
            ("file1.txt", "hello world from pore"),
            ("file2.txt", "nothing here"),
        ],
        &FileIndexOptions::default(),
    );
    let results = search_file_index(&index, "pore", &FileSearchOptions::default());
    assert_eq!(results.len(), 1);
    assert!(results[0].path.contains("file1.txt"));
}

#[test]
fn search_no_matches_returns_empty() {
    let (_tmp, index) = create_test_file_index(
        &[("file1.txt", "hello world")],
        &FileIndexOptions::default(),
    );
    let results = search_file_index(
        &index,
        "nonexistent_term_xyz",
        &FileSearchOptions::default(),
    );
    assert!(results.is_empty());
}

#[test]
fn search_with_limit() {
    let (_tmp, index) = create_test_file_index(
        &[
            ("a.txt", "hello hello hello"),
            ("b.txt", "hello hello"),
            ("c.txt", "hello"),
        ],
        &FileIndexOptions::default(),
    );
    let opts = FileSearchOptions {
        limit: 2,
        ..Default::default()
    };
    let results = search_file_index(&index, "hello", &opts);
    assert!(results.len() <= 2);
}

#[test]
fn search_with_threshold_filters() {
    let (_tmp, index) = create_test_file_index(
        &[("match.txt", "hello world"), ("weak.txt", "xyz")],
        &FileIndexOptions::default(),
    );
    let opts = FileSearchOptions {
        threshold: 0.5,
        ..Default::default()
    };
    let results = search_file_index(&index, "hello", &opts);
    for r in &results {
        assert!(r.score >= 0.5);
    }
}

#[test]
fn search_filename_only_omits_lines() {
    let (_tmp, index) = create_test_file_index(
        &[("file1.txt", "hello world matching line")],
        &FileIndexOptions::default(),
    );
    let opts = FileSearchOptions {
        filename_only: true,
        ..Default::default()
    };
    let results = search_file_index(&index, "hello", &opts);
    assert_eq!(results.len(), 1);
    assert!(results[0].lines.is_empty());
    assert_eq!(results[0].snippet, None);
}

#[test]
fn search_returns_matching_lines() {
    let (_tmp, index) = create_test_file_index(
        &[("file1.txt", "line one\nhello match\nline three")],
        &FileIndexOptions::default(),
    );
    let opts = FileSearchOptions::default();
    let results = search_file_index(&index, "hello", &opts);
    assert_eq!(results.len(), 1);
    let lines = &results[0].lines;
    assert!(!lines.is_empty());
    assert!(lines.iter().any(|l| l.text.contains("hello match")));
}

#[test]
fn search_default_returns_lines_and_no_snippets() {
    let (_tmp, index) = create_test_file_index(
        &[("file1.txt", "line one\nhello match\nline three")],
        &FileIndexOptions::default(),
    );
    let results = search_file_index(&index, "hello", &FileSearchOptions::default());
    assert_eq!(results.len(), 1);
    assert!(
        !results[0].lines.is_empty(),
        "lines is the default output shape"
    );
    assert!(
        results[0].snippet.is_none(),
        "snippets must stay empty unless opted in"
    );
}

#[test]
fn search_returns_snippets_when_opted_in() {
    let (_tmp, index) = create_test_file_index(
        &[("file1.txt", "line one\nhello match\nline three")],
        &FileIndexOptions::default(),
    );
    let opts = FileSearchOptions {
        snippets: true,
        ..Default::default()
    };
    let results = search_file_index(&index, "hello", &opts);
    assert_eq!(results.len(), 1);
    let snippet = results[0]
        .snippet
        .as_deref()
        .expect("opting in must produce a snippet");
    assert!(snippet.contains("**hello**"), "got {snippet:?}");
    assert!(
        !snippet.contains("<b>"),
        "plain text, not html: {snippet:?}"
    );
    assert!(
        results[0].lines.is_empty(),
        "lines must stay empty when snippets are requested"
    );
}

#[test]
fn search_line_numbers_are_one_based() {
    let (_tmp, index) = create_test_file_index(
        &[("file1.txt", "line one\nhello match\nline three")],
        &FileIndexOptions::default(),
    );
    let results = search_file_index(&index, "hello", &FileSearchOptions::default());
    assert_eq!(results.len(), 1);
    let hit = results[0]
        .lines
        .iter()
        .find(|l| l.text.contains("hello match"))
        .expect("the matching line is reported");
    assert_eq!(hit.number, 2, "second line of the file is line 2, not 1");
}

#[test]
fn ext_fast_field_is_populated_per_document() {
    // The `ext` field is indexed for aggregation; this pins that it is actually
    // written per document rather than left empty. A TermQuery on it must select
    // exactly the file with that extension.
    use tantivy::collector::TopDocs;
    use tantivy::query::TermQuery;
    use tantivy::schema::{IndexRecordOption, Value};
    use tantivy::Term;

    let (_tmp, index) = create_test_file_index(
        &[
            ("keep.rs", "rust content here"),
            ("skip.txt", "text content here"),
        ],
        &FileIndexOptions::default(),
    );

    let schema_ext = index.index().schema().get_field("ext").unwrap();
    let filepath = index.index().schema().get_field("filepath").unwrap();
    let reader = index.index().reader().unwrap();
    let searcher = reader.searcher();

    let query = TermQuery::new(
        Term::from_field_text(schema_ext, "rs"),
        IndexRecordOption::Basic,
    );
    let hits = searcher
        .search(&query, &TopDocs::with_limit(10).order_by_score())
        .unwrap();
    assert_eq!(hits.len(), 1, "exactly one .rs file was indexed");

    let doc: tantivy::TantivyDocument = searcher.doc(hits[0].1).unwrap();
    let path = doc.get_first(filepath).unwrap().as_str().unwrap();
    assert!(
        path.ends_with("keep.rs"),
        "the ext:rs hit must be keep.rs, got {path}"
    );
}

#[test]
fn aggregate_by_ext_counts_matching_files_per_extension() {
    let (_tmp, index) = create_test_file_index(
        &[
            ("a.rs", "hello rust"),
            ("b.rs", "hello again"),
            ("c.txt", "hello text"),
            ("d.txt", "unrelated content"),
        ],
        &FileIndexOptions::default(),
    );

    let query = parse_query(&index, "hello");
    let opts = FileSearchOptions {
        aggregate: Some("ext".to_string()),
        ..Default::default()
    };
    let buckets: Vec<Bucket> = index.aggregate(&*query, &opts).unwrap();
    let mut counts: Vec<(String, u64)> = buckets.into_iter().map(|b| (b.key, b.count)).collect();
    counts.sort();

    // d.txt does not match "hello", so it must not be counted.
    assert_eq!(
        counts,
        vec![("rs".to_string(), 2), ("txt".to_string(), 1)],
        "aggregation must count only the documents matching the query"
    );
}

#[test]
fn aggregate_unknown_field_is_bad_argument_naming_it() {
    let (_tmp, index) = create_test_file_index(&[("a.rs", "hello")], &FileIndexOptions::default());

    let query = parse_query(&index, "hello");
    for field in ["not_a_field", "filepath"] {
        let opts = FileSearchOptions {
            aggregate: Some(field.to_string()),
            ..Default::default()
        };
        let err = index
            .aggregate(&*query, &opts)
            .expect_err("aggregating on a field other than ext must fail");
        assert_eq!(err.code, Code::BadArgument, "{field}");
        assert!(
            err.message.contains(field),
            "the error must name the offending field, got: {}",
            err.message
        );
        assert!(
            err.message.contains("ext"),
            "the error must name the accepted field, got: {}",
            err.message
        );
    }
    let none = FileSearchOptions {
        aggregate: None,
        ..Default::default()
    };
    let err = index.aggregate(&*query, &none).expect_err("no field");
    assert_eq!(err.code, Code::BadArgument);
}

#[test]
fn raw_terms_aggregation_counts_are_numbers() {
    // Spec section 11 item 8: the terms aggregation reports `doc_count` as a JSON
    // number, so `as_u64()` is the right way to read it.
    use tantivy::aggregation::agg_req::{Aggregation, AggregationVariants, Aggregations};
    use tantivy::aggregation::bucket::TermsAggregation;
    use tantivy::aggregation::{AggContextParams, AggregationCollector, AggregationLimitsGuard};

    let (_tmp, index) = create_test_file_index(
        &[("a.rs", "hello rust"), ("b.rs", "hello again")],
        &FileIndexOptions::default(),
    );
    let mut aggs = Aggregations::default();
    aggs.insert(
        "ext".to_string(),
        Aggregation {
            agg: AggregationVariants::Terms(TermsAggregation {
                field: "ext".to_string(),
                ..Default::default()
            }),
            sub_aggregation: Aggregations::default(),
        },
    );
    let searcher = index.index().reader().unwrap().searcher();
    let collector = AggregationCollector::from_aggs(
        aggs,
        AggContextParams::new(
            AggregationLimitsGuard::default(),
            index.index().tokenizers().clone(),
        ),
    );
    let query = parse_query(&index, "hello");
    let value = serde_json::to_value(searcher.search(&*query, &collector).unwrap()).unwrap();
    let bucket = &value["ext"]["buckets"][0];
    assert_eq!(bucket["key"].as_str(), Some("rs"), "{value}");
    assert_eq!(bucket["doc_count"].as_u64(), Some(2), "{value}");
}

#[test]
fn snippet_is_plain_text_with_double_asterisks() {
    let (_tmp, index) = create_test_file_index(
        &[("file1.txt", "line one\nhello match\nline three")],
        &FileIndexOptions::default(),
    );
    let opts = FileSearchOptions {
        snippets: true,
        ..Default::default()
    };
    let hits = search_file_index(&index, "hello", &opts);
    assert_eq!(hits.len(), 1);
    let snippet = hits[0].snippet.as_deref().expect("a snippet");
    assert!(snippet.contains("**hello**"), "got {snippet:?}");
    assert!(!snippet.contains("<b>") && !snippet.contains("</b>"));

    // A query on the path field has no term in the contents, so the fragment is
    // empty and there is no snippet.
    let hits = search_file_index(&index, "filepath:\"file1.txt\"", &opts);
    assert_eq!(hits.len(), 1, "the control: the hit itself exists");
    assert_eq!(hits[0].snippet, None);
}

#[test]
fn regex_query_returns_hits_without_lines() {
    let (_tmp, index) = create_test_file_index(
        &[("file1.txt", "hello world from pore")],
        &FileIndexOptions::default(),
    );
    let hits = search_file_index(&index, "contents:/por.*/", &FileSearchOptions::default());
    assert_eq!(hits.len(), 1);
    assert!(hits[0].lines.is_empty());
}

/// The four query paths of spec 6.5: plain lines, snippets, regex and wildcard.
fn query_kinds() -> [(&'static str, &'static str, bool); 4] {
    [
        ("plain", "hello", false),
        ("snippets", "hello", true),
        ("regex", "contents:/wor.*/", false),
        ("wildcard", "*", false),
    ]
}

fn run_kind(index: &FileIndex, query: &str, snippets: bool) -> Vec<FileHit> {
    let opts = FileSearchOptions {
        snippets,
        ..Default::default()
    };
    search_file_index(index, query, &opts)
}

/// Every kind must return exactly one hit now (the control).
fn assert_every_kind_hits(index: &FileIndex) {
    for (name, query, snippets) in query_kinds() {
        let hits = run_kind(index, query, snippets);
        assert_eq!(hits.len(), 1, "control: {name} must find the file first");
    }
}

#[test]
fn hit_whose_file_vanished_is_skipped_on_every_query_path() {
    let (tmp, index) =
        create_test_file_index(&[("a.txt", "hello world")], &FileIndexOptions::default());
    assert_every_kind_hits(&index);
    fs::remove_file(root_of(&tmp).join("a.txt")).unwrap();
    for (name, query, snippets) in query_kinds() {
        let hits = run_kind(&index, query, snippets);
        assert!(hits.is_empty(), "{name} must skip the vanished file");
    }
}

#[cfg(unix)]
#[test]
fn hit_whose_file_became_a_symlink_is_skipped_and_never_read() {
    let (tmp, index) =
        create_test_file_index(&[("a.txt", "hello world")], &FileIndexOptions::default());
    let secret = tmp.path().join("secret.txt");
    fs::write(&secret, "hello world UNIQUESECRETTOKEN\n").unwrap();
    assert_every_kind_hits(&index);
    let a = root_of(&tmp).join("a.txt");
    fs::remove_file(&a).unwrap();
    std::os::unix::fs::symlink(&secret, &a).unwrap();
    for (name, query, snippets) in query_kinds() {
        let hits = run_kind(&index, query, snippets);
        let text = serde_json::to_string(&hits).unwrap();
        assert!(
            !text.contains("UNIQUESECRETTOKEN"),
            "{name} read through the symlink: {text}"
        );
        assert!(hits.is_empty(), "{name} must skip the symlink: {text}");
    }
}

#[cfg(unix)]
#[test]
fn hit_whose_file_became_a_fifo_is_skipped_without_blocking() {
    use std::time::Duration;

    let (tmp, index) =
        create_test_file_index(&[("a.txt", "hello world")], &FileIndexOptions::default());
    assert_every_kind_hits(&index);
    let a = root_of(&tmp).join("a.txt");
    fs::remove_file(&a).unwrap();
    // `mkfifo` rather than rustix: `mkfifoat` is not in rustix's macOS API.
    match std::process::Command::new("mkfifo").arg(&a).status() {
        Ok(status) if status.success() => {}
        Ok(status) => panic!("mkfifo failed: {status}"),
        Err(err) => {
            eprintln!("skipping: mkfifo is not available ({err})");
            return;
        }
    }

    let (tx, rx) = std::sync::mpsc::channel();
    let worker = index.clone();
    std::thread::spawn(move || {
        let results: Vec<(&str, usize)> = query_kinds()
            .into_iter()
            .map(|(name, query, snippets)| (name, run_kind(&worker, query, snippets).len()))
            .collect();
        let _ = tx.send(results);
    });
    let results = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("a search over a fifo must not block");
    for (name, count) in results {
        assert_eq!(count, 0, "{name} must skip the fifo");
    }
}

#[cfg(unix)]
#[test]
fn hit_whose_parent_became_a_symlink_is_skipped() {
    let (tmp, index) = create_test_file_index(
        &[("sub/a.txt", "hello world")],
        &FileIndexOptions::default(),
    );
    let root = root_of(&tmp);
    let other = tmp.path().join("other");
    fs::create_dir_all(&other).unwrap();
    fs::write(other.join("a.txt"), "hello world UNIQUESECRETTOKEN\n").unwrap();
    assert_every_kind_hits(&index);
    fs::remove_dir_all(root.join("sub")).unwrap();
    std::os::unix::fs::symlink(&other, root.join("sub")).unwrap();
    for (name, query, snippets) in query_kinds() {
        let hits = run_kind(&index, query, snippets);
        assert!(hits.is_empty(), "{name} followed a symlinked parent");
    }
}

#[cfg(target_os = "linux")]
fn tantivy_watcher_threads() -> usize {
    fs::read_dir("/proc/self/task")
        .unwrap()
        .filter_map(|entry| fs::read_to_string(entry.unwrap().path().join("comm")).ok())
        .filter(|comm| comm.trim_end() == "thread-tantivy-")
        .count()
}

#[test]
fn reader_uses_the_manual_reload_policy() {
    #[cfg(not(target_os = "linux"))]
    eprintln!("skipped: the thread probe reads /proc/self/task, which only Linux has");
    #[cfg(target_os = "linux")]
    {
        use std::time::Duration;
        use tantivy::{IndexReader, ReloadPolicy};

        let (_tmp, index) =
            create_test_file_index(&[("a.txt", "hello world")], &FileIndexOptions::default());
        // Both readers the engine opens: search and aggregate.
        assert_eq!(
            search_file_index(&index, "hello", &FileSearchOptions::default()).len(),
            1
        );
        let query = parse_query(&index, "hello");
        let agg = FileSearchOptions {
            aggregate: Some("ext".to_string()),
            ..Default::default()
        };
        assert_eq!(index.aggregate(&*query, &agg).unwrap().len(), 1);
        // The watcher thread starts when a reader is built, so give it time to
        // show up before declaring it absent.
        for _ in 0..10 {
            assert_eq!(
                tantivy_watcher_threads(),
                0,
                "the engine's readers must not start the meta file watcher"
            );
            std::thread::sleep(Duration::from_millis(30));
        }

        // The control arm: a reader on the same index with the delayed policy
        // does start it, so the probe can see the thread.
        let reader: IndexReader = index
            .index()
            .reader_builder()
            .reload_policy(ReloadPolicy::OnCommitWithDelay)
            .try_into()
            .unwrap();
        let mut seen = false;
        for _ in 0..100 {
            if tantivy_watcher_threads() >= 1 {
                seen = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        drop(reader);
        assert!(
            seen,
            "the control arm did not find the watcher thread: the probe cannot see it"
        );
    }
}

#[test]
fn search_in_a_subdirectory_keeps_root_relative_paths() {
    use tantivy::schema::Value;

    let tmp = tempfile::TempDir::new().unwrap();
    let root = root_of(&tmp);
    let sub = root.join("sub");
    create_test_files(&root, &[("sub/x.txt", "hello sub")]);
    let sub = fs::canonicalize(sub).unwrap();
    let cache = cache_of(&tmp);
    let mut index = FileIndex::open(
        &root,
        &sub,
        Some(&cache),
        &FileIndexOptions::default(),
        &Limits::default(),
    )
    .unwrap();
    update_index(&mut index);

    let stored = {
        let searcher = index.index().reader().unwrap().searcher();
        let query = parse_query(&index, "hello");
        let top = searcher
            .search(
                &*query,
                &tantivy::collector::TopDocs::with_limit(1).order_by_score(),
            )
            .unwrap();
        let doc: tantivy::TantivyDocument = searcher.doc(top[0].1).unwrap();
        doc.get_first(*index.filepath())
            .unwrap()
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(
        stored, "sub/x.txt",
        "the stored path is relative to the root"
    );

    let hits = search_file_index(&index, "hello", &FileSearchOptions::default());
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].path, "sub/x.txt");
    assert!(!hits[0].lines.is_empty());

    #[cfg(unix)]
    {
        let other = tmp.path().join("other");
        fs::create_dir_all(&other).unwrap();
        fs::write(other.join("x.txt"), "hello sub").unwrap();
        fs::remove_dir_all(&sub).unwrap();
        std::os::unix::fs::symlink(&other, &sub).unwrap();
        let hits = search_file_index(&index, "hello", &FileSearchOptions::default());
        assert!(hits.is_empty(), "a symlinked sub must not be followed");
    }
}

/// O2 guard: the stored `filepath` is relative to the root, so a cache built for another
/// position of `dir` below the root holds paths of the wrong form. `open_existing` refuses it;
/// `open` empties it and the next update indexes the tree again, leaving one hit under the
/// new form.
#[test]
fn a_cache_built_for_another_dir_position_is_not_reused() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = root_of(&tmp);
    create_test_files(&root, &[("sub/x.txt", "hello sub")]);
    let sub = fs::canonicalize(root.join("sub")).unwrap();
    let cache = cache_of(&tmp);
    let opts = FileIndexOptions::default();
    let limits = Limits::default();

    let mut first = FileIndex::open(&root, &sub, Some(&cache), &opts, &limits).unwrap();
    update_index(&mut first);
    let hits = search_file_index(&first, "hello", &FileSearchOptions::default());
    assert_eq!(hits[0].path, "sub/x.txt");
    drop(first);

    // The same directory, now selected as the root: its position below the root is `""`.
    let err = FileIndex::open_existing(&sub, &sub, &cache, &opts, &limits)
        .expect_err("a cache for another position must be refused");
    assert_eq!(err.code, Code::IndexIncompatible);

    let mut second = FileIndex::open(&sub, &sub, Some(&cache), &opts, &limits).unwrap();
    let report = update_index(&mut second);
    // `open` emptied the cache, so the update only adds: nothing of the old form is left to remove.
    assert_eq!(report.indexed, 1, "{report:?}");
    assert_eq!(report.removed, 0, "{report:?}");
    let hits = search_file_index(&second, "hello", &FileSearchOptions::default());
    assert_eq!(hits.len(), 1, "no document of the old form is left");
    assert_eq!(hits[0].path, "x.txt");

    // The same position again is reused as it is.
    drop(second);
    let again = FileIndex::open_existing(&sub, &sub, &cache, &opts, &limits);
    assert!(again.is_ok(), "{:?}", again.err());
}

/// Capstone r1 (R1-SC-1): `open` on a cache built for another position must not leave the old
/// documents readable. Their stored paths are relative to another root, so `a.txt` would be
/// looked up under the new root and a file of the same name outside `dir` would be shown with the
/// old document's content and offsets. The cache is emptied by `open`, before any update.
#[test]
fn a_mismatched_cache_is_empty_before_the_first_update() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = root_of(&tmp);
    create_test_files(
        &root,
        &[("a.txt", "outside needle"), ("sub/a.txt", "inside needle")],
    );
    let sub = fs::canonicalize(root.join("sub")).unwrap();
    let cache = cache_of(&tmp);
    let opts = FileIndexOptions::default();
    let limits = Limits::default();

    let mut first = FileIndex::open(&sub, &sub, Some(&cache), &opts, &limits).unwrap();
    update_index(&mut first);
    let hits = search_file_index(&first, "needle", &FileSearchOptions::default());
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].path, "a.txt");
    drop(first);

    // Another position of the same directory: the root, with `dir` below it.
    let second = FileIndex::open(&root, &sub, Some(&cache), &opts, &limits).unwrap();
    let hits = search_file_index(&second, "needle", &FileSearchOptions::default());
    assert!(hits.is_empty(), "no document of the old form: {hits:?}");
}

/// Capstone r2 (R2-CA-1): the position check does not depend on the configuration. A cache built
/// for another position with ANOTHER glob has metadata that `create_index` does not return (the
/// configuration differs), but its documents are still of the old form and must be emptied too.
#[test]
fn a_mismatched_cache_is_emptied_even_when_the_configuration_differs() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = root_of(&tmp);
    create_test_files(
        &root,
        &[("a.txt", "outside needle"), ("sub/a.txt", "inside needle")],
    );
    let sub = fs::canonicalize(root.join("sub")).unwrap();
    let cache = cache_of(&tmp);
    let limits = Limits::default();
    let txt_only = FileIndexOptions {
        glob: vec!["*.txt".to_string()],
        ..FileIndexOptions::default()
    };

    let mut first = FileIndex::open(&sub, &sub, Some(&cache), &txt_only, &limits).unwrap();
    update_index(&mut first);
    drop(first);

    // Before `open` empties it, the new position is refused: the metadata of the cache is read
    // whatever its configuration (`txt_only` differs from the default used below).
    let default = FileIndexOptions::default();
    let err = FileIndex::open_existing(&root, &sub, &cache, &default, &limits)
        .expect_err("the old position is refused");
    assert_eq!(err.code, Code::IndexIncompatible);

    let second = FileIndex::open(&root, &sub, Some(&cache), &default, &limits).unwrap();
    let hits = search_file_index(&second, "needle", &FileSearchOptions::default());
    assert!(hits.is_empty(), "no document of the old form: {hits:?}");
}

/// Capstone r2: an index whose metadata file is gone (an interrupted first update, a deletion)
/// has no known position, so `open` empties it too. The probe: the documents of a cache built at
/// `(sub, sub)` were shown for `(root, sub)` as a file outside `dir`.
#[test]
fn an_index_without_metadata_is_emptied_by_open() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = root_of(&tmp);
    create_test_files(
        &root,
        &[("a.txt", "outside needle"), ("sub/a.txt", "inside needle")],
    );
    let sub = fs::canonicalize(root.join("sub")).unwrap();
    let cache = cache_of(&tmp);
    let opts = FileIndexOptions::default();
    let limits = Limits::default();

    let mut first = FileIndex::open(&sub, &sub, Some(&cache), &opts, &limits).unwrap();
    update_index(&mut first);
    drop(first);
    fs::remove_file(cache.join(pore::common::METADATA_FILE)).unwrap();

    let second = FileIndex::open(&root, &sub, Some(&cache), &opts, &limits).unwrap();
    let hits = search_file_index(&second, "needle", &FileSearchOptions::default());
    assert!(hits.is_empty(), "no document of unknown position: {hits:?}");
}

/// Capstone r1 (R1-MG-1): after a mismatch an update that finds nothing to index and nothing to
/// remove still writes the metadata, so the cache can be opened with `open_existing` afterwards
/// (the first build was over an empty tree, so no old document exists to be removed).
#[test]
fn an_update_of_an_empty_dir_on_a_mismatched_cache_writes_the_metadata() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = root_of(&tmp);
    fs::create_dir_all(root.join("sub")).unwrap();
    let sub = fs::canonicalize(root.join("sub")).unwrap();
    let cache = cache_of(&tmp);
    let opts = FileIndexOptions::default();
    let limits = Limits::default();
    let mut first = FileIndex::open(&root, &sub, Some(&cache), &opts, &limits).unwrap();
    let report = update_index(&mut first);
    assert_eq!((report.indexed, report.removed), (0, 0), "{report:?}");
    drop(first);

    let mut second = FileIndex::open(&sub, &sub, Some(&cache), &opts, &limits).unwrap();
    update_index(&mut second);
    drop(second);
    let again = FileIndex::open_existing(&sub, &sub, &cache, &opts, &limits);
    assert!(again.is_ok(), "{:?}", again.err());
}

/// Capstone r1 (peer question 3): two roots hold a directory at the same position below them.
/// The stored paths read alike (`sub/a.txt`), but they are other files, so a cache shared by the
/// two is refused or emptied the same way, and a changed file is not served from the other tree.
#[test]
fn a_cache_built_for_another_root_at_the_same_position_is_not_reused() {
    let tmp = tempfile::TempDir::new().unwrap();
    let one = fs::canonicalize(tmp.path()).unwrap().join("one");
    let two = fs::canonicalize(tmp.path()).unwrap().join("two");
    create_test_files(&one, &[("sub/a.txt", "alpha")]);
    create_test_files(&two, &[("sub/a.txt", "beta")]);
    let (sub1, sub2) = (one.join("sub"), two.join("sub"));
    let cache = cache_of(&tmp);
    let opts = FileIndexOptions::default();
    let limits = Limits::default();

    let mut first = FileIndex::open(&one, &sub1, Some(&cache), &opts, &limits).unwrap();
    update_index(&mut first);
    drop(first);

    let err = FileIndex::open_existing(&two, &sub2, &cache, &opts, &limits)
        .expect_err("another root must be refused");
    assert_eq!(err.code, Code::IndexIncompatible);

    let mut second = FileIndex::open(&two, &sub2, Some(&cache), &opts, &limits).unwrap();
    let default = FileSearchOptions::default();
    assert!(search_file_index(&second, "alpha", &default).is_empty());
    update_index(&mut second);
    assert!(search_file_index(&second, "alpha", &default).is_empty());
    assert_eq!(search_file_index(&second, "beta", &default).len(), 1);
}

/// Builds a cache at `(root, root/sub)` holding `sub/a.txt`, returns `(root, sub, cache)`.
fn cache_built_at_sub(tmp: &tempfile::TempDir) -> (PathBuf, PathBuf, PathBuf) {
    let root = root_of(tmp);
    create_test_files(
        &root,
        &[("a.txt", "outside needle"), ("sub/a.txt", "inside needle")],
    );
    let sub = fs::canonicalize(root.join("sub")).unwrap();
    let cache = cache_of(tmp);
    let mut first = FileIndex::open(
        &root,
        &sub,
        Some(&cache),
        &FileIndexOptions::default(),
        &Limits::default(),
    )
    .unwrap();
    update_index(&mut first);
    (root, sub, cache)
}

/// Test audit TA-MG-1: `open_existing` only reads. Refusing a cache built for another position
/// must not touch it (the callers hold the shared lock, `src/search.rs:365`), and the position it
/// was built for still opens afterwards.
#[test]
fn open_existing_leaves_a_mismatched_cache_untouched() {
    let tmp = tempfile::TempDir::new().unwrap();
    let (root, sub, cache) = cache_built_at_sub(&tmp);
    let opts = FileIndexOptions::default();
    let limits = Limits::default();
    let before = snapshot(&cache);

    let err = FileIndex::open_existing(&root, &root, &cache, &opts, &limits)
        .expect_err("another position must be refused");
    assert_eq!(err.code, Code::IndexIncompatible);
    assert_eq!(snapshot(&cache), before, "the refused cache is untouched");

    let index = FileIndex::open_existing(&root, &sub, &cache, &opts, &limits)
        .expect("the position it was built for still opens");
    let hits = search_file_index(&index, "inside", &FileSearchOptions::default());
    assert_eq!(hits.len(), 1, "{hits:?}");
}

/// Test audit TA-SC-1: emptying a cache keeps `pore_cache.json` (the marker the cache manager
/// reads, `PRESERVED_FILES` in `src/common.rs`), whichever way the emptying is reached.
#[test]
fn emptying_a_mismatched_cache_keeps_the_cache_marker() {
    let tmp = tempfile::TempDir::new().unwrap();
    let (root, _sub, cache) = cache_built_at_sub(&tmp);
    let marker = cache.join("pore_cache.json");
    fs::write(&marker, b"{\"marker\":true}").unwrap();

    let index = FileIndex::open(
        &root,
        &root,
        Some(&cache),
        &FileIndexOptions::default(),
        &Limits::default(),
    )
    .unwrap();
    assert!(
        search_file_index(&index, "needle", &FileSearchOptions::default()).is_empty(),
        "the old documents are gone"
    );
    assert_eq!(
        fs::read(&marker).unwrap(),
        b"{\"marker\":true}",
        "the marker survives the emptying"
    );
}

/// Test audit TA-SC-2: metadata that is present but unreadable gives no known position, so
/// `open` empties the cache exactly as for a deleted file. A check that only looked for the file's
/// existence would serve the documents of another position.
#[test]
fn an_index_with_corrupt_metadata_is_emptied_by_open() {
    let tmp = tempfile::TempDir::new().unwrap();
    let (root, sub, cache) = cache_built_at_sub(&tmp);
    fs::write(cache.join(pore::common::METADATA_FILE), b"{ not json").unwrap();

    let err = FileIndex::open_existing(
        &root,
        &sub,
        &cache,
        &FileIndexOptions::default(),
        &Limits::default(),
    )
    .expect_err("a cache with unreadable metadata is refused");
    assert_eq!(err.code, Code::IndexIncompatible);

    let index = FileIndex::open(
        &root,
        &root,
        Some(&cache),
        &FileIndexOptions::default(),
        &Limits::default(),
    )
    .unwrap();
    let hits = search_file_index(&index, "needle", &FileSearchOptions::default());
    assert!(hits.is_empty(), "no document of unknown position: {hits:?}");
}

/// Test audit TA-BS-1: the same directory opened under a root one level deeper has the same
/// `for_dir` and a different, non-empty `dir_rel` (`a/b` against `b`). Only the recorded
/// position tells the two apart, and the stored paths differ (`a/b/x.txt` against `b/x.txt`).
#[test]
fn a_cache_built_for_the_same_dir_under_a_deeper_root_is_not_reused() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = root_of(&tmp);
    create_test_files(&root, &[("a/b/x.txt", "deep needle")]);
    let upper = fs::canonicalize(root.join("a")).unwrap();
    let deep = fs::canonicalize(root.join("a").join("b")).unwrap();
    let cache = cache_of(&tmp);
    let opts = FileIndexOptions::default();
    let limits = Limits::default();

    let mut first = FileIndex::open(&root, &deep, Some(&cache), &opts, &limits).unwrap();
    update_index(&mut first);
    let default = FileSearchOptions::default();
    assert_eq!(
        search_file_index(&first, "needle", &default)[0].path,
        "a/b/x.txt"
    );
    drop(first);

    let err = FileIndex::open_existing(&upper, &deep, &cache, &opts, &limits)
        .expect_err("the same dir under another root must be refused");
    assert_eq!(err.code, Code::IndexIncompatible);

    let mut second = FileIndex::open(&upper, &deep, Some(&cache), &opts, &limits).unwrap();
    assert!(search_file_index(&second, "needle", &default).is_empty());
    update_index(&mut second);
    let hits = search_file_index(&second, "needle", &default);
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0].path, "b/x.txt");
}

#[test]
fn unusual_file_names_round_trip() {
    #[cfg(unix)]
    let names = ["a b.txt", "é.txt", "q'uote.txt", "q\"uote.txt"];
    #[cfg(not(unix))]
    let names = ["a b.txt", "é.txt", "q'uote.txt"];
    let files: Vec<(&str, &str)> = names.iter().map(|n| (*n, "hello world")).collect();
    let (_tmp, index) = create_test_file_index(&files, &FileIndexOptions::default());
    let hits = search_file_index(&index, "hello", &FileSearchOptions::default());
    assert_eq!(hits.len(), names.len());
    for name in names {
        let hit = hits
            .iter()
            .find(|h| h.path == name)
            .unwrap_or_else(|| panic!("no hit for {name:?}"));
        assert!(!hit.lines.is_empty(), "{name:?} has no lines");
    }
}

#[test]
fn limit_plus_one_sets_truncated() {
    let (_tmp, index) = create_test_file_index(
        &[("a.txt", "hello"), ("b.txt", "hello"), ("c.txt", "hello")],
        &FileIndexOptions::default(),
    );
    let query = parse_query(&index, "hello");
    let two = FileSearchOptions {
        limit: 2,
        ..Default::default()
    };
    let out = index.search(&*query, &two).unwrap();
    assert_eq!(out.hits.len(), 2);
    assert!(out.truncated);
    let three = FileSearchOptions {
        limit: 3,
        ..Default::default()
    };
    let out = index.search(&*query, &three).unwrap();
    assert_eq!(out.hits.len(), 3);
    assert!(!out.truncated);
}

#[test]
fn truncated_is_computed_after_threshold_and_vanished_hit_filtering() {
    let files = [
        ("a.txt", "hello"),
        ("b.txt", "hello filler filler filler filler filler filler"),
        (
            "c.txt",
            "hello filler filler filler filler filler filler filler filler filler filler filler",
        ),
    ];
    let (tmp, index) = create_test_file_index(&files, &FileIndexOptions::default());
    let query = parse_query(&index, "hello");
    let two = FileSearchOptions {
        limit: 2,
        ..Default::default()
    };

    // Control: three matches, a limit of two: truncated.
    let all = index
        .search(
            &*query,
            &FileSearchOptions {
                limit: 3,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(all.hits.len(), 3);
    let scores: Vec<f32> = all.hits.iter().map(|h| h.score).collect();
    assert!(scores[0] > scores[1] && scores[1] > scores[2], "{scores:?}");
    assert!(index.search(&*query, &two).unwrap().truncated);

    // A threshold that removes the lowest-scoring hit.
    let thresholded = FileSearchOptions {
        limit: 2,
        threshold: scores[2],
        ..Default::default()
    };
    let out = index.search(&*query, &thresholded).unwrap();
    assert_eq!(out.hits.len(), 2);
    assert!(!out.truncated, "the removed hit does not count");

    // A vanished file.
    let gone = all.hits[2].path.clone();
    fs::remove_file(root_of(&tmp).join(gone)).unwrap();
    let out = index.search(&*query, &two).unwrap();
    assert_eq!(out.hits.len(), 2);
    assert!(!out.truncated, "the vanished hit does not count");
}

#[test]
fn output_bytes_cap_sets_truncated() {
    let long = format!("hello {}", "word ".repeat(80));
    let names: Vec<String> = (0..10).map(|i| format!("f{i}.txt")).collect();
    let files: Vec<(&str, &str)> = names.iter().map(|n| (n.as_str(), long.as_str())).collect();
    let limits = Limits {
        max_output_bytes: 2_000,
        ..Limits::default()
    };
    let (_tmp, index) =
        create_test_file_index_with_limits(&files, &FileIndexOptions::default(), &limits);
    let query = parse_query(&index, "hello");
    let out = index
        .search(&*query, &FileSearchOptions::default())
        .unwrap();
    assert!(
        !out.hits.is_empty() && out.hits.len() < 10,
        "{}",
        out.hits.len()
    );
    assert!(out.truncated);
    assert!(serde_json::to_vec(&out.hits).unwrap().len() <= 2_000);
}

fn cache_with_docs(tmp: &tempfile::TempDir) -> (PathBuf, PathBuf) {
    let root = root_of(tmp);
    let cache = cache_of(tmp);
    let mut index = FileIndex::open(
        &root,
        &root,
        Some(&cache),
        &FileIndexOptions::default(),
        &Limits::default(),
    )
    .unwrap();
    create_test_files(&root, &[("a.txt", "hello")]);
    update_index(&mut index);
    drop(index);
    // The fixture is an index with documents and no metadata file.
    fs::remove_file(cache.join(pore::common::METADATA_FILE)).unwrap();
    (root, cache)
}

#[test]
fn open_existing_without_metadata_is_incompatible() {
    use pore::language::LanguageRef;

    let config = FileIndexOptions::default();
    let limits = Limits::default();
    let tmp = tempfile::TempDir::new().unwrap();
    let (root, cache) = cache_with_docs(&tmp);
    let meta_path = cache.join(pore::common::METADATA_FILE);
    assert!(!meta_path.exists(), "the fixture has no metadata file");

    // Missing.
    let err =
        FileIndex::open_existing(&root, &root, &cache, &config, &limits).expect_err("no metadata");
    assert_eq!(err.code, Code::IndexIncompatible, "{err}");

    // Corrupt.
    fs::write(&meta_path, "{ this is not json").unwrap();
    let err = FileIndex::open_existing(&root, &root, &cache, &config, &limits)
        .expect_err("corrupt metadata");
    assert_eq!(err.code, Code::IndexIncompatible, "{err}");

    // Written for another config.
    let other = FileIndexOptions {
        language: LanguageRef::French,
        ..Default::default()
    };
    let other_meta = serde_json::to_string(&FileMetadata::new(other, &root).unwrap()).unwrap();
    fs::write(&meta_path, other_meta).unwrap();
    let err = FileIndex::open_existing(&root, &root, &cache, &config, &limits)
        .expect_err("another config");
    assert_eq!(err.code, Code::IndexIncompatible, "{err}");

    // The control: metadata for this config opens.
    let meta = serde_json::to_string(&FileMetadata::new(config.clone(), &root).unwrap()).unwrap();
    fs::write(&meta_path, meta).unwrap();
    let index = FileIndex::open_existing(&root, &root, &cache, &config, &limits)
        .expect("matching metadata opens");
    assert_eq!(index.doc_count(), 1);
}

#[test]
fn open_existing_never_creates_a_missing_cache() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = root_of(&tmp);
    let cache = tmp.path().join("no-such-cache");
    let err = FileIndex::open_existing(
        &root,
        &root,
        &cache,
        &FileIndexOptions::default(),
        &Limits::default(),
    )
    .expect_err("nothing to open");
    assert_eq!(err.code, Code::NotFound, "{err}");
    assert!(!cache.exists(), "the directory must still be absent");
}

fn snapshot(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut out: Vec<(String, Vec<u8>)> = fs::read_dir(dir)
        .unwrap()
        .map(|e| {
            let e = e.unwrap();
            (
                e.file_name().to_string_lossy().into_owned(),
                fs::read(e.path()).unwrap(),
            )
        })
        .collect();
    out.sort();
    out
}

#[test]
fn open_existing_leaves_a_corrupt_cache_untouched() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = root_of(&tmp);
    let cache = cache_of(&tmp);
    fs::create_dir_all(&cache).unwrap();
    fs::write(cache.join("meta.json"), "garbage, not an index").unwrap();
    fs::write(cache.join("pore_cache.json"), "marker").unwrap();
    fs::write(cache.join("stray.bin"), "stray").unwrap();
    let before = snapshot(&cache);
    let err = FileIndex::open_existing(
        &root,
        &root,
        &cache,
        &FileIndexOptions::default(),
        &Limits::default(),
    )
    .expect_err("a corrupt cache cannot be opened");
    assert_eq!(err.code, Code::IndexIncompatible, "{err}");
    assert_eq!(
        snapshot(&cache),
        before,
        "nothing may be wiped or rewritten"
    );
}

#[test]
fn lines_per_hit_are_capped() {
    let content: String = (1..=50).map(|i| format!("hello line {i}\n")).collect();
    let limits = Limits {
        max_lines_per_hit: 20,
        ..Limits::default()
    };
    let (_tmp, index) = create_test_file_index_with_limits(
        &[("a.txt", content.as_str())],
        &FileIndexOptions::default(),
        &limits,
    );
    let hits = search_file_index(&index, "hello", &FileSearchOptions::default());
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].lines.len(), 20);
    assert_eq!(hits[0].lines[0].number, 1);
}

#[test]
fn unwraps_became_errors() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = root_of(&tmp);
    let limits = Limits::default();
    let opts = FileIndexOptions::default();

    // A cache path that is a regular file (upstream `file.rs:413`).
    let not_a_dir = tmp.path().join("cache-is-a-file");
    fs::write(&not_a_dir, "x").unwrap();
    assert!(FileIndex::open(&root, &root, Some(&not_a_dir), &opts, &limits).is_err());

    // A directory that does not exist (upstream `file.rs:394`).
    let missing = root.join("missing");
    let cache = cache_of(&tmp);
    assert!(FileIndex::open(&root, &missing, Some(&cache), &opts, &limits).is_err());
}

#[test]
fn line_numbers_do_not_drift_after_a_long_token() {
    // A 64-character hash is one token above the 40-byte filter. The filter drops
    // it without renumbering, so the line count must not lose a position for it.
    let hash = "a".repeat(32) + &"b".repeat(32);
    let hashes = [hash.as_str(); 10].join(" ");
    let content = format!("{hashes}\nsecond line has words\nthe needle is here\nlast line");
    let (_tmp, index) = create_test_file_index(
        &[("lock.txt", content.as_str())],
        &FileIndexOptions::default(),
    );
    let results = search_file_index(&index, "needle", &FileSearchOptions::default());
    assert_eq!(results.len(), 1);
    let lines = &results[0].lines;
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0].number, 3);
    assert!(lines[0].text.contains("needle"));
}

#[test]
fn one_oversize_hit_does_not_blank_the_other_hits() {
    // A single line of 300 KB is over the output budget on its own. It must not
    // take the smaller hit down with it.
    // The term is repeated, so that this file scores above the small one.
    let big = "needle word ".repeat(25_000);
    let (_tmp, index) = create_test_file_index(
        &[("big.txt", big.as_str()), ("small.txt", "needle small")],
        &FileIndexOptions::default(),
    );
    let out = index
        .search(
            &*parse_query(&index, "needle"),
            &FileSearchOptions::default(),
        )
        .unwrap();
    let names: Vec<String> = out.hits.iter().map(|h| h.path.clone()).collect();
    assert!(
        names.contains(&"small.txt".to_string()),
        "hits: {names:?}, truncated: {}",
        out.truncated
    );
    let total: usize = out
        .hits
        .iter()
        .map(|h| serde_json::to_vec(h).unwrap().len())
        .sum();
    assert!(total <= Limits::default().max_output_bytes, "{total}");
}

#[test]
fn a_hit_over_the_budget_on_its_own_is_skipped_not_fatal() {
    // With a small budget even a capped line does not fit: the hit is skipped and
    // the smaller hit after it is kept.
    let big = "needle word ".repeat(2_000);
    let limits = Limits {
        max_output_bytes: 1_000,
        ..Limits::default()
    };
    let (_tmp, index) = create_test_file_index_with_limits(
        &[("big.txt", big.as_str()), ("small.txt", "needle small")],
        &FileIndexOptions::default(),
        &limits,
    );
    let out = index
        .search(
            &*parse_query(&index, "needle"),
            &FileSearchOptions::default(),
        )
        .unwrap();
    let names: Vec<String> = out.hits.iter().map(|h| h.path.clone()).collect();
    assert_eq!(names, ["small.txt"]);
    assert!(out.truncated);
}

#[test]
fn a_long_line_is_cut_on_a_character_boundary() {
    // 3000 two-byte characters in one line.
    let line = format!("needle {}", "é".repeat(3_000));
    let (_tmp, index) =
        create_test_file_index(&[("long.txt", line.as_str())], &FileIndexOptions::default());
    let results = search_file_index(&index, "needle", &FileSearchOptions::default());
    let text = &results[0].lines[0].text;
    assert!(text.len() <= 2_003, "{}", text.len());
    assert!(text.ends_with("..."));
    assert!(text.starts_with("needle é"));
}

/// Capstone r2, A2: a query handed over as `&Box<dyn Query>` is a `Box`, not a
/// `BooleanQuery`, and must still skip its negated clauses.
#[test]
fn a_boxed_query_skips_negated_clauses_too() {
    let mut body = String::new();
    for _ in 0..25 {
        body.push_str("foo only\n");
    }
    body.push_str("actualneedle\n");
    let (_tmp, index) =
        create_test_file_index(&[("main.rs", body.as_str())], &FileIndexOptions::default());
    let query = parse_query(&index, "+actualneedle -\"foo bar\"");
    let out = index.search(&query, &FileSearchOptions::default()).unwrap();
    assert_eq!(out.hits.len(), 1);
    let numbers: Vec<u32> = out.hits[0].lines.iter().map(|l| l.number).collect();
    assert_eq!(numbers, vec![26]);
}

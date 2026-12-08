// Copyright 2026 Costas Kirgoussios
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Source-available software. It is NOT open source.
// Licensed under the PolyForm Noncommercial License 1.0.0 (LICENSE) together
// with the additional terms in LICENSE-ADDENDUM (evaluation grant,
// anti-circumvention). See both files at the repository root.

//! `search`, `index_status` and `index_clear` with the two-phase lock protocol
//! (spec 5, 6.6, 9).

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use pore::cache;
use pore::common::{METADATA_FILE, SCHEMA_VERSION};
use pore::file::{FileIndex, FileIndexOptions};
use pore::jq::WorkerCommand;
use pore::language::LanguageRef;
use pore::layout::{cache_key, Layout, Marker, MARKER_FILE};
use pore::lock::lock_path;
use pore::search::{index_clear, index_status, search, Env, SearchRequest, SearchResponse};
use pore::{Code, Limits};
use serde_json::{json, Value};

/// A workspace root, the storage directories and an `Env`, all in sibling
/// temporary directories (the cache base is never inside a root).
struct Fx {
    _tmp: tempfile::TempDir,
    base: PathBuf,
    root: PathBuf,
    env: Env,
}

fn new_env(base: &Path, roots: Vec<PathBuf>) -> Env {
    let layout = Layout::new(&base.join("cache"), &base.join("data")).unwrap();
    Env {
        layout,
        limits: Limits::default(),
        roots,
        jq: WorkerCommand::new(PathBuf::from(env!("CARGO_BIN_EXE_pore-jq-worker"))),
        hooks: Default::default(),
    }
}

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn fx(files: &[(&str, &str)]) -> Fx {
    let tmp = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(tmp.path()).unwrap();
    let root = base.join("ws");
    fs::create_dir_all(&root).unwrap();
    let root = fs::canonicalize(root).unwrap();
    for (rel, content) in files {
        write(&root, rel, content);
    }
    let env = new_env(&base, vec![root.clone()]);
    Fx {
        _tmp: tmp,
        base,
        root,
        env,
    }
}

/// A second workspace root next to the first, in the same tempdir.
fn second_root(fx: &Fx, files: &[(&str, &str)]) -> PathBuf {
    let root = fx.base.join("ws2");
    fs::create_dir_all(&root).unwrap();
    let root = fs::canonicalize(root).unwrap();
    for (rel, content) in files {
        write(&root, rel, content);
    }
    root
}

fn req(query: &str) -> SearchRequest {
    SearchRequest {
        query: query.to_string(),
        ..SearchRequest::default()
    }
}

fn req_dir(query: &str, dir: &str) -> SearchRequest {
    SearchRequest {
        dir: Some(dir.to_string()),
        ..req(query)
    }
}

fn s(p: &Path) -> String {
    p.to_str().unwrap().to_string()
}

fn as_json(r: &SearchResponse) -> Value {
    serde_json::to_value(r).unwrap()
}

fn hit_paths(r: &SearchResponse) -> Vec<String> {
    as_json(r)["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["path"].as_str().unwrap().to_string())
        .collect()
}

fn truncated(r: &SearchResponse) -> bool {
    as_json(r)["truncated"].as_bool().unwrap()
}

fn key_of(root: &Path, dir: &Path, language: &str, glob: &[&str]) -> String {
    let glob: Vec<String> = glob.iter().map(|g| g.to_string()).collect();
    cache_key(root, dir, language, &glob)
}

fn live(env: &Env, key: &str) -> PathBuf {
    env.layout.caches.join(key)
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn mtime(path: &Path) -> SystemTime {
    fs::metadata(path).unwrap().modified().unwrap()
}

/// At `<caches>/<key>` there is nothing, or a marker and an index that opens.
fn assert_absent_or_sound(env: &Env, root: &Path, dir: &Path, key: &str) {
    let path = live(env, key);
    if !path.exists() {
        return;
    }
    assert!(
        path.join(MARKER_FILE).is_file(),
        "a marker-less directory remains at {}",
        path.display()
    );
    FileIndex::open_existing(root, dir, &path, &FileIndexOptions::default(), &env.limits)
        .expect("the cache that remains must hold a valid index");
}

/// A child process that holds a lock until it is killed or dropped.
struct Holder {
    child: Child,
}

impl Holder {
    fn spawn(locks: &Path, dir: &Path, mode: &str) -> Holder {
        let mut child = Command::new(env!("CARGO_BIN_EXE_pore-hold-lock"))
            .arg(locks)
            .arg(dir)
            .arg(mode)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.as_mut().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert_eq!(line.trim(), "locked", "the helper did not take the lock");
        Holder { child }
    }
}

impl Drop for Holder {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn counter() -> (Arc<AtomicUsize>, Arc<dyn Fn() + Send + Sync>) {
    let n = Arc::new(AtomicUsize::new(0));
    let n2 = n.clone();
    (
        n,
        Arc::new(move || {
            n2.fetch_add(1, Ordering::SeqCst);
        }),
    )
}

/// Neither a cache nor a lock file exists: the call stopped before creating anything.
fn assert_nothing_created(env: &Env) {
    assert_eq!(entries(&env.layout.caches), Vec::<String>::new());
    assert_eq!(entries(&env.layout.locks), Vec::<String>::new());
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// The marker a plain English search of `root` itself records.
fn requested_marker(root: &Path) -> Marker {
    Marker {
        schema_version: SCHEMA_VERSION,
        root: root.to_path_buf(),
        dir: root.to_path_buf(),
        language: "english".to_string(),
        glob: Vec::new(),
    }
}

fn marker_of(env: &Env, key: &str) -> Option<Marker> {
    let bytes = fs::read(live(env, key).join(MARKER_FILE)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn set_marker(dir: &Path, marker: &Marker) {
    fs::write(dir.join(MARKER_FILE), serde_json::to_vec(marker).unwrap()).unwrap();
}

/// A copy of a valid cache built for a DIFFERENT tree (one file, `other.txt`),
/// kept outside the caches directory.
fn foreign_cache(f: &Fx) -> PathBuf {
    let other = fx(&[("other.txt", "needle")]);
    search(&other.env, &req("needle")).unwrap();
    let key = key_of(&other.root, &other.root, "english", &[]);
    let staging = f.base.join("staging");
    copy_dir(&live(&other.env, &key), &staging);
    staging
}

/// A cache budget that fits the larger of the caches of `a` and `b` but not
/// both; measured under the default budget, and the caches are cleared again.
fn one_cache_budget(f: &Fx) -> u64 {
    search(&f.env, &req_dir("needle", "a")).unwrap();
    search(&f.env, &req_dir("needle", "b")).unwrap();
    let sizes: Vec<u64> = cache::list(&f.env.layout)
        .unwrap()
        .iter()
        .map(|c| c.bytes)
        .collect();
    assert_eq!(sizes.len(), 2);
    let (big, small) = (*sizes.iter().max().unwrap(), *sizes.iter().min().unwrap());
    index_clear(&f.env, None).unwrap();
    assert!(cache::list(&f.env.layout).unwrap().is_empty());
    big + small / 2
}

#[test]
fn empty_tree_returns_no_hits() {
    let f = fx(&[]);
    let r = search(&f.env, &req("needle")).unwrap();
    let v = as_json(&r);
    assert_eq!(v["root"], s(&f.root));
    assert_eq!(v["hits"], json!([]));
    assert_eq!(v["truncated"], json!(false));
}

#[test]
fn blank_query_is_bad_argument() {
    let f = fx(&[("a.txt", "needle")]);
    for q in ["", "   ", "\n\t"] {
        let e = search(&f.env, &req(q)).unwrap_err();
        assert_eq!(e.code, Code::BadArgument, "query {q:?}");
    }
}

#[test]
fn invalid_requests_do_not_start_an_update() {
    let files: Vec<(String, String)> = (0..300)
        .map(|i| (format!("d{}/f{i}.txt", i % 10), "needle text".to_string()))
        .collect();
    let refs: Vec<(&str, &str)> = files
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    let mut f = fx(&refs);
    let (updates, on_update) = counter();
    f.env.hooks.on_update = Some(on_update);

    let e = search(&f.env, &req("   ")).unwrap_err();
    assert_eq!(e.code, Code::BadArgument);

    let e = search(
        &f.env,
        &SearchRequest {
            aggregate: Some("language".to_string()),
            ..req("needle")
        },
    )
    .unwrap_err();
    assert_eq!(e.code, Code::BadArgument);

    let long = "x".repeat(f.env.limits.jq.max_filter_bytes + 1);
    let e = search(
        &f.env,
        &SearchRequest {
            jq: Some(long),
            ..req("needle")
        },
    )
    .unwrap_err();
    assert_eq!(e.code, Code::TooLarge);

    assert_eq!(updates.load(Ordering::SeqCst), 0, "no update may start");
    assert_nothing_created(&f.env);
}

#[test]
fn invalid_glob_is_bad_argument_and_creates_nothing() {
    let f = fx(&[("a.txt", "needle")]);
    let e = search(
        &f.env,
        &SearchRequest {
            glob: vec!["[a".to_string()],
            ..req("needle")
        },
    )
    .unwrap_err();
    assert_eq!(e.code, Code::BadArgument);
    assert_nothing_created(&f.env);
}

#[test]
fn dir_that_is_a_file_is_not_found_and_creates_nothing() {
    let f = fx(&[("a.txt", "needle")]);
    let e = search(&f.env, &req_dir("needle", "a.txt")).unwrap_err();
    assert_eq!(e.code, Code::NotFound);
    assert_nothing_created(&f.env);
}

#[test]
fn aggregate_other_field_is_bad_argument() {
    let f = fx(&[("a.txt", "needle")]);
    let e = search(
        &f.env,
        &SearchRequest {
            aggregate: Some("language".to_string()),
            ..req("needle")
        },
    )
    .unwrap_err();
    assert_eq!(e.code, Code::BadArgument);
}

#[test]
fn jq_response_keeps_the_search_truncation() {
    let f = fx(&[("a.txt", "needle"), ("b.txt", "needle")]);
    let r = search(
        &f.env,
        &SearchRequest {
            limit: Some(1),
            jq: Some(".".to_string()),
            ..req("needle")
        },
    )
    .unwrap();
    let v = as_json(&r);
    assert_eq!(v["root"], s(&f.root));
    assert_eq!(v["results"].as_array().unwrap().len(), 1);
    assert_eq!(v["results"][0].as_array().unwrap().len(), 1);
    assert_eq!(v["truncated"], json!(true), "the jq run itself was not cut");
}

#[test]
fn aggregate_with_jq_receives_the_buckets_array() {
    let f = fx(&[("a.txt", "needle"), ("b.txt", "needle"), ("c.rs", "needle")]);
    let r = search(
        &f.env,
        &SearchRequest {
            aggregate: Some("ext".to_string()),
            jq: Some("map(.count)".to_string()),
            ..req("needle")
        },
    )
    .unwrap();
    let v = as_json(&r);
    assert_eq!(v["root"], s(&f.root));
    assert_eq!(v["results"], json!([[2, 1]]));
    assert_eq!(v["truncated"], json!(false));
}

#[test]
fn search_output_bytes_cap_sets_truncated() {
    let mut f = fx(&[
        ("a.txt", "needle"),
        ("b.txt", "needle"),
        ("c.txt", "needle"),
        ("d.txt", "needle"),
        ("e.txt", "needle"),
    ]);
    f.env.limits.max_output_bytes = 250;
    let r = search(&f.env, &req("needle")).unwrap();
    assert!(hit_paths(&r).len() < 5, "{r:?}");
    assert!(truncated(&r));
}

#[test]
fn search_finds_a_file_and_echoes_the_root() {
    let f = fx(&[("a.txt", "one\nneedle here\nthree"), ("b.txt", "nothing")]);
    let r = search(&f.env, &req("needle")).unwrap();
    let v = as_json(&r);
    assert_eq!(v["root"], s(&f.root));
    assert_eq!(hit_paths(&r), ["a.txt"]);
    assert_eq!(v["hits"][0]["lines"][0]["number"], json!(2));
    assert_eq!(v["hits"][0]["lines"][0]["text"], json!("needle here"));
    assert_eq!(v["truncated"], json!(false));
}

#[test]
fn dir_subdirectory_returns_root_relative_paths() {
    let f = fx(&[
        ("top.txt", "one\nneedle here\nthree"),
        ("sub/a.txt", "one\nneedle here\nthree"),
    ]);
    let r = search(&f.env, &req_dir("needle", "sub")).unwrap();
    let v = as_json(&r);
    assert_eq!(v["root"], s(&f.root));
    assert_eq!(hit_paths(&r), ["sub/a.txt"]);
    assert_eq!(v["hits"][0]["lines"][0]["number"], json!(2));
    assert_eq!(v["hits"][0]["lines"][0]["text"], json!("needle here"));
}

#[test]
fn second_search_does_not_reindex() {
    let f = fx(&[("a.txt", "needle")]);
    let key = key_of(&f.root, &f.root, "english", &[]);
    search(&f.env, &req("needle")).unwrap();
    let meta = live(&f.env, &key).join(METADATA_FILE);
    let before = mtime(&meta);
    std::thread::sleep(Duration::from_millis(50));
    let r = search(&f.env, &req("needle")).unwrap();
    assert_eq!(hit_paths(&r), ["a.txt"]);
    assert_eq!(mtime(&meta), before, "the second search re-indexed");
}

#[test]
fn rebuild_reindexes() {
    let f = fx(&[("a.txt", "needle")]);
    let key = key_of(&f.root, &f.root, "english", &[]);
    search(&f.env, &req("needle")).unwrap();
    let meta = live(&f.env, &key).join(METADATA_FILE);
    let before = mtime(&meta);
    std::thread::sleep(Duration::from_millis(50));
    let r = search(
        &f.env,
        &SearchRequest {
            rebuild: true,
            ..req("needle")
        },
    )
    .unwrap();
    assert_eq!(hit_paths(&r), ["a.txt"]);
    assert_ne!(mtime(&meta), before, "rebuild did not re-index");
}

#[test]
fn rebuild_on_a_new_cache_updates_once() {
    let mut f = fx(&[("a.txt", "needle")]);
    let future = fs::File::options()
        .write(true)
        .open(f.root.join("a.txt"))
        .unwrap();
    future
        .set_modified(SystemTime::now() + Duration::from_secs(3600))
        .unwrap();
    drop(future);
    let (updates, on_update) = counter();
    f.env.hooks.on_update = Some(on_update);
    let r = search(
        &f.env,
        &SearchRequest {
            rebuild: true,
            ..req("needle")
        },
    )
    .unwrap();
    assert_eq!(updates.load(Ordering::SeqCst), 1);
    assert_eq!(hit_paths(&r), ["a.txt"], "exactly one hit for the file");
}

#[test]
fn dir_outside_roots_is_outside_roots() {
    let f = fx(&[("a.txt", "needle")]);
    let other = f.base.join("elsewhere");
    fs::create_dir_all(&other).unwrap();
    let e = search(&f.env, &req_dir("needle", &s(&other))).unwrap_err();
    assert_eq!(e.code, Code::OutsideRoots);
}

#[test]
fn dir_naming_a_hidden_directory_is_bad_argument() {
    let f = fx(&[(".secret/a.txt", "needle"), ("b.txt", "needle")]);
    let e = search(&f.env, &req_dir("needle", ".secret")).unwrap_err();
    assert_eq!(e.code, Code::BadArgument);
    assert_nothing_created(&f.env);
    let r = search(&f.env, &req("needle")).unwrap();
    assert_eq!(hit_paths(&r), ["b.txt"], "a hidden file is never a result");
}

#[test]
fn dir_below_a_gitignored_directory_is_bad_argument() {
    let f = fx(&[
        (".gitignore", "ignored/\n"),
        ("ignored/sub/a.txt", "needle"),
        ("b.txt", "needle"),
    ]);
    fs::create_dir_all(f.root.join(".git")).unwrap();
    let e = search(&f.env, &req_dir("needle", "ignored/sub")).unwrap_err();
    assert_eq!(e.code, Code::BadArgument);
    assert_nothing_created(&f.env);
}

#[test]
fn with_two_roots_dir_selects_each_and_echoes_it() {
    let mut f = fx(&[("a.txt", "needle")]);
    let b = second_root(&f, &[("b.txt", "needle")]);
    f.env.roots = vec![f.root.clone(), b.clone()];

    let r = search(&f.env, &req("needle")).unwrap();
    assert_eq!(as_json(&r)["root"], s(&f.root));
    assert_eq!(hit_paths(&r), ["a.txt"]);

    let r = search(&f.env, &req_dir("needle", &s(&b))).unwrap();
    assert_eq!(as_json(&r)["root"], s(&b));
    assert_eq!(hit_paths(&r), ["b.txt"]);
}

#[test]
fn language_changes_the_cache_key() {
    let f = fx(&[("a.txt", "needle")]);
    let english = key_of(&f.root, &f.root, "english", &[]);
    let german = key_of(&f.root, &f.root, "german", &[]);
    assert_ne!(english, german);
    search(&f.env, &req("needle")).unwrap();
    let meta = live(&f.env, &english).join(METADATA_FILE);
    let before = mtime(&meta);
    std::thread::sleep(Duration::from_millis(50));
    search(
        &f.env,
        &SearchRequest {
            language: Some(LanguageRef::German),
            ..req("needle")
        },
    )
    .unwrap();
    let mut names = entries(&f.env.layout.caches);
    names.sort();
    let mut expected = vec![english.clone(), german];
    expected.sort();
    assert_eq!(names, expected);
    assert_eq!(mtime(&meta), before, "the first cache was touched");
}

#[test]
fn glob_changes_the_cache_key() {
    let f = fx(&[("a.txt", "needle"), ("b.rs", "needle")]);
    let plain = key_of(&f.root, &f.root, "english", &[]);
    let globbed = key_of(&f.root, &f.root, "english", &["*.txt"]);
    assert_ne!(plain, globbed);
    let r = search(&f.env, &req("needle")).unwrap();
    assert_eq!(hit_paths(&r).len(), 2);
    let r = search(
        &f.env,
        &SearchRequest {
            glob: vec!["*.txt".to_string()],
            ..req("needle")
        },
    )
    .unwrap();
    assert_eq!(hit_paths(&r), ["a.txt"]);
    let mut names = entries(&f.env.layout.caches);
    names.sort();
    let mut expected = vec![plain, globbed];
    expected.sort();
    assert_eq!(names, expected);
}

#[test]
fn limit_is_clamped_to_max() {
    let mut f = fx(&[
        ("a.txt", "needle"),
        ("b.txt", "needle"),
        ("c.txt", "needle"),
        ("d.txt", "needle"),
    ]);
    f.env.limits.max_limit = 2;
    let r = search(
        &f.env,
        &SearchRequest {
            limit: Some(1000),
            ..req("needle")
        },
    )
    .unwrap();
    assert_eq!(hit_paths(&r).len(), 2);
    assert!(truncated(&r));
    let r = search(
        &f.env,
        &SearchRequest {
            limit: Some(0),
            ..req("needle")
        },
    )
    .unwrap();
    assert_eq!(hit_paths(&r).len(), 1, "a limit of 0 clamps up to 1");
}

#[test]
fn aggregate_ext_returns_numeric_counts() {
    let f = fx(&[("a.txt", "needle"), ("b.txt", "needle"), ("c.rs", "needle")]);
    let r = search(
        &f.env,
        &SearchRequest {
            aggregate: Some("ext".to_string()),
            ..req("needle")
        },
    )
    .unwrap();
    let v = as_json(&r);
    assert_eq!(v["root"], s(&f.root));
    assert!(v.get("hits").is_none());
    let buckets = v["buckets"].as_array().unwrap();
    assert_eq!(buckets.len(), 2);
    for b in buckets {
        assert!(b["count"].is_u64(), "count must be a JSON number: {b}");
        assert!(b["key"].is_string());
        assert!(b.get("doc_count").is_none(), "the raw Tantivy JSON leaked");
    }
    assert_eq!(buckets[0]["count"], json!(2));
}

#[test]
fn jq_result_is_cut_between_outputs() {
    let mut f = fx(&[
        ("a.txt", "needle"),
        ("b.txt", "needle"),
        ("c.txt", "needle"),
        ("d.txt", "needle"),
        ("e.txt", "needle"),
        ("f.txt", "needle"),
    ]);
    f.env.limits.jq.max_bytes = 400;
    let r = search(
        &f.env,
        &SearchRequest {
            jq: Some(".[]".to_string()),
            ..req("needle")
        },
    )
    .unwrap();
    let v = as_json(&r);
    let results = v["results"].as_array().unwrap();
    assert!(
        !results.is_empty() && results.len() < 6,
        "{}",
        results.len()
    );
    for item in results {
        assert!(item["path"].is_string(), "a whole hit: {item}");
        assert!(item["score"].is_number());
    }
    assert_eq!(v["truncated"], json!(true));
}

#[test]
fn cache_over_budget_is_too_large_and_purged() {
    let mut f = fx(&[("a.txt", "needle")]);
    f.env.limits.cache_budget_bytes = 1;
    let key = key_of(&f.root, &f.root, "english", &[]);
    let e = search(&f.env, &req("needle")).unwrap_err();
    assert_eq!(e.code, Code::TooLarge);
    assert!(!live(&f.env, &key).exists());
    assert!(cache::list(&f.env.layout).unwrap().is_empty());
}

/// Every file below `dir` with its size (recursive).
fn tree_files(dir: &Path) -> Vec<(PathBuf, u64)> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        let Ok(entries) = fs::read_dir(&next) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            match entry.metadata() {
                Ok(m) if m.is_dir() => pending.push(path),
                Ok(m) => found.push((path, m.len())),
                Err(_) => {}
            }
        }
    }
    found
}

#[test]
fn too_large_update_of_a_cached_workspace_purges_the_cache() {
    let mut f = fx(&[("a.txt", "needle one"), ("b.txt", "needle two")]);
    let key = key_of(&f.root, &f.root, "english", &[]);
    search(&f.env, &req("needle")).unwrap();
    assert!(live(&f.env, &key).exists());

    // The tree grows past the cap: the update indexes files it meets before the
    // cap, then fails. Whatever it wrote must not stay behind.
    for i in 0..6 {
        write(
            &f.root,
            &format!("new{i}.txt"),
            &format!("needle fresh {i}"),
        );
    }
    f.env.limits.max_files = 3;
    let e = search(&f.env, &req("needle")).unwrap_err();
    assert_eq!(e.code, Code::TooLarge);
    let after_first = tree_files(&f.env.layout.caches);
    assert!(!live(&f.env, &key).exists(), "the cache is removed");

    let e = search(&f.env, &req("needle")).unwrap_err();
    assert_eq!(e.code, Code::TooLarge);
    let after_second = tree_files(&f.env.layout.caches);
    assert!(
        after_second.len() <= after_first.len()
            && after_second.iter().map(|x| x.1).sum::<u64>()
                <= after_first.iter().map(|x| x.1).sum::<u64>(),
        "a failing search must not grow the cache directory: {} files before, {} after",
        after_first.len(),
        after_second.len()
    );
}

#[test]
fn eviction_removes_an_old_cache_after_a_search() {
    let files = [
        ("a/one.txt", "needle alpha beta gamma"),
        ("b/one.txt", "needle alpha beta gamma"),
    ];
    let mut f = fx(&files);
    let dir_a = f.root.join("a");
    let dir_b = f.root.join("b");
    let key_a = key_of(&f.root, &dir_a, "english", &[]);
    let key_b = key_of(&f.root, &dir_b, "english", &[]);

    f.env.limits.cache_budget_bytes = one_cache_budget(&f);
    search(&f.env, &req_dir("needle", "a")).unwrap();
    std::thread::sleep(Duration::from_millis(50));
    search(&f.env, &req_dir("needle", "b")).unwrap();
    assert!(!live(&f.env, &key_a).exists(), "the older cache stays");
    assert!(live(&f.env, &key_b).join(MARKER_FILE).is_file());
}

#[test]
fn query_phase_retry_after_the_cache_vanished() {
    let mut f = fx(&[("a.txt", "needle")]);
    let key = key_of(&f.root, &f.root, "english", &[]);

    // One deletion between the phases: the retry succeeds.
    let deleted = Arc::new(AtomicUsize::new(0));
    let d = deleted.clone();
    f.env.hooks.between_phases = Some(Arc::new(move |dir: &Path| {
        if d.fetch_add(1, Ordering::SeqCst) == 0 {
            fs::remove_dir_all(dir).unwrap();
        }
    }));
    let r = search(&f.env, &req("needle")).unwrap();
    assert_eq!(hit_paths(&r), ["a.txt"]);
    assert_eq!(
        deleted.load(Ordering::SeqCst),
        2,
        "the update phase ran twice"
    );
    assert_absent_or_sound(&f.env, &f.root, &f.root, &key);

    // A deletion after every update phase: Busy after the one retry.
    index_clear(&f.env, None).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let c = calls.clone();
    f.env.hooks.between_phases = Some(Arc::new(move |dir: &Path| {
        c.fetch_add(1, Ordering::SeqCst);
        fs::remove_dir_all(dir).unwrap();
    }));
    let e = search(&f.env, &req("needle")).unwrap_err();
    assert_eq!(e.code, Code::Busy);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_absent_or_sound(&f.env, &f.root, &f.root, &key);
}

#[test]
fn busy_when_another_process_holds_the_lock() {
    let mut f = fx(&[("a.txt", "needle")]);
    let key = key_of(&f.root, &f.root, "english", &[]);
    search(&f.env, &req("needle")).unwrap();
    let _holder = Holder::spawn(&f.env.layout.locks, &live(&f.env, &key), "exclusive");
    f.env.limits.deadline = Duration::from_millis(500);
    let start = Instant::now();
    let e = search(&f.env, &req("needle")).unwrap_err();
    assert_eq!(e.code, Code::Busy);
    assert!(
        start.elapsed() < Duration::from_millis(1500),
        "{:?}",
        start.elapsed()
    );
}

#[test]
fn two_threads_searching_the_same_workspace_end_in_success_or_busy_and_the_index_is_intact() {
    let f = fx(&[("a.txt", "needle one"), ("b.txt", "other")]);
    let key = key_of(&f.root, &f.root, "english", &[]);
    for round in 0..8 {
        if round % 2 == 0 {
            // Some rounds start from nothing, so both threads build.
            let _ = index_clear(&f.env, None);
        }
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..2)
                .map(|_| scope.spawn(|| search(&f.env, &req("needle"))))
                .collect();
            for h in handles {
                match h.join().unwrap() {
                    Ok(r) => assert_eq!(hit_paths(&r), ["a.txt"]),
                    Err(e) => assert_eq!(e.code, Code::Busy, "{e}"),
                }
            }
        });
    }
    let r = search(&f.env, &req("needle")).unwrap();
    assert_eq!(hit_paths(&r), ["a.txt"]);
    assert_absent_or_sound(&f.env, &f.root, &f.root, &key);
}

#[test]
fn an_indexing_timeout_releases_the_lock_and_the_cache_is_purged() {
    let mut f = fx(&[("a.txt", "needle"), ("b.txt", "needle")]);
    let key = key_of(&f.root, &f.root, "english", &[]);
    let normal = f.env.limits.deadline;

    // A new cache: the populate times out and nothing is left.
    f.env.limits.deadline = Duration::ZERO;
    let e = search(&f.env, &req("needle")).unwrap_err();
    assert_eq!(e.code, Code::Timeout);
    assert!(!live(&f.env, &key).exists());

    // An existing cache: the incremental update times out and the cache is purged.
    f.env.limits.deadline = normal;
    search(&f.env, &req("needle")).unwrap();
    assert!(live(&f.env, &key).join(MARKER_FILE).is_file());
    write(&f.root, "c.txt", "needle");
    f.env.limits.deadline = Duration::ZERO;
    let e = search(&f.env, &req("needle")).unwrap_err();
    assert_eq!(e.code, Code::Timeout);
    assert!(!live(&f.env, &key).exists(), "the cache must be purged");

    // The lock is free and a normal search works.
    f.env.limits.deadline = normal;
    let r = search(&f.env, &req("needle")).unwrap();
    assert_eq!(hit_paths(&r).len(), 3);
}

#[test]
fn status_takes_a_shared_lock() {
    let mut f = fx(&[("a.txt", "needle")]);
    let key = key_of(&f.root, &f.root, "english", &[]);
    search(&f.env, &req("needle")).unwrap();
    f.env.limits.deadline = Duration::from_millis(500);
    {
        let _holder = Holder::spawn(&f.env.layout.locks, &live(&f.env, &key), "exclusive");
        let e = index_status(&f.env, None).unwrap_err();
        assert_eq!(e.code, Code::Busy);
    }
    let _holder = Holder::spawn(&f.env.layout.locks, &live(&f.env, &key), "shared");
    let status = index_status(&f.env, None).unwrap();
    assert_eq!(status.indexes.len(), 1);
}

#[test]
fn status_never_creates_a_missing_cache() {
    let f = fx(&[("a.txt", "needle")]);
    let status = index_status(&f.env, None).unwrap();
    assert_eq!(status.root, s(&f.root));
    assert!(status.indexes.is_empty());
    assert_eq!(entries(&f.env.layout.caches), Vec::<String>::new());
    assert_eq!(entries(&f.env.layout.locks), Vec::<String>::new());
}

#[test]
fn clear_leaves_another_roots_caches_alone() {
    let mut f = fx(&[("a.txt", "needle")]);
    let b = second_root(&f, &[("b.txt", "needle")]);
    f.env.roots = vec![f.root.clone(), b.clone()];
    search(&f.env, &req("needle")).unwrap();
    search(&f.env, &req_dir("needle", &s(&b))).unwrap();
    let key_a = key_of(&f.root, &f.root, "english", &[]);
    let key_b = key_of(&b, &b, "english", &[]);
    let lock_a = lock_path(&f.env.layout.locks, &live(&f.env, &key_a)).unwrap();
    let lock_b = lock_path(&f.env.layout.locks, &live(&f.env, &key_b)).unwrap();
    assert!(lock_a.exists() && lock_b.exists());

    let cleared = index_clear(&f.env, None).unwrap();
    assert_eq!(cleared.root, s(&f.root));
    assert_eq!(cleared.removed, 1);
    assert!(!live(&f.env, &key_a).exists());
    assert!(!lock_a.exists());
    assert!(live(&f.env, &key_b).join(MARKER_FILE).is_file());
    assert!(lock_b.exists());
}

#[test]
fn status_and_clear_cover_subdirectory_caches_of_a_second_root() {
    let mut f = fx(&[("a.txt", "needle")]);
    let b = second_root(&f, &[("b.txt", "needle"), ("sub/c.txt", "needle")]);
    f.env.roots = vec![f.root.clone(), b.clone()];
    search(&f.env, &req("needle")).unwrap();
    search(&f.env, &req_dir("needle", &s(&b))).unwrap();
    search(&f.env, &req_dir("needle", &s(&b.join("sub")))).unwrap();

    let status = index_status(&f.env, Some(&s(&b))).unwrap();
    assert_eq!(status.root, s(&b));
    let mut dirs: Vec<String> = status.indexes.iter().map(|e| e.dir.clone()).collect();
    dirs.sort();
    assert_eq!(dirs, [s(&b), s(&b.join("sub"))]);

    let cleared = index_clear(&f.env, Some(&s(&b))).unwrap();
    assert_eq!(cleared.root, s(&b));
    assert_eq!(cleared.removed, 2);
    let left = cache::list(&f.env.layout).unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].marker.root, f.root);
}

fn plant(env: &Env, key: &str, root: &Path, schema_version: u32, junk: Option<&str>) {
    let dir = live(env, key);
    fs::create_dir_all(&dir).unwrap();
    let marker = Marker {
        schema_version,
        root: root.to_path_buf(),
        dir: root.to_path_buf(),
        language: "english".to_string(),
        glob: Vec::new(),
    };
    fs::write(dir.join(MARKER_FILE), serde_json::to_vec(&marker).unwrap()).unwrap();
    if let Some(junk) = junk {
        fs::write(dir.join("meta.json"), junk).unwrap();
    }
}

#[test]
fn status_skips_an_old_schema_cache_beside_a_healthy_one() {
    let f = fx(&[("a.txt", "needle")]);
    search(&f.env, &req("needle")).unwrap();
    let healthy = key_of(&f.root, &f.root, "english", &[]);

    // An old-schema cache with a VALID index: a copy of the healthy one whose
    // marker says schema 0. Only the schema check can skip it.
    let old = "a".repeat(32);
    copy_dir(&live(&f.env, &healthy), &live(&f.env, &old));
    set_marker(
        &live(&f.env, &old),
        &Marker {
            schema_version: 0,
            ..requested_marker(&f.root)
        },
    );
    FileIndex::open_existing(
        &f.root,
        &f.root,
        &live(&f.env, &old),
        &FileIndexOptions::default(),
        &f.env.limits,
    )
    .expect("the copy holds a valid index, so only its schema can exclude it");

    // A corrupt cache, too.
    let corrupt = "b".repeat(32);
    plant(
        &f.env,
        &corrupt,
        &f.root,
        SCHEMA_VERSION,
        Some("{ not json"),
    );
    assert_eq!(cache::list(&f.env.layout).unwrap().len(), 3);

    let status = index_status(&f.env, None).unwrap();
    assert_eq!(status.indexes.len(), 1, "{status:?}");
    assert_eq!(status.indexes[0].dir, s(&f.root));
    assert_eq!(status.indexes[0].files, 1);

    let cleared = index_clear(&f.env, None).unwrap();
    assert_eq!(cleared.removed, 3);
    assert!(cache::list(&f.env.layout).unwrap().is_empty());
}

#[test]
fn status_lists_the_selected_root_only_with_counts() {
    let mut f = fx(&[("a.txt", "needle"), ("b.txt", "needle")]);
    let b = second_root(&f, &[("c.txt", "needle")]);
    f.env.roots = vec![f.root.clone(), b.clone()];
    search(&f.env, &req("needle")).unwrap();
    search(&f.env, &req_dir("needle", &s(&b))).unwrap();

    let status = index_status(&f.env, None).unwrap();
    assert_eq!(status.root, s(&f.root));
    assert_eq!(status.indexes.len(), 1);
    let e = &status.indexes[0];
    assert_eq!(e.dir, s(&f.root));
    assert_eq!(e.language, "english");
    assert_eq!(e.files, 2);
    assert!(e.bytes > 0);
    assert!(!e.updated.is_empty());
}

#[test]
fn clear_removes_the_cache_and_lock_files() {
    let f = fx(&[("a.txt", "needle")]);
    let key = key_of(&f.root, &f.root, "english", &[]);
    search(&f.env, &req("needle")).unwrap();
    let lock = lock_path(&f.env.layout.locks, &live(&f.env, &key)).unwrap();
    assert!(lock.exists());

    let cleared = index_clear(&f.env, None).unwrap();
    assert_eq!(cleared.removed, 1);
    assert!(!live(&f.env, &key).exists());
    assert!(!lock.exists());
    assert!(index_status(&f.env, None).unwrap().indexes.is_empty());
}

#[test]
fn clear_is_all_or_nothing_when_one_is_busy() {
    let mut f = fx(&[("a/x.txt", "needle"), ("b/y.txt", "needle")]);
    search(&f.env, &req_dir("needle", "a")).unwrap();
    search(&f.env, &req_dir("needle", "b")).unwrap();
    let key_b = key_of(&f.root, &f.root.join("b"), "english", &[]);
    f.env.limits.deadline = Duration::from_millis(500);
    {
        let _holder = Holder::spawn(&f.env.layout.locks, &live(&f.env, &key_b), "exclusive");
        let e = index_clear(&f.env, None).unwrap_err();
        assert_eq!(e.code, Code::Busy);
        assert_eq!(cache::list(&f.env.layout).unwrap().len(), 2);
    }
    assert_eq!(index_clear(&f.env, None).unwrap().removed, 2);
}

/// Replace the live cache (first call of the hook only) by a copy of the
/// foreign cache, with `rewrite` applied to the copy.
fn swap_in_foreign(
    f: &mut Fx,
    every_call: bool,
    rewrite: impl Fn(&Path) + Send + Sync + 'static,
) -> Arc<AtomicUsize> {
    let staging = foreign_cache(f);
    let calls = Arc::new(AtomicUsize::new(0));
    let c = calls.clone();
    f.env.hooks.between_phases = Some(Arc::new(move |dir: &Path| {
        if c.fetch_add(1, Ordering::SeqCst) == 0 || every_call {
            fs::remove_dir_all(dir).unwrap();
            copy_dir(&staging, dir);
            rewrite(dir);
        }
    }));
    calls
}

fn assert_real_tree_and_requested_marker(f: &Fx, key: &str, r: &SearchResponse) {
    assert_eq!(hit_paths(r), ["a.txt"], "hits must come from the real tree");
    assert_eq!(marker_of(&f.env, key), Some(requested_marker(&f.root)));
}

#[test]
fn query_phase_rejects_a_cache_replaced_by_another_schema() {
    let key_root = |f: &Fx| key_of(&f.root, &f.root, "english", &[]);

    // A valid index of another tree, marked with the next schema version.
    let mut f = fx(&[("a.txt", "needle")]);
    let root = f.root.clone();
    let calls = swap_in_foreign(&mut f, false, move |dir| {
        set_marker(
            dir,
            &Marker {
                schema_version: SCHEMA_VERSION + 1,
                ..requested_marker(&root)
            },
        );
    });
    let r = search(&f.env, &req("needle")).unwrap();
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "the update phase ran twice"
    );
    assert_real_tree_and_requested_marker(&f, &key_root(&f), &r);

    // The same replacement without any marker.
    let mut f = fx(&[("a.txt", "needle")]);
    let calls = swap_in_foreign(&mut f, false, |dir| {
        fs::remove_file(dir.join(MARKER_FILE)).unwrap();
    });
    let r = search(&f.env, &req("needle")).unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_real_tree_and_requested_marker(&f, &key_root(&f), &r);
}

#[test]
fn query_phase_replacement_every_time_is_busy_and_leaves_no_foreign_dir() {
    let mut f = fx(&[("a.txt", "needle")]);
    let key = key_of(&f.root, &f.root, "english", &[]);
    let root = f.root.clone();
    let calls = swap_in_foreign(&mut f, true, move |dir| {
        set_marker(
            dir,
            &Marker {
                schema_version: SCHEMA_VERSION + 1,
                ..requested_marker(&root)
            },
        );
    });
    let e = search(&f.env, &req("needle")).unwrap_err();
    assert_eq!(e.code, Code::Busy);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    if live(&f.env, &key).exists() {
        assert_eq!(marker_of(&f.env, &key), Some(requested_marker(&f.root)));
    }
    assert_absent_or_sound(&f.env, &f.root, &f.root, &key);
}

/// A directory with junk and no marker at the key of a plain search of the root.
fn plant_markerless(f: &Fx) -> (String, PathBuf) {
    let key = key_of(&f.root, &f.root, "english", &[]);
    let dir = live(&f.env, &key);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("junk"), "x").unwrap();
    (key, dir)
}

#[test]
fn failed_populate_removes_a_markerless_directory() {
    let mut f = fx(&[("a.txt", "needle")]);
    let (key, dir) = plant_markerless(&f);
    let normal = f.env.limits.deadline;
    f.env.limits.deadline = Duration::ZERO;
    let e = search(&f.env, &req("needle")).unwrap_err();
    assert_eq!(e.code, Code::Timeout);
    assert!(!dir.exists(), "a marker-less directory remains");

    f.env.limits.deadline = normal;
    let r = search(&f.env, &req("needle")).unwrap();
    assert_eq!(hit_paths(&r), ["a.txt"]);
    assert_eq!(marker_of(&f.env, &key), Some(requested_marker(&f.root)));
}

#[test]
fn failed_populate_keeps_a_readable_old_schema_directory_and_the_next_search_rebuilds_it() {
    let mut f = fx(&[("a.txt", "needle")]);
    let key = key_of(&f.root, &f.root, "english", &[]);
    plant(&f.env, &key, &f.root, 0, Some("{ not json"));
    let normal = f.env.limits.deadline;
    f.env.limits.deadline = Duration::ZERO;
    let e = search(&f.env, &req("needle")).unwrap_err();
    assert_eq!(e.code, Code::Timeout);
    assert_eq!(marker_of(&f.env, &key).map(|m| m.schema_version), Some(0));
    assert!(live(&f.env, &key).join("meta.json").exists());

    f.env.limits.deadline = normal;
    let r = search(&f.env, &req("needle")).unwrap();
    assert_eq!(hit_paths(&r), ["a.txt"]);
    assert_eq!(marker_of(&f.env, &key), Some(requested_marker(&f.root)));
    let meta = fs::read_to_string(live(&f.env, &key).join("meta.json")).unwrap();
    assert_ne!(meta, "{ not json", "the planted directory was not rebuilt");
}

#[test]
fn failed_populate_does_not_wait_for_a_busy_lock() {
    let mut f = fx(&[("a.txt", "needle")]);
    let (_key, dir) = plant_markerless(&f);
    let _holder = Holder::spawn(&f.env.layout.locks, &dir, "exclusive");
    f.env.limits.deadline = Duration::from_millis(500);
    let start = Instant::now();
    let e = search(&f.env, &req("needle")).unwrap_err();
    assert_eq!(e.code, Code::Busy);
    assert!(
        start.elapsed() < Duration::from_millis(1500),
        "{:?}",
        start.elapsed()
    );
    assert!(
        dir.join("junk").exists(),
        "a directory under a held lock was removed"
    );
}

#[test]
fn jq_failure_still_enforces_the_budget() {
    let files = [
        ("a/one.txt", "needle alpha beta gamma"),
        ("b/one.txt", "needle alpha beta gamma"),
    ];
    let mut f = fx(&files);
    let key_a = key_of(&f.root, &f.root.join("a"), "english", &[]);
    let key_b = key_of(&f.root, &f.root.join("b"), "english", &[]);
    f.env.limits.cache_budget_bytes = one_cache_budget(&f);

    search(&f.env, &req_dir("needle", "a")).unwrap();
    assert!(live(&f.env, &key_a).join(MARKER_FILE).is_file());
    std::thread::sleep(Duration::from_millis(50));
    let e = search(
        &f.env,
        &SearchRequest {
            jq: Some("error(\"x\")".to_string()),
            ..req_dir("needle", "b")
        },
    )
    .unwrap_err();
    assert_eq!(e.code, Code::BadArgument, "{e}");
    assert!(live(&f.env, &key_b).join(MARKER_FILE).is_file());
    assert!(
        !live(&f.env, &key_a).exists(),
        "the budget was not enforced"
    );
}

/// Capstone r1, S1 and C1: a cache whose metadata is not UTF-8 is rebuilt by the
/// next call, and a status call skips it instead of failing.
#[test]
fn non_utf8_metadata_is_rebuilt_not_fatal() {
    let f = fx(&[("a.txt", "needle here")]);
    let key = key_of(&f.root, &f.root, "english", &[]);
    search(&f.env, &req("needle")).unwrap();
    let meta = live(&f.env, &key).join(METADATA_FILE);
    fs::write(&meta, [0xffu8, 0xfe, 0x00]).unwrap();
    index_status(&f.env, None).unwrap();
    let r = search(&f.env, &req("needle")).unwrap();
    assert_eq!(hit_paths(&r), vec!["a.txt".to_string()]);
    let again = search(&f.env, &req("needle")).unwrap();
    assert_eq!(hit_paths(&again), vec!["a.txt".to_string()]);
}

/// Capstone r1, C1: an existing cache that cannot be opened is purged, so the
/// call after the failing one rebuilds instead of failing the same way for good.
/// The trigger: Tantivy's `meta.json` is corrupt (so the open wipes the cache)
/// while the directory refuses writes (so the wipe fails).
#[cfg(unix)]
#[test]
fn unopenable_existing_cache_is_purged() {
    use std::os::unix::fs::PermissionsExt;
    let f = fx(&[("a.txt", "needle here")]);
    let key = key_of(&f.root, &f.root, "english", &[]);
    search(&f.env, &req("needle")).unwrap();
    let dir = live(&f.env, &key);
    fs::write(dir.join("meta.json"), b"not json").unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o500)).unwrap();
    let first = search(&f.env, &req("needle"));
    // Let the fixture be deleted whatever happened to the directory.
    fn open_up(dir: &Path) {
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o755));
        if let Ok(rd) = fs::read_dir(dir) {
            for e in rd.flatten() {
                if e.path().is_dir() {
                    open_up(&e.path());
                }
            }
        }
    }
    let second = search(&f.env, &req("needle"));
    open_up(&f.base);
    assert!(
        first.is_err(),
        "the failing open was not reproduced, so this test pins nothing"
    );
    assert!(second.is_ok(), "second: {:?}", second.map(|_| ()));
}

/// Capstone r1, P1: a term of another field (`ext:rs`) adds no lines to the
/// contents.
#[test]
fn terms_of_other_fields_add_no_lines() {
    let mut body = String::new();
    for i in 0..25 {
        body.push_str(&format!("line {i} rs here\n"));
    }
    body.push_str("contains actualneedle\n");
    let f = fx(&[("main.rs", &body)]);
    let r = search(&f.env, &req("ext:rs AND actualneedle")).unwrap();
    let hit = &as_json(&r)["hits"][0];
    let lines = hit["lines"].as_array().unwrap();
    assert_eq!(lines.len(), 1, "{hit}");
    assert_eq!(lines[0]["number"], 26);
}

/// Capstone r1, P2: a first hit that fits `max_output_bytes` only without the
/// two brackets of the array is skipped, and the smaller hit after it stays.
#[test]
fn a_hit_within_two_bytes_of_the_budget_is_skipped_not_fatal() {
    let mut f = fx(&[
        (
            "a.txt",
            "needle needle needle needle\nneedle line two\nneedle three\n",
        ),
        ("b.txt", "needle"),
    ]);
    let full = search(&f.env, &req("needle")).unwrap();
    let SearchResponse::Hits { hits, .. } = &full else {
        panic!("hits expected")
    };
    // The score is an f32 in the struct and an f64 in a Value, so measure the
    // size from the struct, as the engine does.
    let size = serde_json::to_vec(&hits[0]).unwrap().len();
    for max in [size, size + 1] {
        f.env.limits.max_output_bytes = max;
        let r = search(&f.env, &req("needle")).unwrap();
        assert_eq!(hit_paths(&r), vec!["b.txt".to_string()], "max {max}");
        assert!(truncated(&r), "max {max}");
    }
}

/// Capstone r2, A2: the words of a negated phrase add no lines to a hit, however
/// the query reaches the engine (a `Box<dyn Query>` passed by reference is a
/// `Box`, not a `BooleanQuery`).
#[test]
fn negated_terms_add_no_lines() {
    let mut body = String::new();
    for _ in 0..25 {
        body.push_str("foo only\n");
    }
    body.push_str("actualneedle\n");
    let f = fx(&[("main.rs", &body)]);
    let r = search(&f.env, &req("+actualneedle -\"foo bar\"")).unwrap();
    let hit = &as_json(&r)["hits"][0];
    let lines = hit["lines"].as_array().unwrap();
    assert_eq!(lines.len(), 1, "{hit}");
    assert_eq!(lines[0]["number"], 26);
}

/// Capstone r2, L2: an overflowing boost gives a finite score, never `null`.
#[test]
fn an_overflowing_boost_gives_a_finite_score() {
    let f = fx(&[("a.txt", "needle one")]);
    let r = search(&f.env, &req(&format!("needle^{}", "9".repeat(40)))).unwrap();
    let score = &as_json(&r)["hits"][0]["score"];
    assert!(score.is_number(), "{score}");
}

/// Capstone r3, BS-1: glob patterns are compiled before any deadline applies, so
/// their count and size are bounded, and a refused list creates nothing.
#[test]
fn oversize_glob_lists_are_bad_argument_and_create_nothing() {
    let f = fx(&[("a.txt", "needle")]);
    let too_many: Vec<String> = (0..=pore::visibility::MAX_GLOB_PATTERNS)
        .map(|i| format!("*.ext{i}"))
        .collect();
    let too_long = vec!["*a".repeat(pore::visibility::MAX_GLOB_BYTES)];
    for glob in [too_many, too_long] {
        let e = search(
            &f.env,
            &SearchRequest {
                glob,
                ..req("needle")
            },
        )
        .unwrap_err();
        assert_eq!(e.code, Code::BadArgument);
        assert!(e.message.len() < 200, "the message echoes the list");
    }
    assert_nothing_created(&f.env);
    let at_the_limit: Vec<String> = (0..pore::visibility::MAX_GLOB_PATTERNS)
        .map(|i| format!("*.ext{i}"))
        .collect();
    search(
        &f.env,
        &SearchRequest {
            glob: at_the_limit,
            ..req("needle")
        },
    )
    .unwrap();
}

/// Capstone r3, MG-1: the score is made finite BEFORE the threshold test, so a
/// threshold of `f32::MAX` drops an overflowing boost instead of emitting a hit
/// whose score equals the threshold.
#[test]
fn an_overflowing_boost_is_dropped_by_the_largest_threshold() {
    let f = fx(&[("a.txt", "needle one")]);
    let r = search(
        &f.env,
        &SearchRequest {
            threshold: Some(f32::MAX),
            ..req(&format!("needle^{}", "9".repeat(40)))
        },
    )
    .unwrap();
    assert!(hit_paths(&r).is_empty(), "{:?}", as_json(&r));
}

/// Capstone r3, PP-2: a workspace root that is not a directory names itself.
#[test]
fn a_root_that_is_a_file_is_named_in_the_error() {
    let mut f = fx(&[("a.txt", "needle")]);
    f.env.roots = vec![f.root.join("a.txt")];
    let e = search(&f.env, &req("needle")).unwrap_err();
    assert_eq!(e.code, Code::NotFound);
    assert!(
        e.message
            .starts_with("the workspace root is not a directory"),
        "{}",
        e.message
    );
}

/// Capstone r7, CA-1, end to end: an empty `.jj` planted at the `dir` a call names
/// must not drop the repository's ignore rules (the walk must be scoped by the
/// selected root, not by `dir`).
#[test]
fn a_marker_planted_at_dir_does_not_drop_the_repository_rules() {
    let fx = fx(&[
        (".gitignore", "secret.txt\n"),
        ("nested/.jj", ""),
        ("nested/sub/secret.txt", "needle secret"),
        ("nested/sub/ok.txt", "needle ok"),
    ]);
    fs::create_dir_all(fx.root.join(".git")).unwrap();
    for dir in ["nested", "nested/sub"] {
        let r = search(&fx.env, &req_dir("needle", dir)).unwrap();
        let paths = hit_paths(&r);
        assert!(
            paths.iter().all(|p| !p.ends_with("secret.txt")),
            "{dir}: {paths:?}"
        );
        assert!(
            paths.iter().any(|p| p.ends_with("ok.txt")),
            "{dir}: {paths:?}"
        );
    }
}

/// Capstone r10 test audit, PP-1: `snippets: true` reaches the index through `search`:
/// a hit carries a snippet, not matching lines.
#[test]
fn snippets_true_returns_a_snippet_instead_of_lines() {
    let f = fx(&[("a.txt", "one\nthe needle is here\nthree\n")]);
    let plain = search(&f.env, &req("needle")).unwrap();
    assert!(
        as_json(&plain)["hits"][0].get("snippet").is_none(),
        "{:?}",
        as_json(&plain)
    );
    assert!(as_json(&plain)["hits"][0]["lines"][0]["text"].is_string());
    let request = SearchRequest {
        snippets: true,
        ..req("needle")
    };
    let r = search(&f.env, &request).unwrap();
    let hit = &as_json(&r)["hits"][0];
    assert!(
        hit["snippet"]
            .as_str()
            .is_some_and(|s| s.contains("needle")),
        "{hit}"
    );
    assert!(
        hit.get("lines")
            .is_none_or(|l| l.as_array().is_none_or(|a| a.is_empty())),
        "{hit}"
    );
}

/// A hit path is `/`-joined on every host, with the `dir` prefix (ROADMAP: pore hit
/// paths and the host separator). On Windows the walker's own form is `a\b\c.txt`; the
/// stored and the returned form must not be.
#[test]
fn hit_paths_are_slash_joined_whatever_the_host() {
    let f = fx(&[
        ("a/b/c.txt", "one\nneedle here\nthree"),
        ("a/d.txt", "needle too"),
        ("top.txt", "needle top"),
    ]);
    // `dir` below the root: the prefix and the stored remainder are both joined with `/`.
    let r = search(&f.env, &req_dir("needle", "a")).unwrap();
    let mut paths = hit_paths(&r);
    paths.sort();
    assert_eq!(paths, ["a/b/c.txt", "a/d.txt"]);
    assert!(paths.iter().all(|p| !p.contains('\\')), "{paths:?}");
    // A deeper `dir`, given with `/` (accepted on every host).
    let r = search(&f.env, &req_dir("needle", "a/b")).unwrap();
    assert_eq!(hit_paths(&r), ["a/b/c.txt"]);
    // The line lookup still opens the file through the native path.
    let v = as_json(&r);
    assert_eq!(v["hits"][0]["lines"][0]["number"], json!(2));
}

/// The path a hit returned works as the value of `filepath:` in every search;
/// one that holds a `/` is also an anchored glob (the contract promises only `filepath:`,
/// see `a_hit_path_is_not_a_safe_glob`).
#[test]
fn a_returned_path_works_as_a_filepath_query_and_a_glob() {
    let f = fx(&[
        ("sub/deep/a.txt", "needle one"),
        ("sub/b.txt", "needle two"),
        ("c.txt", "needle three"),
    ]);
    let all = search(&f.env, &req("needle")).unwrap();
    let mut paths = hit_paths(&all);
    paths.sort();
    assert_eq!(paths, ["c.txt", "sub/b.txt", "sub/deep/a.txt"]);
    for path in &paths {
        let r = search(&f.env, &req(&format!("filepath:\"{path}\""))).unwrap();
        assert_eq!(
            hit_paths(&r),
            std::slice::from_ref(path),
            "filepath:\"{path}\""
        );
    }
    let globbed = SearchRequest {
        glob: vec!["sub/deep/a.txt".to_string()],
        ..req("needle")
    };
    assert_eq!(
        hit_paths(&search(&f.env, &globbed).unwrap()),
        ["sub/deep/a.txt"]
    );
}

/// On Unix a file name may hold a backslash; joining the components with `/` must not
/// touch it (a `replace('\\', "/")` would).
#[cfg(unix)]
#[test]
fn a_backslash_in_a_unix_file_name_is_kept() {
    let f = fx(&[("we\\ird/na\\me.txt", "needle backslash")]);
    let r = search(&f.env, &req("needle")).unwrap();
    assert_eq!(hit_paths(&r), ["we\\ird/na\\me.txt"]);
}

/// Test audit TA-MG-1: a backslash in the `dir` part of a hit path is kept too. The `dir`
/// is joined to the stored remainder with `/` and the `\` stays; a `replace('\\', "/")`
/// there would show `we/ird/...`, a path no file has.
#[cfg(unix)]
#[test]
fn a_backslash_in_a_unix_dir_name_is_kept() {
    let f = fx(&[
        ("we\\ird/na\\me.txt", "needle backslash"),
        ("other.txt", "needle other"),
    ]);
    let r = search(&f.env, &req_dir("needle", "we\\ird")).unwrap();
    assert_eq!(hit_paths(&r), ["we\\ird/na\\me.txt"]);
}

/// Capstone r1 (BS-1): a Unix name that holds a backslash keeps it in the hit, but both
/// the query parser and the glob syntax read `\` as an escape, so the name read back
/// raw matches nothing and has to be written with the backslash doubled.
#[cfg(unix)]
#[test]
fn a_backslash_in_a_unix_name_must_be_escaped_in_a_query_and_a_glob() {
    let name = "we\\ird/na\\me.txt";
    let escaped = name.replace('\\', "\\\\");
    let f = fx(&[(name, "needle backslash")]);
    let hit = |r: Result<SearchResponse, _>| hit_paths(&r.unwrap());
    assert!(hit(search(&f.env, &req(&format!("filepath:\"{name}\"")))).is_empty());
    assert_eq!(
        hit(search(&f.env, &req(&format!("filepath:\"{escaped}\"")))),
        [name]
    );
    let glob = |g: &str| SearchRequest {
        glob: vec![g.to_string()],
        ..req("needle")
    };
    assert!(hit(search(&f.env, &glob(name))).is_empty());
    assert_eq!(hit(search(&f.env, &glob(&escaped))), [name]);
}

/// Capstone r3 (R3-BS-1, R3-BS-3): `glob` is a gitignore-style pattern list, so a hit path is
/// not a safe glob. A name without a `/` matches at any depth (`a.txt` also selects
/// `sub/a.txt`; a leading `/` anchors it), and a leading `#` makes the whole line a comment
/// (every file is returned; `\#` is the name). `filepath:` has none of these.
#[test]
fn a_hit_path_is_not_a_safe_glob() {
    let f = fx(&[
        ("#notes.txt", "needle a"),
        ("a.txt", "needle b"),
        ("sub/a.txt", "needle c"),
    ]);
    let glob = |g: &str| {
        let mut paths = hit_paths(
            &search(
                &f.env,
                &SearchRequest {
                    glob: vec![g.to_string()],
                    ..req("needle")
                },
            )
            .unwrap(),
        );
        paths.sort();
        paths
    };
    assert_eq!(glob("a.txt"), ["a.txt", "sub/a.txt"]);
    assert_eq!(glob("/a.txt"), ["a.txt"]);
    assert_eq!(glob("#notes.txt"), ["#notes.txt", "a.txt", "sub/a.txt"]);
    assert_eq!(glob("\\#notes.txt"), ["#notes.txt"]);
    for (name, expected) in [("a.txt", "a.txt"), ("#notes.txt", "#notes.txt")] {
        let r = search(&f.env, &req(&format!("filepath:\"{name}\""))).unwrap();
        assert_eq!(hit_paths(&r), [expected]);
    }
}

/// Capstone r3 (R3-BS-2): a trailing space is stripped from a glob line unless escaped
/// (ignore-0.4.34 src/gitignore.rs:473-475), so `trail ` matches nothing; `filepath:` keeps it.
/// (A trailing space is not legal in a Windows file name.)
#[cfg(unix)]
#[test]
fn a_trailing_space_in_a_unix_name_needs_escaping_in_a_glob() {
    let f = fx(&[("trail ", "needle a"), ("x.txt", "needle b")]);
    let glob = |g: &str| {
        hit_paths(
            &search(
                &f.env,
                &SearchRequest {
                    glob: vec![g.to_string()],
                    ..req("needle")
                },
            )
            .unwrap(),
        )
    };
    assert!(glob("trail ").is_empty());
    assert_eq!(glob("trail\\ "), ["trail "]);
    let r = search(&f.env, &req("filepath:\"trail \"")).unwrap();
    assert_eq!(hit_paths(&r), ["trail "]);
}

/// Capstone r4: the query limits count `(` over the whole text, quotes included
/// (`check_limits`, src/query.rs), so a name with more than `MAX_QUERY_PARENS` `(` is a hit
/// that cannot be given back as a `filepath:` query. Eight still works.
#[test]
fn a_name_with_more_than_eight_open_parens_cannot_be_a_filepath_query() {
    let eight = "((((((((a.txt";
    let nine = "(((((((((b.txt";
    let f = fx(&[(eight, "needle a"), (nine, "needle b")]);
    let r = search(&f.env, &req(&format!("filepath:\"{eight}\""))).unwrap();
    assert_eq!(hit_paths(&r), [eight]);
    let e = search(&f.env, &req(&format!("filepath:\"{nine}\""))).unwrap_err();
    assert_eq!(e.code, Code::BadArgument);
}

/// Capstone r2 (CC-1): a hit path is a literal name, not a pattern. `[id].tsx` is a
/// character class as a glob (it matches nothing) and `!notes.txt` is an exclusion of
/// `notes.txt` (it selects no file in particular: every file is returned); each works
/// once escaped with `\` (the ignore crate turns
/// `backslash_escape` on for every host: ignore-0.4.34 src/gitignore.rs:534).
#[test]
fn a_name_with_glob_metacharacters_must_be_escaped_in_a_glob() {
    let f = fx(&[
        ("[id].tsx", "needle a"),
        ("!notes.txt", "needle b"),
        ("x.txt", "needle c"),
    ]);
    let glob = |g: &str| {
        let mut paths = hit_paths(
            &search(
                &f.env,
                &SearchRequest {
                    glob: vec![g.to_string()],
                    ..req("needle")
                },
            )
            .unwrap(),
        );
        paths.sort();
        paths
    };
    assert!(glob("[id].tsx").is_empty());
    assert_eq!(glob("\\[id\\].tsx"), ["[id].tsx"]);
    assert_eq!(glob("!notes.txt"), ["!notes.txt", "[id].tsx", "x.txt"]);
    assert_eq!(glob("\\!notes.txt"), ["!notes.txt"]);
    // In a `filepath:` phrase neither is special.
    for name in ["[id].tsx", "!notes.txt"] {
        let r = search(&f.env, &req(&format!("filepath:\"{name}\""))).unwrap();
        assert_eq!(hit_paths(&r), [name]);
    }
}

/// Capstone r3: `*`, `?` and `{` in a name are glob syntax too. Raw, `s*r.txt` and `q?.txt`
/// also match other files with a similar name and `a{b}.txt` matches nothing; escaped, each selects only
/// itself. (`*` and `?` are not legal in a Windows file name.)
#[cfg(unix)]
#[test]
fn star_question_mark_and_brace_in_a_unix_name_must_be_escaped_in_a_glob() {
    let f = fx(&[
        ("s*r.txt", "needle a"),
        ("sxr.txt", "needle b"),
        ("q?.txt", "needle c"),
        ("qz.txt", "needle d"),
        ("a{b}.txt", "needle e"),
    ]);
    let glob = |g: &str| {
        let mut paths = hit_paths(
            &search(
                &f.env,
                &SearchRequest {
                    glob: vec![g.to_string()],
                    ..req("needle")
                },
            )
            .unwrap(),
        );
        paths.sort();
        paths
    };
    assert_eq!(glob("s*r.txt"), ["s*r.txt", "sxr.txt"]);
    assert_eq!(glob("s\\*r.txt"), ["s*r.txt"]);
    assert_eq!(glob("q?.txt"), ["q?.txt", "qz.txt"]);
    assert_eq!(glob("q\\?.txt"), ["q?.txt"]);
    assert!(glob("a{b}.txt").is_empty());
    assert_eq!(glob("a\\{b\\}.txt"), ["a{b}.txt"]);
}

/// Capstone r2 (CC-1): a `"` in a name ends a `filepath:` phrase; escaped it matches.
#[cfg(unix)]
#[test]
fn a_quote_in_a_unix_name_must_be_escaped_in_a_filepath_phrase() {
    let f = fx(&[("q\"uote.txt", "needle q")]);
    let e = search(&f.env, &req("filepath:\"q\"uote.txt\"")).unwrap_err();
    assert_eq!(e.code, Code::BadArgument);
    let r = search(&f.env, &req("filepath:\"q\\\"uote.txt\"")).unwrap();
    assert_eq!(hit_paths(&r), ["q\"uote.txt"]);
}

/// AB-1 (owner ruling 2026-12-08, option O2): the stored `filepath` is relative to the
/// root, also under a `dir`, so a hit path is the `filepath:` value in every search, a
/// regex on the whole path and a negated clause see the root-relative path too, and the same
/// file has the same path with and without a `dir`. A `glob` stays relative to the `dir` (it
/// is a pattern list anchored at the walked directory), and the whole path of a hit (a file)
/// is not a valid `dir`.
#[test]
fn under_a_dir_filepath_is_root_relative_and_glob_is_dir_relative_and_a_file_is_no_dir() {
    let f = fx(&[
        ("sub/a.txt", "needle one"),
        ("sub/deep/b.txt", "needle two"),
        ("c.txt", "needle three"),
    ]);
    let in_sub = |q: &str| {
        let mut paths = hit_paths(&search(&f.env, &req_dir(q, "sub")).unwrap());
        paths.sort();
        paths
    };
    assert_eq!(in_sub("needle"), ["sub/a.txt", "sub/deep/b.txt"]);
    // A hit path is the `filepath:` value under the `dir` too, two levels below it as well.
    assert_eq!(in_sub("filepath:\"sub/deep/b.txt\""), ["sub/deep/b.txt"]);
    assert_eq!(in_sub("filepath:\"sub/a.txt\""), ["sub/a.txt"]);
    // The dir-relative remainder is no longer the stored path.
    assert!(in_sub("filepath:\"deep/b.txt\"").is_empty());
    assert!(in_sub("filepath:\"a.txt\"").is_empty());
    // A regex matches the whole root-relative path, and a negated clause excludes by it.
    assert_eq!(in_sub("filepath:/sub\\/deep\\/.*/"), ["sub/deep/b.txt"]);
    assert_eq!(in_sub("needle -filepath:\"sub/a.txt\""), ["sub/deep/b.txt"]);
    // Feeding a path found without a `dir` back under a `dir` finds the same file.
    let at_root = hit_paths(&search(&f.env, &req("filepath:\"sub/deep/b.txt\"")).unwrap());
    assert_eq!(at_root, ["sub/deep/b.txt"]);
    assert_eq!(in_sub(&format!("filepath:\"{}\"", at_root[0])), at_root);
    let glob = |g: &str| SearchRequest {
        glob: vec![g.to_string()],
        ..req_dir("needle", "sub")
    };
    assert_eq!(
        hit_paths(&search(&f.env, &glob("a.txt")).unwrap()),
        ["sub/a.txt"]
    );
    assert_eq!(
        hit_paths(&search(&f.env, &glob("deep/b.txt")).unwrap()),
        ["sub/deep/b.txt"]
    );
    assert!(hit_paths(&search(&f.env, &glob("sub/a.txt")).unwrap()).is_empty());
    assert!(hit_paths(&search(&f.env, &glob("sub/deep/b.txt")).unwrap()).is_empty());
    let e = search(&f.env, &req_dir("needle", "sub/a.txt")).unwrap_err();
    assert_eq!(e.code, Code::NotFound);
}

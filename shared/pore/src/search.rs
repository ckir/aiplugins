// Copyright 2026 Costas Kirgoussios
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Source-available software. It is NOT open source.
// Licensed under the PolyForm Noncommercial License 1.0.0 (LICENSE) together
// with the additional terms in LICENSE-ADDENDUM (evaluation grant,
// anti-circumvention). See both files at the repository root.

//! `search`, `index_status` and `index_clear` (spec 5, 6.6).

use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Serialize;
use tantivy::query::Query;

use crate::cache;
use crate::common::SCHEMA_VERSION;
use crate::error::{Code, PoreError, Result};
use crate::file::{
    Bucket, CancelStyle, FileHit, FileIndex, FileIndexOptions, FileSearchOptions, SearchOutput,
    UpdateControl, UpdateReport,
};
use crate::jq::{run_jq, WorkerCommand};
use crate::language::LanguageRef;
use crate::layout::{cache_key, Layout, Marker};
use crate::limits::Limits;
use crate::lock::{self, Mode};
use crate::query::parse_file_query;
use crate::roots::{self, Selected};
use crate::visibility::{ensure_visible, GlobFilter};

/// A hook that gets the cache directory.
#[doc(hidden)]
pub type PathHook = Arc<dyn Fn(&Path) + Send + Sync>;

/// Test hooks. Per-`Env`, so parallel tests cannot interfere.
#[doc(hidden)]
#[derive(Default, Clone)]
pub struct Hooks {
    /// Called with the cache directory after the update phase, lock released.
    pub between_phases: Option<PathHook>,
    /// Called once per `FileIndex::update` the call runs.
    pub on_update: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// What a call runs against.
#[derive(Clone)]
pub struct Env {
    pub layout: Layout,
    pub limits: Limits,
    pub roots: Vec<PathBuf>,
    pub jq: WorkerCommand,
    #[doc(hidden)]
    pub hooks: Hooks,
}

/// The parameters of `pore_search`.
#[derive(Debug, Clone, Default)]
pub struct SearchRequest {
    pub query: String,
    pub dir: Option<String>,
    pub limit: Option<usize>,
    pub threshold: Option<f32>,
    pub language: Option<LanguageRef>,
    pub glob: Vec<String>,
    pub snippets: bool,
    pub aggregate: Option<String>,
    pub jq: Option<String>,
    pub rebuild: bool,
}

/// The result of `pore_search`.
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum SearchResponse {
    Hits {
        root: String,
        hits: Vec<FileHit>,
        truncated: bool,
    },
    Buckets {
        root: String,
        buckets: Vec<Bucket>,
    },
    Jq {
        root: String,
        results: Vec<serde_json::Value>,
        truncated: bool,
    },
}

/// One cache in `pore_index status`.
#[derive(Debug, Clone, Serialize)]
pub struct IndexEntry {
    pub dir: String,
    pub language: String,
    pub files: u64,
    pub bytes: u64,
    pub updated: String,
}

/// The result of `pore_index status`.
#[derive(Debug, Clone, Serialize)]
pub struct IndexStatus {
    pub root: String,
    pub indexes: Vec<IndexEntry>,
}

/// The result of `pore_index clear`.
#[derive(Debug, Clone, Serialize)]
pub struct Cleared {
    pub root: String,
    pub removed: usize,
}

/// The instant the call must be done by: its start plus `limits.deadline`.
fn call_deadline(limits: &Limits) -> Instant {
    let now = Instant::now();
    now.checked_add(limits.deadline)
        .or_else(|| now.checked_add(Duration::from_secs(100 * 365 * 24 * 3600)))
        .unwrap_or(now)
}

fn lossy(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn internal(message: impl Into<String>) -> PoreError {
    PoreError::new(Code::Internal, message)
}

/// The snake_case name of a language, as it is keyed and recorded.
fn language_name(language: LanguageRef) -> String {
    serde_json::to_value(language)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| format!("{language:?}").to_lowercase())
}

/// A validated request: everything that can be checked without touching the disk.
struct Prepared {
    selected: Selected,
    key: String,
    marker: Marker,
    config: FileIndexOptions,
    query: Box<dyn Query>,
    opts: FileSearchOptions,
    jq: Option<String>,
    rebuild: bool,
}

fn prepare(env: &Env, req: &SearchRequest) -> Result<Prepared> {
    let selected = roots::select(&env.roots, req.dir.as_deref())?;
    ensure_visible(&selected.root, &selected.dir)?;
    if !selected.dir.is_dir() {
        // Before any lock file, temporary directory or cache is created.
        return Err(PoreError::new(
            Code::NotFound,
            match req.dir.as_deref() {
                Some(dir) => format!("{dir} is not a directory"),
                None => "the workspace root is not a directory".to_string(),
            },
        ));
    }
    let language = req.language.unwrap_or(LanguageRef::English);
    let query = parse_file_query(&language, &req.query)?;
    GlobFilter::new(&selected.dir, &req.glob)?;
    if let Some(field) = req.aggregate.as_deref() {
        if field != "ext" {
            return Err(PoreError::new(
                Code::BadArgument,
                format!("cannot aggregate on '{field}': the only aggregate field is 'ext'"),
            ));
        }
    }
    if let Some(filter) = &req.jq {
        if filter.len() > env.limits.jq.max_filter_bytes {
            return Err(PoreError::new(
                Code::TooLarge,
                format!(
                    "the jq filter is longer than {} bytes",
                    env.limits.jq.max_filter_bytes
                ),
            ));
        }
    }
    let language_name = language_name(language);
    let key = cache_key(&selected.root, &selected.dir, &language_name, &req.glob);
    let marker = Marker {
        schema_version: SCHEMA_VERSION,
        root: selected.root.clone(),
        dir: selected.dir.clone(),
        language: language_name,
        glob: req.glob.clone(),
    };
    let config = FileIndexOptions {
        language,
        glob: req.glob.clone(),
    };
    let max_limit = env.limits.max_limit.max(1);
    let opts = FileSearchOptions {
        limit: req
            .limit
            .unwrap_or(env.limits.default_limit)
            .clamp(1, max_limit),
        threshold: req.threshold.unwrap_or(0.0),
        filename_only: false,
        snippets: req.snippets,
        aggregate: req.aggregate.clone(),
    };
    Ok(Prepared {
        selected,
        key,
        marker,
        config,
        query,
        opts,
        jq: req.jq.clone(),
        rebuild: req.rebuild,
    })
}

/// One `FileIndex::update` with the call's deadline and the spec teardown.
fn run_update(
    env: &Env,
    index: &mut FileIndex,
    rebuild: bool,
    deadline: Instant,
) -> Result<UpdateReport> {
    if let Some(hook) = &env.hooks.on_update {
        hook();
    }
    let cancel = AtomicBool::new(false);
    index.update(&UpdateControl {
        rebuild,
        deadline,
        cancel: &cancel,
        on_file: None,
        cancel_style: CancelStyle::Spec,
    })
}

/// After a failed update phase: if the directory at `<key>` has no readable
/// marker, take the exclusive lock again and remove it. `cache::acquire_cache`
/// keeps an old directory when its populate fails and returns no guard on an
/// error, so a marker-less directory would otherwise stay at the key. A
/// directory with a readable but different marker is left alone: the next
/// `acquire_cache` rebuilds it, the query phase rejects it, and it may be the
/// good cache of a binary with another schema version. Best effort: the caller
/// returns the error it already has.
fn discard_unusable(env: &Env, key: &str, deadline: Instant) {
    let live = env.layout.caches.join(key);
    if fs::symlink_metadata(&live).is_err() {
        return;
    }
    let Ok(guard) = lock::acquire(&env.layout.locks, &live, Mode::Exclusive, deadline) else {
        return;
    };
    // Looked at under the lock: another process may have built a good cache.
    if cache::read_marker(&live).is_none() {
        let _ = cache::remove_dir(&env.layout, key, guard);
    }
}

/// After the query phase failed twice: nothing but this call's own cache may
/// stay at `<key>`. Under the exclusive lock a directory whose marker is not
/// `marker` (missing, unreadable or another configuration or schema version) is
/// removed; it is a rebuildable cache that the next update phase would have
/// replaced anyway. Best effort.
fn discard_foreign(env: &Env, key: &str, marker: &Marker, deadline: Instant) {
    let live = env.layout.caches.join(key);
    if fs::symlink_metadata(&live).is_err() {
        return;
    }
    let Ok(guard) = lock::acquire(&env.layout.locks, &live, Mode::Exclusive, deadline) else {
        return;
    };
    if cache::read_marker(&live).as_ref() != Some(marker) {
        let _ = cache::remove_dir(&env.layout, key, guard);
    }
}

/// The update phase (spec 6.6): bring the cache of `p` up to date under its
/// exclusive lock, which is released before this returns the live path.
fn update_phase(env: &Env, p: &Prepared, deadline: Instant) -> Result<PathBuf> {
    let root = &p.selected.root;
    let dir = &p.selected.dir;
    let mut populate = |tmp: &Path| -> Result<()> {
        let mut index = FileIndex::open(root, dir, Some(tmp), &p.config, &env.limits)?;
        run_update(env, &mut index, p.rebuild, deadline)?;
        drop(index);
        Ok(())
    };
    let (guard, live, populated) =
        match cache::acquire_cache(&env.layout, &p.key, &p.marker, deadline, &mut populate) {
            Ok(built) => built,
            Err(e) => {
                if e.code != Code::Busy {
                    discard_unusable(env, &p.key, deadline);
                }
                return Err(e);
            }
        };
    if !populated {
        // A cache this call just built was fully indexed by `populate`.
        let mut index = match FileIndex::open(root, dir, Some(&live), &p.config, &env.limits) {
            Ok(index) => index,
            Err(e) => {
                // A cache that cannot be opened would fail every later call the
                // same way; nothing was written, so purge it and let the next
                // call rebuild.
                let _ = cache::remove_dir(&env.layout, &p.key, guard);
                return Err(e);
            }
        };
        match run_update(env, &mut index, p.rebuild, deadline) {
            Ok(_) => drop(index),
            // Busy: the writer was never opened, so nothing was written.
            Err(e) if e.code == Code::Busy => return Err(e),
            Err(e) => {
                // Timeout, TooLarge, Internal: the abandoned writer finalized its
                // buffers into segment files that nothing collects (Tantivy
                // collects only after a commit). Purge, so a failing call cannot
                // grow the directory past the budget.
                drop(index);
                let _ = cache::remove_dir(&env.layout, &p.key, guard);
                return Err(e);
            }
        }
    }
    let bytes = cache::dir_size(&live);
    if bytes > env.limits.cache_budget_bytes {
        let _ = cache::remove_dir(&env.layout, &p.key, guard);
        return Err(PoreError::new(
            Code::TooLarge,
            format!(
                "the index of {} takes {bytes} bytes, over the cache budget of {} bytes; \
                 narrow `dir` or `glob`",
                lossy(dir),
                env.limits.cache_budget_bytes
            ),
        ));
    }
    drop(guard);
    Ok(live)
}

/// What the query phase found.
enum Found {
    Hits(SearchOutput),
    Buckets(Vec<Bucket>),
}

/// The query phase: open the existing cache under the shared lock, search and
/// close. `None` means the cache vanished or is not what the update phase left
/// (an eviction or `clear` in another process fell between the phases). The
/// shared guard is released before this returns, so a retry can take the
/// exclusive lock.
fn query_phase(env: &Env, p: &Prepared, live: &Path, deadline: Instant) -> Result<Option<Found>> {
    let guard = lock::acquire(&env.layout.locks, live, Mode::Shared, deadline)?;
    // `open_existing` never reads the marker, so the schema version is checked here.
    if cache::read_marker(live).as_ref() != Some(&p.marker) {
        return Ok(None);
    }
    let index = match FileIndex::open_existing(
        &p.selected.root,
        &p.selected.dir,
        live,
        &p.config,
        &env.limits,
    ) {
        Ok(index) => index,
        Err(e) if matches!(e.code, Code::NotFound | Code::IndexIncompatible) => return Ok(None),
        Err(e) => return Err(e),
    };
    let found = if p.opts.aggregate.is_some() {
        Found::Buckets(index.aggregate(&*p.query, &p.opts)?)
    } else {
        Found::Hits(index.search(&*p.query, &p.opts)?)
    };
    drop(index);
    drop(guard);
    Ok(Some(found))
}

/// The response for what the query phase found, running the jq filter if any.
fn build_response(env: &Env, p: &Prepared, found: Found) -> Result<SearchResponse> {
    let root = lossy(&p.selected.root);
    match (found, &p.jq) {
        (Found::Hits(out), None) => Ok(SearchResponse::Hits {
            root,
            hits: out.hits,
            truncated: out.truncated,
        }),
        (Found::Buckets(buckets), None) => Ok(SearchResponse::Buckets { root, buckets }),
        (Found::Hits(out), Some(filter)) => {
            let input = serde_json::to_value(&out.hits).map_err(|e| internal(e.to_string()))?;
            let jq = run_jq(&env.jq, filter, &input, &env.limits.jq)?;
            Ok(SearchResponse::Jq {
                root,
                results: jq.outputs,
                truncated: out.truncated || jq.truncated,
            })
        }
        (Found::Buckets(buckets), Some(filter)) => {
            let input = serde_json::to_value(&buckets).map_err(|e| internal(e.to_string()))?;
            let jq = run_jq(&env.jq, filter, &input, &env.limits.jq)?;
            Ok(SearchResponse::Jq {
                root,
                results: jq.outputs,
                truncated: jq.truncated,
            })
        }
    }
}

/// Search the workspace (spec 5 `pore_search`, 6.6).
///
/// The request is validated whole before anything is created. The update phase
/// runs under the exclusive lock of the cache and the query phase under its
/// shared lock; if the cache vanished in between, the update phase runs once
/// more and the query phase is retried once, then the call is `busy`. Every
/// acquisition uses the call's deadline (`limits.deadline` from the call's
/// start). A panic is not caught here.
pub fn search(env: &Env, req: &SearchRequest) -> Result<SearchResponse> {
    let deadline = call_deadline(&env.limits);
    let p = prepare(env, req)?;

    let mut retried = false;
    let (live, found) = loop {
        let live = update_phase(env, &p, deadline)?;
        if let Some(hook) = &env.hooks.between_phases {
            hook(&live);
        }
        match query_phase(env, &p, &live, deadline)? {
            Some(found) => break (live, found),
            None if !retried => retried = true,
            None => {
                discard_foreign(env, &p.key, &p.marker, deadline);
                return Err(PoreError::new(
                    Code::Busy,
                    "the cache was removed by another process between the update and the query \
                     phase, twice; try again",
                ));
            }
        }
    };

    let response = build_response(env, &p, found);

    // Also when the jq run failed: the cache was built or used, so the budget holds.
    cache::touch(&live);
    let _ = cache::evict(&env.layout, env.limits.cache_budget_bytes, &p.key);
    let _ = cache::sweep(&env.layout);
    response
}

/// The caches of the root `dir` selects, as listed (`dir` selects the root and
/// does not narrow the listing).
fn caches_of(env: &Env, root: &Path) -> Result<Vec<cache::CacheInfo>> {
    Ok(cache::list(&env.layout)?
        .into_iter()
        .filter(|info| info.marker.root == root)
        .collect())
}

/// `pore_index status`: the caches of the selected root that can be read.
///
/// `IndexEntry::dir` is the absolute canonical directory the cache covers (so
/// it can be passed back as `dir`). A cache of another schema version, one that
/// vanished meanwhile and one that cannot be opened is skipped; a cache whose
/// lock is held exclusively past the deadline makes the call `busy`.
pub fn index_status(env: &Env, dir: Option<&str>) -> Result<IndexStatus> {
    let selected = roots::select(&env.roots, dir)?;
    let deadline = call_deadline(&env.limits);
    let mut indexes = Vec::new();
    for info in caches_of(env, &selected.root)? {
        if info.marker.schema_version != SCHEMA_VERSION {
            continue;
        }
        let live = env.layout.caches.join(&info.key);
        if !live.is_dir() {
            continue;
        }
        let Ok(language) = LanguageRef::from_str(&info.marker.language) else {
            continue;
        };
        let config = FileIndexOptions {
            language,
            glob: info.marker.glob.clone(),
        };
        let guard = lock::acquire(&env.layout.locks, &live, Mode::Shared, deadline)?;
        let opened = FileIndex::open_existing(
            &info.marker.root,
            &info.marker.dir,
            &live,
            &config,
            &env.limits,
        );
        let index = match opened {
            Ok(index) => index,
            Err(e) if matches!(e.code, Code::NotFound | Code::IndexIncompatible) => continue,
            Err(e) => return Err(e),
        };
        indexes.push(IndexEntry {
            dir: lossy(&info.marker.dir),
            language: info.marker.language.clone(),
            files: index.doc_count(),
            bytes: info.bytes,
            updated: index.last_update().to_rfc3339(),
        });
        drop(index);
        drop(guard);
    }
    Ok(IndexStatus {
        root: lossy(&selected.root),
        indexes,
    })
}

/// `pore_index clear`: remove every cache of the selected root, all or none
/// (`cache::clear` takes the exclusive locks together). A cache another
/// version wrote or that is corrupt is removed too.
pub fn index_clear(env: &Env, dir: Option<&str>) -> Result<Cleared> {
    let selected = roots::select(&env.roots, dir)?;
    let deadline = call_deadline(&env.limits);
    let keys: Vec<String> = caches_of(env, &selected.root)?
        .into_iter()
        .map(|info| info.key)
        .collect();
    let removed = cache::clear(&env.layout, &keys, deadline)?;
    Ok(Cleared {
        root: lossy(&selected.root),
        removed,
    })
}

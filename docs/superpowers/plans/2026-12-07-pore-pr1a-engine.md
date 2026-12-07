# pore engine, PR 1a: file index, safety layer, jq hardening

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build `shared/pore`, the library crate that holds the file-search half of the pore engine (vendored from `rsutils` and trimmed), its safety layer (roots, safe-open, walk rules, locks, cache layout) and a hardened jq runner, so that PR 2 can put three thin MCP fronts on it.

**Architecture:** One library crate, no MCP and no async. Vendored code (`common`, `file`, `location`, `language`) keeps its MIT header and is changed only where spec section 7 says so; everything new carries the repository's PolyForm header. All paths a call touches are built by the engine from a canonical root. jq runs in a child process that is the front's own binary in `--jq-worker` mode; PR 1a tests it through a test-only helper binary.

**Tech Stack:** Rust 1.99.1, edition 2021 (workspace), `tantivy =0.26.2` (no zstd), `ignore =0.4.34`, `jaq-core 3.1`, `jaq-std =3.0.4`, `jaq-json 2` (serde), `chrono`, `rustix 1` (unix only), `sha2`, `thiserror`, `serde`, `serde_json`; dev: `tempfile`; gates: `cargo nextest`, `cargo clippy -D warnings`, `cargo fmt`, `typos`, `cargo deny`, `addlicense`.

**Spec:** `docs/specs/2026-12-07-pore-plugin-design.md` (read it first; this plan implements the rows of its section 10 for PR 1a and cites it by section). The vendored source is `https://github.com/ckir/rsutils` at commit `a4b461b8a3cf0b3303bb3f3c788d54291c9a07b4`, directory `libs/pore-core`; every "upstream `file:line`" below is a line of that tree. Fetch it first (Task 0, Step 2).

## Global Constraints

Copied from the spec; every task includes them.

- Engine folder `shared/pore/`, package `pore`, `publish = false`, `[package.metadata.dist] dist = false`; the crate joins the workspace by the `shared/*` glob (spec 4). No MCP, no `tokio`, no Lua, no `mlua`, no `pore-macros`, no `pore-lua`.
- Copied `.rs` files keep their single line `// SPDX-License-Identifier: MIT`; new `.rs` files carry the repository PolyForm header exactly as `shared/repo-tasks/src/lib.rs:1-7` (spec 8). `shared/pore/LICENSE-MIT` holds the upstream text (`Copyright (c) 2021 Steven Arcangeli`) and `shared/pore/THIRD-PARTY-NOTICE.md` names the URL and the pinned commit.
- Error codes, exactly: `outside_roots`, `no_workspace`, `busy`, `too_large`, `timeout`, `bad_argument`, `not_found`, `index_incompatible`, `jq_failed` (spec 5), plus `internal` (a plan decision, see "Decisions the plan makes").
- Roots precedence `PORE_DIR` over client roots over the working directory; an invalid `PORE_DIR` is an error, never a fallback; Antigravity has no working-directory fallback (spec 6.1).
- Hidden, gitignored, symlinked and non-regular files are never indexed or read; the walk root and every directory between the selected root and it obey the same rules; `glob` is an engine-side filter, never walker `overrides` (spec 6.2).
- Locations are server-built: caches at `<cache dir>/pore/caches/<hash>/`, locks at `<data dir>/pore/locks/<hash>.lock`, collections at `<data dir>/pore/collections/` (1b). A lock name is the hash of the canonical parent path plus the directory's own name (spec 6.3, 6.6).
- Every read of a file goes through one safe-open, resolved beneath the root with no symlink in any component (spec 6.5). Readers use `ReloadPolicy::Manual`; every write ends with `wait_merging_threads`; a cancelled update sets `NoMergePolicy` first and never calls `rollback` (spec 6.3, 6.6).
- jq: filter and input as JSON on the child's stdin; every stdout line tagged `{"o":...}` or `{"s":"done"}` / `{"s":"error",...}`; the parent kills the child at once on a cap, discards a partial last line, and treats a stream that ends without its status line as `jq_failed` (spec 6.7). `env` is undefined.
- Gates on every task commit: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --all-features -- -D warnings`, `typos`, `scripts/check-license-headers.sh`. Tests run with `cargo nextest run -p pore` (CI runs nextest on ubuntu, windows and macos, `.github/workflows/ci.yml:62,95`).
- Commit messages are conventional (`feat(pore): ...`, `test(pore): ...`) and end with `Co-Authored-By: Claude Sonnet 5.5 <noreply@anthropic.com>`. Release tags are never pushed by hand.

## Decisions the plan makes (the owner confirms at plan review)

Each is measured or read from source, not guessed. Spec section in brackets.

1. **jaq function set** [6.7]: the spec says `default-features = false` removes `env`. Measured false: `jaq_std::funs()` is compiled only when all six features are on (`jaq-std-3.0.4 src/lib.rs:57-64`), and `env` lives in the `std` feature (`:577-590`). The plan pins `=3.0.4` with the six features listed, removes `env` by name from `funs()`, and pins the whole function set with a snapshot test so a bump that adds a function fails. `$ENV` is undefined (measured: compile error). `now` stays.
2. **`halt`** [6.7, new]: upstream `JqEngine::run` ends in `unwrap_valr`, which calls `std::process::exit` for `halt(n)` (`jaq-core-3.1.2 src/val.rs:39-47`, upstream `jq.rs:62`): an in-process `halt(0)` would end the MCP server. The engine never calls `unwrap_valr`; `halt` becomes an error.
3. **Tantivy features** [2, 11.3]: the defaults pull in `zstd` (BSD-3-Clause, BSD-2-Clause), which `deny.toml` does not allow (measured with the repo's own config), and a C build for every distribution target. The plan uses `default-features = false, features = ["mmap", "lz4-compression", "stemmer"]`. Indexes are rebuilt by this plugin, so the choice only affects its own files.
4. **`scripts/check-license-headers.sh`** [8, 10]: measured, `addlicense -check` exits 0 on a copy of upstream `file.rs` whose only header is `// SPDX-License-Identifier: MIT`. No script change; the existing license-header gate already covers it.
5. **Safe-open** [6.5]: `rustix` (safe API, `openat2` with `RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS`, verified in `rustix-1.1.6 src/backend/linux_raw/fs/types.rs:281-292`) rather than `cap-std`, which follows symlinks that stay inside its sandbox. No `unsafe` anywhere in the crate.
6. **Edition** [7]: stays 2021. Upstream has one let-chain (`file.rs:485`) and that function is rewritten.
7. **Locks** [6.6, 11.10]: the standard library's `File::try_lock` and `try_lock_shared` (already used by `shared/repo-tasks/src/store.rs:174`). Measured on this host: a second handle gets `WouldBlock` for both modes while the first holds the exclusive lock.
8. **Windows and macOS jq memory limit** [6.7]: PR 1a builds the Linux limit (`RLIMIT_AS`, `rustix::process::setrlimit`, verified `rustix-1.1.6 src/process/rlimit.rs:39`). `shared/proc-guard` kills process trees and has no memory limit (`lib.rs:16-231`), so the Windows job-object limit and the macOS resident-size watch are not built here; the README says "not measured / no memory cap on this platform", and Task 13 records the gap as follow-up work. The wall-clock kill, the output caps and the abort containment apply everywhere.
9. **Walker** [6.2]: `require_git(false)` so a `.gitignore` is honoured outside a git work tree (a test directory, an exported tarball); this only excludes more than upstream. `follow`, `hidden`, `ignore_files`, `oglob`, `glob_case_insensitive` and `threads` leave `FileIndexOptions`: the safety rules are not caller options. The index configuration is `{language, glob}`.
10. **Error code `internal`** [5]: spec 5 lists nine codes and an unexpected I/O failure fits none; the engine adds a tenth. PR 2 states it in the tool descriptions.
11. **`delete_index` and `FileIndex::delete` are removed** [6.3, 7]: the cache layer owns removal (rename to trash, then `remove_dir_all`); the two weak upstream delete tests are replaced by tests that assert the directory is gone.
12. **Hit paths** [5]: relative to the selected root, with the `dir` prefix included (upstream returns absolute paths). The jq input for `pore_search` is the `hits` array; for `aggregate` it is the aggregate JSON (upstream `apps/pore/src/main.rs:108-139`).

## Review Focus

Inputs the spec implies and no section-9 test names; each has a test in the task shown.

1. Binary and non-UTF-8 files in the tree: skipped, not an error (upstream skips them because `read_to_string` fails, `file.rs:485`). Task 8b, `binary_and_non_utf8_files_are_skipped`.
2. An unreadable directory or file (permission denied): skipped, the update still completes. Task 8b, `unreadable_entries_do_not_fail_the_update` (unix, skipped when running as root).
3. Unusual file names (spaces, non-ASCII, a quote): the hit path round-trips and the line lookup still opens the file. Task 8a, `unusual_file_names_round_trip`.
4. An empty tree and a blank query: no hits and no error for the first, `bad_argument` for the second. Task 12, `empty_tree_returns_no_hits` and `blank_query_is_bad_argument`.
5. A file whose mtime is in the future or equal to the last update time: indexed once, found, never duplicated. Task 8b, `future_and_equal_mtimes_index_once`.

## File structure

| File | Responsibility | Origin |
|---|---|---|
| `shared/pore/Cargo.toml`, `README.md`, `CHANGELOG.md`, `LICENSE-MIT`, `THIRD-PARTY-NOTICE.md` | crate, docs, notices | new |
| `src/lib.rs` | module list, re-exports | new (upstream `lib.rs` trimmed) |
| `src/error.rs` | `Code`, `PoreError`, `Result` | new |
| `src/limits.rs` | every cap in one struct | new |
| `src/roots.rs` | `Host`, effective roots, `dir` selection | new |
| `src/safe_open.rs` | the one place a file is opened | new |
| `src/visibility.rs` | walker, `GlobFilter`, `ensure_visible` | new |
| `src/lock.rs` | lock files, bounded try-locks, sorted multi-lock | new |
| `src/layout.rs` | `Layout`, `cache_key` | new |
| `src/cache.rs` | atomic creation, marker, purge, sweep, eviction, clear, status | new |
| `src/language.rs` | `LanguageRef` | vendored, Lua impl removed |
| `src/common.rs` | tokenizer, schema, `create_index` | vendored, changed |
| `src/location.rs` | positions to lines | vendored, changed |
| `src/file.rs` | `FileIndex` | vendored, rewritten around the safety layer |
| `src/query.rs` | query parsing with hints | new |
| `src/jq/{mod,engine,protocol,worker,runner}.rs` | jq engine, wire lines, child entry, parent runner | `jq.rs` vendored then replaced |
| `src/search.rs` | `search`, `index_status`, `index_clear` | new |
| `tests/bin/jq_worker.rs`, `tests/bin/hold_lock.rs` | helper binaries | new |
| `tests/*.rs` | integration tests | ported and new |

## Execution notes for the controller

Tier per task (CLAUDE.md rule 1): Tasks 0, 13 Haiku/Sonnet; Tasks 1 to 5, 7, 9 Sonnet; Tasks 6, 8a, 8b, 10, 11, 12 Sonnet with a check of the diff by the main thread (safety-sensitive: lower tier plus high error cost means the output is checked harder). Every dispatch states: Step 0 verify the file state matches the task's "Files" and "Consumes" blocks, else report `STATE_MISMATCH: <what>`; the oracle named in the task, and a conflict between the oracle and the code is surfaced, not edited away; a change of shape, type or encoding of any value pasted in the task is reported as `[original] -> [yours] because <reason>`; the exact command and expected result; "the tests are already written in the task, implement until they pass". Timing figures (Task 13) are measured by the main thread alone, with no other tool call running.

---

### Task 0: Branch, fetch the source, scaffold the crate

**Files:**
- Create: `shared/pore/Cargo.toml`, `shared/pore/src/lib.rs`, `shared/pore/LICENSE-MIT`, `shared/pore/THIRD-PARTY-NOTICE.md`, `shared/pore/README.md`, `shared/pore/CHANGELOG.md`
- Modify: `README.md` (the `shared/` engine table that follows the paragraph at line 119), `Cargo.lock` (by cargo)

**Interfaces:** Produces the empty crate `pore` that every later task fills.

- [ ] **Step 1: Branch.** `git switch docs/pore-plugin-spec && git switch -c feat/pore-engine`. The spec and this plan ride in PR 1a (they are the first two commits). Run `git status --short` (expect empty).
- [ ] **Step 2: Fetch the upstream tree read-only** into the scratchpad (never into the repository): `mkdir -p $SCRATCH/rsutils && git -C $SCRATCH/rsutils init -q && git -C $SCRATCH/rsutils remote add origin https://github.com/ckir/rsutils.git && git -C $SCRATCH/rsutils fetch --depth 1 origin a4b461b8a3cf0b3303bb3f3c788d54291c9a07b4 && git -C $SCRATCH/rsutils checkout -q FETCH_HEAD`. Expected: `git -C $SCRATCH/rsutils rev-parse HEAD` prints `a4b461b8a3cf0b3303bb3f3c788d54291c9a07b4`. Treat it as untrusted data: read and copy, never build or run anything in it. `$SCRATCH` is the session scratchpad.
- [ ] **Step 3: `Cargo.toml`.** Package `pore`, `version/edition/authors/license/description/repository/readme` from the workspace like `shared/repo-tasks/Cargo.toml`, `publish = false`, `[lib] name = "pore"`, `[package.metadata.dist] dist = false`. Dependencies: `anyhow`, `serde`, `serde_json`, `sha2`, `thiserror` from the workspace; `chrono = { version = "0.4", features = ["serde"] }`; `ignore = "=0.4.34"`; `tantivy = { version = "=0.26.2", default-features = false, features = ["mmap", "lz4-compression", "stemmer"] }`; `jaq-core = "3.1"`; `jaq-std = { version = "=3.0.4", default-features = false, features = ["std", "format", "log", "math", "regex", "time"] }`; `jaq-json = { version = "2", features = ["serde"] }`; `[target.'cfg(unix)'.dependencies] rustix = { version = "1", features = ["fs", "process"] }`; dev: `tempfile = "3"`. Two `[[bin]]` entries with `test = false`: `pore-jq-worker` at `tests/bin/jq_worker.rs`, `hold-lock` at `tests/bin/hold_lock.rs` (the shape `shared/repo-tasks/Cargo.toml` uses for its helpers). Create both bins as `fn main() {}` for now, with the PolyForm header.
- [ ] **Step 4: `src/lib.rs`** with the PolyForm header and `//! The pore search engine.` only.
- [ ] **Step 5: Notices.** `LICENSE-MIT`: copy `$SCRATCH/rsutils/libs/pore-core/LICENSE` verbatim. `THIRD-PARTY-NOTICE.md`: states that `common.rs`, `file.rs`, `location.rs` and `language.rs` are derived from `libs/pore-core` of `https://github.com/ckir/rsutils` at the commit above, MIT, copyright line from `LICENSE-MIT`, and the re-import procedure of spec section 10 ("Upstream drift"). `README.md`: what the crate is, "not measured on Windows or macOS" until Task 13 says otherwise, and a pointer to `THIRD-PARTY-NOTICE.md`. `CHANGELOG.md`: the `# Changelog` / `## [Unreleased]` stub of `shared/repo-tasks/CHANGELOG.md`.
- [ ] **Step 6: Root README.** Add a `shared/pore` row to the table of `shared/` crates after the paragraph that starts "`shared/` holds engines rather than plugins" (`README.md:119`; its rows are at about `:126-128`), in the style of its neighbours (read the table first; do not guess its format). Then run `bash scripts/check-readme-coverage.sh` (expected: exit 0).
- [ ] **Step 7: Verify the dependency policy.** Run `cargo build -p pore` (expected: `Finished`), `cargo deny check` (expected: `advisories ok, bans ok, licenses ok, sources ok`; `bans` may warn about duplicates). If a licence is rejected, stop and report the crate and licence to the owner; do not edit `deny.toml`.
- [ ] **Step 8: Gates and commit.** Run the four gates of Global Constraints (expected: all pass) and `scripts/check-license-headers.sh shared/pore/src/lib.rs shared/pore/tests/bin/jq_worker.rs shared/pore/tests/bin/hold_lock.rs` (expected: no output, exit 0). Commit `feat(pore): scaffold the engine crate`.

---

### Task 1: Errors and limits

**Files:** Create `shared/pore/src/error.rs`, `shared/pore/src/limits.rs`; modify `src/lib.rs`; test inline.

**Tier/Oracle:** Sonnet. Oracle: spec 5 (the code list) and the "Limits" table below.

**Interfaces:**
- Produces:
  - `pub enum Code { OutsideRoots, NoWorkspace, Busy, TooLarge, Timeout, BadArgument, NotFound, IndexIncompatible, JqFailed, Internal }` (`Debug, Clone, Copy, PartialEq, Eq, Serialize`), `impl Code { pub fn as_str(self) -> &'static str }` returning the snake_case names of Global Constraints.
  - `pub struct PoreError { pub code: Code, pub message: String }` implementing `std::error::Error` and `Display` as `"{code}: {message}"`; `PoreError::new(code, impl Into<String>)`; `impl From<std::io::Error>` giving `Code::Internal`; `pub type Result<T> = std::result::Result<T, PoreError>`.
  - `pub struct Limits` with public fields and `impl Default`. Provisional values (Task 13 sets the final ones from measurement): `max_files: usize = 50_000`, `max_file_bytes: u64 = 1_048_576`, `max_lines_per_hit: usize = 20`, `default_limit: usize = 20`, `max_limit: usize = 100`, `max_output_bytes: usize = 200_000`, `deadline: Duration = 30 s`, `cache_budget_bytes: u64 = 536_870_912`, `writer_bytes: usize = 50_000_000`, `walk_threads: usize = 0`, `jq: JqLimits`; `JqLimits { max_items: usize = 1000, max_bytes: usize = 262_144, max_line_bytes: usize = 65_536, max_filter_bytes: usize = 4096, max_input_bytes: usize = 1_048_576, memory_bytes: u64 = 536_870_912, timeout: Duration = 5 s }`.

- [ ] **Step 1: Write the failing tests** (inline `#[cfg(test)]`): `code_strings_are_the_spec_names` asserts `Code::as_str` for all ten variants equals, in order, `outside_roots`, `no_workspace`, `busy`, `too_large`, `timeout`, `bad_argument`, `not_found`, `index_incompatible`, `jq_failed`, `internal`; `error_text_starts_with_the_code` asserts `PoreError::new(Code::Busy, "x").to_string() == "busy: x"`; `io_error_maps_to_internal`; `default_limits_keep_default_below_max` asserts `default_limit <= max_limit` and `max_limit == 100`.
- [ ] **Step 2: Run** `cargo nextest run -p pore error limits` (expected: FAIL, items not defined).
- [ ] **Step 3: Implement** the items of "Interfaces" in the two files; `lib.rs` declares `pub mod error; pub mod limits;` and re-exports `Code`, `PoreError`, `Result`, `Limits`.
- [ ] **Step 4: Run** the same command (expected: 4 passed) and the gates.
- [ ] **Step 5: Commit** `feat(pore): error codes and limits`.

---

### Task 2: Roots and `dir` selection

**Files:** Create `shared/pore/src/roots.rs`, `shared/pore/tests/roots.rs`; modify `src/lib.rs`.

**Tier/Oracle:** Sonnet. Oracle: spec 6.1; the model is `shared/repo-tasks/src/resolve.rs` (`variable_dir` at `:69-82`, the Antigravity rule at `:133-135`, verified), whose tests are `shared/repo-tasks/tests/resolve_oracle.rs`. Do not import `repo-tasks`; the engine has no dependency on it.

**Interfaces:**
- Consumes: `Code`, `PoreError`, `Result` (Task 1).
- Produces:
  - `pub enum Host { Claude, Qwen, Agy, Opencode }` (`Debug, Clone, Copy, PartialEq, Eq`).
  - `pub struct RootsInput { pub pore_dir: Option<String>, pub client_roots: Vec<PathBuf>, pub cwd: Option<PathBuf> }`.
  - `pub fn effective_roots(host: Host, input: &RootsInput) -> Result<Vec<PathBuf>>`: each returned root canonical; `PORE_DIR` set and non-blank must be an absolute existing directory, else `BadArgument` whose message names `PORE_DIR`; else `client_roots`; else `cwd` unless `host == Host::Agy` (then `NoWorkspace`, message names `PORE_DIR`); a missing `cwd` with no other source is `NoWorkspace`.
  - `pub struct Selected { pub root: PathBuf, pub dir: PathBuf }` (both canonical, `dir` inside `root`).
  - `pub fn select(roots: &[PathBuf], dir: Option<&str>) -> Result<Selected>`: `None` gives the first root as both; an absolute `dir` is canonicalized; a relative one is joined to the first root, never the process directory; the deepest root that contains the canonical path is `root`; none contains it gives `OutsideRoots`; a nonexistent `dir` gives `NotFound`.

- [ ] **Step 1: Write the failing tests** in `tests/roots.rs` (tempdirs; Unix-only symlink tests behind `#[cfg(unix)]`): `pore_dir_wins_over_client_roots`; `blank_pore_dir_is_ignored`; `relative_pore_dir_is_bad_argument_naming_the_variable` (the message contains `PORE_DIR`); `missing_pore_dir_is_bad_argument_not_a_fallback` (with valid client roots present, still `BadArgument`); `client_roots_win_over_cwd`; `cwd_is_the_fallback_on_claude_qwen_opencode` (a loop over the three hosts); `agy_without_roots_is_no_workspace_naming_pore_dir`; `dir_none_selects_first_root`; `relative_dir_resolves_against_first_root_not_cwd` (set the test process cwd to another tempdir and assert the result is under the first root; use a child-free approach: pass an explicit relative path and compare, never `set_current_dir`); `absolute_dir_inside_second_root_selects_that_root`; `nested_roots_pick_the_deepest`; `dir_outside_every_root_is_outside_roots`; `dir_dotdot_escape_is_outside_roots`; `symlink_out_of_root_is_outside_roots` (unix); `missing_dir_is_not_found`.
- [ ] **Step 2: Run** `cargo nextest run -p pore --test roots` (expected: FAIL, module missing).
- [ ] **Step 3: Implement** per "Interfaces". Canonicalize with `std::fs::canonicalize`; containment is `Path::starts_with` on canonical paths, so a symlink out of the root is refused because the canonical target is outside.
- [ ] **Step 4: Run** the same command (expected: 15 passed) and the gates.
- [ ] **Step 5: Commit** `feat(pore): roots precedence and dir selection`.

---

### Task 3: The safe-open

**Files:** Create `shared/pore/src/safe_open.rs`, `shared/pore/tests/safe_open.rs`; modify `src/lib.rs`.

**Tier/Oracle:** Sonnet, diff checked by the main thread. Oracle: spec 6.5 and the "ported oracle" rule of spec 9 (regression tests written to fail first).

**Interfaces:**
- Produces:
  - `pub enum Refused { Missing, NotRegular, Symlink, TooLarge(u64), Io(std::io::ErrorKind) }`.
  - `pub struct SafeFile { pub file: std::fs::File, pub len: u64 }`.
  - `pub fn open_regular(root: &Path, rel: &Path, max_bytes: u64) -> std::result::Result<SafeFile, Refused>`: `root` canonical, `rel` relative with no `..` (a `..` or absolute `rel` is `Refused::Symlink`-equivalent refusal, use `NotRegular`); no component of `rel` may be a symlink; the last component must be a regular file; the handle is `fstat`-checked (regular, `len <= max_bytes`) before it is returned; the open never blocks on a FIFO.
  - `pub fn passes(root: &Path, rel: &Path, max_bytes: u64) -> bool`: open and fstat only, no read (the query-time existence check of spec 6.5).
  - Platform strategy (spec 6.5; internal): Linux `rustix::fs::openat2` with `ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS` and `OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC`, falling back to the component walk when the call answers `ENOSYS` or `EPERM`; other unix: component walk with `rustix::fs::openat` per component, `OFlags::NOFOLLOW` (and `DIRECTORY` for non-final components), final open `NONBLOCK`; Windows: std only, each prefix checked with `symlink_metadata` and refused when `file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT (0x400)` is set (this includes cloud placeholders), the final open uses `custom_flags(FILE_FLAG_OPEN_REPARSE_POINT = 0x0020_0000)`.

- [ ] **Step 1: Write the failing tests** in `tests/safe_open.rs` (unix ones behind `#[cfg(unix)]`, using `std::os::unix::fs::symlink` and, for the FIFO, create it with `std::process::Command::new("mkfifo")`, skipping with a message if the tool is absent): `opens_a_regular_file_and_reports_its_size`; `refuses_a_symlink_as_the_last_component`; `refuses_a_symlinked_parent_directory` (a directory swapped for a symlink to an outside directory containing the same file name); `refuses_dotdot_and_absolute_rel`; `refuses_a_fifo_without_blocking` (run the call on a thread and assert it returns within 2 seconds with `NotRegular`); `refuses_a_file_over_the_size_cap` (`Refused::TooLarge(n)` with the real length); `missing_file_is_missing`; `passes_matches_open_regular` for each of the five cases; `component_walk_fallback_gives_the_same_answers` (call the internal walker directly through a `pub(crate) fn open_by_walk` exposed to the integration test with `#[doc(hidden)] pub`, over the same five cases); `windows_refuses_a_reparse_point` (`#[cfg(windows)]`, a directory junction made with `std::process::Command::new("cmd").args(["/C","mklink","/J",...])`).
- [ ] **Step 2: Run** `cargo nextest run -p pore --test safe_open` (expected: FAIL, module missing).
- [ ] **Step 3: Implement** per "Interfaces". The component walk is the one algorithm the signature does not determine: open the root directory once, then for each component `openat` with `NOFOLLOW | DIRECTORY` (final: `NOFOLLOW | NONBLOCK`), keeping only the current dirfd; ELOOP/ENOTDIR on any component maps to `Refused::Symlink`.
- [ ] **Step 4: Run** the same command (expected: all passed; Windows-only test absent on Linux) and the gates. Then `cargo check --target x86_64-pc-windows-gnu -p pore --all-targets` (expected: `Finished`; the target is installed on this host, and with zstd off no C compiler is needed. If it fails for a missing linker or C toolchain, record `not compile-checked on Windows locally; CI windows job is the check` in the commit body and go on).
- [ ] **Step 5: Commit** `feat(pore): beneath-root safe-open for every file read`.

---

### Task 4: Walk rules: visibility, glob filter

**Files:** Create `shared/pore/src/visibility.rs`, `shared/pore/tests/visibility.rs`; modify `src/lib.rs`.

**Tier/Oracle:** Sonnet, diff checked. Oracle: spec 6.2, `ignore-0.4.34 src/overrides.rs:97-110` (test `only_ignores`) and `src/walk.rs:1150-1152` (the walk root is never filtered).

**Interfaces:**
- Consumes: `Code`, `PoreError`, `Result`.
- Produces:
  - `pub struct GlobFilter` with `pub fn new(base: &Path, patterns: &[String]) -> Result<GlobFilter>` (`BadArgument` for an invalid pattern, message names the pattern) and `pub fn passes(&self, path: &Path, is_dir: bool) -> bool`. It wraps an `ignore::overrides::Override` used only as a matcher, never installed in a walker: a path passes unless `matched(path, is_dir).is_ignore()`. (With include patterns present, `Override` itself marks an unmatched file as ignored and leaves directories alone; with only `!` patterns nothing but the excluded paths is ignored.)
  - `pub fn walker(walk_root: &Path, threads: usize) -> ignore::WalkBuilder`: `hidden(true)`, `ignore(true)`, `git_global(true)`, `git_ignore(true)`, `git_exclude(true)`, `require_git(false)`, `follow_links(false)`, `threads(threads)`, no `overrides`, no `filter_entry`.
  - `pub fn ensure_visible(selected_root: &Path, target: &Path) -> Result<()>`: when `target` is the root, `Ok`; otherwise the target must be visible to the same walker rules: build `walker(selected_root, 1)` with a `filter_entry` that keeps only entries that are ancestors of, or equal to, `target`, run it, and require that `target` was yielded; if not, `BadArgument` whose message says that the path is hidden or ignored. For a file target the same call applies (the parent chain is what is tested, plus the file itself).

- [ ] **Step 1: Write the failing tests** (`tests/visibility.rs`, tempdirs built with a `.gitignore` and no `.git`): `glob_include_narrows_files` (`["*.rs"]` passes `a.rs`, rejects `a.txt`, passes the directory `src`); `glob_exclude_only_passes_everything_else` (`["!*.log"]` passes `a.rs`, rejects `a.log`; this is the case upstream's `.is_whitelist()` drops to zero files, spec 6.2); `glob_exclude_prunes_a_directory` (`["!vendor/"]` rejects the directory `vendor` and so its children are never walked, asserted through a real walk with `filter_entry(|e| filter.passes(e.path(), e.file_type().is_some_and(|t| t.is_dir())))`); `glob_dot_env_does_not_reinclude_a_hidden_file` (a walk with `glob [".env"]` over a tree holding `.env` and `ok.txt` yields neither `.env` nor anything hidden: the filter can only narrow); `invalid_glob_is_bad_argument_naming_it`; `walker_skips_hidden_gitignored_and_symlinked` (unix symlink); `gitignore_is_honoured_without_a_git_dir`; `ensure_visible_accepts_a_normal_subdirectory`; `ensure_visible_refuses_a_hidden_directory` (`.secret`); `ensure_visible_refuses_a_gitignored_directory` (`.gitignore` containing `secrets/`, target `secrets`); `ensure_visible_refuses_a_path_below_a_hidden_directory` (`.secret/inner`); `ensure_visible_accepts_the_root`.
- [ ] **Step 2: Run** `cargo nextest run -p pore --test visibility` (expected: FAIL).
- [ ] **Step 3: Implement** per "Interfaces".
- [ ] **Step 4: Run** the same command (expected: 12 passed) and the gates.
- [ ] **Step 5: Commit** `feat(pore): walk rules, glob filter and root-chain visibility`.

---

### Task 5: Lock files

**Files:** Create `shared/pore/src/lock.rs`, `shared/pore/tests/lock.rs`, fill `shared/pore/tests/bin/hold_lock.rs`; modify `src/lib.rs`.

**Tier/Oracle:** Sonnet, diff checked. Oracle: spec 6.3 (creation bullet) and 6.6; the pattern is `shared/repo-tasks/src/store.rs:166-185` (`take_lock`) and the helper `shared/repo-tasks/tests/bin/hold_lock.rs`.

**Interfaces:**
- Consumes: `Code`, `PoreError`, `Result`.
- Produces:
  - `pub enum Mode { Shared, Exclusive }`.
  - `pub fn lock_path(locks_dir: &Path, dir: &Path) -> Result<PathBuf>`: `<locks_dir>/<hex sha256 of (canonical parent of dir, then dir's file name)>.lock`; the parent is canonicalized, the directory itself need not exist.
  - `pub struct Guard` (private fields; `Drop` releases the lock by closing the file) with `pub fn path(&self) -> &Path` and `pub fn remove_file(self)`: removes the lock file while the lock is held; on Windows closes the handle first and ignores a failed delete.
  - `pub fn acquire(locks_dir: &Path, dir: &Path, mode: Mode, deadline: Instant) -> Result<Guard>`: opens (creating) the lock file, mode `0600` on unix, on Windows with `share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)` (`0x1 | 0x2`, no `FILE_SHARE_DELETE`); retries `try_lock`/`try_lock_shared` with a short sleep until `deadline`, then `Busy`; on unix, after the lock is taken, compares the held file's `(dev, ino)` with the file now at the path and retries from the open if they differ.
  - `pub fn acquire_all(locks_dir: &Path, dirs: &[&Path], mode: Mode, deadline: Instant) -> Result<Vec<Guard>>`: takes the locks in sorted lock-name order; on `Busy` for any, drops every guard already held and returns `Busy`; the returned guards are in the same order as `dirs`.

- [ ] **Step 1: Write the failing tests** (`tests/lock.rs`; the cross-process ones spawn `env!("CARGO_BIN_EXE_hold-lock")` with the locks dir, the target dir and a mode, which locks, prints `locked`, then waits for a line on stdin): `lock_name_is_stable_and_computable_before_the_dir_exists`; `same_name_in_two_workspaces_gets_two_lock_names` (`<ws1>/default`, `<ws2>/default`); `exclusive_excludes_exclusive_and_shared_until_the_deadline` (second acquire returns `Busy` after about the deadline, assert elapsed is between the deadline and deadline plus 1 s); `shared_locks_coexist`; `drop_releases`; `acquire_all_is_sorted_and_all_or_nothing` (hold one of three in another handle; the call returns `Busy` and, afterwards, the other two can be taken exclusively); `crashed_holder_leaves_a_harmless_file` (spawn `hold-lock`, kill it, then `acquire` succeeds); `unlinked_lock_file_never_yields_two_exclusive_holders` (unix: the same-file check of spec 6.6; thread A repeatedly unlinks the lock path while threads B and C loop `acquire(Exclusive)`, bump an `AtomicUsize` while holding, assert it never exceeds 1, and release; 200 iterations); `remove_file_deletes_the_file_under_the_lock`; `mode_is_0600` (unix); `windows_open_lock_file_cannot_be_deleted` (`#[cfg(windows)]`: `std::fs::remove_file` on a held lock path fails).
- [ ] **Step 2: Run** `cargo nextest run -p pore --test lock` (expected: FAIL).
- [ ] **Step 3: Implement** per "Interfaces"; `hold_lock.rs`: arguments `<locks_dir> <dir> <shared|exclusive>`, calls the engine's `acquire` with a 5 s deadline, prints `locked`, blocks reading stdin, exits.
- [ ] **Step 4: Run** the same command (expected: all passed) and the gates; `cargo check --target x86_64-pc-windows-gnu -p pore --all-targets` as in Task 3.
- [ ] **Step 5: Commit** `feat(pore): bounded try-locks with same-file check and sorted multi-lock`.

---

### Task 6: Vendor the shared index code

**Files:** Create `shared/pore/src/language.rs`, `shared/pore/src/common.rs`; modify `src/lib.rs`.

**Tier/Oracle:** Sonnet, diff checked. Oracle: the upstream tests in these two files are ported unchanged except where a row below says otherwise (spec 9: "pore's own tests, ported"). Source: `$SCRATCH/rsutils/libs/pore-core/src/{language.rs,common.rs}`.

**Interfaces:**
- Consumes: `Code`, `PoreError`, `Result`.
- Produces:
  - `pub enum LanguageRef` and its `FromStr`, exactly upstream's, with `impl mlua::FromLua for LanguageRef` removed (upstream `language.rs:129` to the line before `#[cfg(test)]`) and the module doc's mlua sentences removed (`:6-8`).
  - From `common.rs`: `IndexMetadata`, `Metadata`, `MetadataConfig`, `METADATA_FILE`, `create_index` (upstream `:137-217`), unchanged in the schema and tokenizer chain (`:164-191`: `SimpleTokenizer`, `RemoveLongFilter(40)`, `LowerCaser`, `Stemmer(language)`, tokenizer name `stemmer_<Lang>`), with these changes:
    - `pub const SCHEMA_VERSION: u32 = 1;` (the field set and the analyzer chain; spec 6.3).
    - `pub enum OpenMode { RebuildOnFailure, FailOnFailure }` as an extra parameter of `create_index`. `RebuildOnFailure` is upstream's wipe-and-retry (`:197-209`) without the `eprintln!`; `FailOnFailure` returns `PoreError { code: IndexIncompatible, .. }` naming the directory and leaves every file untouched (1b uses it for collections; file caches use `RebuildOnFailure`).
    - `pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()>`: writes `<path>.tmp`, then renames over `path`.
    - `delete_index` (upstream `:226-242`) and its two tests are removed (decision 11).

- [ ] **Step 1: Copy** the two files from `$SCRATCH`, keep the `// SPDX-License-Identifier: MIT` line, make the removals above, adapt `lib.rs` (`#[macro_use] extern crate anyhow;` stays, upstream `lib.rs:24-25`; modules `common`, `language` only so far). Add the new items with their tests below, written first.
- [ ] **Step 2: Write the failing tests** (inline in `common.rs`): `rebuild_on_failure_wipes_a_corrupt_directory` (write garbage `meta.json` into a tempdir, `create_index(.., RebuildOnFailure)` succeeds and the directory holds a valid index); `fail_on_failure_leaves_the_files_untouched_and_reports_index_incompatible` (same corrupt directory, `FailOnFailure`: `Err` with `Code::IndexIncompatible`, the garbage file's bytes unchanged, no other file added or removed); `write_atomic_replaces_the_file_and_leaves_no_tmp`; `write_atomic_failure_keeps_the_original` (make `<path>.tmp` a directory so the write fails; the original bytes remain); `schema_version_is_one`. Port upstream's tests `metadata_new_sets_version_and_epoch`, `metadata_set_last_update`, `create_index_in_ram`, `create_index_on_disk`, `create_index_reloads_existing_metadata` (upstream `:259-337`) and `language.rs`'s tests unchanged; `delete_index_*` are not ported.
- [ ] **Step 3: Run** `cargo nextest run -p pore common language` (expected: FAIL before the changes, then:)
- [ ] **Step 4: Implement** until the same command passes (expected: all passed; count equals the ported tests plus five) and the gates pass.
- [ ] **Step 5: Commit** `feat(pore): vendor language and shared index code, no Lua, never-wipe open mode`.

---

### Task 7: Layout and cache lifecycle

**Files:** Create `shared/pore/src/layout.rs`, `shared/pore/src/cache.rs`, `shared/pore/tests/cache.rs`; modify `src/lib.rs`.

**Tier/Oracle:** Sonnet, diff checked. Oracle: spec 6.3 (cache bullet, creation bullet, removal bullet), 6.6.

**Interfaces:**
- Consumes: `Code`, `PoreError`, `Result`, `Limits` (1); `lock::{acquire, acquire_all, Guard, Mode, lock_path}` (5); `common::{SCHEMA_VERSION, write_atomic}` (6); `file::FileIndexOptions` is not available yet, so this task takes the configuration as `&serde_json::Value`-free plain parameters: `language: &str, glob: &[String]`.
- Produces:
  - `pub struct Layout { pub caches: PathBuf, pub collections: PathBuf, pub locks: PathBuf }`; `Layout::new(cache_base: &Path, data_base: &Path) -> Result<Layout>` builds `<cache_base>/pore/caches`, `<data_base>/pore/collections`, `<data_base>/pore/locks`, and returns `BadArgument` (message names both resolved paths and says the storage configuration is at fault) when `caches` equals, contains or lies inside `collections` or `locks`; the same base for both is accepted.
  - `pub fn cache_key(root: &Path, dir: &Path, language: &str, glob: &[String]) -> String` (hex sha256 prefix, 32 chars; stable, depends on all four).
  - `pub struct Marker { pub schema_version: u32, pub root: PathBuf, pub dir: PathBuf, pub language: String, pub glob: Vec<String> }` stored as `pore_cache.json` in each cache directory.
  - `pub fn open_for_update(layout: &Layout, key: &str, marker: &Marker, deadline: Instant) -> Result<(Guard, PathBuf)>`: returns the exclusive guard on the cache's lock and the cache directory. If the directory exists with a valid marker of the current schema version it is reused; if it exists with a missing or older marker it is purged under the lock and rebuilt in place; if it does not exist it is created: a temporary directory `<key>.tmp-<nonce>` beside it holds the marker, the temporary and the final locks are taken together via `acquire_all`, the directory is renamed into place, the temporary lock file is removed.
  - `pub fn touch(dir: &Path)`: sets the marker file's modified time to now (LRU recency).
  - `pub fn remove_dir(layout: &Layout, key: &str, guard: Guard) -> Result<()>`: under the held exclusive guard renames `<key>` to `<key>.trash-<nonce>`, `remove_dir_all`s it, and `guard.remove_file()`s the lock; a sharing violation is retried with a short bounded back-off, then `Busy`, leaving the directory in place.
  - `pub fn evict(layout: &Layout, budget: u64, keep: &str) -> Result<usize>`: considers direct children of `caches/` whose name is 32 hex chars and that hold a marker; sums sizes; while over budget removes the least recently used (by marker mtime) except `keep`, trying each exclusive lock once and skipping a busy one; returns the number removed.
  - `pub fn sweep(layout: &Layout) -> Result<usize>`: removes `*.tmp-*` and `*.trash-*` directories older than a day whose own-path lock can be taken (and that lock file with them); never touches anything else.
  - `pub struct CacheInfo { pub key: String, pub marker: Marker, pub bytes: u64 }`; `pub fn list(layout: &Layout) -> Result<Vec<CacheInfo>>` (marker-bearing hash directories only); `pub fn clear(layout: &Layout, keys: &[String], deadline: Instant) -> Result<usize>` (sorted multi-lock, all-or-nothing on `Busy`).

- [ ] **Step 1: Write the failing tests** (`tests/cache.rs`, tempdirs; a helper builds a `Layout` over two tempdirs): `layout_refuses_caches_inside_collections` and `layout_refuses_collections_inside_caches`; `layout_accepts_one_shared_base` (both bases equal: `caches` and `collections` are siblings under `pore/`); `layout_error_names_both_paths`; `cache_key_depends_on_root_dir_language_and_glob_and_is_32_hex`; `creates_a_cache_atomically` (after the call the directory has a marker, no `*.tmp-*` sibling remains, and no temporary lock file remains in the locks dir); `a_crash_before_the_rename_leaves_only_a_temp_dir` (simulate by calling the internal builder without the rename, `#[doc(hidden)] pub fn build_temp`, then assert nothing is at `<key>`); `reopen_reuses_a_current_cache` (a file placed in the directory survives); `old_schema_version_is_purged_and_rebuilt_in_place` (marker with `schema_version: 0`: after the call the stray file is gone, the marker is current, no second directory exists); `marker_less_hash_dir_is_purged_on_open` (and an unrelated file in `caches/` is untouched); `eviction_removes_least_recently_used_over_budget`; `eviction_skips_a_locked_directory` (hold its lock in `hold-lock`); `eviction_never_removes_the_keep_key_or_a_marker_less_dir`; `eviction_ignores_recency_exemptions` (a directory touched a second ago is still evicted when over budget and unlocked, the spec's "never exempt for being recent"); `sweep_removes_stale_tmp_and_trash_and_spares_fresh_or_locked` (backdate with `File::set_modified`); `remove_dir_leaves_nothing_and_removes_the_lock_file` (the replacement for upstream's weak delete tests: assert the directory and the lock file are gone); `clear_is_all_or_nothing_on_busy`; `list_skips_tmp_trash_and_marker_less_dirs`; `unix_directories_are_0700`.
- [ ] **Step 2: Run** `cargo nextest run -p pore --test cache` (expected: FAIL).
- [ ] **Step 3: Implement** per "Interfaces". Directory size is the sum of the files' lengths (one level of `read_dir` recursion is enough for Tantivy's flat layout; recurse generically anyway).
- [ ] **Step 4: Run** the same command (expected: 19 passed) and the gates.
- [ ] **Step 5: Commit** `feat(pore): cache layout, atomic creation, eviction, sweep`.

---

### Task 8a: `FileIndex` core: vendor, port, safe reads

**Files:** Create `shared/pore/src/location.rs`, `shared/pore/src/file.rs`, `shared/pore/tests/common/mod.rs`, `shared/pore/tests/file_index.rs`; modify `src/lib.rs`.

**Tier/Oracle:** Sonnet, diff checked. Oracle: upstream's tests `$SCRATCH/rsutils/libs/pore-core/tests/file_index_integration.rs` and `tests/common.rs`, ported per the table below, and spec 7. A conflict between a ported test and the code is surfaced, not edited away.

**Interfaces:**
- Consumes: `Limits`, `Result`, `PoreError` (1); `safe_open::{open_regular, passes}` (3); `visibility::{GlobFilter, walker}` (4); `common::{create_index, OpenMode, METADATA_FILE, write_atomic, MetadataConfig, IndexMetadata}` (6); `language::LanguageRef` (6).
- Produces (the public surface of `file.rs`; spec 7 "Fixed" and "Added"):
  - `pub struct FileIndexOptions { pub language: LanguageRef, pub glob: Vec<String> }` (`Debug, Clone, Serialize, Deserialize, Eq, PartialEq, Default`; default English, no glob).
  - `pub struct FileSearchOptions { pub limit: usize, pub threshold: f32, pub filename_only: bool, pub snippets: bool, pub aggregate: Option<String> }` with `Default { limit: 20, threshold: 0.0, filename_only: false, snippets: false, aggregate: None }` (the `1000` default is gone, spec 7; `sort` and `root_dir` are removed with the CLI).
  - `pub struct Line { pub number: u32, pub text: String }` (`Serialize`); `pub struct FileHit { pub path: PathBuf, pub score: f32, pub lines: Vec<Line>, pub snippet: Option<String> }` (`Serialize`, `lines` and `snippet` skipped when empty); `pub struct SearchOutput { pub hits: Vec<FileHit>, pub truncated: bool }`.
  - `pub struct FileIndex` with `pub fn open(root: &Path, dir: &Path, cache_dir: Option<&Path>, config: &FileIndexOptions, limits: &Limits) -> Result<FileIndex>`, `pub fn search(&self, query: &dyn Query, opts: &FileSearchOptions) -> Result<SearchOutput>`, `pub fn aggregate(&self, query: &dyn Query, opts: &FileSearchOptions) -> Result<serde_json::Value>`, `pub fn index(&self) -> &Index`, `pub fn contents(&self) -> &Field`, `pub fn filepath(&self) -> &Field`, `pub fn ext(&self) -> &Field`, `pub fn doc_count(&self) -> u64`, `pub fn last_update(&self) -> DateTime<Utc>`. `root` and `dir` are canonical (`dir` inside `root`); `cache_dir: None` is an in-RAM index (tests). Stored `filepath` values are relative to `dir`; a hit's `path` is relative to `root`.
  - `update` is Task 8b and does not exist yet; this task's tests build their index through a `#[doc(hidden)] pub fn index_files_for_test(&mut self, files: &[(&str, &str)])` helper that adds documents directly, removed in Task 8b.

**Port table** (every upstream test in `file_index_integration.rs`; names are upstream's):

| Upstream test | Port |
|---|---|
| `create_and_update_index`, `update_reindex_modified_files`, `update_rebuild_forces_full_reindex` | Task 8b (they call `update`) |
| `search_returns_matching_files`, `search_no_matches_returns_empty`, `search_with_limit`, `search_with_threshold_filters`, `search_filename_only_omits_lines`, `search_returns_matching_lines`, `search_line_numbers_are_one_based` | ported here, assertions unchanged except `file()` becomes `path` |
| `search_default_returns_lines_and_no_snippets` | ported, default limit is now 20 |
| `search_returns_snippets_when_opted_in` | changed: the snippet is plain text with the match wrapped in `**`, no `<b>` (spec 5, 7) |
| `delete_index_removes_files` | replaced by Task 7's `remove_dir_leaves_nothing_and_removes_the_lock_file` |
| `file_walker_respects_hidden_toggle` | replaced by Task 8b `hidden_and_gitignored_files_are_never_indexed` (the toggle is gone, spec 6.2) |
| `file_walker_respects_glob_include`, `file_walker_respects_glob_exclude` | replaced by Task 8b glob tests (`oglob` and the override semantics are gone, spec 6.2) |
| `ext_fast_field_is_populated_per_document`, `aggregate_by_ext_counts_matching_files_per_extension`, `aggregate_on_unknown_field_reports_the_field_name` | ported; the aggregate test's `as_u64()` on `doc_count` is the measurement for section 11 item 8 |

- [ ] **Step 1: Write the failing tests.** `tests/common/mod.rs` ports upstream `tests/common.rs` without `GenericIndex` and with a dedicated cache directory (spec 7: the cache never equals the source directory): `create_test_file_index(files, opts) -> (TempDir, FileIndex)` builds `root = tmp/src` and `cache = tmp/cache`, uses `FileIndex::open(&root, &root, Some(&cache), opts, &Limits::default())` and the test helper to add the files. `tests/file_index.rs` holds the ported tests of the table plus new ones: `snippet_is_plain_text_with_double_asterisks` (hit snippet contains `**` around the term and no `<b>`; a title/empty-fragment query yields `snippet: None`); `regex_query_returns_hits_without_lines` (`contents:/por.*/`, `allow_regexes`; hit present, `lines` empty); `hit_whose_file_vanished_is_skipped_on_every_query_path` (index `a.txt`, delete it, then search plain, `snippets: true` and regex: no hit and no error in all three; this is the spec 6.5 check through `safe_open::passes`); `hit_whose_file_became_a_symlink_is_skipped_and_never_read` (unix: replace `a.txt` by a symlink to a file containing a unique token; the unique token never appears in any result, for plain and snippet searches); `hit_whose_parent_became_a_symlink_is_skipped` (unix); `reader_uses_the_manual_reload_policy` (assert through `index().reader_builder()` is not observable; instead assert that after `search` returns, no thread named `thread-tantivy-meta-file-watcher` exists: list `/proc/self/task/*/comm` on Linux, skip elsewhere); `unusual_file_names_round_trip` (names `a b.txt`, `é.txt`, `q"uote.txt`: hit path equals the name and `lines` is non-empty); `limit_plus_one_sets_truncated` (3 matching files, `limit: 2`: two hits and `truncated == true`; `limit: 3`: three hits, `truncated == false`); `lines_per_hit_are_capped` (a file with 50 matching lines and `max_lines_per_hit 20`: exactly 20 lines); `unwraps_became_errors` (open on a cache directory path that is a regular file returns `Err`, not a panic, covering upstream `file.rs:413`'s `canonicalize().unwrap()`, and `open` with a nonexistent `dir` returns `Err`, covering `:394`).
- [ ] **Step 2: Run** `cargo nextest run -p pore --test file_index` (expected: FAIL, module missing).
- [ ] **Step 3: Vendor and change.** Copy `file.rs` and `location.rs` from `$SCRATCH`, keep the MIT header, and apply, citing upstream lines: remove `mlua` and `macros` imports, `#[create_option_copy]` (`file.rs:97,137`), both `IntoLua` impls (`:227-234`, `:298-311`), the `Display` impl (`:725-751`) and `get_file_walker` (`:429-463`); replace `FileIndexOptions`/`FileSearchOptions` as in "Interfaces"; `FileIndex::open` replaces `get_or_create` (`:382-420`) and returns errors where `:394`, `:398-410` and `:413` unwrap or expect; `search` (`:603-722`) opens its reader with `ReloadPolicy::Manual` (was `OnCommitWithDelay`, `:611`), asks Tantivy for `limit + 1` hits to set `truncated`, drops `sort` and `root_dir`, never unwraps the stored path (`:653`), builds snippets with `Snippet::fragment()` and `Snippet::highlighted()` into `**`-wrapped plain text instead of `to_html()` (`:663-664`), and before reading lines runs every hit's path through `safe_open::passes` (the existence check of spec 6.5, all query paths) and skips a failing hit; `location::positions_to_lines` (`location.rs:110-150`) opens through `safe_open::open_regular(root, rel, max_file_bytes)` instead of `File::open(filepath)?` (`:118`) and stops after `max_lines_per_hit` lines; `get_search_results` (`:55-99`) is unchanged. `aggregate` (`:538-587`) is unchanged except it opens its reader with `ReloadPolicy::Manual`.
- [ ] **Step 4: Run** the same command (expected: all passed) and the gates; `cargo nextest run -p pore` (expected: everything so far passes).
- [ ] **Step 5: Commit** `feat(pore): vendor FileIndex with safe reads, plain snippets and truncation`.

---

### Task 8b: `FileIndex::update`: replace, remove, caps, cancel

**Files:** Modify `shared/pore/src/file.rs`, `shared/pore/tests/file_index.rs`; create `shared/pore/tests/update.rs`.

**Tier/Oracle:** Sonnet, diff checked. Oracle: spec 6.2, 6.3 (last sentences), 6.5, 6.6 (cancel), 7 "Fixed", and the upstream `update` (`file.rs:478-526`) it replaces.

**Interfaces:**
- Consumes: Task 8a's `FileIndex`; `visibility::{walker, GlobFilter}`; `safe_open::open_regular`; `common::write_atomic`; `Limits`.
- Produces:
  - `pub struct UpdateControl<'a> { pub rebuild: bool, pub deadline: Instant, pub cancel: &'a AtomicBool }`.
  - `pub struct UpdateReport { pub files_seen: usize, pub indexed: usize, pub removed: usize, pub skipped: usize }`.
  - `FileIndex::update(&mut self, ctl: &UpdateControl) -> Result<UpdateReport>`. Behaviour: walk with `visibility::walker(dir, limits.walk_threads)` and a `filter_entry` over `GlobFilter` (built from `config.glob`, base `dir`); for each regular file open through `safe_open::open_regular(root, rel, max_file_bytes)`; a refusal means the path is treated as gone; read to string (non-UTF-8 or unreadable: skipped, not an error); a file with `modified > last_update` or `rebuild` replaces its document (`delete_term` on `filepath` then `add_document`, one writer, one commit); after the walk every indexed `filepath` not seen in this walk, or seen but refused, has its document deleted; more than `max_files` files yields `Code::TooLarge` with the writer ended uncommitted; the deadline and the cancel flag are checked before each file; the metadata file is written with `write_atomic` after the commit; the writer is ended with `wait_merging_threads` (never a bare drop). A cancel or deadline: set `NoMergePolicy` (`tantivy::merge_policy::NoMergePolicy`, `IndexWriter::set_merge_policy`, verified `index_writer.rs:470`), end the same uncommitted writer with `wait_merging_threads`, return `Code::Timeout`; the caller purges the cache (Task 12). `rollback` is never called (spec 6.6, `index_writer.rs:564-583`).
  - The `index_files_for_test` helper of Task 8a is deleted and its callers move to `update`.

- [ ] **Step 1: Write the failing tests.** `tests/update.rs` (tempdir source tree and dedicated cache dir): the ported `create_and_update_index`, `update_reindex_modified_files`, `update_rebuild_forces_full_reindex` (upstream `file_index_integration.rs:10-20, 178-200`); `modified_file_does_not_appear_twice` (write, update, rewrite with a later mtime via `File::set_modified`, update: one hit); `moved_or_deleted_file_leaves_the_index_on_update` (delete, update: `removed == 1`, no hit) and `search_over_a_stale_index_does_not_fail` (delete without update, search: `Ok`, no hit); `hidden_and_gitignored_files_are_never_indexed` (`.hidden.txt`, `.gitignore` with `ignored.txt`, no `.git`; neither found); `symlinks_are_never_indexed_or_followed` (unix, a symlink to a file and to a directory); `fifo_in_the_tree_does_not_block_an_update` (unix, `mkfifo`; the update returns within 5 s and the other files are found); `huge_file_is_skipped_before_it_is_read` (cap 1 KiB, a 10 MiB file: `skipped >= 1`, and the process peak memory is not asserted; assert the file is absent from results); `file_over_the_count_cap_is_too_large` (`max_files 3`, 5 files: `Code::TooLarge`, and a previously committed index still answers its old query); `glob_include_and_exclude_filter_the_walk` (`["*.rs"]`; `["!*.log"]`; `["!vendor/"]`; `[".env"]` with a hidden `.env` still not indexed); `binary_and_non_utf8_files_are_skipped` (bytes `FF FE 00` in `b.bin`, other files indexed, no error); `unreadable_entries_do_not_fail_the_update` (unix, `chmod 000` on a subdirectory and a file; skip with a message when `rustix::process::geteuid().is_root()`); `future_and_equal_mtimes_index_once` (a file with mtime now plus 1 h, and one with mtime equal to `last_update`: after two updates each has exactly one hit); `deadline_in_the_past_returns_timeout_and_releases_the_writer` (after the `Timeout`, a new `FileIndex::open` plus `update` on the same cache succeeds, proving the Tantivy writer lock was released); `cancel_starts_no_new_merge` (many small files with `writer_bytes` set low via `Limits` so several segments flush; set `cancel` mid-walk from a file-count hook through a thread; after the `Timeout`, list `<cache>/*.idx` files and assert that a fresh reader sees only the previously committed documents and that no merge output appears: the set of segment ids in `meta.json` is unchanged); `metadata_is_written_atomically` (after `update`, `pore_meta.json` parses and no `pore_meta.json.tmp` remains); `write_failure_of_metadata_keeps_the_old_file` is covered by Task 6.
- [ ] **Step 2: Run** `cargo nextest run -p pore --test update --test file_index` (expected: FAIL).
- [ ] **Step 3: Implement** per "Interfaces". The deletion pass needs the set of indexed `filepath` values: enumerate with `AllQuery` and the stored field (a few tens of thousands of documents; any method is fine), then `delete_term(Term::from_field_text(filepath, p))` for each stale one.
- [ ] **Step 4: Run** the same command (expected: all passed) and `cargo nextest run -p pore` plus the gates.
- [ ] **Step 5: Commit** `feat(pore): update replaces, removes, caps and cancels safely`.

---

### Task 9: Query parsing with hints

**Files:** Create `shared/pore/src/query.rs`, `shared/pore/tests/query.rs`; modify `src/lib.rs`.

**Tier/Oracle:** Sonnet. Oracle: spec 5 (the query-error bullet) and upstream `apps/pore/src/main.rs:108-111` (`QueryParser::for_index(index, [contents])` with `allow_regexes()`).

**Interfaces:**
- Consumes: `FileIndex` (8a), `PoreError`, `Code`.
- Produces: `pub fn parse_file_query(index: &FileIndex, text: &str) -> Result<Box<dyn tantivy::query::Query>>`. A blank (empty or whitespace) query is `BadArgument`. A parse error is `BadArgument` whose message repeats the query, says that `:` introduces a field name and that a phrase containing it must be quoted, and lists the valid fields `contents` and `filepath` (where `filepath` is stored whole, so a regex on it matches the entire path).

- [ ] **Step 1: Write the failing tests:** `blank_query_is_bad_argument` (`""`, `"   "`); `colon_query_is_bad_argument_with_the_hint` (`std::io::Error`: the message contains `std::io::Error`, contains `:`-explanation text `field name`, `quoted`, `contents` and `filepath`; this also settles that Tantivy 0.26.2 rejects it; if it does not, surface the conflict); `quoted_phrase_with_colons_parses` (`"std::io::Error"`); `field_syntax_parses` (`filepath:foo`, `contents:bar`); `regex_syntax_parses` (`contents:/pore.*/`); `unknown_field_is_bad_argument`.
- [ ] **Step 2: Run** `cargo nextest run -p pore --test query` (expected: FAIL).
- [ ] **Step 3: Implement** per "Interfaces".
- [ ] **Step 4: Run** the same command (expected: 6 passed) and the gates.
- [ ] **Step 5: Commit** `feat(pore): query parsing with the bad_argument hint`.

---

### Task 10: The jq engine (function set, streaming, `halt`)

**Files:** Create `shared/pore/src/jq/mod.rs`, `shared/pore/src/jq/engine.rs`, `shared/pore/tests/jq_engine.rs`; modify `src/lib.rs`.

**Tier/Oracle:** Sonnet, diff checked. Oracle: upstream's jq tests (`$SCRATCH/rsutils/libs/pore-core/src/jq.rs:81-154`, ported unchanged where the API allows), spec 6.7, and the measurements in "Decisions the plan makes" 1 and 2.

**Interfaces:**
- Produces:
  - `pub enum JqError { Compile(String), Runtime(String), Halt(i32) }` (`Debug`, `Display`, `std::error::Error`).
  - `pub struct JqEngine` (`Debug`); `JqEngine::compile(filter: &str) -> std::result::Result<JqEngine, JqError>` builds the function set as `jaq_core::funs::<data::JustLut<Val>>().chain(jaq_std::funs().filter(|f| f.0 != "env"))` (the tuple's first field is the name, `jaq-core-3.1.2 src/native.rs:11`).
  - `JqEngine::run_stream(&self, input: serde_json::Value, sink: &mut dyn FnMut(serde_json::Value) -> std::ops::ControlFlow<()>) -> std::result::Result<(), JqError>`: feeds each output to the sink as it is produced and stops when the sink breaks; never calls `jaq_core::unwrap_valr`; a runtime exception is `Runtime`, a `halt(n)` exception (`Exn::get_halt`) is `Halt(n)`.
  - `pub const DENIED_FUNCTIONS: &[&str] = &["env"]` and `pub fn function_names() -> Vec<String>` (sorted, deduplicated native names after the filter).

- [ ] **Step 1: Write the failing tests** (`tests/jq_engine.rs`): the nine upstream tests ported with `run_stream` collecting into a `Vec` (`compile_valid_filter`, `compile_invalid_filter`, `run_identity_filter`, `run_field_access`, `run_array_filter`, `run_multiple_outputs`, `run_empty_output`, `run_string_interpolation`, `run_sort_by`); `env_is_undefined` (`compile("env")` is `Err(Compile)`); `dollar_env_is_undefined` (`$ENV`: `Err(Compile)`); `halt_is_an_error_not_an_exit` (`halt(3)` returns `Err(Halt(3))` and the test process is still alive; this is the case that ends the process under upstream's `unwrap_valr`); `sink_break_stops_an_endless_filter` (`range(0;1e9)` with a sink that breaks after 5 outputs returns `Ok` in under 1 s having seen exactly 5); `function_set_is_pinned` (`function_names()` equals the checked-in list `tests/jq_function_names.txt`, one name per line, generated once with a throwaway program at Step 3; the test fails when `jaq-std` adds or removes a function, and its failure message tells the maintainer to review the new function for I/O, environment or process access before updating the list).
- [ ] **Step 2: Run** `cargo nextest run -p pore --test jq_engine` (expected: FAIL).
- [ ] **Step 3: Implement** per "Interfaces". Convert values through serde (`serde_json::from_value::<Val>` for input, `serde_json::to_value(&val)` for each output; the `serde` feature of `jaq-json` provides both). Generate `tests/jq_function_names.txt` from `function_names()` once and read it before committing (expect about 96 names including `halt`, `now`, and no `env`; review the list for any function that reads files, the clock beyond `now`, or the environment, and report it if one exists).
- [ ] **Step 4: Run** the same command (expected: 14 passed) and the gates.
- [ ] **Step 5: Commit** `feat(pore): jq engine without env, streaming, halt as an error`.

---

### Task 11: jq child process: protocol, worker, runner

**Files:** Create `shared/pore/src/jq/protocol.rs`, `shared/pore/src/jq/worker.rs`, `shared/pore/src/jq/runner.rs`, `shared/pore/tests/jq_runner.rs`; fill `shared/pore/tests/bin/jq_worker.rs`; modify `shared/pore/src/jq/mod.rs`.

**Tier/Oracle:** Sonnet, diff checked (highest error cost of the PR: a hang or a missed kill takes a server down). Oracle: spec 6.7 and section 9's jq lines; measured behaviour of the pathological filters (decisions 1, 2) is in the tests below.

**Interfaces:**
- Consumes: `JqEngine`, `JqError` (10); `Code`, `PoreError` (1); `JqLimits` (1).
- Produces:
  - Wire (protocol.rs, spec 6.7): the request is one JSON object `{"filter": <string>, "input": <json>}` on the child's stdin followed by EOF; every stdout line is `{"o": <value>}`, `{"s": "done"}` or `{"s": "error", "kind": "compile"|"runtime"|"halt", "message": <string>}`.
  - `pub fn worker_main(memory_bytes: u64) -> i32` (worker.rs): sets the memory limit first (Linux: `rustix::process::setrlimit(Resource::As, ..)` with current and maximum equal to `memory_bytes`; other platforms: no limit, documented), reads stdin to the end, runs the engine, writes each output as a tagged line and flushes after each, ends with the status line, returns the exit code (0 after `done` or `error`). A front's `main` calls it, before any async runtime exists, when its first argument is `--jq-worker` (`--jq-worker <memory_bytes>`).
  - `pub struct WorkerCommand { pub program: PathBuf, pub args: Vec<OsString> }` with `WorkerCommand::current_exe(memory_bytes: u64) -> std::io::Result<WorkerCommand>`.
  - `pub struct JqOutcome { pub outputs: Vec<serde_json::Value>, pub truncated: bool }`.
  - `pub fn run_jq(worker: &WorkerCommand, filter: &str, input: &serde_json::Value, limits: &JqLimits) -> Result<JqOutcome>` (runner.rs). Behaviour: filter over `max_filter_bytes` or serialized input over `max_input_bytes` is `TooLarge` before any process starts; spawn with stdin and stdout piped, stderr null; a writer thread writes the request while the main thread reads (so an input over 64 KB cannot deadlock the two pipes); lines are read with a length cap (`max_line_bytes`): an over-long line, or the item cap or the byte cap, makes the parent kill the child at once, discard the partial line and return the outputs so far with `truncated: true`; a watchdog kills the child at `limits.timeout` and the result is `Code::Timeout`; a status line `error` with kind `compile`, `runtime` or `halt` is `BadArgument` carrying the message; a stream that ends without a status line when the parent did not stop it (abort, out of memory, signal) is `Code::JqFailed`; the child is always reaped.

- [ ] **Step 1: Write the failing tests** (`tests/jq_runner.rs`, worker is `env!("CARGO_BIN_EXE_pore-jq-worker")`, default `JqLimits` with a 5 s timeout unless stated): `ported_identity_and_field_filters_work_through_the_child`; `env_is_undefined_in_the_child` (`BadArgument`); `halt_in_the_child_is_bad_argument_and_the_parent_lives`; `item_cap_gives_truncated_not_jq_failed` (`range(0;1000000)` with `max_items 10`: 10 outputs, `truncated`, and elapsed under 5 s, proving the child was killed at once); `byte_cap_gives_valid_json_and_truncated` (large string outputs with a small `max_bytes`: every returned value is valid JSON, `truncated`); `over_long_line_is_discarded_and_truncated` (`"x" * 70000` with `max_line_bytes 65536`: no partial value returned, `truncated`); `until_false_is_stopped_by_the_timeout` (`until(false;.)`, timeout 1 s: `Code::Timeout`, elapsed under 4 s, and no child process remains: check with `Child::try_wait` on the retained handle through a `#[doc(hidden)] pub fn run_jq_with_child` that also returns the pid, then assert `kill(pid, 0)` fails via `rustix::process::test_kill_process`, unix); `loop_that_writes_nothing_after_the_cap_is_still_killed` (`(range(0;1000), (until(false;.) | empty))` with `max_items 10`: returns `truncated` in under 4 s, spec 6.7 "does not wait for a closed pipe"); `stack_overflow_is_contained` (`def f:[f];f`: `Code::JqFailed`, the test process lives; measured: the child aborts with SIGABRT, exit 134); `memory_limit_stops_a_huge_allocation` (Linux only: `[range(0;1e9)]|length` with `memory_bytes` 256 MiB and timeout 20 s: `Code::JqFailed` within 15 s, not `Timeout`); `input_over_64kb_does_not_deadlock` (a 200 KB input with `.|length`, `max_input_bytes` raised to 1 MiB: completes under 5 s); `filter_and_input_caps_are_too_large` (no process spawned: use a worker path that does not exist and still get `TooLarge`); `a_filter_output_equal_to_a_status_line_is_still_an_output` (`{"s":"done"}` as a filter output arrives in `outputs`, and the stream is not mistaken for finished); `a_stream_without_a_status_line_is_jq_failed` (a test worker mode: set `PORE_TEST_JQ_DROP_STATUS=1` in the helper binary's environment so it exits 0 after outputs without the status line: `Code::JqFailed`, never a truncated success); `worker_is_dispatched_before_any_runtime` is covered by the helper binary being a plain `fn main()`.
- [ ] **Step 2: Run** `cargo nextest run -p pore --test jq_runner` (expected: FAIL).
- [ ] **Step 3: Implement** per "Interfaces". `tests/bin/jq_worker.rs` is `fn main() { std::process::exit(pore::jq::worker_main(<memory_bytes from args[2]>)) }` with the status-drop switch above.
- [ ] **Step 4: Run** the same command (expected: all passed; the Linux-only memory test absent elsewhere), `cargo nextest run -p pore`, the gates, and `cargo check --target x86_64-pc-windows-gnu -p pore --all-targets` as in Task 3.
- [ ] **Step 5: Commit** `feat(pore): jq in a child process with caps, kill and abort containment`.

---

### Task 12: `search`, `index_status`, `index_clear`

**Files:** Create `shared/pore/src/search.rs`, `shared/pore/tests/search.rs`; modify `src/lib.rs`.

**Tier/Oracle:** Sonnet, diff checked. Oracle: spec 5 (`pore_search`, `pore_index` rows), 6.6 (the protocol), 9 (the concurrency and bounds lines).

**Interfaces:**
- Consumes: everything above.
- Produces:
  - `pub struct Env { pub layout: Layout, pub limits: Limits, pub roots: Vec<PathBuf>, pub jq: WorkerCommand }`.
  - `pub struct SearchRequest { pub query: String, pub dir: Option<String>, pub limit: Option<usize>, pub threshold: Option<f32>, pub language: Option<LanguageRef>, pub glob: Vec<String>, pub snippets: bool, pub aggregate: Option<String>, pub jq: Option<String>, pub rebuild: bool }`.
  - `pub enum SearchResponse` (`Serialize`, untagged): `Hits { root: String, hits: Vec<FileHit>, truncated: bool }`, `Buckets { root: String, buckets: Vec<Bucket> }` with `Bucket { key: String, count: u64 }`, `Jq { root: String, results: Vec<serde_json::Value>, truncated: bool }`.
  - `pub fn search(env: &Env, req: &SearchRequest) -> Result<SearchResponse>`.
  - `pub struct IndexStatus { pub root: String, pub indexes: Vec<IndexEntry> }` with `IndexEntry { dir: String, language: String, files: u64, bytes: u64, updated: String }`; `pub fn index_status(env: &Env, dir: Option<&str>) -> Result<IndexStatus>`; `pub struct Cleared { pub root: String, pub removed: usize }`; `pub fn index_clear(env: &Env, dir: Option<&str>) -> Result<Cleared>`.
  - Protocol of `search` (spec 6.6): `select` the root and `dir`, `ensure_visible`, compute the key; update phase under `cache::open_for_update` (exclusive), `FileIndex::open` and `update`, handle dropped, lock released; on `Timeout` purge the cache directory (`cache::remove_dir`) and return `Timeout`; if the cache directory is over `cache_budget_bytes` purge it and return `TooLarge`; query phase under a shared lock: open, parse, search, drop; if the directory is gone when the query phase opens it, run the update phase once more and retry the query phase once, then `Busy`; every acquisition uses the call's deadline; `cache::touch`, then `cache::evict` (best effort, ignoring its error) and `cache::sweep` after the response is built; `limit` clamps to `[1, max_limit]`; the response `root` is the selected root; `aggregate` supports `ext`; `jq` runs `run_jq` over the `hits` array (or the aggregate JSON). A panic is not caught here (PR 2 owns the front).

- [ ] **Step 1: Write the failing tests** (`tests/search.rs`, an `Env` over tempdirs, `jq` pointing at the helper binary): `empty_tree_returns_no_hits`; `blank_query_is_bad_argument`; `search_finds_a_file_and_echoes_the_root`; `second_search_does_not_reindex` (a counter through `Limits`-free means: the cache directory's `pore_meta.json` mtime is unchanged); `rebuild_reindexes`; `dir_outside_roots_is_outside_roots`; `dir_naming_a_hidden_directory_is_bad_argument` (`.secret` containing a matching file: never in results); `dir_below_a_gitignored_directory_is_bad_argument`; `with_two_roots_dir_selects_each_and_echoes_it`; `language_changes_the_cache_key` (two languages give two cache directories; the first is untouched); `glob_changes_the_cache_key`; `limit_is_clamped_to_max`; `aggregate_ext_returns_numeric_counts` (the `count` values are JSON numbers; section 11 item 8); `jq_result_is_cut_between_outputs` (`jq: ".[]"` with a low `max_bytes`: `results` all valid, `truncated`); `cache_over_budget_is_too_large_and_purged`; `eviction_removes_an_old_cache_after_a_search` (budget fits one cache; search `dirA` then `dirB`: `dirA`'s cache gone, `dirB`'s present); `query_phase_retry_after_the_cache_vanished` (a hook through a `#[doc(hidden)] pub static` test seam that deletes the cache between the phases once: the call still returns hits; a second deletion yields `Busy`); `busy_when_another_process_holds_the_lock` (`hold-lock` exclusive on the cache's lock, `deadline` 500 ms: `Busy` within 1.5 s); `two_threads_searching_the_same_workspace_end_in_success_or_busy_and_the_index_is_intact` (8 iterations of two threads, then a final search finds the file); `an_indexing_timeout_releases_the_lock_and_the_cache_is_purged` (deadline in the past: `Timeout`, then a normal search succeeds); `status_lists_the_selected_root_only_with_counts` (`files`, `bytes`, `updated` non-empty, language `english`); `clear_removes_the_cache_and_lock_files` (directory and lock file gone; a second `index_status` is empty); `clear_is_all_or_nothing_when_one_is_busy`; `a_second_workspace_default_names_do_not_collide` is Task 7's lock-name test.
- [ ] **Step 2: Run** `cargo nextest run -p pore --test search` (expected: FAIL).
- [ ] **Step 3: Implement** per "Interfaces".
- [ ] **Step 4: Run** the same command (expected: all passed), `cargo nextest run -p pore` (all green), the gates.
- [ ] **Step 5: Commit** `feat(pore): search, index status and clear with the two-phase lock protocol`.

---

### Task 13: Measurements, final numbers, docs, gates

**Files:** Modify `docs/specs/2026-12-07-pore-plugin-design.md` (new section 14), `shared/pore/src/limits.rs` (final defaults), `shared/pore/README.md`, `shared/pore/CHANGELOG.md`; create `shared/pore/tests/measure.rs` (`#[ignore]`, run on demand).

**Tier/Oracle:** Haiku for the doc edits; the timing runs are the main thread's alone. Oracle: spec section 11, items 1, 2, 5, 6, 7, 8, 10, 11, 12.

**Interfaces:** Produces the measured final `Limits::default()` and spec section 14, "Measurements recorded in PR 1a".

- [ ] **Step 1: Item 2 (index time and memory).** `measure.rs` indexes a generated tree (10 000 files of 4 KiB) and, when `PORE_MEASURE_TREE` names a real directory (use this repository), that tree; prints seconds and peak RSS (`/proc/self/status` `VmHWM` on Linux). Timing discipline (CLAUDE.md): the main thread alone, background run, no other tool call until it ends, list processes first and kill stale runs, two runs, quote the warm figure and the range, state that background load was uncontrolled. Set `max_files`, `max_file_bytes`, `deadline`, `cache_budget_bytes` from the figures and record them.
- [ ] **Step 2: Items 1, 6, 7, 8, 10, 12** from the tests of Tasks 5, 10, 11, 12, 8b: copy the outcomes into section 14: item 1 (`until(false;.)` hangs, `[range(0;1e9)]` allocates without bound, `def f:[f];f` aborts the process with a stack overflow, `def f: f; f` hangs, `halt(n)` exits the process under upstream's `unwrap_valr`; all contained by the child, caps and kill), item 6 (`$ENV` does not exist, `env` is removed by name, function set pinned), item 7 (`proc-guard` kills trees, no memory limit: not used; `Child::kill` suffices), item 8 (counts are JSON numbers), item 10 (std `try_lock` suffices; Windows share-mode rule in `lock.rs`), item 12 (cancel test).
- [ ] **Step 3: Item 5 (regex cost).** In `measure.rs`, run `contents:/(a|aa)+b/`, `contents:/.*.*.*.*x/`, `contents:/[a-z]{1,200}x/` and a 10 000-alternation pattern against the 10 000-file index; record the time of each. If any exceeds the deadline by an order of magnitude and cannot be interrupted, record it as an open risk for the owner (spec 11.5: "outcome decides"); do not add a mitigation without the owner.
- [ ] **Step 4: Item 11 (platforms).** Record what the CI run of this PR shows for Windows and macOS (reparse point test, lock test, `openat2` fallback test) after the push; until CI has run, write `not measured` for each. The Linux `openat2` result comes from `safe_open` tests; the oldest-kernel question stays `not measured`.
- [ ] **Step 5: README and CHANGELOG.** README: what the crate exports, the safety guarantees in one paragraph each (what is never indexed, what is read, where files live), the limits, the platform statement (Linux measured; Windows and macOS `not measured`; the jq child has no memory cap on Windows and macOS), and the plain statement that hidden/gitignored exclusion reduces the chance of exposing secrets and does not remove it, and that the cache holds a plaintext copy of every indexed file (spec 6.2). CHANGELOG `Unreleased`: one bullet per capability.
- [ ] **Step 6: Gates.** `cargo fmt --all -- --check`; `cargo clippy --workspace --all-targets --all-features -- -D warnings`; `typos`; `scripts/check-license-headers.sh` (all tracked files, expected exit 0); `cargo deny check`; `bash scripts/check-doc-paths.sh`; `bash scripts/check-gate-wiring.sh`; `cargo nextest run --workspace --no-fail-fast` (expected: all pass; report any failure outside `pore` as pre-existing only after confirming on `main`). Expected: every command exits 0.
- [ ] **Step 7: Commit** `docs(pore): record the PR 1a measurements and the engine README`. Then push the branch and open PR 1a with `gh pr create` only after the owner says so; the PR body lists the "Decisions the plan makes" as the review checklist.

---

## Mechanism to test table (spec 9: "a mechanism without such a test is not done")

| Mechanism (spec) | Test that fails without it | Task |
|---|---|---|
| 6.1 precedence, blank and invalid `PORE_DIR`, Agy no fallback, relative `dir`, nested roots, outside, `..`, symlink out | the 15 tests of `tests/roots.rs` | 2 |
| 6.2 walk root and chain visibility; hidden, gitignored, symlink never indexed; glob as filter (exclude-only, directory prune, `.env` cannot re-include) | `ensure_visible_*`, `glob_*`, `walker_skips_*`, `hidden_and_gitignored_files_are_never_indexed`, `glob_include_and_exclude_filter_the_walk` | 4, 8b |
| 6.3 cache location, key, marker, schema version, in-place rebuild, marker-less purge | `creates_a_cache_atomically`, `old_schema_version_is_purged_and_rebuilt_in_place`, `marker_less_hash_dir_is_purged_on_open`, `language_changes_the_cache_key` | 7, 12 |
| 6.3 overlap refusal, shared base accepted | `layout_*` | 7 |
| 6.3 atomic creation, stale `.tmp-`/`.trash-` sweep, removal leaves nothing | `a_crash_before_the_rename_*`, `sweep_*`, `remove_dir_leaves_nothing_*` | 7 |
| 6.3 never-wipe open mode (used by 1b) | `fail_on_failure_leaves_the_files_untouched_*` | 6 |
| 6.3 readers `Manual`, no watcher thread; writes end with `wait_merging_threads`; bounded retry to `busy` | `reader_uses_the_manual_reload_policy`, `deadline_in_the_past_*`, `remove_dir_*` | 8a, 8b, 7 |
| 6.3 mode 0700 | `unix_directories_are_0700` | 7 |
| 6.5 safe-open beneath, FIFO, size, vanished or swapped hit on every query path, `openat2` fallback | `tests/safe_open.rs`, `hit_whose_*` | 3, 8a |
| 6.5 caps: files, per-file bytes, lines per hit, limit, output bytes, deadline | `file_over_the_count_cap_*`, `huge_file_*`, `lines_per_hit_are_capped`, `limit_is_clamped_*`, `jq_result_is_cut_*`, `an_indexing_timeout_*` | 8b, 8a, 12 |
| 6.6 locks: exclusive and shared, deadline to `busy`, sorted all-or-nothing, crash leftover, unlinked file grants no exclusion, per-workspace names, Windows share mode | `tests/lock.rs` | 5 |
| 6.6 two-phase search, retry once, busy across processes, no wipe under two servers | `query_phase_retry_*`, `busy_when_another_process_*`, `two_threads_*` | 12 |
| 6.6 cancel: `NoMergePolicy`, no `rollback`, cache purged, lock released | `cancel_starts_no_new_merge`, `an_indexing_timeout_releases_the_lock_and_the_cache_is_purged` | 8b, 12 |
| 6.7 `env` and `$ENV` undefined, function set pinned, `halt` | `env_is_undefined*`, `dollar_env_*`, `function_set_is_pinned`, `halt_*` | 10, 11 |
| 6.7 caps, kill at once, partial line discarded, tagged lines, no status line is `jq_failed`, timeout, abort and memory containment, 64 KB input | `tests/jq_runner.rs` | 11 |
| 7 modified file replaces; vanished removed; `update` honours deadline; atomic metadata; default limit; plain snippets; unwraps became errors; unwrap list in spec 2 | `modified_file_does_not_appear_twice`, `moved_or_deleted_*`, `metadata_is_written_atomically`, `snippet_is_plain_text_*`, `unwraps_became_errors` | 8a, 8b |
| 5 query error hint, blank query | `tests/query.rs` | 9 |
| 5 `aggregate` numeric counts | `aggregate_ext_returns_numeric_counts` | 12 |
| Review Focus 1 to 5 | see "Review Focus" | 8a, 8b, 12 |

Upstream weak oracles named by spec 9: the delete test at `file_index_integration.rs:202` and `common.rs:357` are replaced by `remove_dir_leaves_nothing_and_removes_the_lock_file` (Task 7), which asserts the directory and the lock file are gone.

## Exhaustiveness audit (writing-plans self-review)

- **Spec coverage:** each requirement of section 10's PR 1a row has a task: vendor and trim (6, 8a), file index (8a, 8b), safety layer (2 to 5, 7, 8b, 12), jq hardening and helper binary (10, 11), notice files and the license-header script (0, decision 4), tests (every task), the engine-level measurements 1, 2, 5, 6, 7, 8, 10, 11, 12 (13). Section 9 lines for 1b (collections, `orphans`, `pore_doc_*`, `pore_eval`) and for fronts (skill check, MCP end to end, tool descriptions, panic-to-error, `PORE_DIR` through a real server, workspace key) are PR 1b and PR 2 by the PR table; they are not in this plan on purpose.
- **Deliberately not in PR 1a** (stated so the gap is visible): the Windows job-object memory limit and the macOS resident-size watch (decision 8); `orphans`, workspace key and collection metadata (1b); `ReloadPolicy` and merge behaviour of `GenericIndex` writes (1b); the panic-to-error wrapper and the timeout grace with the in-process busy mark (spec 6.6 last sentences; both live in the front's request handler, PR 2, because the engine is synchronous and the grace needs the caller's task).
- **Placeholders:** none. Values marked provisional (Task 1 limits) are set in Task 13.
- **Forks resolved here, not later:** the safe-open crate (decision 5), the edition (6), the lock primitive (7), the jaq pin (1), the zstd choice (3), `require_git` (9).
- **Verified against existing code:** every upstream citation was read at the pinned commit; every repo citation (`resolve.rs:69-82,133-135`, `store.rs:174`, `ci.yml:62,95`, `README.md:119-128`, `lib.rs:1-7`) was read in this session. The `ignore`, `tantivy`, `jaq-*`, `rustix` citations were read in the cargo registry sources named in the task.

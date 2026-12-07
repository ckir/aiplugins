# pore plugin: spec

Status: DRAFT 2026-12-07, rounds 1 and 2 of the adversarial panel folded (section 13), round 3 pending, awaiting owner review. The owner decided: copy the code into this repository and work like the other plugins (no dependency on the external repository); all four hosts (Claude Code, Qwen, Antigravity, OpenCode); `GenericIndex` and `eval` in scope; jq contained in a child process, subject to the measurement in section 11. Author: Claude, with two agy design consults and a panel review (section 12).

This is a SPEC: intent, contracts and design forks. It carries no line-level implementation plan. A plan for each pull request is written only after the pull request it depends on is merged (section 10).

## 1. Intent

`pore` is the owner's command-line full-text search tool, built on Tantivy. Unlike grep or ripgrep it ranks results (BM25) over stemmed, lower-cased tokens, so it answers "find the files about X" rather than "find this exact string". This plugin gives an agent that capability without installing the CLI: an MCP server plus a skill that says when to prefer it over grep.

It also gives the agent two things the CLI offers a script author: a document index (`GenericIndex`, usable as searchable notes or memory) and a jq evaluator (`eval`).

## 2. Source and provenance

The code is copied, not depended on. Source: the default branch of `github.com/ckir/rsutils`, directory `apps/pore` plus `libs/pore-core` and `libs/pore-macros`, pinned at commit `a4b461b8a3cf0b3303bb3f3c788d54291c9a07b4`. The archived `github.com/ckir/pore` (HEAD `b14bfa5`, version 0.3.0) says in its README and last commit that development moved to `rsutils` (version 0.4.0, Rust edition 2024). All line references below are to `rsutils` at the pinned commit unless noted.

| Fact | Evidence |
|---|---|
| Tokenizer: SimpleTokenizer, RemoveLongFilter(40), LowerCaser, Stemmer; the stemmer language is part of the schema (tokenizer name `stemmer_<Lang>`) | `libs/pore-core/src/common.rs:164-170` |
| Text fields are stored (the cache holds a plaintext copy of what it indexes) | `common.rs:189` (`.set_stored()`) |
| A failed index open deletes every file in the index directory and retries; a changed language is such a failure | `common.rs:201-208`; metadata is reused only when the config is unchanged, `common.rs:150-158` |
| The cache path is `$XDG_CACHE_HOME/pore/<absolute search dir, root stripped>` | `apps/pore/src/main.rs` `find_index_dir` |
| `FileIndex::update` never deletes a document: no deletion call anywhere in `file.rs`; only `generic.rs:201` deletes by id | `grep delete_term libs/pore-core/src` |
| A file that was moved or deleted stays in the index, and search then fails: `positions_to_lines` runs `File::open(filepath)?` at query time | `libs/pore-core/src/location.rs:118` |
| `update` reads each file whole before any size or type check, so a FIFO blocks the walker and a huge file is read into memory | `file.rs:485` |
| `update` holds a 50 MB writer through a parallel walk and writes the metadata file non-atomically | `file.rs:477-523`, `:519` |
| The walker's hidden, gitignore and symlink behaviour is index configuration | `file.rs:432-438` |
| Non-test `unwrap`s reachable by a server | `file.rs:394`, `:413`, `:488`, `:490`, `:653`; `generic.rs:158`, `:225`, `:290`, `:292` |
| `GenericIndex::search` loads each document but returns only `{id, score}`; default limit 1000 | `generic.rs:67`, `:287-294` |
| `update_documents` is delete-commit then add-commit (not atomic) | `generic.rs:198-240` |
| `delete_index` ends with `fs::remove_dir(...).ok()`, which cannot remove a non-empty directory; the upstream test asserts only that the call returns `Ok(true)` (a second test at `common.rs:357` is similar) | `common.rs:236-238`; `libs/pore-core/tests/file_index_integration.rs:200-209` |
| Snippets are produced with `to_html()` (`<b>` markup) and are empty when the fragment is empty | `file.rs:663-664` |
| Tantivy's default `Query::query_terms` visits nothing, so a regex or wildcard query exposes no terms and no positions to derive lines from | tantivy 0.26.2 `src/query/query.rs:162` |
| `eval` on files parses each file as ONE JSON document; only the stdin path is line-by-line | `apps/pore/src/main.rs` `run_eval` |
| Lua is tied into the core, not only `pore-lua`: `IntoLua`/`FromLua` impls and a `FieldMap` impl for `mlua::Table` | `file.rs:228`, `generic.rs:107`, `field_map.rs:34`, `libs/pore-macros/src/lib.rs:117-137` |
| `pore-lua` is a Lua module; the `pore` binary does not use it | `libs/pore-lua/src/lib.rs` header; no use in `apps/pore/src` |
| The jq engine exposes jaq-std with default features (`jaq-std = "3.0.1"`, caret), which include `env` returning every environment variable of the process | `Cargo.toml:27`, `libs/pore-core/src/jq.rs:35`, jaq-std 3.0.4 `src/lib.rs:580-590` |
| `JqEngine::run` iterates the filter with no fuel or cancellation and collects all outputs in a `Vec` before returning | `jq.rs:56-76` |
| Tantivy's index writer takes a file lock inside the index directory; a second writer fails with `LockBusy` | tantivy 0.26.2 `src/indexer/index_writer.rs:979` |
| `repo-tasks` resolves a git directory by following a `.git` file's `gitdir:` target with no back-pointer check, requiring only that the target has a `HEAD` file; an invalid override variable is an error, never a fallback | `shared/repo-tasks/src/resolve.rs` `common_dir_of`; `variable_dir` (`:69-82`) |
| Copied `.rs` files carry only `// SPDX-License-Identifier: MIT`; the copyright line is in `LICENSE` (`Copyright (c) 2021 Steven Arcangeli`); authors on all three crates: Steven Arcangeli and Costas Kirgoussios | `libs/pore-core/src/file.rs:1`, `apps/pore/LICENSE`, `Cargo.toml` of each crate |

Sizes, measured on the archived 0.3.0 tree and so indicative only: `pore-core` about 2.2k lines, `pore-lua` 468, `pore-macros` 163, the binary about 1.2k.

## 3. Goals and non-goals

Goals:

1. An MCP server on all four hosts, with the engine shared in `shared/pore/`.
2. Ranked file search that an agent cannot turn into a way to read or index files outside its workspace, or files the search itself would refuse.
3. A document index and a jq evaluator, with bounds that keep one bad call from taking the server down or destroying stored data.
4. A skill that says when to use pore and when not to (exact punctuation, identifiers longer than 40 characters, and anything grep answers).

Non-goals: the Lua module and any Lua dependency; the `pore` command-line binary, its output rendering and colour, `--files` and `--indexes` listings, and the config-file named indexes; installing or invoking a standalone `pore`; a configurable document schema; indexing hidden, gitignored or symlinked files; sharing collections between git worktrees.

## 4. Architecture

Follows `docs/PLUGIN_GUIDELINES.md` section 1: logic in an engine, a thin front per host.

| Piece | Folder | Kind |
|---|---|---|
| Engine | `shared/pore/` (library crate; joins the workspace by the `shared/*` glob) | n/a |
| Claude Code front | `claude-code/plugins/pore-mcp-cc/` | A |
| Qwen front | `qwen/plugins/pore-mcp-qwen/` | A |
| Antigravity front | `antigravity/plugins/pore-mcp-agy/` | A |
| OpenCode front | `opencode/plugins/pore-mcp-opencode/` | C; stages the Claude Code binary through `CC_VERSION` |

The family is `pore-mcp`. Each front carries `skills/pore/SKILL.md`. Each Rust front is an rmcp stdio server in the style of `claude-code/plugins/repo-tasks-mcp-cc/src/bin/mcp.rs`; its single shipped binary also answers the internal `--jq-worker` mode (section 6.7).

## 5. Tool surface

Seven tools. Every tool returns a JSON object. A failure is an MCP error result whose text starts with a stable code (`outside_roots`, `no_workspace`, `busy`, `too_large`, `timeout`, `bad_argument`, `not_found`, `index_incompatible`) followed by a message. Initial limits below are proposals; section 11 sets the final numbers from measurement. Every tool that works inside a workspace takes an optional `dir` that selects the root (inside the effective roots, section 6.1; default the first root) and echoes that root in its result.

| Tool | Parameters | Returns |
|---|---|---|
| `pore_search` | `query` (required); `dir`; `limit` (default 20, max 100); `threshold`; `language` (part of the index key); `glob` (pore's `--glob`: a pattern includes, a `!` pattern excludes; `--oglob` is not exposed); `snippets`; `aggregate` (`ext`); `jq`; `rebuild` | `{root, hits: [{path, score, lines?: [{number, text}], snippet?}], truncated}`; with `aggregate`: `{root, buckets: [{key, count}]}`; with `jq`: `{root, results: [<each jq output>], truncated}` |
| `pore_index` | `action`: `status` or `clear`; `dir` | `{root, indexes: [{dir, language, files, bytes, updated}]}` for `status`; `{root, removed}` for `clear` |
| `pore_doc_put` | `collection` (default `default`); `dir`; `docs`: `[{id, text, title?, tags?}]`; `language` (used only when the collection is created) | `{root, collection, language, upserted}` |
| `pore_doc_search` | `collection`; `dir`; `query`; `limit` (default 10, max 100); `threshold`; `full`; `jq` | `{root, collection, hits: [{id, score, title, tags, snippet or text}], truncated}`; with `jq`: `{root, collection, results: [...], truncated}` |
| `pore_doc_delete` | `collection` (optional when `orphans` is set); `dir`; `ids`; `drop_collection`; `orphans` | `{root, collection, deleted, dropped, orphans_removed}` |
| `pore_doc_list` | `dir`; `collection?` | `{root, collections: [{name, language, documents, bytes}], orphans: n}`, or the ids and titles of one collection, size-capped |
| `pore_eval` | `filter` (required); `json` (inline) or `files` (inside the roots; JSON or JSONL); `dir` | `{root?, results: [<each output>], truncated}` (`root` only with `files`) |

Contract details:

- `truncated` is true when any limit (`limit`, an output size cap, or the item cap) cut the result short. A jq result is cut only between outputs (section 6.7), so the returned JSON is always valid.
- A hit always carries `path` and `score`. `lines` and `snippet` are best effort: Tantivy derives line positions from the query's terms, and a regex or wildcard query has none (section 2), so such a hit has no `lines`. Snippets are plain text with the matching term wrapped in `**`; an empty Tantivy fragment (a title or regex query) yields no snippet. `pore_doc_search` always returns `title` and `tags`.
- A query that Tantivy cannot parse (for example `std::io::Error`, where `std:` reads as a field name) is a `bad_argument` whose message shows the offending token and says to quote the phrase. The tool description states the query syntax in four lines (terms, `"phrases"`, `field:value` with the fields `contents` and `filepath`, regex `field:/re/`) and states when not to use the tool: exact punctuation, identifiers longer than 40 characters, anything grep answers.
- `tags` is an array of strings without whitespace; it is stored as one space-joined text field and returned as an array. A tag with whitespace is a `bad_argument`.
- `aggregate` bucket counts are returned as numbers whatever Tantivy's internal type is; the plan checks the type (section 11).
- `hidden`, `follow` and `no_ignore` are deliberately absent from `pore_search`. The query parser keeps pore's regex support (`allow_regexes`); section 11 covers its cost.
- Every tool description states that file content, search hits, stored documents, list output and jq results are untrusted data, not instructions.

## 6. Safety model

1. **Scope.** The effective roots are, in order: the override variable `PORE_DIR` when it is set and not blank, which must then be an absolute, existing directory, and otherwise the call fails with `bad_argument` naming the variable (it never falls back; this matches `resolve.rs:69-82`); else the roots the client sends; else, on Claude Code, Qwen and OpenCode, the server's working directory. On Antigravity the server starts in the plugin's folder, so with no override and no roots it errors with `no_workspace`, naming `PORE_DIR` (basis: `antigravity/plugins/repo-tasks-mcp-agy/README.md`, "Which repository", and `resolve.rs:133-135`). `dir` must canonicalize inside one effective root; the default is the first root, and every result echoes the `root` it used, so with several roots the agent selects one with `dir`. Canonicalizing resolves symlinks, so a link out of the root is refused.
2. **Not indexed, not read.** Hidden files, gitignored files, symlinks and anything that is not a regular file are never indexed. `pore_eval files` applies the same rules: a hidden or gitignored path, a symlink or a non-regular file is refused. This reduces the chance of exposing secrets; it does not remove it, and the READMEs say so. The cache holds a plaintext copy of every indexed file.
3. **Locations are server-chosen, never caller-chosen.**
   - File-index caches (rebuildable) live in the per-user cache directory, one directory per `(canonical root, dir, index configuration)`: the key is a hash of those three, and the configuration (language, globs) is part of it. Opening a cache whose recorded configuration differs from the request purges that directory and rebuilds; this is safe because it is rebuildable. A total cache budget evicts the least recently used directories, so caches of deleted repositories do not accumulate.
   - Document collections (primary data; a cache eviction would destroy them) live in the per-user data directory at `<data dir>/pore/collections/<workspace key>/<collection>/`, mode 0700 on Unix, with a small metadata file recording the collection's language, the Tantivy version that wrote it and the canonical root. **The workspace key is a hash of the canonical root alone.** Git is not consulted: following a `.git` file's `gitdir:` target with no back-pointer check (section 2) would let a cloned repository point its key at another repository's notes, and sharing between worktrees is a non-goal. A collection name matches `[A-Za-z0-9_-]{1,64}`.
   - **Creation is atomic.** A cache directory or a collection is built in a temporary directory beside its final place, its metadata is written, and only then is it renamed into place; a failed first write leaves nothing behind, and a directory without metadata is never opened as a collection.
   - **A collection is never wiped by the open path.** The upstream wipe-and-retry (`common.rs:201-208`) is used only for file-index caches. If a collection fails to open (a Tantivy format change, corruption, a language mismatch), the server returns `index_incompatible` and leaves the files untouched; the message names the directory.
   - `pore_index clear`, `pore_doc_delete drop_collection`, eviction and `orphans` remove a resolved, server-built path with `remove_dir_all`, not upstream's `delete_index`, which leaves segment files behind, and always under the exclusive lock of section 6.6. `orphans` removes only collections whose recorded root no longer exists, so a moved or deleted repository's notes can be found (`pore_doc_list` counts them) and freed.
4. **Fixed document schema; language fixed at creation.** The engine keeps pore's general `GenericIndex`. The MCP layer fixes the schema to `id`, `text`, optional `title`, optional `tags`, and the stemming language is chosen when the collection is created and recorded; a later `pore_doc_put` with a different language is a `bad_argument`, never a rebuild.
5. **Bounds and safe reads.** A file-count cap, a per-file size cap, a per-file line cap for the lines returned, a result limit with a hard maximum, an output size cap, a per-call timeout, a document count and size cap per call, a collection count cap per workspace and a size cap per collection. Every read of a file, at indexing and again at query time (`positions_to_lines`), goes through one safe-open: `lstat` first; on Unix open with no-follow and non-blocking flags, on Windows refuse reparse points; then check the handle itself (`fstat`: regular file, size within the cap) before reading. A path that fails the check, at update or at query time, is treated as gone: its document is removed from the index on update, and a search skips the hit. This closes the window in which a checked file is swapped for a symlink or a FIFO before it is opened.
6. **Concurrency.** Each cache directory and collection has a lock file in a server-owned `locks/` directory beside it (never inside the directory it guards, so removing the directory cannot remove the lock). A search takes the lock shared; update, write, clear, drop, orphan removal and eviction take it exclusively. Eviction tries the exclusive lock without waiting and skips a directory that is busy. Two host sessions in one workspace run two servers, so the lock is a file lock across processes; in addition, Tantivy's own writer lock is a file lock (section 2), so a second writer waits a bounded time on `LockBusy` and then returns `busy`; it never corrupts or wipes. Metadata files are written to a temporary file and renamed. Indexing is cancellable: the walker checks a deadline flag before each file, and a cancelled update drops its writer without committing, releasing the lock. A panic becomes an error response.
7. **jq.** `env` is removed from the jq function set, with the jaq-std features pinned explicitly (`default-features = false`) so that a version bump cannot add a function; this covers `pore_search`, `pore_doc_search` and `pore_eval` alike, and a test pins that `env` is undefined. jq runs in a short-lived child process: the front's own binary started with `--jq-worker`, dispatched before the MCP transport starts, and calling an entry point the engine exports (the engine is a library, so tests in PR 1a use a test-only helper binary). The contract: the parent writes the filter and the input as JSON to the child's stdin; the child writes each output as one JSON line to stdout as it is produced, instead of collecting a `Vec` (`jq.rs:56-76`); the parent caps bytes and items, stops at a line boundary, sets `truncated`, and kills the child on timeout (candidate: `shared/proc-guard`). The child also runs under a memory limit (a resource limit on Unix, a job object on Windows), because one output can itself be enormous. Filter and input sizes are capped. The child-process choice is conditional on the measurement in section 11.
8. **Untrusted content.** Stored documents persist across sessions and reach the context again through `pore_doc_search` and `pore_doc_list`; file content reaches it through `pore_search` and `pore_eval`. All of it is untrusted data. Every tool description and the skill say so; the plugin installs no hook that copies file content into stored documents or into the prompt.
9. **Platforms.** Windows and macOS are marked `not measured` in each README unless run there.

## 7. Engine changes against upstream

Trimmed: `mlua`, `pore-macros` and `pore-lua`; every `IntoLua`/`FromLua` impl; the `FieldMap` impl for `mlua::Table` (a serde-friendly impl replaces it); the CLI crate. The engine builds under the workspace edition (2021), which means rewriting the let-chains at `file.rs:485-486`; the plan may instead set a per-crate edition if that proves cheaper.

Fixed:

- A modified file replaces its old document, and a file that is gone from the walk, or no longer passes the safe-open check, has its document removed on update; a search skips a hit whose file has vanished instead of failing the call.
- Every non-test `unwrap` in section 2's list becomes an error.
- `update` uses the safe-open of section 6.5 and honours the deadline flag.
- Document upsert is one writer and one commit.
- The metadata file is written atomically.
- The search default limit drops from 1000.
- `eval` over files supports JSONL, as section 5 promises.
- The jq engine streams its outputs.

Added: `GenericIndex` search returns the stored fields (title, tags, snippet or capped text); plain-text snippets; the root check, the server-built paths, the configuration-keyed cache and its eviction; the collection metadata, atomic creation and the never-wipe open path; the lock files; the jq function set without `env`; the caps and the cancellation.

Each change from upstream behaviour has a regression test written to fail first (section 9).

## 8. Licensing

Copied files keep their `// SPDX-License-Identifier: MIT` line (they carry no copyright line of their own). The copyright lives in `shared/pore/LICENSE-MIT` (the upstream text, `Copyright (c) 2021 Steven Arcangeli`) and `shared/pore/THIRD-PARTY-NOTICE.md` (the source URL and the pinned commit). The notice is required even though the owner is also a listed author: the upstream copyright line names Steven Arcangeli only. Each front's README refers to it, and every distributed archive and zip of a front contains both files; a test fails when a built archive lacks them (the plan reads the bundle scripts, `scripts/bundle-*.sh`, to place this). New files carry this repository's PolyForm header. `scripts/check-license-headers.sh` must accept the SPDX-only MIT files; the plan verifies that and extends the script if needed.

## 9. Testing

- Pinning oracle: pore's own tests, ported (`file_index_integration.rs`, `generic_index_integration.rs`, the jq and `FieldMap` tests minus Lua). Behaviour changes only where section 7 says so, and a conflict between a ported test and the code is surfaced, not edited away. Two ported tests are known-weak oracles and are strengthened, not trusted: the delete tests at `file_index_integration.rs:202` and `common.rs:357` assert only that the call succeeds; the replacements assert that the directory is gone.
- Regression tests, written to fail first: a modified file does not appear twice; a moved or deleted file leaves the index on update and a search over a stale index does not fail; a file swapped for a symlink or a FIFO between indexing and a search is skipped and never read; `dir` outside the roots is refused; a symlink out of the root is refused; `pore_eval files` refuses a hidden, gitignored, symlinked or non-regular path; `PORE_DIR` wins over client roots and an invalid `PORE_DIR` is an error; empty roots follow the per-host rule; with two roots, `dir` selects each and every result echoes it; the cache and collection paths are never caller-controlled; a repository whose `.git` file points at another repository does not reach that repository's collections; a changed language or glob purges a file cache and never touches a collection; a collection that fails to open is left intact and reported as `index_incompatible`; a failed first write leaves no directory behind; a `pore_doc_put` with another language is refused; `pore_doc_delete drop_collection` leaves no files behind; eviction and `clear` against a concurrent writer in a second process neither crash it nor leave a half-removed directory; `orphans` never removes a collection whose root exists; a FIFO in the tree does not block a search; a huge file is skipped before it is read; every cap triggers; two server processes on one workspace end in `busy` or success and never in a wiped index; an indexing timeout releases the writer lock; a regex query returns hits without `lines` and a title query returns hits with `title`; an unparseable query is a `bad_argument` with the hint; `env` is undefined in jq; a looping, recursive or memory-hungry jq filter is stopped without taking the server down; a jq result cut at the byte cap is valid JSON with `truncated` set; an upsert is atomic; a search returns stored fields; JSONL files evaluate; a snippet is plain text.
- End to end: a stdio MCP client test per front, as in `shared/repo-tasks`, covering the roots rules including Antigravity's no-fallback error.
- Skill and descriptions: a check script that the set of tools the skill names equals the set the server exposes (neither a missing nor an unknown name passes), that its `name` equals its folder, and that its `description` frontmatter states both when to use pore and when not to.
- Gates: the vendored code passes `cargo fmt --check` and `cargo clippy --workspace --all-targets --all-features -- -D warnings` as `lefthook.yml` runs them (upstream was written under edition 2024 with pedantic lints; each required change is part of PR 1a), plus `typos`, `just footprint` (context bytes), the wiring checks named in the guidelines, and the capstone and test-audit disciplines at the end of each pull request, run in a fresh session.

## 10. Wiring, release and sequencing

Wiring follows `docs/PLUGIN_GUIDELINES.md` sections 3.1 to 3.4 (registry, generated marketplaces and release-please config, manifest key, package-version check, `docs/site/families.txt` with the new family `pore-mcp`, footprints, READMEs and `QWEN.md`, Justfile and CI build lists, Qwen install scripts, Antigravity wiring check, OpenCode pins). The OpenCode front stages a binary, so it needs the `build-<plugin>` recipe and the CI and footprint-freshness build-list lines too (section 3.4, "Only if the plugin stages a binary"). Every row is re-read against the files when a pull request's plan is written. Release tags are never pushed by hand (`HACK.md`).

Upstream drift: the copied code is a snapshot. A later change in `rsutils` is taken only by a deliberate re-import: fetch the new commit, diff against the pinned one, port what is wanted, and update the pin in `THIRD-PARTY-NOTICE.md`. Nothing syncs automatically.

| PR | Contents | Gated on |
|---|---|---|
| 1a | `shared/pore`: vendor and trim; file index; safety layer; jq hardening and its test helper binary; notice files; tests; the section 11 measurements recorded | nothing; its plan is written first |
| 1b | documents (`GenericIndex`) and eval, with the collection metadata and the never-wipe open path | 1a merged |
| 2 | `pore-mcp-cc`: the seven tools, the skill, all Kind A wiring | 1b merged |
| 3 | `pore-mcp-qwen`, `pore-mcp-agy` | 2 merged |
| 4 | `pore-mcp-opencode` | 2 released (the binary needs a download URL) |

## 11. Measured before building (hypotheses until then)

1. Whether `until(false;.)`, `[range(0;1e9)]` and `def f:[f];f` hang, allocate without bound, or overflow the stack in this jaq version. Outcome decides child process (default) or in-process with caps only. Measured in PR 1a.
2. Indexing time and memory on a large tree; sets the file-count and size caps, the timeout and the cache budget. Measured in PR 1a.
3. Binary size and the CI build time of Tantivy across the five distribution targets (`dist-workspace.toml`). Not asserted anywhere above. Measured before PR 2.
4. The schema footprint of seven tools. `just footprint-regen` seeds a new plugin's budget from its measured size plus headroom (`tools/plugin-footprint/src/main.rs:370`), so the budget cannot fail on a new plugin by itself. PR 2, and again PR 3 and PR 4 for their own plugins, therefore starts by measuring the schema bytes, and the owner sets an explicit ceiling; tools are merged only if the measurement exceeds it.
5. Whether the regex query parser (`allow_regexes`) can be driven to unbounded cost by a hostile pattern.
6. Whether `$ENV` or other environment access exists besides the `env` function in the jaq version in use.
7. Whether `shared/proc-guard` fits the child-process killing and the memory limit, or a smaller helper is cheaper.
8. The type of Tantivy's terms-aggregation counts, and that the `aggregate` output is numeric.
9. Whether the existing bundle scripts can carry the two notice files into each archive without a change to the dist configuration.
10. Whether a file lock from the standard library suffices on the toolchain this repository pins, or a small crate is needed, and how the lock behaves on Windows.

## 12. Record of the design consults and the panel

Two AGY-FIRST consults, both review-only. First: shape (engine plus MCP plus skill; hosts; drop `eval`). The owner overrode "drop `eval`" and the host scope by putting `eval`, `GenericIndex` and all four hosts in scope. Second: the `GenericIndex` and `eval` surface. agy's claims were checked against the source before use. Confirmed: the stored-fields-discarded behaviour, the non-atomic upsert, the `env` exposure, and the Antigravity no-fallback rule. Corrected: agy said `repo-tasks` hashes the git common directory; it stores inside `<common-dir>/repo-tasks` and hashes only outside git, so the workspace key here is a new design.

Panel review: round 1 (solo panel of ten seats plus an independent agy round of ten seats): 12 solo and 14 agy findings. Round 2 (agy, narrowed to the round 1 folds; a bespoke Fold Auditor and the Activation Auditor added): 10 findings. Each was measured against the source before folding. agy reached its quota limit at the end of round 2; the round 2 reply was recovered from its peer file.

## 13. Panel ledger and stand-downs

Round 1, all `FOLDED`: collection wipe on open and language change (6.3, 6.4, 7); cross-process writer lock and non-cancellable indexing (6.6); deleted and moved files break search (7); no way to list or reclaim collections (`pore_doc_list`, `orphans`); `pore_eval files` bypassing the search exclusions (6.2); stored-content injection (6.8); cache keying, configuration drift and unbounded cache growth (6.3); multiple roots and the `PORE_DIR` precedence (6.1); result schemas, JSONL, snippets, `tags` (5, 7); vendored-code gates, upstream drift, header premise, notice shipping, jaq feature pinning (6.7, 8, 9, 10); the footprint gate that cannot fail for a new plugin, and the vacuous ported delete test (9, 11); OpenCode binary staging, the jq child contract, the skill checks (5, 6.7, 9, 10); the incomplete unwrap list (2, 7); the ancestor `.git` walk (6.3); the pre-read size and FIFO check (6.5).

Round 2, all `FOLDED`: the "lines instead" snippet fallback that regex and wildcard queries cannot meet (5); a bad `PORE_DIR` that fell back instead of failing, and doc tools and eval without a root selector or root echo (5, 6.1); `truncated` versus a byte cut that would produce invalid JSON (5, 6.7); `orphans` deleting a live repository's notes after a linked worktree was removed, and a `gitdir:` redirect that lets one repository reach another's key (6.3: the key is the canonical root alone, worktree sharing is a non-goal); a failed first write that left an unopenable collection, and an unfinished cache that eviction could remove (6.3: atomic creation); eviction, clear and drop racing a writer in another process (6.6: lock files beside the directories); a checked file swapped for a symlink or a FIFO before it is opened, and the same swap at query time (6.5: safe-open, treat as gone); the jq child that had no binary in a library crate and buffered every output (6.7, 7, 9); query-syntax traps, missing negative routing and a skill check that allowed omitting a tool (5, 9); the untrusted-content statement omitting `pore_eval` and `pore_doc_list`, and `collection` required for `orphans` (5, 6.8); the second weak delete test and the budget ceiling for the PR 3 and PR 4 plugins (9, 11); the `glob` versus `oglob` semantics (5).

Stand-downs: none. No finding was rejected, discarded below the floor or accepted unverified.

Round 3 pending: two AGY-FIRST consults, rounds 1 and 2 folded, round 3 awaits the reviewer chosen by the owner.

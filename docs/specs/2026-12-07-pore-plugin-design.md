# pore plugin: spec

Status: DRAFT 2026-12-07, round 1 of the adversarial panel folded (section 13), awaiting owner review. The owner decided: copy the code into this repository and work like the other plugins (no dependency on the external repository); all four hosts (Claude Code, Qwen, Antigravity, OpenCode); `GenericIndex` and `eval` in scope; jq contained in a child process, subject to the measurement in section 11. Author: Claude, with two agy design consults and a panel review (section 12).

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
| A file that was moved or deleted stays in the index, and search then fails: `positions_to_lines` runs `File::open(filepath)?` | `libs/pore-core/src/location.rs:118` |
| `update` reads each file whole before any size or type check, so a FIFO blocks the walker and a huge file is read into memory | `file.rs:485` |
| `update` holds a 50 MB writer through a parallel walk and writes the metadata file non-atomically | `file.rs:477-523`, `:519` |
| Non-test `unwrap`s reachable by a server | `file.rs:394`, `:413`, `:488`, `:490`, `:653`; `generic.rs:158`, `:225`, `:290`, `:292` |
| `GenericIndex::search` loads each document but returns only `{id, score}`; default limit 1000 | `generic.rs:67`, `:287-294` |
| `update_documents` is delete-commit then add-commit (not atomic) | `generic.rs:198-240` |
| `delete_index` ends with `fs::remove_dir(...).ok()`, which cannot remove a non-empty directory; the upstream test asserts only that the call returns `Ok(true)` | `common.rs:236-238`; `libs/pore-core/tests/file_index_integration.rs:200-209` |
| Snippets are produced with `to_html()` (`<b>` markup) and are empty when the fragment is empty | `file.rs:663-664` |
| `eval` on files parses each file as ONE JSON document; only the stdin path is line-by-line | `apps/pore/src/main.rs` `run_eval` |
| Lua is tied into the core, not only `pore-lua`: `IntoLua`/`FromLua` impls and a `FieldMap` impl for `mlua::Table` | `file.rs:228`, `generic.rs:107`, `field_map.rs:34`, `libs/pore-macros/src/lib.rs:117-137` |
| `pore-lua` is a Lua module; the `pore` binary does not use it | `libs/pore-lua/src/lib.rs` header; no use in `apps/pore/src` |
| The jq engine exposes jaq-std with default features (`jaq-std = "3.0.1"`, caret), which include `env` returning every environment variable of the process | `Cargo.toml:27`, `libs/pore-core/src/jq.rs:35`, jaq-std 3.0.4 `src/lib.rs:580-590` |
| `JqEngine::run` iterates the filter with no fuel or cancellation and returns a `Vec` of outputs | `jq.rs:56-76` |
| Tantivy's index writer takes a file lock; a second writer fails with `LockBusy` | tantivy 0.26.2 `src/indexer/index_writer.rs:979` |
| Glob patterns are part of the index configuration, applied when walking | `file.rs:31`, `:105` |
| Copied `.rs` files carry only `// SPDX-License-Identifier: MIT`; the copyright line is in `LICENSE` (`Copyright (c) 2021 Steven Arcangeli`); authors on all three crates: Steven Arcangeli and Costas Kirgoussios | `libs/pore-core/src/file.rs:1`, `apps/pore/LICENSE`, `Cargo.toml` of each crate |

Sizes, measured on the archived 0.3.0 tree and so indicative only: `pore-core` about 2.2k lines, `pore-lua` 468, `pore-macros` 163, the binary about 1.2k.

## 3. Goals and non-goals

Goals:

1. An MCP server on all four hosts, with the engine shared in `shared/pore/`.
2. Ranked file search that an agent cannot turn into a way to read or index files outside its workspace, or files the search itself would refuse.
3. A document index and a jq evaluator, with bounds that keep one bad call from taking the server down or destroying stored data.
4. A skill that says when to use pore and when not to (exact punctuation, identifiers longer than 40 characters, and anything grep answers).

Non-goals: the Lua module and any Lua dependency; the `pore` command-line binary, its output rendering and colour, `--files` and `--indexes` listings, and the config-file named indexes; installing or invoking a standalone `pore`; a configurable document schema; indexing hidden, gitignored or symlinked files.

## 4. Architecture

Follows `docs/PLUGIN_GUIDELINES.md` section 1: logic in an engine, a thin front per host.

| Piece | Folder | Kind |
|---|---|---|
| Engine | `shared/pore/` (library crate; joins the workspace by the `shared/*` glob) | n/a |
| Claude Code front | `claude-code/plugins/pore-mcp-cc/` | A |
| Qwen front | `qwen/plugins/pore-mcp-qwen/` | A |
| Antigravity front | `antigravity/plugins/pore-mcp-agy/` | A |
| OpenCode front | `opencode/plugins/pore-mcp-opencode/` | C; stages the Claude Code binary through `CC_VERSION` |

The family is `pore-mcp`. Each front carries `skills/pore/SKILL.md`. Each Rust front is an rmcp stdio server in the style of `claude-code/plugins/repo-tasks-mcp-cc/src/bin/mcp.rs`.

## 5. Tool surface

Seven tools. Every tool returns a JSON object. A failure is an MCP error result whose text starts with a stable code (`outside_roots`, `no_workspace`, `busy`, `too_large`, `timeout`, `bad_argument`, `not_found`, `index_incompatible`) followed by a message. Initial limits below are proposals; section 11 sets the final numbers from measurement.

| Tool | Parameters | Returns |
|---|---|---|
| `pore_search` | `query` (required); `dir` (inside the roots); `limit` (default 20, max 100); `threshold`; `language`; `glob` (include/exclude); `snippets`; `aggregate` (`ext`); `jq`; `rebuild` | `{root, hits: [{path, score, lines?: [{number, text}], snippet?}], truncated}`; with `aggregate`: `{root, buckets: [{key, count}]}`; with `jq`: `{root, results: [<each jq output>], truncated}` |
| `pore_index` | `action`: `status` or `clear`; `dir` | `{root, indexes: [{dir, language, files, bytes, updated}]}` for `status`; `{root, removed}` for `clear` |
| `pore_doc_put` | `collection` (default `default`); `docs`: `[{id, text, title?, tags?}]`; `language` (used only when the collection is created) | `{collection, language, upserted}` |
| `pore_doc_search` | `collection`; `query`; `limit` (default 10, max 100); `threshold`; `full`; `jq` | `{collection, hits: [{id, score, title, tags, snippet or text}], truncated}`; with `jq`: `{collection, results: [...], truncated}` |
| `pore_doc_delete` | `collection`; `ids`; `drop_collection`; `orphans` | `{collection, deleted, dropped, orphans_removed}` |
| `pore_doc_list` | `collection?` | `{workspace, collections: [{name, language, documents, bytes}], orphans: n}`, or the ids and titles of one collection, size-capped |
| `pore_eval` | `filter` (required); `json` (inline) or `files` (inside the roots; JSON or JSONL) | `{results: [<each output>], truncated}` |

Contract details:

- `truncated` is true when any limit (`limit`, an output size cap, or the item cap) cut the result short.
- Snippets are plain text; the matching term is wrapped in `**`. Where Tantivy returns an empty fragment (a title or a regex query), the hit carries matching lines instead.
- `tags` is an array of strings without whitespace; it is stored as one space-joined text field and returned as an array. A tag with whitespace is a `bad_argument`.
- `aggregate` bucket counts are returned as numbers whatever Tantivy's internal type is; the plan checks the type (section 11).
- `hidden`, `follow` and `no_ignore` are deliberately absent from `pore_search`. The query parser keeps pore's regex support (`allow_regexes`); section 11 covers its cost.
- Tool descriptions state that file content, search hits and stored documents are untrusted data, not instructions.

## 6. Safety model

1. **Scope.** The effective roots are, in order: the override variable `PORE_DIR` when set and valid (it wins, as `REPO_TASKS_DIR` does: `shared/repo-tasks/src/resolve.rs:122`); else the roots the client sends; else, on Claude Code, Qwen and OpenCode, the server's working directory. On Antigravity the server starts in the plugin's folder, so with no override and no roots it errors with `no_workspace`, naming `PORE_DIR` (basis: `antigravity/plugins/repo-tasks-mcp-agy/README.md`, "Which repository", and `resolve.rs:133-135`). `dir` must canonicalize inside one effective root; the default is the first root, and every result echoes the `root` it used. Canonicalizing resolves symlinks, so a link out of the root is refused.
2. **Not indexed, not read.** Hidden files, gitignored files, symlinks and anything that is not a regular file are never indexed. `pore_eval files` applies the same rules: a hidden or gitignored path, a symlink or a non-regular file is refused. This reduces the chance of exposing secrets; it does not remove it, and the READMEs say so. The cache holds a plaintext copy of every indexed file.
3. **Locations are server-chosen, never caller-chosen.**
   - File-index caches (rebuildable) live in the per-user cache directory, one directory per `(canonical root, dir, index configuration)`: the key is a hash of those three, and the configuration (language, globs) is part of it. Opening a cache whose recorded configuration differs from the request purges that directory and rebuilds; this is safe because it is rebuildable. A total cache budget evicts the least recently used directories, so caches of deleted repositories do not accumulate.
   - Document collections (primary data; a cache eviction would destroy them) live in the per-user data directory at `<data dir>/pore/collections/<workspace key>/<collection>/`, mode 0700 on Unix, with a small metadata file recording the collection's language, the Tantivy version that wrote it and the root it was created for. The workspace key is a hash of the git common directory when the canonical root itself holds a `.git` entry, else of the canonical root; ancestors are never searched, so a project inside a larger repository (or under a home directory that is itself a repository) does not share a key with its neighbours. A collection name matches `[A-Za-z0-9_-]{1,64}`.
   - **A collection is never wiped by the open path.** The upstream wipe-and-retry (`common.rs:201-208`) is used only for file-index caches. If a collection fails to open (a Tantivy format change, corruption, a language mismatch), the server returns `index_incompatible` and leaves the files untouched; the message names the directory.
   - `pore_index clear`, `pore_doc_delete drop_collection` and `orphans` remove a resolved, server-built path with `remove_dir_all`, not upstream's `delete_index`, which leaves segment files behind. `orphans` removes only collections whose recorded root no longer exists, so a moved or deleted repository's notes can be found (`pore_doc_list` counts them) and freed.
4. **Fixed document schema; language fixed at creation.** The engine keeps pore's general `GenericIndex`. The MCP layer fixes the schema to `id`, `text`, optional `title`, optional `tags`, and the stemming language is chosen when the collection is created and recorded; a later `pore_doc_put` with a different language is a `bad_argument`, never a rebuild.
5. **Bounds.** A file-count cap, a per-file size cap checked on the file's metadata before it is read, a per-file line cap for the lines returned, a result limit with a hard maximum, an output size cap, a per-call timeout, a document count and size cap per call, a collection count cap per workspace and a size cap per collection. Non-regular files (FIFOs, devices) are skipped before any read.
6. **Concurrency.** Calls on the same cache directory or collection are serialized in-process by a lock. Two host sessions in one workspace run two servers, and Tantivy's writer lock is a file lock (section 2), so a second writer waits a bounded time on `LockBusy` and then returns `busy`; it never corrupts or wipes. Metadata files are written to a temporary file and renamed. Indexing is cancellable: the walker checks a deadline flag before each file, and a cancelled update drops its writer without committing, releasing the lock. A panic becomes an error response.
7. **jq.** `env` is removed from the jq function set, with the jaq-std features pinned explicitly (`default-features = false`) so that a version bump cannot add a function; this covers `pore_search`, `pore_doc_search` and `pore_eval` alike, and a test pins that `env` is undefined. jq runs in a short-lived child process of the same binary (stdin: the filter and the input as JSON; stdout: the outputs as JSON; the parent enforces size caps and kills the child on timeout; candidate: `shared/proc-guard`), because a thread cannot be killed on timeout and a stack overflow would abort the server. Filter, input and output sizes and the output item count are capped. The child-process choice is conditional on the measurement in section 11.
8. **Untrusted content.** Stored documents persist across sessions and reach the context again through `pore_doc_search`, and file content reaches it through `pore_search`. Both are untrusted data. Tool descriptions and the skill say so; the plugin installs no hook that copies file content into stored documents or into the prompt.
9. **Platforms.** Windows and macOS are marked `not measured` in each README unless run there.

## 7. Engine changes against upstream

Trimmed: `mlua`, `pore-macros` and `pore-lua`; every `IntoLua`/`FromLua` impl; the `FieldMap` impl for `mlua::Table` (a serde-friendly impl replaces it); the CLI crate. The engine builds under the workspace edition (2021), which means rewriting the let-chains at `file.rs:485-486`; the plan may instead set a per-crate edition if that proves cheaper.

Fixed:

- A modified file replaces its old document, and a file that is gone from the walk has its document removed on update; a search skips a hit whose file has vanished instead of failing the call.
- Every non-test `unwrap` in section 2's list becomes an error.
- `update` checks `is_file` and the size before reading, and honours the deadline flag.
- Document upsert is one writer and one commit.
- The metadata file is written atomically.
- The search default limit drops from 1000.
- `eval` over files supports JSONL, as section 5 promises.

Added: `GenericIndex` search returns the stored fields (title, tags, snippet or capped text); plain-text snippets; the root check, the server-built paths, the configuration-keyed cache and its eviction; the collection metadata and the never-wipe open path; the jq function set without `env`; the caps, the lock and the cancellation.

Each change from upstream behaviour has a regression test written to fail first (section 9).

## 8. Licensing

Copied files keep their `// SPDX-License-Identifier: MIT` line (they carry no copyright line of their own). The copyright lives in `shared/pore/LICENSE-MIT` (the upstream text, `Copyright (c) 2021 Steven Arcangeli`) and `shared/pore/THIRD-PARTY-NOTICE.md` (the source URL and the pinned commit). The notice is required even though the owner is also a listed author: the upstream copyright line names Steven Arcangeli only. Each front's README refers to it, and every distributed archive and zip of a front contains both files; a test fails when a built archive lacks them (the plan reads the bundle scripts, `scripts/bundle-*.sh`, to place this). New files carry this repository's PolyForm header. `scripts/check-license-headers.sh` must accept the SPDX-only MIT files; the plan verifies that and extends the script if needed.

## 9. Testing

- Pinning oracle: pore's own tests, ported (`file_index_integration.rs`, `generic_index_integration.rs`, the jq and `FieldMap` tests minus Lua). Behaviour changes only where section 7 says so, and a conflict between a ported test and the code is surfaced, not edited away. One ported test is a known-weak oracle and is strengthened, not trusted: `delete_index_removes_files` asserts only that the call returns `Ok(true)`; the replacement asserts that the directory is gone.
- Regression tests, written to fail first: a modified file does not appear twice; a moved or deleted file leaves the index on update and a search over a stale index does not fail; `dir` outside the roots is refused; a symlink out of the root is refused; `pore_eval files` refuses a hidden, gitignored, symlinked or non-regular path; `PORE_DIR` wins over client roots; empty roots follow the per-host rule; the cache and collection paths are never caller-controlled; a changed language or glob purges a file cache and never touches a collection; a collection that fails to open is left intact and reported as `index_incompatible`; a `pore_doc_put` with another language is refused; `pore_doc_delete drop_collection` leaves no files behind; a FIFO in the tree does not block a search; a huge file is skipped before it is read; every cap triggers; two server processes on one workspace end in `busy` or success and never in a wiped index; an indexing timeout releases the writer lock; `env` is undefined in jq; a looping or recursive jq filter is stopped without taking the server down; an upsert is atomic; a search returns stored fields; JSONL files evaluate; a snippet is plain text.
- End to end: a stdio MCP client test per front, as in `shared/repo-tasks`, covering the roots rules including Antigravity's no-fallback error.
- Skill: a check script that the skill names only tools the server exposes, and that its `name` equals its folder.
- Gates: the vendored code passes `cargo fmt --check` and `cargo clippy --workspace --all-targets --all-features -- -D warnings` as `lefthook.yml` runs them (upstream was written under edition 2024 with pedantic lints; each required change is part of PR 1a), plus `typos`, `just footprint` (context bytes), the wiring checks named in the guidelines, and the capstone and test-audit disciplines at the end of each pull request, run in a fresh session.

## 10. Wiring, release and sequencing

Wiring follows `docs/PLUGIN_GUIDELINES.md` sections 3.1 to 3.4 (registry, generated marketplaces and release-please config, manifest key, package-version check, `docs/site/families.txt` with the new family `pore-mcp`, footprints, READMEs and `QWEN.md`, Justfile and CI build lists, Qwen install scripts, Antigravity wiring check, OpenCode pins). The OpenCode front stages a binary, so it needs the `build-<plugin>` recipe and the CI and footprint-freshness build-list lines too (section 3.4, "Only if the plugin stages a binary"). Every row is re-read against the files when a pull request's plan is written. Release tags are never pushed by hand (`HACK.md`).

Upstream drift: the copied code is a snapshot. A later change in `rsutils` is taken only by a deliberate re-import: fetch the new commit, diff against the pinned one, port what is wanted, and update the pin in `THIRD-PARTY-NOTICE.md`. Nothing syncs automatically.

| PR | Contents | Gated on |
|---|---|---|
| 1a | `shared/pore`: vendor and trim; file index; safety layer; jq hardening; notice files; tests; the section 11 measurements recorded | nothing; its plan is written first |
| 1b | documents (`GenericIndex`) and eval, with the collection metadata and the never-wipe open path | 1a merged |
| 2 | `pore-mcp-cc`: the seven tools, the skill, all Kind A wiring | 1b merged |
| 3 | `pore-mcp-qwen`, `pore-mcp-agy` | 2 merged |
| 4 | `pore-mcp-opencode` | 2 released (the binary needs a download URL) |

## 11. Measured before building (hypotheses until then)

1. Whether `until(false;.)`, `[range(0;1e9)]` and `def f:[f];f` hang, allocate without bound, or overflow the stack in this jaq version. Outcome decides child process (default) or in-process with caps only. Measured in PR 1a.
2. Indexing time and memory on a large tree; sets the file-count and size caps, the timeout and the cache budget. Measured in PR 1a.
3. Binary size and the CI build time of Tantivy across the five distribution targets (`dist-workspace.toml`). Not asserted anywhere above. Measured before PR 2.
4. The schema footprint of seven tools. `just footprint-regen` seeds a new plugin's budget from its measured size plus headroom (`tools/plugin-footprint/src/main.rs:370`), so the budget cannot fail on a new plugin by itself. PR 2 therefore starts by measuring the schema bytes and the owner sets an explicit ceiling; tools are merged only if the measurement exceeds it.
5. Whether the regex query parser (`allow_regexes`) can be driven to unbounded cost by a hostile pattern.
6. Whether `$ENV` or other environment access exists besides the `env` function in the jaq version in use.
7. Whether `shared/proc-guard` fits the child-process killing, or a smaller helper is cheaper.
8. The type of Tantivy's terms-aggregation counts, and that the `aggregate` output is numeric.
9. Whether the existing bundle scripts can carry the two notice files into each archive without a change to the dist configuration.

## 12. Record of the design consults and the panel

Two AGY-FIRST consults, both review-only. First: shape (engine plus MCP plus skill; hosts; drop `eval`). The owner overrode "drop `eval`" and the host scope by putting `eval`, `GenericIndex` and all four hosts in scope. Second: the `GenericIndex` and `eval` surface. agy's claims were checked against the source before use. Confirmed: the stored-fields-discarded behaviour, the non-atomic upsert, the `env` exposure, and the Antigravity no-fallback rule. Corrected: agy said `repo-tasks` hashes the git common directory; it stores inside `<common-dir>/repo-tasks` and hashes only outside git, so the workspace key here is a new design.

Panel review, round 1 (solo panel of ten seats plus an independent agy round of ten seats): 12 solo and 14 agy findings, each measured against the source before folding; every one was folded (section 13).

## 13. Panel ledger and stand-downs

Round 1, all `FOLDED`: collection wipe on open and language change (6.3, 6.4, 7); cross-process writer lock and non-cancellable indexing (6.6); deleted and moved files break search (7); no way to list or reclaim collections (`pore_doc_list`, `orphans`); `pore_eval files` bypassing the search exclusions (6.2); stored-content injection (6.8); cache keying, configuration drift and unbounded cache growth (6.3); multiple roots and the `PORE_DIR` precedence (6.1); result schemas, JSONL, snippets, `tags` (5, 7); vendored-code gates, upstream drift, header premise, notice shipping, jaq feature pinning (6.7, 8, 9, 10); the footprint gate that cannot fail for a new plugin, and the vacuous ported delete test (9, 11); OpenCode binary staging, the jq child contract, the skill checks (5, 6.7, 9, 10); the incomplete unwrap list (2, 7); the ancestor `.git` walk (6.3); the pre-read size and FIFO check (6.5).

Stand-downs: none. No finding was rejected, discarded below the floor or accepted unverified.

Two AGY-FIRST consults, panel round 1 folded; round 2 narrows to the folds listed in this section.

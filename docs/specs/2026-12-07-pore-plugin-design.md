# pore plugin: spec

Status: DRAFT 2026-12-07, awaiting owner review. The owner decided: copy the code into this repository and work like the other plugins (no dependency on the external repository); all four hosts (Claude Code, Qwen, Antigravity, OpenCode); `GenericIndex` and `eval` in scope; jq contained in a child process, subject to the measurement in section 11. Author: Claude, with two agy consults (record in section 12).

This is a SPEC: intent, contracts and design forks. It carries no line-level implementation plan. A plan for each pull request is written only after the pull request it depends on is merged (section 10).

## 1. Intent

`pore` is the owner's command-line full-text search tool, built on Tantivy. Unlike grep or ripgrep it ranks results (BM25) over stemmed, lower-cased tokens, so it answers "find the files about X" rather than "find this exact string". This plugin gives an agent that capability without installing the CLI: an MCP server plus a skill that says when to prefer it over grep.

It also gives the agent two things the CLI offers a script author: a document index (`GenericIndex`, usable as searchable notes or memory) and a jq evaluator (`eval`).

## 2. Source and provenance

The code is copied, not depended on. Source: the default branch of `github.com/ckir/rsutils`, directory `apps/pore` plus `libs/pore-core` and `libs/pore-macros`, pinned at commit `a4b461b8a3cf0b3303bb3f3c788d54291c9a07b4`. The archived `github.com/ckir/pore` (HEAD `b14bfa5`, version 0.3.0) says in its README and last commit that development moved to `rsutils` (version 0.4.0, Rust edition 2024).

| Fact | Evidence (rsutils at the pinned commit) |
|---|---|
| Tokenizer: SimpleTokenizer, RemoveLongFilter(40), LowerCaser, Stemmer | `libs/pore-core/src/common.rs:167-170` |
| Text fields are stored (the cache holds a plaintext copy of what it indexes) | `libs/pore-core/src/common.rs:189` (`.set_stored()`) |
| A failed index open deletes every file in the index directory and retries | `libs/pore-core/src/common.rs:201-208` |
| The cache path is `$XDG_CACHE_HOME/pore/<absolute search dir, root stripped>` | `apps/pore/src/main.rs` `find_index_dir` |
| `FileIndex::update` has no `delete_term`; only `generic.rs` deletes by id | `grep delete_term libs/pore-core/src`: one hit, `generic.rs:201` |
| `.unwrap()` on paths a server can reach | `libs/pore-core/src/file.rs:394`, `:484-487` |
| `GenericIndex::search` loads each document but returns only `{id, score}`; default limit 1000 | `libs/pore-core/src/generic.rs:67`, `:287-294` |
| `update_documents` is delete-commit then add-commit (not atomic) and unwraps a missing id | `libs/pore-core/src/generic.rs:198-240` |
| Lua is tied into the core, not only `pore-lua`: `IntoLua`/`FromLua` impls and a `FieldMap` impl for `mlua::Table` | `file.rs:228`, `generic.rs:107`, `field_map.rs:34`, `libs/pore-macros/src/lib.rs:117-137` |
| `pore-lua` is a Lua module; the `pore` binary does not use it | `libs/pore-lua/src/lib.rs` header; no use in `apps/pore/src` |
| The jq engine exposes jaq-std with default features, which include `env` returning every environment variable of the process | `libs/pore-core/Cargo.toml:21-23`, `libs/pore-core/src/jq.rs:35`, jaq-std 3.0.4 `src/lib.rs:580-590` (`std` is a default feature) |
| `JqEngine::run` iterates the filter with no fuel or cancellation | `libs/pore-core/src/jq.rs:62-76` |
| Upstream licence: MIT, `Copyright (c) 2021 Steven Arcangeli`; authors on all three crates: Steven Arcangeli and Costas Kirgoussios | `apps/pore/LICENSE`, `Cargo.toml` of each crate |

Sizes, measured on the archived 0.3.0 tree and so indicative only: `pore-core` about 2.2k lines, `pore-lua` 468, `pore-macros` 163, the binary about 1.2k.

## 3. Goals and non-goals

Goals:

1. An MCP server on all four hosts, with the engine shared in `shared/pore/`.
2. Ranked file search that an agent cannot turn into a way to read or index files outside its workspace.
3. A document index and a jq evaluator, with bounds that keep one bad call from taking the server down.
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
| OpenCode front | `opencode/plugins/pore-mcp-opencode/` | C; reuses the Claude Code binary through `CC_VERSION` |

The family is `pore-mcp`. Each front carries `skills/pore/SKILL.md`. Each Rust front is an rmcp stdio server in the style of `claude-code/plugins/repo-tasks-mcp-cc/src/bin/mcp.rs`.

## 5. Tool surface

Six tools. All results are JSON. Initial limits below are proposals; section 11 sets the final numbers from measurement.

| Tool | Parameters | Returns |
|---|---|---|
| `pore_search` | `query` (required); `dir` (inside the roots); `limit` (default 20, max 100); `threshold`; `language`; `glob` (include/exclude); `snippets`; `aggregate` (by extension); `jq`; `rebuild` | ranked file hits with score and matching lines or snippets; or bucket counts; plus `truncated` |
| `pore_index` | `action`: `status` or `clear`; `dir` | the state of, or the removal of, the file-index cache of one resolved root |
| `pore_doc_put` | `collection` (default `default`); `docs`: `[{id, text, title?, tags?}]`; `language` | `{collection, upserted}` |
| `pore_doc_search` | `collection`; `query`; `limit` (default 10, max 100); `threshold`; `full`; `jq` | `{collection, hits: [{id, score, title, tags, snippet or text}], truncated}` |
| `pore_doc_delete` | `collection`; `ids`; `drop_collection` | `{collection, deleted, dropped}` |
| `pore_eval` | `filter` (required); `json` (inline) or `files` (inside the roots; JSON or JSONL) | the filter's outputs, size-capped |

`hidden`, `follow` and `no_ignore` are deliberately absent from `pore_search`. The query parser keeps pore's regex support (`allow_regexes`); the plan verifies its cost on hostile patterns (section 11).

## 6. Safety model

1. **Scope.** `dir` defaults to the workspace and must canonicalize inside the client's MCP roots. With no roots, Claude Code, Qwen and OpenCode fall back to the server's working directory; Antigravity does not: its server starts in the plugin's folder, so with no roots and no override it errors, naming an override variable (`PORE_DIR`). Basis: `antigravity/plugins/repo-tasks-mcp-agy/README.md` ("Which repository") and `shared/repo-tasks/src/resolve.rs:133-135`. Canonicalizing resolves symlinks, so a link out of the root is refused.
2. **Not indexed.** Hidden files, gitignored files and symlink targets are never indexed. This reduces the chance of indexing secrets; it does not remove it, and the READMEs say so. The cache holds a plaintext copy of every indexed file.
3. **Locations are server-chosen, never caller-chosen.**
   - File-index caches (rebuildable) live in the per-user cache directory, keyed by a hash of the canonical root, mode 0700 on Unix.
   - Document collections (primary data; a cache eviction would destroy them) live in the per-user data directory at `<data dir>/pore/collections/<workspace key>/<collection>/`, mode 0700 on Unix. The workspace key is a hash of the git common directory inside a repository, else of the canonical root. A collection name matches `[A-Za-z0-9_-]{1,64}`. Moving or renaming a repository strands its collections; this is documented, and `drop_collection` is the remedy.
   - The corrupt-index cleanup therefore only ever touches a directory the server owns. `pore_index clear` and `pore_doc_delete drop_collection` act only on a resolved, server-built path.
4. **Fixed document schema.** The engine keeps pore's general `GenericIndex`. The MCP layer fixes the schema to `id`, `text`, optional `title`, optional `tags`, so a caller cannot declare a schema that mismatches an existing index and trigger the wipe in section 2.
5. **Bounds.** A file-count cap, a per-file size cap, a result limit with a hard maximum, an output size cap, a per-call timeout, a document count and size cap per call, a collection count cap per workspace and a size cap per collection. Calls on the same root or collection are serialized by a lock (Tantivy allows one writer). Panics become error responses.
6. **jq.** `env` is removed from the jq function set, for `pore_search`, `pore_doc_search` and `pore_eval` alike; a test pins that `env` is undefined. jq runs in a short-lived child process of the same binary, killed on timeout (candidate: `shared/proc-guard`), because a thread cannot be killed on timeout and a stack overflow would abort the server. Filter, input and output sizes and the output item count are capped. The child-process choice is conditional on the measurement in section 11.
7. **Platforms.** Windows and macOS are marked `not measured` in each README unless run there.

## 7. Engine changes against upstream

Trimmed: `mlua`, `pore-macros` and `pore-lua`; every `IntoLua`/`FromLua` impl; the `FieldMap` impl for `mlua::Table` (a serde-friendly impl replaces it); the CLI crate. The engine builds under the workspace edition (2021), which means rewriting the let-chains at `file.rs:485-486`; the plan may instead set a per-crate edition if that proves cheaper.

Fixed: a modified file replaces its old document in the file index; the `unwrap`s listed in section 2 become errors; document upsert is one writer and one commit; the search default limit drops from 1000.

Added: `GenericIndex` search returns the stored fields (title, tags, snippet or capped text); a root check and a server-built cache path; the jq function set without `env`; the caps and the per-root lock.

Each change from upstream behaviour has a regression test written to fail first (section 9).

## 8. Licensing

Copied files keep their MIT header with Steven Arcangeli's copyright. `shared/pore/THIRD-PARTY-NOTICE.md` carries the MIT text, the source URL and the pinned commit; each front's README refers to it. New files carry this repository's PolyForm header. `scripts/check-license-headers.sh` must accept the MIT headers on the copied files; the plan verifies that and extends the script if needed. The notice is required even though the owner is also a listed author: the upstream copyright line names Steven Arcangeli only.

## 9. Testing

- Pinning oracle: pore's own tests, ported unchanged (`file_index_integration.rs`, `generic_index_integration.rs`, the jq and `FieldMap` tests minus Lua). Behaviour changes only where section 7 says so, and a conflict between a ported test and the code is surfaced, not edited away.
- Regression tests, written to fail first: a modified file does not appear twice; `dir` outside the roots is refused; a symlink out of the root is refused; the cache and collection paths are never caller-controlled; a corrupt index is rebuilt in the server's directory only; every cap triggers; `env` is undefined in jq; a looping or recursive jq filter is stopped without taking the server down; an upsert is atomic; a search returns stored fields.
- End to end: a stdio MCP client test per front, as in `shared/repo-tasks`, covering the roots rules including Antigravity's no-fallback error.
- Skill: a check that the skill names only tools the server exposes.
- Gates: `just footprint` (context bytes), the wiring checks named in the guidelines, and the capstone and test-audit disciplines at the end of each pull request, run in a fresh session.

## 10. Wiring, release and sequencing

Wiring follows `docs/PLUGIN_GUIDELINES.md` sections 3.1 to 3.4 (registry, generated marketplaces and release-please config, manifest key, package-version check, `docs/site/families.txt` with the new family `pore-mcp`, footprints, READMEs and `QWEN.md`, Justfile and CI build lists, Qwen install scripts, Antigravity wiring check, OpenCode pins). Every row is re-read against the files when a pull request's plan is written. Release tags are never pushed by hand (`HACK.md`).

| PR | Contents | Gated on |
|---|---|---|
| 1a | `shared/pore`: vendor and trim; file index; safety layer; jq hardening; `THIRD-PARTY-NOTICE.md`; tests. No plugin | nothing; its plan is written first |
| 1b | documents (`GenericIndex` tools' engine side) and eval | 1a merged |
| 2 | `pore-mcp-cc`: the six tools, the skill, all Kind A wiring | 1b merged |
| 3 | `pore-mcp-qwen`, `pore-mcp-agy` | 2 merged |
| 4 | `pore-mcp-opencode` | 2 released (the binary needs a download URL) |

## 11. Measured before building (hypotheses until then)

1. Whether `until(false;.)`, `[range(0;1e9)]` and `def f:[f];f` hang, allocate without bound, or overflow the stack in this jaq version. Outcome decides child process (default) or in-process with caps only. Measured in PR 1a.
2. Indexing time and memory on a large tree; sets the file-count and size caps and the timeout. Measured in PR 1a.
3. Binary size and the CI build time of Tantivy across the five distribution targets (`dist-workspace.toml`). Not asserted anywhere above. Measured before PR 2.
4. The schema footprint of six tools against the footprint budget (`docs/footprints/budgets.json`). If the budget forces it, tools are merged.
5. Whether the regex query parser (`allow_regexes`) can be driven to unbounded cost by a hostile pattern.
6. Whether `$ENV` or other environment access exists besides the `env` function in the jaq version in use.
7. Whether `shared/proc-guard` fits the child-process killing, or a smaller helper is cheaper.

## 12. Record of the design consults

Two AGY-FIRST consults, both review-only. First: shape (engine plus MCP plus skill; hosts; drop `eval`). The owner overrode "drop `eval`" and the host scope by putting `eval`, `GenericIndex` and all four hosts in scope. Second: the `GenericIndex` and `eval` surface. agy's claims were checked against the source before use. Confirmed: the stored-fields-discarded behaviour, the non-atomic upsert, the `env` exposure, and the Antigravity no-fallback rule. Corrected: agy said `repo-tasks` hashes the git common directory; it stores inside `<common-dir>/repo-tasks` and hashes only outside git, so the workspace key here is a new design. Unmeasured, therefore listed in section 11: the jq hang and overflow claims and agy's binary-size guess.

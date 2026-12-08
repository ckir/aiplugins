# pore

The search engine behind the `pore` plugins: a file index and, later, document collections,
built on Tantivy, with a hardened jq filter child process for evaluation.
Design: `docs/specs/2026-12-07-pore-plugin-design.md` (the binding authority). The
measurements behind the limits below are in its section 14.

This crate is a library. It has no front: the MCP servers that use it are later pull requests.

## What the crate exports

| Module | Contents |
|---|---|
| `roots` | Effective roots (`PORE_DIR`, client roots, working directory) and `dir` selection |
| `safe_open` | The beneath-root open that every file read goes through |
| `visibility` | Walk rules (hidden, git ignore files, symlinks), glob filter, root-chain check |
| `lock` | Shared and exclusive file locks with a deadline |
| `layout`, `cache` | Where caches, collections and locks live; cache creation, rebuild, eviction, sweep and removal |
| `file`, `common`, `language`, `location` | The file index (update and search), index infrastructure, stemmer languages, line positions |
| `query` | Parsing of file-search queries |
| `jq` | jq filters run in a child process under limits |
| `search` | `search`, `index_status` and `index_clear` |
| `limits`, `error` | `Limits` and its defaults; the error codes (`PoreError`, `Code`) |

## Safety

**Never indexed.** Hidden files, gitignored files, symlinks and anything that is not a regular
file are never indexed. The rules apply to the walk root and to every directory between the
selected root and it. A glob can only narrow the set; it cannot re-include a file the rules
refuse.

**What is read, and how.** Every read of a file goes through one safe-open beneath the selected
root, at indexing and at query time. On Linux it uses `openat2` with `RESOLVE_BENEATH |
RESOLVE_NO_SYMLINKS`; elsewhere it walks the components with no-follow opens. The open is
non-blocking on Unix, and the handle is checked (regular file, size within the cap) before
reading. A hit whose file has vanished or been swapped is skipped.

**Where files live.** The caller never chooses a location. Caches are under
`<cache dir>/pore/caches/<hash>/`; collections and lock files are under `<data dir>/pore/`
(`collections/` and `locks/`). The three directories are created with mode 0700 on Unix, and a
layout in which `caches/` overlaps `collections/` or `locks/` is refused.

**Plain statement.** Excluding hidden and gitignored files reduces the chance of exposing
secrets; it does not remove it. The cache holds a plaintext copy of every indexed file (spec
6.2).

## Limits

Defaults of `Limits::default()` and `JqLimits::default()`, measured on Linux 2026-12-07 (spec
section 14).

| Limit | Default |
|---|---|
| Files per index | 50 000 |
| Bytes per file | 1 048 576 |
| Lines per hit | 20 |
| Result limit (default, maximum) | 20, 100 |
| Output bytes | 200 000 |
| Deadline | 30 s |
| Cache budget | 536 870 912 bytes |
| Index writer memory | 50 000 000 bytes |
| jq outputs, output bytes | 1000, 262 144 |
| jq line bytes, filter bytes, input bytes | 65 536, 4096, 1 048 576 |
| jq memory (Linux only) | 536 870 912 bytes |
| jq timeout | 5 s |
| Query bytes, `(` characters, regexes | 4096, 8, 4 |
| Glob patterns, bytes per pattern | 32, 512 |

## Platforms

Not measured on Windows or macOS. Every figure and behaviour claim in this crate holds for
Linux only until a measurement on those systems says otherwise. The Windows paths of
`safe_open` and `lock` are compile-checked only. The jq child has no memory cap on Windows and
macOS.

## Known limitations

- Windows: the parent-directory swap race in safe-open is narrowed, not closed (std only, no
  unsafe). The Windows and macOS code is compile-checked and covered by CI only after the push.
- `.gitignore` handling: git rules are scoped to the repository that holds the canonical
  selected root (the nearest ancestor with a `.git` or `.jj`); rules above it do not apply. A
  `.git` or `.jj` below the selected root, even an empty file, and also one at the `dir` a call
  names, does not end that scope, so a nested repository over-excludes with the parent's rules
  (pinned by tests). The repository's `info/exclude` is read for a `gitdir:` file too (a
  relative path is relative to the repository root; no `commondir` means the git directory
  itself). Over-exclusion: a global rule that ignores a file a `!` line of
  `info/exclude` re-includes still ignores it (git keeps the file); a `!` line of `.gitignore`
  plus an `info/exclude` rule plus a global `!` line for the same file drops it at the
  repository root (git keeps it); and for a `dir` below the repository root a `!` line of a
  `.gitignore` inside the walk cannot undo a global rule. Under-exclusion: the global
  gitignore comes from the `ignore` crate's own reading of `core.excludesFile` (the XDG file
  by default), which does not handle a path with spaces, a value set in `.git/config` or
  through `[include]`: such a global file is missed. A `!` line of a child
  `.gitignore` undoes a parent's rule as in git when both files are inside the walk or both
  are above it; when the parent's rule is above the walk root and the child is at or below it
  (`dir` below the repository root), the parent's rule stays, so `dir` can omit a file that
  a walk from the repository root indexes (over-exclusion). A directory that a rule above
  the walk root ignores makes everything below it ignored, as in git. A `!` line of a
  repository `.gitignore` above the walk root does undo a rule of the user's global gitignore
  for a `dir` below the repository root (rules of the global file are anchored at the
  repository root, as git does). Case-insensitive matching is
  not enabled, so on a case-insensitive file system a rule can miss a name that differs only in
  case (not measured on Windows or macOS).
- A boosted group that holds a negated clause, such as `(+a -"b c")^2`, still adds the negated
  words as lines of a hit: tantivy keeps the inner query of a `BoostQuery` private, so the line
  lookup cannot see which clauses were negated. The hit set and the ranking are not affected.
- An edit made in the same second as an update starts can be missed on a file system with
  coarse mtimes (FAT, exFAT, HFS+, some SMB shares) until the file is edited again (reported,
  not reproduced; tracked in `ROADMAP.md`).
- `truncated` can be false when a full candidate window (4 x (limit + 1), at most 1000) is
  entirely filtered out by vanished files while more matches exist. The threshold cannot
  cause it: scores are sorted, so once a candidate is at or below the threshold every later
  one is too.
- A FIFO named `.gitignore` planted in the tree (a FIFO `.git` or `commondir` is skipped) blocks the `ignore`
  crate's open of it, outside the safe-open and the deadline check, while the exclusive cache
  lock is held; every other call on that cache then returns `busy`. PR 2 must bound it with
  a timeout.
- A line of a hit is cut at 2000 bytes (at a character boundary) and ends in `...`.
- A hit's `path` is relative to the selected root and joins its components with `/` on every
  host, Windows included. It is a literal name, not a pattern. It is the value
  for `filepath:` (inside quotes, with `"` and `\` escaped by a `\`) in every search, also under a
  `dir`, because the stored `filepath` is relative to the root; its directory part is a valid
  `dir`. A `glob` is relative to the `dir`, not to the root. A hit path is not a safe `glob`:
  `glob` is a gitignore-style pattern list, so a name
  without a `/` matches at any depth (`a.txt` also selects `sub/a.txt`; `/a.txt` anchors it),
  and `\`, `*`, `?`, `[`, `{`, a leading `#` or `!` and a trailing space are pattern syntax a
  name can hold. A Unix name holding a backslash keeps it in `path`. The query limits count `(`
  inside quotes too, so a name with more than 8 `(` (or a query over 4096 bytes) cannot be given
  as a `filepath:` query.
- `aggregate` returns at most 10 buckets (tantivy's default) without saying so.
- An orphaned jq worker keeps running if the parent process dies mid-filter. No
  parent-death signal is set on purpose, because `PR_SET_PDEATHSIG` fires when the spawning
  thread exits; the first front decides the hardening.
- The jq child has no memory cap on Windows and macOS. The jq engine itself has no time,
  memory or recursion bound and runs only in the capped child.
- Nesting deeper than about 126 levels in a jq input or output is `jq_failed`.

## Third-party code

Parts of this crate are derived from MIT-licensed code in `rsutils`. See
[`THIRD-PARTY-NOTICE.md`](THIRD-PARTY-NOTICE.md) for the source commit, the licence and the
re-import procedure, and [`LICENSE-MIT`](LICENSE-MIT) for the licence text.

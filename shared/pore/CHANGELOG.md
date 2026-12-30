# Changelog

All notable changes to the `pore` engine crate are documented here.

## [Unreleased]

### Added

- Roots and safe-open: effective roots (`PORE_DIR`, client roots, working directory), `dir`
  selection, and one beneath-root open (`openat2` on Linux, a no-follow component walk
  elsewhere) for every file read.
- Visibility rules: hidden files, files matched by git ignore files (`.ignore` is not read) and symlinks are never indexed or read, the
  rules apply to the walk root and its chain, and a glob can only narrow the set.
- Locks: shared and exclusive file locks on the standard library, retried to a deadline and
  then `busy`, with sorted all-or-nothing acquisition.
- Cache layout and lifecycle: cache, collection and lock directories (0700 on Unix), atomic
  creation, purge and in-place rebuild on a configuration or schema change, eviction against a
  budget, sweeping of stale temporary and trash directories, and removal that leaves nothing.
- File index with update and search: a modified file replaces its document, a vanished file
  is removed, caps on files, bytes, lines, output and time, plain-text snippets, line
  positions, and an `ext` aggregation with numeric counts.
- Query parsing: a byte cap, a cap on `(` characters and a cap of 4 regexes (counted on Tantivy's grammar before any is compiled), and a `bad_argument` with a hint for a
  query that does not parse.
- jq in a child process: an allow-listed function set without `env`, `localtime` and
  `strflocaltime`, caps on outputs, bytes and lines, a timeout, kill, and containment of
  hangs, huge allocations, stack overflows and `halt`.
- `search`, `index_status` and `index_clear` with the two-phase lock protocol.
- Fixes found in the whole-branch review: a renamed file or a file that arrives with an old
  mtime is indexed, any failed update of a cache purges it, line numbers no longer drift after a
  token of 40 bytes or more, a line of a hit is cut at 2000 bytes and a hit over the output
  budget on its own is skipped, the jq child starts with an empty environment, and a Windows
  `dir` keeps its drive or share.
- Fixes found in the AGY-CAPSTONE (rounds 1 and 2): the query cap counts every `(` whatever
  quotes, regexes or closers surround it (a lexer that tracks them can be made to hide the
  nesting Tantivy parses exponentially: 17 levels took 2 s, and a depth counter was reset by
  quoted `)`), and `[` and `{` no longer count because only `(` recurses; a cache whose
  metadata is not UTF-8 is rebuilt and an existing cache that cannot be opened is purged
  instead of failing every later call; a term of another field (`ext:rs`) or of a negated
  clause (`-"foo bar"`) no longer adds lines to a hit; a hit within two bytes of the output
  budget no longer blanks the result; an overflowing boost (`a^999...`) gives a finite score
  instead of `null`; a `dir` with `..` or a Windows drive-relative prefix (`C:foo`) is refused
  before the file system is touched, and a dangling link in the workspace answers like one
  to an existing target, so neither tells whether a path outside the roots exists.
- Fixes found in the AGY-CAPSTONE (round 3): a call carries at most 32 glob patterns of at
  most 512 bytes each (patterns were compiled without a bound before any deadline: 200 KB took
  2.2 s); a Windows root-relative `dir` (`\other`) is refused like `C:foo`; a metadata file
  that failed to write leaves no `.tmp` behind; the parse-error hint lists the `ext` field; a
  workspace root that is a file is named in the error.
- Fixes found in the AGY-CAPSTONE (round 4): a jq worker that inherited a hard address-space
  limit below `memory_bytes` keeps the lower limit instead of failing to start (it exited 3 and
  every call was `jq_failed`); removing a lock file through a shared guard no longer breaks
  exclusion for the other shared holders; `clear` and `evict` no longer leave the lock file of a
  cache that is gone, and `evict` stops counting a vanished cache against the budget.
- Fixes found in the AGY-CAPSTONE (round 5): a whitelist line in an ignore file (`!.env`,
  `!.hidden/`) no longer brings a hidden file into the index (the walker refuses names that
  start with `.`, and the Windows hidden attribute, itself); `.ignore` files are not read, because
  a `.ignore` whitelist overrode `.gitignore`; a query holds at most 4 regexes (owner ruling);
  a test of the incremental mtime rule now asserts the update reports; a `.git` or `.jj`
  entry below the walk root, even an empty file, no longer ends the scope of the parent
  `.gitignore` and `info/exclude` rules (a gitignored file under it was indexed).
- Fixes found in the AGY-CAPSTONE (round 6): a directory that a rule above the walk root
  ignores makes everything below it ignored, and a deeper `!` line no longer re-includes a
  file inside it (the walk was rooted below the repository root).
- Fixes found in the AGY-CAPSTONE (round 7): the repository whose git rules apply is found from
  the selected root, so an empty `.jj` or `.git` planted at the `dir` a call names no longer
  drops them; `info/exclude` is read through a relative `gitdir:` and for a `.git` file with
  no `commondir` (submodule, `--separate-git-dir`); more walker tests (directory rules below
  the walk root, `.gitignore` over `info/exclude`).
  A differential test compares the walker with `git ls-files --others --exclude-standard` on
  generated layouts (2000 checked: no file git ignores is yielded; equal sets at the repository
  root, with no global gitignore). Round 8: `info/exclude` is anchored at the root as the walker
  spells it (a symlinked root lost its anchored rules), a FIFO `.git` or `commondir` no longer
  blocks the walk, the global gitignore is anchored at the repository root and covered by tests
  and by the differential test (a global `!` line no longer brings back a file `info/exclude`
  ignores; over-exclusion remains where a global rule ignores what `info/exclude` re-includes;
  the crate's reading of `core.excludesFile` misses a path with spaces, `.git/config` and
  `[include]`). Round 9: the global gitignore is anchored at the selected root without a
  repository, and a test pins the anchored global rule below the repository root.
- Hit paths are `/`-joined on every host: a hit's `path` and the stored `filepath` use `/` between
  components (it was `sub\a.txt` on Windows). A hit path is a literal name, not a pattern: it is a
  `filepath:` value (`"` and `\` escaped) in every search, also under a `dir`, and its directory part
  is a valid `dir`. The stored `filepath` is relative to the root, a `glob` to the `dir`. It is not a
  safe `glob`, which is a gitignore-style pattern (a name without a `/` matches at any depth; `\`, `*`, `?`, `[`, `{`, a
  leading `#` or `!` and a trailing space are syntax). A Unix name holding a backslash keeps it in
  the hit. A name with more than 8 `(` cannot be a `filepath:` query (the limit counts inside quotes). `FileHit.path` is a `String`, and the index schema version is 3, so an existing cache is
  rebuilt on first use. A cache records the position of its `dir` below the root and the directory: `open_existing`
  refuses one built for another position or another root, or one with no readable metadata
  (`index_incompatible`), and `open` empties it, so the next update indexes the tree again.

### Changed

- Replaced the empty crate scaffold (dependencies, two test helper binaries and the notice
  files for the code vendored from `rsutils`) with the engine above.

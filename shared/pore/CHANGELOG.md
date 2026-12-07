# Changelog

All notable changes to the `pore` engine crate are documented here.

## [Unreleased]

### Added

- Roots and safe-open: effective roots (`PORE_DIR`, client roots, working directory), `dir`
  selection, and one beneath-root open (`openat2` on Linux, a no-follow component walk
  elsewhere) for every file read.
- Visibility rules: hidden files, ignore files and symlinks are never indexed or read, the
  rules apply to the walk root and its chain, and a glob can only narrow the set.
- Locks: shared and exclusive file locks on the standard library, retried to a deadline and
  then `busy`, with sorted all-or-nothing acquisition.
- Cache layout and lifecycle: cache, collection and lock directories (0700 on Unix), atomic
  creation, purge and in-place rebuild on a configuration or schema change, eviction against a
  budget, sweeping of stale temporary and trash directories, and removal that leaves nothing.
- File index with update and search: a modified file replaces its document, a vanished file
  is removed, caps on files, bytes, lines, output and time, plain-text snippets, line
  positions, and an `ext` aggregation with numeric counts.
- Query parsing: a byte cap and a bracket-nesting cap, and a `bad_argument` with a hint for a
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
- Fixes found in the AGY-CAPSTONE (round 1): the bracket-nesting cap counts every bracket,
  quoted or not (quotes hid brackets from it while Tantivy still nested, 17 levels took 2 s);
  a cache whose metadata is not UTF-8 is rebuilt and an existing cache that cannot be opened
  is purged instead of failing every later call; a term of another field (`ext:rs`) no longer
  adds lines to a hit; a hit within two bytes of the output budget no longer blanks the
  result; a link planted in the workspace no longer tells whether its target exists, and a
  drive-relative Windows `dir` (`C:foo`) is refused.
- Measurements on Linux for index time and memory, regex cost and the final limits, recorded in
  spec section 14. Windows and macOS are not measured.

### Changed

- Replaced the empty crate scaffold (dependencies, two test helper binaries and the notice
  files for the code vendored from `rsutils`) with the engine above.

# Accepted boundaries

Behaviours deliberately not covered by a test, each with its compensation and a code anchor. A
future AGY-TEST-AUDIT re-validates that the compensation still exists before honouring an entry.
Deferred gaps do NOT live here; they ride `.clavity/local-anomalies.md` to a tracked item.

## shared/pore

- **`evict` stops counting a cache that vanished between the scan and the lock** (`shared/pore/src/cache.rs`,
  the `if !dir.exists()` branch in `evict`). Reaching it needs a directory removed in the window between
  `scan` and `acquire`, and `evict` has no seam for that race. Compensation: the lock-file half of the same
  branch is pinned by `clear_of_a_missing_cache_leaves_no_lock_file` and the marker-less half by
  `eviction_never_removes_the_keep_key_or_a_marker_less_dir` (`shared/pore/tests/cache.rs`); the remaining
  statement is one `saturating_sub`. A mutant that never subtracts stays green (measured, audit 2026-12-08).
- **A FIFO named `.gitignore` in an ancestor of the walk root, or in the walk, blocks the walk** (the `ignore`
  crate opens the `.gitignore` of every ancestor, whatever `parents(false)` says: measured with a
  walk of `repo/sub` and a FIFO `repo/.gitignore`, `ignore-0.4.34 src/dir.rs:195-240`). Not a test gap: a
  documented limitation. Compensation: `shared/pore/README.md` Known limitations (FIFO line) and spec
  14.7 item 6, and PR 2 must bound it with a timeout (spec 6.6). A FIFO `.git`, `commondir` or
  `info/exclude` does NOT block: pinned by `a_fifo_dot_git_does_not_block_the_walk`,
  `a_fifo_commondir_does_not_block_the_walk` and `a_fifo_info_exclude_does_not_block_the_walk`.
- **`entry.depth() > 0` in `is_hidden_entry` (`shared/pore/src/visibility.rs`) has no mutant-killing test**: the
  `ignore` crate does not apply the entry filter to the walk root, so dropping the guard changes nothing
  today. Compensation: `a_walk_root_with_a_hidden_name_is_walked` pins the behaviour for the day the crate
  or the guard changes.

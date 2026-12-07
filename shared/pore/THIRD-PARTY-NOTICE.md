# Third-party notice

## rsutils `pore-core` (MIT)

The files `common.rs`, `file.rs`, `location.rs` and `language.rs` of this crate are derived from
`libs/pore-core` of <https://github.com/ckir/rsutils> at commit
`a4b461b8a3cf0b3303bb3f3c788d54291c9a07b4`.

- Licence: MIT. The licence text is in [`LICENSE-MIT`](LICENSE-MIT), copied verbatim from
  `libs/pore-core/LICENSE` at that commit.
- Copyright: Copyright (c) 2021 Steven Arcangeli

The derived files are a snapshot, trimmed and changed for this repository.

## Upstream drift and re-import

A later change in `rsutils` is taken only by a deliberate re-import. Nothing syncs automatically.

1. Fetch the new commit into a scratch directory outside the repository, read-only: read and
   copy files from it, never build or run anything in it.
2. Diff the new commit against the pinned commit above.
3. Port the changes that are wanted into the derived files.
4. Update the pinned commit in this file, and in the `.claude/recommended-tools.json` entry for
   the `rsutils` source.

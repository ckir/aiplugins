# pore

The search engine behind the `pore` plugins: a file index and, later, document collections,
built on Tantivy, with a hardened jq filter child process for evaluation.
Design: `docs/specs/2026-12-07-pore-plugin-design.md` (the binding authority).

This crate is a scaffold for now; later tasks of the first engine PR fill it.

## Platforms

Not measured on Windows or macOS. Every figure and behaviour claim in this crate holds for
Linux only until the Windows and macOS measurement task says otherwise.

## Third-party code

Parts of this crate are derived from MIT-licensed code in `rsutils`. See
[`THIRD-PARTY-NOTICE.md`](THIRD-PARTY-NOTICE.md) for the source commit, the licence and the
re-import procedure, and [`LICENSE-MIT`](LICENSE-MIT) for the licence text.

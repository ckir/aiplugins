# Roadmap

Tracked work that is not in a task list yet. Entry format: the heading is the title only; the next line is `**Status:** <TOKEN> <YYYY-MM-DD> - <one line>` (OPEN, SCHEDULED, IMPLEMENTED, SHIPPED with a commit sha, CLOSED-BY-RULING, KILLED). Triaged anomalies from `.clavity/local-anomalies.md` are promoted here when they have no other home.

## opencode-ctl-mcp: execute the implementation plan

**Status:** SHIPPED 2026-11-18 - merged as PR #103 (9f315e5); the plan was executed, and `opencode-ctl-mcp-*` v0.2.x is released. The open items below are tracked separately.

Spec: `docs/specs/2026-10-18-opencode-ctl-mcp-design.md`. After execution comes the AGY-CAPSTONE review of the committed code, then AGY-TEST-AUDIT.

## opencode-ctl-mcp: six open items for the owner

**Status:** CLOSED-BY-RULING 2026-12-16 - owner accepts the shipped v0.2.x behaviour (all 20 tools, `0700` wrapper password export, relative `opencode.jsonc` with `INSTALL.md` rewrite, `serve` surviving log open failures, and the plan's measured v2.0.32 decisions).

## opencode-ctl-mcp: patch the spec's measured corrections

**Status:** CLOSED-BY-RULING 2026-12-16 - owner ruled to leave the plan (`docs/superpowers/plans/2026-10-18-opencode-ctl-mcp.md`, decisions 19-24) as the authoritative record rather than patching old spec prose.

## opencode-ctl-mcp: spec tension on a released parked prompt

**Status:** CLOSED-BY-RULING 2026-12-16 - keep the shipped rule ("first idle marker after the anchor is the anchor's own turn"). **Reopen if:** a live reproduction shows a failed busy turn + queued prompt returning `failed` incorrectly.

## opencode-ctl-mcp: does the Windows job object kill an auto-started service

**Status:** OPEN 2026-10-19 - POSIX escapes through `detached: true` (`service-contender.ts:19-24`); the Windows job-inheritance outcome is unmeasured. Measured in plan Task 25 Step 4, together with the other UNVERIFIED Windows and macOS items listed in the plan's Stand-downs (`cmd.exe /c` argument handling, `powershell.exe` 5.1 and the BOM-less `.ps1`, `wt -d "C:"`, macOS `date -j`).

## opencode-ctl-mcp: npm `opencode.cmd` shim cannot be launched by the wrapper

**Status:** SHIPPED 2026-12-16 - implemented in `9bef438` (`shared/opencode-ctl/src/transport/cli.rs`, `npm_shim_exe` in `resolve_binary`), resolving `opencode.cmd` to the underlying `node_modules/@opencode/cli/bin/opencode.exe` directly without `cmd.exe`.

## aiplugins-devtools: capstone and test-audit

**Status:** SHIPPED 2026-11-18 - `feat/aiplugins-devtools` merged as PR #80 (260d49c) and `aiplugins-devtools-*` v0.5.0 is released. The repo holds no record that the capstone and test-audit named here ran for that branch; whether they were waived is the owner's to say.

## devtools: pin LF on the shared skill references and notices

**Status:** SHIPPED 2026-11-18 - merged as PR #150 (e1d10bb); `.gitattributes` now pins the whole devtools skill tree (shared and the cc, qwen, agy and opencode copies) to LF, so `references/`, `THIRD-PARTY-NOTICE.md` and `assets/` are covered; `git check-attr eol` reports `lf` on all 50 files. Windows autocrlf checkout itself not exercised.

## opencode devtools INSTALL.md: copy steps hardcode skill and command names

**Status:** SHIPPED 2026-11-18 - merged as PR #150 (e1d10bb); INSTALL.md copies by loop over the bundle (`"$STAGE"/skills/*/`, `"$STAGE"/commands/*.md`) and names no skill; `scripts/check-devtools-skills.sh` fails if it names a shipped skill or command or loses the globs (four new mutation cases).

## Qwen installers: no release carries the extension zip

**Status:** SHIPPED 2026-11-18 - merged as PR #150 (e1d10bb); both installers resolve the newest `<extension>-v*` release through the releases API and download from that tag; `aiplugins-devtools-qwen` added to the `.ps1` `ValidateSet` and both usage lists. Measured live with bash and `pwsh` 7 on Linux for all four extensions; Windows PowerShell 5.1 not run.

## mlc scans untracked scratch and fails local link checks

**Status:** SHIPPED 2026-11-18 - merged as PR #150 (e1d10bb); the Justfile already ignored `./.clavity`; the lefthook pre-push `mlc` line now does too.

## release-refresh: pass github.head_ref through env, not inline

**Status:** SHIPPED 2026-11-18 - merged as PR #150 (e1d10bb); the push step reads `HEAD_REF` from `env:` and quotes it; actionlint clean.

## release-please: a release PR goes stale behind main and is not rebuilt

**Status:** CLOSED-BY-RULING 2026-12-16 - keep manual `gh pr update-branch` before merging a release PR; `#133` removed the main footprint-stamp conflict source and `docs/specs/2026-11-02-merge-flow.md` declined extra token-bearing branch-update automation.

## repo-tasks-mcp: overlap of todov2-opencode with OpenCode's built-in todowrite

**Status:** CLOSED-BY-RULING 2026-12-16 - keep `todov2-opencode` untouched and document in `opencode/plugins/todov2-opencode/README.md` to leave OpenCode's experimental `todo` flag disabled alongside it. **Reopen if:** OpenCode promotes built-in `todowrite` to enabled by default.

## Qwen PowerShell installer rejects repo-tasks-mcp-qwen

**Status:** SHIPPED 2026-11-21 - fixed in fd10890 (PR #158, merged as 6e16e51). `scripts/install-qwen-extension.ps1` now lists `repo-tasks-mcp-qwen` in both `ValidateSet` attributes, its parameter help and its usage text; measured with `Get-Command`: the script-level set gains the name. The problem as found: `scripts/install-qwen-extension.ps1` lists four names in its `ValidateSet` (lines 34 and 44) and lacks `repo-tasks-mcp-qwen`, which `scripts/install-qwen-extension.sh` lists (line 49), so `pwsh scripts/install-qwen-extension.ps1 repo-tasks-mcp-qwen` stops with "does not belong to the set" (measured with `pwsh` on Linux). Fix: add the name to both sets and to its usage text, as PR #150 did for `aiplugins-devtools-qwen`. Found while writing the plugin-guidelines plan.

## just links fails where repo-tasks-mcp-opencode dependencies are installed

**Status:** SHIPPED 2026-11-21 - fixed in 9cca254 (PR #158, merged as 6e16e51). The `links` recipe's `--ignore-path` now lists `./opencode/plugins/repo-tasks-mcp-opencode/node_modules`, as lefthook already did; measured: `just links` exits 0 (was 1 with 7900 lines). The problem as found: the `links` recipe in the `Justfile` passes `mlc` an `--ignore-path` list that omits `./opencode/plugins/repo-tasks-mcp-opencode/node_modules`, which the lefthook pre-push `mlc` line lists. With that folder present `just links` exits 1 and prints 7900 lines, 7244 of them from it (measured 2026-11-19), and `links` is part of `just check`. Fix: add the path to the recipe. Found while measuring baselines for the plugin-guidelines plan.

## No gate checks that the check scripts stay wired

**Status:** SHIPPED 2026-11-21 - fixed in 53d60ee (PR #160, merged as 99fb9b8). `scripts/check-gate-wiring.sh` (27 self-test cases, wired into `just check`, `ci.yml` and lefthook) requires every `scripts/check-*.sh` to be run by a recipe `just check` reaches and by CI, with one documented exception (`check-license-headers.sh`, lefthook-only because it needs addlicense), and it found one real gap on its first run: `check-qwen-marketplace.sh` ran only in `just check`, so CI now runs it. The problem as found: nothing in the repository fails when a gate is dropped from the `Justfile` `check` aggregate, from `.github/workflows/ci.yml` or from `lefthook.yml`: a grep of `scripts/` for those three file names finds only `scripts/check-doc-paths.sh` itself (its own header). The agy-test-audit of `docs/plugin-guidelines` measured this for `doc-paths` and `doc-paths-test` (`Justfile:98-103,369`, `ci.yml:159-163`, `lefthook.yml:28-29`), and the same holds for every other gate. A small parity script that names each expected gate and checks the three files still invoke it would close it; it is a repo-wide change, so it is not in the plugin-guidelines branch.

## check-doc-paths selftest runs on Linux only in CI

**Status:** SHIPPED 2026-11-21 - fixed in 53d60ee (PR #160, merged as 99fb9b8). The self-test and the real check now run in a new `doc-paths` job on ubuntu, windows and macos (`ci.yml`); measured in PR #160: the self-test and the real check pass on `macos-latest` (BSD awk, 12s) and `windows-latest` (Git Bash, 30s) as well as `ubuntu-latest` (5s). The problem as found: `.github/workflows/ci.yml:160` runs `bash scripts/check-doc-paths.sh --selftest` on `ubuntu-latest` only, while the script's header claims POSIX awk (BSD awk on macOS) and contributors run it through `just check` and lefthook on macOS and Windows Git Bash. Measured here: the 61 cases pass under gawk, mawk, `gawk --posix` and busybox awk. Not measured: macOS awk, and Git Bash's handling of `core.excludesFile=/dev/null` and CRLF from `git check-ignore`. Fix is to run the self-test on the existing three-OS matrix, or to measure once on each platform and record it.

## actionlint reports three SC2086 notes on the footprint-freshness step in ci.yml

**Status:** IMPLEMENTED 2026-12-16 - replaced `$readmes` and `$(ls -d ...)` in `.github/workflows/ci.yml` with a bash array `readmes=(...)` and `"${readmes[@]}"`.

## README says marketplace entries resolve to the latest release, but the manifests pin per-plugin tags

**Status:** IMPLEMENTED 2026-12-16 - updated `README.md` to say "on each plugin's own release tag" instead of "on the latest release".

## just setup fails at its cargo binstall line because lefthook is not a crates.io crate

**Status:** IMPLEMENTED 2026-12-16 - removed `lefthook` from `cargo binstall` in `Justfile` and added a `command -v lefthook` check before `lefthook install`.

## pore: Windows and macOS jq memory cap, gate for pore-mcp-cc

**Status:** IMPLEMENTED 2026-12-16 - added `proc_guard::JobObject::with_memory_limit` (leaving `JobObject::new()` unchanged) and wired it into `shared/pore/src/jq/runner.rs` on Windows, plus a `MacosRssWatch` (`ps -o rss=`) on macOS. (Windows and macOS runtime behaviour not exercised on this Linux host.)

## pore: an edit in the same second as an update start can be missed on a coarse-mtime file system

**Status:** IMPLEMENTED 2026-12-16 - `FileIndex::update` now skips strictly by mtime only when `modified < last_update - 2s`, and verifies files inside `[last_update - 2s, last_update]` against their stored `contents` in Tantivy (`shared/pore/src/file.rs`), catching coarse-mtime edits without re-indexing unchanged recent files or bumping `SCHEMA_VERSION`.

## pore: a boosted group that holds a negated clause still adds the negated words as lines

**Status:** CLOSED-BY-RULING 2026-12-16 - keep the documented Known Limitation; not fixable inside `pore` without a tantivy change or a parallel query parser, and ranking/hit sets are unaffected. **Reopen if:** tantivy exposes the inner query of `BoostQuery`, or a user reports confusing lines.

## pore: hit paths use the host's path separator

**Status:** SHIPPED 2026-12-08 - merged as PR #181 (d6fe613). Owner chose Option C′ after an agy-first consult: hit paths and the stored `filepath` are `/`-joined on every host (`slash_join`, `shared/pore/src/file.rs`; index schema version 2; spec 5 and 14.6 amended). Contract narrowed by the capstone: a hit path is the value of `filepath:` and its directory part a valid `dir`; it is not a safe `glob` (gitignore-style pattern), and under a `dir` the stored `filepath` was relative to that `dir`. The capstone ran 5 rounds to GREEN and the test audit closed 3 gaps (ledger rows in `docs/agy-capstone-ledger.md` and `docs/agy-test-audit-ledger.md`). The owner then ruled for root-relative `filepath` (option O2, 2026-12-08), so a hit path is a `filepath:` value under a `dir` too (index schema version 3; spec 5 and 14.6 item 8).

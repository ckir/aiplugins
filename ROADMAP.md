# Roadmap

Tracked work that is not in a task list yet. Entry format: the heading is the title only; the next line is `**Status:** <TOKEN> <YYYY-MM-DD> - <one line>` (OPEN, SCHEDULED, IMPLEMENTED, SHIPPED with a commit sha, CLOSED-BY-RULING, KILLED). Triaged anomalies from `.clavity/local-anomalies.md` are promoted here when they have no other home.

## opencode-ctl-mcp: execute the implementation plan

**Status:** SHIPPED 2026-11-18 - merged as PR #103 (9f315e5); the plan was executed, and `opencode-ctl-mcp-*` v0.2.x is released. The open items below are tracked separately.

Spec: `docs/specs/2026-10-18-opencode-ctl-mcp-design.md`. After execution comes the AGY-CAPSTONE review of the committed code, then AGY-TEST-AUDIT.

## opencode-ctl-mcp: six open items for the owner

**Status:** OPEN 2026-10-19 - plan section "Open items for the owner" (plan shape, baked wrapper password, relative command in `opencode.jsonc`, `serve` surviving a log failure, tools the owner may cut, spec corrections); item 6 now also declares rule (0) precedence, the `IO_ERROR` spawn arm and `UNKNOWN_OPERATION` for a snapshot-only id.

## opencode-ctl-mcp: patch the spec's measured corrections

**Status:** OPEN 2026-10-19 - the spec still says the CLI prints `ECONNREFUSED`, names `SyntheticConflictError` as a wire tag, and describes message `parts`; the plan builds to the v2.0.32 behaviour (plan decisions 19-23). One-line cited edits, or leave the plan as the record.

## opencode-ctl-mcp: spec tension on a released parked prompt

**Status:** OPEN 2026-10-19 - spec 486-492 says the first idle marker after the anchor's stored time is the anchor's own turn "in every case", yet also that a failed busy turn lets a successor run the queued item "with its own later marker"; a wait whose parked item is released mid-slice can return `failed` for the earlier turn. Needs a live reproduction (Task 25 or the capstone) and an owner reading.

## opencode-ctl-mcp: does the Windows job object kill an auto-started service

**Status:** OPEN 2026-10-19 - POSIX escapes through `detached: true` (`service-contender.ts:19-24`); the Windows job-inheritance outcome is unmeasured. Measured in plan Task 25 Step 4, together with the other UNVERIFIED Windows and macOS items listed in the plan's Stand-downs (`cmd.exe /c` argument handling, `powershell.exe` 5.1 and the BOM-less `.ps1`, `wt -d "C:"`, macOS `date -j`).

## opencode-ctl-mcp: npm `opencode.cmd` shim cannot be launched by the wrapper

**Status:** OPEN 2026-10-19 - product gap recorded in the plan's Stand-downs (round 13): a Windows install through npm exposes `opencode.cmd`, which the launcher's binary resolution does not handle.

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

**Status:** OPEN 2026-11-03 - release-please re-pushes its branch only when the PR body changes (v17.6.0 `src/manifest.ts:1094-1100`), so a release PR stays based on an old main and merges conflict with feature branches that touched the same generated files; a conflicted PR gets no `pull_request` workflows, so `release-refresh` cannot repair it. Measured on #129 (2026-11-02): fixed by `gh pr update-branch`, which needs the owner's say-so before a release merge. The footprint stamp removal (#133) removed the main conflict source; the merge-flow spec `docs/specs/2026-11-02-merge-flow.md` (M2/M3) covers the rest. Decide whether the leftover cases warrant automation there.

## repo-tasks-mcp: overlap of todov2-opencode with OpenCode's built-in todowrite

**Status:** OPEN 2026-11-18 - OpenCode 2.3.0 ships a built-in `todowrite` again as an opt-in (`{ "experimental": { "todo": true } }`, `packages/core/src/tool/plugin/todo.ts`, `CHANGELOG.md:1244` at the installed tag; spec `docs/superpowers/specs/2026-11-18-repo-tasks-design.md` 15.4), under the same tool name `opencode/plugins/todov2-opencode` registers. The repo-tasks work leaves the plugin untouched (spec 12); the owner rules whether to keep it, make it yield when the built-in is on, or retire it.

## Qwen PowerShell installer rejects repo-tasks-mcp-qwen

**Status:** SHIPPED 2026-11-21 - fixed in fd10890 (PR #158, merged as 6e16e51). `scripts/install-qwen-extension.ps1` now lists `repo-tasks-mcp-qwen` in both `ValidateSet` attributes, its parameter help and its usage text; measured with `Get-Command`: the script-level set gains the name. The problem as found: `scripts/install-qwen-extension.ps1` lists four names in its `ValidateSet` (lines 34 and 44) and lacks `repo-tasks-mcp-qwen`, which `scripts/install-qwen-extension.sh` lists (line 49), so `pwsh scripts/install-qwen-extension.ps1 repo-tasks-mcp-qwen` stops with "does not belong to the set" (measured with `pwsh` on Linux). Fix: add the name to both sets and to its usage text, as PR #150 did for `aiplugins-devtools-qwen`. Found while writing the plugin-guidelines plan.

## just links fails where repo-tasks-mcp-opencode dependencies are installed

**Status:** SHIPPED 2026-11-21 - fixed in 9cca254 (PR #158, merged as 6e16e51). The `links` recipe's `--ignore-path` now lists `./opencode/plugins/repo-tasks-mcp-opencode/node_modules`, as lefthook already did; measured: `just links` exits 0 (was 1 with 7900 lines). The problem as found: the `links` recipe in the `Justfile` passes `mlc` an `--ignore-path` list that omits `./opencode/plugins/repo-tasks-mcp-opencode/node_modules`, which the lefthook pre-push `mlc` line lists. With that folder present `just links` exits 1 and prints 7900 lines, 7244 of them from it (measured 2026-11-19), and `links` is part of `just check`. Fix: add the path to the recipe. Found while measuring baselines for the plugin-guidelines plan.

## No gate checks that the check scripts stay wired

**Status:** SHIPPED 2026-11-21 - fixed in 53d60ee (PR #160, merged as 99fb9b8). `scripts/check-gate-wiring.sh` (27 self-test cases, wired into `just check`, `ci.yml` and lefthook) requires every `scripts/check-*.sh` to be run by a recipe `just check` reaches and by CI, with one documented exception (`check-license-headers.sh`, lefthook-only because it needs addlicense), and it found one real gap on its first run: `check-qwen-marketplace.sh` ran only in `just check`, so CI now runs it. The problem as found: nothing in the repository fails when a gate is dropped from the `Justfile` `check` aggregate, from `.github/workflows/ci.yml` or from `lefthook.yml`: a grep of `scripts/` for those three file names finds only `scripts/check-doc-paths.sh` itself (its own header). The agy-test-audit of `docs/plugin-guidelines` measured this for `doc-paths` and `doc-paths-test` (`Justfile:98-103,369`, `ci.yml:159-163`, `lefthook.yml:28-29`), and the same holds for every other gate. A small parity script that names each expected gate and checks the three files still invoke it would close it; it is a repo-wide change, so it is not in the plugin-guidelines branch.

## check-doc-paths selftest runs on Linux only in CI

**Status:** SHIPPED 2026-11-21 - fixed in 53d60ee (PR #160, merged as 99fb9b8). The self-test and the real check now run in a new `doc-paths` job on ubuntu, windows and macos (`ci.yml`); measured in PR #160: the self-test and the real check pass on `macos-latest` (BSD awk, 12s) and `windows-latest` (Git Bash, 30s) as well as `ubuntu-latest` (5s). The problem as found: `.github/workflows/ci.yml:160` runs `bash scripts/check-doc-paths.sh --selftest` on `ubuntu-latest` only, while the script's header claims POSIX awk (BSD awk on macOS) and contributors run it through `just check` and lefthook on macOS and Windows Git Bash. Measured here: the 61 cases pass under gawk, mawk, `gawk --posix` and busybox awk. Not measured: macOS awk, and Git Bash's handling of `core.excludesFile=/dev/null` and CRLF from `git check-ignore`. Fix is to run the self-test on the existing three-OS matrix, or to measure once on each platform and record it.

## actionlint reports three SC2086 notes on the footprint-freshness step in ci.yml

**Status:** OPEN 2026-11-24 - `actionlint .github/workflows/ci.yml` (installed at `~/.local/bin/actionlint`) reports three shellcheck SC2086 "double quote to prevent globbing and word splitting" notes, all on the `run:` block of the step "Verify the committed footprints are not stale" (`.github/workflows/ci.yml:373`, script lines 7, 11 and 13: the unquoted `$readmes` and `$(ls -d ...)` expansions). The word splitting looks intentional (`$readmes` is a space-separated list of README paths), so the fix is an array or a `# shellcheck disable=SC2086` with the reason, not blind quoting. The notes are info level and CI does not run actionlint, so nothing fails today. First recorded 2026-11-21 when the block was at line 344. Decide whether CI should run actionlint at all before fixing the notes.

## README says marketplace entries resolve to the latest release, but the manifests pin per-plugin tags

**Status:** OPEN 2026-11-24 - `README.md:27-28` says the entries "resolve to plugin zips on the latest release", while `.claude-plugin/marketplace.json` carries a tag-pinned archive URL per plugin (for example `.../releases/download/rtk-mcp-cc-v0.8.1/rtk-mcp-cc-plugin.zip`, line 15). Each plugin versions independently, so there is no single "latest release" for the repository. Fix is a one-sentence edit of the README that says the URL names the plugin's own release tag; check the other agents' marketplace manifests and plugin READMEs for the same wording.

## just setup fails at its cargo binstall line because lefthook is not a crates.io crate

**Status:** OPEN 2026-11-24 - `Justfile:13` runs `cargo binstall cargo-nextest cargo-deny bacon typos-cli lefthook mlc -y`. Measured with `cargo binstall --dry-run` on 2026-11-24: that line exits 76 ("For crate lefthook: lefthook is not found"), the same line without `lefthook` exits 0, and `cargo search lefthook` finds no such crate. `just` stops at the failing line, so the `pyyaml` install and `lefthook install` after it never run. Fix is to drop `lefthook` from the binstall line, install it by a per-OS route (the lefthook install docs list brew, scoop, winget, apt, `go install` and npm), and make `setup` check that it is on PATH at or above the `min_version` floor before `lefthook install` (`lefthook install` itself does not enforce `min_version`, measured). The same hole is closed by design in `docs/superpowers/specs/2026-11-24-rust-toolchain-scaffold-design.md`, so fix this repo's recipe the same way once that design is agreed.

## pore: Windows and macOS jq memory cap, gate for pore-mcp-cc

**Status:** OPEN 2026-12-07 - `pore-mcp-cc` (PR 2 of the pore plugin) must not ship until Windows has a job-object memory limit through a new opt-in `proc_guard::JobObject::with_memory_limit` (the existing `JobObject::new()` stays unchanged, because `ghidra-worker-ctl` and `opencode-ctl` use it) and macOS a resident-size watch, or the owner has accepted the gap in writing (decision 8, owner ruling C, 2026-12-07). The engine in `shared/pore` runs jq in a child process, and the child's memory cap is `RLIMIT_AS` on Linux only (`shared/pore/src/jq/worker.rs`): on Windows and macOS the child has no memory bound. Measurement and the other open risks: `docs/specs/2026-12-07-pore-plugin-design.md` section 14.

## pore: an edit in the same second as an update start can be missed on a coarse-mtime file system

**Status:** OPEN 2026-12-08 - reported, unverified (agy, capstone round 1 of pore PR 1a; the harmful interleaving was never reproduced). `FileIndex::update` takes `started` before the walk (`shared/pore/src/file.rs:607`) and skips a file whose mtime is at or before the last update (`file.rs:756`); on a file system with 1 s or 2 s mtime granularity (FAT, exFAT, HFS+, some SMB shares) an edit made after `started` can carry a truncated mtime at or before it and is missed until the next edit. Measured on Linux only that `mtime <= Utc::now()` held in 1 of 100 immediate writes with the coarse clock. A fix to weigh: skip only when `modified < last_update` minus a two-second slack, at the cost of re-reading recent files once.

## pore: a boosted group that holds a negated clause still adds the negated words as lines

**Status:** OPEN 2026-12-08 - `(+a -"b c")^2` reaches `positive_terms` (`shared/pore/src/location.rs:79`) as a `BoostQuery`, whose inner query is private in tantivy 0.26.2, so it falls back to `query_terms` and the words of the negated clause are added as lines to a hit (a hit lists extra lines; ranking and the hit set are unaffected). Not fixable inside `pore` without a tantivy change or a parse of the query text; documented in the README Known limitations. **Reopen if:** tantivy exposes the inner query of `BoostQuery`, or a user reports confusing lines.

## pore: hit paths use the host's path separator

**Status:** SHIPPED 2026-12-08 - merged as PR #181 (d6fe613). Owner chose Option C′ after an agy-first consult: hit paths and the stored `filepath` are `/`-joined on every host (`slash_join`, `shared/pore/src/file.rs`; index schema version 2; spec 5 and 14.6 amended). Contract narrowed by the capstone: a hit path is the value of `filepath:` and its directory part a valid `dir`; it is not a safe `glob` (gitignore-style pattern), and under a `dir` the stored `filepath` was relative to that `dir`. The capstone ran 5 rounds to GREEN and the test audit closed 3 gaps (ledger rows in `docs/agy-capstone-ledger.md` and `docs/agy-test-audit-ledger.md`). The owner then ruled for root-relative `filepath` (option O2, 2026-12-08), so a hit path is a `filepath:` value under a `dir` too (index schema version 3; spec 5 and 14.6 item 8).

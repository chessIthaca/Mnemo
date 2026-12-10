# Plan: Release v2.13.0: tauri 2.13 on wry 0.58.2, OS keychain for API keys, orphan pool reclaim

## Goal
Mnemo 2.13.0 is ready to tag: every version manifest says 2.13.0, the two open Dependabot updates (#180, #181) are folded in, the lockfiles follow, and CHANGELOG.md has the 2.13.0 section.

## Kind
implementation

## Context
The user asked on 2026-12-09, after PR #179 merged, to label the landed work and make an installer build. In this repo that is a release: pushing an annotated v* tag makes .github/workflows/build.yml build the Mnemo2 installers and publish the GitHub release (HOW record "cut a Mnemo release with the security and Dependabot fixes folded in"). It ships everything merged since v2.12.0 (2026-12-06): PR #178 (workflow improvements and optimizations) and PR #179 (tauri 2.13 on a re-vendored wry 0.58.2, plus the orphan pool fix).

GitHub check, done by the lead: no open Dependabot or secret-scanning alerts. The 7 rust/hard-coded-cryptographic-value alerts in src/remote/auth.rs predate v2.11.0 and are false positives. The 7 new rust/cleartext-logging alerts are also false positives: src/config/keys.rs, src/config/mod.rs and src/config/keychain.rs log the keychain account name (the endpoint name) or a file path, never the key value, and three of them are in test code. No code change for them.

Two open Dependabot PRs are folded in with targeted updates (not by merging their branches):
- #181: serde_json 1.0.154 -> 1.0.155 in Cargo.lock: `cargo update -p serde_json --precise 1.0.155`.
- #180, in mnemo2/package.json: @fontsource-variable/inter ^5.3.0 -> ^5.3.1, @fontsource-variable/source-serif-4 ^5.3.1 -> ^5.3.2, @lucide/svelte ^1.87.0 -> ^1.88.0, then package-lock.json follows: `npm install @fontsource-variable/inter@^5.3.1 @fontsource-variable/source-serif-4@^5.3.2 @lucide/svelte@^1.88.0 -w mnemo2`.

Version files, eight manifests, 2.12.0 -> 2.13.0:
- Cargo.toml, src-tauri/Cargo.toml, src-tauri/mnemo2-app/Cargo.toml
- src-tauri/tauri.conf.json, src-tauri/mnemo2-app/tauri.conf.json
- package.json, mnemo2/package.json, mnemo2/plugin/.claude-plugin/plugin.json

Lockfiles:
- Cargo.lock: after the serde_json update, `cargo update --workspace` must change only the mnemo, mnemo-app and mnemo2-app versions. If it changes anything else, revert and use `cargo update -p mnemo -p mnemo-app -p mnemo2-app` instead. Cargo.lock must keep wry path-sourced at 0.58.2 and have no `[[patch.unused]]` (guard: `cargo test --test integration cargo_lock_keeps`).
- package-lock.json: beyond the three #180 packages, only the root and mnemo2 version fields change (`npm install --package-lock-only`).

CHANGELOG.md: turn `## [Unreleased]` into `## [2.13.0] — 2026-12-09`, keep an empty `## [Unreleased]` above it, and write a one-line summary plus ### Added / ### Changed / ### Fixed groups in the style of the 2.12.0 and 2.11.0 sections (bold lead-in on the main bullets, user-facing wording). Content:
- Added:
  - OS keychain storage for endpoint API keys, optional, on Windows (Credential Manager) and macOS (Keychain), switched on the Safety page; the keys file then holds `keychain:<endpoint>` references instead of the keys.
  - Lead checks close plans: a passing lead check whose tip holds every merge of a plan ticks its Integration check step and closes the plan, and Mnemo starts that check itself after the merge that leaves it the only undone step.
  - New lead tools: `team_delete` (plan_abandon points to it) and `history_query` (read-only SQL over Mnemo's own event history).
  - Knowledge records name their sources and the commit they were written at; memory health flags a record whose sources are gone or whose cited files changed.
  - `plan_create` and `plan_update` preview spec contradictions before a plan is written.
  - Routine-tier workers can use `session_search`.
- Changed:
  - tauri 2.13 (tauri-plugin-dialog 2.9, tauri-build 2.8, @tauri-apps/api and cli 2.13) on a re-vendored wry 0.58.2 that keeps the Browser pane's OS-account single sign-on and hard-reload patches.
  - The stale-base warning shows only when the lead changed a file the worker also changes, or Git could not compare the branches; Mnemo's bookkeeping commits no longer count.
  - Lead checks rerun a failing test once; a test that passes on the rerun is recorded as a flake with a backlog item, and failing tests are named at the top of the notice.
  - Merge notices lead with the board outcome. A follow-up audit continues the first audit's agent and reviews only the delta.
  - The spec drift pass at plan close runs in parallel, at low effort, with a time limit, and reuses results per spec; the plan_create recall rider is trimmed to 3 typed hits.
  - Dependencies: serde_json 1.0.155, which 8.0.7, sha2 0.11.3, windows-sys 0.101, svelte 5.60.2, vite 8.4.1, dompurify 3.5.1, @lucide/svelte 1.88.0, the Inter and Source Serif 4 fonts, actions/setup-node 7.2.0, softprops/action-gh-release 3.0.5.
- Fixed:
  - Pool checkouts left on a merged worker's branch with no worker record (for example after a crash) are reclaimed and reused instead of piling up; a pool with uncommitted work is named to the lead instead.
  - Durability after a hard reset: the team ledger syncs before it replaces team.json and keeps the previous ledger as a backup, and every replace-writer syncs its temp file before the rename and the directory after it.
  - The regression proof counts a failing run as red only if the test actually ran; a build failure is reported as inconclusive.

Verification: `git grep -n "2\.12\.0" -- Cargo.toml src-tauri/Cargo.toml src-tauri/mnemo2-app/Cargo.toml src-tauri/tauri.conf.json src-tauri/mnemo2-app/tauri.conf.json package.json mnemo2/package.json mnemo2/plugin/.claude-plugin/plugin.json` finds no version field still at 2.12.0; `cargo build --workspace` succeeds; `cargo test --test integration cargo_lock_keeps` passes; `npm run check --workspace mnemo2` and `npm test --workspace mnemo2` pass.

## Acceptance scenarios
- All eight manifests say 2.13.0, and Cargo.lock / package-lock.json change only those versions plus serde_json 1.0.155 and the three #180 npm packages.
- CHANGELOG.md has a 2.13.0 section dated 2026-12-09 above 2.12.0, with an empty Unreleased section above it.
- After the tag, gh release view v2.13.0 shows the Windows and macOS installers and the auto-update files (msi, setup.exe, dmg, app.zip, app.tar.gz, .sig files, latest.json).

## Steps
- [x] 1. **Bump to 2.13.0, fold Dependabot #180 and #181, lockfiles, CHANGELOG** Files: Cargo.toml, src-tauri/Cargo.toml, src-tauri/mnemo2-app/Cargo.toml, src-tauri/tauri.conf.json, src-tauri/mnemo2-app/tauri.conf.json, package.json, mnemo2/package.json, mnemo2/plugin/.claude-plugin/plugin.json, Cargo.lock, package-lock.json, CHANGELOG.md. Do exactly the dependency updates, version bump, lockfile refresh and CHANGELOG section the plan context describes, in that order. Change no other version or dependency; in particular leave tauri, wry, tao and every @tauri-apps package where they are. Traps: a bare `cargo update` or `npm update` moves dozens of packages, so use only the targeted commands; if `npm install` rewrites unrelated lock entries, revert package-lock.json and redo it with `npm install --package-lock-only` after editing mnemo2/package.json by hand. Check: `git diff --stat` shows only those 11 files; the Cargo.lock diff touches only serde_json and the mnemo, mnemo-app and mnemo2-app versions; the package-lock.json diff touches only the three #180 packages and the root and mnemo2 version fields; `cargo build --workspace`, `cargo test --test integration cargo_lock_keeps`, `npm run check --workspace mnemo2` and `npm test --workspace mnemo2` pass. Commit as "release: 2.13.0".
- [x] 2. **Tag v2.13.0 on merged main** (no-code research marker: lead-only release step) Files: .github/workflows/build.yml (read only; it builds and publishes the release). Open the release PR from the lead branch into main with auto-merge, and after it merges push the annotated tag v2.13.0 on main. Confirm with gh release view v2.13.0 that the workflow published the installers and auto-update files.

## Decisions
- 2026-12-09: no spec impact: A version bump, two patch-level dependency updates and a changelog section; no behaviour changes.

## Progress
- 2026-12-09 step 1 done: step 1 merged: release2130 (release2130) on deepseek-flash, merge commit 02561886; review: Pass. Exactly the 11 release files. All eight manifests are at 2.13.0. Cargo.lock moves only the mnemo, mnemo-app and mnemo2-app versions plus serde_json 1.0.155, with the same checksum as Dependabot #181. package-lock.json moves only the root and mnemo2 versions plus the three #180 packages, with integrities matching #180. The CHANGELOG 2.13.0 section is dated 2026-12-09 under an empty Unreleased.
- 2026-12-09 step 2 done: v2.13.0 annotated tag on main 6f3b86db (PR #182 merged). Build run 48407997269 is green (windows, macos, examples, release). The release is published with the msi, setup.exe, dmg, app.zip, app.tar.gz, the .sig files and latest.json (version 2.13.0).

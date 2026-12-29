# Plan: Release v2.15.0: close gates for the lead check and closing verification, watcher keeps Rust's incremental cache

## Goal
Mnemo 2.15.0 is ready to tag: every version manifest says 2.15.0, the minor and patch Dependabot updates (#203, #204, #205, #195, #196) are folded in, the lockfiles follow, and CHANGELOG.md has the 2.15.0 section.

## Kind
implementation

## Context
The user asked on 2026-12-29 to push, merge and run a GitHub release once the close-gate work (plan 46d0c91a) was done. In this repo a release is: land a version bump through a PR into main (main is PR-only), then push an annotated v* tag on merged main; .github/workflows/build.yml then builds the Mnemo2 installers and publishes the GitHub release (HOW record "cut a Mnemo release with the security and Dependabot fixes folded in"). It ships everything merged since v2.14.0 (2026-12-18): plans 46d0c91a (close gates), b670dcdc (watcher fix) and 4b97812c (band waiting-plans line), plus the README diagrams.

GitHub check, done by the lead on 2026-12-29: no open Dependabot, code-scanning or secret-scanning alerts. Eight Dependabot PRs are open. Five are folded in here with targeted updates (never by merging their branches). Three stay open on purpose because each can change behaviour and needs its own work: #201 typescript 6 -> 7, #200 fastembed 7 -> 8, #202 tree-sitter-c-sharp 0.24 -> 0.25.

Dependency updates, exactly these:
- #204, Cargo.lock only. Run one command per crate: `cargo update -p tokio --precise 1.55.0`, `cargo update -p similar --precise 3.3.0`, `cargo update -p thiserror --precise 2.0.24`, `cargo update -p uuid --precise 1.30.0`, `cargo update -p notify --precise 9.0.1`, `cargo update -p tree-sitter --precise 0.27.3`, `cargo update -p libc --precise 0.2.192`, `cargo update -p tauri-build --precise 2.8.1`. Expected Cargo.lock change beyond these eight (it is what Dependabot's own lock shows): thiserror-impl 2.0.24, mio 1.2.6, tauri-utils 2.11.1, and bs58, ref-cast, ref-cast-impl and schemars 0.9.0 removed. If a `-p` name is ambiguous (two versions in the lock), use `-p name@oldversion`. Nothing else in Cargo.lock may move. No Cargo.toml changes.
- #205, mnemo2/package.json: @lucide/svelte ^1.96.0, dompurify ^3.5.2, highlight.js ^11.13.0, markdown-it ^15.2.1, @sveltejs/vite-plugin-svelte ^7.4.0, @tauri-apps/cli ^2.13.1, jsdom 31.3.0 (exact, as today), svelte ^5.63.0, svelte-check ^4.8.2, vite ^8.4.6. The root package.json `overrides` pins jsdom to "31.2.0"; set it to "31.3.0" too, or npm refuses the install. Edit both package.json files, then run `npm install` at the repo root so package-lock.json follows.
- #203, .github/workflows/build.yml line 366: `softprops/action-gh-release@88b783939ccdbabad21b9a37510aed7fad5f2e60 # v3` becomes `softprops/action-gh-release@4b16ca36ffa01f3b44351ceb81325d21f48602d5 # v3`.
- #195 and #196, .github/workflows/codeql.yml lines 56 and 61: `github/codeql-action/init@819595899d1cfe1cc8699600736abce75d59edb3 # v4` and `.../analyze@819595899d1cfe1cc8699600736abce75d59edb3 # v4` both become `@536ab0cf61cdc964bbc218ac93b5274e7c297b2c # v4`. Keep the trailing `# vN` comments unchanged.

Version files, eight manifests, 2.14.0 -> 2.15.0:
- Cargo.toml, src-tauri/Cargo.toml, src-tauri/mnemo2-app/Cargo.toml
- src-tauri/tauri.conf.json, src-tauri/mnemo2-app/tauri.conf.json
- package.json, mnemo2/package.json, mnemo2/plugin/.claude-plugin/plugin.json

Lockfiles after the bump:
- Cargo.lock: `cargo update --workspace` must change only the mnemo, mnemo-app and mnemo2-app versions on top of the #204 changes. If it changes anything else, revert and use `cargo update -p mnemo -p mnemo-app -p mnemo2-app`. Cargo.lock keeps wry path-sourced and has no `[[patch.unused]]` (guard: `cargo test --test integration cargo_lock_keeps`).
- package-lock.json: beyond the #205 packages and their transitive versions, only the root and mnemo2 version fields change (`npm install --package-lock-only`).

CHANGELOG.md: turn `## [Unreleased]` into `## [2.15.0] — 2026-12-29`, keep an empty `## [Unreleased]` above it, and write a one-line summary plus ### Added / ### Changed / ### Fixed groups in the style of the 2.14.0 section (bold lead-in on the main bullets, user-facing wording). Use this content, worded as written:

Summary line: A plan now closes only after a full check run on all its merges and the lead's recorded end-to-end verification, and Rust builds on Windows keep their incremental cache while Mnemo watches the code.

### Added
- **Close gates.** A plan closes only after a passing lead check whose tip holds all of its merges (every worker and lead command in `.coding/checks.toml`, none skipped) and, while Claude Code leads, the lead's recorded closing verification. `plan_step_done` takes `closing_verification` (at least 40 characters; `step` is then optional): what the lead exercised end to end and what it saw. A later merge or revert makes either record stale. Research plans, plans that merged only Markdown or nothing, and projects with no lead-check command are exempt. Each refusal names what is missing and the call that supplies it, and the review report ends with a `## Close gates` section.
- Mnemo records every passing lead check on each open plan it covers and closes the finished ones, and starts the lead check itself after the merge that leaves a plan waiting only on it.
- **Diagrams in the README.** "How a task flows" shows the software factory at a glance, the detailed flow, and a table of the eleven gates: who runs each one, and whether a failure goes back to the same worker or a new one.

### Changed
- The Mnemo band in Claude Code lists only running work. Plans waiting on the lead collapse into one "◆ N plans waiting" line (mnemo-workers 0.4.0), and the lead summary reports `waiting_plans`.
- Dependencies: tokio 1.55.0, uuid 1.30.0, similar 3.3.0, thiserror 2.0.24, notify 9.0.1, tree-sitter 0.27.3, libc 0.2.192, tauri-build 2.8.1, svelte 5.63.0, vite 8.4.6, @sveltejs/vite-plugin-svelte 7.4.0, svelte-check 4.8.2, @lucide/svelte 1.96.0, dompurify 3.5.2, highlight.js 11.13.0, markdown-it 15.2.1, jsdom 31.3.0, @tauri-apps/cli 2.13.1, softprops/action-gh-release 3.1.1 and codeql-action 4.39.7.

### Fixed
- On Windows the code-graph watcher no longer opens newly created files. Opening them stopped the Rust compiler from saving its incremental cache, so every build started cold.

Verification (run exactly as written, in the checkout root):
- `git grep -n "2\.14\.0" -- Cargo.toml src-tauri/Cargo.toml src-tauri/mnemo2-app/Cargo.toml src-tauri/tauri.conf.json src-tauri/mnemo2-app/tauri.conf.json package.json mnemo2/package.json mnemo2/plugin/.claude-plugin/plugin.json` finds no version field still at 2.14.0.
- `cargo test --test integration cargo_lock_keeps` and `cargo test --test integration ci_workflow` pass.
- `npm ci` succeeds at the root, then `npx --no-install tauri --version` in src-tauri/mnemo2-app prints tauri-cli 2.13.1.
- `cargo test --workspace --no-fail-fast`, `cargo clippy --workspace --all-targets`, `npm test --workspace mnemo2` and `npm run check --workspace mnemo2` pass (Mnemo runs these at the tip; the lead runs the lead check).

## Acceptance scenarios
- All eight manifests say 2.15.0, and Cargo.lock / package-lock.json change only those versions plus the #204 and #205 packages and their transitive versions.
- The three workflow action pins match Dependabot #203, #195 and #196, with their `# vN` comments kept.
- CHANGELOG.md has a 2.15.0 section dated 2026-12-29 above 2.14.0, with an empty Unreleased section above it.
- After the tag, gh release view v2.15.0 shows the Windows and macOS installers and the auto-update files (msi, setup.exe, dmg, app.zip, app.tar.gz, .sig files, latest.json).

## Steps
- [x] 1. **Bump to 2.15.0, fold Dependabot #203 #204 #205 #195 #196, lockfiles, CHANGELOG** Files: Cargo.toml, src-tauri/Cargo.toml, src-tauri/mnemo2-app/Cargo.toml, src-tauri/tauri.conf.json, src-tauri/mnemo2-app/tauri.conf.json, package.json, mnemo2/package.json, mnemo2/plugin/.claude-plugin/plugin.json, Cargo.lock, package-lock.json, .github/workflows/build.yml, .github/workflows/codeql.yml, CHANGELOG.md. Do exactly the dependency updates, the version bump, the lockfile refresh and the CHANGELOG section the context lists, and nothing else: no other dependency moves, no code changes, no README or docs changes. Rules: the five Dependabot updates are applied by editing and by `cargo update -p ... --precise` / `npm install`, never by merging their branches; the trailing `# vN` comments on the action pins stay; jsdom stays an exact pin in both package.json files. Traps: npm refuses the install while the root `overrides` still pins jsdom 31.2.0; a `cargo update -p` that names a crate with two versions in the lock needs `name@version`; a stale node_modules reports the old tauri CLI, so run `npm ci` before `npx --no-install tauri --version`. Done: every verification command in the context passes, and `git diff --stat` against the base shows exactly the 13 files above. Commit on your branch with a message naming v2.15.0 and the five Dependabot PRs, and report the commit and the checks you ran.
- [x] 2. **Tag v2.15.0 on merged main** No-code research marker: lead-only release step. Files: .github/workflows/build.yml (read only; it builds and publishes the release). The lead runs `gh workflow run build.yml --ref wt/mnemo` and waits for its macOS tests (the real signal: "Re-run the test suite with full output" is skipped), opens the release PR from wt/mnemo into main with auto-merge, and after it merges pushes the annotated tag v2.15.0 on merged main. Done: `gh release view v2.15.0` shows the published release with the msi, setup.exe, dmg, app.zip, app.tar.gz, the .sig files and latest.json at version 2.15.0.

## Decisions
- 2026-12-29: no spec impact: A version bump, minor and patch dependency updates, two workflow action pins and a changelog section; no specified behaviour changes.

## Progress
- 2026-12-29 step 1 done: step 1 merged: release2150 (release2150) on deepseek-flash, merge commit f0bddb5c; review: Delta review after review_fix. The only change since 90b3002d is the CHANGELOG dependency line, which now names markdown-it 15.2.2, the version package-lock.json resolves. Everything else is as reviewed at 90b3002d: 13 release files, eight manifests at 2.15.0, Cargo.lock identical to Dependabot #204's apart from the workspace versions, the #205 packages in package-lock.json, and the three action pins. No open findings.
- 2026-12-29 lead check passed at f0bddb5c with 1 merge(s) of this plan in it
- 2026-12-29 closing verification recorded: I exercised the release end to end on the merged tree. PR #206 merged into main as 48bb5dd2, and its Cargo.toml says 2.15.0. build.yml on main (run 52519144011) passed windows, examples and macos; on …
- 2026-12-29 step 2 done: v2.15.0 annotated tag on main 48bb5dd2 (PR #206 merged). Tag build run 52527922841 is green on its second attempt (the first lost its macOS runner to capacity), and the release is published as Latest.

# Plan: Fold the open Dependabot PRs #173–#177 into PR #178, holding back the tauri 2.13 line

## Goal
PR #178 (wt/mnemo → main) also carries every open Dependabot update that can land with the vendored wry 0.57.2. Those are setup-node 7.2.0, action-gh-release 3.0.5, windows-sys 0.101, which 8.0.7, sha2 0.11.3, and six npm minor updates. The tauri 2.13 line (tauri-plugin-dialog 2.9, tauri-build 2.8, @tauri-apps/api 2.13, @tauri-apps/cli 2.13) waits, because it needs a re-vendored wry 0.58.

## Kind
implementation

## Context
WHY. On 2026-12-09 the user asked that PR #178 ("A set of workflow improvements and optimizations", wt/mnemo → main) be clean and fold in everything open on GitHub, as the 2.11.0 release did (plan 2ca9e3ae). Five Dependabot PRs are open. Each branch is based on origin/main 1ab81097, and wt/mnemo already contains main.
- #173 actions/setup-node 7.1.0 → 7.2.0 (.github/workflows/build.yml, ci.yml). CI is green.
- #174 softprops/action-gh-release 3.0.4 → 3.0.5 (build.yml). CI is green.
- #175 the npm-minor-patch group (mnemo2/package.json, package-lock.json): @lucide/svelte 1.82.0→1.87.0, @tauri-apps/api 2.12.5→2.13.0, dompurify 3.5.0→3.5.1, @sveltejs/vite-plugin-svelte 7.3.2→7.3.3, @tauri-apps/cli 2.12.6→2.13.0, svelte 5.59.2→5.60.2, svelte-check 4.7.8→4.7.9, vite 8.4.0→8.4.1. CI is green.
- #176 the cargo-minor-patch group (Cargo.lock only): which 8.0.6→8.0.7, sha2 0.11.1→0.11.3, tauri-plugin-dialog 2.8.4→2.9.0, tauri-build 2.7.6→2.8.0. CI is RED. The dialog/build bumps pull tauri 2.12.0→2.13.0 and wry 0.57.2→0.58.2, so the `[patch.crates-io] wry = { path = "vendor/wry" }` patch (root Cargo.toml) becomes a `[[patch.unused]]` entry. The guard test `cargo_lock_keeps_the_vendored_patches` (tests/integration/ci_workflow.rs ~919) then fails. vendor/wry is a patched 0.57.2 (WebView2 OS-account SSO and hard reload, see vendor/wry/PATCHES.md and .github/dependabot.yml ~20-40). Tauri bumps are done by hand together with a re-vendored wry; that is NOT this plan.
- #177 windows-sys 0.61.2 → 0.101.0 in Cargo.toml (~161), src-tauri/Cargo.toml (~98) and src-tauri/mnemo2-app/Cargo.toml (~30), plus Cargo.lock. CI is RED with `error[E0432]: unresolved import windows_sys::Win32::System::LibraryLoader` at src-tauri/src/watchdog.rs:637. In 0.101 that module sits behind the "Win32_System_LibraryLoader" feature, which src-tauri/Cargo.toml's windows-sys feature list does not enable (0.61 got it through feature unification).

DECISIONS.
- Fully folded PRs (#173, #174, #177) are merged in as their Dependabot branches with `git merge --no-ff`, so GitHub marks them merged when #178 lands (HOW record "land Dependabot PRs as one locally tested batch").
- Partly folded PRs (#175, #176) are NOT merged as branches. Their safe versions are applied by command, and the lead closes them afterwards with a comment.
- The tauri pair stays on 2.12: the tauri crate stays 2.12.0 and wry stays the path-sourced 0.57.2. @tauri-apps/api and @tauri-apps/cli stay on 2.12.x, because the tauri CLI refuses to build when the @tauri-apps/api major.minor differs from the tauri crate's.

CONSTRAINTS.
- Find code with Mnemo's search, search_read, graph_search and graph_context, not grep.
- Both crates have `#![deny(warnings)]`, and clippy must stay clean.
- Never edit vendor/** or .github/dependabot.yml.
- Cargo.lock must contain no `[[patch.unused]]`. tauri stays 2.12.0, tauri-runtime-wry 2.12.0, and wry 0.57.2 without a registry source line.
- jsdom stays at the ROOT of package-lock.json, pinned by the root `overrides` (31.0.1).

COMMANDS (from the worker checkout root).
- `cargo test -p mnemo --test integration cargo_lock_keeps`
- `cargo build --workspace --all-features`
- `cargo clippy --workspace --all-targets`
- `npm ci`, then `npm test --workspace mnemo2`, `npm run check --workspace mnemo2` and `npm run build:mnemo2`
- `npm ls @lucide/svelte dompurify svelte svelte-check vite @sveltejs/vite-plugin-svelte @tauri-apps/api @tauri-apps/cli --workspace mnemo2 --depth 0`
- run_checks: the .coding/checks.toml worker commands.

## Acceptance scenarios
- Cargo.lock has no [[patch.unused]] and keeps wry 0.57.2 path-sourced with tauri 2.12.0, and cargo_lock_keeps_the_vendored_patches passes
- Cargo.lock has windows-sys 0.101.x, which 8.0.7 and sha2 0.11.3, and cargo build --workspace --all-features succeeds on Windows
- npm ls shows the six npm minor updates from #175 and @tauri-apps/api and @tauri-apps/cli still on 2.12.x
- The history holds merges of the #173, #174 and #177 Dependabot branches, so GitHub marks them merged with #178

## Steps
- [x] 1. **Fold #173, #174 and #177 as merges, and #175 and #176 without their tauri 2.13 bumps.** Files: .github/workflows/build.yml, .github/workflows/ci.yml, Cargo.toml, src-tauri/Cargo.toml, src-tauri/mnemo2-app/Cargo.toml, Cargo.lock, mnemo2/package.json, package-lock.json, and only if windows-sys 0.101 forces it, Windows-only call sites under src-tauri/src/ or src/ (start with src-tauri/src/watchdog.rs ~637). Intent: everything Dependabot proposes that works with the vendored wry 0.57.2 lands on this branch, with Cargo.lock still using vendor/wry. Do it in this order, one commit or merge commit per part: 1. `git fetch origin`, then `git merge --no-ff origin/dependabot/github_actions/actions/setup-node-7.2.0` and `git merge --no-ff origin/dependabot/github_actions/softprops/action-gh-release-3.0.5`. Both merge cleanly. 2. `git merge --no-ff origin/dependabot/cargo/windows-sys-0.101.0`. Cargo.lock conflicts: run `git checkout --ours Cargo.lock`, keep the three manifests' `0.101` lines, then run `cargo check --workspace` WITHOUT --locked. That adds windows-sys 0.101.x for our crates; transitive users keep 0.61.2. Add "Win32_System_LibraryLoader" to the windows-sys feature list in src-tauri/Cargo.toml (keep the list sorted). Build with `cargo build --workspace --all-features` and `cargo clippy --workspace --all-targets`. For each further windows-sys error, first add the feature that gates the module. Change a call site only if the API itself changed, minimally. Then `git add` and `git commit` to conclude the merge. 3. #176 without the tauri line: `cargo update -p which --precise 8.0.7` and `cargo update -p sha2@0.11.1 --precise 0.11.3`. Do NOT update tauri-plugin-dialog or tauri-build, and do not merge that branch. Commit as "deps: which 8.0.7, sha2 0.11.3 (from #176; tauri 2.13 line held for the vendored wry)". 4. #175 without the tauri pair (mnemo2/package.json and package-lock.json are unchanged on this branch since main; check with `git diff --stat origin/main -- mnemo2/package.json package-lock.json`): - `git restore --source=origin/dependabot/npm_and_yarn/npm-minor-patch-d752b3f02d -- mnemo2/package.json package-lock.json`. - Hold the pair on 2.12 with `npm install -w mnemo2 @tauri-apps/api@~2.12.5` and `npm install -w mnemo2 -D @tauri-apps/cli@~2.12.6`. Keep api in dependencies and cli in devDependencies, with tilde specs so 2.13 cannot resolve. - Run `npm ci`. - Commit as "deps: npm minor updates from #175; @tauri-apps/api and cli held on 2.12 with the tauri crate". Rules: - Never edit vendor/** or .github/dependabot.yml. - Never run a bare `cargo update`. - Do not bump tauri, tauri-runtime-wry, wry, tauri-plugin-dialog or tauri-build. - jsdom stays at the root of package-lock.json. If `npm ls jsdom` shows it nested under mnemo2, follow the HOW record: `npm uninstall jsdom -w mnemo2 --package-lock-only` and reinstall it as a devDependency at the root override version. Traps: - `cargo_lock_keeps_the_vendored_patches` fails as soon as any `[[patch.unused]]` appears or wry gains a registry source. - npm rewrites caret specs to the newest match, so the tilde specs are what keep 2.12. Tests: no new tests. These must pass: - `cargo test -p mnemo --test integration cargo_lock_keeps` - `cargo build --workspace --all-features` - `cargo clippy --workspace --all-targets` - `npm test --workspace mnemo2`, `npm run check --workspace mnemo2`, `npm run build:mnemo2` - run_checks Done checklist: - Cargo.lock: which 8.0.7, sha2 0.11.3 (0.10.9 may remain), windows-sys 0.101.x, tauri 2.12.0, tauri-plugin-dialog 2.8.4, tauri-build 2.7.6, wry 0.57.2 with no source line, and no `[[patch.unused]]`. - `npm ls` shows @lucide/svelte 1.87.0, dompurify 3.5.1, @sveltejs/vite-plugin-svelte 7.3.3, svelte 5.60.2, svelte-check 4.7.9 and vite 8.4.1, with @tauri-apps/api and @tauri-apps/cli on 2.12.x. - `npx --no-install tauri --version` in src-tauri/mnemo2-app prints 2.12.x. - `git log --merges` shows the merges of the three Dependabot branches. Don't touch: vendor/**, .github/dependabot.yml, .coding/**, and every source file that windows-sys 0.101 does not force.

## Decisions
- 2026-12-09: no spec impact: Dependency and CI-pin updates plus at most a Windows feature flag; no specified behaviour changes, and none of the files is governed by a capability.
- 2026-12-09: #177 (windows-sys 0.101) is applied by hand, not merged as a branch. Workers cannot run git merge, and team_integrate would hit a Cargo.lock conflict, because wt/mnemo changed the lock since main. So #177 is closed with a comment like #175 and #176. #173 and #174 are still merged with team_integrate, so GitHub marks them merged with #178.

## Progress
- 2026-12-09 step 1 done: step 1 merged: depsFold01 (depsFold01) on deepseek-flash, merge commit ce5b5b64; review: Pass. This folds everything from the open Dependabot PRs that works with the vendored wry 0.57.2: - setup-node 7.2.0 and action-gh-release 3.0.5, merged as Dependabot's own branches; - windows-sys 0.101, with the Win32_System_LibraryLoader feature watchdog.rs needs; - which 8.0.7 and sha2 0.11.3; - six npm minor updates. The tauri 2.13 line is held: tauri, tauri-runtime-wry, tauri-build and tauri-plugin-dialog stay put, and @tauri-apps/api and cli sit on ~2.12. Cargo.lock has no [[patch.unused]], and wry stays path-sourced.

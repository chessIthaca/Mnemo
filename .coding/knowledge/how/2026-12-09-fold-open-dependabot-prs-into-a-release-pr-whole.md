+++
title = "fold open Dependabot PRs into a release PR (whole branches via team_integrate, lockfile conflicts by hand, tauri held with the vendored wry)"
supersedes = "2026-11-11-land-dependabot-prs-as-one-locally-tested-batch-2"
created = "2026-12-09"
evidence = "2026-12-09 fold of #173–#177: #173 and #174 merged via team_integrate, #175–#177 applied by hand and closed. #176's own CI failed on cargo_lock_keeps_the_vendored_patches, and #177's on an unresolved LibraryLoader import."
commit = "ce5b5b64c3a1d6c09f3b06cb2a6ad4add5a3e63c"
+++

PR CI on chessIthaca/Mnemo runs CodeQL plus a `check` job (.github/workflows/ci.yml on windows-latest: npm ci, build:mnemo2, mnemo2 vitest, workspace clippy, slow-e2e clippy, cargo test --workspace, slow-e2e suites). A red `check` on a Dependabot PR is a real build or test failure. The Cargo PRs share Cargo.lock and the npm PRs share package-lock.json, so once one merges, the rest conflict.

Folding them into the release branch (wt/mnemo → main):
1. Plan it as one step on a Mnemo worker. Workers cannot run `git merge`, so the lead merges whole Dependabot branches into the worker's branch with `team_integrate`. team_integrate takes only a LOCAL branch: run `git branch -f <name> origin/<name>` first, and delete those local branches afterwards. GitHub marks those PRs merged when the release PR merges with a merge commit.
2. A Dependabot branch whose Cargo.lock conflicts with the release branch is applied by hand instead:
   - Cargo: bump the manifests and run `cargo check --workspace` without --locked, or `cargo update -p <crate>@<old> --precise <new>`. Never a bare `cargo update`.
   - npm: `git restore --source=<dependabot branch> -- mnemo2/package.json package-lock.json`, then `npm ci`.
   Then close that PR with a comment naming what was folded and what was held.
3. Hold back anything that moves tauri past the vendored wry. tauri-plugin-* or tauri-build bumps can pull a newer tauri and wry, which makes `[patch.crates-io] wry` a `[[patch.unused]]` entry and fails `cargo_lock_keeps_the_vendored_patches`. @tauri-apps/api and @tauri-apps/cli must match the tauri crate's major.minor, because the tauri CLI refuses mismatched packages. Hold them with tilde specs (`~2.12.x`), since npm rewrites caret specs.
4. windows-sys majors gate modules behind features that 0.61 got through feature unification. An "unresolved import windows_sys::Win32::..." error means adding that module's feature to the crate's list.

jsdom (still true): keep jsdom at the ROOT of package-lock.json, pinned by the root `overrides`; vitest cannot import a nested copy. jsdom 31 resolves var(--token) and blockifies flex items, so tests that check tokens use defineTokenSentinels() from mnemo2/src/test/tokens.ts.

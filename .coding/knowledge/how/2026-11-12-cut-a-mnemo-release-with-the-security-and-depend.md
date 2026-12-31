+++
title = "cut a Mnemo release with the security and Dependabot fixes folded in"
supersedes = "2026-11-05-cut-a-mnemo-release-with-the-security-and-depend"
created = "2026-11-12"
evidence = "v2.3.0 release prep, plan 28eff481 (commit fe270f55): git grep of 2.2.0 found exactly these eight manifests after frontend/ and AboutDialog.tsx were deleted in #120; build.yml release job files dist/windows/**/*.msi|*.exe and dist/macos/**/*.dmg|*.zip."
+++

Before tagging a Mnemo release:
1. **Check GitHub for open alerts and PRs:**
   - security alerts: `gh api repos/chessIthaca/Mnemo/dependabot/alerts?state=open`, `code-scanning/alerts` and `secret-scanning/alerts`;
   - open Dependabot PRs.
2. **Fold the fixes into the lead working branch** rather than merging those PRs into main. Use targeted updates only: `cargo update -p <crate> --precise` and `npm install <pkg>@^x -w <workspace>`.
3. **Respect the dependency constraints:**
   - The workspace vendors tauri/wry (`[patch.crates-io]`), so Cargo.lock must keep no `[[patch.unused]]`. The guard is `cargo test --test integration cargo_lock_keeps`.
   - Keep @tauri-apps/plugin-* (npm) and tauri-plugin-* (crates) on the same major.minor.
4. **Bump the version.** Since Mnemo1 retired (v2.3.0 onward) it lives in eight manifests:
   - Cargo.toml, src-tauri/Cargo.toml, src-tauri/mnemo2-app/Cargo.toml;
   - src-tauri/tauri.conf.json, src-tauri/mnemo2-app/tauri.conf.json;
   - package.json, mnemo2/package.json, mnemo2/plugin/.claude-plugin/plugin.json.

   Then refresh the lockfiles:
   - `cargo update --workspace` must change only the mnemo, mnemo-app and mnemo2-app versions in Cargo.lock;
   - `npm install --package-lock-only` must change only the root and mnemo2 version fields in package-lock.json.
5. **Add a CHANGELOG.md section.**
6. **Land and tag:**
   - open a PR into main (main is PR-only) and merge it;
   - push an annotated v* tag on merged main;
   - .github/workflows/build.yml builds the Mnemo2 installers (Mnemo2_<v>_x64_en-US.msi, Mnemo2_<v>_x64-setup.exe, Mnemo2_<v>_aarch64.dmg, mnemo2.app.zip) and publishes the GitHub release.

The bump is a routine-tier Mnemo worker step, as v2.3.0's plan 28eff481 did.

Note: deepmerge (a low alert, via vite-plugin-svelte) had no fixed version in November 2026.

Amended 2026-11-14: Pre-tag CLI check: run `npm ci` at the repo root first, then `npx --no-install tauri --version` in src-tauri/mnemo2-app (expect tauri-cli 2.12.x). A local node_modules older than the lockfile has no @tauri-apps/cli and the check fails falsely with "could not determine executable to run"; build.yml always runs `npm ci`, so only the fresh install is representative. Since 2.3.0 the release is a two-step Mnemo plan (manifests+lockfiles+CHANGELOG on one worker, any doc change on another), then PR with auto-merge, then the annotated tag on merged main.

Amended 2026-12-09: The pre-tag CLI check expects the tauri-cli version that package-lock.json pins for node_modules/@tauri-apps/cli. Since 2.13.0 that is 2.13.x, on the re-vendored wry 0.58.2. A lead checkout whose node_modules predates the lock reports the old CLI (2.12.6 was seen), so run `npm ci` first. New Dependabot PRs that arrive between releases are folded in the same release step with targeted updates (`cargo update -p <crate> --precise`, `npm install <pkg>@^x -w mnemo2`). The review then compares the new Cargo.lock checksums and package-lock integrities with the Dependabot PRs' own diffs. CodeQL rust/cleartext-logging alerts on src/config/{keys,mod,keychain}.rs (logging the keychain account, i.e. the endpoint name) are false positives and do not block a release.

Amended 2026-12-18: PR CI (ci.yml) never runs macOS, so a test that only fails there first shows up in the tag build and stops the release (2.14.0: a fixture path with backslashes, which macOS does not split into folders). Before tagging, run `gh workflow run build.yml --ref <branch>` next to the PR and wait for its macOS tests. The step "Rust tests (workspace, macOS compile validation)" has continue-on-error and shows success even when tests fail: the real signal is that "Re-run the test suite with full output" is skipped. When a tag build fails before the release job, no release exists, so delete the tag and cut the same version again on the fixed main commit.

Amended 2026-12-29: The root package.json `overrides` pins jsdom to an exact version. A Dependabot jsdom bump in mnemo2/package.json therefore needs the override moved to the same version, or npm refuses the install. Dependabot's own lock then still carries a nested old jsdom; the release lock should have a single one. A pre-tag `build.yml` run whose macos job shows "cancelled" with zero steps and the annotation "The job was not acquired by Runner of type hosted even after multiple attempts" hit a macOS arm64 capacity shortage, not a test failure. Run `gh workflow run build.yml --ref main` again after the release PR merges: that tests the exact tree the tag points at. The release PR can be opened with auto-merge alongside the branch build run, because only the tag push is irreversible.

Amended 2026-12-30: The macOS "not acquired by Runner" cancel also hits the tag build itself. It is safe to rerun there: the release job is skipped while macOS is cancelled, so no release exists yet, and `gh run rerun <run id> --failed` on the tag's run (once the whole run has completed) builds macOS and then publishes. Do not delete the tag for it. A pre-tag branch run on the commit that main ends up with needs no second run after the merge, as long as `git diff origin/main <that commit>` is empty apart from .coding files. To verify the result, compare the asset list and the platforms in latest.json with the previous release; the size of latest.json varies with the release notes.

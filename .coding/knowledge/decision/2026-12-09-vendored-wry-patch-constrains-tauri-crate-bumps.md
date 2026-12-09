+++
title = "vendored wry patch constrains tauri crate bumps; re-vendor wry together with any tauri-runtime-wry wry-floor move"
supersedes = "2026-11-05-vendored-wry-patch-constrains-tauri-crate-bumps"
created = "2026-12-09"
evidence = "wry 0.57→0.58.2 re-vendor reviewed with two independent audits; tauri-runtime-wry 2.13.0 Cargo.toml declares wry = \"0.58.2\"; crates.io wry versions listed 2026-12-09; cargo_lock_keeps_the_vendored_patches and vendored_wry_is_0_58_2 pass"
sources = ["plan:9bc34d1b", "file:vendor/wry/PATCHES.md", "test:cargo_lock_keeps_the_vendored_patches", "test:vendored_wry_is_0_58_2"]
commit = "dea7b815082767a084d23565721f846d2f0727f2"
+++

Mnemo's Cargo workspace vendors `wry` via `[patch.crates-io] wry = { path = "vendor/wry" }`. vendor/wry is now upstream wry 0.58.2 + two patches (WebView2 OS-account SSO in create_environment; CDP Page.reload ignoreCache in reload()), kept at upstream's version, 0.58.2. It is not renumbered: crates.io has since published 0.57.1–0.57.4 and 0.58.0–0.58.2, so the old "+0.0.2 renumber" scheme collides. Cargo.lock tells the copy apart by its path source (no `source =` line).
Any tauri / tauri-runtime-wry bump whose wry requirement the vendored version no longer meets (a new minor, or even a patch-level floor above it) turns the patch into `[[patch.unused]]` and ships the registry wry. The guard tests/integration/ci_workflow.rs::cargo_lock_keeps_the_vendored_patches fails on that.
Procedure for a tauri minor bump:
1. Download the matching wry .crate from static.crates.io and check its SHA-256 against crates.io `version.checksum`.
2. Replace vendor/wry with it, pruning the packaging files PATCHES.md lists, as one pristine commit.
3. Re-apply both hunks verbatim (the anchors survived 0.57 → 0.58) in a second commit.
4. Run targeted `cargo update -p tauri-plugin-dialog --precise <ver>`; that alone moved tauri, tauri-runtime-wry and tauri-build in 2.13. Never run a bare `cargo update`.
5. Move @tauri-apps/api and @tauri-apps/cli to the same major.minor in the same tip. The tauri CLI refuses a major.minor mismatch with the crate, and PR CI never runs the CLI.
6. Update the version tests `vendored_wry_is_<ver>` in src-tauri/tests/wry_sso_patch.rs and wry_hard_reload_patch.rs.
7. Verify with `cargo tree --workspace -i wry` (the vendor path) and zero `patch.unused` in Cargo.lock.
8. After `npm run rebuild:mnemo2`, hand-check in the app: Browser pane SSO sign-in, hard reload, and closing/reopening the pane.
Upstream wry minors also change the Windows backend outside the patched functions (0.58: drag-drop controller lifetime, instance handle, child-webview drop), so the app smoke test matters.

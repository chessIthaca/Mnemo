+++
title = "downgrade a workspace npm dep by uninstall+reinstall, not in place — nesting quietly drops the root lock key"
created = "2026-12-09"
evidence = "Guard test failed at tests/integration/ci_workflow.rs:745 with the nested lock and passed after uninstall+reinstall; npm dedupe was a no-op; the fix moved only 13 lock keys, no versions or hashes."
sources = ["commit:8f8cd931", "test:ci_workflow::build_workflow_tauri_cli_is_declared_and_locked", "file:tests/integration/ci_workflow.rs:745"]
commit = "f1ed6e2bf28bf4f1964cbf68f6e44c0ee043d017"
+++

Editing a workspace dependency's version spec in place with `npm install -w <ws> pkg@~x.y.z` against a lock that already resolves a NEWER version at the root makes npm keep the newer root copy and add the downgraded one NESTED at `<ws>/node_modules/<pkg>`, dropping the root entry. The tree stays installable, `npm ci` stays clean and `npx --no-install <bin>` works, so only the lock-shape guard catches it: `ci_workflow::build_workflow_tauri_cli_is_declared_and_locked` failed with "package-lock.json does not lock @tauri-apps/cli with its `tauri` bin, so `npm ci` would install no `tauri` executable".

Fix: `npm uninstall -w <ws> pkg` then `npm install -w <ws> [-D] pkg@~x.y.z`. With no root copy left to conflict, npm hoists to `node_modules/<pkg>` as on main. `npm dedupe` does NOT fix it (it reports "up to date": the nested placement is considered valid); only removing and re-adding does. Verify with `^\s{4}"node_modules/<pkg>"` (root) vs `"<ws>/node_modules/<pkg>"` (nested) in package-lock.json, and keep the resulting lock diff to key moves only. Related trap: `npm ls` output does not show placement, so it stays silent about nesting.

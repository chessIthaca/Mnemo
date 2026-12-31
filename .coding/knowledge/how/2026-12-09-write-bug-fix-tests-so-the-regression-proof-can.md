+++
title = "write bug-fix tests so the regression proof can build them without the fix"
created = "2026-12-09"
evidence = "The pool-orphan fix: the inline test's call to the new orphan_pools_with_work made the proof inconclusive. After that call was removed, the proof went red at the next tip."
sources = ["test:an_orphaned_pool_left_on_its_branch_is_reclaimed_and_reused", "file:src/app/worktrees.rs"]
commit = "7e5ba234f352dd270657bb0743c9fa1847820de2"
+++

The regression proof reverse-applies only a bug fix's source hunks and keeps test files and inline #[cfg(test)] modules. It then runs `cargo test --workspace -- <name> --include-ignored`, which compiles every test target in the workspace. If any test calls a function, constant or type that the fix adds, the reverted tree fails to build with E0425, and the proof reports regression-proof-inconclusive instead of red.

How to apply:
- In a bug_fixing step's spec, tell the worker that tests reach new code only through items that already exist, meaning the public entry points the bug runs through.
- Cover a new helper through such an entry point, or through team-level tests that drive it.
- If the proof is inconclusive with E0425, remove the offending call with review_fix and run team_prove_regression again.

Amended 2026-12-31: Two more causes of an inconclusive proof, and how to waive it.

(1) A production file with a `#[cfg(test)]` item but no inline `mod tests` (for example `team/external_lead.rs`, `team/merge_train.rs`): `cfg_test_line` in `team/proof.rs` then takes that first item for the start of the test code, so source hunks below it are not reversed and still call what the reversed files lost. No change to the worker's code avoids this. Prove the test by hand: in a separate detached checkout put only the source file the regression test runs through back to the base commit, run the test (it must build and fail), then run it at the tip.

(2) The fix's own inline unit test in `mod tests` calling a new method, as written above.

Waiving: resolve `regression-proof-inconclusive` with `team_resolve_finding` `wontfix` and the hand proof as justification. Never send that finding yourself in the `findings` of a `team_review`: the review replaces the finding, its first detail line `tip <sha>` is lost, `team_merge` then keeps saying "has not been proven red at this tip", and a repeated proof does not reopen a closed finding without that line. Way out: `team_review` with the finding left out, `team_prove_regression` again, then resolve the fresh finding.

Amended 2026-12-31: Two of the problems named above are fixed in the source, and apply once the running Mnemo is rebuilt from it. (a) A lone #[cfg(test)] item or a declared `mod tests;` no longer makes the production code below it count as test code: src-tauri/src/mnemo2/team/proof.rs measures each test-only item on its own, so every production hunk is reversed. (b) A review that restates a proof finding in the lead's own words keeps the stored `tip <sha>` line, so a wontfix waives the proof at that tip, and a closed proof finding without a tip line reopens. With an older build, start the restated detail with the `tip <full commit id>` line yourself. The advice of this record still holds: a test that names a function, constant or type the fix adds stops the build of the reversed tree, and one such unit test anywhere in the same crate is enough to make the proof inconclusive, also when the named regression test itself is fine.

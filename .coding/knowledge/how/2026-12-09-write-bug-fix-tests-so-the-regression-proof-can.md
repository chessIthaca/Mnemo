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

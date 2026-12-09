+++
title = "resolve Mnemo's regression proof when it is inconclusive because the test did not build without the fix"
supersedes = "2026-12-08-check-mnemo-s-regression-proof-when-it-is-red-by"
created = "2026-12-09"
evidence = "proof.rs tests a_failing_run_that_never_ran_the_test_is_inconclusive and a_failing_run_that_ran_the_test_is_red; the automatic proof of the change itself was red with the test's own failure (the build finished), and all 49 proof.rs tests pass with --include-ignored."
sources = ["file:src-tauri/src/mnemo2/team/proof.rs", "test:a_failing_run_that_never_ran_the_test_is_inconclusive", "commit:be697efd13db30ebb31179cf7e932f56502b3e20"]
commit = "be697efd13db30ebb31179cf7e932f56502b3e20"
+++

Mnemo's automatic regression proof (src-tauri/src/mnemo2/team/proof.rs, `prove_regression` step 4) reverse-applies the change's source hunks and reruns the plan's regression test. A failing run counts as red only when its output shows the test itself ran: the [regression] table's `ran` text for cargo (`{name} ... `, which matches the FAILED line too), and the executed-test counts for vitest and node --test. A run that fails without running the test is reported as `regression-proof-inconclusive`, and its reason starts "the regression test did not run without the change's source hunks, so its failure proves nothing". Examples are a compile error, or a test that is no longer found. Before 2026-12-09 any non-zero exit counted as red, including error[E0425].

The usual cause: the regression test calls a helper the fix itself adds, such as a new private fn or a #[cfg(test)] command builder in a non-test file. The revert removes the helper, so the test module no longer compiles.

How to resolve it:
1. Read the finding's reason. If it shows `error[E…]` or "could not compile", re-check by hand:
   - Make a throwaway `git worktree add --detach <scratch> <tip>`.
   - Revert only the fix's call site there, keeping every helper.
   - Run the single test, with `CARGO_TARGET_DIR` set to the lead checkout's target to reuse dependency builds.
   - The test must fail on its own assertion.
2. Record that with team_check, naming exactly what was reverted.
3. Resolve the inconclusive finding `wontfix`, with that evidence as the written justification. This is the merge gate's only waiver.
4. Remove the scratch worktree.

When writing a step spec, prefer a regression test that drives an existing API, so the revert leaves it compilable and the automatic proof can decide by itself.

Caveat: a project whose [regression] `ran` text matches only a passing line (such as `{name} ... ok`) would see every real failure as inconclusive. Keep `ran` matching the line the runner prints for both outcomes.

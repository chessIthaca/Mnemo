+++
title = "check Mnemo's regression proof when it is red by a compile error"
created = "2026-12-08"
evidence = "The flakeCap01 proof detail showed E0425 for without_passing_test_lines and test_print_file_and_fail. A manual call-site-only revert made a_long_passing_suite_keeps_the_failure_in_the_full_output panic with \"the failure is missing from the full output: it was cut\"."
sources = ["file:src-tauri/src/mnemo2/team/proof.rs:1653", "test:a_long_passing_suite_keeps_the_failure_in_the_full_output"]
commit = "30e568762691eb72a336e17df9b18742bf5f4a5a"
status = "superseded"
+++

Mnemo's automatic regression proof (src-tauri/src/mnemo2/team/proof.rs, around the "A non-zero exit is the proof" match) reverse-applies the change's source hunks and counts ANY non-zero exit as red. That includes a build failure.

When the regression test calls a helper the fix itself adds, such as a new private fn or a #[cfg(test)] command builder in a non-test file, the revert removes the helper. The test module stops compiling (error[E0425]), and the proof still reports "red (fails without the fix)". This proves nothing about the behaviour.

How to check:
1. Read the proof check's detail in the worker's ledger record.
2. If it shows `error[E…]` / "could not compile" instead of the test's own panic, re-check by hand:
   - Make a throwaway `git worktree add --detach <scratch> <tip>`.
   - Revert only the fix's call site there, keeping every helper.
   - Run the single test, and pass `CARGO_TARGET_DIR` set to the lead checkout's target to reuse dependency builds.
   - The test must fail on its own assertion.
3. Record the result with team_check, naming exactly what was reverted.
4. Remove the scratch worktree.

When writing a step spec, prefer a regression test that drives an existing API, so the revert leaves it compilable.

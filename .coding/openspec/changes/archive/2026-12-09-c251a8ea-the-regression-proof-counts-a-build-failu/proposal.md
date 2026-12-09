Mnemo's automatic regression proof reports red only when the regression test ran and failed without the fix. A run that fails without running the test, such as a compile error after the revert or a test that is no longer found, is inconclusive, and the reason says the test did not run.

ROOT CAUSE.
- `prove_regression` (src-tauri/src/mnemo2/team/proof.rs:1524) runs the test at the tip, then reverse-applies the change's source hunks and runs it again.
- In step 4 (~1643-1667) `ShellRun::Finished { success, output }` maps `!success` straight to `RedOutcome::Red` ("A non-zero exit is the proof"). It never checks that the test itself ran.
- The tip run (step 2, ~1573-1582) and the passing branch of step 4 already ask `run.ran.proved(&output)`. That is `RanProof` (~949-976): `Text` for cargo (the [regression] table's `ran = "{name} ... "`, which matches both `test <name> ... ok` and `... FAILED`), `VitestSummary` (counts passed + failed), and `NodeSummary` (pass + fail count plus the ✔/✖ title line).
- All three count a FAILED test as having run. So asking `proved` on the failing run separates a real red (the test ran and failed) from a build or harness failure (it never ran).

THE FIX (decided).
- Step 4's mapping becomes:
  - not success AND `run.ran.proved(&output)` → `Red { output: tail }`;
  - not success and not proved → `Inconclusive { reason }`. The reason starts "the regression test did not run without the change's source hunks, so its failure proves nothing", then gives the likely cause: the build failed, often because the test calls code the change adds, or the test was not found. It ends with the output tail (`tail(&output, OUTPUT_TAIL)`).
  - success AND proved → `NotRed`, unchanged;
  - success and not proved → the existing Inconclusive, unchanged.
- Update step 4's comment and `prove_regression`'s doc to say a failing run counts only when it shows the test ran.
- Nothing else changes:
  - proving.rs's handling of an Inconclusive outcome (the `regression-proof-inconclusive` finding, which only a `wontfix` resolution with a written reason waives) stays as it is;
  - so do the tip run, the restore guard and the source-hunk split.
- Rejected: automatically reverting only a "call site". Mnemo cannot tell which hunk is the fix and which is a helper, and an honest "inconclusive" plus the lead's manual red-check (HOW record "check Mnemo's regression proof when it is red by a compile error") is enough.

REGRESSION TEST. `a_failing_run_that_never_ran_the_test_is_inconclusive`, in proof.rs `mod tests`.
- It belongs to the real-git tier like its neighbours: `#[tokio::test]` plus `#[ignore = "real-git tier: the gated git check runs it"]`. Mnemo's proof command (`cargo test --workspace -- {name} --include-ignored`) runs ignored tests.
- Model it on `a_rust_test_name_still_runs_cargo` (~2659-2719), with the same `vitest_repo` layout, `SHELL_SEAM` and `cfg_for`. The seam answers:
  - when `mnemo2/src/source.ts` is fixed: `success: true`, output `"test renders ... ok\n"`;
  - otherwise: `success: false`, output `"error[E0425]: cannot find function `helper` in this scope\nerror: could not compile `demo` (lib test) due to 1 previous error\n"`.
- It expects `RedOutcome::Inconclusive` whose reason contains "did not run without the change's source hunks".
- On today's code it fails: the outcome is `Red`, so it panics "expected Inconclusive, got Red".
- It uses only the existing `prove_regression` API, so the proof's own red check can compile it with the fix reverted.

CONSTRAINTS.
- Find code with Mnemo's search, search_read and graph_*, not grep.
- `#![deny(warnings)]`, and clippy must stay clean.
- Every existing test that expects `Red` must keep passing WITHOUT weakening its assertion. They are all real-git tier: a_vitest_title_runs_with_vitest_from_its_package ~2576, a_vitest_title_with_regex_characters_is_escaped_and_anchored ~2622, a_rust_test_name_still_runs_cargo ~2661, a_node_test_title_runs_with_node_test ~2774, a_vitest_file_keeps_the_vitest_runner ~2873, prove_regression_red_on_real_repo ~3148, prove_regression_mixed_file_reverts_only_source ~3365 and crlf_repo_proves_red ~3398. If a seam's failing output lacks what `ran` looks for, make the seam print what the real runner prints for a failed test, never relax the expectation.
- The worker's checks.toml commands skip ignored tests, so step 1 must also run the real-git tier of proof.rs (command below).

COMMANDS.
- `cargo test -p mnemo-app --features mnemo2 --lib -- mnemo2::team::proof --include-ignored` (needs git and node/npx for the vitest and node tests, as today)
- The full checks.toml worker commands.

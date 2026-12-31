The regression proof reverses every production line of a bug fix and keeps every test line, also in files that hold a lone `#[cfg(test)]` item and no inline test module. A proof finding never loses the tip it belongs to, so a waived proof can pass the merge gate.

**Why.** For a bug fix, Mnemo proves that the plan's regression test fails without the fix: `prove_regression` in `src-tauri/src/mnemo2/team/proof.rs` builds a patch of the change's source hunks with `source_hunks_patch`, reverses it in the worker's checkout and runs the test again. On 2026-12-30 that proof ended "inconclusive" three times for a fix whose test did fail without the fix (shown by hand), and the lead had to waive the gate.

**Root cause (read in the code).** `cfg_test_line` (proof.rs, about line 340) returns one line, and `keep_hunk` counts every hunk at or below that line as test code. Two inputs give a wrong line:
- A file with no inline test module: the fallback `.or_else(|| lines.iter().position(is_cfg))` takes the first `#[cfg(test)]` of any kind, for example a test-only method (`team/external_lead.rs`, about line 583) or a test-only function (`team/merge_train.rs`, about line 88).
- A file whose first test module is only declared: `#[cfg(test)]` + `mod tests;` near the top (`src/provider/openai.rs` line 39, `src-tauri/src/mnemo2/mod.rs` line 204) matches `starts_with("mod ")` as if the module's body followed.

Every production hunk below that line is then left in the tree while the other files are reversed. The kept code calls what the reversed files lost, the build fails, and the proof is inconclusive. 13 files of this repository are affected today.

**Who else depends on it (checked).** `cfg_test_line` has one caller, `source_hunks_patch`; that has one production caller, `prove_regression`. The mutation run passes the whole diff to the tool, and the review-lane size count (`phase3.rs`) goes by file path only. Neither uses the fallback.

**Regression test.** `a_fix_below_a_test_only_method_stays_in_the_source_patch`, in the inline `mod tests` of `src-tauri/src/mnemo2/team/proof.rs`. It feeds `source_hunks_patch` a file with a test-only method in the middle and no test module, and a diff that changes a production line below that method. On today's code the changed line is missing from the patch, so the assertion fails.

**The second case: decided, in scope, as step 2.** `team_review` replaces the worker's finding list with the lead's. When the lead's list names `regression-proof-inconclusive`, the stored detail with its first line `tip <sha>` is replaced by the lead's text. `merge_inputs` in `proving.rs` then finds no tip, so a `wontfix` waives nothing, and `reopen_closed` leaves a closed finding without a tip closed for ever: the merge is stuck. It is small (about 15 production lines in `review.rs` and `proving.rs`), shares no file with step 1 and belongs to the same symptom, a bug fix that cannot pass the proof gate. So it is a second step of this plan.

**Constraints.**
- Tests MUST NOT name a function, constant or type this fix adds: the proof reverses the fix and compiles the tests against the old code. Tests go through `source_hunks_patch`, `TeamRuntime::review`, `resolve_finding` and `reopen_closed`, which exist today.
- `#![deny(warnings)]` holds in every crate; no new `#[allow]`.
- Every test in `src-tauri/src/mnemo2/team` opens its body with the one-line wrapper `crate::mnemo2::test_budget::within_budget_sync("<test name>", move || {` (async: `within_budget("<test name>", async move {`), with the name on that same line. A policy test checks it.
- No version number and no `.coding` file changes.

**Verification.** Narrow: `cargo test -p mnemo-app --features mnemo2 --lib mnemo2::team::proof -- --include-ignored` and `cargo test -p mnemo-app --features mnemo2 --lib mnemo2::team::tests::proof_tests -- --include-ignored`. Full: `cargo test --workspace --no-fail-fast` and `cargo clippy --workspace --all-targets`.

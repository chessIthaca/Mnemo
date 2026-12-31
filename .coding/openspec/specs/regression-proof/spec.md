# Regression proof

## Purpose
What a change must be able to show before it is called done: the regression test a defect fix carries and the red check that proves it fails without the fix, the check runs a review relies on being recorded against the exact tip, how a flaky failure is told apart from a real one, the mutation run and the post-merge sweep, the warning-free build that makes a green run mean what it says, and the source ratchets in tests/integration/policy.rs that hold rules no behaviour test can observe, such as syncing a temp before it replaces a live file. `check-runs` owns how a command is executed, `review-findings` owns what a review records and `merge-gate` owns the merge decision; this capability owns what a test proves, where that proof is kept, and the policy ratchets that guard the code itself.

## Requirements

### Requirement: A defect fix carries a test that fails without the fix
A defect fix SHALL ship with a regression test that reproduces the defect. When a plan names that test, Mnemo SHALL run a red check against the worker's own tip: reverse the change's source hunks in the worker's warm checkout, keep the change's test hunks applied, run the named test, and require it to fail without the source hunks. The failing run SHALL count as red only when its output shows the named test itself ran; a run that fails without running it, because the build fails once the source hunks are gone or the test is no longer found, SHALL be inconclusive, and the reason SHALL say that the test did not run. A test that still passes SHALL NOT be recorded as proof, and a tip whose named test has not been shown red SHALL NOT report regression proof. The checkout SHALL be restored to the tip after the check.

**Why:** A test that passes before the fix proves nothing about the fix: it may exercise the wrong behaviour, or the defect may still be there behind it. Reversing only the change's source hunks removes the fix while leaving the test in place, so the red run measures whether the test catches this defect. Running the check in the worker's own warm checkout keeps the build cache warm, and anchoring it to the tip means the evidence is about the exact code that will be merged. A failure only counts when the test actually ran. On 2026-12-08 a test that called helpers the fix added stopped compiling once the source hunks were reversed, and the bare non-zero exit was recorded as red although the test never ran. Reverting only the fix's call site automatically was rejected, because Mnemo cannot tell a fix hunk from a helper; an honest inconclusive result that the lead resolves with a manual red check is enough.

**Decisions:**
- Only source hunks are reversed. A hunk in a test file always stays applied; a hunk in a Rust source file is sorted by the item-by-item requirement of this spec, which reverses a hunk that mixes source and test lines whole. `git reset --hard <tip>` restores the checkout when a reversal cannot be cleanly undone (src-tauri/src/mnemo2/team/proof.rs:5-20).
- When the faithful red check would require mutating a large or costly artifact (for example regenerating `Cargo.lock`), the check MAY run against a gitignored doctored copy under `.coding/tmp/redcheck/` swapped in by a temporary uncommitted pointer edit, with the deviation and its evidence in the commit message (agent.md, codified 2026-09-30 with plan ad7e2311; precedent plan f0758c0d).
- The same evidence that proves the test ran at the tip proves it ran without the fix: the [regression] table's `ran` text for cargo, which matches a FAILED line too, and the executed-test counts for vitest and node --test, which count failures.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · agent.md's bug-fix rule, the red check in src-tauri/src/mnemo2/team/proof.rs, and the cheaper-checks change of plan f8088ffd · [change](../../changes/archive/2026-11-29-f8088ffd-mnemo-effectiveness-cheaper-checks-flake/)
- 2026-12-09 · modified · plan c251a8ea "The regression proof counts a build failure as red" · a failing run counts as red only when it shows the regression test ran; a build failure is inconclusive · [change](../../changes/archive/2026-12-09-c251a8ea-the-regression-proof-counts-a-build-failu/)
- 2026-12-31 · modified · plan 700f965f "The regression proof takes production code below a test-only item for test code" · the decision on source hunks points to the item-by-item rule for Rust source files · [change](../../changes/archive/2026-12-31-700f965f-the-regression-proof-takes-production-cod/)

#### Scenario: A test that does not catch the defect
- **WHEN** a worker submits a defect fix whose named regression test still passes with the source hunks reversed
- **THEN** the tip carries no regression proof
- **AND** the completion and the review see that the test was not shown red

#### Scenario: A test that proves the fix
- **WHEN** the named test fails on the reversed source hunks and passes on the tip
- **THEN** the red outcome is recorded against that tip

#### Scenario: A costly artifact
- **WHEN** the faithful red check would regenerate a large or costly artifact
- **THEN** the check runs on a gitignored doctored copy under `.coding/tmp/redcheck/` swapped in by a temporary uncommitted pointer edit
- **AND** the commit message states the deviation and carries the evidence

#### Scenario: A test that cannot build without the fix
- **WHEN** the named test calls a helper the change adds
- **WHEN** the run without the source hunks fails to compile
- **THEN** the proof is inconclusive, not red
- **AND** its reason says the test did not run without the change's source hunks

### Requirement: Checks are recorded on the tip they ran on
A check run SHALL be recorded against the exact commit it ran on, and a review or merge SHALL rely only on runs recorded for the tip under judgment. A run recorded before a later commit SHALL NOT count as a passing check for that newer tip, and after a fix commit the affected check scope SHALL be re-run on the new tip.

**Why:** A check is evidence about one commit. A green run recorded two commits ago says nothing about the code being merged, and treating it as if it did is how a broken tip reaches the lead branch with a green history. Recording the tip turns "the tests passed" into a claim that can be checked, and re-running the scope after a fix keeps the claim true for the commit that actually lands.

**Decisions:**
- A `review_fix`, a worker fixer commit or a routed fixer invalidates the prior review and its checks; the affected scope is re-run before a merge may proceed (agent.md Mnemo2 team merge policy).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · agent.md's Mnemo2 team merge policy and the tip-scoped check recording of the check-run service

#### Scenario: A green run on an older tip
- **WHEN** checks passed on a commit and a fix commit then lands on top of it
- **THEN** the older run no longer counts for the new tip
- **AND** the affected check scope is re-run before the branch can merge

#### Scenario: The merged tip carries its own evidence
- **WHEN** a worker branch is proposed for merge
- **THEN** the recorded checks name the tip under review

### Requirement: One rerun separates a flake from a failure
When a test fails inside a check run, Mnemo SHALL rerun that one test exactly once. A rerun that passes SHALL be reported as flaky rather than as a pass: the run SHALL name the test and file a `Flaky test: <name>` backlog item, and the remaining commands SHALL still run. A test that fails on the rerun as well SHALL be reported as a failure, and no further rerun SHALL follow. A check run MUST NOT be retried repeatedly until it goes green.

**Why:** One-off failures on a loaded machine are real and common, and a whole-suite retry hides genuine breaks while teaching everyone to distrust a green run. One rerun answers the only question worth asking — did the same test fail twice? — and a passing rerun is recorded as flaky so the test is fixed rather than forgotten. Naming it in the backlog is what keeps the flake from being re-diagnosed from scratch every time it strikes.

**Decisions:**
- A flaky pass is recorded as flaky with the test named, never as a plain pass, and the backlog item is filed in the same run (src-tauri/src/mnemo2/team/check_activity.rs).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · HOW f3902673 and 4ffca4a9, BUG 46791b25, and the one-rerun path of the team check runner

#### Scenario: A test that fails once
- **WHEN** one test in a check run fails and passes on the single rerun
- **THEN** the run reports the test as flaky and files a backlog item naming it
- **AND** the remaining commands of the run still execute

#### Scenario: A test that really broke
- **WHEN** the same test fails on the rerun as well
- **THEN** the run reports the failure
- **AND** no further rerun follows

### Requirement: The mutation run is off by default and a sweep never blocks a merge
A mutation run SHALL happen only when it is asked for or explicitly enabled. `.coding/checks.toml` `[mutation] auto` SHALL run one after every high-risk turn when it is true; the repository sets it false, so the lead asks through `team_mutation_check`. When `.coding/checks.toml` defines a `[mutation] sweep` command, a successful merge SHALL queue exactly one background sweep, and the merge SHALL return without waiting for it. A mutation run or sweep MUST NOT block a merge, and a sweep SHALL report a surviving mutant as a "likely untested" backlog item, never as a review finding or a failed merge.

**Why:** A mutation run is the strongest evidence that a suite would catch a real fault, and it costs minutes to hours on a large crate, so paying it on every turn would dominate a plan's wall time. Request-only keeps the expense where the lead judges it worth spending; the default in this repository is off. The post-merge sweep exists because a survivor found after the fact is still worth knowing — as work to schedule, not as a reason to hold a merge hostage.

**Decisions:**
- DECISION e4ce61a1 (2026-12-02) made the mutation run request-only for cost; the code today also has `[mutation] auto` (default off) and an opt-in post-merge sweep, so the record's "request-only" wording is narrower than the machinery (src-tauri/src/mnemo2/team/proving.rs:1434-1445, src-tauri/src/mnemo2/team/mutation_sweep.rs:5-30). The code wins.
- A sweep only files a backlog item and never writes a review finding; a merge never waits for a mutation run or a sweep.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · DECISION e4ce61a1, the triggers in team/proving.rs, and team/mutation_sweep.rs; the code wins over the record's "request-only" wording

#### Scenario: Default configuration
- **WHEN** `.coding/checks.toml` has no `[mutation] auto` and no `[mutation] sweep`
- **THEN** no mutation run happens on its own
- **AND** the lead can still ask for one with `team_mutation_check`

#### Scenario: The sweep after a merge
- **WHEN** `.coding/checks.toml` defines `[mutation] sweep` and a merge succeeds
- **THEN** one background sweep is queued
- **AND** the merge returns without waiting for it
- **AND** a surviving mutant becomes a "likely untested" backlog item, not a review finding

#### Scenario: A sweep in flight
- **WHEN** a sweep is running and another worker finishes its turn
- **THEN** that worker's merge proceeds without waiting for the sweep

### Requirement: The build is warning-free and #[allow] does not grow
Each crate root SHALL set `#![deny(warnings)]`, so any compiler warning fails the build. A change MUST NOT add `#[allow(...)]` to silence a warning, and the repository test suite SHALL fail when a tracked file's `#[allow(...)]` count rises above the number recorded for it.

**Why:** Denying warnings at the crate root turns every warning into a build failure, which is what makes a green test run proof that the build is warning-free. Without it warnings accumulate quietly, and the ones that matter — a dropped `Result`, an unused `mut` — are lost among the noise. The count ratchet exists because the ban is worth nothing if the first response to a warning is an attribute: raising a count means editing the test, so the exception appears in a diff where a reviewer can see it.

**Decisions:**
- The per-file allowance counts live in `ALLOW_COUNTS` in tests/integration/policy.rs, and the failure names the file and its new count.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · agent.md's code-style rules and tests/integration/policy.rs

#### Scenario: A warning
- **WHEN** a change introduces an unused import in a crate whose root denies warnings
- **THEN** the build fails
- **AND** no check run for that tip can pass

#### Scenario: One more #[allow]
- **WHEN** a tracked file gains one more `#[allow(...)]` than `ALLOW_COUNTS` records
- **THEN** the policy test fails and names the file and the count

### Requirement: A step-boundary verify hands the model evidence, not a gate
With `[general.verify]` enabled and a non-empty test command, the harness SHALL run that command itself at each plan-step boundary — after a successful `complete_step` — and SHALL attach the run's outcome and output to the step's tool result as a note the model can read. A failing verify MUST NOT fail the step, stop the worker or block the plan, and with the setting off or the command empty the mechanism SHALL do nothing.

**Why:** The cost-saving chain wanted a cheap, independent spot check at the moment a step claims to be done, so the model learns early that its step broke something. The value is in the feedback, not in a second gate: a build lock or a flaky test at a step boundary is not something the model can fix inside that step, so failing the step for it would replace "the step is done" with an infrastructure report. The output is evidence; a human or a check run is what makes it binding.

**Decisions:**
- The verify is harness-run, not model-run: the harness executes the configured command and reports it in the step result (src/agent/step_verify.rs:5-20).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · src/agent/step_verify.rs and the cost-saving chain's verification item

#### Scenario: Verify disabled
- **WHEN** `[general.verify]` is not enabled or its command is empty
- **THEN** completing a step runs no verify command
- **AND** the step result carries no verify note

#### Scenario: A failing verify
- **WHEN** the verify command fails at a step boundary
- **THEN** the step still completes
- **AND** its result carries the failure and the command's output
- **AND** the worker keeps running

#### Scenario: A passing verify
- **WHEN** the verify command passes at a step boundary
- **THEN** the step's tool result carries the pass and the run's output

### Requirement: A temp that replaces a live file is synced before the rename
Every writer that replaces a state file by renaming a temp file over it SHALL sync the temp's data to disk before the rename, and SHALL sync the parent directory after a successful rename where the platform supports it. The policy ratchet in tests/integration/policy.rs MUST fail on a production line that writes a temp named tmp, temp, tmp_path or temp_path with fs::write, and on a production file that renames such a temp without any write_synced or sync_all call.

**Why:** A rename is journaled metadata, but the renamed file's data may still sit only in the OS cache, so after a hard reset the rename survives and the data does not, leaving a right-length file of zero bytes. This zeroed team.json on 2026-12-08, and twelve more writers had the same shape. A behaviour test cannot see a missing sync, so the rule is held by a source ratchet that fails on the pattern; a fixed list of sites was rejected because it would miss the next writer of the same shape.

**Decisions:**
- Writers that open their temp privately (mode 0o600, restricted before the bytes land) keep that code and call sync_all after the last write instead of mnemo::durable::write_synced, which would drop the mode.
- sync_parent_dir is best effort and does nothing on Windows, where NTFS journals the rename itself.

**History:**
- 2026-12-09 · added · plan 2936814b "A hard reset must not zero the remaining state files: every temp is synced before it replaces a live file" · added: every temp+rename replace writer syncs the temp first; a policy ratchet enforces it · [change](../../changes/archive/2026-12-09-2936814b-a-hard-reset-must-not-zero-the-remaining/)

#### Scenario: An unsynced temp write fails the ratchet
- **WHEN** a production file writes `fs::write(&tmp, ...)` and renames the temp over a live file
- **THEN** replace_writers_sync_their_temp_before_the_rename fails and names the file and line

#### Scenario: A synced writer passes
- **WHEN** the temp is written with mnemo::durable::write_synced, or with sync_all after its last write, before the rename
- **THEN** the ratchet passes

### Requirement: A broken Rust build cache is healed and the command retried once
When a cargo check command fails and its output shows both that rustc did not finalize an incremental compilation session directory and a link failure (an undefined symbol, or a failed linking step), the system SHALL clean every package of the checkout's own workspace, as listed by cargo metadata, in that command's own target folder, and SHALL run the same command exactly once more; the retry's result SHALL be the check's result and the command's headline SHALL say what was healed. A compile error, a test failure, a lint finding, a timeout or a non-cargo command SHALL never trigger it. A check whose retry fails the same way SHALL be recorded as failed, with a headline that names the cleaned crates and whether the build cache server was restarted. It SHALL apply to every check run and to a worker's own run_checks; a regression proof's run SHALL get the same heal and retry, and the proof SHALL judge the retry's run by its own rules, with the heal named in the outcome's text. `[heal] incremental_cache = false` in .coding/checks.toml SHALL turn it off.

**Why:** On Windows a build can leave a workspace crate's library inconsistent after rustc fails to finalize its incremental session with Access is denied; the next link fails with an undefined anon symbol. The broken libraries are in target/<profile>/deps, so deleting the incremental folder does not help, while cleaning the workspace's own crates does. The check failed as if the code were broken, the merge was refused, and the lead cleaned up by hand. Both markers are required because a plain link error is a real failure; one retry only, so a real breakage is never hidden behind repeated cleans.

**Decisions:**
- The crate list comes from cargo metadata --no-deps, never a hard-coded list, so any Rust project's checks get the heal.
- The note rides in the command's headline, which the notice, the recorded check detail and the Checks view already show, so no project changes its checks.toml.
- The setting is read from the checkout the command runs in, so a worker session's own run_checks and Mnemo's runs agree without new wiring.
- Superseded during plan ebcbdbef: "When a cargo check command fails and its output shows both that rustc did not finalize an incremental compilation session directory and a link failure (an undef…" — rejected because The drift preview showed the first text contradicted the proof rule that a failing run which never ran the named test is inconclusive, not red: a proof's retry must be judged by the proof's own rules, only a check's retry is reported as a failure.

**History:**
- 2026-12-10 · added · plan ebcbdbef "Check runs heal a broken Rust incremental cache and retry once" · check runs heal a broken incremental cache and retry once (revised during plan) · [change](../../changes/archive/2026-12-10-ebcbdbef-check-runs-heal-a-broken-rust-incremental/)

#### Scenario: A broken cache is healed
- **WHEN** a cargo test check fails with the incremental-session marker and an undefined symbol
- **THEN** every workspace package is cleaned in that command's target folder and the command runs once more
- **AND** a passing retry records the check as passed with 'healed a broken incremental cache' in its headline

#### Scenario: A plain failure is not healed
- **WHEN** a check fails with only a link error, a compile error, a test failure or a timeout
- **THEN** nothing is cleaned and the command is not retried

#### Scenario: The heal does not help
- **WHEN** a check's retry fails again with both markers
- **THEN** the check is recorded as failed, and its headline says the heal did not help, names the cleaned crates and says whether sccache was restarted

#### Scenario: The heal is switched off
- **WHEN** checks.toml has [heal] incremental_cache = false
- **THEN** a failure with both markers is reported as before

### Requirement: The red check tells test lines from source lines item by item
When the red check splits a change to a Rust file, it SHALL treat as test code the file's inline test module down to the end of the file, and each other `#[cfg(test)]` item to its last line, including a line that only declares a test module file; both start at the doc comments and attributes directly above the `#[cfg(test)]` line. Every other line SHALL count as source. A hunk SHALL stay applied only when every line it adds is test code, blank lines and comment lines aside; a hunk that adds nothing SHALL stay applied only when it was removed from inside test code. Any other hunk SHALL be reversed.

**Why:** One boundary line per file was wrong for every file without an inline test module: the first test-only method or declared test module made all production code below it count as test code. Those hunks stayed while other files were reversed, the tree no longer built, and a sound regression test ended inconclusive, so the lead had to waive the gate by hand. Dropping the boundary for such files was rejected, because a change inside a test-only helper would then be reversed and the tests that use it would not build.

**Decisions:**
- The end of a test-only item comes from tree-sitter, which the workspace already uses for the code graph; a hand-written brace counter was rejected because strings, raw strings and lifetimes make it wrong in rare files.
- The inline test module still runs to the end of the file, so a test file the parser cannot read never loses its tests.
- A hunk that mixes source and test lines is reversed whole; splitting hunks was rejected as more machinery than the case is worth.
- Blank lines and comment lines are neutral, because they never decide whether the tree builds.
- Superseded during plan 700f965f: "When the red check splits a change to a Rust file, it SHALL treat as test code the file's inline test module down to the end of the file, and each other `#[cfg(…" — rejected because The first version let a comment line above a new test-only item turn the whole hunk into source, so the item was reversed with its tests; comments never decide whether the tree builds.

**History:**
- 2026-12-31 · added · plan 700f965f "The regression proof takes production code below a test-only item for test code" · test code is measured per #[cfg(test)] item instead of from one boundary line per file (revised during plan) · [change](../../changes/archive/2026-12-31-700f965f-the-regression-proof-takes-production-cod/)

#### Scenario: A fix below a test-only method
- **WHEN** a file has a `#[cfg(test)]` method and no inline test module
- **WHEN** the change edits a production line below that method
- **THEN** the red check reverses that line

#### Scenario: A change inside a test-only method
- **WHEN** the change edits a line inside a `#[cfg(test)]` method
- **THEN** the line stays applied during the red check

#### Scenario: The first test module of a file
- **WHEN** the change appends a blank line, a comment and a new inline test module to a file
- **THEN** the whole module stays applied, so the regression test in it still runs

### Requirement: A closed proof finding stays closed only for the tip it names
When a proof ends not red or inconclusive and the worker already carries that finding closed, Mnemo SHALL reopen it with the new result unless the closed finding names the tip the proof ran at. A closed proof finding that names no tip SHALL be reopened.

**Why:** A closure describes the tip it was written for, so it must survive a rerun at that tip and must not cover a later one. A closed finding without a tip waives nothing at the merge gate, yet the old rule kept it closed for ever: the merge was refused and no rerun could bring the finding back. Treating a finding without a tip as a waiver was rejected, because it would cover commits nobody looked at.

**History:**
- 2026-12-31 · added · plan 700f965f "The regression proof takes production code below a test-only item for test code" · a closed proof finding without a tip line is reopened by the next proof · [change](../../changes/archive/2026-12-31-700f965f-the-regression-proof-takes-production-cod/)

#### Scenario: A rerun at the same tip
- **WHEN** the lead closed a proof finding that names the current tip
- **WHEN** the proof runs again at that tip with the same result
- **THEN** the finding stays closed

#### Scenario: A closed finding without a tip
- **WHEN** a closed proof finding names no tip
- **WHEN** the proof ends inconclusive again
- **THEN** the finding is open and names the tip of that proof

## History

- 2026-12-09 · plan c251a8ea "The regression proof counts a build failure as red" · modified "A defect fix carries a test that fails without the fix" — a failing run counts as red only when it shows the regression test ran; a build failure is inconclusive · [change](../../changes/archive/2026-12-09-c251a8ea-the-regression-proof-counts-a-build-failu/)
- 2026-12-09 · plan 2936814b "A hard reset must not zero the remaining state files: every temp is synced before it replaces a live file" · added "A temp that replaces a live file is synced before the rename" — added: every temp+rename replace writer syncs the temp first; a policy ratchet enforces it; Purpose: Purpose names the policy ratchets, now that the synced-temp rule joins the warning-free build there · [change](../../changes/archive/2026-12-09-2936814b-a-hard-reset-must-not-zero-the-remaining/)
- 2026-12-10 · plan ebcbdbef "Check runs heal a broken Rust incremental cache and retry once" · added "A broken Rust build cache is healed and the command retried once" — check runs heal a broken incremental cache and retry once (revised during plan) · [change](../../changes/archive/2026-12-10-ebcbdbef-check-runs-heal-a-broken-rust-incremental/)
- 2026-12-31 · plan 700f965f "The regression proof takes production code below a test-only item for test code" · added "The red check tells test lines from source lines item by item" — test code is measured per #[cfg(test)] item instead of from one boundary line per file (revised during plan); added "A closed proof finding stays closed only for the tip it names" — a closed proof finding without a tip line is reopened by the next proof; modified "A defect fix carries a test that fails without the fix" — the decision on source hunks points to the item-by-item rule for Rust source files · [change](../../changes/archive/2026-12-31-700f965f-the-regression-proof-takes-production-cod/)

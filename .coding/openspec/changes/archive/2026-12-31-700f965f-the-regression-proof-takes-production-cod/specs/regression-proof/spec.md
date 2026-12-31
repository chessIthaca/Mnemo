## ADDED Requirements

### Requirement: The red check tells test lines from source lines item by item
When the red check splits a change to a Rust file, it SHALL treat as test code the file's inline test module down to the end of the file, and each other `#[cfg(test)]` item to its last line, including a line that only declares a test module file; both start at the doc comments and attributes directly above the `#[cfg(test)]` line. Every other line SHALL count as source. A hunk SHALL stay applied only when every line it adds is test code, blank lines and comment lines aside; a hunk that adds nothing SHALL stay applied only when it was removed from inside test code. Any other hunk SHALL be reversed.

**Why:** One boundary line per file was wrong for every file without an inline test module: the first test-only method or declared test module made all production code below it count as test code. Those hunks stayed while other files were reversed, the tree no longer built, and a sound regression test ended inconclusive, so the lead had to waive the gate by hand. Dropping the boundary for such files was rejected, because a change inside a test-only helper would then be reversed and the tests that use it would not build.

**Decisions:**
- The end of a test-only item comes from tree-sitter, which the workspace already uses for the code graph; a hand-written brace counter was rejected because strings, raw strings and lifetimes make it wrong in rare files.
- The inline test module still runs to the end of the file, so a test file the parser cannot read never loses its tests.
- A hunk that mixes source and test lines is reversed whole; splitting hunks was rejected as more machinery than the case is worth.
- Blank lines and comment lines are neutral, because they never decide whether the tree builds.
- Superseded during plan 700f965f: "When the red check splits a change to a Rust file, it SHALL treat as test code the file's inline test module down to the end of the file, and each other `#[cfg(…" — rejected because The first version let a comment line above a new test-only item turn the whole hunk into source, so the item was reversed with its tests; comments never decide whether the tree builds.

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

#### Scenario: A rerun at the same tip
- **WHEN** the lead closed a proof finding that names the current tip
- **WHEN** the proof runs again at that tip with the same result
- **THEN** the finding stays closed

#### Scenario: A closed finding without a tip
- **WHEN** a closed proof finding names no tip
- **WHEN** the proof ends inconclusive again
- **THEN** the finding is open and names the tip of that proof

## MODIFIED Requirements

### Requirement: A defect fix carries a test that fails without the fix
A defect fix SHALL ship with a regression test that reproduces the defect. When a plan names that test, Mnemo SHALL run a red check against the worker's own tip: reverse the change's source hunks in the worker's warm checkout, keep the change's test hunks applied, run the named test, and require it to fail without the source hunks. The failing run SHALL count as red only when its output shows the named test itself ran; a run that fails without running it, because the build fails once the source hunks are gone or the test is no longer found, SHALL be inconclusive, and the reason SHALL say that the test did not run. A test that still passes SHALL NOT be recorded as proof, and a tip whose named test has not been shown red SHALL NOT report regression proof. The checkout SHALL be restored to the tip after the check.

**Why:** A test that passes before the fix proves nothing about the fix: it may exercise the wrong behaviour, or the defect may still be there behind it. Reversing only the change's source hunks removes the fix while leaving the test in place, so the red run measures whether the test catches this defect. Running the check in the worker's own warm checkout keeps the build cache warm, and anchoring it to the tip means the evidence is about the exact code that will be merged. A failure only counts when the test actually ran. On 2026-12-08 a test that called helpers the fix added stopped compiling once the source hunks were reversed, and the bare non-zero exit was recorded as red although the test never ran. Reverting only the fix's call site automatically was rejected, because Mnemo cannot tell a fix hunk from a helper; an honest inconclusive result that the lead resolves with a manual red check is enough.

**Decisions:**
- Only source hunks are reversed. A hunk in a test file always stays applied; a hunk in a Rust source file is sorted by the item-by-item requirement of this spec, which reverses a hunk that mixes source and test lines whole. `git reset --hard <tip>` restores the checkout when a reversal cannot be cleanly undone (src-tauri/src/mnemo2/team/proof.rs:5-20).
- When the faithful red check would require mutating a large or costly artifact (for example regenerating `Cargo.lock`), the check MAY run against a gitignored doctored copy under `.coding/tmp/redcheck/` swapped in by a temporary uncommitted pointer edit, with the deviation and its evidence in the commit message (agent.md, codified 2026-09-30 with plan ad7e2311; precedent plan f0758c0d).
- The same evidence that proves the test ran at the tip proves it ran without the fix: the [regression] table's `ran` text for cargo, which matches a FAILED line too, and the executed-test counts for vitest and node --test, which count failures.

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


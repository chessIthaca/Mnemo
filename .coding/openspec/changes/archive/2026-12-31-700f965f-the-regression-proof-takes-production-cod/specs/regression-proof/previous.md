# regression-proof: text before plan 700f965f

### Requirement: A defect fix carries a test that fails without the fix
A defect fix SHALL ship with a regression test that reproduces the defect. When a plan names that test, Mnemo SHALL run a red check against the worker's own tip: reverse the change's source hunks in the worker's warm checkout, keep the change's test hunks applied, run the named test, and require it to fail without the source hunks. The failing run SHALL count as red only when its output shows the named test itself ran; a run that fails without running it, because the build fails once the source hunks are gone or the test is no longer found, SHALL be inconclusive, and the reason SHALL say that the test did not run. A test that still passes SHALL NOT be recorded as proof, and a tip whose named test has not been shown red SHALL NOT report regression proof. The checkout SHALL be restored to the tip after the check.

**Why:** A test that passes before the fix proves nothing about the fix: it may exercise the wrong behaviour, or the defect may still be there behind it. Reversing only the change's source hunks removes the fix while leaving the test in place, so the red run measures whether the test catches this defect. Running the check in the worker's own warm checkout keeps the build cache warm, and anchoring it to the tip means the evidence is about the exact code that will be merged. A failure only counts when the test actually ran. On 2026-12-08 a test that called helpers the fix added stopped compiling once the source hunks were reversed, and the bare non-zero exit was recorded as red although the test never ran. Reverting only the fix's call site automatically was rejected, because Mnemo cannot tell a fix hunk from a helper; an honest inconclusive result that the lead resolves with a manual red check is enough.

**Decisions:**
- Only source hunks are reversed; a test file's own hunks stay applied, and `git reset --hard <tip>` restores the checkout when a reversal cannot be cleanly undone (src-tauri/src/mnemo2/team/proof.rs:5-20).
- When the faithful red check would require mutating a large or costly artifact (for example regenerating `Cargo.lock`), the check MAY run against a gitignored doctored copy under `.coding/tmp/redcheck/` swapped in by a temporary uncommitted pointer edit, with the deviation and its evidence in the commit message (agent.md, codified 2026-09-30 with plan ad7e2311; precedent plan f0758c0d).
- The same evidence that proves the test ran at the tip proves it ran without the fix: the [regression] table's `ran` text for cargo, which matches a FAILED line too, and the executed-test counts for vitest and node --test, which count failures.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · agent.md's bug-fix rule, the red check in src-tauri/src/mnemo2/team/proof.rs, and the cheaper-checks change of plan f8088ffd · [change](../../changes/archive/2026-11-29-f8088ffd-mnemo-effectiveness-cheaper-checks-flake/)
- 2026-12-09 · modified · plan c251a8ea "The regression proof counts a build failure as red" · a failing run counts as red only when it shows the regression test ran; a build failure is inconclusive · [change](../../changes/archive/2026-12-09-c251a8ea-the-regression-proof-counts-a-build-failu/)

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

# merge-gate: text before plan 95b64c9b

### Requirement: A merge train checks reviewed workers together
When a machine's check run frees after a wait and other local reviewed workers still wait for their missing checks, Mnemo SHALL put the reused train checkout on the lead tip, merge each waiting worker's tip into it in queue order, run the worker-scope checks once there — skipping the commands no member's merged files can affect, with no flake rerun — and, on a pass, record every command as passed on each member's own tip; on a failure it SHALL record nothing and let every member run alone in queue order. A worker whose tip conflicts with the train SHALL leave it and run alone next, and a remote worker SHALL never join a train.

**Why:** The machine runs one full check run at a time, so a queue of N reviewed workers used to cost N full runs even when their changes shared almost nothing. Merging the members into one throwaway checkout and running the battery once makes the queue cost one run for the ordinary case, and recording the result on each member's own tip keeps the merge gate's rule intact — the gate still sees a check that passed at the tip it merges. The two failure paths are deliberately conservative: a conflicting member leaves rather than blocking the train, and a train failure proves nothing about any single member, so nothing is recorded and the queue falls back to the runs it would have done anyway.

**Decisions:**
- A train forms only at the moment a run's turn comes after a wait in line; a run that can start at once never waits for company.
- The train checkout is `<workspace>/.worktrees/check-train`, never a `pool-<n>` name, so the pool bookkeeping never counts, reuses or trims it.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `src-tauri/src/mnemo2/team/merge_train.rs:1-101` (plan f8088ffd step 8) and the train tests in `team/tests/merge_train_tests.rs`

#### Scenario: Several workers wait for checks
- **WHEN** a run's turn comes after a wait and two more local workers wait for their missing checks
- **THEN** their tips are merged into the train checkout in queue order
- **AND** the worker-scope checks run once there

#### Scenario: The train passes
- **WHEN** the train's run passes
- **THEN** each command is recorded as passed on each member's own tip
- **AND** every member can merge

#### Scenario: The train fails
- **WHEN** the train's run fails
- **THEN** nothing is recorded on any member
- **AND** every member runs its checks alone, in queue order

#### Scenario: A member conflicts with the train
- **WHEN** a member's tip conflicts with the train checkout
- **THEN** that member leaves the train and runs alone next
- **AND** the other members stay in the train

## Section: Purpose

What must be true before a worker's branch joins the lead's local working branch, and what the merge itself does: the gates read at the merge-time tip, the merge of the exact reviewed commit with a merge commit, the branch and checkout cleanup a clean merge performs, the conflict halt, the records a merge writes and a revert keeps, and the merge train that checks several reviewed workers in one run. A merge halts on conflict and never touches `main`. `external-lead` owns the integrate path that brings a branch into a worker; `regression-proof` owns the proof that the regression test is red at the merged tip; `review-findings` owns how the review and its findings are written down; `check-runs` owns how a check run is scheduled and executed; `agent-workers` owns the worktree pool and its placement that a merge releases.

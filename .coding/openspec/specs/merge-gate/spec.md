# Merge gate

## Purpose
What must be true before a worker's branch joins the lead's local working branch, and what the merge itself does: the gates read at the merge-time tip, including the spec gates (spec files change only through a plan's declared spec changes, and a plan that declared no spec impact needs a written spec_impact_reason when its diff shows specified behaviour), the merge of the exact reviewed commit with a merge commit, the branch and checkout cleanup a clean merge performs, the conflict halt, the records a merge writes and a revert keeps, and the merge train that checks several reviewed workers in one run. A merge halts on conflict and never touches `main`. `external-lead` owns the integrate path that brings a branch into a worker; `regression-proof` owns the proof that the regression test is red at the merged tip; `review-findings` owns how the review and its findings are written down; `check-runs` owns how a check run is scheduled and executed; `agent-workers` owns the worktree pool and its placement that a merge releases.

## Requirements

### Requirement: A merge happens only on the reviewed, checked tip
`team_merge` SHALL refuse a worker unless, at the tip being merged: the worker is `in_review` and idle; the review is recorded at that tip and carries the structured evidence its lane requires; every finding is closed as fixed or `wontfix` with a written reason; at least one check is recorded and every recorded check passed at that tip; a bug fix's regression test is proven red at that tip (or the proof is waived by a resolved `wontfix` finding); and, for `review_risk: "high"`, a completed read-only audit is linked to the same tip with the lead's written adjudication. When the only unmet condition is a check run or regression proof still running for that tip, `team_merge` SHALL queue the merge instead of refusing it, as the queued-merge requirement describes. The lead's checkout SHALL be clean apart from its own bookkeeping (temp files of bookkeeping writes included) and the lead idle, an audit worker SHALL be refused in every state, and a remote worker whose node holds uncommitted changes SHALL be refused before the merge.

**Why:** A worker's branch is where a plan step's evidence lives, so the gate is the one place that decides the evidence is about the commit that will actually land. Every condition answers a failure that shipped before it existed. The queued exception does not weaken the gate: a queued merge runs the same validation once the run finishes, and only saves the lead a retry loop. Bookkeeping is no reason to refuse because Mnemo commits it itself before the merge, and a temp file it leaves out is about to be renamed away.

**Decisions:**
- The gate is evaluated inside the merge lock, so a tip that grows between validation and the Git call cannot be merged; a failed merge re-decides lightness for the exact tip (the same lane the review used).
- A legacy review without structured evidence is refused and must be re-taken; the record format is not silently upgraded.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `validate_merge` in `src-tauri/src/mnemo2/team/merge.rs:248-314`, `validate_review_evidence`/`validate_findings` in `src-tauri/src/mnemo2/phase3.rs`, and `validate_audit_linkage` in `team/audit.rs`; plan 7f1db4c0 (the audit finishes before the merge lock)
- 2026-12-06 · modified · plan 55ffe93e "Lead round trips: follow waiter, queued merges, self-registering agents, auto bookkeeping, team_integrate at the moment of need, short replies" · A still-running check run or regression proof queues the merge instead of refusing it. · [change](../../changes/archive/2026-12-06-55ffe93e-lead-round-trips-follow-waiter-queued-mer/)
- 2026-12-29 · modified · plan 3e5baae1 "Bookkeeping commit survives a path that vanishes between status and stage" · says that the lead's own bookkeeping and its temp files do not make the lead checkout unclean · [change](../../changes/archive/2026-12-29-3e5baae1-bookkeeping-commit-survives-a-path-that-v/)

#### Scenario: An open finding
- **WHEN** a worker's review has one finding still open
- **THEN** the merge is refused
- **AND** the refusal names the finding

#### Scenario: A check from an earlier tip
- **WHEN** a worker's only passing check was recorded at an older tip and no check run is running for the current tip
- **THEN** the merge is refused
- **AND** the refusal says the check has not passed on the merge-time tip

#### Scenario: A check run still running
- **WHEN** the only unmet condition is a check run still running for the tip
- **THEN** team_merge answers queued and merges when the run passes

#### Scenario: High-risk work without an audit
- **WHEN** a worker is review_risk high and its review links no completed audit at the same tip
- **THEN** the merge is refused

#### Scenario: An audit worker
- **WHEN** the lead asks to merge an audit worker
- **THEN** the merge is refused before any other gate
- **AND** the refusal says the audit is adjudicated on its implementation worker's review

#### Scenario: A stray bookkeeping temp file
- **WHEN** the only uncommitted file in the lead checkout is .coding/backlog.tmp
- **THEN** the merge is not refused for an unclean lead checkout

### Requirement: A merge lands the exact reviewed commit on the lead branch
The merge SHALL merge the reviewed commit itself — never the branch name, which can advance — into the lead's current working branch with a merge commit (`--no-ff`), using the reviewed commit as the second parent. The merge SHALL NOT push, SHALL NOT merge into `main`, and SHALL NOT be started from a lead branch the lead is editing.

**Why:** A branch name is a moving pointer: between the check of what is being merged and the Git call that merges it, a resumed agent or a stray commit can move it, and the lead would land a commit nobody reviewed. Merging the commit id makes the reviewed object and the merged object the same object. The merge commit keeps the branch's history joined to the lead branch instead of flattening it, which is what makes the second parent a durable pointer to the reviewed work after the branch is deleted. Never pushing and never touching `main` keeps landing a deliberate, separate act from merging a worker in.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `merge_tip` and `merge_no_ff` in `src-tauri/src/mnemo2/team/merge.rs:316-325`, and the `main` refusal at `merge.rs:400-404`; the Branch policy in `agent.md`

#### Scenario: The branch moved after the review
- **WHEN** a worker's branch advanced after its review and the lead merges
- **THEN** the merge is refused as stale
- **AND** the reviewed commit is not what lands

#### Scenario: The lead sits on main
- **WHEN** the lead's checkout is on `main`
- **THEN** the merge is refused
- **AND** nothing is committed anywhere

### Requirement: A conflict halts the merge and leaves nothing of the worker behind
A conflicting merge SHALL be aborted, the lead branch SHALL be left clean, and the worker SHALL move to `conflict` with the conflicting paths in its error and with its review and checks cleared, so it cannot merge again until it is re-reviewed at a new tip. A merge that fails before Git runs SHALL leave the record exactly as it was. Nothing SHALL be auto-rebased or force-resolved. The lead's own `.coding` bookkeeping commit, made before the merge attempt, SHALL stay on the lead branch when the merge conflicts.

**Why:** A conflict is a real disagreement between the two branches, and resolving it inside the merge path would land a resolution nobody reviewed. Aborting and clearing the review is the honest state: the lead branch holds nothing from the worker, only the lead's own bookkeeping committed before the attempt, and the worker has to come back through the same evidence the gate demands. A stale base is a decision for the lead, not something the merge path papers over.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · the conflict path in `src-tauri/src/mnemo2/team/merge.rs:480-530` (`merge_abort`, `require_clean_lead`, status `conflict`) and BUG 58f4b0c6; agent.md's conflict-halt rule
- 2026-12-06 · modified · plan 55ffe93e "Lead round trips: follow waiter, queued merges, self-registering agents, auto bookkeeping, team_integrate at the moment of need, short replies" · States that the pre-merge bookkeeping commit stays on a conflict. · [change](../../changes/archive/2026-12-06-55ffe93e-lead-round-trips-follow-waiter-queued-mer/)
- 2026-12-06 · renamed · plan 55ffe93e "Lead round trips: follow waiter, queued merges, self-registering agents, auto bookkeeping, team_integrate at the moment of need, short replies" · from A conflict halts the merge and leaves nothing behind · [change](../../changes/archive/2026-12-06-55ffe93e-lead-round-trips-follow-waiter-queued-mer/)

#### Scenario: Two branches disagree
- **WHEN** the merge hits a conflict
- **THEN** the merge is aborted and the lead branch is clean
- **AND** the worker's status is conflict with the paths in its error

#### Scenario: Merging a conflicted worker again
- **WHEN** the lead merges a conflict worker without a new review
- **THEN** the merge is refused

### Requirement: A clean merge releases the branch and the checkout
After a clean merge the worker SHALL read `merged` with a merge record built from the lead checkout (the merged commit and the target branch). When the checkout no longer holds the branch and no other worker shares it, the merge SHALL delete the merged branch, and a branch delete that fails SHALL be recorded on the worker rather than failing the merge. A checkout removal that Git would not let go SHALL be retried at every later merge and whenever Mnemo starts, and a removal that still fails SHALL leave the record as it was.

**Why:** The merge commit keeps the tip as its second parent, so the branch adds nothing once it landed and leaving it behind is how a repository fills with dead branches. The delete is deferred to the point where the checkout has released it because Git refuses to delete a branch a worktree is on; a failure there is cleanup work, not a failed merge, so it is recorded and retried instead of being run back into the gate. The Windows case is why the retry exists at all: a shell with its working folder inside the checkout holds the folder past the merge, and the next merge or the next start is when it is free.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `delete_merged_branch`/`sweep_merged_branches`/`retry_checkout_cleanups_locked` in `src-tauri/src/mnemo2/team/merge.rs:600-700`, and `cleanup_agent_worktree` in the same file; PLAN 00709453 and DECISION 3f91efd8 (a merged worker's branch is deleted), BUGs 53241a4c and 972b3f34 (the retry at merge and at app start)

#### Scenario: A clean merge
- **WHEN** a worker merges cleanly
- **THEN** its status is `merged` with the merge commit and target branch recorded
- **AND** its branch is deleted

#### Scenario: A shell holds the checkout
- **WHEN** the checkout cannot be removed at merge time
- **THEN** the merge still lands and the worker's error records the cleanup to retry
- **AND** the next merge or app start retries the removal

#### Scenario: A shared branch
- **WHEN** another worker still records the same branch
- **THEN** the branch is not deleted

### Requirement: A merge writes its bookkeeping and a revert keeps it
A merge SHALL write its records with the merge: the worker's merge record (commit, target branch, revert field), the step's landed evidence as the ledger reads it, and — for a routed worker — its dispatch-routing outcome row. A revert SHALL refuse a merge that was already reverted, refuse a lead branch that is not the merge's recorded target or is `main`, record the revert commit on the merge record, and keep the original merge record visible.

**Why:** The merge record is what later surfaces use to answer "what landed and where", and the dispatch-routing row is the training signal a routing decision is judged by; both are written from the merge, so neither can be reconstructed later from a status. A revert that deleted the merge record would erase the fact that work had landed and been taken back, which is exactly the history a plan needs at closing time. Recording the revert on the same record keeps every question answerable from one object: what landed, where, and whether it is still there.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · the merge record bookkeeping in `src-tauri/src/mnemo2/team/merge.rs:531-653`, the revert path at `merge.rs:794-900`, and `merged()` in `src-tauri/src/mnemo2/ledger.rs:52-58`; BUG 26393595 (a revert must not hide the merge)

#### Scenario: A merge lands
- **WHEN** a worker merges cleanly
- **THEN** its record carries the merge commit and target branch
- **AND** the step counts as landed by the ledger's test

#### Scenario: A merge is reverted
- **WHEN** the lead reverts a merge
- **THEN** the revert commit is recorded on the same merge record
- **AND** the step no longer counts as landed

#### Scenario: Reverting twice
- **WHEN** the lead reverts a merge that was already reverted
- **THEN** the revert is refused

### Requirement: A merge train checks reviewed workers together
When a machine's check run frees after a wait and other local reviewed workers still wait for their missing checks, Mnemo SHALL put the reused train checkout on the lead tip, merge each waiting worker's tip into it in queue order, run the worker-scope checks once there — skipping the commands no member's merged files can affect, with no flake rerun — and, on a pass, record every command as passed on each member's own tip; on a failure it SHALL record nothing and let every member run alone in queue order. A worker whose tip conflicts with the train SHALL leave it and run alone next, and a remote worker SHALL never join a train.

**Why:** The machine runs one full check run at a time, so a queue of N reviewed workers used to cost N full runs even when their changes shared almost nothing. Merging the members into one throwaway checkout and running the battery once makes the queue cost one run for the ordinary case, and recording the result on each member's own tip keeps the merge gate's rule intact. A passing train satisfies only the checks gate; the review, findings and spec gates still apply to each member at its own merge.

**Decisions:**
- A train forms only at the moment a run's turn comes after a wait in line; a run that can start at once never waits for company.
- The train checkout is `<workspace>/.worktrees/check-train`, never a `pool-<n>` name, so the pool bookkeeping never counts, reuses or trims it.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `src-tauri/src/mnemo2/team/merge_train.rs:1-101` (plan f8088ffd step 8) and the train tests in `team/tests/merge_train_tests.rs`
- 2026-12-04 · modified · plan 95b64c9b "OpenSpec hygiene enforced by Mnemo: committed closes, ownership lint, spec History, revisions, drift pass, backfill" · a passing train meets each member's checks gate only; the other merge gates, the spec gates included, still apply · [change](../../changes/archive/2026-12-04-95b64c9b-openspec-hygiene-enforced-by-mnemo-commit/)

#### Scenario: Several workers wait for checks
- **WHEN** a run's turn comes after a wait and two more local workers wait for their missing checks
- **THEN** their tips are merged into the train checkout in queue order
- **AND** the worker-scope checks run once there

#### Scenario: The train passes
- **WHEN** the train's run passes
- **THEN** each command is recorded as passed on each member's own tip
- **AND** no member's merge is refused for missing checks, while its other merge gates still apply

#### Scenario: The train fails
- **WHEN** the train's run fails
- **THEN** nothing is recorded on any member
- **AND** every member runs its checks alone, in queue order

#### Scenario: A member conflicts with the train
- **WHEN** a member's tip conflicts with the train checkout
- **THEN** that member leaves the train and runs alone next
- **AND** the other members stay in the train

### Requirement: Spec files change only through a plan
team_merge SHALL refuse a worker whose diff changes .coding/openspec/specs/**/*.md unless the worker's plan step declares each touched capability with a 'Spec edit: <capability> — <note>' line; a declared edit SHALL be recorded on the plan and named in the spec's History at close.

**Why:** Hand edits to spec prose bypass the History and archive trail, which is how FactoryGame's Purpose text and tables changed silently. Declared edits keep the escape hatch for bulk prose work while every change still gets a note and a History line.

**History:**
- 2026-12-04 · added · plan 95b64c9b "OpenSpec hygiene enforced by Mnemo: committed closes, ownership lint, spec History, revisions, drift pass, backfill" · undeclared spec file edits are refused at merge · [change](../../changes/archive/2026-12-04-95b64c9b-openspec-hygiene-enforced-by-mnemo-commit/)

#### Scenario: An undeclared spec edit is refused
- **WHEN** a worker's diff edits specs/monsters/spec.md and its step has no 'Spec edit: monsters' line
- **THEN** team_merge refuses and points to plan_update spec_edits

#### Scenario: A declared edit merges and is recorded
- **WHEN** the step declares 'Spec edit: monsters — roster table updated'
- **THEN** the merge proceeds and the plan's close History names the note

### Requirement: A merge under no spec impact confirms behaviour signals
When a worker's plan declared no spec impact and its diff adds public types or fields, changes a save-format version or adds keys to configured data files, team_merge SHALL refuse until the lead gives spec_impact_reason, SHALL record that reason as a plan decision with the signals, and SHALL then merge. Files owned by no capability SHALL be named as a warning in the merge result.

**Why:** Plans declared spec_impact none and still added public types, save-format bumps and data-file keys in FactoryGame, so behaviour changed with no spec trail. Asking at merge, when the diff is known, turns a planning-time guess into a checked decision with a recorded reason.

**Decisions:**
- Test files are not signals.
- A broken config or diff read never blocks a merge; the result says the check could not run.

**History:**
- 2026-12-04 · added · plan 95b64c9b "OpenSpec hygiene enforced by Mnemo: committed closes, ownership lint, spec History, revisions, drift pass, backfill" · behaviour signals need a confirmed reason under no spec impact · [change](../../changes/archive/2026-12-04-95b64c9b-openspec-hygiene-enforced-by-mnemo-commit/)

#### Scenario: A new public type needs a reason
- **WHEN** a no-spec-impact plan's worker adds a pub struct and team_merge has no spec_impact_reason
- **THEN** the merge is refused and lists the signal

#### Scenario: The reason is recorded
- **WHEN** team_merge is retried with a spec_impact_reason
- **THEN** the plan gains a decision with the reason and the signals
- **AND** the merge proceeds

### Requirement: Mnemo commits the lead's bookkeeping before a merge
Before merging a worker, and before creating a worker's checkout at dispatch, Mnemo SHALL commit the lead checkout's uncommitted bookkeeping (.coding/plans, .coding/reviews, .coding/knowledge, .coding/openspec, .coding/laya and the backlog) as 'coding: bookkeeping', whether a change is staged or not, and MUST NOT stage or commit any other path; it SHALL never do so on main. The commit SHALL name exactly the bookkeeping paths, so that every other change the lead has staged stays staged as it was. It MUST NOT add or update the temp file of an atomic write (a name ending in .tmp), and it MUST NOT put back a bookkeeping file the lead has removed from the index and Git now ignores. When a listed path is gone by the time it is staged, Mnemo SHALL read the status again and stage what is left, with at most three attempts; any other Git error SHALL refuse the merge or dispatch with Git's own message. While a merge is in progress in the lead checkout, dirty bookkeeping SHALL refuse the dispatch before anything is staged, with a message that names the unfinished merge.

**Why:** The lead was told to commit its plan bookkeeping by hand before each merge, which cost about 100 calls and commits in FactoryGame although the clean-tree check already ignores those paths; leaving them uncommitted forever was not an option either, since a dispatched worker would not see the current plan. Background writers replace these files through a temp file while the commit runs, so a path from git status can be gone before git add, and Git then stages nothing: a dispatch was refused for a file nobody needs. A plain commit takes the whole index, so the lead's own staged work landed in a bookkeeping commit, and git add on a deletion that is already staged fails every time, which refused every dispatch and merge until the lead cleaned up by hand. Rejected: ignoring bookkeeping entirely (workers would miss plan updates), matching Git's error text (it varies and can be localized), retrying without a limit (it would hide a real fault), and unstaging and restaging the lead's files around the commit (a file staged and then edited would lose its staged version).

**Decisions:**
- A vanished path is recognized by comparing a fresh git status with the failed list, not by the error text.
- Temp files still count as bookkeeping for the clean-lead check, so a stray one never blocks a merge.
- A temp file that was committed by accident is removed by the next bookkeeping commit once it is gone from disk.
- The commit is made by path; a path that is already fully staged is never staged again.
- Git cannot commit by path during a merge, and a plain commit would conclude the lead's merge under the bookkeeping message, so an unfinished merge refuses the dispatch.

**History:**
- 2026-12-06 · added · plan 55ffe93e "Lead round trips: follow waiter, queued merges, self-registering agents, auto bookkeeping, team_integrate at the moment of need, short replies" · Mnemo commits .coding bookkeeping itself before merge and dispatch. · [change](../../changes/archive/2026-12-06-55ffe93e-lead-round-trips-follow-waiter-queued-mer/)
- 2026-12-29 · modified · plan 3e5baae1 "Bookkeeping commit survives a path that vanishes between status and stage" · temp files are left out and a path that vanishes before staging is retried instead of refusing the merge or dispatch · [change](../../changes/archive/2026-12-29-3e5baae1-bookkeeping-commit-survives-a-path-that-v/)
- 2026-12-29 · modified · plan 3167ffb8 "Bookkeeping commit takes staged deletions and leaves the lead's staged files alone" · the commit names its paths: staged deletions are committed, the lead's other staged files stay staged, and an unfinished merge refuses the dispatch · [change](../../changes/archive/2026-12-29-3167ffb8-bookkeeping-commit-takes-staged-deletions/)

#### Scenario: Only bookkeeping is dirty
- **WHEN** the lead checkout has a modified .coding/plans file and the lead calls team_merge
- **THEN** a 'coding: bookkeeping' commit precedes the merge commit

#### Scenario: Source changes stay the lead's
- **WHEN** a src file is also dirty
- **THEN** the merge is refused as before and the src file is not committed

#### Scenario: A staged source file at dispatch
- **WHEN** the lead has staged a src file and a plan file is dirty when a worker is dispatched
- **THEN** the 'coding: bookkeeping' commit holds the plan file and not the src file
- **AND** the src file is still staged

#### Scenario: A deletion that is already staged
- **WHEN** a bookkeeping file was removed with git rm before a dispatch or merge
- **THEN** the 'coding: bookkeeping' commit holds the deletion and the dispatch or merge goes on

#### Scenario: A merge is in progress
- **WHEN** a merge is unfinished in the lead checkout and bookkeeping is dirty when a worker is dispatched
- **THEN** the dispatch is refused with a message that names the merge, and nothing is staged

#### Scenario: A temp file is being written
- **WHEN** a background writer has .coding/plans/board.json.tmp on disk while the bookkeeping is committed
- **THEN** the commit holds the other bookkeeping and not the temp file

#### Scenario: A listed path vanishes before it is staged
- **WHEN** a bookkeeping file named by git status is gone when Mnemo stages it
- **THEN** Mnemo reads the status again and commits what is left
- **AND** the merge or dispatch goes on

#### Scenario: Another Git error
- **WHEN** staging fails while every listed path is still there
- **THEN** the merge or dispatch is refused with Git's own message

### Requirement: A merge waiting only on a running check run or proof is queued
When team_merge would be refused only because the worker's regression proof or a Mnemo check run for its current tip is still running, Mnemo SHALL queue the merge, answer that it is queued, run it through the same merge gate when that run finishes, and report the result or the refusal as a notice; a tip change MUST drop the queued merge with a notice.

**Why:** The lead had to poll or wait and call team_merge again after every check run or proof, one round trip per merge for nothing; queuing keeps every gate (the queued merge runs the same validation) while removing the return trip. Rejected: merging without the checks (weakens the gate).

**History:**
- 2026-12-06 · added · plan 55ffe93e "Lead round trips: follow waiter, queued merges, self-registering agents, auto bookkeeping, team_integrate at the moment of need, short replies" · team_merge queues behind a running check run or regression proof. · [change](../../changes/archive/2026-12-06-55ffe93e-lead-round-trips-follow-waiter-queued-mer/)

#### Scenario: Merge during a check run
- **WHEN** team_merge is called while the worker's check run is running
- **THEN** the answer says the merge is queued
- **AND** when the run passes, the worker is merged and the lead gets a notice

#### Scenario: A failed check
- **WHEN** the queued merge's check run fails
- **THEN** nothing is merged and the notice carries the refusal

### Requirement: A merge notice leads with the board outcome
The lead notice a merge sends SHALL put the step's done line, the plan's closed or cannot-close line and the line saying Mnemo started the plan's lead check before the review summary, and SHALL shorten the review summary to at most 160 characters; the plan's Progress line SHALL keep the full merge outcome.

**Why:** The merge notice opened with an unbounded review summary, so the line saying whether the plan closed or what blocks it fell past the ~500 characters Claude Code's Monitor shows, and the lead had to call plan_show to learn it. Leading with the board outcome and bounding the summary keeps the actionable part visible while the plan's Progress keeps the full record. Since the last merge of a plan that merged code now usually leaves the plan waiting on its lead check, the line saying that check started is part of the board outcome too.

**History:**
- 2026-12-08 · added · plan 9d256baa "Lead feedback from FactoryGame: rerun on the lead check, failing tests up front, team_delete, quieter stale-base, early spec conflicts, self-ticking integration step, checks.toml docs" · merge notices lead with the board outcome and bound the review summary · [change](../../changes/archive/2026-12-08-9d256baa-lead-feedback-from-factorygame-rerun-on-t/)
- 2026-12-29 · modified · plan 46d0c91a "A plan closes only after a passing lead check and the lead's recorded closing verification" · the lead-check start line also comes before the review summary · [change](../../changes/archive/2026-12-29-46d0c91a-a-plan-closes-only-after-a-passing-lead-c/)

#### Scenario: The close is visible
- **WHEN** the last step of a plan whose merges changed Markdown files only merges with a 600-character review summary
- **THEN** the notice's first 500 characters say the step is done and the plan is closed
- **AND** the review line is at most 160 characters plus its label

#### Scenario: The wait is visible
- **WHEN** the last step of a plan that merged code merges with a 600-character review summary
- **THEN** the notice's first 500 characters say the step is done, why the plan cannot close yet and that Mnemo started the lead check

### Requirement: The merge that leaves a plan waiting only on its lead check starts it
When a merge ticks a step and leaves its plan with every step done except at most an Integration check step, and the plan's close needs a lead check that no recorded pass covers, Mnemo SHALL start the lead check itself and say so in the merge notice; when a lead check is already running the notice SHALL say that another follows; when the lead check cannot start the notice SHALL say why and name team_run_checks.

**Why:** With the lead check required for every plan that merged code, waiting for the lead to start it would cost a call on every plan, while the merge that completes the plan is exactly when it is due. Extending the Integration check auto-start keeps one rule for both cases; starting a lead check after every merge was rejected because a mid-plan pass is outdated by the next merge.

**History:**
- 2026-12-29 · added · plan 46d0c91a "A plan closes only after a passing lead check and the lead's recorded closing verification" · the last merge of a plan starts the lead check its close needs · [change](../../changes/archive/2026-12-29-46d0c91a-a-plan-closes-only-after-a-passing-lead-c/)

#### Scenario: The last merge starts the lead check
- **WHEN** the only step of a one-step plan merges
- **WHEN** the plan's close needs a lead check
- **THEN** the merge notice says Mnemo started the lead check
- **AND** its pass closes the plan

#### Scenario: A docs-only plan starts none
- **WHEN** the last merge of a plan whose merges changed Markdown files only lands
- **THEN** no lead check starts
- **AND** the plan closes at the merge

## History

- 2026-12-04 · plan 95b64c9b "OpenSpec hygiene enforced by Mnemo: committed closes, ownership lint, spec History, revisions, drift pass, backfill" · added "Spec files change only through a plan" — undeclared spec file edits are refused at merge; added "A merge under no spec impact confirms behaviour signals" — behaviour signals need a confirmed reason under no spec impact; modified "A merge train checks reviewed workers together" — a passing train meets each member's checks gate only; the other merge gates, the spec gates included, still apply; Purpose: the Purpose names the spec gates: declared spec edits and the spec-impact reason · [change](../../changes/archive/2026-12-04-95b64c9b-openspec-hygiene-enforced-by-mnemo-commit/)
- 2026-12-06 · plan 55ffe93e "Lead round trips: follow waiter, queued merges, self-registering agents, auto bookkeeping, team_integrate at the moment of need, short replies" · added "Mnemo commits the lead's bookkeeping before a merge" — Mnemo commits .coding bookkeeping itself before merge and dispatch.; added "A merge waiting only on a running check run or proof is queued" — team_merge queues behind a running check run or regression proof.; modified "A merge happens only on the reviewed, checked tip" — A still-running check run or regression proof queues the merge instead of refusing it.; modified "A conflict halts the merge and leaves nothing behind" — States that the pre-merge bookkeeping commit stays on a conflict.; renamed "A conflict halts the merge and leaves nothing behind" → "A conflict halts the merge and leaves nothing of the worker behind" · [change](../../changes/archive/2026-12-06-55ffe93e-lead-round-trips-follow-waiter-queued-mer/)
- 2026-12-08 · plan 9d256baa "Lead feedback from FactoryGame: rerun on the lead check, failing tests up front, team_delete, quieter stale-base, early spec conflicts, self-ticking integration step, checks.toml docs" · added "A merge notice leads with the board outcome" — merge notices lead with the board outcome and bound the review summary · [change](../../changes/archive/2026-12-08-9d256baa-lead-feedback-from-factorygame-rerun-on-t/)
- 2026-12-29 · plan 46d0c91a "A plan closes only after a passing lead check and the lead's recorded closing verification" · added "The merge that leaves a plan waiting only on its lead check starts it" — the last merge of a plan starts the lead check its close needs; modified "A merge notice leads with the board outcome" — the lead-check start line also comes before the review summary · [change](../../changes/archive/2026-12-29-46d0c91a-a-plan-closes-only-after-a-passing-lead-c/)
- 2026-12-29 · plan 3e5baae1 "Bookkeeping commit survives a path that vanishes between status and stage" · modified "Mnemo commits the lead's bookkeeping before a merge" — temp files are left out and a path that vanishes before staging is retried instead of refusing the merge or dispatch; modified "A merge happens only on the reviewed, checked tip" — says that the lead's own bookkeeping and its temp files do not make the lead checkout unclean · [change](../../changes/archive/2026-12-29-3e5baae1-bookkeeping-commit-survives-a-path-that-v/)
- 2026-12-29 · plan 3167ffb8 "Bookkeeping commit takes staged deletions and leaves the lead's staged files alone" · modified "Mnemo commits the lead's bookkeeping before a merge" — the commit names its paths: staged deletions are committed, the lead's other staged files stay staged, and an unfinished merge refuses the dispatch · [change](../../changes/archive/2026-12-29-3167ffb8-bookkeeping-commit-takes-staged-deletions/)

# Worker lifecycle

## Purpose
One Mnemo2 worker from dispatch to its last state: the record that survives a restart, the single lifecycle status, the stateless signal that resyncs the window, needs-attention, the stuck-worker nudge and the repeated-report refusal, the ledger's test for "landed", deletion of a checkout with its trash fallback, and the Mission Control list, row and detail panels that make all of it visible. A worker is a persisted record, not a chat tab. `dispatch-routing` owns what the lead does about a stuck, escalated or failed step; `worker-brief` owns the brief a worker starts from; `tier-ladder` owns which tier and model a worker runs on; `agent-workers` owns a worker that runs as a Claude Code agent; `merge-gate` owns the branch cleanup a clean merge performs; `instance-host` owns the machine-wide instances panel. This capability owns the worker's own state and the surfaces that show it.

## Requirements

### Requirement: A worker is a persisted record with one lifecycle status
Every worker SHALL be one record in the project's `team.json` ledger, and each record SHALL carry exactly one lifecycle status from the fixed set: `dispatching`, `working`, `needs_you`, `idle`, `paused`, `interrupted`, `completed`, `stopped`, `failed`, `in_review`, `fixing`, `merging`, `merged`, `conflict`, `cancelled`. Whether a worker has work in progress SHALL be answered from that status through one shared predicate, so the MCP summaries, the snapshot's counters and the machine-wide overview cannot count the same team differently. A record written by an older Mnemo SHALL load with defaults for every field it predates. Every save SHALL write the new ledger to disk before it replaces `team.json` and SHALL keep the ledger it replaces as `team.json.bak` whenever that backup step succeeds; a backup step that fails SHALL be logged and SHALL NOT fail the save. When `team.json` cannot be decoded and `team.json.bak` can, the damaged file SHALL be kept aside as `team.json.corrupt` and the team loaded from `team.json.bak`; when neither decodes, the load SHALL fail without changing any file, never starting from an empty team.

**Why:** On 2026-12-08 a hard reboot left team.json as 431 KB of zero bytes: the save renamed its unsynced temp over the ledger, NTFS kept the rename but not the data, and the save had deleted team.json.bak because it considered the backup redundant. Mnemo2 refused the project and every worker record was lost. Syncing before the replace closes the window, and keeping the previous ledger as the backup turns any remaining damage into the loss of one save instead of the whole team. Writing a journal of record changes was rejected as far larger than the problem; refusing the load without a backup is kept, because an empty team would orphan every checkout.

**Decisions:**
- The backup is a hard link to the replaced ledger (a synced copy where links are unavailable), so keeping it costs no extra write of the ledger's bytes.
- A failed backup step is logged and the save still succeeds: losing the backup is better than losing the save.
- A damaged primary is renamed to team.json.corrupt only when the backup decodes, and never deleted, so a human can still inspect it; with no usable backup nothing is touched.
- Superseded during plan 54aef4be: "Every worker SHALL be one record in the project's `team.json` ledger, and each record SHALL carry exactly one lifecycle status from the fixed set: `dispatching`…" — rejected because The close-time drift pass found the text contradicting its own 'No usable backup still refuses' scenario (the corrupt rename happens only with a decodable backup) and its own decision that a failed backup step must not fail the save; the text now states both conditions.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · the `WorkerStatus` enum and the `team.json` store in `src-tauri/src/mnemo2/team/record.rs` and `team/persistence.rs`; SPEC 8bdd320b (Mission Control reads the ledger) and plan e9cc916d (a resumed agent keeps its record)
- 2026-12-08 · modified · plan 54aef4be "A hard reset must not zero Mnemo2's team ledger: sync before replace, keep the previous ledger as backup" · ledger saves sync before replacing and keep the previous ledger as the backup (revised during plan) · [change](../../changes/archive/2026-12-08-54aef4be-a-hard-reset-must-not-zero-mnemo2-s-team/)

#### Scenario: A dispatched worker is in the ledger
- **WHEN** the lead dispatches a worker
- **THEN** a record exists in `team.json` with status `dispatching`, its branch and its tier
- **AND** the Mission Control list shows it without a reload of the project

#### Scenario: An older ledger still loads
- **WHEN** a `team.json` written before a field existed is loaded
- **THEN** every record decodes with that field's default
- **AND** no worker is dropped from the team

#### Scenario: A busy worker is counted once
- **WHEN** a summary counts the workers with work in progress
- **THEN** it counts the statuses the shared predicate reports
- **AND** the snapshot's active count agrees with it

#### Scenario: A zeroed ledger loads from the backup
- **WHEN** two saves have run
- **WHEN** team.json is then overwritten with zero bytes
- **THEN** the team loads as it was after the first save
- **AND** the zeroed file is kept as team.json.corrupt

#### Scenario: No usable backup still refuses
- **WHEN** team.json cannot be decoded
- **WHEN** no team.json.bak decodes
- **THEN** the load fails and no file is changed

### Requirement: Every ledger change is saved first and announced by a stateless signal
A change to a worker record SHALL be persisted before it is announced, and the window SHALL learn about it from a signal that carries no team data: the window re-reads the team and never patches its own copy from the event. The signal SHALL therefore be safe to drop — a missed signal costs a stale list until the next change or read, never a wrong row.

**Why:** The earlier design pushed record payloads at the window, which meant the window could hold a row the ledger did not have whenever an event was dropped, reordered or delivered after a later save. A signal that only says "the team changed" makes `team.json` the single source and turns an entire class of divergence into a re-read. Saving before announcing is the ordering that makes it true: by the time the window can see the change, the change is on disk and survives a crash.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · SPEC 8bdd320b (Mission Control's worker list resyncs on every ledger save) and the team-changed signal in `src-tauri/src/mnemo2/team.rs`

#### Scenario: A record changes
- **WHEN** any worker record changes
- **THEN** the ledger is written before the signal is sent
- **AND** the Mission Control list shows the new state on its next read

#### Scenario: The window misses a signal
- **WHEN** a signal is dropped
- **THEN** the next read still returns the ledger's state
- **AND** no row is left showing a state the ledger never had

### Requirement: A worker never asks the user, and a blocked worker surfaces
A worker SHALL NOT have a channel to the user: its questions go to the lead through `message_parent`, and a worker that waits for that answer SHALL hold status `needs_you`. Mission Control SHALL mark a `needs_you` worker as waiting on the user rather than as idle, and the lead's worker panel SHALL hand the worker off into Mission Control instead of answering for it.

**Why:** The lead is the only party that talks to the user, so a worker with its own question channel would bypass the review and the plan it is working under. Status is how the rest of the surface learns about the wait: if a blocked worker read as idle, the lead would see a quiet team while a worker sat waiting for an answer that was never asked for. The hand-off exists because the panel is where the lead sees a worker and Mission Control is where the worker's turn, checks and findings live; keeping the panel one-way keeps the two from being two places to act.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · DECISION f73797fd (the worker brief's "never ask the user" rule) and `waiting_on_user()`/`needsYou` in `src-tauri/src/mnemo2/team/record.rs` and `mnemo2/src/lib/teamState.ts`

#### Scenario: A worker needs an answer
- **WHEN** a worker sends a question with `message_parent` and waits
- **THEN** its status is `needs_you`
- **AND** Mission Control shows it as waiting on the user, not as idle

#### Scenario: The panel shows a blocked worker
- **WHEN** the lead opens a `needs_you` worker in the worker panel
- **THEN** the panel offers the hand-off into Mission Control
- **AND** the panel itself has no control that answers the worker's question

### Requirement: A stuck worker gets one nudge, and the third repeated report ends the turn
When a worker's tool calls fail or repeat and the streak reaches three, the host SHALL send the lead one notice naming the worker, the failing tool and the last errors, and SHALL keep at most the last three failed calls on the record. The first `message_parent` report of a turn SHALL reach the lead unchanged; every later report in the same turn SHALL be refused to the worker with the protocol answer and SHALL NOT be recorded or forwarded, and the third report in a row SHALL end the worker's turn.

**Why:** A worker that loops on one failing call spends its budget without telling anyone, and the lead only finds out when the turn aborts. The nudge at three strikes tells the lead early enough to steer or stop, while the worker keeps its own longer leash for the case where the fourth call succeeds. The repeated-report rule answers a different waste: the first report already reached the lead, so re-sending it burns a turn to say nothing new — refusing it to the worker and ending the turn at the third keeps the lead's notice one per fact.

**Decisions:**
- The strike limit stays three after plan 865249fd raised the session's doom-guard cap from three to five: the lead learns early, the worker keeps running to its own cap.
- The report streak resets on any other host tool call (`plan_read`) and at the start of a turn (plan 9a6cffc1).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · HOW 4f3b118f (`NUDGE_STRIKE_LIMIT` and `TOOL_ERRORS_KEPT` in `src-tauri/src/mnemo2/team/nudge.rs`) and SPEC fc73889c / plan 9a6cffc1 (the repeated-report refusal in `team/pump.rs`)

#### Scenario: A worker keeps failing
- **WHEN** a worker's third consecutive tool call fails
- **THEN** the lead gets one notice naming the worker, the tool and the last errors
- **AND** the worker keeps running until the session's own cap ends its turn

#### Scenario: A worker repeats its report
- **WHEN** a worker sends a second `message_parent` report in the same turn
- **THEN** the report is refused to the worker and is not recorded or forwarded
- **AND** a third report in a row ends the worker's turn

### Requirement: Landed means the ledger's merged test, never a bare status
A worker's branch SHALL count as landed only when the ledger's own test holds: the status is `merged` and the merge record exists with no revert commit recorded. The status alone SHALL NOT make a step landed, because a reverted merge keeps the status `merged` and records the revert; every surface that asks whether a step landed SHALL use that one test.

**Why:** The status says where a worker ended, not what is on the lead branch: a merge that was reverted keeps the status it reached and gains a revert commit, so a check on the status alone would report work as landed minutes after it was taken back out. One test in the ledger keeps the plan board, the step ticking and the report agreeing about which steps are done. It also gives the revert a single place to be honoured: every reader of "landed" inherits it instead of re-deriving it from a status it happens to know.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · HOW 8d62b082 and `merged()` in `src-tauri/src/mnemo2/ledger.rs:52-58`; BUG 26393595 (a revert must keep the merge's provenance, not hide it)

#### Scenario: A reverted merge
- **WHEN** a merged worker's merge is reverted
- **THEN** the worker still shows status `merged`
- **AND** its step does not count as landed

#### Scenario: A landed step
- **WHEN** a worker merged and no revert is recorded
- **THEN** its step counts as landed
- **AND** the plan board and the ledger agree it is done

### Requirement: Deleting a worker removes its record and releases its checkout
Deleting a worker SHALL cancel its queued or running check runs, then run the per-worker Git checks, then remove the record from `team.json` and release the checkout — deleting a legacy `agent-<id8>` worktree, detaching a pool checkout for reuse. A checkout Git will not let go yet SHALL be kept in the trash folder and swept later rather than left in place, and a checkout another worker still holds SHALL refuse deletion with a message naming the holder. A worker whose checkout cannot be inspected SHALL fail with its own error while the other workers of the same request are still deleted. Deleting a worker SHALL NOT delete the branch of a worker whose merge landed, which `merge-gate` owns.

**Why:** With team_delete the lead deletes workers in batches, often a whole abandoned plan at once, so one legacy checkout on a detached HEAD must not fail the entire batch, and a deleted worker must not leave a queued check run behind that later runs against a checkout that no longer exists. The per-worker Git checks still come first because a shared or locked checkout must be refused before anything is removed.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · DECISION 3f91efd8 and BUG 7ad79a59 (deleting a worker and the trash fallback) in `src-tauri/src/mnemo2/team/deletion.rs`
- 2026-12-08 · modified · plan 9d256baa "Lead feedback from FactoryGame: rerun on the lead check, failing tests up front, team_delete, quieter stale-base, early spec conflicts, self-ticking integration step, checks.toml docs" · deletion cancels the worker's check runs and a broken checkout fails only its own worker · [change](../../changes/archive/2026-12-08-9d256baa-lead-feedback-from-factorygame-rerun-on-t/)

#### Scenario: A worker is deleted
- **WHEN** the lead deletes a worker whose checkout is free
- **THEN** the record leaves `team.json` and the checkout is released or removed
- **AND** the Mission Control list no longer shows the worker

#### Scenario: Git still holds the checkout
- **WHEN** Git refuses to remove a worker's checkout
- **THEN** the checkout is moved to the trash folder
- **AND** the worker's record is still removed

#### Scenario: The checkout is in use
- **WHEN** another worker still holds the checkout
- **THEN** the deletion is refused
- **AND** the message names the holder

#### Scenario: One broken checkout in a batch
- **WHEN** the lead deletes three workers and one legacy checkout is on a detached HEAD
- **THEN** that worker reports its error
- **AND** the other two are deleted

#### Scenario: A queued check run
- **WHEN** a worker with a queued check run is deleted
- **THEN** its check run is cancelled

### Requirement: A follow-up audit record names the audit it continues
An audit worker record SHALL carry `audit_previous`, the id of the audit it continues, when it is a follow-up audit, and SHALL omit it otherwise; records written before this field existed SHALL load with no previous audit.

**Why:** Mission Control, the watcher and later reviews need to tell a continued audit from a blank one and find the earlier report; inferring it from timestamps or ids would be guesswork. An optional field keeps old team.json files loading unchanged.

**History:**
- 2026-12-07 · added · plan cda8cd3c "A second audit of a task continues the first audit's agent" · Audit records gain audit_previous. · [change](../../changes/archive/2026-12-07-cda8cd3c-a-second-audit-of-a-task-continues-the-fi/)

#### Scenario: Old ledger loads
- **WHEN** team.json was written before audit_previous existed
- **THEN** every audit record loads with no previous audit

### Requirement: The ledger answers a plan's close evidence
The team ledger SHALL answer a plan's close evidence from the worker records and the repository: the plan's landed merge commits by the landed test, oldest first; whether every one of them, at least one, changed Markdown files only against its first parent; and whether .coding/checks.toml configures any lead-check command. The answer SHALL be the same whichever ledger the close runs through, and a Git error SHALL count as a change that is not Markdown-only.

**Why:** A plan closes through three paths, a merge, a lead check and plan_step_done, each with its own ledger over the same records, and the close gates must not pass on one path and refuse on another. Reading the landed merges through the one landed test keeps a reverted merge out of the evidence. Storing a docs-only flag on each merge record was rejected because older records carry no flag; reading the diff when the close runs needs no migration.

**History:**
- 2026-12-29 · added · plan 46d0c91a "A plan closes only after a passing lead check and the lead's recorded closing verification" · the ledger reports the merges, docs-only state and configured lead checks a close needs · [change](../../changes/archive/2026-12-29-46d0c91a-a-plan-closes-only-after-a-passing-lead-c/)

#### Scenario: A reverted merge drops out
- **WHEN** one of a plan's two merges was reverted
- **THEN** the close evidence lists only the other merge

#### Scenario: A Git error is not docs-only
- **WHEN** the diff of a plan's merge cannot be read
- **THEN** the close evidence says the plan is not docs-only

## History

- 2026-12-07 · plan cda8cd3c "A second audit of a task continues the first audit's agent" · added "A follow-up audit record names the audit it continues" — Audit records gain audit_previous. · [change](../../changes/archive/2026-12-07-cda8cd3c-a-second-audit-of-a-task-continues-the-fi/)
- 2026-12-08 · plan 54aef4be "A hard reset must not zero Mnemo2's team ledger: sync before replace, keep the previous ledger as backup" · modified "A worker is a persisted record with one lifecycle status" — ledger saves sync before replacing and keep the previous ledger as the backup (revised during plan) · [change](../../changes/archive/2026-12-08-54aef4be-a-hard-reset-must-not-zero-mnemo2-s-team/)
- 2026-12-08 · plan 9d256baa "Lead feedback from FactoryGame: rerun on the lead check, failing tests up front, team_delete, quieter stale-base, early spec conflicts, self-ticking integration step, checks.toml docs" · modified "Deleting a worker removes its record and releases its checkout" — deletion cancels the worker's check runs and a broken checkout fails only its own worker · [change](../../changes/archive/2026-12-08-9d256baa-lead-feedback-from-factorygame-rerun-on-t/)
- 2026-12-29 · plan 46d0c91a "A plan closes only after a passing lead check and the lead's recorded closing verification" · added "The ledger answers a plan's close evidence" — the ledger reports the merges, docs-only state and configured lead checks a close needs · [change](../../changes/archive/2026-12-29-46d0c91a-a-plan-closes-only-after-a-passing-lead-c/)

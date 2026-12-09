# Check runs

## Purpose
How Mnemo2 runs a project's own check commands: the machine-wide line a run waits in, the slots it uses, the command list a worker, merge train or lead run is given, the commands a change lets it skip, the refusals and notes a run reports, and the Checks view that shows the run in progress and the runs that wait. `regression-proof` owns what a recorded check means (a check recorded on the tip it ran on, the one rerun that separates a flake from a failure, and the `checks.toml` file itself); this capability owns how a run is scheduled, scoped and executed, and reports what it decided to a caller. `merge-gate` owns the merge gate's decision, including the check run it demands at the merged tip.

## Requirements

### Requirement: Check runs queue on one machine-wide line
Every check run — a worker's, a merge train's, the missing-check run, the merge gate's and the lead's — SHALL take its place in one machine-wide line with a fixed number of slots, and a second request for the same subject while its run is queued or running SHALL be refused with the subject and its place in the line. The line SHALL also be guarded by a lock directory under the config dir, so a second Mnemo instance on the machine waits for the first rather than starting a competing run. A full run SHALL use all but one of the machine's heavy slots, so a single heavy command started elsewhere always finds a slot.

**Why:** Two full runs in one repository fight over the same `target/` and `node_modules` and produce failures neither of them would produce alone, and two Mnemo windows on one project used to start exactly that. One line plus the shared lock directory makes the machine's runs behave like one queue no matter which window asked. Reserving one heavy slot is the same argument at a smaller scale: a worker's own `cargo test` or a mutation run must not starve behind a run that took every slot, so the run never claims the last one.

**Decisions:**
- A request registers in the line synchronously, before its background task is spawned, so the order tasks happen to start in cannot reorder the queue.
- Waiting is reported, never silent: the start answer and the finished notice both say how long the run waited for the machine.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `enqueue`/`busy_error`/`check_run_lock_dir`/`check_run_heavy_slots` in `src-tauri/src/mnemo2/team/check_run.rs` and `team/check_queue.rs`; plan 7c6fc048 (faster check runs) and `src/host/machine_slots.rs` (the machine's heavy slots, plan d3336a8a)

#### Scenario: A second run for the same worker
- **WHEN** a worker's checks are queued or running and the lead asks for them again
- **THEN** the second request is refused
- **AND** the refusal names the worker and how many local runs are ahead of it

#### Scenario: Another Mnemo holds the lock
- **WHEN** a run finds the machine's check-run lock held by another Mnemo
- **THEN** it waits for that lock
- **AND** the lead is told it is waiting for the machine's check-run lock, not that its turn came

#### Scenario: A run and a single heavy command
- **WHEN** a full run with several heavy commands is going
- **THEN** it holds all but one heavy slot
- **AND** a heavy command started elsewhere still finds a slot

### Requirement: The command list follows the checks file and the audience
A run SHALL execute the commands of the project's `.coding/checks.toml` for its audience: a worker run and a merge train run the worker scope, a lead run the worker and lead scopes, and an on-request lead run every command. A branch's own `.coding/checks.toml` SHALL NOT silently extend a worker's list: the lead's list runs in the lead's order, and a command only the branch lists is appended with a note on the notice saying why the branch's list was not adopted.

**Why:** The checks file is a project asset the lead edits, and a worker branch that edits it could otherwise raise or lower its own bar — including deleting the command that fails. Running the lead's list keeps the bar where the lead put it while still letting a branch add a command the lead has not adopted yet, which is the case the appended command exists for. The audiences are what make one file serve three costs: a worker run must stay cheap, the lead's own run is where the slow end-to-end work belongs, and a human-requested run is the one place everything runs.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `CheckAudience`/`scoped`/`BranchChecks` in `src-tauri/src/mnemo2/team/check_run.rs`; plan 7c6fc048 (per-worker checks only, lead-only and on-request commands) and plan f8088ffd (the branch checks file)

#### Scenario: A worker run
- **WHEN** a worker's checks run
- **THEN** only the commands in the worker scope run, in the lead's order

#### Scenario: A branch edits the checks file
- **WHEN** a worker branch adds a command the lead's checks file does not list
- **THEN** the lead's commands run first and the branch's command runs after them
- **AND** the notice carries the note saying why the branch's list was not adopted

#### Scenario: A human asks for everything
- **WHEN** the lead runs the checks on request
- **THEN** every command in the checks file runs, including the lead-only ones

### Requirement: A run skips the commands a change cannot affect
A run SHALL read the change it is checking against the merge base and skip a command whose `[paths]` globs match no changed path. For a Markdown-only change a run SHALL skip every command except one whose `[paths]` globs match a changed path, which SHALL run. A run SHALL NOT skip anything when the change is unknown or empty, when `.coding/checks.toml` itself changed, or when any non-Markdown path matches no command's globs at all.

**Why:** The slowest part of a worker's turn was running the whole battery for a diff that touched one frontend file or one paragraph of documentation, so path scoping skips what a change cannot affect. Skipping every command for any Markdown-only diff was too broad: the Rust crates embed Markdown (mnemo2/plugin skills, .coding/skills) that tests guard, so SKILL.md edits merged untested. A glob that names a Markdown path is the checks file saying that Markdown matters; ignoring it was rejected, and so was dropping the docs-only skip altogether, which would rerun the battery for every plain docs edit. The three fallbacks still run everything, so a wrong skip can only come from a glob the checks file itself declares.

**Decisions:**
- Markdown-only diffs keep the documentation-only skip reason for commands no glob claims, including commands without a [paths] entry; only a positive glob match turns a command back on.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `skip_reasons`/`worker_changes`/`globs_for` in `src-tauri/src/mnemo2/team/check_run.rs:686-738`; plan 7c6fc048 (path-filtered trains) and HOW from plan f8088ffd
- 2026-12-04 · modified · plan adae23e3 "A Markdown-only change still runs the checks whose [paths] claim it" · a Markdown-only change now runs the commands whose [paths] globs match it · [change](../../changes/archive/2026-12-04-adae23e3-a-markdown-only-change-still-runs-the-che/)

#### Scenario: A Markdown-only change
- **WHEN** a worker's diff touches only Markdown that no command's globs match
- **THEN** every command is skipped for that reason
- **AND** the run reports the skips instead of a bare pass

#### Scenario: Markdown a command claims
- **WHEN** a worker's diff touches only Markdown under mnemo2/plugin/skills/
- **WHEN** and a command's [paths] globs include mnemo2/plugin/**
- **THEN** that command runs
- **AND** every other command is skipped as documentation-only

#### Scenario: The checks file changed
- **WHEN** a diff changes `.coding/checks.toml`
- **THEN** nothing is skipped

#### Scenario: A path no command claims
- **WHEN** a diff changes a non-Markdown path that no command's globs match
- **THEN** every command runs

### Requirement: A refused or skipped run says why
A check run that does not run SHALL say why: a checkout with uncommitted changes is refused because only a committed tip is checked, a subject whose run is queued or running is refused with its place, a run that skipped everything reports each command with its skip reason, and a command that could not be judged (a killed command, a run that changed its own tree, a result that cannot be measured) SHALL be reported as not counted rather than as passed. A long wait for the machine SHALL be added to the finished notice.

**Why:** A check result that silently did not happen is the worst outcome of the whole feature: the lead reads "passed", the merge gate believes it, and nothing ran. Every path that skips, refuses or drops a result therefore speaks — the refusals name the worker and the reason, and the skip notes travel with the run so the notice and the Checks view show the same story. "Not counted" is kept distinct from "failed" for the same reason: a killed command says nothing about the code, and reporting it as a failure would send a worker hunting a defect that does not exist.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `dirty_error`/`queued_error`/`skipped_report`/`environmental_reason` in `src-tauri/src/mnemo2/team/check_run.rs`; the counted-check rules in `team/tests/check_record_tests.rs`

#### Scenario: An uncommitted checkout
- **WHEN** a worker's checkout has uncommitted changes and its checks are asked for
- **THEN** the run is refused
- **AND** the refusal says Mnemo checks only a committed tip

#### Scenario: A killed command
- **WHEN** a command exits without a result or changed its own tree
- **THEN** it is reported as not counted
- **AND** it is not reported as passed

### Requirement: A run is judged on the tree it ran on
A lead check run SHALL run on a snapshot of the lead branch at the tip it names, and a command that exits zero counts as passed when its before and after content trees differ only in the lead's own bookkeeping paths. When the lead branch moved while the run went on, the notice SHALL say that the result is for the older tip. A run's result SHALL be bound to the tip it ran on, never to whatever the branch reads at the time the lead sees the notice.

**Why:** The lead's checkout changes while the checks run — the lead keeps writing plans, ledgers and reports — so judging a command by "did the working tree change" would fail every lead run for bookkeeping no check is about. The snapshot plus the bookkeeping exception is what makes the lead's run meaningful without loosening the worker rule, where any change under the checkout is a real one. Naming the tip on a moved branch is the honest half: the pass is real, it just is not a statement about what the lead branch holds now.

**Decisions:**
- The lead check runs in a prepared snapshot (`LEAD_SNAPSHOT_DIR`), not in the lead's own checkout; the worker check keeps the committed-tip rule and refuses a dirty checkout.
- Lead bookkeeping paths are the exception the notice names, not a silent tolerance (DECISION 29b81e32).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · DECISION 29b81e32 (the lead check forgives lead bookkeeping) and `run_lead` in `src-tauri/src/mnemo2/team/check_run.rs:2287-2356`; `team/tests/check_record_tests.rs:105` (`the_lead_clean_check_ignores_plans_but_the_worker_check_does_not`)

#### Scenario: The lead writes while the checks run
- **WHEN** a lead check's command exits zero and only plan, knowledge or review files changed around it
- **THEN** the command counts as passed

#### Scenario: The lead branch moved
- **WHEN** the lead branch's tip changes during a lead run
- **THEN** the notice says the result is for the tip the run started on
- **AND** the result is not recorded against the new tip

#### Scenario: A worker's checkout is dirty
- **WHEN** a worker's checkout has uncommitted changes
- **THEN** the worker check does not treat them as bookkeeping
- **AND** the run is refused

### Requirement: The Checks view shows the run and the line
The window SHALL show what the machine's check runs are doing: the run on the machine now with its subject, its commands, each command's live tail, the runs that wait in line in order, and the last finished runs with each command's result and run time. A run that stopped unexpectedly or was cancelled by a worker's stop SHALL appear with that outcome rather than as a failure, and this picture SHALL be memory-only, never part of the ledger.

**Why:** A run takes minutes, and without a live picture the lead cannot tell a slow run from a stuck one, or a wait in line from a run that never started. The view is fed by the same transitions that drive the notices, so the panel and the notice cannot tell different stories. It stays out of `team.json` because it is a picture of the moment — a restart must not resurrect a run that no longer exists.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `CheckActivity` in `src-tauri/src/mnemo2/team/check_activity.rs:5-53` (plan aea46158) and `mnemo2/src/components/ChecksView.svelte`; plan f8088ffd step 25 (a stopped worker's run is cancelled, not failed)

#### Scenario: A run is in progress
- **WHEN** a check run is executing
- **THEN** the Checks view shows its subject and its commands with their live output tails

#### Scenario: A run waits in line
- **WHEN** a run is queued behind others
- **THEN** the Checks view lists it in its place in the line

#### Scenario: A worker is stopped mid-run
- **WHEN** a stop cancels a run
- **THEN** the run shows as cancelled, naming the stopped worker
- **AND** it does not show as a failed run

### Requirement: A failed check's notice leads with the failing tests
A check-run notice SHALL keep its subject line and counts first, then list its failing commands before its no-result and passing ones, and a failing cargo test command's line SHALL name its failing tests (up to five, then a count of the rest) instead of only cargo's target summary, followed by the failure excerpt with the failing test lines and their panic messages.

**Why:** Claude Code's Monitor tool cuts a notice line at about 500 characters, and the FactoryGame lead's failed-check notice said only '1 target failed: fg_actors', so it reran a whole crate to find the test. Naming the failing tests in the command's line and putting failing commands first puts what the lead acts on inside the part it sees; the full detail stays in team_status.

**History:**
- 2026-12-08 · added · plan 9d256baa "Lead feedback from FactoryGame: rerun on the lead check, failing tests up front, team_delete, quieter stale-base, early spec conflicts, self-ticking integration step, checks.toml docs" · failed-check notices name failing tests first · [change](../../changes/archive/2026-12-08-9d256baa-lead-feedback-from-factorygame-rerun-on-t/)

#### Scenario: A failing test is named up front
- **WHEN** a lead check's cargo test fails test fg_actors::a::b with a WALL-CLOCK TIMEOUT panic
- **THEN** the notice's first 500 characters name fg_actors::a::b and the panic message

#### Scenario: Failures before passes
- **WHEN** a run has two passing commands and one failing command
- **THEN** the failing command's block comes before both passing lines

## History

- 2026-12-04 · plan adae23e3 "A Markdown-only change still runs the checks whose [paths] claim it" · modified "A run skips the commands a change cannot affect" — a Markdown-only change now runs the commands whose [paths] globs match it · [change](../../changes/archive/2026-12-04-adae23e3-a-markdown-only-change-still-runs-the-che/)
- 2026-12-08 · plan 9d256baa "Lead feedback from FactoryGame: rerun on the lead check, failing tests up front, team_delete, quieter stale-base, early spec conflicts, self-ticking integration step, checks.toml docs" · added "A failed check's notice leads with the failing tests" — failed-check notices name failing tests first · [change](../../changes/archive/2026-12-08-9d256baa-lead-feedback-from-factorygame-rerun-on-t/)

# Check runs

## Purpose
How Mnemo2 runs a project's own check commands: the machine-wide line a run waits in, the slots it uses, the command list a worker, merge train or lead check run is given, the commands a change lets it skip, the refusals and notes a run reports, and the Checks view that shows the run in progress and the runs that wait. The same line also carries a lead_run: one allowed command the lead asked Mnemo to run in the lead checkout. In this spec "a run" means a check run. A lead_run follows only the requirements that name it; it skips nothing, checks no change and records nothing. `regression-proof` owns what a recorded check means (a check recorded on the tip it ran on, the one rerun that separates a flake from a failure, and the `checks.toml` file itself); this capability owns how a run is scheduled, scoped and executed, reports what it decided to a caller, and records a passing lead check on the plans whose merges it held, the evidence `plan-board`'s close gate reads. `merge-gate` owns the merge gate's decision, including the check run it demands at the merged tip.

## Requirements

### Requirement: Check runs queue on one machine-wide line
Every check run — a worker's, a merge train's, the missing-check run, the merge gate's and the lead's — and every lead_run SHALL take its place in one machine-wide line with a fixed number of slots, and a second request for the same subject while its run is queued or running SHALL be refused with the subject and its place in the line. The line SHALL also be guarded by a lock directory under the config dir, so a second Mnemo instance on the machine waits for the first rather than starting a competing run. A full run SHALL use all but one of the machine's heavy slots, so a single heavy command started elsewhere always finds a slot.

**Why:** Two full runs in one repository fight over the same `target/` and `node_modules` and produce failures neither of them would produce alone, and two Mnemo windows on one project used to start exactly that. One line plus the shared lock directory makes the machine's runs behave like one queue no matter which window asked. Reserving one heavy slot is the same argument at a smaller scale: a worker's own `cargo test` or a mutation run must not starve behind a run that took every slot, so the run never claims the last one. A lead_run is a build or full test run in the same repository, so it joins the same line rather than competing with it.

**Decisions:**
- A request registers in the line synchronously, before its background task is spawned, so the order tasks happen to start in cannot reorder the queue.
- Waiting is reported, never silent: the start answer and the finished notice both say how long the run waited for the machine.
- A lead_run has its own subject key, so a lead check and a lead_run may both be in line, but never two lead_runs.
- Superseded during plan 8a3f8b06: "Every check run — a worker's, a merge train's, the missing-check run, the merge gate's and the lead's — and every lead_run SHALL take its place in one machine-w…" — rejected because The first revision listed only the new scenario and would have dropped the requirement's existing scenarios and decisions.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `enqueue`/`busy_error`/`check_run_lock_dir`/`check_run_heavy_slots` in `src-tauri/src/mnemo2/team/check_run.rs` and `team/check_queue.rs`; plan 7c6fc048 (faster check runs) and `src/host/machine_slots.rs` (the machine's heavy slots, plan d3336a8a)
- 2026-12-18 · modified · plan 8a3f8b06 "Live output pane: lead_run tool, output tail in the summary, rebuild log, Claude Desktop pane" · lead_run joins the machine-wide line. (revised during plan) · [change](../../changes/archive/2026-12-18-8a3f8b06-live-output-pane-lead-run-tool-output-tai/)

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

#### Scenario: A lead_run waits behind a check run
- **WHEN** a worker's check run is running and the lead calls lead_run
- **THEN** the lead_run answers with its place in the line and starts after the check run

### Requirement: The command list follows the checks file and the audience
A check run SHALL execute the commands of the project's `.coding/checks.toml` for its audience: a worker run and a merge train run the worker scope, a lead check run the worker and lead scopes, and an on-request lead check run every command. A branch's own `.coding/checks.toml` SHALL NOT silently extend a worker's list: the lead's list runs in the lead's order, and a command only the branch lists is appended with a note on the notice saying why the branch's list was not adopted. A lead_run (a run of kind command) is not a check run: it SHALL run only the one allowed command the lead named, and audiences do not apply to it.

**Why:** The checks file is a project asset the lead edits, and a worker branch that edits it could otherwise raise or lower its own bar — including deleting the command that fails. Running the lead's list keeps the bar where the lead put it while still letting a branch add a command the lead has not adopted yet, which is the case the appended command exists for. The audiences are what make one file serve three costs: a worker run must stay cheap, the lead's own run is where the slow end-to-end work belongs, and a human-requested run is the one place everything runs. lead_run shares the machine line but is a single command the lead asked for, so it is named here to keep the two apart.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `CheckAudience`/`scoped`/`BranchChecks` in `src-tauri/src/mnemo2/team/check_run.rs`; plan 7c6fc048 (per-worker checks only, lead-only and on-request commands) and plan f8088ffd (the branch checks file)
- 2026-12-18 · modified · plan 8a3f8b06 "Live output pane: lead_run tool, output tail in the summary, rebuild log, Claude Desktop pane" · Named lead_run as outside the audience rule. · [change](../../changes/archive/2026-12-18-8a3f8b06-live-output-pane-lead-run-tool-output-tai/)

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

#### Scenario: A lead_run runs one command
- **WHEN** the lead calls lead_run with an allowed command
- **THEN** only that command runs, whatever its scope in the checks file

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
A lead check run SHALL run on a snapshot of the lead branch at the tip it names, and a command that exits zero counts as passed when its before and after content trees differ only in the lead's own bookkeeping paths. When the lead branch moved while the run went on, the notice SHALL say that the result is for the older tip. A check run's result SHALL be bound to the tip it ran on, never to whatever the branch reads at the time the lead sees the notice.

**Why:** The lead's checkout changes while the checks run — the lead keeps writing plans, ledgers and reports — so judging a command by "did the working tree change" would fail every lead check run for bookkeeping no check is about. The snapshot plus the bookkeeping exception is what makes the lead check meaningful without loosening the worker rule, where any change under the checkout is a real one. Naming the tip on a moved branch is the honest half: the pass is real, it just is not a statement about what the lead branch holds now. A lead_run is not judged this way: it records nothing, so its result simply follows the exit code.

**Decisions:**
- The lead check runs in a prepared snapshot (`LEAD_SNAPSHOT_DIR`), not in the lead's own checkout; the worker check keeps the committed-tip rule and refuses a dirty checkout.
- Lead bookkeeping paths are the exception the notice names, not a silent tolerance (DECISION 29b81e32).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · DECISION 29b81e32 (the lead check forgives lead bookkeeping) and `run_lead` in `src-tauri/src/mnemo2/team/check_run.rs:2287-2356`; `team/tests/check_record_tests.rs:105` (`the_lead_clean_check_ignores_plans_but_the_worker_check_does_not`)
- 2026-12-18 · modified · plan 8a3f8b06 "Live output pane: lead_run tool, output tail in the summary, rebuild log, Claude Desktop pane" · Scoped the wording to lead check runs; a lead_run follows its exit code. · [change](../../changes/archive/2026-12-18-8a3f8b06-live-output-pane-lead-run-tool-output-tai/)

#### Scenario: The lead writes while the checks run
- **WHEN** a lead check's command exits zero and only plan, knowledge or review files changed around it
- **THEN** the command counts as passed

#### Scenario: The lead branch moved
- **WHEN** the lead branch's tip changes during a lead check run
- **THEN** the notice says the result is for the tip the run started on
- **AND** the result is not recorded against the new tip

#### Scenario: A worker's checkout is dirty
- **WHEN** a worker's checkout has uncommitted changes
- **THEN** the worker check does not treat them as bookkeeping
- **AND** the run is refused

### Requirement: The Checks view shows the run and the line
The window SHALL show what the machine's check runs and lead_runs are doing: the run on the machine now with its subject, its commands, each command's live tail, the runs that wait in line in order, and the last finished runs with each command's result and run time; a lead_run shows as its own kind, "Lead run". A run that stopped unexpectedly or was cancelled by a worker's stop SHALL appear with that outcome rather than as a failure, and this picture SHALL be memory-only, never part of the ledger.

**Why:** A run takes minutes, and without a live picture the lead cannot tell a slow run from a stuck one, or a wait in line from a run that never started. The view is fed by the same transitions that drive the notices, so the panel and the notice cannot tell different stories. It stays out of `team.json` because it is a picture of the moment — a restart must not resurrect a run that no longer exists. A lead_run shares the line, so it shares the picture; labelling it separately keeps a lead's build from reading as a worker's check.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `CheckActivity` in `src-tauri/src/mnemo2/team/check_activity.rs:5-53` (plan aea46158) and `mnemo2/src/components/ChecksView.svelte`; plan f8088ffd step 25 (a stopped worker's run is cancelled, not failed)
- 2026-12-18 · modified · plan 8a3f8b06 "Live output pane: lead_run tool, output tail in the summary, rebuild log, Claude Desktop pane" · The Checks view also shows lead_runs, labelled Lead run. · [change](../../changes/archive/2026-12-18-8a3f8b06-live-output-pane-lead-run-tool-output-tai/)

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

#### Scenario: A lead_run is in progress
- **WHEN** a lead_run is executing
- **THEN** the Checks view shows it as a Lead run with its command and live output tail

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

### Requirement: The lead can run one allowed command through the check line
Mnemo SHALL offer the lead a lead_run tool that runs one exact command listed in .coding/checks.toml `commands` or its `[lead_run] commands` table in the lead checkout itself, waiting its turn on the machine's check line under its own key with at most one at a time, streaming its output into the check activity as a run of kind command, and reporting the exit result in a notice. A lead_run is not a lead check run: the lead check's snapshot and tree-comparison rules do not apply to it, it MUST record nothing on any worker or the lead branch, tick no plan step, and a command on neither list MUST be refused without running.

**Why:** Long builds and test runs the lead started in a shell were invisible to the user, who saw nothing for many minutes. Running them through Mnemo puts their live output in the Checks view and the Claude Code output pane in every project. Arbitrary shell text was rejected because an MCP tool would bypass Claude Code's own command permission prompts; a committed allow-list keeps the human in control.

**Decisions:**
- Runs in the lead checkout itself, not a snapshot: the lead wants its real tree built, and nothing is judged or recorded from the result, so the lead check's snapshot rule does not apply.
- Shares the machine line with check runs because it is just as heavy.
- The result follows the exit code; changed files are only mentioned in the notice.
- Superseded during plan 8a3f8b06: "Mnemo SHALL offer the lead a lead_run tool that runs one exact command listed in .coding/checks.toml `commands` or its `[lead_run] commands` table in the lead c…" — rejected because The drift preview read the first text as conflicting with the lead check's snapshot rule; it now says a lead_run is not a lead check run.

**History:**
- 2026-12-18 · added · plan 8a3f8b06 "Live output pane: lead_run tool, output tail in the summary, rebuild log, Claude Desktop pane" · Added lead_run and the command check-run kind. (revised during plan) · [change](../../changes/archive/2026-12-18-8a3f8b06-live-output-pane-lead-run-tool-output-tai/)

#### Scenario: Allowed command runs and reports
- **WHEN** the lead calls lead_run with a command listed in [lead_run] commands
- **THEN** the call answers at once
- **AND** the check activity shows a running run of kind command with its output tail
- **AND** a notice reports the command's result

#### Scenario: Unlisted command is refused
- **WHEN** the lead calls lead_run with a command on neither list
- **THEN** the call is refused naming [lead_run] commands in .coding/checks.toml
- **AND** nothing queues or runs

### Requirement: A passing lead check counts for every plan whose merges it holds
When a lead check passes at a tip, Mnemo SHALL record the pass on every open plan whose landed merges, at least one, the tip contains, and SHALL then try to close each such plan whose steps are all done, adding the close or the reasons it cannot close yet to the lead check's notice; a plan the Integration check tick already tried SHALL NOT be tried twice. A failing lead check SHALL record nothing. When a lead check ends and a merge asked for another, Mnemo SHALL start one more while any open plan still has a lone Integration check step or waits only on a lead check.

**Why:** The close gate needs a durable record of the pass: the check activity keeps only recent runs in memory, so a restart between the pass and the close would lose the evidence. Recording on every covered plan rather than only the plan whose merge started the run lets one lead check serve plans that finished together, and trying the close at once means the lead does not have to call plan_step_done only to retry it.

**Decisions:**
- The record is written without the merge lock, because the close compares merges itself; only the close attempt holds the merge lock, as the Integration check tick does.

**History:**
- 2026-12-29 · added · plan 46d0c91a "A plan closes only after a passing lead check and the lead's recorded closing verification" · a passing lead check is recorded on every plan it covers and retries their close · [change](../../changes/archive/2026-12-29-46d0c91a-a-plan-closes-only-after-a-passing-lead-c/)

#### Scenario: One lead check serves two plans
- **WHEN** two plans have every step done and their merges in the lead tip
- **WHEN** a lead check passes
- **THEN** both plans record the pass
- **AND** both plans close and the notice says so

#### Scenario: A failing lead check records nothing
- **WHEN** a lead check fails
- **THEN** no plan records a pass
- **AND** no plan closes

### Requirement: team_status sums up the check runs that concern the question
team_status SHALL show the run on the machine now and the runs that wait in line, whichever worker was asked about, and at most the three newest finished runs that concern the question: for one worker its own runs, for a plan the runs of its workers and the runs that check no worker, and otherwise all runs. A finished run SHALL show its result, the counts of its passed, flaky and skipped commands, and each failed command with its whole detail. The full recent runs SHALL be returned when `include` names check_runs.

**Why:** Every team_status answer carried the machine's last five runs with every passed command and the names of all tests that passed on a rerun, whichever worker was asked about: almost half of all characters team_status returned in eight days, and 95 % of one answer about a single worker. A lead acts on failures and on what is running or waiting, so those stay whole. Rejected: leaving finished runs out entirely, because a notice cut by the Monitor tool is then the only place that names the failing test.

**Decisions:**
- Names of flaky tests are not in the short form: Mnemo files them in the backlog.
- The run on the machine always shows, because it is why another run waits.

**History:**
- 2026-12-31 · added · plan c269d250 "team_status answers short and names the parts to ask for" · team_status shows only the runs that concern the question, with passes as counts and failures in full. · [change](../../changes/archive/2026-12-31-c269d250-team-status-answers-short-and-names-the-p/)

#### Scenario: One worker is asked about
- **WHEN** the last five runs checked other workers
- **WHEN** the lead calls team_status with a worker id that has one earlier run among the kept runs
- **THEN** only that worker's run shows
- **AND** no other worker's finished run shows

#### Scenario: A failure stays whole
- **WHEN** the asked worker's last run has one failed and three passed commands
- **THEN** the failed command shows with its whole detail
- **AND** the passed commands show as the count 3

#### Scenario: The full runs on request
- **WHEN** the lead calls team_status with include check_runs
- **THEN** the last five runs show with every command and its run time

## History

- 2026-12-04 · plan adae23e3 "A Markdown-only change still runs the checks whose [paths] claim it" · modified "A run skips the commands a change cannot affect" — a Markdown-only change now runs the commands whose [paths] globs match it · [change](../../changes/archive/2026-12-04-adae23e3-a-markdown-only-change-still-runs-the-che/)
- 2026-12-08 · plan 9d256baa "Lead feedback from FactoryGame: rerun on the lead check, failing tests up front, team_delete, quieter stale-base, early spec conflicts, self-ticking integration step, checks.toml docs" · added "A failed check's notice leads with the failing tests" — failed-check notices name failing tests first · [change](../../changes/archive/2026-12-08-9d256baa-lead-feedback-from-factorygame-rerun-on-t/)
- 2026-12-18 · plan 8a3f8b06 "Live output pane: lead_run tool, output tail in the summary, rebuild log, Claude Desktop pane" · added "The lead can run one allowed command through the check line" — Added lead_run and the command check-run kind. (revised during plan); modified "The command list follows the checks file and the audience" — Named lead_run as outside the audience rule.; modified "Check runs queue on one machine-wide line" — lead_run joins the machine-wide line. (revised during plan); modified "The Checks view shows the run and the line" — The Checks view also shows lead_runs, labelled Lead run.; modified "A run is judged on the tree it ran on" — Scoped the wording to lead check runs; a lead_run follows its exit code.; Purpose: Purpose names lead_run as a single command on the check line, not a check run.; Purpose: Purpose names lead_run as a single command on the check line, not a check run, and scopes "a run" to check runs.; Purpose: Purpose names lead_run as a single command on the check line, not a check run, and scopes "a run" to check runs. · [change](../../changes/archive/2026-12-18-8a3f8b06-live-output-pane-lead-run-tool-output-tai/)
- 2026-12-29 · plan 46d0c91a "A plan closes only after a passing lead check and the lead's recorded closing verification" · added "A passing lead check counts for every plan whose merges it holds" — a passing lead check is recorded on every plan it covers and retries their close; Purpose: the Purpose names the passing lead check a run records for the plan close gate · [change](../../changes/archive/2026-12-29-46d0c91a-a-plan-closes-only-after-a-passing-lead-c/)
- 2026-12-31 · plan c269d250 "team_status answers short and names the parts to ask for" · added "team_status sums up the check runs that concern the question" — team_status shows only the runs that concern the question, with passes as counts and failures in full. · [change](../../changes/archive/2026-12-31-c269d250-team-status-answers-short-and-names-the-p/)

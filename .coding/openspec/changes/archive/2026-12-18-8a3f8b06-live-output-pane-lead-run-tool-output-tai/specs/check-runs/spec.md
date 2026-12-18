## ADDED Requirements

### Requirement: The lead can run one allowed command through the check line
Mnemo SHALL offer the lead a lead_run tool that runs one exact command listed in .coding/checks.toml `commands` or its `[lead_run] commands` table in the lead checkout itself, waiting its turn on the machine's check line under its own key with at most one at a time, streaming its output into the check activity as a run of kind command, and reporting the exit result in a notice. A lead_run is not a lead check run: the lead check's snapshot and tree-comparison rules do not apply to it, it MUST record nothing on any worker or the lead branch, tick no plan step, and a command on neither list MUST be refused without running.

**Why:** Long builds and test runs the lead started in a shell were invisible to the user, who saw nothing for many minutes. Running them through Mnemo puts their live output in the Checks view and the Claude Code output pane in every project. Arbitrary shell text was rejected because an MCP tool would bypass Claude Code's own command permission prompts; a committed allow-list keeps the human in control.

**Decisions:**
- Runs in the lead checkout itself, not a snapshot: the lead wants its real tree built, and nothing is judged or recorded from the result, so the lead check's snapshot rule does not apply.
- Shares the machine line with check runs because it is just as heavy.
- The result follows the exit code; changed files are only mentioned in the notice.
- Superseded during plan 8a3f8b06: "Mnemo SHALL offer the lead a lead_run tool that runs one exact command listed in .coding/checks.toml `commands` or its `[lead_run] commands` table in the lead c…" — rejected because The drift preview read the first text as conflicting with the lead check's snapshot rule; it now says a lead_run is not a lead check run.

#### Scenario: Allowed command runs and reports
- **WHEN** the lead calls lead_run with a command listed in [lead_run] commands
- **THEN** the call answers at once
- **AND** the check activity shows a running run of kind command with its output tail
- **AND** a notice reports the command's result

#### Scenario: Unlisted command is refused
- **WHEN** the lead calls lead_run with a command on neither list
- **THEN** the call is refused naming [lead_run] commands in .coding/checks.toml
- **AND** nothing queues or runs

## MODIFIED Requirements

### Requirement: The command list follows the checks file and the audience
A check run SHALL execute the commands of the project's `.coding/checks.toml` for its audience: a worker run and a merge train run the worker scope, a lead check run the worker and lead scopes, and an on-request lead check run every command. A branch's own `.coding/checks.toml` SHALL NOT silently extend a worker's list: the lead's list runs in the lead's order, and a command only the branch lists is appended with a note on the notice saying why the branch's list was not adopted. A lead_run (a run of kind command) is not a check run: it SHALL run only the one allowed command the lead named, and audiences do not apply to it.

**Why:** The checks file is a project asset the lead edits, and a worker branch that edits it could otherwise raise or lower its own bar — including deleting the command that fails. Running the lead's list keeps the bar where the lead put it while still letting a branch add a command the lead has not adopted yet, which is the case the appended command exists for. The audiences are what make one file serve three costs: a worker run must stay cheap, the lead's own run is where the slow end-to-end work belongs, and a human-requested run is the one place everything runs. lead_run shares the machine line but is a single command the lead asked for, so it is named here to keep the two apart.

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

### Requirement: Check runs queue on one machine-wide line
Every check run — a worker's, a merge train's, the missing-check run, the merge gate's and the lead's — and every lead_run SHALL take its place in one machine-wide line with a fixed number of slots, and a second request for the same subject while its run is queued or running SHALL be refused with the subject and its place in the line. The line SHALL also be guarded by a lock directory under the config dir, so a second Mnemo instance on the machine waits for the first rather than starting a competing run. A full run SHALL use all but one of the machine's heavy slots, so a single heavy command started elsewhere always finds a slot.

**Why:** Two full runs in one repository fight over the same `target/` and `node_modules` and produce failures neither of them would produce alone, and two Mnemo windows on one project used to start exactly that. One line plus the shared lock directory makes the machine's runs behave like one queue no matter which window asked. Reserving one heavy slot is the same argument at a smaller scale: a worker's own `cargo test` or a mutation run must not starve behind a run that took every slot, so the run never claims the last one. A lead_run is a build or full test run in the same repository, so it joins the same line rather than competing with it.

**Decisions:**
- A request registers in the line synchronously, before its background task is spawned, so the order tasks happen to start in cannot reorder the queue.
- Waiting is reported, never silent: the start answer and the finished notice both say how long the run waited for the machine.
- A lead_run has its own subject key, so a lead check and a lead_run may both be in line, but never two lead_runs.
- Superseded during plan 8a3f8b06: "Every check run — a worker's, a merge train's, the missing-check run, the merge gate's and the lead's — and every lead_run SHALL take its place in one machine-w…" — rejected because The first revision listed only the new scenario and would have dropped the requirement's existing scenarios and decisions.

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

### Requirement: The Checks view shows the run and the line
The window SHALL show what the machine's check runs and lead_runs are doing: the run on the machine now with its subject, its commands, each command's live tail, the runs that wait in line in order, and the last finished runs with each command's result and run time; a lead_run shows as its own kind, "Lead run". A run that stopped unexpectedly or was cancelled by a worker's stop SHALL appear with that outcome rather than as a failure, and this picture SHALL be memory-only, never part of the ledger.

**Why:** A run takes minutes, and without a live picture the lead cannot tell a slow run from a stuck one, or a wait in line from a run that never started. The view is fed by the same transitions that drive the notices, so the panel and the notice cannot tell different stories. It stays out of `team.json` because it is a picture of the moment — a restart must not resurrect a run that no longer exists. A lead_run shares the line, so it shares the picture; labelling it separately keeps a lead's build from reading as a worker's check.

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

### Requirement: A run is judged on the tree it ran on
A lead check run SHALL run on a snapshot of the lead branch at the tip it names, and a command that exits zero counts as passed when its before and after content trees differ only in the lead's own bookkeeping paths. When the lead branch moved while the run went on, the notice SHALL say that the result is for the older tip. A check run's result SHALL be bound to the tip it ran on, never to whatever the branch reads at the time the lead sees the notice.

**Why:** The lead's checkout changes while the checks run — the lead keeps writing plans, ledgers and reports — so judging a command by "did the working tree change" would fail every lead check run for bookkeeping no check is about. The snapshot plus the bookkeeping exception is what makes the lead check meaningful without loosening the worker rule, where any change under the checkout is a real one. Naming the tip on a moved branch is the honest half: the pass is real, it just is not a statement about what the lead branch holds now. A lead_run is not judged this way: it records nothing, so its result simply follows the exit code.

**Decisions:**
- The lead check runs in a prepared snapshot (`LEAD_SNAPSHOT_DIR`), not in the lead's own checkout; the worker check keeps the committed-tip rule and refuses a dirty checkout.
- Lead bookkeeping paths are the exception the notice names, not a silent tolerance (DECISION 29b81e32).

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


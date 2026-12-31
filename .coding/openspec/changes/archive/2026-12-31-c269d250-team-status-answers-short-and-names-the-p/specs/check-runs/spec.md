## ADDED Requirements

### Requirement: team_status sums up the check runs that concern the question
team_status SHALL show the run on the machine now and the runs that wait in line, whichever worker was asked about, and at most the three newest finished runs that concern the question: for one worker its own runs, for a plan the runs of its workers and the runs that check no worker, and otherwise all runs. A finished run SHALL show its result, the counts of its passed, flaky and skipped commands, and each failed command with its whole detail. The full recent runs SHALL be returned when `include` names check_runs.

**Why:** Every team_status answer carried the machine's last five runs with every passed command and the names of all tests that passed on a rerun, whichever worker was asked about: almost half of all characters team_status returned in eight days, and 95 % of one answer about a single worker. A lead acts on failures and on what is running or waiting, so those stay whole. Rejected: leaving finished runs out entirely, because a notice cut by the Monitor tool is then the only place that names the failing test.

**Decisions:**
- Names of flaky tests are not in the short form: Mnemo files them in the backlog.
- The run on the machine always shows, because it is why another run waits.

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


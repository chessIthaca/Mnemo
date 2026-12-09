# external-lead: text before plan 9d256baa

### Requirement: Mnemo runs the full checks for the lead
The lead tool team_run_checks SHALL run the .coding/checks.toml commands in a worker's checkout, or in the lead checkout, through the machine heavy-command slots, record each result on the worker's tip and report through a notice. A command the lead's [scope] table marks "lead" SHALL run only on the lead check; a command marked "on_request" SHALL run only on a lead check started with on_request true, which the lead passes only when the human asked; every other command is a worker check and SHALL run on worker runs, merge trains and the lead check. Only worker checks SHALL be required for team_merge. Mnemo SHALL start a worker run itself after a review with no open findings whose tip lacks passing checks, and team_merge SHALL refuse while it runs or waits. For a worker or merge train whose change touches only Markdown files, Mnemo SHALL record every command as passed with a detail saying it was skipped as a documentation-only change, without running it; a worker run or merge train SHALL skip a command whose [paths] globs match none of its changed files, recording it as passed with that reason. When a local worker's cargo test command fails and its failing tests pass on one rerun of just those tests, Mnemo SHALL record the check as passed with a detail naming the flaky tests and SHALL record each flaky test as a backlog item; a test that fails again SHALL fail the check. At most one full check run of local checkouts SHALL run its commands on a machine at a time; the others SHALL wait in arrival order and say so. Within a local run, commands the [lanes] table puts in different lanes SHALL run at the same time, each non-main lane with its own cargo target directory, and the notice SHALL list results in the configured order. When the run frees and two or more local reviewed workers are waiting, Mnemo SHALL check them together on a merge train built from the lead branch tip and, on a pass, record each command as passed on each member's own tip with a detail naming the train; a member that conflicts SHALL run alone, and a failed train SHALL record nothing and fall back to single runs.

**Why:** Review rounds showed the checks either not run at the end or run inconsistently, while each worker's full run cost about 22 minutes. Mnemo runs them instead: per-worker checks on request, the full set once at the reviewed tip, a flake retried once and told apart from a real failure, and merge trains that skip commands no member's change can touch. The check result then becomes evidence attached to a tip rather than a claim in a summary, and the merge waits for it.

**History:**
- 2026-11-22 · added · plan e5d93df3 "Workers start fresh and review rounds run faster" · The lead tool team_run_checks SHALL run every .coding/checks.toml command in a worker's checkout, or in the lead… · [change](../../changes/archive/2026-11-22-e5d93df3-workers-start-fresh-and-review-rounds-run/)
- 2026-11-29 · modified · plan f8088ffd "Mnemo effectiveness: cheaper checks, flake handling, reliable agent hand-off,…" · The lead tool team_run_checks SHALL run every .coding/checks.toml command in a worker's checkout, or in the lead… · [change](../../changes/archive/2026-11-29-f8088ffd-mnemo-effectiveness-cheaper-checks-flake/)
- 2026-11-29 · modified · plan 45986677 "Faster check runs: per-worker checks only, lead-only and on-request commands,…" · The lead tool team_run_checks SHALL run the .coding/checks.toml commands in a worker's checkout, or in the lead… · [change](../../changes/archive/2026-11-29-45986677-faster-check-runs-per-worker-checks-only/)

#### Scenario: Clean review triggers the checks
- **WHEN** the lead records a review with no open findings
- **WHEN** the tip has no passing checks
- **THEN** Mnemo runs the worker checks and sends a notice
- **AND** team_merge succeeds once they passed

#### Scenario: Merge waits
- **WHEN** Mnemo is running or queuing a worker's checks
- **WHEN** the lead calls team_merge
- **THEN** the merge is refused until the notice

#### Scenario: Documentation-only change
- **WHEN** a worker's change touches only Markdown files
- **THEN** every check is recorded as passed with a skipped detail
- **AND** no check command runs
- **AND** the notice says the checks were skipped as a documentation-only change

#### Scenario: A test passes on rerun
- **WHEN** a worker's cargo test check fails on named tests
- **WHEN** those tests pass on one rerun
- **THEN** the check is recorded as passed with a detail naming the flaky tests
- **AND** a backlog item records each flaky test

#### Scenario: A test fails again
- **WHEN** a worker's cargo test check fails on named tests
- **WHEN** one of them fails again on the rerun
- **THEN** the check is recorded as failed

#### Scenario: One check run at a time
- **WHEN** two local workers' checks start together
- **THEN** the second runs its commands only after the first finished
- **AND** its start answer says it is queued behind one check run

#### Scenario: Merge train passes
- **WHEN** two local reviewed workers wait for their checks when the run frees
- **THEN** Mnemo checks them in one run on a train from the lead tip
- **AND** each worker's checks are recorded passed on its own tip naming the train
- **AND** team_merge succeeds for both

#### Scenario: Lead-only and on-request commands
- **WHEN** checks.toml marks a command lead and another on_request
- **THEN** a worker run and a merge train run neither
- **AND** the lead check runs the lead command and reports the on_request one as not run
- **AND** a lead check with on_request true runs both

#### Scenario: Train skips by paths
- **WHEN** a merge train's members changed only files no [paths] entry of a command matches
- **THEN** that command is recorded passed as skipped on every member without running

#### Scenario: Lanes run together
- **WHEN** checks.toml puts clippy in lane clippy and cargo test in main
- **THEN** both run at the same time
- **AND** clippy builds in <checkout>/target/lane-clippy
- **AND** the notice lists results in checks.toml order

### Requirement: The lead sees stale bases and uncommitted lead files
team_status SHALL report, for an unmerged implementation worker, how many lead-branch commits its branch lacks, and team_check and team_merge SHALL repeat that report without refusing. A dispatch SHALL warn when the lead checkout has uncommitted files under .coding/ outside the plans, reviews, knowledge and laya folders.

**Why:** A worker started from an old base, or from a lead branch whose edits are still uncommitted, reviews, checks and merges the wrong tree — the FactoryGame stale-base failure of 2026-11-22. Reporting how many lead commits a worker's branch lacks and which lead files are uncommitted lets the lead see it before the merge instead of after.

**History:**
- 2026-11-22 · added · plan e5d93df3 "Workers start fresh and review rounds run faster" · team_status SHALL report, for an unmerged implementation worker, how many lead-branch commits its branch lacks, and… · [change](../../changes/archive/2026-11-22-e5d93df3-workers-start-fresh-and-review-rounds-run/)

#### Scenario: Stale worker
- **WHEN** a worker has commits
- **WHEN** the lead branch has two commits the worker lacks
- **THEN** team_status shows stale_base 2
- **AND** team_merge still merges

#### Scenario: Uncommitted lead notes
- **WHEN** the lead checkout has an untracked .coding/notes.md
- **WHEN** the lead dispatches
- **THEN** the dispatch result warns and names .coding/notes.md

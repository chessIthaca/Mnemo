## ADDED Requirements

### Requirement: The lead can delete workers it no longer needs
The lead tool team_delete SHALL delete the named workers through the same deletion Mnemo2's delete dialog uses. With preview true it SHALL report each worker's branch, checkout, unmerged commits, uncommitted work and any reason it cannot be deleted, and SHALL delete nothing. Otherwise it SHALL refuse a worker whose unmerged or uncommitted work would be lost unless discard_work is true, SHALL always refuse a worker with a merge in progress or a running proof, and SHALL report one result per worker. plan_abandon SHALL tell the lead that the plan's workers remain and that team_delete removes them.

**Why:** After abandoning a plan the FactoryGame lead had no tool to remove its stopped workers and branches, so it used raw git, which the lead skill forbids and which bypasses the per-worker checks that keep shared or busy checkouts safe. Exposing the existing dialog deletion as a lead tool, with a preview and an explicit discard flag, gives the lead the safe path. A cleanup built into plan_abandon was rejected: abandoning a plan should not destroy work as a side effect.

#### Scenario: Preview deletes nothing
- **WHEN** the lead calls team_delete with preview true for a stopped worker
- **THEN** the result lists its branch, checkout and unmerged commits
- **AND** the worker still exists

#### Scenario: Unmerged work is protected
- **WHEN** a worker has unmerged commits
- **WHEN** the lead calls team_delete without discard_work
- **THEN** that worker is refused and its branch stays

#### Scenario: A stopped worker is removed
- **WHEN** the lead calls team_delete for a stopped worker with no unmerged work
- **THEN** its record, checkout and branch are gone

## MODIFIED Requirements

### Requirement: Mnemo runs the full checks for the lead
The lead tool team_run_checks SHALL run the .coding/checks.toml commands in a worker's checkout, or in the lead checkout, through the machine heavy-command slots, record each result on the worker's tip and report through a notice. A command the lead's [scope] table marks "lead" SHALL run only on the lead check; a command marked "on_request" SHALL run only on a lead check started with on_request true, which the lead passes only when the human asked; every other command is a worker check and SHALL run on worker runs, merge trains and the lead check. Only worker checks SHALL be required for team_merge. Mnemo SHALL start a worker run itself after a review with no open findings whose tip lacks passing checks, and team_merge SHALL refuse while it runs or waits. For a worker or merge train whose change touches only Markdown files, Mnemo SHALL record every command as passed with a detail saying it was skipped as a documentation-only change, without running it; a worker run or merge train SHALL skip a command whose [paths] globs match none of its changed files, recording it as passed with that reason. When a cargo test command fails in a local worker run or in the lead check and its failing tests pass on one rerun of just those tests, Mnemo SHALL count the command as passed with a detail naming the flaky tests and SHALL record each flaky test as a backlog item; a test that fails again SHALL fail the check. A merge train SHALL NOT rerun: a failed train falls back to single worker runs, which do. At most one full check run of local checkouts SHALL run its commands on a machine at a time; the others SHALL wait in arrival order and say so. Within a local run, commands the [lanes] table puts in different lanes SHALL run at the same time, each non-main lane with its own cargo target directory, and the notice SHALL list results in the configured order within its failing and passing groups. When the run frees and two or more local reviewed workers are waiting, Mnemo SHALL check them together on a merge train built from the lead branch tip and, on a pass, record each command as passed on each member's own tip with a detail naming the train; a member that conflicts SHALL run alone, and a failed train SHALL record nothing and fall back to single runs.

**Why:** The FactoryGame lead's merge was blocked on 2026-12-08 by a test that timed out once on a busy machine during the lead check, which unlike a worker run never reran it, so the lead had to rerun it by hand. The one-rerun rule already exists for worker runs; extending it to the lead check closes the gap without retrying whole runs. A marker-driven retry setting in checks.toml was rejected: it would be narrower than the existing any-failing-test rerun and project-specific.

**Decisions:**
- The lead check's flaky backlog item names `worker: lead`; merge trains keep no rerun because their failure already falls back to single runs that rerun.
- Remote worker runs stay without a rerun: the node's check tool returns no full output to read the failing names from.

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

#### Scenario: A flaky test on the lead check
- **WHEN** a lead check's cargo test fails one test
- **WHEN** that test passes on its single rerun
- **THEN** the notice reports the command as passed and names the flaky test
- **AND** a Flaky test backlog item names it

### Requirement: The lead sees stale bases and uncommitted lead files
team_status SHALL report, for an unmerged implementation worker whose branch lacks lead-branch commits that change files outside Mnemo's own bookkeeping (.coding/plans, reviews, knowledge, openspec, laya and the backlog), how many lead-branch commits its branch lacks and which of those changed files the worker's branch also changes, and team_check and team_merge SHALL repeat that report without refusing. Lead commits that change only that bookkeeping SHALL NOT be reported, and a Git error SHALL fall back to the plain commit count rather than hide the report. A dispatch SHALL warn when the lead checkout has uncommitted files under .coding/ outside the plans, reviews, knowledge and laya folders.

**Why:** Every merge reported 'stale base: N commits' even when the missing commits were Mnemo's own bookkeeping commits or touched files the worker never changes, so the warning became noise the FactoryGame lead learned to ignore. Filtering out bookkeeping and naming overlapping files keeps the warning for the case it exists for — a worker checked without lead changes to its own files — while a Git error still reports the plain count. Dropping the warning whenever files do not overlap was rejected: a non-overlapping change can still break the worker semantically, so it stays as a softer line.

#### Scenario: Stale worker
- **WHEN** a worker has commits
- **WHEN** the lead branch has two commits changing source files the worker lacks
- **THEN** team_status shows stale_base 2
- **AND** team_merge still merges

#### Scenario: Only bookkeeping moved
- **WHEN** the lead branch's missing commits change only .coding/plans and .coding/reviews
- **THEN** team_status shows no stale_base

#### Scenario: Overlap is named
- **WHEN** a missing lead commit changes src/a.rs
- **WHEN** the worker's branch also changes src/a.rs
- **THEN** the stale-base line names src/a.rs

#### Scenario: Uncommitted lead notes
- **WHEN** the lead checkout has an untracked .coding/notes.md
- **WHEN** the lead dispatches
- **THEN** the dispatch result warns and names .coding/notes.md


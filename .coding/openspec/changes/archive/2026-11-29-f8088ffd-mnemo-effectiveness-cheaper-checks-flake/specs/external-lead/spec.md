## MODIFIED Requirements

### Requirement: The lead finishes a Claude Code agent worker
A worker handed to a Claude Code agent SHALL be finished by Mnemo when its registered agent hands back its report in the current run (a SubagentHandback call in its transcript), with that hand-back's message as its report, marking the worker completed and delivering the finished notice to the external lead. An agent whose transcript says it finished without a hand-back in the current run SHALL NOT be finished at once, because it may be waiting on its own background work; it SHALL be finished with its last message as the report only after it stays without a hand-back and without new transcript lines for the stall window. The lead MAY still call team_agent_done to report a failed run or to replace the report; after Mnemo finished the same run it SHALL NOT deliver a second notice. While such a worker is working, the agent gate SHALL allow the lead's Agent calls without asking.

#### Scenario: Agent worker reaches review
- **WHEN** the lead's agent committed in the worker's worktree
- **WHEN** the agent hands back its report
- **THEN** the worker is completed with the hand-back message as its report
- **AND** one finished notice reaches the lead
- **AND** team_check, team_review and team_merge work as for any worker

#### Scenario: Agent waits on its own background work
- **WHEN** the agent's transcript says it finished
- **WHEN** it has not handed back a report in the current run
- **THEN** the worker is not finished yet
- **AND** no finished notice is sent until it hands back or stays idle for the stall window

#### Scenario: Lead reports after Mnemo finished the run
- **WHEN** Mnemo finished an agent worker's run
- **WHEN** the lead calls team_agent_done with a report for that run
- **THEN** the worker keeps its completed state with the lead's report
- **AND** no second finished notice is sent

#### Scenario: Gate lets the agent run
- **WHEN** an agent-tier worker is working
- **WHEN** the gate-agent hook asks about subagent_type general-purpose
- **THEN** the decision is allow

### Requirement: Mnemo runs the full checks for the lead
The lead tool team_run_checks SHALL run every .coding/checks.toml command in a worker's checkout, or in the lead checkout, through the machine heavy-command slots, record each result on the worker's tip and report through a notice. Mnemo SHALL start this run itself after a review with no open findings whose tip lacks passing checks, and team_merge SHALL refuse while it runs. For a worker whose change against its merge base touches only Markdown files, Mnemo SHALL record every command as passed with a detail saying it was skipped as a documentation-only change, without running it. When a local worker's cargo test command fails and its failing tests pass on one rerun of just those tests, Mnemo SHALL record the check as passed with a detail naming the flaky tests and SHALL record each flaky test as a backlog item; a test that fails again SHALL fail the check.

#### Scenario: Clean review triggers the checks
- **WHEN** the lead records a review with no open findings
- **WHEN** the tip has no passing checks
- **THEN** Mnemo runs the checks and sends a notice
- **AND** team_merge succeeds once they passed

#### Scenario: Merge waits
- **WHEN** Mnemo is running a worker's checks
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

### Requirement: Mnemo runs the full checks for the lead
The lead tool team_run_checks SHALL run every .coding/checks.toml command in a worker's checkout, or in the lead checkout, through the machine heavy-command slots, record each result on the worker's tip and report through a notice. Mnemo SHALL start this run itself after a review with no open findings whose tip lacks passing checks, and team_merge SHALL refuse while it runs or waits. For a worker whose change against its merge base touches only Markdown files, Mnemo SHALL record every command as passed with a detail saying it was skipped as a documentation-only change, without running it. When a local worker's cargo test command fails and its failing tests pass on one rerun of just those tests, Mnemo SHALL record the check as passed with a detail naming the flaky tests and SHALL record each flaky test as a backlog item; a test that fails again SHALL fail the check. At most one full check run of local checkouts SHALL run its commands on a machine at a time; the others SHALL wait in arrival order and say so. When the run frees and two or more local reviewed workers are waiting, Mnemo SHALL check them together on a merge train built from the lead branch tip and, on a pass, record each command as passed on each member's own tip with a detail naming the train; a member that conflicts SHALL run alone, and a failed train SHALL record nothing and fall back to single runs.

#### Scenario: Clean review triggers the checks
- **WHEN** the lead records a review with no open findings
- **WHEN** the tip has no passing checks
- **THEN** Mnemo runs the checks and sends a notice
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

#### Scenario: Merge train fails
- **WHEN** a merge train's checks fail
- **THEN** nothing is recorded on its members
- **AND** each member runs its own checks next


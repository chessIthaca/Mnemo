# External lead

## Purpose
How a Claude Code session becomes Mnemo2's lead for a project through the mnemo2-mcp helper, keeps that role while any of its helpers is connected, and hands it back to the in-app lead.

## Requirements

### Requirement: Tool calls attach the external lead
The system SHALL attach the external lead to a project's team on the first MCP tools/call for that project, and SHALL NOT attach it for initialize, tools/list, ping or a notices read.

#### Scenario: Opening Claude Code
- **WHEN** Claude Code starts in a registered project and lists the Mnemo tools
- **THEN** the in-app lead keeps receiving worker notices

#### Scenario: First tool call
- **WHEN** a helper forwards a tools/call for the project
- **THEN** the external lead is attached and worker notices queue for it

### Requirement: A closing helper keeps the lead while another helper led
The system SHALL remember every helper id that made a tools/call while the external lead is attached, and a helper's detach on close SHALL release the lead only when no other remembered helper remains. A detach that names no helper SHALL release the lead.

#### Scenario: Second helper closes
- **WHEN** helpers a and b both made tool calls
- **WHEN** helper b closes
- **THEN** the external lead stays attached and its waiter keeps waiting

#### Scenario: Last helper closes
- **WHEN** helper a is the only remembered helper
- **WHEN** helper a closes
- **THEN** the external lead is released
- **AND** unread notices go to the in-app lead

#### Scenario: Anonymous detach
- **WHEN** a detach arrives without a helper id
- **THEN** the external lead is released

### Requirement: Idle external leads are released
The system SHALL release an external lead that made no Mnemo call for 10 minutes while no waiter runs, regardless of remembered helpers, and SHALL forget every remembered helper on any release.

#### Scenario: Crashed helper
- **WHEN** the only leading helper crashed without detaching
- **WHEN** 10 minutes pass with no call and no waiter
- **THEN** the external lead is released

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

### Requirement: Agent workers are observable
Every Claude Code agent worker SHALL show its agent phase (awaiting_launch, running, stalled or finished) in team_status and Mission Control from the moment it is handed to an agent. The lead SHALL be able to register a running Claude Code agent for a worker with team_agent_started. Mnemo SHALL then report the agent's transcript, last activity, tool calls, tokens and finish state in team_status, flag it stalled after ten silent minutes and notify the lead once per stall. The agent MAY post progress notes with team_progress, which land in the worker's log and as notices.

#### Scenario: Agent not launched yet
- **WHEN** a dispatch lands on a tier that runs as a Claude Code agent
- **WHEN** the lead has not launched the agent
- **THEN** team_status and Mission Control show the worker waiting for its Claude Code agent

#### Scenario: Stalled agent
- **WHEN** an agent worker is registered
- **WHEN** its transcript has not changed for ten minutes
- **THEN** team_status shows it stalled
- **AND** the lead gets one notice

#### Scenario: Progress note
- **WHEN** the agent calls team_progress with a note
- **THEN** the note is in the worker's log and reaches the lead

### Requirement: TeamManager integrates branches into workers
The lead tool team_integrate SHALL merge an existing local branch into a worker's branch in its checkout. A conflict SHALL abort the merge, leave the checkout unchanged and list the conflicting files.

#### Scenario: Conflict
- **WHEN** the named branch conflicts with the worker's branch
- **THEN** the merge is aborted and the conflicting files are listed
- **AND** the worker's tip is unchanged

### Requirement: The lead sees stale bases and uncommitted lead files
team_status SHALL report, for an unmerged implementation worker, how many lead-branch commits its branch lacks, and team_check and team_merge SHALL repeat that report without refusing. A dispatch SHALL warn when the lead checkout has uncommitted files under .coding/ outside the plans, reviews, knowledge and laya folders.

#### Scenario: Stale worker
- **WHEN** a worker has commits
- **WHEN** the lead branch has two commits the worker lacks
- **THEN** team_status shows stale_base 2
- **AND** team_merge still merges

#### Scenario: Uncommitted lead notes
- **WHEN** the lead checkout has an untracked .coding/notes.md
- **WHEN** the lead dispatches
- **THEN** the dispatch result warns and names .coding/notes.md

### Requirement: Mnemo runs the full checks for the lead
The lead tool team_run_checks SHALL run the .coding/checks.toml commands in a worker's checkout, or in the lead checkout, through the machine heavy-command slots, record each result on the worker's tip and report through a notice. A command the lead's [scope] table marks "lead" SHALL run only on the lead check; a command marked "on_request" SHALL run only on a lead check started with on_request true, which the lead passes only when the human asked; every other command is a worker check and SHALL run on worker runs, merge trains and the lead check. Only worker checks SHALL be required for team_merge. Mnemo SHALL start a worker run itself after a review with no open findings whose tip lacks passing checks, and team_merge SHALL refuse while it runs or waits. For a worker or merge train whose change touches only Markdown files, Mnemo SHALL record every command as passed with a detail saying it was skipped as a documentation-only change, without running it; a worker run or merge train SHALL skip a command whose [paths] globs match none of its changed files, recording it as passed with that reason. When a local worker's cargo test command fails and its failing tests pass on one rerun of just those tests, Mnemo SHALL record the check as passed with a detail naming the flaky tests and SHALL record each flaky test as a backlog item; a test that fails again SHALL fail the check. At most one full check run of local checkouts SHALL run its commands on a machine at a time; the others SHALL wait in arrival order and say so. Within a local run, commands the [lanes] table puts in different lanes SHALL run at the same time, each non-main lane with its own cargo target directory, and the notice SHALL list results in the configured order. When the run frees and two or more local reviewed workers are waiting, Mnemo SHALL check them together on a merge train built from the lead branch tip and, on a pass, record each command as passed on each member's own tip with a detail naming the train; a member that conflicts SHALL run alone, and a failed train SHALL record nothing and fall back to single runs.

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

### Requirement: The lead can read the live tier setup
The lead tool team_tiers SHALL return every tier's models in order with their health, effort, run as and current resolution. Mnemo SHALL tell the external lead when the tiers changed since it last read them, and its tool descriptions SHALL refresh through a tools/list_changed notification when the tool list changes, including after Mnemo2 restarts.

#### Scenario: Tier change reaches the lead
- **WHEN** Claude Code leads
- **WHEN** the user sets High to run as a Claude Code agent and saves
- **THEN** the lead receives tools/list_changed
- **AND** the next dispatch result says the tiers changed

#### Scenario: Health is visible
- **WHEN** a model hit its usage limit
- **THEN** team_tiers shows it unavailable until a time

### Requirement: Agent workers get their warm checkout through Claude Code's worktree isolation
When Claude Code leads and launches an agent worker's Agent with isolation "worktree", Mnemo's WorktreeCreate hook SHALL hand Claude Code the worker's Mnemo pool checkout and SHALL register the agent with the worker. Outside Mnemo work the hook SHALL create the folder Claude Code would create itself.

#### Scenario: Isolated agent worker
- **WHEN** an agent worker waits for its agent
- **WHEN** the lead launches an Agent with isolation "worktree"
- **THEN** the agent runs in the worker's pool checkout on its branch
- **AND** the worker records the agent's id

#### Scenario: Other isolated agent
- **WHEN** no agent worker waits for its agent
- **WHEN** an Agent starts with isolation "worktree"
- **THEN** the hook creates a folder under .claude/worktrees

### Requirement: Agent workers are handed back when their lead leaves
When the external lead detaches, or Mnemo2 starts without one, every agent worker whose agent was never launched or has stalled SHALL be handed back: it stops being an agent worker, becomes interrupted with the reason, keeps its record, branch, checkout and commits, and can be resumed on a Mnemo model. An agent that is still running SHALL be left alone.

#### Scenario: Lead leaves before launching
- **WHEN** an agent worker waits for its agent
- **WHEN** the external lead detaches
- **THEN** the worker is interrupted with the reason and is no longer an agent worker
- **AND** team_resume restarts it on its tier's Mnemo model with its branch and commits

#### Scenario: Running agent survives a detach
- **WHEN** an agent worker's agent is running and not stalled
- **WHEN** the external lead detaches
- **THEN** the worker stays an agent worker and keeps working

### Requirement: A remote Claude-agent worker's session is started by the lead
The dispatch answer for an agent-tier worker placed on a host SHALL carry a claude_session block naming the SSH connection, the node checkout and the prompt. Mnemo MUST NOT start the session or launch claude itself. Mnemo SHALL follow the session through the host node and finish the worker when the session ends its turn, and team_agent_done SHALL remain authoritative.

#### Scenario: Remote agent dispatch
- **WHEN** the lead dispatches an agent-tier worker that is placed on a linked host
- **THEN** the answer carries a claude_session block with target "ssh", the SSH connection, the node checkout path and the prompt
- **AND** the answer carries no claude_agent block and no launch token

#### Scenario: Session ends its turn
- **WHEN** the remote session's transcript on the host ends its turn
- **THEN** Mnemo finishes the worker with the session's last answer as the report

### Requirement: Agent workers are followed across turn ends
Mnemo SHALL keep following a local Claude Code agent worker whose run it closed. When the agent's transcript gains a new assistant record after the run closed, Mnemo SHALL move a Completed worker back to work by itself, so its earlier finished notice is no longer delivered. team_agent_started SHALL accept a Completed, InReview or Conflict agent worker and move it back to work. A read_back agent worker that ended its question turn SHALL show the agent phase waiting_on_lead until the lead answers.

#### Scenario: Resumed by SendMessage
- **WHEN** an agent worker's run was closed and the worker is Completed
- **WHEN** the lead continues the same agent with SendMessage and the agent writes again
- **THEN** the next watcher pass moves the worker back to Working with agent phase running
- **AND** a queued finished notice for the closed run is not delivered

#### Scenario: Re-registration after a turn end
- **WHEN** team_agent_started is called for a Completed agent worker
- **THEN** the registration is accepted and the worker works again

#### Scenario: Read-back questions
- **WHEN** a read_back agent worker ends its first turn before the lead has answered
- **THEN** team_status shows agent phase waiting_on_lead

### Requirement: Read tools never take the lead's notices
Mnemo2 SHALL NOT drain or append the external lead's queued notices on memory_search, search, search_read or the graph tools, and a memory_search that names a worker_id SHALL NOT count as the lead's recall.

#### Scenario: Agent reads while a notice waits
- **WHEN** a notice is queued for the external lead
- **WHEN** an agent calls memory_search
- **THEN** the answer carries no notice
- **AND** the lead's next team tool call or waiter delivers it

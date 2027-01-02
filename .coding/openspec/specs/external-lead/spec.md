# External lead

## Purpose
How a Claude Code session becomes Mnemo2's lead for a project through the mnemo2-mcp helper, keeps that role while any of its helpers is connected, and hands it back to the in-app lead.

## Requirements

### Requirement: Tool calls attach the external lead
The system SHALL attach the external lead to a project's team on the first MCP tools/call for that project, and SHALL NOT attach it for initialize, tools/list, ping or a notices read.

**Why:** A Claude Code session is the project's lead, but it only becomes one when it actually calls Mnemo: attaching on startup would hand the team to a session that listed tools and left. The first `tools/call` therefore attaches it, while initialize, tools/list, ping and a notices read do not, because listing tools is not leading.

**History:**
- 2026-11-05 · added · plan fb3abbfb "A closing helper only releases the lead when no other leading helper is left" · The system SHALL attach the external lead to a project's team on the first MCP tools/call for that project, and SHALL… · [change](../../changes/archive/2026-11-05-fb3abbfb-a-closing-helper-only-releases-the-lead-w/)

#### Scenario: Opening Claude Code
- **WHEN** Claude Code starts in a registered project and lists the Mnemo tools
- **THEN** the in-app lead keeps receiving worker notices

#### Scenario: First tool call
- **WHEN** a helper forwards a tools/call for the project
- **THEN** the external lead is attached and worker notices queue for it

### Requirement: A closing helper keeps the lead while another helper led
The system SHALL remember every helper id that made a tools/call while the external lead is attached, and a helper's detach on close SHALL release the lead only when no other remembered helper remains. A detach that names no helper SHALL release the lead.

**Why:** Claude Code runs several helper processes, each with its own MCP session, so the first helper to close used to detach the lead while the main session was still working. Remembering every helper that made a call and releasing only when the last one closes keeps the lead attached for as long as any session is leading, and the timeout stays as the fallback for a helper that crashes without closing at all.

**History:**
- 2026-11-05 · added · plan fb3abbfb "A closing helper only releases the lead when no other leading helper is left" · The system SHALL remember every helper id that made a tools/call while the external lead is attached, and a helper's… · [change](../../changes/archive/2026-11-05-fb3abbfb-a-closing-helper-only-releases-the-lead-w/)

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

**Why:** A helper that crashes leaves no close message, so without a timer the project would stay in external-lead mode forever and the in-app lead would never see its notices again. The idle release, skipped while a waiter is running, is the backstop that returns the project to the in-app lead.

**History:**
- 2026-11-05 · added · plan fb3abbfb "A closing helper only releases the lead when no other leading helper is left" · The system SHALL release an external lead that made no Mnemo call for 10 minutes while no waiter runs, regardless of… · [change](../../changes/archive/2026-11-05-fb3abbfb-a-closing-helper-only-releases-the-lead-w/)

#### Scenario: Crashed helper
- **WHEN** the only leading helper crashed without detaching
- **WHEN** 10 minutes pass with no call and no waiter
- **THEN** the external lead is released

### Requirement: The lead finishes a Claude Code agent worker
A worker handed to a Claude Code agent SHALL be finished by Mnemo when its registered agent hands back its report in the current run (a SubagentHandback call in its transcript), with that hand-back's message as its report, marking the worker completed and delivering the finished notice to the external lead. An agent whose transcript says it finished without a hand-back in the current run SHALL NOT be finished at once, because it may be waiting on its own background work; it SHALL be finished with its last message as the report only after it stays without a hand-back and without new transcript lines for the stall window. The lead MAY still call team_agent_done to report a failed run or to replace the report; after Mnemo finished the same run it SHALL NOT deliver a second notice. While such a worker is working, the agent gate SHALL allow the lead's Agent calls without asking.

**Why:** An agent worker runs in the lead's own runtime, so Mnemo cannot see it finish, and a worker left at "working" holds its pool and its plan step open. Finishing therefore goes through team_agent_done, which records the report and the checks it ran; since plan a2b8ee89 Mnemo also finishes the worker itself when the agent's transcript shows the run ended or the agent has handed back its report, so a crash or a stopped agent cannot leave the worker stuck. The gate keeps the agent from running a step whose checks have not passed.

**History:**
- 2026-11-22 · added · plan e21c4820 "A tier can run as a Claude Code agent (Opus, Sonnet, Haiku, Fable)" · A worker handed to a Claude Code agent SHALL become finished only through team_agent_done, which records the report,… · [change](../../changes/archive/2026-11-22-e21c4820-a-tier-can-run-as-a-claude-code-agent-opu/)
- 2026-11-23 · modified · plan a2b8ee89 "Mnemo owns the life of a worker it hands to a Claude Code agent" · A worker handed to a Claude Code agent SHALL be finished by Mnemo when its registered agent's transcript says it… · [change](../../changes/archive/2026-11-23-a2b8ee89-mnemo-owns-the-life-of-a-worker-it-hands/)
- 2026-11-29 · modified · plan f8088ffd "Mnemo effectiveness: cheaper checks, flake handling, reliable agent hand-off,…" · A worker handed to a Claude Code agent SHALL be finished by Mnemo when its registered agent hands back its report in… · [change](../../changes/archive/2026-11-29-f8088ffd-mnemo-effectiveness-cheaper-checks-flake/)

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

**Why:** In FactoryGame an agent worker sat at "working" with no activity, cost or progress, and the lead could not tell a stalled agent from a busy one; the Agent tool's task output could even stay empty while the real transcript lived under `~/.claude`. Registering the agent with its transcript and reporting a derived agent phase — awaiting launch, running, stalled, finished — in team_status and Mission Control makes an agent worker as visible as a Mnemo worker, without persisting a separate state.

**History:**
- 2026-11-22 · added · plan ca7f2177 "Claude Code agent workers are observable and work like Mnemo workers" · The lead SHALL be able to register a running Claude Code agent for a worker with team_agent_started. · [change](../../changes/archive/2026-11-22-ca7f2177-claude-code-agent-workers-are-observable/)
- 2026-11-23 · modified · plan a2b8ee89 "Mnemo owns the life of a worker it hands to a Claude Code agent" · Every Claude Code agent worker SHALL show its agent phase (awaiting_launch, running, stalled or finished) in… · [change](../../changes/archive/2026-11-23-a2b8ee89-mnemo-owns-the-life-of-a-worker-it-hands/)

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

**Why:** A worker's branch is often forked from another worker's, and the lead had no way to pull a sibling's finished branch into a worker that needs it, so it merged by hand in a checkout Mnemo was also using. team_integrate merges inside the worker's own checkout under Mnemo's lock and halts on conflicts rather than resolving them, because a conflict is a decision only the lead can make.

**History:**
- 2026-11-22 · added · plan ca7f2177 "Claude Code agent workers are observable and work like Mnemo workers" · The lead tool team_integrate SHALL merge an existing local branch into a worker's branch in its checkout. · [change](../../changes/archive/2026-11-22-ca7f2177-claude-code-agent-workers-are-observable/)

#### Scenario: Conflict
- **WHEN** the named branch conflicts with the worker's branch
- **THEN** the merge is aborted and the conflicting files are listed
- **AND** the worker's tip is unchanged

### Requirement: The lead sees stale bases and uncommitted lead files
team_status SHALL report, for an unmerged implementation worker whose branch lacks lead-branch commits that change files outside Mnemo's own bookkeeping (.coding/plans, reviews, knowledge, openspec, laya and the backlog), how many lead-branch commits its branch lacks and which of those changed files the worker's branch also changes: the first five names and the count of the rest, and all of them on request. team_check and team_merge SHALL repeat that report without refusing, but only when one of those files is also changed by the worker's branch or Git could not compare the branches; team_status SHALL name the team_integrate call only in those cases. Lead commits that change only that bookkeeping SHALL NOT be reported, and a Git error SHALL fall back to the plain commit count rather than hide the report. A dispatch SHALL warn when the lead checkout has uncommitted files under .coding/ outside the plans, reviews, knowledge and laya folders.

**Why:** Every merge reported 'stale base: N commits' even when the missing commits were Mnemo's own bookkeeping commits or touched files the worker never changes, so the warning became noise the FactoryGame lead learned to ignore. The warning matters when the lead changed a file the worker also changes after the worker branched, so the worker's checks ran without that change; when Git cannot compare the branches the plain count is shown rather than hidden. A softer line for lead changes to other files was kept at first, but it appeared on nearly every check and merge, and the lead check after the merge, which Mnemo now starts itself for a plan's Integration check, covers that combination. The count stays in team_status as status data. The names are cut to five because the lead decides on whether files overlap, and lists of up to 216 names filled its context.

**Decisions:**
- team_status shows five overlapping names and a count; `include` stale_overlap returns all of them.

**History:**
- 2026-11-22 · added · plan e5d93df3 "Workers start fresh and review rounds run faster" · team_status SHALL report, for an unmerged implementation worker, how many lead-branch commits its branch lacks, and… · [change](../../changes/archive/2026-11-22-e5d93df3-workers-start-fresh-and-review-rounds-run/)
- 2026-12-08 · modified · plan 9d256baa "Lead feedback from FactoryGame: rerun on the lead check, failing tests up front, team_delete, quieter stale-base, early spec conflicts, self-ticking integration step, checks.toml docs" · the stale-base report ignores bookkeeping-only commits and names overlapping files · [change](../../changes/archive/2026-12-08-9d256baa-lead-feedback-from-factorygame-rerun-on-t/)
- 2026-12-09 · modified · plan 31fa0f84 "FactoryGame follow-up: Mnemo starts the Integration lead check itself, and the stale-base line only appears when files overlap" · the stale-base line and hint appear only when files overlap or Git could not compare (revised during plan) · [change](../../changes/archive/2026-12-09-31fa0f84-factorygame-follow-up-mnemo-starts-the-in/)
- 2026-12-31 · modified · plan c269d250 "team_status answers short and names the parts to ask for" · team_status names the first five overlapping files and counts the rest. · [change](../../changes/archive/2026-12-31-c269d250-team-status-answers-short-and-names-the-p/)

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

#### Scenario: Many overlapping files
- **WHEN** missing lead commits and the worker's branch both change eight files
- **THEN** team_status names five of them and says three more
- **AND** team_status with include stale_overlap names all eight

#### Scenario: No overlap, no line
- **WHEN** the missing lead commits change only src/b.rs
- **WHEN** the worker's branch does not change src/b.rs
- **THEN** team_check and team_merge add no stale-base line
- **AND** team_status shows the stale_base count without a hint

#### Scenario: Uncommitted lead notes
- **WHEN** the lead checkout has an untracked .coding/notes.md
- **WHEN** the lead dispatches
- **THEN** the dispatch result warns and names .coding/notes.md

### Requirement: Mnemo runs the full checks for the lead
The lead tool team_run_checks SHALL run the .coding/checks.toml commands in a worker's checkout, or in the lead checkout, through the machine heavy-command slots, record each result on the worker's tip and report through a notice. A command the lead's [scope] table marks "lead" SHALL run only on the lead check; a command marked "on_request" SHALL run only on a lead check started with on_request true, which the lead passes only when the human asked; every other command is a worker check and SHALL run on worker runs, merge trains and the lead check. Only worker checks SHALL be required for team_merge. Mnemo SHALL start a worker run itself after a review with no open findings whose tip lacks passing checks, and team_merge SHALL refuse while it runs or waits. For a worker or merge train whose change touches only Markdown files, Mnemo SHALL record every command as passed with a detail saying it was skipped as a documentation-only change, without running it; a worker run or merge train SHALL skip a command whose [paths] globs match none of its changed files, recording it as passed with that reason. When a cargo test command fails in a local worker run or in the lead check and its failing tests pass on one rerun of just those tests, Mnemo SHALL count the command as passed with a detail naming the flaky tests and SHALL record each flaky test as a backlog item; a test that fails again SHALL fail the check. A merge train SHALL NOT rerun: a failed train falls back to single worker runs, which do. At most one full check run of local checkouts SHALL run its commands on a machine at a time; the others SHALL wait in arrival order and say so. Within a local run, commands the [lanes] table puts in different lanes SHALL run at the same time, each non-main lane with its own cargo target directory, and the notice SHALL list results in the configured order within its failing and passing groups. When the run frees and two or more local reviewed workers are waiting, Mnemo SHALL check them together on a merge train built from the lead branch tip and, on a pass, record each command as passed on each member's own tip with a detail naming the train; a member that conflicts SHALL run alone, and a failed train SHALL record nothing and fall back to single runs.

**Why:** The FactoryGame lead's merge was blocked on 2026-12-08 by a test that timed out once on a busy machine during the lead check, which unlike a worker run never reran it, so the lead had to rerun it by hand. The one-rerun rule already exists for worker runs; extending it to the lead check closes the gap without retrying whole runs. A marker-driven retry setting in checks.toml was rejected: it would be narrower than the existing any-failing-test rerun and project-specific.

**Decisions:**
- The lead check's flaky backlog item names `worker: lead`; merge trains keep no rerun because their failure already falls back to single runs that rerun.
- Remote worker runs stay without a rerun: the node's check tool returns no full output to read the failing names from.

**History:**
- 2026-11-22 · added · plan e5d93df3 "Workers start fresh and review rounds run faster" · The lead tool team_run_checks SHALL run every .coding/checks.toml command in a worker's checkout, or in the lead… · [change](../../changes/archive/2026-11-22-e5d93df3-workers-start-fresh-and-review-rounds-run/)
- 2026-11-29 · modified · plan f8088ffd "Mnemo effectiveness: cheaper checks, flake handling, reliable agent hand-off,…" · The lead tool team_run_checks SHALL run every .coding/checks.toml command in a worker's checkout, or in the lead… · [change](../../changes/archive/2026-11-29-f8088ffd-mnemo-effectiveness-cheaper-checks-flake/)
- 2026-11-29 · modified · plan 45986677 "Faster check runs: per-worker checks only, lead-only and on-request commands,…" · The lead tool team_run_checks SHALL run the .coding/checks.toml commands in a worker's checkout, or in the lead… · [change](../../changes/archive/2026-11-29-45986677-faster-check-runs-per-worker-checks-only/)
- 2026-12-08 · modified · plan 9d256baa "Lead feedback from FactoryGame: rerun on the lead check, failing tests up front, team_delete, quieter stale-base, early spec conflicts, self-ticking integration step, checks.toml docs" · the lead check reruns a failing test once like a worker run · [change](../../changes/archive/2026-12-08-9d256baa-lead-feedback-from-factorygame-rerun-on-t/)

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

### Requirement: The lead can read the live tier setup
The lead tool team_tiers SHALL return every tier's models in order with their health, effort, run as and current resolution. Mnemo SHALL tell the external lead when the tiers changed since it last read them, and its tool descriptions SHALL refresh through a tools/list_changed notification when the tool list changes, including after Mnemo2 restarts.

**Why:** Claude Code fetches tool descriptions once per MCP session, so a tier changed in Settings afterwards was invisible: the lead kept dispatching on the old description, and in FactoryGame it once pinned a model to dodge a tier that had already changed. team_tiers reads the live ladder with models in order, health, effort and run-as, so the lead can check the setup at the moment it dispatches instead of trusting a description from session start.

**History:**
- 2026-11-22 · added · plan e52e0be1 "The lead sees and follows the live tier setup" · The lead tool team_tiers SHALL return every tier's models in order with their health, effort, run as and current… · [change](../../changes/archive/2026-11-22-e52e0be1-the-lead-sees-and-follows-the-live-tier-s/)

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

**Why:** Agent workers ran in a Mnemo pool checkout while Claude Code believed they worked in the lead's folder, so every shell command needed its own `cd` and Claude Code could not show the agent's branch as its own. Launching with Claude Code's own worktree isolation and pointing its WorktreeCreate hook at the pool gives the agent a folder it owns and Mnemo the warm checkout it already had — one directory seen from both sides.

**History:**
- 2026-11-23 · added · plan 4d920eec "Claude Code agents run in warm Mnemo pools through Claude's own worktree…" · When Claude Code leads and launches an agent worker's Agent with isolation "worktree", Mnemo's WorktreeCreate hook… · [change](../../changes/archive/2026-11-23-4d920eec-claude-code-agents-run-in-warm-mnemo-pool/)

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

**Why:** When the external lead detaches or Mnemo2 restarts, an agent worker whose agent was never launched, or whose run already ended, would otherwise stay in an agent state with no agent and no session. Handing it back to an ordinary resumable worker turns a record nobody can finish into one the in-app lead can resume; a worker whose agent is still running is left alone, because its run is real work.

**History:**
- 2026-11-23 · added · plan a2b8ee89 "Mnemo owns the life of a worker it hands to a Claude Code agent" · When the external lead detaches, or Mnemo2 starts without one, every agent worker whose agent was never launched or has… · [change](../../changes/archive/2026-11-23-a2b8ee89-mnemo-owns-the-life-of-a-worker-it-hands/)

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

**Why:** Phase 3 of remote workers kept Claude-agent tiers local because an agent needs a Claude Code session and only the lead can start one. Phase 4 lets the lead start that session on a paired Windows or Mac host through the desktop app's SSH sessions, in the node's warm pool, while Mnemo tracks, finishes, checks, reviews and merges it from the hub exactly like a local agent worker.

**History:**
- 2026-11-26 · added · plan 5e64ccd5 "Remote workers, phase 4: Claude Code agent workers on a paired host" · The dispatch answer for an agent-tier worker placed on a host SHALL carry a claude_session block naming the SSH… · [change](../../changes/archive/2026-11-26-5e64ccd5-remote-workers-phase-4-claude-code-agent/)

#### Scenario: Remote agent dispatch
- **WHEN** the lead dispatches an agent-tier worker that is placed on a linked host
- **THEN** the answer carries a claude_session block with target "ssh", the SSH connection, the node checkout path and the prompt
- **AND** the answer carries no claude_agent block and no launch token

#### Scenario: Session ends its turn
- **WHEN** the remote session's transcript on the host ends its turn
- **THEN** Mnemo finishes the worker with the session's last answer as the report

### Requirement: Agent workers are followed across turn ends
Mnemo SHALL keep following a local Claude Code agent worker whose run it closed. When the agent's transcript gains a new assistant record after the run closed, Mnemo SHALL move a Completed worker back to work by itself, so its earlier finished notice is no longer delivered. team_agent_started SHALL accept a Completed, InReview or Conflict agent worker and move it back to work. A read_back agent worker that ended its question turn SHALL show the agent phase waiting_on_lead until the lead answers.

**Why:** An agent that ends its turn and is resumed by SendMessage keeps the same agent id, and Mnemo used to read the turn end as the end of the run: the worker stayed finished, or a stale finished notice landed after the agent was working again. Re-registration and a resumed agent therefore move the worker back to working by itself, and a read-back agent that asked its questions shows "waiting on lead" instead of looking stalled.

**History:**
- 2026-12-01 · added · plan e9cc916d "Follow a Claude Code agent worker that the lead resumes after its turn ended" · Mnemo SHALL keep following a local Claude Code agent worker whose run it closed. · [change](../../changes/archive/2026-12-01-e9cc916d-follow-a-claude-code-agent-worker-that-th/)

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

**Why:** An agent worker's memory_search or search call is a read, not the lead's turn, and draining the lead's queued notices into it would put the lead's mail in the worker's context and mark it read. The read tools therefore neither drain nor append the external lead's notices, so the lead's queue is untouched by its own workers.

**History:**
- 2026-12-01 · added · plan 4a17b387 "Let Claude Code agent workers use Mnemo's memory and code-search tools" · Mnemo2 SHALL NOT drain or append the external lead's queued notices on memory_search, search, search_read or the graph… · [change](../../changes/archive/2026-12-01-4a17b387-let-claude-code-agent-workers-use-mnemo-s/)

#### Scenario: Agent reads while a notice waits
- **WHEN** a notice is queued for the external lead
- **WHEN** an agent calls memory_search
- **THEN** the answer carries no notice
- **AND** the lead's next team tool call or waiter delivers it

### Requirement: team_status shows spec hygiene
team_status SHALL include a spec_hygiene line counting unowned files, uncommitted spec files, open drift findings and plans needing backfill whenever any count is non-zero, computed at most once a minute.

**Why:** The lead reads team_status constantly but never looked at git status of .coding/openspec or at ownership gaps, which is how FactoryGame's uncommitted spec merge and unowned monster code went unnoticed. A one-line summary there makes the debt visible without slowing the call.

**History:**
- 2026-12-04 · added · plan 95b64c9b "OpenSpec hygiene enforced by Mnemo: committed closes, ownership lint, spec History, revisions, drift pass, backfill" · spec_hygiene line in team_status · [change](../../changes/archive/2026-12-04-95b64c9b-openspec-hygiene-enforced-by-mnemo-commit/)

#### Scenario: Hygiene debt is shown
- **WHEN** a spec file is uncommitted
- **THEN** team_status carries spec_hygiene with 'uncommitted spec files 1'

#### Scenario: A clean project shows nothing
- **WHEN** all counts are zero
- **THEN** team_status has no spec_hygiene field

### Requirement: A missed recall is run for the lead and the plan is held
When an attached external lead calls plan_create without the required memory_search, Mnemo SHALL run that search on the plan's title and goal (and the bug-record search for a bug_fixing plan), record it as the lead's search, hold the plan as a draft, and refuse with the search results and the draft id, so that a retry with the draft id alone MUST pass the recall gate.

**Why:** The recall gate was the most frequent plan_create refusal and was reported only after the lead had written the whole plan, which the retry then rewrote unchanged. Running the search ourselves keeps the gate's purpose (the lead reads prior knowledge before the plan exists) without the rewrite. Rejected: silently creating the plan with the search appended, since the lead would never weigh the results before the plan exists.

**History:**
- 2026-12-06 · added · plan f189c640 "plan_create refusals stop costing a full plan rewrite: held drafts, one refusal for every gate, recall run on refusal" · The recall gate runs the missed search and holds the plan as a draft. · [change](../../changes/archive/2026-12-06-f189c640-plan-create-refusals-stop-costing-a-full/)

#### Scenario: Plan without recall
- **WHEN** an attached external lead calls plan_create with no memory_search since its last plan
- **THEN** the result is a refusal holding a draft id and memory_search results
- **AND** plan_create with only that draft id creates the plan

### Requirement: Lead tool replies are short by default
The claude_agent block SHALL hand the agent its full prompt as a file under .coding/tmp/agent-prompts/ with a prompt of at most 1,200 characters pointing to it. team_status SHALL answer with a short entry per worker, SHALL name in `more` the parts it left out of that answer, and SHALL return each part named in `include` as the whole record holds it; `detail` SHALL return the whole record without the opening prompt and brief unless `include` names them. The other team tools SHALL answer with the same short worker entry. Every stale-base line, and team_status's hint where one is given, SHALL name the team_integrate call that brings the worker up to date.

**Why:** Dispatch and audit replies carried the whole agent prompt (median 7 kB and 30 kB, 4 MB in total in FactoryGame), and team_status repeated finished work in every answer: 7.35 million characters in eight days over twelve lead sessions. Both filled the lead's context and forced compactions. Named parts keep everything reachable with one more call, and `more` tells the lead that a part exists. Rejected: dropping the prompt (the agent needs it), paging (a page number says nothing about its content), and only shortening without naming what is missing (the lead would take the short answer for the whole). The lead never used team_integrate because the stale-base line did not name it; hints at the moment of decision work, long documents do not. The hint rides only where a stale-base line is due (overlapping files or a Git error), so a bare stale_base count in team_status carries none.

**Decisions:**
- The parts extend the existing `include` parameter; there is no new tool.
- Empty findings and checks lists stay in an open worker's entry, because an empty list is information; null fields do not.
- A merged worker's entry holds its identity, plan step, merge commit and any error; the rest is on request.

**History:**
- 2026-12-06 · added · plan 55ffe93e "Lead round trips: follow waiter, queued merges, self-registering agents, auto bookkeeping, team_integrate at the moment of need, short replies" · Short replies: prompt files, include on team_status, team_integrate named at stale base. · [change](../../changes/archive/2026-12-06-55ffe93e-lead-round-trips-follow-waiter-queued-mer/)
- 2026-12-09 · modified · plan 31fa0f84 "FactoryGame follow-up: Mnemo starts the Integration lead check itself, and the stale-base line only appears when files overlap" · the team_integrate hint rides only where a stale-base line is due · [change](../../changes/archive/2026-12-09-31fa0f84-factorygame-follow-up-mnemo-starts-the-in/)
- 2026-12-31 · modified · plan c269d250 "team_status answers short and names the parts to ask for" · team_status answers short, names the parts it left out in `more`, and returns them on `include`. · [change](../../changes/archive/2026-12-31-c269d250-team-status-answers-short-and-names-the-p/)

#### Scenario: Audit dispatch
- **WHEN** the lead calls team_audit_dispatch
- **THEN** the reply is under 4 kB
- **AND** the agent prompt names the prompt file

#### Scenario: Stale worker
- **WHEN** team_merge reports a stale-base line for a worker
- **THEN** the line names team_integrate with that worker id and the lead branch

#### Scenario: Parts on request
- **WHEN** team_status answers without detail and `more` names the part checks
- **WHEN** the lead calls team_status again with include checks
- **THEN** the answer carries the worker's checks with their output, as detail returns them
- **AND** `more` no longer names checks

#### Scenario: Merged worker
- **WHEN** team_status lists a merged worker
- **THEN** its entry holds its id, kind, status, model, plan step and merge commit
- **AND** an error that says its cleanup did not finish still shows

### Requirement: team_resume keeps a Mnemo-run worker's runtime
While Claude Code leads, team_resume of a non-audit Mnemo worker onto a tier that runs as a Claude Code agent SHALL resume the worker on that tier's Mnemo model unless the lead passes claude_agent: true; with claude_agent: true it SHALL hand the step to the lead's agent and answer with the claude_agent block. Escalation and the usage-limit resume SHALL hand off as before.

**Why:** A lead resuming an interrupted Mnemo worker (for example after a Mnemo rebuild) wants it to continue where it ran; turning it into an agent changed its runtime unasked and hit the 3-agent cap. Rejected: falling back only at the cap (still changes runtime silently).

**Decisions:**
- User decision 2026-12-06: keep its runtime; the agent hand-off on team_resume is opt-in.

**History:**
- 2026-12-06 · added · plan 0f861a63 "team_resume keeps a Mnemo-run worker on Mnemo unless the lead asks for an agent" · [change](../../changes/archive/2026-12-06-0f861a63-team-resume-keeps-a-mnemo-run-worker-on-m/)

#### Scenario: plain resume stays on Mnemo
- **WHEN** the lead calls team_resume with tier high and no claude_agent for a Mnemo-run worker
- **THEN** the worker resumes on the high tier's Mnemo model and the answer carries no claude_agent block

#### Scenario: opt-in hand-off
- **WHEN** the lead calls team_resume with tier high and claude_agent true
- **THEN** the answer carries the claude_agent block and the worker becomes an agent worker

### Requirement: team_audit_dispatch says whether it continued an audit
team_audit_dispatch SHALL accept a `fresh` boolean and its answer SHALL state either which audit the new one continues or that it is a fresh audit and why; for a continued Claude Code audit agent the answer SHALL ask the lead to SendMessage that agent rather than launch a new one.

**Why:** The lead must know whether to launch a new agent or message an existing one; launching a fresh agent for a continuation would waste the kept context, and messaging a gone agent would stall the audit.

**History:**
- 2026-12-07 · added · plan cda8cd3c "A second audit of a task continues the first audit's agent" · team_audit_dispatch gains fresh and reports continuation. · [change](../../changes/archive/2026-12-07-cda8cd3c-a-second-audit-of-a-task-continues-the-fi/)

#### Scenario: Agent audit continued
- **WHEN** the earlier audit ran as the lead's Claude Code agent and the new one would too
- **THEN** the answer carries continue_agent with that agent's id and no launch token

### Requirement: The lead can query Mnemo's history with read-only SQL
Mnemo SHALL offer the lead a `history_query` tool that answers one read-only SELECT or WITH statement over an in-memory database built from the project's own history files (model calls, routing events, review findings, the live workers and their checks, the plan board and the backlog), SHALL describe the tables when called without a statement, SHALL refuse any statement that writes, attaches, sets a pragma or is a second statement, SHALL stop a query after 5 seconds, and SHALL return at most 200 rows with cells cut to 300 characters, saying when it cut.

**Why:** Questions about Mnemo's own behaviour (slow model calls, failing tests, tier outcomes) meant reading multi-megabyte JSON logs by hand. A query surface over the lossless logs answers them in one call, and research on agent memory found agentic SQL over raw logs beats curated summaries. Rejected: a fixed set of reports (cannot anticipate questions) and writing a persistent database (a second source of truth that drifts from the logs).

**Decisions:**
- The database is rebuilt in memory from the files, never stored.
- Every table keeps the source JSON in a raw column for json_extract.
- Lead-only for now; workers do not get it.

**History:**
- 2026-12-07 · added · plan 909d1e63 "history_query: read-only SQL over Mnemo's own event history" · history_query gives the lead read-only SQL over Mnemo's history. · [change](../../changes/archive/2026-12-07-909d1e63-history-query-read-only-sql-over-mnemo-s/)

#### Scenario: Describe the history
- **WHEN** the lead calls history_query without sql
- **THEN** the answer lists every table with its columns, row count and sample rows

#### Scenario: A write is refused
- **WHEN** the lead sends DELETE FROM findings
- **THEN** the call fails with a read-only message and the files are unchanged

#### Scenario: A large result is capped
- **WHEN** a query returns more than 200 rows
- **THEN** 200 rows are shown and the total is named

### Requirement: The lead can delete workers it no longer needs
The lead tool team_delete SHALL delete the named workers through the same deletion Mnemo2's delete dialog uses. With preview true it SHALL report each worker's branch, checkout, unmerged commits, uncommitted work and any reason it cannot be deleted, and SHALL delete nothing. Otherwise it SHALL refuse a worker whose unmerged or uncommitted work would be lost unless discard_work is true, SHALL always refuse a worker with a merge in progress or a running proof, and SHALL report one result per worker. plan_abandon SHALL tell the lead that the plan's workers remain and that team_delete removes them.

**Why:** After abandoning a plan the FactoryGame lead had no tool to remove its stopped workers and branches, so it used raw git, which the lead skill forbids and which bypasses the per-worker checks that keep shared or busy checkouts safe. Exposing the existing dialog deletion as a lead tool, with a preview and an explicit discard flag, gives the lead the safe path. A cleanup built into plan_abandon was rejected: abandoning a plan should not destroy work as a side effect.

**History:**
- 2026-12-08 · added · plan 9d256baa "Lead feedback from FactoryGame: rerun on the lead check, failing tests up front, team_delete, quieter stale-base, early spec conflicts, self-ticking integration step, checks.toml docs" · team_delete lead tool with preview; plan_abandon names it · [change](../../changes/archive/2026-12-08-9d256baa-lead-feedback-from-factorygame-rerun-on-t/)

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

### Requirement: The read-only summary shows the lead's own work
The read-only `/lead/summary` answer SHALL carry a `lead` object with the running check run (kind, workers, current command and its 1-based number, command count, start time, the last 40 lines of its output tail capped at 8 KiB, and the commands it already finished with status and duration) or null, the number of queued check runs, the newest finished run (kind, workers, result, times, commands, note) or null, per open plan its first unfinished step when every worker on that step is merged, stopped or cancelled or it has none (at most five such steps), and `waiting_plans`, the full number of open plans with such a step. Producing it MUST NOT attach the external lead or drain notices.

**Why:** The Claude Desktop band read only workers, so once the last worker merged it went empty while the lead ran the lead check, rebuild and QA; the docked output pane needs the live tail, the finished commands and the last result from the same poll. Later the band's one row per waiting plan step looked like running agents and always filled three rows with several open plans, so the band now shows one count line instead, and that count must stay right past the five listed steps. A separate route or MCP tool was rejected (the mod already polls this read-only summary, and additive keys keep older mods working); counting only the capped step list was rejected because it reads 5 with seven waiting plans.

**Decisions:**
- A step is the lead's only when no live worker holds it; steps a worker holds already show as worker rows.
- Rebuilds that restart Mnemo2 are out of scope here: Mnemo2 cannot report while it is down; the rebuild script writes a log the pane reads instead.
- The tail is trimmed to 40 lines / 8 KiB so a 4-second poll stays small.
- `waiting_plans` counts every lead-held plan while `steps` keeps its cap of five, so mods that still draw step rows keep working; a mod reading an older summary falls back to the step count.

**History:**
- 2026-12-17 · added · plan 5c9548c6 "Show the lead's own work (lead check, final plan steps) in the Claude Desktop Mnemo band" · Added the lead object to the read-only summary for the Claude Desktop band. · [change](../../changes/archive/2026-12-17-5c9548c6-show-the-lead-s-own-work-lead-check-final/)
- 2026-12-18 · modified · plan 8a3f8b06 "Live output pane: lead_run tool, output tail in the summary, rebuild log, Claude Desktop pane" · Added the output tail, finished commands and the last finished run for the output pane. · [change](../../changes/archive/2026-12-18-8a3f8b06-live-output-pane-lead-run-tool-output-tai/)
- 2026-12-21 · modified · plan 4b97812c "Band lists only running work; waiting plans collapse to one count line" · Added waiting_plans, the full count of open plans waiting on the lead, for the band's one-line count. · [change](../../changes/archive/2026-12-21-4b97812c-band-lists-only-running-work-waiting-plan/)

#### Scenario: Lead check running
- **WHEN** the lead check runs its third of seven commands and two runs wait
- **THEN** the summary's lead.check has kind lead, command_number 3 and commands 7
- **AND** lead.check.finished lists the two finished commands with status and duration
- **AND** lead.queued is 2
- **AND** lead.check.output_tail holds at most the last 40 lines

#### Scenario: Last run after it finished
- **WHEN** no check runs and the newest finished run passed
- **THEN** lead.check is null and lead.last.result is passed with its commands

#### Scenario: Final step waits on the lead
- **WHEN** an open plan's last unfinished step has only a merged worker
- **THEN** lead.steps lists that plan's id, title, step number, total steps and header
- **AND** lead.waiting_plans counts that plan
- **AND** the summary call leaves the external lead detached and the notice queue unchanged

#### Scenario: More plans wait than the step list shows
- **WHEN** seven open plans each have a next step no live worker holds
- **THEN** lead.steps lists five of them
- **AND** lead.waiting_plans is 7

### Requirement: An attached external lead records a closing verification before a plan closes
While an external lead is attached, an implementation or bug_fixing plan that merged a worker change other than Markdown files SHALL close only when the lead has recorded a closing verification on it after its latest merge, saying which user scenarios and acceptance scenarios it ran end to end on the integrated tree and what it saw. The verification SHALL be stored with the plan's landed merges at the time it was recorded. A close without a verification, or with one recorded before a merge that landed since, SHALL be refused with a reason that says what to verify and that plan_step_done with closing_verification records it. Without an attached external lead the gate SHALL NOT apply.

**Why:** agent.md tells the lead to re-verify the user's scenarios end to end on the integrated tree before a plan closes and says passing tests alone do not close a plan, but nothing enforced it: a lead could close a plan on green checks without ever running what the user asked for, and the review report kept no trace of what was exercised. The in-app lead follows the same rule by prompt, so the gate applies only while an external lead is attached, as the knowledge nudge does.

**Decisions:**
- The verification is stored on the plan's board row with the merges it was made on; a merge that lands afterwards makes it stale.
- The text is checked for length only: whether it names real scenarios is left to the lead and to the review report that quotes it.

**History:**
- 2026-12-29 · added · plan 46d0c91a "A plan closes only after a passing lead check and the lead's recorded closing verification" · an attached external lead must record what it verified end to end before a plan closes · [change](../../changes/archive/2026-12-29-46d0c91a-a-plan-closes-only-after-a-passing-lead-c/)

#### Scenario: The close waits for the verification
- **WHEN** an external lead is attached
- **WHEN** the only step of a one-step plan merges
- **THEN** the close is refused naming plan_step_done with closing_verification
- **AND** plan_step_done with plan_id and a closing_verification closes the plan once its lead check is recorded

#### Scenario: A verification before the last merge is stale
- **WHEN** the lead recorded a closing verification
- **WHEN** another merge of the plan lands
- **THEN** the close is refused saying the verification was recorded before the latest merge

#### Scenario: The in-app lead is not gated
- **WHEN** no external lead is attached
- **WHEN** a plan's last step merges and its lead check passed
- **THEN** the plan closes without a closing verification

### Requirement: The lead guide loads short and names its parts
The lead skill SHALL load at most 20,000 bytes and SHALL name, at the place where it is needed, each part that holds the full rules for a special case. Every named part SHALL be shipped with the plugin. Rules that protect the user or the work MUST be in the skill itself and not only in a part.

**Why:** The lead skill had grown to 57 KB and was loaded whole at every start and again after every compaction, most of it about cases a session never meets, such as worker hosts. Rejected: cutting rules, because each was added after a real failure, and one skill per topic, because every skill's description is loaded in every session and a lead would have to guess which one applies.

**Decisions:**
- The full text moves word for word into reference files beside the skill, read on demand.
- The headings stay in the skill, so the other skills can go on naming them.

**History:**
- 2027-01-01 · added · plan 7a5a3c09 "Shorter plan answers and lead guide, tool titles, and a privacy page" · The lead skill is at most 20,000 bytes; the full rules for special cases are in reference files. · [change](../../changes/archive/2027-01-01-7a5a3c09-shorter-plan-answers-and-lead-guide-tool/)

#### Scenario: A lead starts
- **WHEN** Claude Code loads the lead skill
- **THEN** it reads at most 20,000 bytes
- **AND** each part it names exists in the installed plugin folder

#### Scenario: An agent tier
- **WHEN** an answer carries a claude_agent block
- **THEN** the skill names the part to read before launching the agent

## History

- 2026-12-04 · plan 95b64c9b "OpenSpec hygiene enforced by Mnemo: committed closes, ownership lint, spec History, revisions, drift pass, backfill" · added "team_status shows spec hygiene" — spec_hygiene line in team_status · [change](../../changes/archive/2026-12-04-95b64c9b-openspec-hygiene-enforced-by-mnemo-commit/)
- 2026-12-06 · plan f189c640 "plan_create refusals stop costing a full plan rewrite: held drafts, one refusal for every gate, recall run on refusal" · added "A missed recall is run for the lead and the plan is held" — The recall gate runs the missed search and holds the plan as a draft. · [change](../../changes/archive/2026-12-06-f189c640-plan-create-refusals-stop-costing-a-full/)
- 2026-12-06 · plan 55ffe93e "Lead round trips: follow waiter, queued merges, self-registering agents, auto bookkeeping, team_integrate at the moment of need, short replies" · added "Lead tool replies are short by default" — Short replies: prompt files, include on team_status, team_integrate named at stale base. · [change](../../changes/archive/2026-12-06-55ffe93e-lead-round-trips-follow-waiter-queued-mer/)
- 2026-12-06 · plan 0f861a63 "team_resume keeps a Mnemo-run worker on Mnemo unless the lead asks for an agent" · added "team_resume keeps a Mnemo-run worker's runtime" · [change](../../changes/archive/2026-12-06-0f861a63-team-resume-keeps-a-mnemo-run-worker-on-m/)
- 2026-12-07 · plan cda8cd3c "A second audit of a task continues the first audit's agent" · added "team_audit_dispatch says whether it continued an audit" — team_audit_dispatch gains fresh and reports continuation. · [change](../../changes/archive/2026-12-07-cda8cd3c-a-second-audit-of-a-task-continues-the-fi/)
- 2026-12-07 · plan 909d1e63 "history_query: read-only SQL over Mnemo's own event history" · added "The lead can query Mnemo's history with read-only SQL" — history_query gives the lead read-only SQL over Mnemo's history. · [change](../../changes/archive/2026-12-07-909d1e63-history-query-read-only-sql-over-mnemo-s/)
- 2026-12-08 · plan 9d256baa "Lead feedback from FactoryGame: rerun on the lead check, failing tests up front, team_delete, quieter stale-base, early spec conflicts, self-ticking integration step, checks.toml docs" · added "The lead can delete workers it no longer needs" — team_delete lead tool with preview; plan_abandon names it; modified "Mnemo runs the full checks for the lead" — the lead check reruns a failing test once like a worker run; modified "The lead sees stale bases and uncommitted lead files" — the stale-base report ignores bookkeeping-only commits and names overlapping files · [change](../../changes/archive/2026-12-08-9d256baa-lead-feedback-from-factorygame-rerun-on-t/)
- 2026-12-09 · plan 31fa0f84 "FactoryGame follow-up: Mnemo starts the Integration lead check itself, and the stale-base line only appears when files overlap" · modified "The lead sees stale bases and uncommitted lead files" — the stale-base line and hint appear only when files overlap or Git could not compare (revised during plan); modified "Lead tool replies are short by default" — the team_integrate hint rides only where a stale-base line is due · [change](../../changes/archive/2026-12-09-31fa0f84-factorygame-follow-up-mnemo-starts-the-in/)
- 2026-12-17 · plan 5c9548c6 "Show the lead's own work (lead check, final plan steps) in the Claude Desktop Mnemo band" · added "The read-only summary shows the lead's own work" — Added the lead object to the read-only summary for the Claude Desktop band. · [change](../../changes/archive/2026-12-17-5c9548c6-show-the-lead-s-own-work-lead-check-final/)
- 2026-12-18 · plan 8a3f8b06 "Live output pane: lead_run tool, output tail in the summary, rebuild log, Claude Desktop pane" · modified "The read-only summary shows the lead's own work" — Added the output tail, finished commands and the last finished run for the output pane. · [change](../../changes/archive/2026-12-18-8a3f8b06-live-output-pane-lead-run-tool-output-tai/)
- 2026-12-21 · plan 4b97812c "Band lists only running work; waiting plans collapse to one count line" · modified "The read-only summary shows the lead's own work" — Added waiting_plans, the full count of open plans waiting on the lead, for the band's one-line count. · [change](../../changes/archive/2026-12-21-4b97812c-band-lists-only-running-work-waiting-plan/)
- 2026-12-29 · plan 46d0c91a "A plan closes only after a passing lead check and the lead's recorded closing verification" · added "An attached external lead records a closing verification before a plan closes" — an attached external lead must record what it verified end to end before a plan closes · [change](../../changes/archive/2026-12-29-46d0c91a-a-plan-closes-only-after-a-passing-lead-c/)
- 2026-12-31 · plan c269d250 "team_status answers short and names the parts to ask for" · modified "Lead tool replies are short by default" — team_status answers short, names the parts it left out in `more`, and returns them on `include`.; modified "The lead sees stale bases and uncommitted lead files" — team_status names the first five overlapping files and counts the rest. · [change](../../changes/archive/2026-12-31-c269d250-team-status-answers-short-and-names-the-p/)
- 2027-01-01 · plan 7a5a3c09 "Shorter plan answers and lead guide, tool titles, and a privacy page" · added "The lead guide loads short and names its parts" — The lead skill is at most 20,000 bytes; the full rules for special cases are in reference files. · [change](../../changes/archive/2027-01-01-7a5a3c09-shorter-plan-answers-and-lead-guide-tool/)

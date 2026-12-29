# Worker brief

## Purpose
What a Mnemo2 worker is told about its plan at dispatch, how it re-reads the plan while it works, and how it learns that the lead changed the plan.

## Requirements

### Requirement: Workers get the whole plan at dispatch
The system SHALL give every implementation worker, at dispatch, its plan's title, goal, kind, context, decisions, interfaces, acceptance scenarios, spec changes, schema sections, the step list and the full text of its own step, followed by the lead's brief, and SHALL NOT include the plan's progress notes, its recorded lead check or its closing verification.

**Why:** A worker cannot read the lead branch: plan files are often uncommitted there and worker file tools are confined to their own worktree, so the dispatch header is the only copy of the plan it gets. Sending the whole plan — decisions, interfaces, scenarios, spec changes — rather than just its step lets the worker judge its step against the reason it exists without a round trip to the lead. Progress notes, the recorded lead check and the closing verification are left out because they are execution state that changes constantly and describes what the lead already knows.

**History:**
- 2026-11-05 · added · plan 3d329719 "Workers can re-read their plan: plan_read, a header reference and a…" · The system SHALL give every implementation worker, at dispatch, its plan's title, goal, kind, context, decisions,… · [change](../../changes/archive/2026-11-05-3d329719-workers-can-re-read-their-plan-plan-read/)
- 2026-12-29 · modified · plan 46d0c91a "A plan closes only after a passing lead check and the lead's recorded closing verification" · briefs also leave out the plan's recorded lead check and closing verification · [change](../../changes/archive/2026-12-29-46d0c91a-a-plan-closes-only-after-a-passing-lead-c/)

#### Scenario: Dispatch header
- **WHEN** the lead dispatches a worker on step 2 of a plan with a decision and a spec change
- **THEN** the worker's instructions contain the decision, the spec change and step 2's full text before the brief
- **AND** they contain no progress note

#### Scenario: No close evidence in the brief
- **WHEN** the plan has a recorded lead check and a closing verification
- **THEN** a worker's instructions contain neither

### Requirement: Workers can re-read their plan
The system SHALL offer workers a read-only plan_read tool that returns their own plan as it stands now, or with a capability name that capability's current OpenSpec spec, and every dispatch header SHALL say so. plan_read SHALL never return another plan.

**Why:** The header is a snapshot, and a lead who recorded a decision or rewrote a step after dispatch had no way to put it in front of a worker that was still running. plan_read gives the worker the current plan on demand, scoped to its own plan so one worker can never read another's, and the same call can hand back a capability's current spec so a worker checks the contract it is changing instead of the copy it was handed.

**History:**
- 2026-11-05 · added · plan 3d329719 "Workers can re-read their plan: plan_read, a header reference and a…" · The system SHALL offer workers a read-only plan_read tool that returns their own plan as it stands now, or with a… · [change](../../changes/archive/2026-11-05-3d329719-workers-can-re-read-their-plan-plan-read/)

#### Scenario: Decision after dispatch
- **WHEN** the lead records a decision after a worker started
- **WHEN** the worker calls plan_read
- **THEN** the result contains the new decision

#### Scenario: Current spec
- **WHEN** a worker calls plan_read with capability tier-ladder
- **THEN** the result is the current tier-ladder spec

### Requirement: Working workers hear about plan changes
The system SHALL send each worker that is working on a plan a short notice naming what changed when the plan's context, decisions, interfaces, steps, acceptance scenarios, spec changes or sections change, and SHALL NOT notify idle, completed, in-review or merged workers or notify on progress notes.

**Why:** A worker that keeps working from a snapshot silently diverges from the plan the lead is editing, and the divergence only shows up at review. Pushing the whole updated plan costs context on every change; pushing nothing is the drift it was meant to stop, so the system sends a short notice naming what changed. Only a working worker can act on it — an idle, finished, in-review or merged worker cannot — and progress notes are excluded because they carry no instruction.

**History:**
- 2026-11-05 · added · plan 3d329719 "Workers can re-read their plan: plan_read, a header reference and a…" · The system SHALL send each worker that is working on a plan a short notice naming what changed when the plan's context,… · [change](../../changes/archive/2026-11-05-3d329719-workers-can-re-read-their-plan-plan-read/)

#### Scenario: Decision recorded
- **WHEN** a worker is working on a plan
- **WHEN** the lead records a decision on it
- **THEN** the worker receives 'Plan <id> changed: new decision. Call plan_read to re-read it before you continue.'

#### Scenario: Worker awaiting review
- **WHEN** a worker finished its turn and awaits review
- **WHEN** the lead records a decision
- **THEN** the worker receives nothing

### Requirement: The agent prompt carries the worker brief
The prompt handed to a Claude Code agent SHALL contain the same plan, step and brief a Mnemo worker receives, plus the worktree it must work in, the branch to commit on, and the rules never push, never git stash, never merge, and run the project checks before the last commit.

**Why:** A Claude Code agent worker is not a Mnemo worker: it runs in the lead's own agent runtime, so whatever the prompt leaves out it does not know. The prompt therefore carries the same plan, step and brief, plus the facts it cannot infer — the worktree it works in, the branch it commits on, and the rules that keep the shared checkout safe. Never push, never stash, never merge and run the project checks before the last commit are not style advice: a stash or a push from a worker breaks every other worker on the machine.

**History:**
- 2026-11-22 · added · plan e21c4820 "A tier can run as a Claude Code agent (Opus, Sonnet, Haiku, Fable)" · The prompt handed to a Claude Code agent SHALL contain the same plan, step and brief a Mnemo worker receives, plus the… · [change](../../changes/archive/2026-11-22-e21c4820-a-tier-can-run-as-a-claude-code-agent-opu/)

#### Scenario: Prompt contents
- **WHEN** a step is handed to a Claude Code agent
- **THEN** the prompt names the worktree path and branch
- **AND** the prompt contains the step text and the brief

### Requirement: The agent prompt sets the working rules
The prompt handed to a Claude Code agent SHALL tell it to start every shell command with a cd into its worktree, to keep shell commands in the foreground unless they run long, and to post a one-line team_progress note after each milestone.

**Why:** An agent launched without the checkout rule spent its first calls guessing paths and asking whether files existed; telling it to cd into its worktree made shell paths predictable. Foreground commands keep the output inside the turn instead of in a detached process nobody reads, and a one-line progress note after each milestone gives the lead something to see while the agent works.

**History:**
- 2026-11-22 · added · plan ca7f2177 "Claude Code agent workers are observable and work like Mnemo workers" · The prompt handed to a Claude Code agent SHALL tell it to start every shell command with a cd into its worktree, to… · [change](../../changes/archive/2026-11-22-ca7f2177-claude-code-agent-workers-are-observable/)

#### Scenario: Prompt rules
- **WHEN** a step is handed to a Claude Code agent
- **THEN** the prompt carries the cd, foreground and progress rules

### Requirement: Workers know the commit they start from
Every worker SHALL record the lead commit its checkout was forked from, and its opening prompt SHALL name that commit. A worker with no commits of its own and a clean checkout SHALL be fast-forwarded to the lead branch tip before its next prompt when the lead branch has moved, and that prompt SHALL say so. A worker with commits MUST NOT be rebased or reset.

**Why:** A FactoryGame session on 2026-11-22 showed Claude Code agents starting from the session's first commit instead of the lead tip, so they reviewed, checked and merged from a stale base without anyone noticing. Recording the base commit and naming it in the opening prompt makes the divergence visible from the first line; a worker with no work of its own is fast-forwarded to the tip silently, while one with commits is reported stale and never rewritten, because rewriting it would destroy the work under review.

**Decisions:**
- A worker that has commits is reported stale and never rebased or reset; only a worker with no commits and a clean checkout follows the lead branch (plan e5d93df3).

**History:**
- 2026-11-22 · added · plan e5d93df3 "Workers start fresh and review rounds run faster" · Every worker SHALL record the lead commit its checkout was forked from, and its opening prompt SHALL name that commit. · [change](../../changes/archive/2026-11-22-e5d93df3-workers-start-fresh-and-review-rounds-run/)

#### Scenario: Dispatch after a lead commit
- **WHEN** the lead commits
- **WHEN** the lead dispatches a worker
- **THEN** the worker's base commit is the new lead tip
- **AND** its opening prompt names that commit

#### Scenario: Waiting worker follows the lead
- **WHEN** a worker has no commits and a clean checkout
- **WHEN** the lead branch moves
- **WHEN** the worker receives a prompt
- **THEN** its checkout is fast-forwarded to the lead tip
- **AND** the prompt says it was fast-forwarded

#### Scenario: Worker with commits is left alone
- **WHEN** a worker has commits
- **WHEN** the lead branch moves
- **WHEN** the worker receives a prompt
- **THEN** the worker's tip is unchanged

### Requirement: A worker handed to an agent mid-step continues from its checkout
When a worker moves to a Claude Code agent tier mid-step, the agent prompt SHALL carry the worker brief plus where the previous worker left off: its previous model, and the instruction to read git status, the log since the base commit and the diff before changing anything.

**Why:** A worker that moves to an agent tier mid-step hands over a checkout with work already in it, and an agent that starts from the plan alone would redo or overwrite that work. Naming the previous model and telling it to read git status, the log since the base commit and the diff before changing anything is what makes the handover a continuation rather than a restart.

**History:**
- 2026-11-22 · added · plan e52e0be1 "The lead sees and follows the live tier setup" · When a worker moves to a Claude Code agent tier mid-step, the agent prompt SHALL carry the worker brief plus where the… · [change](../../changes/archive/2026-11-22-e52e0be1-the-lead-sees-and-follows-the-live-tier-s/)

#### Scenario: Continuation prompt
- **WHEN** a worker on a Mnemo model is resumed onto an agent tier
- **THEN** the agent prompt names the previous model and the base commit

### Requirement: Agent prompts allow only Mnemo's read tools
The prompt of an agent worker SHALL tell the agent to commit on its branch in its own checkout, SHALL name Mnemo's read tools (memory_search with the worker's id, search, search_read, graph_context, graph_impact) with the ToolSearch line that loads them, SHALL forbid every other Mnemo tool, and SHALL NOT ask it to change directory into a checkout.

**Why:** Agent workers were first forbidden every Mnemo tool, because a worker that can call team_* or plan_* changes the state the lead is managing. That also cut them off from memory and code search, which are reads, so the user (2026-12-01) moved the boundary to reads only: memory_search with the worker's own id, search, search_read and the graph tools are allowed with the ToolSearch line that loads them, and every writing, team or plan tool stays forbidden. The rule to commit in its own checkout and the removal of the old cd rule follow the worktree-isolation change, which made the agent's folder its own checkout.

**Decisions:**
- Only the read tools are allowed to an agent worker; the team, plan and writing tools stay off limits (plan 4a17b387).

**History:**
- 2026-12-01 · added · plan 4a17b387 "Let Claude Code agent workers use Mnemo's memory and code-search tools" · The prompt of an agent worker SHALL tell the agent to commit on its branch in its own checkout, SHALL name Mnemo's read… · [change](../../changes/archive/2026-12-01-4a17b387-let-claude-code-agent-workers-use-mnemo-s/)

#### Scenario: Agent prompt with read tools
- **WHEN** an agent-tier step is dispatched
- **THEN** the claude_agent prompt names the branch and the read tools with their ToolSearch line
- **AND** it allows no team_*, plan_* or writing tool and has no cd rule

### Requirement: Workers see the plan's spec edits
A worker's plan brief SHALL include the plan's spec_edits (capability, section, change note) next to its spec deltas.

**Why:** Spec prose edits are part of the plan's intended behaviour; a worker that cannot see a Purpose rewrite may implement against the old wording or try to edit spec.md by hand, which the merge gate now refuses.

**History:**
- 2026-12-04 · added · plan 95b64c9b "OpenSpec hygiene enforced by Mnemo: committed closes, ownership lint, spec History, revisions, drift pass, backfill" · spec edits in the worker brief · [change](../../changes/archive/2026-12-04-95b64c9b-openspec-hygiene-enforced-by-mnemo-commit/)

#### Scenario: A brief lists spec edits
- **WHEN** a plan carries a Purpose spec_edit and a worker is dispatched
- **THEN** the worker's brief names the capability, the section and the change note

### Requirement: Routine-tier workers can search past sessions
The system SHALL offer session_search to implementation workers on the tiers listed in WORKER_SESSION_SEARCH_TIERS (initially routine only), SHALL NOT offer it to audit workers or other tiers, SHALL cap a worker's search at 10 hits, and SHALL count each worker's session_search calls on its worker record.

**Why:** A worker that hits an error an earlier worker already solved has no way to see that history; session_search over the lossless transcripts answers it. A cheap model that searches too much can cost more than it saves, so the rollout is limited to one tier and every call is counted, so cost per merge can be compared before widening. Rejected: offering it to every tier at once (unmeasured cost) and injecting search results into briefs automatically (noise for steps that need none).

**Decisions:**
- Routine tier first; the list is a constant so widening it is a one-line change after measurement.
- Worker hits are capped at 10, default 5; the lead keeps 30/10.

**History:**
- 2026-12-07 · added · plan 5d3e19ac "session_search for routine-tier workers, with a per-worker call count" · Routine workers get session_search with a per-worker call count. · [change](../../changes/archive/2026-12-07-5d3e19ac-session-search-for-routine-tier-workers-w/)

#### Scenario: Routine worker
- **WHEN** a routine-tier implementation worker is spawned
- **THEN** its tools include session_search

#### Scenario: Other tiers and audits
- **WHEN** a high-tier worker or an audit worker is spawned
- **THEN** its tools do not include session_search

#### Scenario: Counted
- **WHEN** a worker calls session_search twice
- **THEN** its worker record shows session_searches 2

## Removed Requirements

### Agent prompts use no Mnemo tools
Removed 2026-12-01 by plan 4a17b387 "Let Claude Code agent workers use Mnemo's memory and code-search tools": Agents should use Mnemo's read-only memory and code-search tools; only the team, plan and writing tools stay off limits. · [change](../../changes/archive/2026-12-01-4a17b387-let-claude-code-agent-workers-use-mnemo-s/)

**Why:** Not recorded when this requirement was added.

**History:**
- 2026-11-23 · added · plan 4d920eec "Claude Code agents run in warm Mnemo pools through Claude's own worktree…" · The prompt of an agent worker SHALL tell the agent to commit on its branch in its own checkout and SHALL NOT ask it to… · [change](../../changes/archive/2026-11-23-4d920eec-claude-code-agents-run-in-warm-mnemo-pool/)
- 2026-12-01 · removed · plan 4a17b387 "Let Claude Code agent workers use Mnemo's memory and code-search tools" · Agents should use Mnemo's read-only memory and code-search tools; only the team, plan and writing tools stay off limits. · [change](../../changes/archive/2026-12-01-4a17b387-let-claude-code-agent-workers-use-mnemo-s/)

## History

- 2026-12-04 · plan 95b64c9b "OpenSpec hygiene enforced by Mnemo: committed closes, ownership lint, spec History, revisions, drift pass, backfill" · added "Workers see the plan's spec edits" — spec edits in the worker brief · [change](../../changes/archive/2026-12-04-95b64c9b-openspec-hygiene-enforced-by-mnemo-commit/)
- 2026-12-07 · plan 5d3e19ac "session_search for routine-tier workers, with a per-worker call count" · added "Routine-tier workers can search past sessions" — Routine workers get session_search with a per-worker call count. · [change](../../changes/archive/2026-12-07-5d3e19ac-session-search-for-routine-tier-workers-w/)
- 2026-12-29 · plan 46d0c91a "A plan closes only after a passing lead check and the lead's recorded closing verification" · modified "Workers get the whole plan at dispatch" — briefs also leave out the plan's recorded lead check and closing verification · [change](../../changes/archive/2026-12-29-46d0c91a-a-plan-closes-only-after-a-passing-lead-c/)

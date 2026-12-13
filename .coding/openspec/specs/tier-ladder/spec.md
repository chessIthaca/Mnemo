# Tier ladder

## Purpose
The five worker tiers in `endpoints.toml`, how an empty tier resolves, and how configuration writes are serialized.

## Requirements

### Requirement: Five fixed tiers
The system SHALL keep exactly five tiers in fixed order: trivial, routine, medium, high and escalate, each with an id, a name, a definition, an ordered model list and an optional reasoning effort. Escalate SHALL never be a kNN routing hint answer, and the lead's team_dispatch SHALL refuse it for fresh work; team_resume and team_route_fix MAY move an existing worker to it.

**Why:** The ladder is the vocabulary the lead, the kNN hint and the settings page all share, so its order and its ids cannot drift: five rungs in a fixed order, each carrying the definition a dispatcher reads. Escalate is a rung but not a first pick — it exists to move an existing worker up when its work outgrew its tier (plan b5d961b5), and letting a fresh dispatch start there would spend the top model on work nobody has judged yet.

**Decisions:**
- Escalate is escalation-only: the kNN hint never answers it and team_dispatch refuses it for fresh work, while team_resume and team_route_fix may move an existing worker onto it (plan b5d961b5).

**History:**
- 2026-11-05 · modified · plan b5d961b5 "team_dispatch refuses escalate as a first pick" · The system SHALL keep exactly five tiers in fixed order: trivial, routine, medium, high and escalate, each with an id,… · [change](../../changes/archive/2026-11-05-b5d961b5-team-dispatch-refuses-escalate-as-a-first/)
- 2026-12-03 · modified · plan d834ee41 "Remove Laya from Mnemo: the lead picks the tier, kNN over past outcomes is a…" · The system SHALL keep exactly five tiers in fixed order: trivial, routine, medium, high and escalate, each with an id,… · [change](../../changes/archive/2026-12-03-d834ee41-remove-laya-from-mnemo-the-lead-picks-the/)

#### Scenario: Routing never picks escalate
- **WHEN** the lead dispatches with tier auto and the kNN hint clears
- **THEN** the chosen tier is one of trivial, routine, medium or high

#### Scenario: Lead picks escalate for fresh work
- **WHEN** the lead calls team_dispatch with tier escalate
- **THEN** the dispatch is refused as escalation only, never a first pick
- **AND** no worker is provisioned

#### Scenario: Escalating an existing worker
- **WHEN** the lead calls team_resume on an idle worker with tier escalate
- **THEN** the worker restarts on the escalate tier, folding down when it has no model

### Requirement: Empty tiers fold down
The system SHALL resolve a tier without models to the nearest lower tier that has one, and SHALL require the lowest tier (trivial) to have a model.

**Why:** The ladder is edited by hand, so a tier can end up with no model after a rename or a removed endpoint. Failing every dispatch that lands on it would make the ladder unusable, so an empty tier resolves to the nearest lower rung that has a model. Trivial is the floor and has nothing below it, which is why it alone must keep one: that is what makes the fold-down total instead of a loop with no bottom.

**History:**
- 2026-12-03 · added · backfilled from plan 87932c46

#### Scenario: Empty medium
- **WHEN** the medium tier has no model and the lead dispatches with tier `medium`
- **THEN** the worker runs on the routine tier's first model

#### Scenario: Emptying trivial
- **WHEN** an endpoint rename or removal would leave trivial without a model
- **THEN** the change is refused

### Requirement: Retired tier ids
The system SHALL refuse the retired ids simple, average and difficult in tool calls and SHALL convert them (to trivial, routine and high) only in stored data, writing a converted file back once.

**Why:** The ladder was renamed (`simple`, `average`, `difficult` → `trivial`, `routine`, `high`) and stored data outlives a rename: saved runs, logs and older clients still carry the old ids. Tools refuse them and list the current ids, because accepting `average` silently would route at a rung nobody configured any more. Stored data is converted on read and written back once, so the conversion does not run again on every load.

**History:**
- 2026-12-03 · added · backfilled from plan 87932c46

#### Scenario: Old id in a dispatch
- **WHEN** the lead dispatches with tier `average`
- **THEN** the dispatch is refused as an unknown tier, listing the current tier ids

### Requirement: Serialized configuration writes
The system SHALL hold an exclusive OS file lock on `<config>/config.write.lock` for every write of config.toml, endpoints.toml, keys.toml and mcp.toml, for the legacy migration and for crash recovery, retrying every 50 ms for up to 5 seconds. A cached Config save SHALL never write the ladder.

**Why:** Several Mnemo2 instances run side by side, one per project, and they all write the same config folder, so two saves at once could interleave and lose one writer's edits. An OS file lock around every write — the normal saves, the legacy migration and crash recovery — serializes them across processes, not just threads inside one. The retry loop is bounded because a stuck lock must fail the save with an error rather than hang the app.

**History:**
- 2026-12-03 · added · backfilled from plan 87932c46

#### Scenario: Two writers at once
- **WHEN** two processes save endpoints.toml at the same time
- **THEN** one waits for the other's lock and both edits are kept

### Requirement: One Tiers page
The system SHALL configure the ladder and the routing hint on one Settings > Tiers page in Mnemo2. The page MUST NOT offer any Laya install, hosted service or Laya feature settings.

**Why:** The ladder, the routing hint and the classifier knobs were spread over pages and the Laya controls made the page impossible to read, so the user asked for one place to configure routing. With Laya removed from the product (plan d834ee41) the page configures the ladder and the hint only; keeping an install or hosted-service control would offer settings that no longer do anything.

**History:**
- 2026-12-03 · modified · plan d834ee41 "Remove Laya from Mnemo: the lead picks the tier, kNN over past outcomes is a…" · The system SHALL configure the ladder and the routing hint on one Settings > Tiers page in Mnemo2. · [change](../../changes/archive/2026-12-03-d834ee41-remove-laya-from-mnemo-the-lead-picks-the/)

#### Scenario: Routing hint block
- **WHEN** the user opens Settings > Tiers
- **THEN** the page shows how many finished steps the hint has learned from and when hints start

### Requirement: A tier can run as a Claude Code agent
Every tier except escalate MAY carry `claude_agent` set to opus, sonnet, haiku or fable. When an external Claude Code lead is attached and a dispatch settles on such a tier, the step SHALL be handed to the lead's own Claude Code agent with that model instead of a Mnemo worker session; without an external lead the tier SHALL resolve to its models exactly as before.

**Why:** The user leads Mnemo projects from Claude Code and keeps high-risk steps on Claude agents (FactoryGame, 2026-11-22), so a tier now says "this runs on a Claude Code agent" with a chosen model instead of only naming models. The tier keeps its model list: without an attached external lead it resolves exactly as before, because an in-app lead has no agent to hand the step to.

**Decisions:**
- The hand-off happens only while an external Claude Code lead is attached; the tier's own models stay the fallback (plan e21c4820).

**History:**
- 2026-11-22 · added · plan e21c4820 "A tier can run as a Claude Code agent (Opus, Sonnet, Haiku, Fable)" · Every tier except escalate MAY carry `claude_agent` set to opus, sonnet, haiku or fable. · [change](../../changes/archive/2026-11-22-e21c4820-a-tier-can-run-as-a-claude-code-agent-opu/)

#### Scenario: Agent tier with Claude Code leading
- **WHEN** Claude Code is attached as lead
- **WHEN** the high tier has claude_agent opus
- **WHEN** the lead dispatches a step on high
- **THEN** the result carries a claude_agent block with the worktree, branch and prompt
- **AND** no Mnemo worker session is started

#### Scenario: Agent tier with the in-app lead
- **WHEN** no external lead is attached
- **WHEN** the high tier has claude_agent opus and a model
- **THEN** the dispatch starts a Mnemo worker on that model

#### Scenario: Escalate cannot be an agent tier
- **WHEN** a ladder sets claude_agent on escalate
- **THEN** saving the ladder fails with a validation error

### Requirement: An agent tier's worker is tracked
A worker that runs on an agent tier SHALL be tracked through its agent's transcript once registered, so its activity counts like a Mnemo worker's.

**Why:** An agent worker's real activity lives in the agent's transcript, not in Mnemo's own counters: without tracking it, a worker that was working looked idle and one that had stalled looked busy, which is what happened in FactoryGame on 2026-11-22. Registering the agent makes its transcript the activity source, so an agent worker counts like any other in team_status and Mission Control.

**History:**
- 2026-11-22 · added · plan ca7f2177 "Claude Code agent workers are observable and work like Mnemo workers" · A worker that runs on an agent tier SHALL be tracked through its agent's transcript once registered, so its activity… · [change](../../changes/archive/2026-11-22-ca7f2177-claude-code-agent-workers-are-observable/)

#### Scenario: Registered agent
- **WHEN** the lead registers the agent of an agent-tier worker
- **THEN** the worker's activity comes from the agent's transcript

### Requirement: An agent tier can carry an effort
A tier with claude_agent MAY carry claude_agent_effort set to low, medium, high, xhigh or max. The dispatch claude_agent block SHALL carry that effort, and the tier guidance line SHALL name it. A claude_agent_effort without claude_agent MUST fail validation.

**Why:** Opus and Sonnet expose a reasoning effort, and the tier is the only place that says how hard a worker on that rung should think; without it the agent ran at its default and the choice was not reproducible. The effort is meaningless without an agent to carry it, so an effort without `claude_agent` fails validation instead of being silently ignored.

**History:**
- 2026-11-22 · added · plan e5d93df3 "Workers start fresh and review rounds run faster" · A tier with claude_agent MAY carry claude_agent_effort set to low, medium, high, xhigh or max. · [change](../../changes/archive/2026-11-22-e5d93df3-workers-start-fresh-and-review-rounds-run/)

#### Scenario: Opus at xhigh
- **WHEN** the high tier runs as a Claude Code agent opus with effort xhigh
- **WHEN** Claude Code leads and dispatches on high
- **THEN** the claude_agent block carries effort xhigh

#### Scenario: Effort without an agent
- **WHEN** a ladder sets claude_agent_effort on a tier without claude_agent
- **THEN** saving the ladder fails with a validation error

### Requirement: Tier model health is reported
For each tier, Mnemo SHALL report each configured model as available, unavailable until a time after a usage limit, or not configured, and the tier and model a dispatch would resolve to now.

**Why:** A provider that hits a usage limit is unavailable for a measured time, and the lead has to know which model a dispatch will actually resolve to before it dispatches. Guessing from a stale tool description was exactly the FactoryGame failure of 2026-11-22, when the High tier had been switched to an agent and the lead never knew. Reporting each model's state and the tier a dispatch would resolve to now makes the ladder's real state readable at the moment of the decision.

**History:**
- 2026-11-22 · added · plan e52e0be1 "The lead sees and follows the live tier setup" · For each tier, Mnemo SHALL report each configured model as available, unavailable until a time after a usage limit, or… · [change](../../changes/archive/2026-11-22-e52e0be1-the-lead-sees-and-follows-the-live-tier-s/)

#### Scenario: Unavailable first model
- **WHEN** a tier's first model is unavailable after a usage limit
- **THEN** the tier resolves to its next available model, or folds down
- **AND** team_tiers shows the first model unavailable until its time

### Requirement: Pools return to the ladder's workers when no worker needs them
A pool checkout held by an audit that has reported, or by a stopped or failed worker whose plan step is done, SHALL be released with its build output kept, so a later dispatch on any tier can reuse it warm. A pool checkout that no worker record holds but that is still on a Mnemo agent branch SHALL be given back the same way, before the next pool is handed out and when idle pools are trimmed, once it has had no Git activity for an hour and has no uncommitted work; its branch SHALL be kept. Such a pool with uncommitted work SHALL be left as it is and named to the lead once.

**Why:** A pool checkout is expensive to warm (a full cargo build), and any later worker of any tier can reuse it. Holding it after an audit has reported, or after a stopped worker's step is done, starves the next dispatch, and discarding its build output throws away the work the pool exists for. A pool whose record was lost in a crash or with the ledger used to stay on its old branch forever. After the 2026-12-08 crash, three pools (119 GB) sat unused while every new worker built a cold pool, and a deleted cold pool broke the shared compile cache's temp folder. Reclaiming keeps the branch, so nothing is lost. The hour of Git silence protects an agent worker that outlived its record, and uncommitted work is never discarded without the lead.

**Decisions:**
- Reclaim only detaches HEAD; the branch is never deleted or moved, so its commits stay reachable.
- Git activity is read from the worktree's own HEAD and HEAD reflog, not its index, because Mnemo's own status calls can rewrite the index.
- A dirty orphan is reported to the lead once per pool and branch, never cleaned automatically.

**History:**
- 2026-11-23 · added · plan 4d920eec "Claude Code agents run in warm Mnemo pools through Claude's own worktree…" · A pool checkout held by an audit that has reported, or by a stopped or failed worker whose plan step is done, SHALL be… · [change](../../changes/archive/2026-11-23-4d920eec-claude-code-agents-run-in-warm-mnemo-pool/)
- 2026-12-09 · modified · plan 319d02dd "A pool left on an agent branch with no worker record is never reused or trimmed" · A pool no worker record holds is given back from its agent branch once idle and clean; a dirty one is named to the lead. · [change](../../changes/archive/2026-12-09-319d02dd-a-pool-left-on-an-agent-branch-with-no-wo/)

#### Scenario: Reported audit
- **WHEN** an audit worker delivers its report
- **THEN** its pool is released and its record keeps the report

#### Scenario: An orphaned pool is reused
- **WHEN** a clean pool on a wt/agent- branch that no record holds has been idle for an hour and a worker is dispatched
- **THEN** the worker gets that pool warm
- **AND** the old branch still exists

#### Scenario: An orphaned pool with work
- **WHEN** such a pool has uncommitted changes
- **THEN** it is left as it is
- **AND** the lead gets one notice naming the pool and the branch

#### Scenario: A recently used orphan
- **WHEN** the pool's HEAD or HEAD reflog changed less than an hour ago
- **THEN** it is not reclaimed

### Requirement: The Responses API switch resolves per model
The endpoint configuration SHALL expose `use_responses_api` as an endpoint-level setting with a per-model override, resolved by an accessor where the model's value wins over the endpoint's and the default is `false`; the provider client factory SHALL construct OpenAI-kind clients with the resolved value in place of the hardcoded `false`.

**Why:** The provider fully implements the OpenAI Responses API but the flag was hardcoded false at every client construction site, so no configuration could reach it — reasoning models (gpt-6.3-astra) cannot run worker requests on chat/completions, which rejects function tools combined with reasoning_effort.

**History:**
- 2026-12-13 · added · plan 3a544e12 "Wire use_responses_api through endpoint config so OpenAI reasoning models work in workers" · Wire the existing use_responses_api flag through the endpoint schema and the client factory. · [change](../../changes/archive/2026-12-13-3a544e12-wire-use-responses-api-through-endpoint-c/)

#### Scenario: A model override wins
- **WHEN** an endpoint sets use_responses_api true and one of its models sets it false
- **THEN** use_responses_api_for returns false for that model and true for the endpoint's other models

#### Scenario: The factory follows the flag
- **WHEN** a client is built for an endpoint whose use_responses_api is true
- **THEN** the constructed OpenAiClientConfig carries use_responses_api true and its requests go to the Responses API

## Removed Requirements

### Where Laya runs
Removed 2026-12-03 by plan d834ee41 "Remove Laya from Mnemo: the lead picks the tier, kNN over past outcomes is a…": Laya is removed from the product. · [change](../../changes/archive/2026-12-03-d834ee41-remove-laya-from-mnemo-the-lead-picks-the/)

**Why:** Not recorded when this requirement was added.

**History:**
- 2026-12-02 · added · plan d8810c85 "Hosted Jev-compatible classifier in Settings (URL + API key)" · The Tiers page SHALL let the user choose whether Laya runs on this computer or on a hosted Jev-compatible service. · [change](../../changes/archive/2026-12-02-d8810c85-hosted-jev-compatible-classifier-in-setti/)
- 2026-12-03 · removed · plan d834ee41 "Remove Laya from Mnemo: the lead picks the tier, kNN over past outcomes is a…" · Laya is removed from the product. · [change](../../changes/archive/2026-12-03-d834ee41-remove-laya-from-mnemo-the-lead-picks-the/)

## History

- 2026-12-09 · plan 319d02dd "A pool left on an agent branch with no worker record is never reused or trimmed" · modified "Pools return to the ladder's workers when no worker needs them" — A pool no worker record holds is given back from its agent branch once idle and clean; a dirty one is named to the lead. · [change](../../changes/archive/2026-12-09-319d02dd-a-pool-left-on-an-agent-branch-with-no-wo/)
- 2026-12-13 · plan 3a544e12 "Wire use_responses_api through endpoint config so OpenAI reasoning models work in workers" · added "The Responses API switch resolves per model" — Wire the existing use_responses_api flag through the endpoint schema and the client factory. · [change](../../changes/archive/2026-12-13-3a544e12-wire-use-responses-api-through-endpoint-c/)

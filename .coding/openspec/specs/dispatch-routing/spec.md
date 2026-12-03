# Dispatch routing

## Purpose
How Mnemo2 picks a worker's tier when the lead dispatches an implementation task, and how model changes become labels for the kNN routing hint.

## Requirements

### Requirement: Routing modes
The system SHALL keep the routing modes off, shadow, suggest and auto in the `[routing]` table of the global `mnemo2.toml`, with off as the default. A mode SHALL only decide whether the kNN routing hint is shown: off hides it and every other mode shows it. Route, outcome and reroute rows MUST be written to `dispatch_routing.jsonl` in every mode.

#### Scenario: Default mode
- **WHEN** `mnemo2.toml` has no `[routing]` table
- **THEN** dispatch routing runs in off mode and no hint line is shown

#### Scenario: Off mode still learns
- **WHEN** routing mode is off and a worker is dispatched and later merges
- **THEN** a route row with the step text and an outcome row are appended to the routing log

### Requirement: Explicit choice wins
The system SHALL run a dispatch at the tier or model the lead names, and the kNN hint MUST NOT override it. A dispatch with tier `auto` SHALL use the kNN vote when it clears, and `fallback_tier` otherwise; it MUST NOT be refused for lack of a classifier.

#### Scenario: Lead names a tier
- **WHEN** the lead dispatches with tier `routine` and the kNN vote clears on high
- **THEN** the worker runs on the routine tier
- **AND** the dispatch result shows one Routing hint line naming high

#### Scenario: Auto without a clearing vote
- **WHEN** the lead dispatches with tier `auto` and the kNN vote does not clear
- **THEN** the worker runs on the fallback tier

### Requirement: kNN overlay over the routing log
The system SHALL answer routing questions only from a kNN index over labelled rows of `dispatch_routing.jsonl`, within a 500 ms budget, and SHALL use its vote only when at least `knn_min_rows` (30) labelled workers exist and the top label share is at least `knn_min_share` (0.80). Each route row SHALL record the hint's label and share when one cleared.

#### Scenario: Too few labels
- **WHEN** fewer than 30 workers carry a label
- **THEN** no hint is given and tier auto uses the fallback tier

### Requirement: Model changes are training labels
The system SHALL append a reroute row to `dispatch_routing.jsonl` for every user or lead model change on a worker, in every routing mode, after provisioning succeeded and stamped with the real worker id.

#### Scenario: Routing off
- **WHEN** routing mode is off and the user switches a worker's model
- **THEN** one user reroute row is appended
- **AND** team_status shows the destination tier

### Requirement: Escalation and fix-round step-down
The system SHALL escalate a worker one tier up on a second failed review round on the same finding, a route-fix round that leaves its finding open, a strike streak, or a high-severity audit finding after a fix round. A route-fix round with tier `auto` SHALL keep the worker's current tier.

#### Scenario: Escalation outside auto mode
- **WHEN** routing mode is shadow and a worker's finding stays open after a route-fix round
- **THEN** the lead gets a notice suggesting team_resume with the next tier up

### Requirement: Routing decisions travel with the repository and the installer
A project that keeps a `.coding/laya/` folder SHALL carry its own routing decisions in `.coding/laya/dispatch_routing.jsonl`, as verbatim rows of the routing log whose plan belongs to that project, and the Mnemo2 installer SHALL ship that file. When a project opens, the system SHALL import a shipped copy by appending only, SHALL import silently when this computer has no decisions the copy lacks, and SHALL ask the user before importing when it has.

#### Scenario: A fresh computer imports silently
- **WHEN** a project opens on a computer whose routing log lacks the shipped rows and has none of its own
- **THEN** the rows are appended to the routing log without a question

#### Scenario: A conflicting copy asks
- **WHEN** a project opens and this computer has decisions the shipped copy lacks, and the copy has decisions this computer lacks
- **THEN** the user is asked whether to update
- **AND** updating appends the missing rows and removes nothing
- **AND** declining leaves the log unchanged and the same copy does not ask again

#### Scenario: Only opted-in projects export
- **WHEN** a worker merges in a project without a .coding/laya folder
- **THEN** no decision rows are written into that project

### Requirement: Stale-read redirects are not strikes
The system SHALL NOT count a failed tool result that is a stale-read gate redirect (EDIT INTERCEPTED) or an unknown read receipt error toward a worker's strike streak, and SHALL NOT let it reset the streak either. An exact repeat of the previous call SHALL still count as a strike.

#### Scenario: Intercepted edit followed by a re-read
- **WHEN** a worker's edit is intercepted by the stale-read gate
- **WHEN** the worker re-reads the file and edits again
- **THEN** no strike nudge is sent for those calls

#### Scenario: Repeated identical intercepted call
- **WHEN** a worker sends the same intercepted edit call three times in a row
- **THEN** the repeats count as strikes as before

### Requirement: Agent tiers are decided before fold-down
Whether a dispatch goes to a Claude Code agent SHALL be decided from the tier routing settled on (the lead's explicit tier, or for tier auto the cleared kNN hint or the fallback tier) before an empty tier folds down.

#### Scenario: Empty agent tier
- **WHEN** the high tier has claude_agent opus and no models
- **WHEN** Claude Code leads and dispatches on high
- **THEN** the step is handed to the Claude Code agent

### Requirement: Fix rounds on agent workers are recorded
team_route_fix on a Claude Code agent worker SHALL record the fix round as for a Mnemo worker and return the fix text with the SendMessage instruction for the registered agent; team_agent_done SHALL close the round.

#### Scenario: Routed fix
- **WHEN** the lead routes a finding to an agent worker
- **THEN** the worker is Fixing with the round recorded
- **AND** the answer carries the SendMessage instruction and the fix text

### Requirement: Usage-limited models are skipped
When a worker fails because its model hit a provider usage limit, Mnemo SHALL treat that model as unavailable for six hours, so tier resolution and fold-down skip it. In routing mode auto Mnemo SHALL resume the worker on its re-resolved tier; otherwise the failure notice SHALL name the resume call. Fix-round prompts SHALL ask for the narrowest covering tests instead of the full checks.

#### Scenario: Weekly limit
- **WHEN** a worker fails with a weekly usage limit error
- **THEN** its model is unavailable
- **AND** the next dispatch on that tier folds to the next model

#### Scenario: Auto mode continues
- **WHEN** routing mode is auto
- **WHEN** a worker fails with a usage limit
- **WHEN** its tier folds to another model
- **THEN** the worker is resumed on that model with its transcript

#### Scenario: Narrow fix rounds
- **WHEN** a finding is routed to its worker
- **THEN** the fix prompt asks for the narrowest covering tests, not run_checks

### Requirement: Pinned models that bypass an agent tier are flagged
A dispatch from the external lead that pins a model on a tier which runs as a Claude Code agent SHALL warn that the model bypasses the agent, and SHALL still start the Mnemo worker.

#### Scenario: Pinned model on an agent tier
- **WHEN** high runs as a Claude Code agent opus
- **WHEN** the lead dispatches with tier high and an explicit model
- **THEN** the result warns that the model bypasses the agent
- **AND** a Mnemo worker starts on the pinned model

### Requirement: Escalation honours run as
When Claude Code leads, moving an implementation worker onto a tier that runs as a Claude Code agent, by team_resume, auto escalation or usage-limit auto-resume, SHALL stop its Mnemo session and hand the step to the lead's agent with a claude_agent block. Without an external lead the move SHALL switch models as before.

#### Scenario: Resume onto an agent tier
- **WHEN** Claude Code leads
- **WHEN** the lead resumes a worker on a tier that runs as a Claude Code agent
- **THEN** the result carries a claude_agent block
- **AND** the worker has no Mnemo session

#### Scenario: In-app lead
- **WHEN** no external lead is attached
- **WHEN** a worker is resumed on that tier
- **THEN** it switches to the tier's model

### Requirement: Agent worker dispatches wait for the previous launch and are capped
A dispatch or hand-off that would leave a second agent worker waiting for its agent SHALL be refused, and so SHALL one that would make more than three agent workers run at once.

#### Scenario: Second waiting agent
- **WHEN** one agent worker waits for its agent
- **WHEN** the lead dispatches another agent-tier step
- **THEN** the dispatch is refused and names the waiting worker

#### Scenario: Cap of three
- **WHEN** three agent workers are Working or Fixing
- **WHEN** another agent-tier dispatch arrives
- **THEN** it is refused

### Requirement: Workers are placed on a host after the tier is chosen
After the tier is chosen, dispatch SHALL place a Mnemo-model worker on a connected paired worker node that has a free slot and whose operating system can run the project's checks, and SHALL run it locally otherwise. A lead-supplied host MUST win over automatic placement. A Claude-agent-tier worker MAY be placed on such a node only when the node also has a linked SSH connection on which the lead can start a Claude Code session; otherwise it MUST stay local. Mnemo MUST NOT start the Claude Code session itself.

#### Scenario: No node connected
- **WHEN** the lead dispatches a Mnemo-model worker
- **WHEN** no worker node is connected
- **THEN** the worker runs locally exactly as before

#### Scenario: Idle suitable node
- **WHEN** the lead dispatches a Mnemo-model worker without a host
- **WHEN** a connected node has a free slot and passed the project's checks
- **THEN** the worker runs on that node
- **AND** team_status shows the node as the worker's host

#### Scenario: Lead pins local
- **WHEN** the lead dispatches with host "local"
- **THEN** the worker runs locally even when a node is idle

#### Scenario: Agent tier without an SSH link
- **WHEN** the lead dispatches an agent-tier worker
- **WHEN** no qualified node has a linked SSH connection
- **THEN** the worker stays local and the dispatch answer is the existing claude_agent block

#### Scenario: Agent tier on a linked host
- **WHEN** the lead dispatches an agent-tier worker without a host
- **WHEN** a qualified node with a free slot has a linked SSH connection
- **THEN** the worker is placed on that node
- **AND** the dispatch answer tells the lead to start a Claude Code session on that SSH connection in the worker's node checkout

### Requirement: Host state is reported from the live link and only for active workers
A continue answer (team_message or team_route_fix to a remote Claude Code agent worker) SHALL name the host's currently linked SSH connection, never a connection stored on the worker record that has since been unlinked or replaced. With no linked connection it SHALL name none and explain how to proceed. A worker's host-away time (host_offline_s) SHALL be reported only while the worker is active, and a merge SHALL clear the worker's host-away mark.

#### Scenario: Continue after a relink
- **WHEN** a remote Claude worker was placed with SSH connection A
- **WHEN** the host is unlinked and linked to connection B
- **WHEN** the lead sends team_message to the worker
- **THEN** continue_session.host is B
- **AND** the stored worker record still names A

#### Scenario: Finished worker on an away host
- **WHEN** a worker's host went away and the worker then merged or finished
- **THEN** team_status shows no host_offline_s for that worker

### Requirement: Offline fallback follows the review risk
When a dispatch has tier auto (or no tier in auto mode) and no kNN hint clears, the system SHALL run a review_risk high dispatch or a bug_fixing plan's step on the high tier and any other dispatch on the configured fallback tier, and the dispatch answer SHALL name the tier it fell back to.

#### Scenario: High-risk dispatch without a clearing hint
- **WHEN** the lead dispatches with tier auto and review_risk high
- **WHEN** no kNN hint clears
- **THEN** the worker runs on the high tier
- **AND** the answer says there was no clear routing hint and names the high tier as the fallback

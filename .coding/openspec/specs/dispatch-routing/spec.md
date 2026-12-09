# Dispatch routing

## Purpose
How Mnemo2 picks a worker's tier when the lead dispatches an implementation task, and how model changes become labels for the kNN routing hint.

## Requirements

### Requirement: Routing modes
The system SHALL keep the routing modes off, shadow, suggest and auto in the `[routing]` table of the global `mnemo2.toml`, with off as the default. A mode SHALL only decide whether the kNN routing hint is shown: off hides it and every other mode shows it. Route, outcome and reroute rows MUST be written to `dispatch_routing.jsonl` in every mode.

**Why:** The hint is only useful if the user chooses how far it is trusted, so the mode is one config value with four levels. Off is the default because a hint that overrode a lead on its first day would be blamed for every wrong tier before it had the labels to be right. Off hides the hint but still records the route, outcome and reroute rows: the log is the training set, so turning the hint off must not stop it learning.

**Decisions:**
- The mode decides only whether the hint is shown; route, outcome and reroute rows are written in every mode (plan d834ee41).

**History:**
- 2026-12-03 · modified · plan d834ee41 "Remove Laya from Mnemo: the lead picks the tier, kNN over past outcomes is a…" · The system SHALL keep the routing modes off, shadow, suggest and auto in the `[routing]` table of the global… · [change](../../changes/archive/2026-12-03-d834ee41-remove-laya-from-mnemo-the-lead-picks-the/)

#### Scenario: Default mode
- **WHEN** `mnemo2.toml` has no `[routing]` table
- **THEN** dispatch routing runs in off mode and no hint line is shown

#### Scenario: Off mode still learns
- **WHEN** routing mode is off and a worker is dispatched and later merges
- **THEN** a route row with the step text and an outcome row are appended to the routing log

### Requirement: Explicit choice wins
The system SHALL run a dispatch at the tier or model the lead names, and the kNN hint MUST NOT override it. A dispatch with tier `auto` SHALL use the kNN vote when it clears, and `fallback_tier` otherwise; it MUST NOT be refused for lack of a classifier.

**Why:** A lead that names a tier or a model has judged something the kNN cannot see — the risk of the step, the code it touches and the conversation around it — so the hint may inform the answer but never override it. The other half matters as much: an `auto` dispatch must resolve even when nothing clears, falling back to `fallback_tier` instead of failing, because the absence of a classifier was never a reason to refuse work.

**History:**
- 2026-12-03 · modified · plan d834ee41 "Remove Laya from Mnemo: the lead picks the tier, kNN over past outcomes is a…" · The system SHALL run a dispatch at the tier or model the lead names, and the kNN hint MUST NOT override it. · [change](../../changes/archive/2026-12-03-d834ee41-remove-laya-from-mnemo-the-lead-picks-the/)

#### Scenario: Lead names a tier
- **WHEN** the lead dispatches with tier `routine` and the kNN vote clears on high
- **THEN** the worker runs on the routine tier
- **AND** the dispatch result shows one Routing hint line naming high

#### Scenario: Auto without a clearing vote
- **WHEN** the lead dispatches with tier `auto` and the kNN vote does not clear
- **THEN** the worker runs on the fallback tier

### Requirement: kNN overlay over the routing log
The system SHALL answer routing questions only from a kNN index over labelled rows of `dispatch_routing.jsonl`, within a 500 ms budget, and SHALL use its vote only when at least `knn_min_rows` (30) workers carry a real label and the top label's weighted share is at least `knn_min_share` (0.80). Real labels (outcome, lead or user reroute, lead override) SHALL weigh 1.0 and imported `label_import` rows 0.5, and an imported label whose text already has a real label MUST NOT vote. Each route row SHALL record the hint's label and share when one cleared.

**Why:** Answering from the k nearest labelled rows is cheap and explainable, and with too few real labels or a weak share it says nothing rather than guessing. Imported judged or synthetic labels are weaker evidence than a proven outcome, so they count half and never warm a cold log on their own.

**Decisions:**
- Superseded during plan d4d7605c: "The system SHALL first ask a kNN index over labelled rows of `dispatch_routing.jsonl` within a 500 ms sub-budget, using its answer only when at least `knn_min_r…" — rejected because Laya was removed from the product (plan d834ee41) after this delta was written; the overlay is now the only router and falls back to the fallback tier, not Laya.

**History:**
- 2026-12-03 · modified · plan d834ee41 "Remove Laya from Mnemo: the lead picks the tier, kNN over past outcomes is a…" · The system SHALL answer routing questions only from a kNN index over labelled rows of `dispatch_routing.jsonl`, within… · [change](../../changes/archive/2026-12-03-d834ee41-remove-laya-from-mnemo-the-lead-picks-the/)
- 2026-12-08 · modified · plan d4d7605c "More tier-routing training data: imported judged/synthetic labels and an honest proven-tier eval" · imported label_import rows vote at half weight and never count toward knn_min_rows (revised during plan) · [change](../../changes/archive/2026-12-08-d4d7605c-more-tier-routing-training-data-imported/)

#### Scenario: Too few labels
- **WHEN** fewer than 30 workers carry a real label, however many label_import rows exist
- **THEN** no hint is given and tier auto uses the fallback tier

#### Scenario: Imported labels count half
- **WHEN** the five nearest neighbours are two real routine labels and three imported high labels
- **THEN** the overlay votes routine with a share of 2/3.5

#### Scenario: Real label wins over an import
- **WHEN** a label_import row and a really-labelled route row share the same text
- **THEN** only the real label is indexed

### Requirement: Model changes are training labels
The system SHALL append a reroute row to `dispatch_routing.jsonl` for every user or lead model change on a worker, in every routing mode, after provisioning succeeded and stamped with the real worker id.

**Why:** The hint learns from outcomes, and a model change is the clearest one there is: the same work on a different model is exactly the comparison the labels exist to capture. So every user or lead model change appends a reroute row in every routing mode — including off, or the change would vanish from the training set — after provisioning succeeded, because a row written before the worker exists cannot be joined to its outcome.

**History:**
- 2026-12-03 · added · backfilled from plan 3d459f4d

#### Scenario: Routing off
- **WHEN** routing mode is off and the user switches a worker's model
- **THEN** one user reroute row is appended
- **AND** team_status shows the destination tier

### Requirement: Escalation and fix-round step-down
The system SHALL escalate a worker one tier up on a second failed review round on the same finding, a route-fix round that leaves its finding open, a strike streak, or a high-severity audit finding after a fix round. A route-fix round with tier `auto` SHALL keep the worker's current tier.

**Why:** Escalation is a signal about difficulty, not a rung to start from: a second failure on the same finding, a route-fix round that left its finding open, a strike streak or a high-severity audit finding after a fix round all mean the work is harder than the tier that owns it. One tier up keeps the cost proportionate instead of jumping to the top on a single bad round, and a route-fix round under `auto` keeps the worker where it is so a fix is not paid at the escalated price.

**History:**
- 2026-12-03 · modified · plan d834ee41 "Remove Laya from Mnemo: the lead picks the tier, kNN over past outcomes is a…" · The system SHALL escalate a worker one tier up on a second failed review round on the same finding, a route-fix round… · [change](../../changes/archive/2026-12-03-d834ee41-remove-laya-from-mnemo-the-lead-picks-the/)

#### Scenario: Escalation outside auto mode
- **WHEN** routing mode is shadow and a worker's finding stays open after a route-fix round
- **THEN** the lead gets a notice suggesting team_resume with the next tier up

### Requirement: Routing decisions travel with the repository and the installer
A project that keeps a `.coding/laya/` folder SHALL carry its own routing decisions in `.coding/laya/dispatch_routing.jsonl`, as verbatim rows of the routing log whose plan belongs to that project, and the Mnemo2 installer SHALL ship that file. A `label_import` row, which carries no plan field, SHALL travel with that project only when its `source_ref` names one of that project's plans (`plan:<plan_id>#<step>`); imported labels sourced from `route:` rows or `synthetic` specs SHALL stay machine-local. When a project opens, the system SHALL import a shipped copy by appending only, SHALL import silently when this computer has no decisions the copy lacks, and SHALL ask the user before importing when it has.

**Why:** The routing log is per project and lives inside `.coding/`, the folder that travels with the repository, so a project keeps its own labelled decisions and a fresh clone or a new computer starts from the same history instead of relearning from nothing. Import appends rather than replaces and asks before overwriting a conflicting copy, because two people's routing decisions are both real evidence.

**History:**
- 2026-11-08 · added · plan cf3ce043 "Laya's routing decisions travel in git and the installer; a conflicting copy…" · A project that keeps a `.coding/laya/` folder SHALL carry its own routing decisions in… · [change](../../changes/archive/2026-11-08-cf3ce043-laya-s-routing-decisions-travel-in-git-an/)
- 2026-12-08 · modified · plan d4d7605c "More tier-routing training data: imported judged/synthetic labels and an honest proven-tier eval" · text and scenarios replaced · [change](../../changes/archive/2026-12-08-d4d7605c-more-tier-routing-training-data-imported/)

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

#### Scenario: Imported labels travel only with their plan
- **WHEN** a learnings export runs for a project that keeps .coding/laya
- **WHEN** a label_import row's source_ref is plan:<plan_id>#<step> for one of that project's plans
- **THEN** that row is written verbatim into the project's .coding/laya/dispatch_routing.jsonl
- **AND** a label_import row sourced from route: or synthetic stays out of the project's copy

### Requirement: Stale-read redirects are not strikes
The system SHALL NOT count a failed tool result that is a stale-read gate redirect (EDIT INTERCEPTED) or an unknown read receipt error toward a worker's strike streak, and SHALL NOT let it reset the streak either. An exact repeat of the previous call SHALL still count as a strike.

**Why:** The strike streak exists to catch a worker that keeps calling tools the same wrong way, and a stale-read redirect is not that: it is Mnemo telling the worker its read is out of date, and a re-read resolves it. Counting it would escalate a worker for following Mnemo's own instruction, so it neither adds a strike nor resets the streak; an exact repeat of the previous call still counts, because that is the behaviour the streak is for.

**History:**
- 2026-11-19 · added · plan 5b85ab61 "Long commands without polling: silence timeout, job tools, run_checks, neutral…" · The system SHALL NOT count a failed tool result that is a stale-read gate redirect (EDIT INTERCEPTED) or an unknown… · [change](../../changes/archive/2026-11-19-5b85ab61-long-commands-without-polling-silence-tim/)

#### Scenario: Intercepted edit followed by a re-read
- **WHEN** a worker's edit is intercepted by the stale-read gate
- **WHEN** the worker re-reads the file and edits again
- **THEN** no strike nudge is sent for those calls

#### Scenario: Repeated identical intercepted call
- **WHEN** a worker sends the same intercepted edit call three times in a row
- **THEN** the repeats count as strikes as before

### Requirement: Agent tiers are decided before fold-down
Whether a dispatch goes to a Claude Code agent SHALL be decided from the tier routing settled on (the lead's explicit tier, or for tier auto the cleared kNN hint or the fallback tier) before an empty tier folds down.

**Why:** An empty tier folds down to the nearest tier with a model, but "runs as a Claude Code agent" is a property of the tier the dispatch actually settled on, not of the model list. Deciding it after the fold would hand the step to the agent of a tier nobody chose; deciding before means an empty agent tier folds to the next tier that has a model and runs there, exactly as the tier resolution says it should.

**History:**
- 2026-11-22 · added · plan e21c4820 "A tier can run as a Claude Code agent (Opus, Sonnet, Haiku, Fable)" · Whether a dispatch goes to a Claude Code agent SHALL be decided from the tier routing settled on (the lead's explicit… · [change](../../changes/archive/2026-11-22-e21c4820-a-tier-can-run-as-a-claude-code-agent-opu/)
- 2026-12-03 · modified · plan d834ee41 "Remove Laya from Mnemo: the lead picks the tier, kNN over past outcomes is a…" · Whether a dispatch goes to a Claude Code agent SHALL be decided from the tier routing settled on (the lead's explicit… · [change](../../changes/archive/2026-12-03-d834ee41-remove-laya-from-mnemo-the-lead-picks-the/)

#### Scenario: Empty agent tier
- **WHEN** the high tier has claude_agent opus and no models
- **WHEN** Claude Code leads and dispatches on high
- **THEN** the step is handed to the Claude Code agent

### Requirement: Fix rounds on agent workers are recorded
team_route_fix on a Claude Code agent worker SHALL record the fix round as for a Mnemo worker and return the fix text with the SendMessage instruction for the registered agent; team_agent_done SHALL close the round.

**Why:** A route-fix round on an agent worker is the same review mechanism as on a Mnemo worker — the finding has to come back as fix text — but the agent cannot be prompted like a session, so the round is recorded on the worker and the fix travels with the SendMessage instruction for the registered agent. team_agent_done closes the round, so the round's evidence comes from the agent that actually did the work.

**History:**
- 2026-11-22 · added · plan ca7f2177 "Claude Code agent workers are observable and work like Mnemo workers" · team_route_fix on a Claude Code agent worker SHALL record the fix round as for a Mnemo worker and return the fix text… · [change](../../changes/archive/2026-11-22-ca7f2177-claude-code-agent-workers-are-observable/)

#### Scenario: Routed fix
- **WHEN** the lead routes a finding to an agent worker
- **THEN** the worker is Fixing with the round recorded
- **AND** the answer carries the SendMessage instruction and the fix text

### Requirement: Usage-limited models are skipped
When a worker fails because its model hit a provider usage limit, Mnemo SHALL treat that model as unavailable for six hours, so tier resolution and fold-down skip it. In routing mode auto Mnemo SHALL resume the worker on its re-resolved tier; otherwise the failure notice SHALL name the resume call. Fix-round prompts SHALL ask for the narrowest covering tests instead of the full checks.

**Why:** A usage limit is temporary and shared: a weekly limit hit by one worker will fail the next one too, and folding down onto a model that is still limited only repeats the failure. Marking the model unavailable for six hours lets tier resolution and fold-down skip it, and in auto mode the worker resumes on its re-resolved tier by itself instead of waiting for the lead to notice the failure.

**History:**
- 2026-11-22 · added · plan e5d93df3 "Workers start fresh and review rounds run faster" · When a worker fails because its model hit a provider usage limit, Mnemo SHALL treat that model as unavailable for six… · [change](../../changes/archive/2026-11-22-e5d93df3-workers-start-fresh-and-review-rounds-run/)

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

**Why:** An external lead that pins a model on a tier that runs as a Claude Code agent has asked for something the tier does not do, and both readings — run the model, or run the agent — are defensible. The system starts the Mnemo worker the lead asked for and warns that the model bypasses the agent, so the lead learns the tier's real shape instead of its dispatch being refused over a setting it may not have known about.

**History:**
- 2026-11-22 · added · plan e52e0be1 "The lead sees and follows the live tier setup" · A dispatch from the external lead that pins a model on a tier which runs as a Claude Code agent SHALL warn that the… · [change](../../changes/archive/2026-11-22-e52e0be1-the-lead-sees-and-follows-the-live-tier-s/)

#### Scenario: Pinned model on an agent tier
- **WHEN** high runs as a Claude Code agent opus
- **WHEN** the lead dispatches with tier high and an explicit model
- **THEN** the result warns that the model bypasses the agent
- **AND** a Mnemo worker starts on the pinned model

### Requirement: Escalation honours run as
When Claude Code leads, moving an implementation worker onto a tier that runs as a Claude Code agent, by team_resume, auto escalation or usage-limit auto-resume, SHALL stop its Mnemo session and hand the step to the lead's agent with a claude_agent block. Without an external lead the move SHALL switch models as before.

**Why:** Escalating a worker moves its rung, and on a tier that runs as a Claude Code agent the rung is a hand-off: keeping the Mnemo session would run the work on a model the tier no longer names. So resume, auto escalation and usage-limit auto-resume stop the session and hand the step to the lead's agent; without an external lead there is no agent to hand to, and the move switches models exactly as before.

**History:**
- 2026-11-22 · added · plan e52e0be1 "The lead sees and follows the live tier setup" · When Claude Code leads, moving an implementation worker onto a tier that runs as a Claude Code agent, by team_resume,… · [change](../../changes/archive/2026-11-22-e52e0be1-the-lead-sees-and-follows-the-live-tier-s/)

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

**Why:** An agent worker's launch is the lead's own act, so two agent workers waiting on one lead means one of them is waiting for a session that will never start it — the "stalled" state that already looked like a bug. Refusing the second dispatch keeps one launch at a time, and the cap of three running agents keeps the lead's own runtime from becoming the thing that stalls.

**History:**
- 2026-11-23 · added · plan 4d920eec "Claude Code agents run in warm Mnemo pools through Claude's own worktree…" · A dispatch or hand-off that would leave a second agent worker waiting for its agent SHALL be refused, and so SHALL one… · [change](../../changes/archive/2026-11-23-4d920eec-claude-code-agents-run-in-warm-mnemo-pool/)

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

**Why:** After the tier is chosen the dispatch knows the worker's shape, and placement follows from it: a Mnemo-model worker goes to a paired node with a free slot whose operating system can run the project's checks, because a node that cannot run cargo cannot check the work it produces. A host the lead names always wins, since a person who pinned a host knows something about the work the placement heuristic does not.

**History:**
- 2026-11-25 · added · plan 9a2f4b67 "Remote workers, phase 3: the hub places Mnemo workers on paired nodes" · After the tier is chosen, dispatch SHALL place a Mnemo-model worker on a connected paired worker node that has a free… · [change](../../changes/archive/2026-11-25-9a2f4b67-remote-workers-phase-3-the-hub-places-mne/)
- 2026-11-26 · modified · plan 5e64ccd5 "Remote workers, phase 4: Claude Code agent workers on a paired host" · After the tier is chosen, dispatch SHALL place a Mnemo-model worker on a connected paired worker node that has a free… · [change](../../changes/archive/2026-11-26-5e64ccd5-remote-workers-phase-4-claude-code-agent/)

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

**Why:** A worker record keeps the connection it was dispatched on, and that connection can be unlinked or replaced while the worker is still active; naming the stored one sends the next command to a host that is no longer reachable. Reading the live link, and saying plainly when there is none, is what lets the lead re-pair instead of retrying a dead connection. Host state is reported only for active workers, because a finished worker's host no longer matters.

**History:**
- 2026-11-26 · added · plan e8cb5112 "Remote workers, phase 5: Worker hosts in the app (settings, pairing, host…" · A continue answer (team_message or team_route_fix to a remote Claude Code agent worker) SHALL name the host's currently… · [change](../../changes/archive/2026-11-26-e8cb5112-remote-workers-phase-5-worker-hosts-in-th/)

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

**Why:** When the hint cannot answer, the dispatch still has to pick a tier, and the safe default depends on the risk: a high-risk dispatch or a bug-fixing plan's step goes to the high tier while anything else goes to the configured fallback. That replaced a silently routine-tier dispatch after a Laya rebuild, and the answer names the tier it fell back to so the fallback is a visible decision rather than an invisible default.

**History:**
- 2026-11-29 · added · plan e3b47bb3 "Laya offline right after a rebuild silently drops dispatches to the routine tier" · When Laya is offline in auto mode and the lead named no tier or model, the system SHALL run a review_risk high dispatch… · [change](../../changes/archive/2026-11-29-e3b47bb3-laya-offline-right-after-a-rebuild-silent/)
- 2026-12-03 · modified · plan d834ee41 "Remove Laya from Mnemo: the lead picks the tier, kNN over past outcomes is a…" · When a dispatch has tier auto (or no tier in auto mode) and no kNN hint clears, the system SHALL run a review_risk high… · [change](../../changes/archive/2026-12-03-d834ee41-remove-laya-from-mnemo-the-lead-picks-the/)

#### Scenario: High-risk dispatch without a clearing hint
- **WHEN** the lead dispatches with tier auto and review_risk high
- **WHEN** no kNN hint clears
- **THEN** the worker runs on the high tier
- **AND** the answer says there was no clear routing hint and names the high tier as the fallback

### Requirement: Imported routing labels
The system SHALL accept judged or synthetic tier labels only as `label_import` rows in the routing log, each carrying a case id recomputed from its text, a ladder tier other than escalate, its origin and its judge, and MUST NOT count them as evaluation cases or as real labels.

**History:**
- 2026-12-08 · added · plan d4d7605c "More tier-routing training data: imported judged/synthetic labels and an honest proven-tier eval" · [change](../../changes/archive/2026-12-08-d4d7605c-more-tier-routing-training-data-imported/)

#### Scenario: Dry-run import
- **WHEN** the lead imports a label file without --write
- **THEN** nothing is appended
- **AND** per-tier counts and per-line rejects are printed

#### Scenario: Escalate is rejected
- **WHEN** an import line names the escalate or custom tier
- **THEN** that line is rejected with a reason and the other lines still import

## Removed Requirements

### One classification per dispatch
Removed 2026-12-03 by plan d834ee41 "Remove Laya from Mnemo: the lead picks the tier, kNN over past outcomes is a…": Laya is removed; dispatches are no longer classified by a model. · [change](../../changes/archive/2026-12-03-d834ee41-remove-laya-from-mnemo-the-lead-picks-the/)

**Why:** Not recorded when this requirement was added.

**History:**
- 2026-11-29 · modified · plan e3b47bb3 "Laya offline right after a rebuild silently drops dispatches to the routine tier" · The system SHALL settle at most one classification per implementation dispatch, from the step text plus the brief,… · [change](../../changes/archive/2026-11-29-e3b47bb3-laya-offline-right-after-a-rebuild-silent/)
- 2026-12-03 · removed · plan d834ee41 "Remove Laya from Mnemo: the lead picks the tier, kNN over past outcomes is a…" · Laya is removed; dispatches are no longer classified by a model. · [change](../../changes/archive/2026-12-03-d834ee41-remove-laya-from-mnemo-the-lead-picks-the/)

### Confidence gates read the top probability
Removed 2026-12-03 by plan d834ee41 "Remove Laya from Mnemo: the lead picks the tier, kNN over past outcomes is a…": Laya is removed; only the kNN share gate remains. · [change](../../changes/archive/2026-12-03-d834ee41-remove-laya-from-mnemo-the-lead-picks-the/)

**Why:** Not recorded when this requirement was added.

**History:**
- 2026-12-03 · removed · plan d834ee41 "Remove Laya from Mnemo: the lead picks the tier, kNN over past outcomes is a…" · Laya is removed; only the kNN share gate remains. · [change](../../changes/archive/2026-12-03-d834ee41-remove-laya-from-mnemo-the-lead-picks-the/)

### Non-gating classification never blocks dispatch
Removed 2026-12-03 by plan d834ee41 "Remove Laya from Mnemo: the lead picks the tier, kNN over past outcomes is a…": There is no background classification any more. · [change](../../changes/archive/2026-12-03-d834ee41-remove-laya-from-mnemo-the-lead-picks-the/)

**Why:** Not recorded when this requirement was added.

**History:**
- 2026-11-05 · added · plan c74b1987 "Laya async: explicit-choice dispatches never wait for the classification" · When a dispatch carries an explicit lead or user tier or model choice, the system SHALL start the worker without… · [change](../../changes/archive/2026-11-05-c74b1987-laya-async-explicit-choice-dispatches-nev/)
- 2026-12-03 · removed · plan d834ee41 "Remove Laya from Mnemo: the lead picks the tier, kNN over past outcomes is a…" · There is no background classification any more. · [change](../../changes/archive/2026-12-03-d834ee41-remove-laya-from-mnemo-the-lead-picks-the/)

### Drift nudges read only new guidance
Removed 2026-12-03 by plan d834ee41 "Remove Laya from Mnemo: the lead picks the tier, kNN over past outcomes is a…": The drift check was classifier-only and is removed with Laya. · [change](../../changes/archive/2026-12-03-d834ee41-remove-laya-from-mnemo-the-lead-picks-the/)

**Why:** Not recorded when this requirement was added.

**History:**
- 2026-11-08 · added · plan c8ca85c6 "Laya's drift nudge skips read-back answers and Mnemo2's own fix prompts" · The system SHALL run the drift check only on a lead or user message that can carry new work. · [change](../../changes/archive/2026-11-08-c8ca85c6-laya-s-drift-nudge-skips-read-back-answer/)
- 2026-11-29 · modified · plan f8088ffd "Mnemo effectiveness: cheaper checks, flake handling, reliable agent hand-off,…" · The system SHALL run the drift check only on a lead or user message that can carry new work. · [change](../../changes/archive/2026-11-29-f8088ffd-mnemo-effectiveness-cheaper-checks-flake/)
- 2026-12-03 · removed · plan d834ee41 "Remove Laya from Mnemo: the lead picks the tier, kNN over past outcomes is a…" · The drift check was classifier-only and is removed with Laya. · [change](../../changes/archive/2026-12-03-d834ee41-remove-laya-from-mnemo-the-lead-picks-the/)

### Hosted classifier backend
Removed 2026-12-03 by plan d834ee41 "Remove Laya from Mnemo: the lead picks the tier, kNN over past outcomes is a…": Laya, including its hosted Jev mode, is removed from the product. · [change](../../changes/archive/2026-12-03-d834ee41-remove-laya-from-mnemo-the-lead-picks-the/)

**Why:** Not recorded when this requirement was added.

**History:**
- 2026-12-02 · added · plan d8810c85 "Hosted Jev-compatible classifier in Settings (URL + API key)" · The system SHALL let the user point the Laya classifier at a hosted Jev-compatible service by saving its base URL in… · [change](../../changes/archive/2026-12-02-d8810c85-hosted-jev-compatible-classifier-in-setti/)
- 2026-12-03 · removed · plan d834ee41 "Remove Laya from Mnemo: the lead picks the tier, kNN over past outcomes is a…" · Laya, including its hosted Jev mode, is removed from the product. · [change](../../changes/archive/2026-12-03-d834ee41-remove-laya-from-mnemo-the-lead-picks-the/)

## History

- 2026-12-08 · plan d4d7605c "More tier-routing training data: imported judged/synthetic labels and an honest proven-tier eval" · added "Imported routing labels"; modified "kNN overlay over the routing log" — imported label_import rows vote at half weight and never count toward knn_min_rows (revised during plan); modified "Routing decisions travel with the repository and the installer" · [change](../../changes/archive/2026-12-08-d4d7605c-more-tier-routing-training-data-imported/)

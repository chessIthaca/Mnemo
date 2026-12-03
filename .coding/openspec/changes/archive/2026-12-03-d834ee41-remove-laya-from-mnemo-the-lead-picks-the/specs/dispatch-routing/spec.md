## MODIFIED Requirements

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

### Requirement: Escalation and fix-round step-down
The system SHALL escalate a worker one tier up on a second failed review round on the same finding, a route-fix round that leaves its finding open, a strike streak, or a high-severity audit finding after a fix round. A route-fix round with tier `auto` SHALL keep the worker's current tier.

#### Scenario: Escalation outside auto mode
- **WHEN** routing mode is shadow and a worker's finding stays open after a route-fix round
- **THEN** the lead gets a notice suggesting team_resume with the next tier up

### Requirement: Agent tiers are decided before fold-down
Whether a dispatch goes to a Claude Code agent SHALL be decided from the tier routing settled on (the lead's explicit tier, or for tier auto the cleared kNN hint or the fallback tier) before an empty tier folds down.

#### Scenario: Empty agent tier
- **WHEN** the high tier has claude_agent opus and no models
- **WHEN** Claude Code leads and dispatches on high
- **THEN** the step is handed to the Claude Code agent

### Requirement: Offline fallback follows the review risk
When a dispatch has tier auto (or no tier in auto mode) and no kNN hint clears, the system SHALL run a review_risk high dispatch or a bug_fixing plan's step on the high tier and any other dispatch on the configured fallback tier, and the dispatch answer SHALL name the tier it fell back to.

#### Scenario: High-risk dispatch without a clearing hint
- **WHEN** the lead dispatches with tier auto and review_risk high
- **WHEN** no kNN hint clears
- **THEN** the worker runs on the high tier
- **AND** the answer says there was no clear routing hint and names the high tier as the fallback

## REMOVED Requirements

### Requirement: One classification per dispatch
Laya is removed; dispatches are no longer classified by a model.

### Requirement: Confidence gates read the top probability
Laya is removed; only the kNN share gate remains.

### Requirement: Non-gating classification never blocks dispatch
There is no background classification any more.

### Requirement: Drift nudges read only new guidance
The drift check was classifier-only and is removed with Laya.

### Requirement: Hosted classifier backend
Laya, including its hosted Jev mode, is removed from the product.


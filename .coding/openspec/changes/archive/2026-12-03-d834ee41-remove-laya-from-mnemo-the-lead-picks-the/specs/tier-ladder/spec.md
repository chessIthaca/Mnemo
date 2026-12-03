## MODIFIED Requirements

### Requirement: One Tiers page
The system SHALL configure the ladder and the routing hint on one Settings > Tiers page in Mnemo2. The page MUST NOT offer any Laya install, hosted service or Laya feature settings.

#### Scenario: Routing hint block
- **WHEN** the user opens Settings > Tiers
- **THEN** the page shows how many finished steps the hint has learned from and when hints start

### Requirement: Five fixed tiers
The system SHALL keep exactly five tiers in fixed order: trivial, routine, medium, high and escalate, each with an id, a name, a definition, an ordered model list and an optional reasoning effort. Escalate SHALL never be a kNN routing hint answer, and the lead's team_dispatch SHALL refuse it for fresh work; team_resume and team_route_fix MAY move an existing worker to it.

#### Scenario: Routing never picks escalate
- **WHEN** the lead dispatches with tier auto and the kNN hint clears
- **THEN** the chosen tier is one of trivial, routine, medium or high

#### Scenario: Lead picks escalate for fresh work
- **WHEN** the lead calls team_dispatch with tier escalate
- **THEN** the dispatch is refused as escalation only, never a first pick
- **AND** no worker is provisioned

### Requirement: Five fixed tiers
The system SHALL keep exactly five tiers in fixed order: trivial, routine, medium, high and escalate, each with an id, a name, a definition, an ordered model list and an optional reasoning effort. Escalate SHALL never be a kNN routing hint answer, and the lead's team_dispatch SHALL refuse it for fresh work; team_resume and team_route_fix MAY move an existing worker to it.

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

## REMOVED Requirements

### Requirement: Where Laya runs
Laya is removed from the product.


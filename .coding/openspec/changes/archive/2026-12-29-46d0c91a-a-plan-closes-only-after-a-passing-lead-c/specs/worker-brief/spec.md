## MODIFIED Requirements

### Requirement: Workers get the whole plan at dispatch
The system SHALL give every implementation worker, at dispatch, its plan's title, goal, kind, context, decisions, interfaces, acceptance scenarios, spec changes, schema sections, the step list and the full text of its own step, followed by the lead's brief, and SHALL NOT include the plan's progress notes, its recorded lead check or its closing verification.

**Why:** A worker cannot read the lead branch: plan files are often uncommitted there and worker file tools are confined to their own worktree, so the dispatch header is the only copy of the plan it gets. Sending the whole plan — decisions, interfaces, scenarios, spec changes — rather than just its step lets the worker judge its step against the reason it exists without a round trip to the lead. Progress notes, the recorded lead check and the closing verification are left out because they are execution state that changes constantly and describes what the lead already knows.

#### Scenario: Dispatch header
- **WHEN** the lead dispatches a worker on step 2 of a plan with a decision and a spec change
- **THEN** the worker's instructions contain the decision, the spec change and step 2's full text before the brief
- **AND** they contain no progress note

#### Scenario: No close evidence in the brief
- **WHEN** the plan has a recorded lead check and a closing verification
- **THEN** a worker's instructions contain neither


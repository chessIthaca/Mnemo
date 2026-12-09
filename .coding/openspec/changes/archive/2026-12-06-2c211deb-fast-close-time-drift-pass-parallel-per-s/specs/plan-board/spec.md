## ADDED Requirements

### Requirement: The close-time drift pass is bounded and incremental
The drift pass SHALL check the touched specs concurrently, SHALL give each spec's model check at most 90 seconds before falling back to the deterministic check for that spec, and SHALL re-check on a later close attempt only the specs whose merged text or change lines differ from the last successful check. A spec whose model check failed or timed out SHALL be checked again on the next attempt.

**Why:** A sequential, unbounded pass made FactoryGame's 7-spec close take 8–10 minutes per attempt, and every retry after fixing one finding paid for all specs again. Rejected: dropping the model pass (it is what catches stale prose) and a plan-wide cache only (any plan_update invalidated it).

**Decisions:**
- Findings keep their ids in capability order although the checks run concurrently.
- The checker runs at the trivial tier's low reasoning effort.

#### Scenario: A slow model check
- **WHEN** one spec's drift model call takes longer than 90 seconds
- **THEN** that spec's deterministic findings stand and the close continues

#### Scenario: A retry after a fix
- **WHEN** the lead fixes a finding in spec A and retries the close of a plan touching specs A and B
- **THEN** only spec A is checked again


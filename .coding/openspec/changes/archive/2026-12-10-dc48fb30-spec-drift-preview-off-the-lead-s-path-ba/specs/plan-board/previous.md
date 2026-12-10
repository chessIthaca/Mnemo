# plan-board: text before plan dc48fb30

### Requirement: Spec changes are previewed for contradictions when they are written
When plan_create or plan_update records spec deltas or spec edits, its result SHALL list the statements of the touched specs that the plan's spec changes contradict, found by the same check the close-time drift pass runs, as an advisory that refuses nothing and records no finding; a spec whose check does not finish within 30 seconds SHALL be named as not checked. The close-time drift pass SHALL still gate the close.

**Why:** Spec contradictions surfaced only when a plan tried to close, which cost the FactoryGame lead three extra rounds and cost this project a blocked close on the keychain plan, although everything the check needs exists as soon as the spec changes are written. Running the same check at write time as an advisory lets the lead fix the spec text before work starts, while keeping the close gate as the authority. Persisting the early findings as blocking d-ids was rejected: it would block closes on findings the lead already fixed through later edits.

**History:**
- 2026-12-08 · added · plan 9d256baa "Lead feedback from FactoryGame: rerun on the lead check, failing tests up front, team_delete, quieter stale-base, early spec conflicts, self-ticking integration step, checks.toml docs" · plan_create/plan_update preview spec drift as an advisory · [change](../../changes/archive/2026-12-08-9d256baa-lead-feedback-from-factorygame-rerun-on-t/)

#### Scenario: A contradiction is previewed
- **WHEN** plan_update adds a spec edit that contradicts a sentence in the touched spec
- **THEN** the result lists that sentence under 'Spec drift preview'
- **AND** no spec finding is recorded
- **AND** the close still blocks on it until it is fixed

#### Scenario: No spec changes, no preview
- **WHEN** plan_update records only progress
- **THEN** no drift check runs

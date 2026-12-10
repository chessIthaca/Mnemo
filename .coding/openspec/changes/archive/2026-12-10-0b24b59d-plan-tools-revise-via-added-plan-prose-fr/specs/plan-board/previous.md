# plan-board: text before plan 0b24b59d

### Requirement: A refused plan is held as a draft and resumed by draft_id
When plan_create refuses a plan it SHALL hold the submitted arguments as a draft and name the draft id in the refusal. A plan_create call carrying that draft_id MUST take the draft's fields for every field it does not send, and step_edits MUST replace single steps of the draft. A successful create SHALL delete its draft, and drafts older than seven days SHALL be discarded.

**Why:** Plans are written as full step specs (7-19 kB), so a refusal that forces the lead to resend the whole plan costs 15-40s of model output per retry; in FactoryGame half the creates hit a refusal and one took 150s. Rejected alternatives: weakening the gates (they catch real gaps), and a separate validate tool (the lead would still write the plan twice).

**Decisions:**
- Drafts are raw argument JSON under the git-ignored .coding/tmp/plan-drafts/, not board rows, so a refusal still writes no plan.

**History:**
- 2026-12-06 · added · plan f189c640 "plan_create refusals stop costing a full plan rewrite: held drafts, one refusal for every gate, recall run on refusal" · Refused plans are held as drafts and resumed by draft_id. · [change](../../changes/archive/2026-12-06-f189c640-plan-create-refusals-stop-costing-a-full/)

#### Scenario: Retry only the missing step
- **WHEN** plan_create is refused because step 2 names no file
- **THEN** the refusal names a draft id
- **AND** plan_create with that draft_id and a step_edits entry for step 2 creates the plan

#### Scenario: Unknown draft
- **WHEN** plan_create names a draft id that does not exist
- **THEN** it is refused with a message asking for the whole plan

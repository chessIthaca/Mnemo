## ADDED Requirements

### Requirement: plan_show answers short and names the parts it left out
plan_show SHALL answer with the plan's goal, every step as its header line with its state, decisions, interfaces, acceptance scenarios, the spec changes in plain words, the drift findings and the last five progress entries, and its last line SHALL name the sections it left out. It SHALL print a section named in `include` whole, the step named in `step` in full, and the whole plan for `full`. It MUST refuse an unknown section name or step number with the names or the number of steps the plan has.

**Why:** 292 plan_show answers in eight days held 7.07 million characters, median 22,388; 28 percent was the raw spec changes that the same answer sums up in plain words, and 16 percent the context the lead had written itself. It fills the lead's context and forces compactions. Rejected: paging, because a page number says nothing about its content, and shortening without naming what is missing, because the lead would take the short answer for the whole plan.

**Decisions:**
- Same form as team_status: a short answer, and `include` for the named parts.
- `include` and `step` extend the short answer, so one call gives a reviewer the step in full beside the decisions and interfaces.
- A left-out section of at most 300 characters is printed, because naming it would cost a second call for nothing.

#### Scenario: Default answer
- **WHEN** the lead calls plan_show for a plan with a long context
- **THEN** the answer has no context text
- **AND** its last line names context

#### Scenario: One step for a review
- **WHEN** the lead calls plan_show with step 2
- **THEN** the answer has the full text of step 2 and the headers of the other steps
- **AND** it also holds the decisions and interfaces

#### Scenario: Everything
- **WHEN** the lead calls plan_show with full true
- **THEN** the answer is the whole plan


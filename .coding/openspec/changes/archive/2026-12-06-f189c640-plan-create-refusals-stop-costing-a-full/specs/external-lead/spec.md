## ADDED Requirements

### Requirement: A missed recall is run for the lead and the plan is held
When an attached external lead calls plan_create without the required memory_search, Mnemo SHALL run that search on the plan's title and goal (and the bug-record search for a bug_fixing plan), record it as the lead's search, hold the plan as a draft, and refuse with the search results and the draft id, so that a retry with the draft id alone MUST pass the recall gate.

**Why:** The recall gate was the most frequent plan_create refusal and was reported only after the lead had written the whole plan, which the retry then rewrote unchanged. Running the search ourselves keeps the gate's purpose (the lead reads prior knowledge before the plan exists) without the rewrite. Rejected: silently creating the plan with the search appended, since the lead would never weigh the results before the plan exists.

#### Scenario: Plan without recall
- **WHEN** an attached external lead calls plan_create with no memory_search since its last plan
- **THEN** the result is a refusal holding a draft id and memory_search results
- **AND** plan_create with only that draft id creates the plan


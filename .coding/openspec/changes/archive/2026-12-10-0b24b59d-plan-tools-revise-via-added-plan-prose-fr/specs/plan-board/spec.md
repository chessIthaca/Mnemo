## ADDED Requirements

### Requirement: Plan prose can come from a Markdown draft file
plan_create and plan_update SHALL accept from_file, a project-relative path to a Markdown file under .coding/tmp/plan-drafts, whose fixed sections (title line, Goal, Context, Steps, Interfaces, Acceptance scenarios) supply the plan's prose fields; fields given explicitly in the call SHALL win over the file, the file SHALL be used verbatim and never changed, and a path outside that folder or not ending in .md SHALL be refused. Every gate SHALL apply to the resulting plan exactly as to one sent inline.

**Why:** Step specs carry quotes, backticks and code, and a plan_create of about 20 KB sent as one JSON tool call broke twice in the client before Mnemo saw it. A file written with a file tool needs no JSON escaping, and editing one step becomes a small file edit instead of re-sending the whole plan. Splitting a plan into many small calls was rejected: the thin-plan and spec-impact gates are right to see the whole plan at once.

**Decisions:**
- Structured fields (spec deltas, spec edits, spec impact) stay JSON; only prose moves to the file.
- A refused create holds the expanded fields as its draft, so a draft_id retry needs no file.

#### Scenario: A plan is created from a file
- **WHEN** plan_create names a Markdown draft under .coding/tmp/plan-drafts with title, goal, context and steps
- **THEN** the plan is created with those fields verbatim
- **AND** a step holding quotes, backticks and a fenced code block is unchanged

#### Scenario: A path outside the drafts folder is refused
- **WHEN** from_file points outside .coding/tmp/plan-drafts or at a non-.md file
- **THEN** the call is refused with a message naming the path

## MODIFIED Requirements

### Requirement: A refused plan is held as a draft and resumed by draft_id
When plan_create refuses a plan it SHALL hold the submitted arguments as a draft, with the fields a from_file draft supplied filled in, and name the draft id in the refusal. A plan_create call carrying that draft_id MUST take the draft's fields for every field it does not send, and step_edits MUST replace single steps of the draft. A successful create SHALL delete its draft, and drafts older than seven days SHALL be discarded.

**Why:** Plans are written as full step specs (7-19 kB), so a refusal that forces the lead to resend the whole plan costs 15-40s of model output per retry; in FactoryGame half the creates hit a refusal and one took 150s. Rejected alternatives: weakening the gates (they catch real gaps), and a separate validate tool (the lead would still write the plan twice). The from_file fields are held filled in so that a retry by draft_id never depends on the Markdown file still being there or unchanged.

**Decisions:**
- Drafts are raw argument JSON under the git-ignored .coding/tmp/plan-drafts/, not board rows, so a refusal still writes no plan.
- A draft holds the expanded fields, not the from_file path, so the held plan is exactly what was checked.

#### Scenario: Retry only the missing step
- **WHEN** plan_create is refused because step 2 names no file
- **THEN** the refusal names a draft id
- **AND** plan_create with that draft_id and a step_edits entry for step 2 creates the plan

#### Scenario: Unknown draft
- **WHEN** plan_create names a draft id that does not exist
- **THEN** it is refused with a message asking for the whole plan

#### Scenario: A refused plan from a file is held expanded
- **WHEN** plan_create with from_file is refused
- **THEN** the held draft carries the file's title, goal, context and steps
- **AND** a retry by draft_id succeeds after the file was deleted


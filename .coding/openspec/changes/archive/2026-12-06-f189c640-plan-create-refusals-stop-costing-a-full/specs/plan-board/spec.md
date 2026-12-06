## ADDED Requirements

### Requirement: A refused plan is held as a draft and resumed by draft_id
When plan_create refuses a plan it SHALL hold the submitted arguments as a draft and name the draft id in the refusal. A plan_create call carrying that draft_id MUST take the draft's fields for every field it does not send, and step_edits MUST replace single steps of the draft. A successful create SHALL delete its draft, and drafts older than seven days SHALL be discarded.

**Why:** Plans are written as full step specs (7-19 kB), so a refusal that forces the lead to resend the whole plan costs 15-40s of model output per retry; in FactoryGame half the creates hit a refusal and one took 150s. Rejected alternatives: weakening the gates (they catch real gaps), and a separate validate tool (the lead would still write the plan twice).

**Decisions:**
- Drafts are raw argument JSON under the git-ignored .coding/tmp/plan-drafts/, not board rows, so a refusal still writes no plan.

#### Scenario: Retry only the missing step
- **WHEN** plan_create is refused because step 2 names no file
- **THEN** the refusal names a draft id
- **AND** plan_create with that draft_id and a step_edits entry for step 2 creates the plan

#### Scenario: Unknown draft
- **WHEN** plan_create names a draft id that does not exist
- **THEN** it is refused with a message asking for the whole plan

### Requirement: One refusal lists the issues of every plan_create gate
plan_create SHALL check the resumability, spec-delta, spec-edit, spec-impact and strict-ownership gates together and MUST report every failing gate's issues in one refusal, skipping only a gate whose input an earlier failure makes meaningless.

**Why:** The gates used to stop at the first failure, so a plan that was both thin and missing a spec delta was refused twice in a row, each refusal costing a full rewrite. Reporting all at once lets one corrected retry pass.

#### Scenario: Thin and missing a delta
- **WHEN** a plan has a step naming no file and another step touching a governed file without a spec delta
- **THEN** one refusal lists both issues

### Requirement: The lead can look up which capabilities govern files before planning
The board SHALL offer a read-only spec_owners tool that names, for each given path, every capability whose governed_files match it, using the same matching as the plan_create spec-impact gate, and the plan_create description MUST open with a pre-send checklist naming the step-path rule, spec_owners, and the external lead's memory_search.

**Why:** The spec-impact gate was the second most frequent plan_create refusal (~30 in FactoryGame) and the ownership map lives in per-project config the lead cannot see in a tool description; shared anchor files are governed by two capabilities, which even a lead that read config.yaml missed. A lookup before writing turns a refusal plus a full-plan resend into one cheap call. Rejected: listing the map in the description (project-specific and long).

#### Scenario: A shared anchor file
- **WHEN** spec_owners is called with a file governed by two capabilities
- **THEN** both capabilities are named

#### Scenario: Lookup and gate agree
- **WHEN** a plan's steps touch the files spec_owners was asked about
- **THEN** the spec-impact refusal names exactly the capabilities spec_owners named


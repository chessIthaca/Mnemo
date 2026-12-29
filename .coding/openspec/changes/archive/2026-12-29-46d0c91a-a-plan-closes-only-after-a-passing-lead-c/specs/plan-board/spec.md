## ADDED Requirements

### Requirement: A plan closes only after a passing lead check holds all its merges
An implementation or bug_fixing plan that merged at least one worker change SHALL close only when a passing lead check is recorded on the plan whose merges are exactly the plan's current landed merges. The lead check SHALL be recorded by Mnemo, never by the lead. A research plan, a plan whose landed merges all changed Markdown files only, and a project whose .coding/checks.toml configures no lead-check command SHALL be exempt. A close without the record SHALL be refused with a reason that names the missing lead check, the number of merges it must hold and team_run_checks with no worker_id; a recorded pass that lacks a merge landed or reverted since SHALL be refused the same way, naming the tip it was recorded at.

**Why:** The lead check is the only run of the lead-scope commands (in this repo the slow e2e suites and the kernel example build) on the integrated tree, yet it was required only through the Integration check step that plans with parallel steps get, so a plan whose steps ran one after another closed without it and a broken e2e suite surfaced only on the next pull request. Appending an Integration check step to every plan was rejected: the lead can tick a step by hand, and that step's only-undone-step rule fights with a lead's own final steps. A gate on a pass Mnemo records cannot be ticked around.

**Decisions:**
- The pass is stored on the plan's board row with its tip and the merges it held; the gate compares those merges with the plan's current ones as a set, so a later merge or a revert needs a new lead check.
- Docs-only means every landed merge's diff against its first parent touches Markdown files only, the test the documentation-only check skip already uses; a plan that merged nothing is exempt because there is no integrated worker change to check.
- The gate runs after the team review and the bug_fixing gate and before the knowledge nudge and the drift pass, and its reason is listed together with the closing-verification reason, so one refusal names everything missing.

#### Scenario: A one-step plan waits for the lead check
- **WHEN** a plan with one step merges a change to a Rust file
- **WHEN** no lead check has passed since
- **THEN** the close is refused naming the missing lead check and team_run_checks
- **AND** a lead check that passes at a tip holding the merge closes the plan

#### Scenario: A merge after the lead check needs another
- **WHEN** a lead check passed holding the plan's first merge
- **WHEN** a second merge of the plan lands
- **THEN** the close is refused saying the recorded lead check does not hold the plan's current 2 merges

#### Scenario: Docs-only and research plans are exempt
- **WHEN** every merge of a plan changed Markdown files only
- **THEN** the plan closes without a lead check


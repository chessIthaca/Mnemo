# plan-board

## Purpose
How the plan board ties plans to the project's OpenSpec current-state specs: plan_create and plan_update refuse steps that touch a capability's governed files unless the plan carries a spec delta or an explicit no-spec-impact declaration.

## Requirements

### Requirement: Spec-impact gate on plan creation
plan_create SHALL refuse a plan whose steps touch files governed by a capability's file map unless the plan carries a spec delta for that capability or an explicit no-spec-impact declaration with a reason; the refusal SHALL name the capability and both remedies. A spec delta that creates a new capability SHALL declare its governed files. plan_update add_steps SHALL apply the same gate to steps added after creation.

**Why:** The user asked on 2026-11-05 to make sure OpenSpec is always used. Spec deltas were encouraged but never required, and the gap was real: the whole LLM trace feature shipped with no capability spec at all until plan fdc334b4 added llm-trace, and the specs held only dispatch-routing, external-lead, tier-ladder and worker-brief. Prose in a review checklist did not close it, so the gate moved into the tools that create plans, where a governed file cannot be planned around.

**Decisions:**
- Enforcement lives in plan_create and plan_update, not in the lead's memory: a rule only a reviewer remembers is not enforced (plan a707e9fa).
- A no-spec-impact declaration must carry a reason, because a bare flag would become the default answer.

**History:**
- 2026-11-05 · added · plan a707e9fa "OpenSpec always-used: capability file maps gate plan_create on spec impact" · plan_create SHALL refuse a plan whose steps touch files governed by a capability's file map unless the plan carries a… · [change](../../changes/archive/2026-11-05-a707e9fa-openspec-always-used-capability-file-maps/)

#### Scenario: A governed-file plan without a delta is refused
- **WHEN** a plan's steps touch a capability's governed files
- **WHEN** no spec delta for that capability is attached
- **WHEN** no explicit no-impact declaration is carried
- **THEN** plan_create refuses
- **AND** the refusal names the capability and both remedies

#### Scenario: A delta or an explicit declaration passes
- **WHEN** the same plan carries a spec delta for the capability
- **WHEN** or an explicit no-spec-impact declaration with a reason
- **THEN** plan_create accepts the plan

#### Scenario: New capabilities declare their governed files
- **WHEN** a spec delta adds a new capability without a governed-files entry
- **THEN** the plan is refused until the files are declared

#### Scenario: Steps added later are gated too
- **WHEN** plan_update add_steps names a governed file without a delta or declaration
- **THEN** the same refusal fires

### Requirement: Plan steps are numbered from 1 and plan ids are short and unique
The plan tools SHALL address a step by its 1-based number on every surface — tick, untick, resume and step text — SHALL derive that number as the step's index in the plan plus one, and MUST answer a number the plan does not have with the plan id and the number asked for. A new plan's id SHALL be eight hexadecimal characters and MUST not collide with an existing board row or an existing plan file.

**Why:** The tools first spoke 0-based indices while the plan document printed 1-based numbers, and a model reading "step 3" in the document ticked index 3 — one step too far, on a plan it was supposed to be executing. One numbering end to end removed the translation the model kept getting wrong. Ids were long UUIDs the model had to copy by hand; eight characters are enough to stay unique once the value is checked against both the board rows and the plan files, and that check is what makes shortening them safe.

**History:**
- 2026-12-03 · added · backfilled from plan bbd6b488

#### Scenario: A step is addressed from 1
- **WHEN** the lead ticks step 2 of a plan
- **THEN** the second step is the one marked done
- **AND** the progress line reads "step 2 done"

#### Scenario: A step the plan does not have
- **WHEN** a tool is asked for step 9 of a three-step plan
- **THEN** it refuses
- **AND** the refusal names the plan id and the number asked for

#### Scenario: A new plan gets a short unique id
- **WHEN** a plan is created
- **THEN** its id is eight hexadecimal characters
- **AND** no board row and no plan file already uses that id

### Requirement: Ticking a step writes the plan file
Marking a step done or reopened SHALL write the plan file the board reads — the step's checkbox and a dated `- <date> step <number> done: <outcome>` or `reopened: <note>` line under `## Progress` — and MUST NOT record it on the board alone. A tick of a step that is already done SHALL write nothing, unticking a step of a closed plan SHALL reopen the plan, and a step of an abandoned plan MUST be refused.

**Why:** The plan file is the document a worker reads at dispatch and at every re-read, and the board is a projection over it; recording progress on the board alone would leave the file showing undone work after the plan closed, which is exactly the state a resumed worker trusts. The progress lines are the only narrative a closed plan keeps about how its steps actually went, so every tick writes one and a repeated tick writes nothing rather than a duplicate.

**History:**
- 2026-12-03 · added · backfilled from the code and memory

#### Scenario: A tick writes through to the plan file
- **WHEN** a step is ticked with an outcome
- **THEN** that step's checkbox in the plan file is set
- **AND** a dated progress line names the step number and the outcome

#### Scenario: The same step ticked twice
- **WHEN** an already-done step is ticked again
- **THEN** nothing is written
- **AND** no second progress line appears

#### Scenario: Unticking a closed plan
- **WHEN** a step of a closed plan is reopened
- **THEN** the plan returns to open
- **AND** its recorded report path is cleared

#### Scenario: An abandoned plan
- **WHEN** a step of an abandoned plan is ticked
- **THEN** the call is refused

### Requirement: A plan too thin to resume from is refused
plan_create SHALL refuse a plan whose context or steps fall below the resumability bar, SHALL list every issue it found in one refusal, and MUST refuse a plan without a title, a goal or a context, or without at least one step.

**Why:** A worker's first action after a context loss is to re-read the plan, so a plan whose whole context is "fix crash" cannot be resumed by anyone, and the lead who wrote it is not there to explain it. The bar is checked at creation rather than at review because a thin plan is cheapest to fix while it is being written, and a refusal that lists every issue at once saves the caller a second round trip per missing part.

**History:**
- 2026-12-03 · added · backfilled from plan b58439f4

#### Scenario: A context too thin to resume from
- **WHEN** a plan's whole context is "fix crash"
- **THEN** plan_create refuses
- **AND** the refusal says the plan is too thin to resume from and lists what is missing

#### Scenario: Several issues are listed together
- **WHEN** a plan has a thin context and a step that names no file
- **THEN** the refusal lists both issues

#### Scenario: A refusal writes nothing
- **WHEN** plan_create refuses a plan
- **THEN** no plan file and no board row are written

### Requirement: Every step names the files it touches, and a bug fix names its regression test
plan_create SHALL refuse a step that names no file path unless the step is explicitly marked as needing no code, MUST refuse a `bug_fixing` plan without its bug symptom, and MUST refuse a `bug_fixing` plan whose context does not name the regression-test design that will prove the fix.

**Why:** A step that names no file cannot be dispatched to a worker in a worktree, and the gate catches the plan that reads as a to-do list rather than as work. Bug fixes were the recurring failure: the fix landed and the bug came back because nothing in the plan said which test would fail without it, so naming that test at creation makes the proof part of the plan instead of an afterthought at review. The no-code marker exists because research and verification steps legitimately touch no file, and the gate must not push them into inventing one.

**History:**
- 2026-12-03 · added · backfilled from plan b58439f4

#### Scenario: A step that names no file
- **WHEN** a step says "Do the thing" with no path and no no-code marker
- **THEN** plan_create refuses
- **AND** the refusal names the step and asks for the file it touches

#### Scenario: A step that needs no code
- **WHEN** the step reads "Investigate the importer (no-code research)"
- **THEN** the step check passes

#### Scenario: A bug fix without its proof
- **WHEN** a `bug_fixing` plan names the symptom but no regression-test design
- **THEN** plan_create refuses
- **AND** the refusal asks for the test that will fail without the fix

### Requirement: Requirements carry their reasoning and revision history
Each requirement in a capability spec SHALL be able to carry a Why block, a Decisions list and a History list between its normative text and its scenarios. When a plan closes, the system SHALL append one History line per change (date, operation, plan id and title, note, link to the archived change), SHALL keep the History of a modified requirement, SHALL move a removed requirement with its reason and History to a Removed Requirements section, and SHALL archive the replaced text of every modified, removed or renamed requirement.

**History:**
- 2026-12-03 · added · plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · [change](../../changes/archive/2026-12-03-af28001d-openspec-specs-carry-their-reasoning-and/)

#### Scenario: A modified requirement keeps its history
- **WHEN** a plan with a MODIFIED delta for a requirement that has History closes
- **THEN** the requirement shows the new text and its earlier History lines
- **AND** a new History line names the date, 'modified', the plan and a link to the archive folder
- **AND** the archive folder holds the old requirement block in previous.md

#### Scenario: A removed requirement stays visible
- **WHEN** a plan with a REMOVED delta closes
- **THEN** the requirement is listed under Removed Requirements with its reason, date, plan and History

#### Scenario: Old specs are unchanged
- **WHEN** a spec without Why, Decisions or History blocks is read and rendered without a delta
- **THEN** the rendered file is byte-identical to the input

### Requirement: Spec deltas state why
plan_create and plan_update SHALL refuse an ADDED or MODIFIED requirement whose why is missing or shorter than 40 characters, naming the capability and requirement. plan_update SHALL accept the same no-spec-impact declaration as plan_create for steps it adds.

**History:**
- 2026-12-03 · added · plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · [change](../../changes/archive/2026-12-03-af28001d-openspec-specs-carry-their-reasoning-and/)

#### Scenario: A delta without a reason is refused
- **WHEN** plan_create carries an added requirement without why
- **THEN** the plan is refused and the message names the requirement and asks for its reason

#### Scenario: Later steps can declare no impact
- **WHEN** plan_update adds a step touching a governed file and carries spec_impact none with a reason
- **THEN** the step is added

### Requirement: Governed files exist
Every governed_files entry in .coding/openspec/config.yaml SHALL name an existing file or a glob that matches at least one file, enforced by a repository test.

**History:**
- 2026-12-03 · added · plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · [change](../../changes/archive/2026-12-03-af28001d-openspec-specs-carry-their-reasoning-and/)

#### Scenario: A dead entry fails the build
- **WHEN** config.yaml lists a file that no longer exists
- **THEN** governed_files_exist_in_the_repo fails and names the capability and path

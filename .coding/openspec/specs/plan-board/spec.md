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

### Requirement: Closing a plan commits its spec merge
When a plan with spec deltas or spec edits closes, the system SHALL write the merged spec files and the archive folder and SHALL commit exactly those files in one commit titled 'spec: close plan <id> <title>' on the lead checkout's current branch. A failed commit SHALL block the close and name the error and the files; a retried close SHALL not re-apply the deltas and SHALL commit what is still uncommitted.

**Why:** Plan e18a1cf2 in FactoryGame closed, wrote specs/factories, specs/game-data and its archive folder, and left all of it uncommitted in the main checkout for a day. Leaving the commit to the lead's memory failed in practice; a close that cannot commit must say so instead of reporting success.

**Decisions:**
- The commit goes through a SpecCommitter seam over the Git trait so core tests use a recording fake.
- Only the files the close wrote are committed, never other dirty files in the checkout; other uncommitted spec files show up in the hygiene report and the plan_list warning.
- Superseded during plan 95b64c9b: "When a plan with spec deltas or spec edits closes, the system SHALL write the merged spec files and the archive folder and SHALL commit exactly those files in o…" — rejected because The scenario promised nothing under .coding/openspec stays uncommitted, which contradicts committing only the close's own files; unrelated dirty spec files are reported by the hygiene report instead.

**History:**
- 2026-12-04 · added · plan 95b64c9b "OpenSpec hygiene enforced by Mnemo: committed closes, ownership lint, spec History, revisions, drift pass, backfill" · close commits its spec files and archive folder (revised during plan) · [change](../../changes/archive/2026-12-04-95b64c9b-openspec-hygiene-enforced-by-mnemo-commit/)

#### Scenario: A close produces one spec commit
- **WHEN** a plan with a spec delta closes
- **THEN** exactly one commit 'spec: close plan <id> <title>' holds the changed spec.md files and the archive folder
- **AND** none of the files the close wrote is left uncommitted

#### Scenario: A failed commit blocks the close
- **WHEN** the commit fails
- **THEN** the plan stays open and the close reason names the git error and the written files

### Requirement: Every source file has one owning capability
config.yaml SHALL accept source_roots, ungoverned, strict_ownership and directory globs in governed_files. The system SHALL list source files under the source roots owned by no capability and not marked ungoverned, files owned by more than one capability, and capabilities whose spec owns no file. plan_create and plan_update SHALL warn about each unowned file a step names, and SHALL refuse such a step when strict_ownership is true.

**Why:** FactoryGame's monsters capability had no governed_files, so three plans that changed creatures/*, dens.rs and noise.rs were never asked for a monsters delta and the spec said 'not built yet' for a year of work. The spec-impact gate only protects files someone remembered to list; a lint over the source tree finds the ones nobody owns.

**Decisions:**
- No source_roots configured means the unowned lint is off, so existing projects are not flooded with warnings.
- Warn by default and refuse only in strict mode, because ownership maps are built up over time.

**History:**
- 2026-12-04 · added · plan 95b64c9b "OpenSpec hygiene enforced by Mnemo: committed closes, ownership lint, spec History, revisions, drift pass, backfill" · ownership lint with globs, warnings at plan_create and strict mode · [change](../../changes/archive/2026-12-04-95b64c9b-openspec-hygiene-enforced-by-mnemo-commit/)

#### Scenario: An unowned file is flagged at planning
- **WHEN** a step names a file under a source root that no capability owns
- **THEN** plan_create returns an ownership warning naming the file

#### Scenario: Strict mode refuses
- **WHEN** strict_ownership is true and a step names an unowned file
- **THEN** plan_create is refused and the message names the file and both remedies

#### Scenario: A directory glob owns a folder
- **WHEN** governed_files lists 'crates/fg_sim/src/world/creatures/**'
- **THEN** dens.rs under that folder counts as owned and touching it triggers the spec-impact gate

### Requirement: Specs keep a spec-level History and prose edits go through the plan
Each capability spec SHALL keep a '## History' section as its last section with one line per plan that touched the file (date, plan, plain-words summary, link to the archived change), whether the plan changed a requirement, the Purpose, a table or the open questions. Prose changes SHALL be carried by the plan as spec_edits naming capability, section, new text and a one-line change note, and SHALL be applied, archived and recorded at close; the Requirements, History and Removed Requirements sections SHALL not be editable this way.

**Why:** In FactoryGame the Purpose text and roster tables changed with no History entry, because History existed only per requirement and prose was edited by hand. Carrying prose edits on the plan gives them a change note, an archived old version and a History line like any requirement change.

**Decisions:**
- One spec-level line per plan, not per edit, keeps the History readable.
- An edit replaces a whole section body rather than patching lines, so the archived old body is exact.

**History:**
- 2026-12-04 · added · plan 95b64c9b "OpenSpec hygiene enforced by Mnemo: committed closes, ownership lint, spec History, revisions, drift pass, backfill" · spec-level History section and plan-carried prose edits · [change](../../changes/archive/2026-12-04-95b64c9b-openspec-hygiene-enforced-by-mnemo-commit/)

#### Scenario: A Purpose edit is recorded
- **WHEN** a plan with a spec_edit for the Purpose closes
- **THEN** the Purpose shows the new text
- **AND** the spec's History section gains a line naming the plan and the change note
- **AND** the archive folder keeps the old Purpose

#### Scenario: Editing Requirements as prose is refused
- **WHEN** a spec_edit names the Requirements section
- **THEN** the plan tool refuses it and names the capability and section

### Requirement: Requirements revised during a plan keep their rejected versions
A plan_update that adds or modifies a requirement the same plan already added or modified SHALL carry revised_because. At close the versions SHALL collapse into one change whose requirement keeps the last version, lists every earlier version and the reason it was rejected in its Decisions block, and gets one History line for the plan noting 'revised during plan'.

**Why:** The turret-aggro rule changed three times inside one FactoryGame plan: engineer-first, then most-damage-wins, then a damage-weighted chance with per-kind focus. Only the last version survived and the reasons for rejecting the first two were lost, which invites re-proposing them.

**Decisions:**
- The first operation wins, so a requirement added and then revised is still recorded as added.
- Reasons are required at plan_update time, when the lead still knows them, not at close.

**History:**
- 2026-12-04 · added · plan 95b64c9b "OpenSpec hygiene enforced by Mnemo: committed closes, ownership lint, spec History, revisions, drift pass, backfill" · revisions inside a plan keep superseded versions with reasons · [change](../../changes/archive/2026-12-04-95b64c9b-openspec-hygiene-enforced-by-mnemo-commit/)

#### Scenario: Two revisions are kept
- **WHEN** a requirement is written in plan_create and revised twice by plan_update with revised_because, and the plan closes
- **THEN** its Decisions block lists both earlier versions with their rejection reasons
- **AND** its History has one line for the plan ending '(revised during plan)'

#### Scenario: A revision without a reason is refused
- **WHEN** plan_update modifies a requirement this plan already changed without revised_because
- **THEN** the update is refused naming the requirement

### Requirement: A close-time drift pass gates the close
Before a plan with spec changes closes, the system SHALL check each touched spec's merged text for statements contradicted by the new requirements, requirements that contradict each other, open questions the plan answered and table rows that changed meaning, using a deterministic stale-status check plus a cheap model when one is configured. Each item SHALL become a finding that blocks the close until the lead marks it fixed, which SHALL be accepted only when the quoted text is gone from the merged spec, or waived with a reason.

**Why:** FactoryGame's monsters spec kept saying 'not built yet' through a year of merged monster work, and roster tables drifted from the requirements. Requirement deltas never touch that prose, so only a pass over the merged text at close catches it while the plan's author still has the context.

**Decisions:**
- A model failure never blocks a close; the deterministic check still runs.
- Model findings must quote text that exists in the merged spec, so invented findings are dropped.

**History:**
- 2026-12-04 · added · plan 95b64c9b "OpenSpec hygiene enforced by Mnemo: committed closes, ownership lint, spec History, revisions, drift pass, backfill" · close-time drift findings with fix or waive · [change](../../changes/archive/2026-12-04-95b64c9b-openspec-hygiene-enforced-by-mnemo-commit/)

#### Scenario: A stale sentence blocks the close
- **WHEN** a spec's Purpose says 'Monsters are not built yet.' and a plan adding a monsters requirement closes
- **THEN** the close is blocked by a drift finding quoting that sentence

#### Scenario: Fixing needs the text gone
- **WHEN** the lead marks that finding fixed while the sentence is still in the merged spec
- **THEN** the resolution is refused
- **AND** after a Purpose spec_edit removes it, marking it fixed is accepted and the plan closes

### Requirement: Already-merged plans can be backfilled
plan_backfill_spec SHALL apply spec deltas and edits for a closed plan to the current specs, mark its History lines 'backfilled <date>' with the plan's merge commits, write an archive folder marked as a backfill and commit it. The system SHALL report closed plans whose touched files belong to a capability whose spec has no History entry for them, counting only plans that closed on or after that capability's spec.md was first committed; when that time is unknown the plan SHALL still be reported.

**Why:** Plans that skipped their spec, like the three FactoryGame plans that changed monster behaviour, had no way to be recorded afterwards except hand edits without provenance. A backfill keeps the same History and archive trail, and the report shows where one is owed. A plan that closed before its capability had any spec owed nothing at the time, so listing it only buries the real debt.

**Decisions:**
- A backfill never reopens the plan.
- Plans closed with an explicit no-spec-impact declaration still appear in the report, marked as such, because the declaration may have been wrong.
- The cutoff comes from git (the spec.md's first commit), not a configured date, so each capability gets its own start and no setup is needed.
- An unknown first-commit time counts the plan rather than hiding it.
- Superseded during plan 95b64c9b: "plan_backfill_spec SHALL apply spec deltas and edits for a closed plan to the current specs, mark its History lines 'backfilled <date>' with the plan's merge co…" — rejected because Without a cutoff the report listed every plan closed before the capability had a spec (563 rows on Mnemo itself), so the hygiene line could never clear.

**History:**
- 2026-12-04 · added · plan 95b64c9b "OpenSpec hygiene enforced by Mnemo: committed closes, ownership lint, spec History, revisions, drift pass, backfill" · the backfill report counts only plans closed after the capability's spec was first committed (revised during plan) · [change](../../changes/archive/2026-12-04-95b64c9b-openspec-hygiene-enforced-by-mnemo-commit/)

#### Scenario: A backfill records an old plan
- **WHEN** plan_backfill_spec runs for a closed plan with one added requirement
- **THEN** the requirement's History line says 'backfilled <date>' and names the merge commits
- **AND** a 'spec: backfill plan' commit holds the spec and the archive folder

#### Scenario: The report lists owed backfills
- **WHEN** a closed plan touched a file owned by a capability whose spec never mentions the plan, and it closed after that spec was first committed
- **THEN** the hygiene report lists that plan and capability until it is backfilled

#### Scenario: Plans from before the spec existed are not owed
- **WHEN** a closed plan touched a file owned by a capability whose spec.md was first committed after the plan closed
- **THEN** the hygiene report does not list that plan for that capability

### Requirement: Spec changes and spec hygiene are shown in plain words
plan_show and the plan's close notice SHALL list each spec change in plain words: capability, requirement or section, added, modified, removed, renamed or edited, and its change note. plan_list SHALL warn about uncommitted files under .coding/openspec, and the spec_hygiene tool SHALL print the full hygiene report.

**Why:** The FactoryGame drift went unnoticed because nothing showed it: spec changes were only visible as raw deltas and uncommitted spec files only in git status. Plain-words lines in the places the lead already reads make the state impossible to miss.

**History:**
- 2026-12-04 · added · plan 95b64c9b "OpenSpec hygiene enforced by Mnemo: committed closes, ownership lint, spec History, revisions, drift pass, backfill" · plain-words spec changes and hygiene report · [change](../../changes/archive/2026-12-04-95b64c9b-openspec-hygiene-enforced-by-mnemo-commit/)

#### Scenario: plan_show lists changes
- **WHEN** a plan carries an added requirement and a Purpose edit
- **THEN** plan_show lists both in plain words with their change notes

#### Scenario: Uncommitted spec files are warned about
- **WHEN** a file under .coding/openspec is uncommitted
- **THEN** plan_list ends with a warning naming the count

### Requirement: A refused plan is held as a draft and resumed by draft_id
When plan_create refuses a plan it SHALL hold the submitted arguments as a draft, with the fields a from_file draft supplied filled in, and name the draft id in the refusal. A plan_create call carrying that draft_id MUST take the draft's fields for every field it does not send, and step_edits MUST replace single steps of the draft. A successful create SHALL delete its draft, and drafts older than seven days SHALL be discarded.

**Why:** Plans are written as full step specs (7-19 kB), so a refusal that forces the lead to resend the whole plan costs 15-40s of model output per retry; in FactoryGame half the creates hit a refusal and one took 150s. Rejected alternatives: weakening the gates (they catch real gaps), and a separate validate tool (the lead would still write the plan twice). The from_file fields are held filled in so that a retry by draft_id never depends on the Markdown file still being there or unchanged.

**Decisions:**
- Drafts are raw argument JSON under the git-ignored .coding/tmp/plan-drafts/, not board rows, so a refusal still writes no plan.
- A draft holds the expanded fields, not the from_file path, so the held plan is exactly what was checked.

**History:**
- 2026-12-06 · added · plan f189c640 "plan_create refusals stop costing a full plan rewrite: held drafts, one refusal for every gate, recall run on refusal" · Refused plans are held as drafts and resumed by draft_id. · [change](../../changes/archive/2026-12-06-f189c640-plan-create-refusals-stop-costing-a-full/)
- 2026-12-10 · modified · plan 0b24b59d "Plan tools: revise via added, plan prose from a Markdown file, agent launches always found" · a draft holds the fields a from_file draft supplied · [change](../../changes/archive/2026-12-10-0b24b59d-plan-tools-revise-via-added-plan-prose-fr/)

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

### Requirement: One refusal lists the issues of every plan_create gate
plan_create SHALL check the resumability, spec-delta, spec-edit, spec-impact and strict-ownership gates together and MUST report every failing gate's issues in one refusal, skipping only a gate whose input an earlier failure makes meaningless.

**Why:** The gates used to stop at the first failure, so a plan that was both thin and missing a spec delta was refused twice in a row, each refusal costing a full rewrite. Reporting all at once lets one corrected retry pass.

**History:**
- 2026-12-06 · added · plan f189c640 "plan_create refusals stop costing a full plan rewrite: held drafts, one refusal for every gate, recall run on refusal" · plan_create reports all failing gates in one refusal. · [change](../../changes/archive/2026-12-06-f189c640-plan-create-refusals-stop-costing-a-full/)

#### Scenario: Thin and missing a delta
- **WHEN** a plan has a step naming no file and another step touching a governed file without a spec delta
- **THEN** one refusal lists both issues

### Requirement: The lead can look up which capabilities govern files before planning
The board SHALL offer a read-only spec_owners tool that names, for each given path, every capability whose governed_files match it, using the same matching as the plan_create spec-impact gate, and the plan_create description MUST open with a pre-send checklist naming the step-path rule, spec_owners, and the external lead's memory_search.

**Why:** The spec-impact gate was the second most frequent plan_create refusal (~30 in FactoryGame) and the ownership map lives in per-project config the lead cannot see in a tool description; shared anchor files are governed by two capabilities, which even a lead that read config.yaml missed. A lookup before writing turns a refusal plus a full-plan resend into one cheap call. Rejected: listing the map in the description (project-specific and long).

**History:**
- 2026-12-06 · added · plan f189c640 "plan_create refusals stop costing a full plan rewrite: held drafts, one refusal for every gate, recall run on refusal" · Added the spec_owners lookup and the plan_create pre-send checklist. · [change](../../changes/archive/2026-12-06-f189c640-plan-create-refusals-stop-costing-a-full/)

#### Scenario: A shared anchor file
- **WHEN** spec_owners is called with a file governed by two capabilities
- **THEN** both capabilities are named

#### Scenario: Lookup and gate agree
- **WHEN** a plan's steps touch the files spec_owners was asked about
- **THEN** the spec-impact refusal names exactly the capabilities spec_owners named

### Requirement: The close-time drift pass is bounded and incremental
The drift pass SHALL check the touched specs concurrently, SHALL give each spec's model check at most 90 seconds before falling back to the deterministic check for that spec, and SHALL re-check on a later close attempt only the specs whose merged text or change lines differ from the last successful check. A spec whose model check failed or timed out SHALL be checked again on the next attempt.

**Why:** A sequential, unbounded pass made FactoryGame's 7-spec close take 8–10 minutes per attempt, and every retry after fixing one finding paid for all specs again. Rejected: dropping the model pass (it is what catches stale prose) and a plan-wide cache only (any plan_update invalidated it).

**Decisions:**
- Findings keep their ids in capability order although the checks run concurrently.
- The checker runs at the trivial tier's low reasoning effort.

**History:**
- 2026-12-06 · added · plan 2c211deb "Fast close-time drift pass: parallel per-spec calls, low effort, per-spec reuse, time limit" · [change](../../changes/archive/2026-12-06-2c211deb-fast-close-time-drift-pass-parallel-per-s/)

#### Scenario: A slow model check
- **WHEN** one spec's drift model call takes longer than 90 seconds
- **THEN** that spec's deterministic findings stand and the close continues

#### Scenario: A retry after a fix
- **WHEN** the lead fixes a finding in spec A and retries the close of a plan touching specs A and B
- **THEN** only spec A is checked again

### Requirement: Spec changes are previewed for contradictions when they are written
When plan_create or plan_update records spec deltas or spec edits, the system SHALL check the touched specs for statements the plan's spec changes contradict, with the same check the close-time drift pass runs, as an advisory that refuses nothing and records no finding. Where a lead notice channel is wired, the tool SHALL return without waiting for that check, and the check SHALL deliver its findings, and any spec whose check did not finish, as one lead notice; a check that found nothing SHALL send no notice, and a check superseded by a later one for the same plan SHALL deliver nothing. Without a notice channel the result SHALL list them, with a spec whose check does not finish within 30 seconds named as not checked. The close-time drift pass SHALL still gate the close.

**Why:** The synchronous preview made every spec-carrying plan_create and plan_update wait on the drift model: up to 30 seconds per spec, and on long specs it ran out of time and the close checked again anyway. The FactoryGame lead lost three such waits on one plan, and on Mnemo's own history the drift calls averaged 36 seconds, almost all of it model reasoning. The lead's time and tokens cost far more than the cheap model, so the advisory moves off the lead's path into a notice. Dropping the preview was rejected because it is the cheapest point to fix a contradiction; caching was rejected because each update changes the deltas it checks.

**Decisions:**
- A background preview has nobody waiting, so it gets the close's 90-second limit, not 30 seconds.
- Each preview run has its own notice key: the lead notice loop drops a key it has already delivered.
- Silence means nothing was found; a notice for a clean check would only add noise.

**History:**
- 2026-12-08 · added · plan 9d256baa "Lead feedback from FactoryGame: rerun on the lead check, failing tests up front, team_delete, quieter stale-base, early spec conflicts, self-ticking integration step, checks.toml docs" · plan_create/plan_update preview spec drift as an advisory · [change](../../changes/archive/2026-12-08-9d256baa-lead-feedback-from-factorygame-rerun-on-t/)
- 2026-12-10 · modified · plan dc48fb30 "Spec drift preview off the lead's path: background notice, spec parts, current text only, traced calls" · the preview runs in the background and arrives as a lead notice · [change](../../changes/archive/2026-12-10-dc48fb30-spec-drift-preview-off-the-lead-s-path-ba/)

#### Scenario: A contradiction arrives as a notice
- **WHEN** plan_update adds a spec edit that contradicts a sentence in the touched spec, with the lead notice channel wired
- **THEN** the result returns before the check finishes and says the check runs in the background
- **AND** a lead notice lists that sentence under 'Spec drift preview'
- **AND** no spec finding is recorded
- **AND** the close still blocks on it until it is fixed

#### Scenario: A newer preview supersedes an older one
- **WHEN** two plan_updates with spec changes follow each other while the first check is still running
- **THEN** only the second check delivers a notice

#### Scenario: Without a notice channel the result carries the preview
- **WHEN** plan_update adds a contradicting spec edit and no notice channel is wired
- **THEN** the result lists that sentence under 'Spec drift preview'

#### Scenario: No spec changes, no preview
- **WHEN** plan_update records only progress
- **THEN** no drift check runs

### Requirement: A passing lead check ticks the Integration check step
When a lead check passes at a tip that contains every merge commit Mnemo still records for an open plan, at least one, and every other step of that plan is done, Mnemo SHALL tick the plan's undone Integration check step with a Progress line naming the lead check and its tip, SHALL try to close the plan, and SHALL say so in the lead check's notice. A failing lead check, a tip missing one of the plan's merges, or another undone step SHALL leave the step open. When a merge ticks a step and leaves a plan's Integration check step as its only undone step, Mnemo SHALL start that lead check itself and say so in the merge notice; when a lead check is already running, Mnemo SHALL start one more after that check has finished and ticked what it covered, as long as an Integration check step is still open; when the lead check cannot start, the merge notice SHALL say why.

**Why:** Mnemo adds an Integration check step whenever steps run in parallel, and the lead then repeats a full check run that Mnemo already did on the combined tree; the FactoryGame lead and this project both hit this on 2026-12-08. A passing lead check on a tip containing every merge of the plan is exactly the combined-result evidence the step asks for. Ticking from a merge train was rejected because a train runs before its members are merged into the lead branch. Waiting for the lead to start that check still cost a call and a reminder, while the merge that leaves only the Integration check step is exactly when the check is due, so Mnemo starts it then; a check already running is followed by at most one more, so a plan it covered is never checked twice.

**History:**
- 2026-12-08 · added · plan 9d256baa "Lead feedback from FactoryGame: rerun on the lead check, failing tests up front, team_delete, quieter stale-base, early spec conflicts, self-ticking integration step, checks.toml docs" · a passing lead check that covers every merge ticks the Integration check step · [change](../../changes/archive/2026-12-08-9d256baa-lead-feedback-from-factorygame-rerun-on-t/)
- 2026-12-09 · modified · plan 31fa0f84 "FactoryGame follow-up: Mnemo starts the Integration lead check itself, and the stale-base line only appears when files overlap" · the merge that leaves only the Integration check step starts the lead check · [change](../../changes/archive/2026-12-09-31fa0f84-factorygame-follow-up-mnemo-starts-the-in/)

#### Scenario: The step ticks itself
- **WHEN** every step but the Integration check is done
- **WHEN** a lead check passes at a tip containing every merge of the plan
- **THEN** the Integration check step is done with a Progress line naming the lead check
- **AND** the plan closes and the notice says so

#### Scenario: A missing merge keeps it open
- **WHEN** a lead check passes at a tip that lacks one of the plan's merges
- **THEN** the Integration check step stays open

#### Scenario: The last merge starts the lead check
- **WHEN** a merge leaves a plan's Integration check step as its only undone step
- **THEN** the merge notice says Mnemo started the lead check
- **AND** the lead check's pass ticks the step and closes the plan

#### Scenario: A running lead check defers it
- **WHEN** a lead check is already running when that merge lands
- **THEN** the merge notice says another lead check follows
- **AND** Mnemo starts one more lead check after the running one has finished its own tick

### Requirement: A drift check reads current text, in parts
Each spec's model drift check SHALL send the model the spec without its History and Removed Requirements sections, its requirements' History lists and its 'Superseded during plan' lines, together with only the text the plan changed instead of the whole earlier spec; it SHALL split a spec longer than 12,000 characters at its section and requirement headings into parts that it checks at the same time, and every finding SHALL still quote the merged spec verbatim.

**Why:** The model read the whole spec twice, before and after, so a 40 KB spec cost about 80 KB of input per call; long specs ran out of time and each run found a different subset of the contradictions, which cost the lead extra rounds. The History lists and the 'Superseded during plan' lines record old versions on purpose, and 2 of the 20 waived drift findings quoted exactly those lines. Splitting at headings keeps every requirement whole for the model, and checking the parts at the same time keeps the wall time near one part's.

**Decisions:**
- Parts never split a requirement block; a block larger than the limit is a part of its own.
- A failed part fails the spec's check, so the spec is checked again rather than half-checked.

**History:**
- 2026-12-10 · added · plan dc48fb30 "Spec drift preview off the lead's path: background notice, spec parts, current text only, traced calls" · drift checks read current text only and check long specs in parallel parts · [change](../../changes/archive/2026-12-10-dc48fb30-spec-drift-preview-off-the-lead-s-path-ba/)

#### Scenario: A long spec is checked in parts
- **WHEN** a plan changes a spec whose current text is longer than 12,000 characters
- **THEN** the drift check sends several model calls at the same time, each with one part of the spec
- **AND** every requirement is in exactly one part

#### Scenario: Recorded old versions are never flagged
- **WHEN** a spec holds a 'Superseded during plan' Decisions line and requirement History lists
- **THEN** no drift prompt contains them

### Requirement: Plan prose can come from a Markdown draft file
plan_create and plan_update SHALL accept from_file, a project-relative path to a Markdown file under .coding/tmp/plan-drafts, whose fixed sections (title line, Goal, Context, Steps, Interfaces, Acceptance scenarios) supply the plan's prose fields; fields given explicitly in the call SHALL win over the file, the file SHALL be used verbatim and never changed, and a path outside that folder or not ending in .md SHALL be refused. Every gate SHALL apply to the resulting plan exactly as to one sent inline.

**Why:** Step specs carry quotes, backticks and code, and a plan_create of about 20 KB sent as one JSON tool call broke twice in the client before Mnemo saw it. A file written with a file tool needs no JSON escaping, and editing one step becomes a small file edit instead of re-sending the whole plan. Splitting a plan into many small calls was rejected: the thin-plan and spec-impact gates are right to see the whole plan at once.

**Decisions:**
- Structured fields (spec deltas, spec edits, spec impact) stay JSON; only prose moves to the file.
- A refused create holds the expanded fields as its draft, so a draft_id retry needs no file.

**History:**
- 2026-12-10 · added · plan 0b24b59d "Plan tools: revise via added, plan prose from a Markdown file, agent launches always found" · plan prose can be read from a Markdown draft file · [change](../../changes/archive/2026-12-10-0b24b59d-plan-tools-revise-via-added-plan-prose-fr/)

#### Scenario: A plan is created from a file
- **WHEN** plan_create names a Markdown draft under .coding/tmp/plan-drafts with title, goal, context and steps
- **THEN** the plan is created with those fields verbatim
- **AND** a step holding quotes, backticks and a fenced code block is unchanged

#### Scenario: A path outside the drafts folder is refused
- **WHEN** from_file points outside .coding/tmp/plan-drafts or at a non-.md file
- **THEN** the call is refused with a message naming the path

### Requirement: A plan closes only after a passing lead check holds all its merges
An implementation or bug_fixing plan that merged at least one worker change SHALL close only when a passing lead check is recorded on the plan whose merges are exactly the plan's current landed merges. The lead check SHALL be recorded by Mnemo, never by the lead. A research plan, a plan whose landed merges all changed Markdown files only, and a project whose .coding/checks.toml configures no lead-check command SHALL be exempt. A close without the record SHALL be refused with a reason that names the missing lead check, the number of merges it must hold and team_run_checks with no worker_id; a recorded pass that lacks a merge landed or reverted since SHALL be refused the same way, naming the tip it was recorded at.

**Why:** The lead check is the only run of the lead-scope commands (in this repo the slow e2e suites and the kernel example build) on the integrated tree, yet it was required only through the Integration check step that plans with parallel steps get, so a plan whose steps ran one after another closed without it and a broken e2e suite surfaced only on the next pull request. Appending an Integration check step to every plan was rejected: the lead can tick a step by hand, and that step's only-undone-step rule fights with a lead's own final steps. A gate on a pass Mnemo records cannot be ticked around.

**Decisions:**
- The pass is stored on the plan's board row with its tip and the merges it held; the gate compares those merges with the plan's current ones as a set, so a later merge or a revert needs a new lead check.
- Docs-only means every landed merge's diff against its first parent touches Markdown files only, the test the documentation-only check skip already uses; a plan that merged nothing is exempt because there is no integrated worker change to check.
- The gate runs after the team review and the bug_fixing gate and before the knowledge nudge and the drift pass, and its reason is listed together with the closing-verification reason, so one refusal names everything missing.

**History:**
- 2026-12-29 · added · plan 46d0c91a "A plan closes only after a passing lead check and the lead's recorded closing verification" · every implementation and bug_fixing plan that merged code needs a passing lead check before it closes · [change](../../changes/archive/2026-12-29-46d0c91a-a-plan-closes-only-after-a-passing-lead-c/)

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

### Requirement: plan_show answers short and names the parts it left out
plan_show SHALL answer with the plan's goal, every step as its header line with its state, decisions, interfaces, acceptance scenarios, the spec changes in plain words, the drift findings and the last five progress entries, and its last line SHALL name the sections it left out. It SHALL print a section named in `include` whole, the step named in `step` in full, and the whole plan for `full`. It MUST refuse an unknown section name or step number with the names or the number of steps the plan has.

**Why:** 292 plan_show answers in eight days held 7.07 million characters, median 22,388; 28 percent was the raw spec changes that the same answer sums up in plain words, and 16 percent the context the lead had written itself. It fills the lead's context and forces compactions. Rejected: paging, because a page number says nothing about its content, and shortening without naming what is missing, because the lead would take the short answer for the whole plan.

**Decisions:**
- Same form as team_status: a short answer, and `include` for the named parts.
- `include` and `step` extend the short answer, so one call gives a reviewer the step in full beside the decisions and interfaces.
- A left-out section of at most 300 characters is printed, because naming it would cost a second call for nothing.

**History:**
- 2027-01-01 · added · plan 7a5a3c09 "Shorter plan answers and lead guide, tool titles, and a privacy page" · plan_show answers short, names the parts it left out, and returns them on include, step or full. · [change](../../changes/archive/2027-01-01-7a5a3c09-shorter-plan-answers-and-lead-guide-tool/)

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

## History

- 2026-12-04 · plan 95b64c9b "OpenSpec hygiene enforced by Mnemo: committed closes, ownership lint, spec History, revisions, drift pass, backfill" · added "Closing a plan commits its spec merge" — close commits its spec files and archive folder (revised during plan); added "Every source file has one owning capability" — ownership lint with globs, warnings at plan_create and strict mode; added "Specs keep a spec-level History and prose edits go through the plan" — spec-level History section and plan-carried prose edits; added "Requirements revised during a plan keep their rejected versions" — revisions inside a plan keep superseded versions with reasons; added "A close-time drift pass gates the close" — close-time drift findings with fix or waive; added "Already-merged plans can be backfilled" — the backfill report counts only plans closed after the capability's spec was first committed (revised during plan); added "Spec changes and spec hygiene are shown in plain words" — plain-words spec changes and hygiene report · [change](../../changes/archive/2026-12-04-95b64c9b-openspec-hygiene-enforced-by-mnemo-commit/)
- 2026-12-06 · plan f189c640 "plan_create refusals stop costing a full plan rewrite: held drafts, one refusal for every gate, recall run on refusal" · added "A refused plan is held as a draft and resumed by draft_id" — Refused plans are held as drafts and resumed by draft_id.; added "One refusal lists the issues of every plan_create gate" — plan_create reports all failing gates in one refusal.; added "The lead can look up which capabilities govern files before planning" — Added the spec_owners lookup and the plan_create pre-send checklist. · [change](../../changes/archive/2026-12-06-f189c640-plan-create-refusals-stop-costing-a-full/)
- 2026-12-06 · plan 2c211deb "Fast close-time drift pass: parallel per-spec calls, low effort, per-spec reuse, time limit" · added "The close-time drift pass is bounded and incremental" · [change](../../changes/archive/2026-12-06-2c211deb-fast-close-time-drift-pass-parallel-per-s/)
- 2026-12-08 · plan 9d256baa "Lead feedback from FactoryGame: rerun on the lead check, failing tests up front, team_delete, quieter stale-base, early spec conflicts, self-ticking integration step, checks.toml docs" · added "Spec changes are previewed for contradictions when they are written" — plan_create/plan_update preview spec drift as an advisory; added "A passing lead check ticks the Integration check step" — a passing lead check that covers every merge ticks the Integration check step · [change](../../changes/archive/2026-12-08-9d256baa-lead-feedback-from-factorygame-rerun-on-t/)
- 2026-12-09 · plan 31fa0f84 "FactoryGame follow-up: Mnemo starts the Integration lead check itself, and the stale-base line only appears when files overlap" · modified "A passing lead check ticks the Integration check step" — the merge that leaves only the Integration check step starts the lead check · [change](../../changes/archive/2026-12-09-31fa0f84-factorygame-follow-up-mnemo-starts-the-in/)
- 2026-12-10 · plan dc48fb30 "Spec drift preview off the lead's path: background notice, spec parts, current text only, traced calls" · added "A drift check reads current text, in parts" — drift checks read current text only and check long specs in parallel parts; modified "Spec changes are previewed for contradictions when they are written" — the preview runs in the background and arrives as a lead notice · [change](../../changes/archive/2026-12-10-dc48fb30-spec-drift-preview-off-the-lead-s-path-ba/)
- 2026-12-10 · plan 0b24b59d "Plan tools: revise via added, plan prose from a Markdown file, agent launches always found" · added "Plan prose can come from a Markdown draft file" — plan prose can be read from a Markdown draft file; modified "A refused plan is held as a draft and resumed by draft_id" — a draft holds the fields a from_file draft supplied · [change](../../changes/archive/2026-12-10-0b24b59d-plan-tools-revise-via-added-plan-prose-fr/)
- 2026-12-29 · plan 46d0c91a "A plan closes only after a passing lead check and the lead's recorded closing verification" · added "A plan closes only after a passing lead check holds all its merges" — every implementation and bug_fixing plan that merged code needs a passing lead check before it closes · [change](../../changes/archive/2026-12-29-46d0c91a-a-plan-closes-only-after-a-passing-lead-c/)
- 2027-01-01 · plan 7a5a3c09 "Shorter plan answers and lead guide, tool titles, and a privacy page" · added "plan_show answers short and names the parts it left out" — plan_show answers short, names the parts it left out, and returns them on include, step or full. · [change](../../changes/archive/2027-01-01-7a5a3c09-shorter-plan-answers-and-lead-guide-tool/)

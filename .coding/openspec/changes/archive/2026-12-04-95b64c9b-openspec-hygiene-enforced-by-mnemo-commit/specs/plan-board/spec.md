## ADDED Requirements

### Requirement: Closing a plan commits its spec merge
When a plan with spec deltas or spec edits closes, the system SHALL write the merged spec files and the archive folder and SHALL commit exactly those files in one commit titled 'spec: close plan <id> <title>' on the lead checkout's current branch. A failed commit SHALL block the close and name the error and the files; a retried close SHALL not re-apply the deltas and SHALL commit what is still uncommitted.

**Why:** Plan e18a1cf2 in FactoryGame closed, wrote specs/factories, specs/game-data and its archive folder, and left all of it uncommitted in the main checkout for a day. Leaving the commit to the lead's memory failed in practice; a close that cannot commit must say so instead of reporting success.

**Decisions:**
- The commit goes through a SpecCommitter seam over the Git trait so core tests use a recording fake.
- Only the files the close wrote are committed, never other dirty files in the checkout; other uncommitted spec files show up in the hygiene report and the plan_list warning.
- Superseded during plan 95b64c9b: "When a plan with spec deltas or spec edits closes, the system SHALL write the merged spec files and the archive folder and SHALL commit exactly those files in o…" — rejected because The scenario promised nothing under .coding/openspec stays uncommitted, which contradicts committing only the close's own files; unrelated dirty spec files are reported by the hygiene report instead.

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

#### Scenario: plan_show lists changes
- **WHEN** a plan carries an added requirement and a Purpose edit
- **THEN** plan_show lists both in plain words with their change notes

#### Scenario: Uncommitted spec files are warned about
- **WHEN** a file under .coding/openspec is uncommitted
- **THEN** plan_list ends with a warning naming the count


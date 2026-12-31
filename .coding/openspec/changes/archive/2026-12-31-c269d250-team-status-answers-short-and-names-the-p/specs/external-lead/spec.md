## MODIFIED Requirements

### Requirement: Lead tool replies are short by default
The claude_agent block SHALL hand the agent its full prompt as a file under .coding/tmp/agent-prompts/ with a prompt of at most 1,200 characters pointing to it. team_status SHALL answer with a short entry per worker, SHALL name in `more` the parts it left out of that answer, and SHALL return each part named in `include` as the whole record holds it; `detail` SHALL return the whole record without the opening prompt and brief unless `include` names them. The other team tools SHALL answer with the same short worker entry. Every stale-base line, and team_status's hint where one is given, SHALL name the team_integrate call that brings the worker up to date.

**Why:** Dispatch and audit replies carried the whole agent prompt (median 7 kB and 30 kB, 4 MB in total in FactoryGame), and team_status repeated finished work in every answer: 7.35 million characters in eight days over twelve lead sessions. Both filled the lead's context and forced compactions. Named parts keep everything reachable with one more call, and `more` tells the lead that a part exists. Rejected: dropping the prompt (the agent needs it), paging (a page number says nothing about its content), and only shortening without naming what is missing (the lead would take the short answer for the whole). The lead never used team_integrate because the stale-base line did not name it; hints at the moment of decision work, long documents do not. The hint rides only where a stale-base line is due (overlapping files or a Git error), so a bare stale_base count in team_status carries none.

**Decisions:**
- The parts extend the existing `include` parameter; there is no new tool.
- Empty findings and checks lists stay in an open worker's entry, because an empty list is information; null fields do not.
- A merged worker's entry holds its identity, plan step, merge commit and any error; the rest is on request.

#### Scenario: Audit dispatch
- **WHEN** the lead calls team_audit_dispatch
- **THEN** the reply is under 4 kB
- **AND** the agent prompt names the prompt file

#### Scenario: Stale worker
- **WHEN** team_merge reports a stale-base line for a worker
- **THEN** the line names team_integrate with that worker id and the lead branch

#### Scenario: Parts on request
- **WHEN** team_status answers without detail and `more` names the part checks
- **WHEN** the lead calls team_status again with include checks
- **THEN** the answer carries the worker's checks with their output, as detail returns them
- **AND** `more` no longer names checks

#### Scenario: Merged worker
- **WHEN** team_status lists a merged worker
- **THEN** its entry holds its id, kind, status, model, plan step and merge commit
- **AND** an error that says its cleanup did not finish still shows

### Requirement: The lead sees stale bases and uncommitted lead files
team_status SHALL report, for an unmerged implementation worker whose branch lacks lead-branch commits that change files outside Mnemo's own bookkeeping (.coding/plans, reviews, knowledge, openspec, laya and the backlog), how many lead-branch commits its branch lacks and which of those changed files the worker's branch also changes: the first five names and the count of the rest, and all of them on request. team_check and team_merge SHALL repeat that report without refusing, but only when one of those files is also changed by the worker's branch or Git could not compare the branches; team_status SHALL name the team_integrate call only in those cases. Lead commits that change only that bookkeeping SHALL NOT be reported, and a Git error SHALL fall back to the plain commit count rather than hide the report. A dispatch SHALL warn when the lead checkout has uncommitted files under .coding/ outside the plans, reviews, knowledge and laya folders.

**Why:** Every merge reported 'stale base: N commits' even when the missing commits were Mnemo's own bookkeeping commits or touched files the worker never changes, so the warning became noise the FactoryGame lead learned to ignore. The warning matters when the lead changed a file the worker also changes after the worker branched, so the worker's checks ran without that change; when Git cannot compare the branches the plain count is shown rather than hidden. A softer line for lead changes to other files was kept at first, but it appeared on nearly every check and merge, and the lead check after the merge, which Mnemo now starts itself for a plan's Integration check, covers that combination. The count stays in team_status as status data. The names are cut to five because the lead decides on whether files overlap, and lists of up to 216 names filled its context.

**Decisions:**
- team_status shows five overlapping names and a count; `include` stale_overlap returns all of them.

#### Scenario: Stale worker
- **WHEN** a worker has commits
- **WHEN** the lead branch has two commits changing source files the worker lacks
- **THEN** team_status shows stale_base 2
- **AND** team_merge still merges

#### Scenario: Only bookkeeping moved
- **WHEN** the lead branch's missing commits change only .coding/plans and .coding/reviews
- **THEN** team_status shows no stale_base

#### Scenario: Overlap is named
- **WHEN** a missing lead commit changes src/a.rs
- **WHEN** the worker's branch also changes src/a.rs
- **THEN** the stale-base line names src/a.rs

#### Scenario: Many overlapping files
- **WHEN** missing lead commits and the worker's branch both change eight files
- **THEN** team_status names five of them and says three more
- **AND** team_status with include stale_overlap names all eight

#### Scenario: No overlap, no line
- **WHEN** the missing lead commits change only src/b.rs
- **WHEN** the worker's branch does not change src/b.rs
- **THEN** team_check and team_merge add no stale-base line
- **AND** team_status shows the stale_base count without a hint

#### Scenario: Uncommitted lead notes
- **WHEN** the lead checkout has an untracked .coding/notes.md
- **WHEN** the lead dispatches
- **THEN** the dispatch result warns and names .coding/notes.md


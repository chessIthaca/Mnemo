# external-lead: text before plan c269d250

### Requirement: Lead tool replies are short by default
The claude_agent block SHALL hand the agent its full prompt as a file under .coding/tmp/agent-prompts/ with a prompt of at most 1,200 characters pointing to it; team_status detail SHALL omit the opening prompt and brief unless asked with include; and every stale-base line, and team_status's hint where one is given, SHALL name the team_integrate call that brings the worker up to date.

**Why:** Dispatch and audit replies carried the whole agent prompt (median 7 kB and 30 kB, 4 MB in total in FactoryGame), filling the lead's context and forcing compactions; and the lead never used team_integrate because the stale-base line did not name it, though the skill did. Hints at the moment of decision work, long documents do not. Rejected: dropping the prompt (the agent needs it). The hint now rides only where a stale-base line is due (overlapping files or a Git error), so a bare stale_base count in team_status carries none.

**History:**
- 2026-12-06 · added · plan 55ffe93e "Lead round trips: follow waiter, queued merges, self-registering agents, auto bookkeeping, team_integrate at the moment of need, short replies" · Short replies: prompt files, include on team_status, team_integrate named at stale base. · [change](../../changes/archive/2026-12-06-55ffe93e-lead-round-trips-follow-waiter-queued-mer/)
- 2026-12-09 · modified · plan 31fa0f84 "FactoryGame follow-up: Mnemo starts the Integration lead check itself, and the stale-base line only appears when files overlap" · the team_integrate hint rides only where a stale-base line is due · [change](../../changes/archive/2026-12-09-31fa0f84-factorygame-follow-up-mnemo-starts-the-in/)

#### Scenario: Audit dispatch
- **WHEN** the lead calls team_audit_dispatch
- **THEN** the reply is under 4 kB
- **AND** the agent prompt names the prompt file

#### Scenario: Stale worker
- **WHEN** team_merge reports a stale-base line for a worker
- **THEN** the line names team_integrate with that worker id and the lead branch

### Requirement: The lead sees stale bases and uncommitted lead files
team_status SHALL report, for an unmerged implementation worker whose branch lacks lead-branch commits that change files outside Mnemo's own bookkeeping (.coding/plans, reviews, knowledge, openspec, laya and the backlog), how many lead-branch commits its branch lacks and which of those changed files the worker's branch also changes. team_check and team_merge SHALL repeat that report without refusing, but only when one of those files is also changed by the worker's branch or Git could not compare the branches; team_status SHALL name the team_integrate call only in those cases. Lead commits that change only that bookkeeping SHALL NOT be reported, and a Git error SHALL fall back to the plain commit count rather than hide the report. A dispatch SHALL warn when the lead checkout has uncommitted files under .coding/ outside the plans, reviews, knowledge and laya folders.

**Why:** Every merge reported 'stale base: N commits' even when the missing commits were Mnemo's own bookkeeping commits or touched files the worker never changes, so the warning became noise the FactoryGame lead learned to ignore. The warning matters when the lead changed a file the worker also changes after the worker branched, so the worker's checks ran without that change; when Git cannot compare the branches the plain count is shown rather than hidden. A softer line for lead changes to other files was kept at first, but it appeared on nearly every check and merge, and the lead check after the merge, which Mnemo now starts itself for a plan's Integration check, covers that combination. The count stays in team_status as status data.

**Decisions:**
- Superseded during plan 31fa0f84: "team_status SHALL report, for an unmerged implementation worker whose branch lacks lead-branch commits that change files outside Mnemo's own bookkeeping (.codin…" — rejected because The why sentence was ambiguous: it read as if a worker untouched by lead changes still got the warning.
- Superseded during plan 31fa0f84: "team_status SHALL report, for an unmerged implementation worker whose branch lacks lead-branch commits that change files outside Mnemo's own bookkeeping (.codin…" — rejected because The why claimed a single case, but a Git error also shows the plain count.

**History:**
- 2026-11-22 · added · plan e5d93df3 "Workers start fresh and review rounds run faster" · team_status SHALL report, for an unmerged implementation worker, how many lead-branch commits its branch lacks, and… · [change](../../changes/archive/2026-11-22-e5d93df3-workers-start-fresh-and-review-rounds-run/)
- 2026-12-08 · modified · plan 9d256baa "Lead feedback from FactoryGame: rerun on the lead check, failing tests up front, team_delete, quieter stale-base, early spec conflicts, self-ticking integration step, checks.toml docs" · the stale-base report ignores bookkeeping-only commits and names overlapping files · [change](../../changes/archive/2026-12-08-9d256baa-lead-feedback-from-factorygame-rerun-on-t/)
- 2026-12-09 · modified · plan 31fa0f84 "FactoryGame follow-up: Mnemo starts the Integration lead check itself, and the stale-base line only appears when files overlap" · the stale-base line and hint appear only when files overlap or Git could not compare (revised during plan) · [change](../../changes/archive/2026-12-09-31fa0f84-factorygame-follow-up-mnemo-starts-the-in/)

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

#### Scenario: No overlap, no line
- **WHEN** the missing lead commits change only src/b.rs
- **WHEN** the worker's branch does not change src/b.rs
- **THEN** team_check and team_merge add no stale-base line
- **AND** team_status shows the stale_base count without a hint

#### Scenario: Uncommitted lead notes
- **WHEN** the lead checkout has an untracked .coding/notes.md
- **WHEN** the lead dispatches
- **THEN** the dispatch result warns and names .coding/notes.md

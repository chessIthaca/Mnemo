# Review findings

## Purpose
How a review is written down and how its findings are tracked: the review record bound to the tip it reviewed with its structured evidence, the finding that is closed as fixed or `wontfix` with a written reason, the read-only reviewer and its single report tool, the failed-reviewer protocol, the append-only findings ledger, the independent audit and its tip, and the Findings and Evidence panels. A finding is closed with a reason, not with silence. `merge-gate` owns what the merge gate demands of a review at the merge-time tip; `external-lead` owns how a worker is dispatched into a review and how an external lead attaches; `dispatch-routing` owns the routing decision a review's outcome feeds.

## Requirements

### Requirement: A review is written against the tip it reviewed
Every review SHALL record the worker tip it reviewed, and a review whose tip is not the worker's current tip SHALL NOT satisfy any later gate: it is stale, and the tip has to be reviewed again. A review SHALL carry the structured evidence object — an unanchored diff pass plus substantive `intent`, `execution`, `integration`, `test_quality` and `residual_risk` — and a review of high-risk work SHALL additionally carry the independent audit's linkage and the lead's written adjudication. A light-lane change (a test or documentation-only diff, or at most 60 changed lines, never high-risk work) SHALL be accepted on the unanchored pass and the intent alone, and a refusal SHALL name why the change is not light and which fields are missing.

**Why:** "A summary plus passing checks" was the review the lead could always write, and it said nothing a later reader could check: not what was inspected, not what the change integrates with, not what remains unproven. The evidence object makes a review a claim about a specific commit, which is why the tip is part of the record — a fix commit moves the tip and turns every earlier conclusion into a statement about code that is no longer there. The light lane exists because the full five assessments on a one-line documentation change is ceremony that teaches the lead to fill the fields in, not to think about them.

**Decisions:**
- The tip in the review record is the merge-time tip or the review is stale; a legacy review without evidence is refused rather than upgraded in place.
- Lightness is re-decided at merge time for the exact tip, so a change that grew past the light lane after its review needs the full evidence.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `validate_review_evidence`/`review_lane` in `src-tauri/src/mnemo2/phase3.rs:97-200` and the review record in `src-tauri/src/mnemo2/team/review.rs`; the Review evidence policy in `agent.md` and `docs/REVIEW-POLICY.md`

#### Scenario: A fix commit after the review
- **WHEN** a worker receives a fix commit after its review
- **THEN** the review is stale and the merge gate refuses it
- **AND** the new tip has to be reviewed

#### Scenario: A review without evidence
- **WHEN** a review carries a summary but no evidence object
- **THEN** it does not satisfy the gate
- **AND** the refusal names the evidence fields it needs

#### Scenario: A light-lane change
- **WHEN** the change is documentation only and not high-risk
- **THEN** the unanchored pass and the intent are enough
- **AND** the merge-time lane decision must still agree it is light

### Requirement: Every finding is closed as fixed or wontfix with a written reason
A review finding SHALL have a stable id and a severity, and it SHALL be closed either as fixed, with evidence that the fix is in the tip, or as `wontfix`, with a written justification. A finding SHALL NOT be closed by silence, by re-recording the review without it, or by a status change on the worker: while a finding is open, the merge gate refuses the worker.

**Why:** A finding is the review's product, so how it ends is what makes the review usable. The failure that motivated the rule is the quiet one: a re-review that returns fewer findings than the last, or a worker marked done with the list of what was wrong still sitting there. Making the close explicit — fixed with evidence, or wontfix with a reason — turns the finding into a small decision the lead can be held to, and keeps `wontfix` from being a synonym for "ignored".

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `validate_findings` in `src-tauri/src/mnemo2/phase3.rs:773-830`, `resolve_finding` in `team/review.rs`, and the finding close in `src-tauri/src/mnemo2/ipc.rs:1299`; the Findings section of `docs/REVIEW-POLICY.md`

#### Scenario: A finding is fixed
- **WHEN** the lead closes a finding as fixed
- **THEN** the close records the evidence that the fix is in the tip

#### Scenario: A finding is rejected
- **WHEN** the lead closes a finding as `wontfix`
- **THEN** the close requires a written justification
- **AND** an empty justification is refused

#### Scenario: A review is re-recorded
- **WHEN** a review is recorded again without an open finding's close
- **THEN** the finding is still open
- **AND** the merge gate still refuses the worker

### Requirement: The reviewer is read-only and writes through one tool
A spawned reviewer SHALL have the strict read-only tool surface: reads, `git_diff`/`git_log`/`git_show`, `web_fetch`, the graph and memory reads, `current_plan` and its report tool — and no `file_write`, `file_edit`, `shell` or `git` mutation. Its only output channel SHALL be `write_review_report`, which writes under `.coding/reviews/` only, refusing any path that leaves that directory, and the main agent SHALL NOT be able to call it. Every report SHALL be prefixed with the date it was written and SHALL begin with its verdict line.

**Why:** A reviewer that could edit the code it reviews is a second implementer with no brief, and one that could write anywhere could edit the plan or the tests it is judging. The allow-list is the construction that makes the review a read: the only thing it can produce is a report in the bookkeeping directory, and the main agent cannot fabricate that report through a file write either, because the directory is protected. The date prefix exists because reviewers were observed naming reports with stale dates, and a report that is filed under the wrong day is worse than one with no date.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · SPEC 28f35713 (the strict reviewer surface) and `src/tool/agent/write_review_report.rs:1-190` (the reviews-dir sandbox, the date prefix, the verdict-line rule)

#### Scenario: A reviewer tries to edit code
- **WHEN** a reviewer calls a write tool
- **THEN** the call is denied
- **AND** the reviewer can still write its report

#### Scenario: A report path outside the reviews directory
- **WHEN** a reviewer names a path outside `.coding/reviews/`
- **THEN** the write is refused

#### Scenario: The main agent writes a report
- **WHEN** the main agent calls `write_review_report`
- **THEN** the call is denied by the schema and the dispatch

### Requirement: A long report is appended in chunks and keeps its verdict first
`write_review_report` SHALL accept `mode: "append"` to add a chunk to an existing report, creating it when absent, so a long review is written as a first chunk with the verdict line and summary followed by finding sections. The first non-blank line of a newly created report SHALL be its verdict line, and a report SHALL end with the revision the round reviewed when git can name it.

**Why:** Reviewers ran out of output budget mid-report and finished with a truncated file, which read as a complete review with no findings. The chunked protocol makes the long report a sequence of smaller writes, and the verdict-first rule is what lets the closing step tell a report from an empty file without reading the whole body. The provenance line is the other half: a later round can see what revision the last one actually read, instead of assuming the branch did not move.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · SPEC 5b46674d (chunked report writes) and backlog 85313a7e (`Reviewed-state: <sha>`) in `src/tool/agent/write_review_report.rs`

#### Scenario: A report is written in two calls
- **WHEN** a reviewer writes a report and then appends a finding section
- **THEN** the second call adds to the end of the same report
- **AND** nothing already written is lost

#### Scenario: A new report
- **WHEN** a reviewer creates a report
- **THEN** its first non-blank line is the verdict
- **AND** it ends with the reviewed revision when git can name it

### Requirement: A reviewer that fails without a report is surfaced, never respawned blind
When a spawned reviewer ends without a report, the host SHALL surface that as a failure distinct from a review with no findings, and the lead SHALL ask the user how to proceed — retry on another model, abandon the review, or review it itself — rather than respawning the same reviewer. A respawn SHALL be refused while that failure is pending.

**Why:** The harness used to send the same closing notice whether the reviewer wrote a report or died before writing one, so a failed review passed for a review that found nothing — the single most expensive silent failure in this path, because the lead then merges on "no findings" that were never looked for. The refusal to respawn blindly follows from the same evidence: the same reviewer on the same model fails the same way, so the decision belongs to the user. Asking is cheap; a fabricated clean review is not.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · BUG 858f73f7 (reviewer report failures were silent, backlog 5b46674d), DECISION cc314296 (the failed-reviewer protocol asks, never blind-respawns) and HOW da85f0e1

#### Scenario: A reviewer dies before reporting
- **WHEN** a reviewer finishes without writing a report
- **THEN** the lead is told the review failed and produced no report
- **AND** the notice does not read like a review with no findings

#### Scenario: The lead respawns
- **WHEN** the lead tries to spawn the reviewer again while the failure is pending
- **THEN** the host refuses the respawn
- **AND** the lead asks the user how to proceed

### Requirement: The findings ledger records one row per new or changed finding
The workspace SHALL keep an append-only ledger at `.coding/reviews/findings.jsonl` with one row per finding carrying the time, worker, plan and step, the finding id, severity, title, file, and — when the lead names them — the kind of mistake (`category`), where it could be stopped (`enforce`), the model and the tier. A row SHALL be appended when the finding id is first recorded for a worker, or when its `category` or `enforce` changed, and re-recording the same review SHALL append nothing. A malformed line SHALL be skipped on read rather than failing the ledger.

**Why:** A finding is a fact about what went wrong and where a rule could have stopped it, and that is exactly the raw material for turning a recurring mistake into a proposal or a check. It is a ledger and not a query over the reviews for two reasons: the review files are prose a later edit can change, and the ledger has to survive the worker records being deleted. The append-only shape plus the "only when new or changed" rule is what makes a repeated re-review harmless instead of a flood of duplicates, and the hand-edit tolerance keeps one bad line from hiding the whole history.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `findings_ledger.rs:7-80` (the row shape, the append rule, the tolerant read) and the backlog proposal path it feeds

#### Scenario: A finding is recorded
- **WHEN** a review records a finding for the first time
- **THEN** one row for it is appended to `.coding/reviews/findings.jsonl`

#### Scenario: The same review is recorded again
- **WHEN** the same review is recorded again unchanged
- **THEN** no new row is appended

#### Scenario: A finding's category changes
- **WHEN** the lead changes a finding's `category` or `enforce`
- **THEN** a new row is appended

#### Scenario: A hand-edited line
- **WHEN** the ledger holds a line that is not valid JSON
- **THEN** the read skips it
- **AND** the other rows still load

### Requirement: An independent audit is read-only and links to the tip it inspected
`team_audit_dispatch` SHALL spawn an audit worker with no plan step and with the plan and acceptance context ONLY — never the implementation worker's brief, summary, findings or conclusions — except that a follow-up audit that continues the worker's earlier audit SHALL instead carry only that earlier audit's own report and the changes since the tip it inspected. Its record SHALL carry the kind `audit`, the worker it audits and the tip it inspected. The audit worker SHALL be unable to edit, commit, merge, spawn work, ask the user or tick a plan step. Linking the audit on a review SHALL require a completed audit at exactly the reviewed tip with a nonempty lead adjudication, and a fix commit at a new tip SHALL make the previous audit stale.

**Why:** The lead writes the brief and then reviews against it, so a review by the same lead is the least likely place to find that the brief itself was wrong; a context that never saw the worker's claims is the construction that can disagree with them. A follow-up audit stays independent of the implementer: it adds only its own earlier conclusions and the git delta, never the worker's report, findings or the lead's review. Read-only keeps the auditor from becoming a second implementation path, and the tip makes independence checkable — an audit of the previous commit says nothing about the one being merged.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `validate_audit_linkage` in `src-tauri/src/mnemo2/team/audit.rs:225-300` and the audit worker's read-only construction; the "Independent audit for high risk" and "Adjudication and staleness" rules in `agent.md`
- 2026-12-07 · modified · plan cda8cd3c "A second audit of a task continues the first audit's agent" · A follow-up audit carries its own earlier report and the delta instead of the whole plan context. · [change](../../changes/archive/2026-12-07-cda8cd3c-a-second-audit-of-a-task-continues-the-fi/)

#### Scenario: An audit is dispatched
- **WHEN** the lead dispatches an audit for a high-risk worker
- **THEN** the audit worker's brief carries the plan and acceptance context, or for a follow-up its own earlier report and the delta
- **AND** it carries none of the implementation worker's summary, findings or conclusions

#### Scenario: An audit is linked
- **WHEN** the review links an audit worker
- **THEN** the audit is completed, targets the worker and inspected the reviewed tip
- **AND** a nonempty adjudication is recorded

#### Scenario: A fix commit after the audit
- **WHEN** a fix commit moves the worker's tip after the audit
- **THEN** the audit is stale
- **AND** the review and merge are refused until a new audit, fresh or continued, ran at the new tip

#### Scenario: An audit that changed its checkout
- **WHEN** an audit worker's unchanged-checkout check fails
- **THEN** it can never be linked
- **AND** a fresh audit with a new reviewer must be dispatched

### Requirement: The Findings and Evidence panels show the review's state
The window SHALL show a worker's findings with their severity, close state and justification, and the review's evidence with its tip, lane, unanchored pass and assessments, so the lead can see what remains open and what the review actually claims without opening the record. The panels SHALL read the same record the gates read.

**Why:** The gates are only as good as what the lead can see before deciding, and the record is a long JSON object that no one reads by hand. A panel that shows the open findings and the evidence fields is what makes "the review is complete" a claim the lead can check at a glance instead of trusting a summary. Reading the same record keeps the panel from ever being a prettier, older view of the truth.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `mnemo2/src/components/FindingsPanel.svelte`, `ReviewEvidence.svelte` and `mnemo2/src/lib/review.ts`; the review record the gates read in `src-tauri/src/mnemo2/team/record.rs`

#### Scenario: An open finding
- **WHEN** a worker's review has one open finding
- **THEN** the Findings panel shows it with its severity and file
- **AND** the closed findings show their justification

#### Scenario: A high-risk review
- **WHEN** a review carries the audit linkage and adjudication
- **THEN** the Evidence panel shows the linked audit and the reviewed tip

#### Scenario: The review predates the evidence
- **WHEN** the review has no evidence object
- **THEN** the Evidence panel says so
- **AND** it does not present the review as complete

### Requirement: A second audit of a worker continues its first audit
When a worker that already has a usable audit (reported, read-only check passed) is audited again at a new tip, team_audit_dispatch SHALL continue that audit by default: the new audit record SHALL name the audit it continues, and its brief SHALL carry only the earlier audit's own report and the changes since the tip it inspected, never the implementation worker's report, findings, review or the lead's adjudication. A Claude Code audit agent SHALL be continued with the same agent; a Mnemo audit session SHALL start from the earlier audit's transcript. `fresh: true` SHALL start a blank audit as before.

**Why:** A blank second audit re-reads the whole plan and diff and cannot tell which of its own earlier findings the fix addressed, so it costs more and checks less precisely. Continuing it keeps the audit independent of the implementer, because it only adds the audit's own earlier conclusions and the git delta. Rejected: reusing the same audit record (it would break tip-exact linkage) and passing the implementer's fix report (it anchors the auditor).

**Decisions:**
- Continuation is the default; fresh: true opts out.
- A follow-up audit is a new record at the new tip, so linkage and staleness rules are unchanged.

**History:**
- 2026-12-07 · added · plan cda8cd3c "A second audit of a task continues the first audit's agent" · Second audits continue the first audit's context. · [change](../../changes/archive/2026-12-07-cda8cd3c-a-second-audit-of-a-task-continues-the-fi/)

#### Scenario: Audit after a fix round
- **WHEN** a worker's first audit reported at tip A and the worker's fix moved it to tip B
- **WHEN** the lead dispatches an audit with a new reviewer_id
- **THEN** the new audit continues the first one and names it
- **AND** its brief holds the first audit's report and the changes from A to B only

#### Scenario: Blank audit on request
- **WHEN** the lead dispatches the second audit with fresh: true
- **THEN** a blank audit starts with the full plan and diff, as before

### Requirement: A plan's review report names its close gates
The review report written when a plan closes SHALL carry a Close gates section with one line for the lead check, naming the tip of the recorded pass and how many merges it held or why the plan did not need one, and one line for the closing verification, quoting the lead's text or saying why the plan did not need one.

**Why:** The review report is the lasting record of why a plan was allowed to close; without the gates in it, a later reader cannot tell whether the integrated tree was ever checked with the lead-scope commands or what the lead actually exercised end to end. Leaving the evidence only on the board row was rejected because the row is bookkeeping that nobody reads after the close.

**History:**
- 2026-12-29 · added · plan 46d0c91a "A plan closes only after a passing lead check and the lead's recorded closing verification" · the closing review report records the lead check and the closing verification · [change](../../changes/archive/2026-12-29-46d0c91a-a-plan-closes-only-after-a-passing-lead-c/)

#### Scenario: Both gates in the report
- **WHEN** a plan closes with a recorded lead check and closing verification
- **THEN** its review report has a Close gates section naming the lead check's tip and quoting the verification

#### Scenario: An exemption in the report
- **WHEN** a docs-only plan closes
- **THEN** its review report says both gates were not required and why

### Requirement: A review keeps the tip of a proof finding it restates
When the lead's review names a proof finding the worker already carries (`regression-*` or `mutant-*`) and the lead's detail does not start with a `tip <sha>` line, the review SHALL store the finding with the carried `tip <sha>` line in front of the lead's text. A detail that already starts with a tip line, and every other finding, SHALL be stored as sent.

**Why:** A review replaces the finding list, so a lead who restated a proof finding in their own words silently removed the tip it belonged to. The merge gate reads that line to decide whether a wontfix waives the proof for this tip, so the written waiver counted for nothing and the merge stayed refused. Refusing such a review was rejected: the lead's text is valid, and only the machine's own line has to survive.

**History:**
- 2026-12-31 · added · plan 700f965f "The regression proof takes production code below a test-only item for test code" · a restated proof finding keeps its tip line · [change](../../changes/archive/2026-12-31-700f965f-the-regression-proof-takes-production-cod/)

#### Scenario: A restated proof finding
- **WHEN** the worker carries `regression-proof-inconclusive` with a tip line
- **WHEN** the lead's review names that id with a detail of their own
- **THEN** the stored detail starts with the same tip line, followed by the lead's text
- **AND** a wontfix with a reason then waives the proof at that tip

#### Scenario: An ordinary finding
- **WHEN** the review names a finding that is no proof finding
- **THEN** its detail is stored exactly as sent

## History

- 2026-12-07 · plan cda8cd3c "A second audit of a task continues the first audit's agent" · added "A second audit of a worker continues its first audit" — Second audits continue the first audit's context.; modified "An independent audit is read-only and links to the tip it inspected" — A follow-up audit carries its own earlier report and the delta instead of the whole plan context. · [change](../../changes/archive/2026-12-07-cda8cd3c-a-second-audit-of-a-task-continues-the-fi/)
- 2026-12-29 · plan 46d0c91a "A plan closes only after a passing lead check and the lead's recorded closing verification" · added "A plan's review report names its close gates" — the closing review report records the lead check and the closing verification · [change](../../changes/archive/2026-12-29-46d0c91a-a-plan-closes-only-after-a-passing-lead-c/)
- 2026-12-31 · plan 700f965f "The regression proof takes production code below a test-only item for test code" · added "A review keeps the tip of a proof finding it restates" — a restated proof finding keeps its tip line · [change](../../changes/archive/2026-12-31-700f965f-the-regression-proof-takes-production-cod/)

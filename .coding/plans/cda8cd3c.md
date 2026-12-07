# Plan: A second audit of a task continues the first audit's agent

## Goal
When a worker that already had an independent audit is audited again at a new tip (typically after a fix round), Mnemo continues the earlier audit's context — the same Claude Code agent, or a Mnemo audit session seeded with the earlier transcript — and briefs it with only its own earlier report plus the delta since the tip it audited, instead of starting a blank audit.

## Kind
implementation

## Context
Why: the user (2026-12-07) wants a second audit of a task to reuse the first audit agent so its context is kept. Today every audit starts blank: a fix commit moves the target's tip, the old audit is stale, and team_audit_dispatch with a new reviewer_id builds a fresh brief (whole plan + whole diff) for a fresh agent, which re-reads everything and cannot tell which of its own earlier findings were addressed. A continued audit is cheaper and checks the earlier findings precisely.

Independence stays the rule (review-findings spec, "An independent audit is read-only and links to the tip it inspected"): an audit never sees the implementation worker's brief summary, its fix-round report, its findings list, the lead's review or the lead's adjudication. A follow-up audit adds ONLY the earlier audit's own report and the diff since the tip it inspected. Its own earlier findings are its own conclusions, not the implementer's.

Code today (src-tauri/src/mnemo2/team/audit.rs):
- `AuditDispatch` struct (~65) and `TeamRuntime::audit_dispatch_from` (~372-714): validates the reviewer_id, refuses reuse of the SAME reviewer_id at a moved tip ("inspected an older tip ... dispatch a fresh audit with a new reviewer_id"), resolves tier/model and whether it runs as the lead's Claude Code agent (`agent = ...claude_agent_rung(...)`, only for MessageSender::ExternalLead with no model), builds the brief with `audit_brief_text` (~133-223, AuditReader::MnemoModel / ClaudeAgent with diff caps MODEL_AUDIT_DIFF_BYTES 48_000 / AGENT_AUDIT_DIFF_BYTES 12_000 and AGENT_AUDIT_PROMPT_CHARS 30_000), provisions a read-only checkout at the target tip (`provision_agent_checkout`), creates the `WorkerRecord` (kind "audit", audit_target, audit_tip) and calls `start_audit_worker` (~844) -> `start_worker` (Mnemo session) or `start_agent_worker` (claude_agent block in the dispatch answer; the agent registers via launch token + WorktreeCreate claim; `audit_checkout_violation` checks the checkout is unchanged and at audit_tip when the agent ends).
- `close_used_audit` / `close_audits_of`: an audit is closed (Stopped, session ended, pool checkout released, record + report kept) once a review links it, or its target merges/stops.
- `validate_audit_linkage` (~232): linkage needs a completed audit at exactly the reviewed tip. Unchanged by this plan: the follow-up is a NEW record at the new tip, so linkage and staleness rules apply as they are.
- Tool schema: src-tauri/src/mnemo2/team/lead_tools.rs (~122 definition, ~760 handler). Mission Control path: src-tauri/src/mnemo2/ipc.rs team_audit_dispatch (~1172), which must keep compiling with the default behaviour.
- Helpers: `audit_ended_unusable`, `audit_finished_error` in record.rs; an audit's report text is on `WorkerRecord.report`; `report_delivered` says it reported; `audit_violation` marks a failed read-only check.

Decisions:
1. Continuation is the DEFAULT. team_audit_dispatch gains `fresh: bool` (default false). When fresh is false and the target has a previous audit that is usable — kind "audit", audit_target == this worker, report_delivered true, audit_violation None, not `audit_ended_unusable`, and audit_tip != the current tip — the newest such audit (by created_at_ms) is continued. Otherwise (none, or fresh: true) today's blank audit runs unchanged.
2. A follow-up audit is still a NEW record with the lead's new reviewer_id, at the new tip, with a new field `audit_previous: Option<String>` (the continued audit's id; serde default, skip_serializing_if none). Re-dispatching the same reviewer_id at the same tip stays idempotent as today.
3. Follow-up brief (`follow_up_audit_brief_text`): a header "Follow-up audit: you audited tip <old> of worker <id> earlier; the worker has changed since", the earlier audit's own report (WorkerRecord.report of the previous audit, capped like the plan doc), the delta `<old_tip>..<new_tip>` (commits, stat, diff capped at the reader's cap; for ClaudeAgent also --name-status), and the task: for EACH earlier finding say fixed / not fixed / partly with file:line evidence, then audit the new changes for new problems, then say whether the change as a whole still meets the plan. No plan document (the continued context has it) except a one-line pointer to .coding/plans/<plan_id>.md. The new lead `brief` (extra instructions), if any, is included as today.
4. Mnemo-model audits: the new session is seeded with the previous audit's saved transcript and the follow-up brief is its next user turn. If the previous transcript is empty or missing, fall back to a blank audit with today's full brief (and say so in the dispatch answer).
5. Claude Code agent audits (step 2): if the previous audit ran as an agent (claude_agent_id set) and the new audit would run as an agent too, the dispatch answer tells the lead to continue that agent with SendMessage instead of launching a new one; Mnemo binds the agent to the new record without a launch token. A previous Mnemo-model audit continued as an agent (or the reverse) gets a blank audit.
6. The dispatch answer says which happened: "continues audit <old_id>" or "fresh audit" (with the reason when a continuation was not possible).

Verification: `cargo test -p mnemo-app --features mnemo2 --lib audit`, `cargo test -p mnemo-app --features mnemo2 --lib review_gate`, `cargo clippy --workspace --all-targets`. Full checks run at review.

## Acceptance scenarios
- After a fix round, team_audit_dispatch with a new reviewer_id answers "continues audit <old_id>" and the new audit's brief holds the earlier audit's report and only the commits since the earlier tip.
- A follow-up audit's brief contains none of the implementation worker's report, findings, review or adjudication.
- team_audit_dispatch with fresh: true starts a blank audit exactly as before.
- When the earlier audit ran as a Claude Code agent, the dispatch answer asks the lead to SendMessage that agent instead of launching a new one, and the agent's next report finishes the new audit record.

## Spec changes

### review-findings

#### ADDED Requirements

##### Requirement: A second audit of a worker continues its first audit
When a worker that already has a usable audit (reported, read-only check passed) is audited again at a new tip, team_audit_dispatch SHALL continue that audit by default: the new audit record SHALL name the audit it continues, and its brief SHALL carry only the earlier audit's own report and the changes since the tip it inspected, never the implementation worker's report, findings, review or the lead's adjudication. A Claude Code audit agent SHALL be continued with the same agent; a Mnemo audit session SHALL start from the earlier audit's transcript. `fresh: true` SHALL start a blank audit as before.

**Why:** A blank second audit re-reads the whole plan and diff and cannot tell which of its own earlier findings the fix addressed, so it costs more and checks less precisely. Continuing it keeps the audit independent of the implementer, because it only adds the audit's own earlier conclusions and the git delta. Rejected: reusing the same audit record (it would break tip-exact linkage) and passing the implementer's fix report (it anchors the auditor).

**Decisions:**
- Continuation is the default; fresh: true opts out.
- A follow-up audit is a new record at the new tip, so linkage and staleness rules are unchanged.

###### Scenario: Audit after a fix round
- **WHEN** a worker's first audit reported at tip A and the worker's fix moved it to tip B
- **WHEN** the lead dispatches an audit with a new reviewer_id
- **THEN** the new audit continues the first one and names it
- **AND** its brief holds the first audit's report and the changes from A to B only

###### Scenario: Blank audit on request
- **WHEN** the lead dispatches the second audit with fresh: true
- **THEN** a blank audit starts with the full plan and diff, as before

### external-lead

#### ADDED Requirements

##### Requirement: team_audit_dispatch says whether it continued an audit
team_audit_dispatch SHALL accept a `fresh` boolean and its answer SHALL state either which audit the new one continues or that it is a fresh audit and why; for a continued Claude Code audit agent the answer SHALL ask the lead to SendMessage that agent rather than launch a new one.

**Why:** The lead must know whether to launch a new agent or message an existing one; launching a fresh agent for a continuation would waste the kept context, and messaging a gone agent would stall the audit.

###### Scenario: Agent audit continued
- **WHEN** the earlier audit ran as the lead's Claude Code agent and the new one would too
- **THEN** the answer carries continue_agent with that agent's id and no launch token

### agent-workers

#### ADDED Requirements

##### Requirement: A continued audit agent finishes the new audit record
When the lead continues an earlier audit agent for a follow-up audit, Mnemo SHALL follow that agent's transcript from the point of continuation and SHALL finish the follow-up audit record with the new report, leaving the earlier audit record unchanged, and SHALL run the read-only checkout check on the follow-up audit's own checkout.

**Why:** Without binding the continued run to the new record, the watcher would revive or re-finish the closed earlier audit and the new one would wait forever; checking the old checkout would pass an audit that changed files in the new one.

###### Scenario: Continued run reports
- **WHEN** the continued agent writes its report after the continuation
- **THEN** the follow-up audit is finished with that report
- **AND** the earlier audit keeps its old report and stays closed

### worker-lifecycle

#### ADDED Requirements

##### Requirement: A follow-up audit record names the audit it continues
An audit worker record SHALL carry `audit_previous`, the id of the audit it continues, when it is a follow-up audit, and SHALL omit it otherwise; records written before this field existed SHALL load with no previous audit.

**Why:** Mission Control, the watcher and later reviews need to tell a continued audit from a blank one and find the earlier report; inferring it from timestamps or ids would be guesswork. An optional field keeps old team.json files loading unchanged.

###### Scenario: Old ledger loads
- **WHEN** team.json was written before audit_previous existed
- **THEN** every audit record loads with no previous audit

### review-findings

#### MODIFIED Requirements

##### Requirement: An independent audit is read-only and links to the tip it inspected
`team_audit_dispatch` SHALL spawn an audit worker with no plan step and with the plan and acceptance context ONLY — never the implementation worker's brief, summary, findings or conclusions — except that a follow-up audit that continues the worker's earlier audit SHALL instead carry only that earlier audit's own report and the changes since the tip it inspected. Its record SHALL carry the kind `audit`, the worker it audits and the tip it inspected. The audit worker SHALL be unable to edit, commit, merge, spawn work, ask the user or tick a plan step. Linking the audit on a review SHALL require a completed audit at exactly the reviewed tip with a nonempty lead adjudication, and a fix commit at a new tip SHALL make the previous audit stale.

**Why:** The lead writes the brief and then reviews against it, so a review by the same lead is the least likely place to find that the brief itself was wrong; a context that never saw the worker's claims is the construction that can disagree with them. A follow-up audit stays independent of the implementer: it adds only its own earlier conclusions and the git delta, never the worker's report, findings or the lead's review. Read-only keeps the auditor from becoming a second implementation path, and the tip makes independence checkable — an audit of the previous commit says nothing about the one being merged.

###### Scenario: An audit is dispatched
- **WHEN** the lead dispatches an audit for a high-risk worker
- **THEN** the audit worker's brief carries the plan and acceptance context, or for a follow-up its own earlier report and the delta
- **AND** it carries none of the implementation worker's summary, findings or conclusions

###### Scenario: An audit is linked
- **WHEN** the review links an audit worker
- **THEN** the audit is completed, targets the worker and inspected the reviewed tip
- **AND** a nonempty adjudication is recorded

###### Scenario: A fix commit after the audit
- **WHEN** a fix commit moves the worker's tip after the audit
- **THEN** the audit is stale
- **AND** the review and merge are refused until a new audit, fresh or continued, ran at the new tip

###### Scenario: An audit that changed its checkout
- **WHEN** an audit worker's unchanged-checkout check fails
- **THEN** it can never be linked
- **AND** a fresh audit with a new reviewer must be dispatched

## Steps
- [x] 1. **Follow-up audits: record link, delta brief, Mnemo-model transcript seeding** — Files: src-tauri/src/mnemo2/team/audit.rs, src-tauri/src/mnemo2/team/record.rs (new field), src-tauri/src/mnemo2/team/lead_tools.rs (schema + handler), src-tauri/src/mnemo2/ipc.rs (pass fresh: false), tests in src-tauri/src/mnemo2/team/tests/review_gate_tests.rs (or a new tests/audit_followup_tests.rs registered beside the others). Intent: decisions 1-4 and 6 of the context for audits that run as Mnemo sessions. Agent audits keep today's behaviour in this step except that their record also gets audit_previous = None. Contracts: - `AuditDispatch` gains `pub(super) fresh: bool`; `audit_dispatch_with_tier` passes false; lead_tools team_audit_dispatch schema gains `fresh` (boolean, description: "Start a blank audit instead of continuing this worker's previous audit. Default false: a worker already audited at an earlier tip has that audit continued with only its own earlier report and the changes since."). - `WorkerRecord.audit_previous: Option<String>` with `#[serde(default, skip_serializing_if = "Option::is_none")]`; every WorkerRecord literal in the crate gets `audit_previous: None` (the compiler lists them). - `fn previous_usable_audit(records: &[WorkerRecord], target_id: &str, tip: &str) -> Option<WorkerRecord>`: newest by created_at_ms among kind "audit", audit_target == target, report_delivered, audit_violation None, !audit_ended_unusable, audit_tip != Some(tip). - `async fn follow_up_audit_brief_text(git, root, target, previous: &WorkerRecord, tip, plan_id, lead_instructions, reasoning_effort, reader) -> Result<String, String>` per decision 3; caps: previous report at 8_000 bytes for ClaudeAgent and 16_000 for MnemoModel via truncate_with_hint; diff at the reader's existing cap; the ClaudeAgent prompt total must stay within AGENT_AUDIT_PROMPT_CHARS - AGENT_PROMPT_WRAPPER_BYTES. - Seeding: for a Mnemo-model follow-up, the new record's transcript starts as a copy of the previous record's saved transcript messages (keep its System head; read how start_worker/brief_sent send the opening brief and make the follow-up brief the next user message). Empty or missing previous transcript: blank audit with today's audit_brief_text. - Dispatch answer text gains "continues audit <old_id>" or "fresh audit (<reason>)". Find where the answer for team_audit_dispatch is built in lead_tools.rs and add it there. Rules and edge cases: - fresh: true always means today's behaviour. - Never include the implementation worker's brief summary, report, findings, review or adjudication in the follow-up brief: only the PREVIOUS AUDIT's report and the git delta. Keep the existing "lead's brief to the implementation worker (intent)" section out of the follow-up too, since the continued context already has it. - The old audit may be Stopped (closed after use): that is fine and expected; only its record is read. - The previous audit's tip may no longer be an ancestor (a rebase or integrate): if `git merge-base --is-ancestor old new` fails, use the merge-base of the new tip with the lead branch as today and say "the earlier tip is not an ancestor; showing the whole change" in the brief. - If the agent path applies (agent.is_some()), skip continuation in this step (step 2 adds it) and record audit_previous None. Tests (each must fail on today's code): - `a_second_audit_continues_the_first_with_a_delta_brief`: audit a worker, deliver a report, move the worker's tip with a commit, dispatch a second audit with a new reviewer_id; its record has audit_previous = first id, its brief contains the first report's text and the new commit's diff and not the first commit's diff hunk, and contains no text of the worker's own report. - `a_follow_up_audit_session_starts_from_the_earlier_transcript`: the second audit's transcript begins with the first audit's messages. - `fresh_true_starts_a_blank_audit`: same setup with fresh true gives audit_previous None and today's full brief. - `an_unusable_earlier_audit_is_not_continued`: a previous audit with audit_violation set (or no report) gives a blank audit. - Existing audit tests keep passing unchanged. Done: the verification commands in the context pass; clippy clean. Don't touch: agent_watch.rs and the claude_agent launch path (step 2).
- [x] 2. **Claude Code agent audits continue the same agent** — Files: src-tauri/src/mnemo2/team/audit.rs (agent branch of audit_dispatch_from), src-tauri/src/mnemo2/team/agent_watch.rs (follow the continued agent), src-tauri/src/mnemo2/team/record.rs if a helper is needed, src-tauri/src/mnemo2/team/lead_tools.rs (answer text), mnemo2/plugin/skills/mnemo-lead/SKILL.md (one paragraph), tests in src-tauri/src/mnemo2/team/tests/audit_agent_tests.rs. Intent: decision 5. When the previous usable audit (step 1's previous_usable_audit) has `claude_agent_id` set and the new audit runs as the lead's agent, the dispatch answer carries a continuation block instead of a launch: `{"continue_agent": "<claude_agent_id>", "message": "<follow-up brief>"}` with the same prompt-file convention as other claude_agent blocks (.coding/tmp/agent-prompts/<worker>.md) and the instruction line "SendMessage to <claude_agent_id> with this message; do not launch a new agent". The follow-up message names the NEW audit checkout's absolute path and says to read files only under it, by absolute path. Design points the worker must settle by reading agent_watch.rs and how an implementation agent worker resumed by the lead's SendMessage is followed (memory: 'Follow a Claude Code agent worker that the lead resumes after its turn ended'): - Binding: the new record gets claude_agent_id = the previous one and claude_agent_transcript = the previous one's transcript path, with claude_agent_run_floor set to that transcript's current end so only the new run's writes count; no launch token and no WorktreeCreate claim. The previous (closed) audit record must not be revived or re-finished by the watcher. - The read-only check (`audit_checkout_violation`) runs on the NEW record's checkout at the new tip, as today. - Trap: the agent's original worktree was released to the pool when the first audit closed and may now hold another worker. The message must say to ignore its working directory and use only the new checkout path. Never hand the agent its old path. - Fallbacks to a fresh launch (today's block) with the reason in the answer: previous agent transcript file missing, previous audit was a Mnemo session, or the new audit is not an agent audit. - Finish/hand-back: when the continued run ends, the watcher finishes the NEW record with the agent's new report (only text after the run floor), exactly like a launched audit agent. Tests (each must fail on today's code): - `a_second_agent_audit_continues_the_same_agent`: external lead, agent tier; first audit agent registered and reported; tip moves; second dispatch answer contains continue_agent with the first claude_agent_id and no launch token, and the record has audit_previous and claude_agent_id set. - `a_continued_audit_agent_finishes_the_new_record_only`: simulated transcript writes after the floor finish the new audit with the new report; the old record stays Stopped with its old report. - `a_missing_agent_transcript_falls_back_to_a_fresh_launch`. - `the_continued_audit_checks_its_new_checkout`: a changed file in the new checkout sets audit_violation on the new record. SKILL.md: in the audit part of the mnemo-lead skill, add: a second audit of the same worker continues the first one by default; for an agent audit send the continue_agent message with SendMessage; pass fresh: true for a blank audit. Done: `cargo test -p mnemo-app --features mnemo2 --lib audit`, clippy clean. Don't touch: the Mnemo-model continuation from step 1 except to call its helpers.

## Decisions
- 2026-12-07: spec drift d3 waived: Resolved by a modified delta. The independent-audit requirement now names the follow-up exception: a follow-up audit carries its own earlier report and the delta, still never the implementer's claims. The merged text replaces the quoted sentence at close.
- 2026-12-07: spec drift d1 waived: No conflict. The continued run's floor IS kept in a worker record, the follow-up audit's own record (claude_agent_run_floor on the new record), which is the record of the run being bounded. The earlier audit's record is left alone, as the new requirement says.
- 2026-12-07: spec drift d2 waived: That scenario covers launching an agent, and a continuation launches none. Even so, the continued audit's message is written to the same prompt file (.coding/tmp/agent-prompts/<id>.md) and the continue_agent block points to it, so the prompt-file convention holds.
- 2026-12-07: spec drift d4 waived: No conflict. A follow-up still creates a new audit worker record (kind audit, no plan step, its own tip). Only the Claude Code agent process behind it is reused. "Spawn an audit worker" refers to the worker record in Mnemo's ledger, which every audit gets.

## Interfaces
- 2026-12-07: Step 1 owns AuditDispatch.fresh, WorkerRecord.audit_previous, previous_usable_audit and follow_up_audit_brief_text in audit.rs; step 2 calls them and edits only the agent branch of audit_dispatch_from plus agent_watch.rs. Step 2 is dispatched after step 1 merges.

## Progress
- 2026-12-07 step 1 done: step 1 merged: auditCont01 (auditCont01) on deepseek-flash, merge commit 0e776bb7; review: Step 1 is done as specified, with the agreed deviation: the earlier report is resolved from record.report or else the audit's last team message, and a missing report points to the seeded transcript. A follow-up is a new record with audit_previous, carries a delta brief that contains only the earlier audit's report and git changes, and starts its Mnemo session from the earlier transcript. fresh: true and unusable earlier audits give today's blank audit, and agent audits stay blank with a stated reason until step 2. All four checks passed at 43b9bf5c.
- 2026-12-07 step 2 done: step 2 merged: agentAudit02 (agentAudit02) on claude-code/opus, merge commit 9b44102a; review: Step 2 is done. An agent-to-agent follow-up audit binds the new record to the earlier audit's Claude Code agent: same agent id and transcript, no launch token, and a persisted run floor set to the transcript's current length. The answer carries a continue_agent block whose message names only the new checkout. Mnemo-to-agent, agent-to-Mnemo, a remote host, a missing transcript and a missing report each fall back to a fresh launch with a reason. The four named tests are present and were shown to fail before the change.

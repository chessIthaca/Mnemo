## ADDED Requirements

### Requirement: A second audit of a worker continues its first audit
When a worker that already has a usable audit (reported, read-only check passed) is audited again at a new tip, team_audit_dispatch SHALL continue that audit by default: the new audit record SHALL name the audit it continues, and its brief SHALL carry only the earlier audit's own report and the changes since the tip it inspected, never the implementation worker's report, findings, review or the lead's adjudication. A Claude Code audit agent SHALL be continued with the same agent; a Mnemo audit session SHALL start from the earlier audit's transcript. `fresh: true` SHALL start a blank audit as before.

**Why:** A blank second audit re-reads the whole plan and diff and cannot tell which of its own earlier findings the fix addressed, so it costs more and checks less precisely. Continuing it keeps the audit independent of the implementer, because it only adds the audit's own earlier conclusions and the git delta. Rejected: reusing the same audit record (it would break tip-exact linkage) and passing the implementer's fix report (it anchors the auditor).

**Decisions:**
- Continuation is the default; fresh: true opts out.
- A follow-up audit is a new record at the new tip, so linkage and staleness rules are unchanged.

#### Scenario: Audit after a fix round
- **WHEN** a worker's first audit reported at tip A and the worker's fix moved it to tip B
- **WHEN** the lead dispatches an audit with a new reviewer_id
- **THEN** the new audit continues the first one and names it
- **AND** its brief holds the first audit's report and the changes from A to B only

#### Scenario: Blank audit on request
- **WHEN** the lead dispatches the second audit with fresh: true
- **THEN** a blank audit starts with the full plan and diff, as before

## MODIFIED Requirements

### Requirement: An independent audit is read-only and links to the tip it inspected
`team_audit_dispatch` SHALL spawn an audit worker with no plan step and with the plan and acceptance context ONLY — never the implementation worker's brief, summary, findings or conclusions — except that a follow-up audit that continues the worker's earlier audit SHALL instead carry only that earlier audit's own report and the changes since the tip it inspected. Its record SHALL carry the kind `audit`, the worker it audits and the tip it inspected. The audit worker SHALL be unable to edit, commit, merge, spawn work, ask the user or tick a plan step. Linking the audit on a review SHALL require a completed audit at exactly the reviewed tip with a nonempty lead adjudication, and a fix commit at a new tip SHALL make the previous audit stale.

**Why:** The lead writes the brief and then reviews against it, so a review by the same lead is the least likely place to find that the brief itself was wrong; a context that never saw the worker's claims is the construction that can disagree with them. A follow-up audit stays independent of the implementer: it adds only its own earlier conclusions and the git delta, never the worker's report, findings or the lead's review. Read-only keeps the auditor from becoming a second implementation path, and the tip makes independence checkable — an audit of the previous commit says nothing about the one being merged.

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


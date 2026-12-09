# review-findings: text before plan cda8cd3c

### Requirement: An independent audit is read-only and links to the tip it inspected
`team_audit_dispatch` SHALL spawn an audit worker with no plan step and with the plan and acceptance context ONLY — never the implementation worker's brief, summary, findings or conclusions — and its record SHALL carry the kind `audit`, the worker it audits and the tip it inspected. The audit worker SHALL be unable to edit, commit, merge, spawn work, ask the user or tick a plan step. Linking the audit on a review SHALL require a completed audit at exactly the reviewed tip with a nonempty lead adjudication, and a fix commit at a new tip SHALL make the previous audit stale.

**Why:** The lead writes the brief and then reviews against it, so a review by the same lead is the least likely place to find that the brief itself was wrong; a fresh context that never saw the worker's claims is the only construction that can disagree with them. Read-only is what keeps the auditor from becoming a second implementation path, and the tip makes independence checkable rather than asserted — an audit of the previous commit says nothing about the one being merged. The adjudication is the lead's half of the bargain: an audit that is linked but not answered is a checkbox.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `validate_audit_linkage` in `src-tauri/src/mnemo2/team/audit.rs:225-300` and the audit worker's read-only construction; the "Independent audit for high risk" and "Adjudication and staleness" rules in `agent.md`

#### Scenario: An audit is dispatched
- **WHEN** the lead dispatches an audit for a high-risk worker
- **THEN** the audit worker's brief carries the plan and acceptance context
- **AND** it carries none of the implementation worker's summary, findings or conclusions

#### Scenario: An audit is linked
- **WHEN** the review links an audit worker
- **THEN** the audit is completed, targets the worker and inspected the reviewed tip
- **AND** a nonempty adjudication is recorded

#### Scenario: A fix commit after the audit
- **WHEN** a fix commit moves the worker's tip after the audit
- **THEN** the audit is stale
- **AND** the review and merge are refused until a fresh audit ran at the new tip

#### Scenario: An audit that changed its checkout
- **WHEN** an audit worker's unchanged-checkout check fails
- **THEN** it can never be linked
- **AND** a fresh audit with a new reviewer must be dispatched

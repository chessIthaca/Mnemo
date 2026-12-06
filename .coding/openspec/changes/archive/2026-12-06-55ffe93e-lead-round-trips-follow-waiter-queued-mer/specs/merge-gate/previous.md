# merge-gate: text before plan 55ffe93e

### Requirement: A merge happens only on the reviewed, checked tip
`team_merge` SHALL refuse a worker unless, at the tip being merged: the worker is `in_review` and idle; the review is recorded at that tip and carries the structured evidence its lane requires; every finding is closed as fixed or `wontfix` with a written reason; at least one check is recorded and every recorded check passed at that tip; a bug fix's regression test is proven red at that tip (or the proof is waived by a resolved `wontfix` finding); and, for `review_risk: "high"`, a completed read-only audit is linked to the same tip with the lead's written adjudication. The lead's checkout SHALL be clean and the lead idle, an audit worker SHALL be refused in every state, and a remote worker whose node holds uncommitted changes SHALL be refused before the merge.

**Why:** A worker's branch is where a plan step's evidence lives, so the gate is the one place that decides the evidence is about the commit that will actually land. Every condition here answers a failure that shipped before it existed: a review at an older tip, a passing checks count from an earlier commit, a finding silently left open, a bug fix whose test was never seen red, and a high-risk change merged on the lead's own opinion. The lead-clean and audit-worker rules are about what a merge is: a local, lead-owned operation on a branch the lead is not editing, performed on a worker that produced work — an audit worker only reads.

**Decisions:**
- The gate is evaluated inside the merge lock, so a tip that grows between validation and the Git call cannot be merged; a failed merge re-decides lightness for the exact tip (the same lane the review used).
- A legacy review without structured evidence is refused and must be re-taken; the record format is not silently upgraded.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `validate_merge` in `src-tauri/src/mnemo2/team/merge.rs:248-314`, `validate_review_evidence`/`validate_findings` in `src-tauri/src/mnemo2/phase3.rs`, and `validate_audit_linkage` in `team/audit.rs`; plan 7f1db4c0 (the audit finishes before the merge lock)

#### Scenario: An open finding
- **WHEN** a worker's review has one finding still open
- **THEN** the merge is refused
- **AND** the refusal names the finding

#### Scenario: A check from an earlier tip
- **WHEN** a worker's only passing check was recorded at an older tip
- **THEN** the merge is refused
- **AND** the refusal says the check has not passed on the merge-time tip

#### Scenario: High-risk work without an audit
- **WHEN** a worker is `review_risk: "high"` and its review links no completed audit at the same tip
- **THEN** the merge is refused

#### Scenario: An audit worker
- **WHEN** the lead asks to merge an audit worker
- **THEN** the merge is refused before any other gate
- **AND** the refusal says the audit is adjudicated on its implementation worker's review

### Requirement: A conflict halts the merge and leaves nothing behind
A conflicting merge SHALL be aborted, the lead branch SHALL be left clean, and the worker SHALL move to `conflict` with the conflicting paths in its error and with its review and checks cleared, so it cannot merge again until it is re-reviewed at a new tip. A merge that fails before Git runs SHALL leave the record exactly as it was. Nothing SHALL be auto-rebased or force-resolved.

**Why:** A conflict is a real disagreement between the two branches, and resolving it inside the merge path would land a resolution nobody reviewed. Aborting and clearing the review is the honest state: the lead branch is exactly as it was, and the worker has to come back through the same evidence the gate demands. The refusal to auto-rebase follows from the same rule — a stale base is a decision for the lead, not something the merge path papers over.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · the conflict path in `src-tauri/src/mnemo2/team/merge.rs:480-530` (`merge_abort`, `require_clean_lead`, status `conflict`) and BUG 58f4b0c6; agent.md's conflict-halt rule

#### Scenario: Two branches disagree
- **WHEN** the merge hits a conflict
- **THEN** the merge is aborted and the lead branch is clean
- **AND** the worker's status is `conflict` with the paths in its error

#### Scenario: Merging a conflicted worker again
- **WHEN** the lead merges a `conflict` worker without a new review
- **THEN** the merge is refused

# merge-gate: text before plan 3e5baae1

### Requirement: Mnemo commits the lead's bookkeeping before a merge
Before merging a worker, and before creating a worker's checkout at dispatch, Mnemo SHALL commit the lead checkout's uncommitted .coding/plans, .coding/reviews and .coding/knowledge paths as 'coding: bookkeeping', and MUST NOT stage or commit any other path; it SHALL never do so on main.

**Why:** The lead was told to commit its plan bookkeeping by hand before each merge, which cost about 100 calls and commits in FactoryGame although the clean-tree check already ignores those paths; leaving them uncommitted forever was not an option either, since a dispatched worker would not see the current plan. Rejected: ignoring bookkeeping entirely (workers would miss plan updates).

**History:**
- 2026-12-06 · added · plan 55ffe93e "Lead round trips: follow waiter, queued merges, self-registering agents, auto bookkeeping, team_integrate at the moment of need, short replies" · Mnemo commits .coding bookkeeping itself before merge and dispatch. · [change](../../changes/archive/2026-12-06-55ffe93e-lead-round-trips-follow-waiter-queued-mer/)

#### Scenario: Only bookkeeping is dirty
- **WHEN** the lead checkout has a modified .coding/plans file and the lead calls team_merge
- **THEN** a 'coding: bookkeeping' commit precedes the merge commit

#### Scenario: Source changes stay the lead's
- **WHEN** a src file is also dirty
- **THEN** the merge is refused as before and the src file is not committed

### Requirement: A merge happens only on the reviewed, checked tip
`team_merge` SHALL refuse a worker unless, at the tip being merged: the worker is `in_review` and idle; the review is recorded at that tip and carries the structured evidence its lane requires; every finding is closed as fixed or `wontfix` with a written reason; at least one check is recorded and every recorded check passed at that tip; a bug fix's regression test is proven red at that tip (or the proof is waived by a resolved `wontfix` finding); and, for `review_risk: "high"`, a completed read-only audit is linked to the same tip with the lead's written adjudication. When the only unmet condition is a check run or regression proof still running for that tip, `team_merge` SHALL queue the merge instead of refusing it, as the queued-merge requirement describes. The lead's checkout SHALL be clean and the lead idle, an audit worker SHALL be refused in every state, and a remote worker whose node holds uncommitted changes SHALL be refused before the merge.

**Why:** A worker's branch is where a plan step's evidence lives, so the gate is the one place that decides the evidence is about the commit that will actually land. Every condition answers a failure that shipped before it existed. The queued exception does not weaken the gate: a queued merge runs the same validation once the run finishes, and only saves the lead a retry loop.

**Decisions:**
- The gate is evaluated inside the merge lock, so a tip that grows between validation and the Git call cannot be merged; a failed merge re-decides lightness for the exact tip (the same lane the review used).
- A legacy review without structured evidence is refused and must be re-taken; the record format is not silently upgraded.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `validate_merge` in `src-tauri/src/mnemo2/team/merge.rs:248-314`, `validate_review_evidence`/`validate_findings` in `src-tauri/src/mnemo2/phase3.rs`, and `validate_audit_linkage` in `team/audit.rs`; plan 7f1db4c0 (the audit finishes before the merge lock)
- 2026-12-06 · modified · plan 55ffe93e "Lead round trips: follow waiter, queued merges, self-registering agents, auto bookkeeping, team_integrate at the moment of need, short replies" · A still-running check run or regression proof queues the merge instead of refusing it. · [change](../../changes/archive/2026-12-06-55ffe93e-lead-round-trips-follow-waiter-queued-mer/)

#### Scenario: An open finding
- **WHEN** a worker's review has one finding still open
- **THEN** the merge is refused
- **AND** the refusal names the finding

#### Scenario: A check from an earlier tip
- **WHEN** a worker's only passing check was recorded at an older tip and no check run is running for the current tip
- **THEN** the merge is refused
- **AND** the refusal says the check has not passed on the merge-time tip

#### Scenario: A check run still running
- **WHEN** the only unmet condition is a check run still running for the tip
- **THEN** team_merge answers queued and merges when the run passes

#### Scenario: High-risk work without an audit
- **WHEN** a worker is review_risk high and its review links no completed audit at the same tip
- **THEN** the merge is refused

#### Scenario: An audit worker
- **WHEN** the lead asks to merge an audit worker
- **THEN** the merge is refused before any other gate
- **AND** the refusal says the audit is adjudicated on its implementation worker's review

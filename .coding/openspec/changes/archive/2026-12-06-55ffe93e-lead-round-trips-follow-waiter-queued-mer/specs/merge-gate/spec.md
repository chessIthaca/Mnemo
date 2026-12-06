## ADDED Requirements

### Requirement: Mnemo commits the lead's bookkeeping before a merge
Before merging a worker, and before creating a worker's checkout at dispatch, Mnemo SHALL commit the lead checkout's uncommitted .coding/plans, .coding/reviews and .coding/knowledge paths as 'coding: bookkeeping', and MUST NOT stage or commit any other path; it SHALL never do so on main.

**Why:** The lead was told to commit its plan bookkeeping by hand before each merge, which cost about 100 calls and commits in FactoryGame although the clean-tree check already ignores those paths; leaving them uncommitted forever was not an option either, since a dispatched worker would not see the current plan. Rejected: ignoring bookkeeping entirely (workers would miss plan updates).

#### Scenario: Only bookkeeping is dirty
- **WHEN** the lead checkout has a modified .coding/plans file and the lead calls team_merge
- **THEN** a 'coding: bookkeeping' commit precedes the merge commit

#### Scenario: Source changes stay the lead's
- **WHEN** a src file is also dirty
- **THEN** the merge is refused as before and the src file is not committed

### Requirement: A merge waiting only on a running check run or proof is queued
When team_merge would be refused only because the worker's regression proof or a Mnemo check run for its current tip is still running, Mnemo SHALL queue the merge, answer that it is queued, run it through the same merge gate when that run finishes, and report the result or the refusal as a notice; a tip change MUST drop the queued merge with a notice.

**Why:** The lead had to poll or wait and call team_merge again after every check run or proof, one round trip per merge for nothing; queuing keeps every gate (the queued merge runs the same validation) while removing the return trip. Rejected: merging without the checks (weakens the gate).

#### Scenario: Merge during a check run
- **WHEN** team_merge is called while the worker's check run is running
- **THEN** the answer says the merge is queued
- **AND** when the run passes, the worker is merged and the lead gets a notice

#### Scenario: A failed check
- **WHEN** the queued merge's check run fails
- **THEN** nothing is merged and the notice carries the refusal

## MODIFIED Requirements

### Requirement: A merge happens only on the reviewed, checked tip
`team_merge` SHALL refuse a worker unless, at the tip being merged: the worker is `in_review` and idle; the review is recorded at that tip and carries the structured evidence its lane requires; every finding is closed as fixed or `wontfix` with a written reason; at least one check is recorded and every recorded check passed at that tip; a bug fix's regression test is proven red at that tip (or the proof is waived by a resolved `wontfix` finding); and, for `review_risk: "high"`, a completed read-only audit is linked to the same tip with the lead's written adjudication. When the only unmet condition is a check run or regression proof still running for that tip, `team_merge` SHALL queue the merge instead of refusing it, as the queued-merge requirement describes. The lead's checkout SHALL be clean and the lead idle, an audit worker SHALL be refused in every state, and a remote worker whose node holds uncommitted changes SHALL be refused before the merge.

**Why:** A worker's branch is where a plan step's evidence lives, so the gate is the one place that decides the evidence is about the commit that will actually land. Every condition answers a failure that shipped before it existed. The queued exception does not weaken the gate: a queued merge runs the same validation once the run finishes, and only saves the lead a retry loop.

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

### Requirement: A conflict halts the merge and leaves nothing behind
A conflicting merge SHALL be aborted, the lead branch SHALL be left clean, and the worker SHALL move to `conflict` with the conflicting paths in its error and with its review and checks cleared, so it cannot merge again until it is re-reviewed at a new tip. A merge that fails before Git runs SHALL leave the record exactly as it was. Nothing SHALL be auto-rebased or force-resolved. The lead's own `.coding` bookkeeping commit, made before the merge attempt, SHALL stay on the lead branch when the merge conflicts.

**Why:** A conflict is a real disagreement between the two branches, and resolving it inside the merge path would land a resolution nobody reviewed. Aborting and clearing the review is the honest state: the lead branch holds nothing from the worker, only the lead's own bookkeeping committed before the attempt, and the worker has to come back through the same evidence the gate demands. A stale base is a decision for the lead, not something the merge path papers over.

#### Scenario: Two branches disagree
- **WHEN** the merge hits a conflict
- **THEN** the merge is aborted and the lead branch is clean
- **AND** the worker's status is conflict with the paths in its error

#### Scenario: Merging a conflicted worker again
- **WHEN** the lead merges a conflict worker without a new review
- **THEN** the merge is refused

## RENAMED Requirements

FROM: A conflict halts the merge and leaves nothing behind
TO: A conflict halts the merge and leaves nothing of the worker behind


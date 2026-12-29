## MODIFIED Requirements

### Requirement: Mnemo commits the lead's bookkeeping before a merge
Before merging a worker, and before creating a worker's checkout at dispatch, Mnemo SHALL commit the lead checkout's uncommitted bookkeeping (.coding/plans, .coding/reviews, .coding/knowledge, .coding/openspec, .coding/laya and the backlog) as 'coding: bookkeeping', and MUST NOT stage or commit any other path; it SHALL never do so on main. It MUST NOT add or update the temp file of an atomic write (a name ending in .tmp). When a listed path is gone by the time it is staged, Mnemo SHALL read the status again and stage what is left, with at most three attempts; any other Git error SHALL refuse the merge or dispatch with Git's own message.

**Why:** The lead was told to commit its plan bookkeeping by hand before each merge, which cost about 100 calls and commits in FactoryGame although the clean-tree check already ignores those paths; leaving them uncommitted forever was not an option either, since a dispatched worker would not see the current plan. Background writers replace these files through a temp file while the commit runs, so a path from git status can be gone before git add, and Git then stages nothing: a dispatch was refused for a file nobody needs. Rejected: ignoring bookkeeping entirely (workers would miss plan updates), matching Git's error text (it varies and can be localized) and retrying without a limit (it would hide a real fault).

**Decisions:**
- A vanished path is recognized by comparing a fresh git status with the failed list, not by the error text.
- Temp files still count as bookkeeping for the clean-lead check, so a stray one never blocks a merge.
- A temp file that was committed by accident is removed by the next bookkeeping commit once it is gone from disk.

#### Scenario: Only bookkeeping is dirty
- **WHEN** the lead checkout has a modified .coding/plans file and the lead calls team_merge
- **THEN** a 'coding: bookkeeping' commit precedes the merge commit

#### Scenario: Source changes stay the lead's
- **WHEN** a src file is also dirty
- **THEN** the merge is refused as before and the src file is not committed

#### Scenario: A temp file is being written
- **WHEN** a background writer has .coding/plans/board.json.tmp on disk while the bookkeeping is committed
- **THEN** the commit holds the other bookkeeping and not the temp file

#### Scenario: A listed path vanishes before it is staged
- **WHEN** a bookkeeping file named by git status is gone when Mnemo stages it
- **THEN** Mnemo reads the status again and commits what is left
- **AND** the merge or dispatch goes on

#### Scenario: Another Git error
- **WHEN** staging fails while every listed path is still there
- **THEN** the merge or dispatch is refused with Git's own message

### Requirement: A merge happens only on the reviewed, checked tip
`team_merge` SHALL refuse a worker unless, at the tip being merged: the worker is `in_review` and idle; the review is recorded at that tip and carries the structured evidence its lane requires; every finding is closed as fixed or `wontfix` with a written reason; at least one check is recorded and every recorded check passed at that tip; a bug fix's regression test is proven red at that tip (or the proof is waived by a resolved `wontfix` finding); and, for `review_risk: "high"`, a completed read-only audit is linked to the same tip with the lead's written adjudication. When the only unmet condition is a check run or regression proof still running for that tip, `team_merge` SHALL queue the merge instead of refusing it, as the queued-merge requirement describes. The lead's checkout SHALL be clean apart from its own bookkeeping (temp files of bookkeeping writes included) and the lead idle, an audit worker SHALL be refused in every state, and a remote worker whose node holds uncommitted changes SHALL be refused before the merge.

**Why:** A worker's branch is where a plan step's evidence lives, so the gate is the one place that decides the evidence is about the commit that will actually land. Every condition answers a failure that shipped before it existed. The queued exception does not weaken the gate: a queued merge runs the same validation once the run finishes, and only saves the lead a retry loop. Bookkeeping is no reason to refuse because Mnemo commits it itself before the merge, and a temp file it leaves out is about to be renamed away.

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

#### Scenario: A stray bookkeeping temp file
- **WHEN** the only uncommitted file in the lead checkout is .coding/backlog.tmp
- **THEN** the merge is not refused for an unclean lead checkout


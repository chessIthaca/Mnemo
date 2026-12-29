# merge-gate: text before plan 3167ffb8

### Requirement: Mnemo commits the lead's bookkeeping before a merge
Before merging a worker, and before creating a worker's checkout at dispatch, Mnemo SHALL commit the lead checkout's uncommitted bookkeeping (.coding/plans, .coding/reviews, .coding/knowledge, .coding/openspec, .coding/laya and the backlog) as 'coding: bookkeeping', and MUST NOT stage or commit any other path; it SHALL never do so on main. It MUST NOT add or update the temp file of an atomic write (a name ending in .tmp). When a listed path is gone by the time it is staged, Mnemo SHALL read the status again and stage what is left, with at most three attempts; any other Git error SHALL refuse the merge or dispatch with Git's own message.

**Why:** The lead was told to commit its plan bookkeeping by hand before each merge, which cost about 100 calls and commits in FactoryGame although the clean-tree check already ignores those paths; leaving them uncommitted forever was not an option either, since a dispatched worker would not see the current plan. Background writers replace these files through a temp file while the commit runs, so a path from git status can be gone before git add, and Git then stages nothing: a dispatch was refused for a file nobody needs. Rejected: ignoring bookkeeping entirely (workers would miss plan updates), matching Git's error text (it varies and can be localized) and retrying without a limit (it would hide a real fault).

**Decisions:**
- A vanished path is recognized by comparing a fresh git status with the failed list, not by the error text.
- Temp files still count as bookkeeping for the clean-lead check, so a stray one never blocks a merge.
- A temp file that was committed by accident is removed by the next bookkeeping commit once it is gone from disk.

**History:**
- 2026-12-06 · added · plan 55ffe93e "Lead round trips: follow waiter, queued merges, self-registering agents, auto bookkeeping, team_integrate at the moment of need, short replies" · Mnemo commits .coding bookkeeping itself before merge and dispatch. · [change](../../changes/archive/2026-12-06-55ffe93e-lead-round-trips-follow-waiter-queued-mer/)
- 2026-12-29 · modified · plan 3e5baae1 "Bookkeeping commit survives a path that vanishes between status and stage" · temp files are left out and a path that vanishes before staging is retried instead of refusing the merge or dispatch · [change](../../changes/archive/2026-12-29-3e5baae1-bookkeeping-commit-survives-a-path-that-v/)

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

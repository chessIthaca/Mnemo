## MODIFIED Requirements

### Requirement: Mnemo commits the lead's bookkeeping before a merge
Before merging a worker, and before creating a worker's checkout at dispatch, Mnemo SHALL commit the lead checkout's uncommitted bookkeeping (.coding/plans, .coding/reviews, .coding/knowledge, .coding/openspec, .coding/laya and the backlog) as 'coding: bookkeeping', whether a change is staged or not, and MUST NOT stage or commit any other path; it SHALL never do so on main. The commit SHALL name exactly the bookkeeping paths, so that every other change the lead has staged stays staged as it was. It MUST NOT add or update the temp file of an atomic write (a name ending in .tmp), and it MUST NOT put back a bookkeeping file the lead has removed from the index and Git now ignores. When a listed path is gone by the time it is staged, Mnemo SHALL read the status again and stage what is left, with at most three attempts; any other Git error SHALL refuse the merge or dispatch with Git's own message. While a merge is in progress in the lead checkout, dirty bookkeeping SHALL refuse the dispatch before anything is staged, with a message that names the unfinished merge.

**Why:** The lead was told to commit its plan bookkeeping by hand before each merge, which cost about 100 calls and commits in FactoryGame although the clean-tree check already ignores those paths; leaving them uncommitted forever was not an option either, since a dispatched worker would not see the current plan. Background writers replace these files through a temp file while the commit runs, so a path from git status can be gone before git add, and Git then stages nothing: a dispatch was refused for a file nobody needs. A plain commit takes the whole index, so the lead's own staged work landed in a bookkeeping commit, and git add on a deletion that is already staged fails every time, which refused every dispatch and merge until the lead cleaned up by hand. Rejected: ignoring bookkeeping entirely (workers would miss plan updates), matching Git's error text (it varies and can be localized), retrying without a limit (it would hide a real fault), and unstaging and restaging the lead's files around the commit (a file staged and then edited would lose its staged version).

**Decisions:**
- A vanished path is recognized by comparing a fresh git status with the failed list, not by the error text.
- Temp files still count as bookkeeping for the clean-lead check, so a stray one never blocks a merge.
- A temp file that was committed by accident is removed by the next bookkeeping commit once it is gone from disk.
- The commit is made by path; a path that is already fully staged is never staged again.
- Git cannot commit by path during a merge, and a plain commit would conclude the lead's merge under the bookkeeping message, so an unfinished merge refuses the dispatch.

#### Scenario: Only bookkeeping is dirty
- **WHEN** the lead checkout has a modified .coding/plans file and the lead calls team_merge
- **THEN** a 'coding: bookkeeping' commit precedes the merge commit

#### Scenario: Source changes stay the lead's
- **WHEN** a src file is also dirty
- **THEN** the merge is refused as before and the src file is not committed

#### Scenario: A staged source file at dispatch
- **WHEN** the lead has staged a src file and a plan file is dirty when a worker is dispatched
- **THEN** the 'coding: bookkeeping' commit holds the plan file and not the src file
- **AND** the src file is still staged

#### Scenario: A deletion that is already staged
- **WHEN** a bookkeeping file was removed with git rm before a dispatch or merge
- **THEN** the 'coding: bookkeeping' commit holds the deletion and the dispatch or merge goes on

#### Scenario: A merge is in progress
- **WHEN** a merge is unfinished in the lead checkout and bookkeeping is dirty when a worker is dispatched
- **THEN** the dispatch is refused with a message that names the merge, and nothing is staged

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


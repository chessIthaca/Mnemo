# Plan: Bookkeeping commit survives a path that vanishes between status and stage

## Goal
commit_lead_bookkeeping never stages the temp files of atomic writes and no longer refuses a team_dispatch or team_merge because a listed path disappeared between `git status` and `git add`; every other Git error still surfaces unchanged.

## Kind
bug_fixing

## Context
**Why.** `commit_lead_bookkeeping` (`src-tauri/src/mnemo2/phase3.rs`, about line 659) reads `git status`, keeps the bookkeeping paths and passes exactly those paths to `git add --`. Between the two calls a background writer can rename its temp file away, and `git add` then fails as a whole. The callers `src-tauri/src/mnemo2/team/spawn.rs` (about line 432) and `src-tauri/src/mnemo2/team/merge.rs` (about line 480) turn that into a refused dispatch or merge.

**Which temp files.** Every atomic writer under the bookkeeping prefixes names its temp file `<something>.tmp`: `.coding/knowledge/INDEX.md.tmp` (`src/memory/knowledge_index.rs`, `regenerate`), `.coding/plans/board.json.tmp` (`src/app/plan_board.rs`, `save_board`), `.coding/laya/*.tmp` (`src-tauri/src/mnemo2/laya_learnings.rs`, `write_atomic`) and `.coding/backlog.tmp` (`src/app/backlog.rs`). Only INDEX.md* is gitignored in Mnemo's own repository; board.json.tmp, the laya temp and backlog.tmp are not ignored anywhere, so real projects can hit this race too. The `.{name}.tmp-<pid>-<uuid>` names in `src/memory/knowledge.rs` belong to the machine-wide store in `~/.mnemo/knowledge`, never to a lead checkout: out of scope.

**Facts checked against real git 2.56.** `git add -- existing missing` exits 128 and stages NOTHING. `git add -- <tracked file deleted from disk>` exits 0 and stages the deletion.

**Decisions.**
- Detect "a listed path is gone" by reading the status again and comparing, never by parsing Git's message: Git has more than one text for it (the pathspec error, and "unable to index file" when the file vanishes later inside `git add`) and the text can be localized.
- At most three `stage` calls in total. Rejected: retrying without a limit, and swallowing the error.
- `is_lead_bookkeeping` stays true for temp files, so `require_clean_lead` and the check runs keep tolerating a stray one. The existing test `a_dirty_backlog_alone_keeps_the_lead_clean` pins that and must stay unchanged.
- A temp file an earlier version committed by accident and that is now gone from disk is still removed by the bookkeeping commit, as today; otherwise the lead checkout would show a deletion forever.
- The mock git must behave like real git here (standing project decision: a live git workflow fix also extends FakeGit). FakeGit's `stage` today stages the paths before the unknown one and then fails; real git stages nothing.

**Regression test.** `a_vanished_bookkeeping_path_does_not_fail_the_commit` in the inline test module of `src-tauri/src/mnemo2/phase3.rs`. FakeGit removes an untracked bookkeeping file from disk just before the first `stage` call answers. Without the fix the function returns "git add -- ... failed: fatal: pathspec '.coding/reviews/draft.md' did not match any files" and the test fails. No sleeps, threads or timing.

**Verify.** From the checkout root: `cargo test -p mnemo-app --features mnemo2 --lib mnemo2::phase3`, `cargo test -p mnemo-app --features mnemo2 --lib mnemo2::git_fake`, then the worker checks in `.coding/checks.toml`: `cargo test --workspace --no-fail-fast` and `cargo clippy --workspace --all-targets`.

## Acceptance scenarios
- A bookkeeping file that disappears between git status and git add does not fail commit_lead_bookkeeping; the rest of the bookkeeping is committed.
- Untracked *.tmp files under the bookkeeping prefixes and .coding/backlog.tmp are never part of the 'coding: bookkeeping' commit, and require_clean_lead still accepts them.
- A stage error with every listed path still present is returned word for word after one attempt; paths that keep vanishing stop after three attempts.
- FakeGit and real git agree that staging a known path together with an unknown one fails and stages nothing.

## Spec changes

### merge-gate

#### MODIFIED Requirements

##### Requirement: Mnemo commits the lead's bookkeeping before a merge
Before merging a worker, and before creating a worker's checkout at dispatch, Mnemo SHALL commit the lead checkout's uncommitted bookkeeping (.coding/plans, .coding/reviews, .coding/knowledge, .coding/openspec, .coding/laya and the backlog) as 'coding: bookkeeping', and MUST NOT stage or commit any other path; it SHALL never do so on main. It MUST NOT add or update the temp file of an atomic write (a name ending in .tmp). When a listed path is gone by the time it is staged, Mnemo SHALL read the status again and stage what is left, with at most three attempts; any other Git error SHALL refuse the merge or dispatch with Git's own message.

**Why:** The lead was told to commit its plan bookkeeping by hand before each merge, which cost about 100 calls and commits in FactoryGame although the clean-tree check already ignores those paths; leaving them uncommitted forever was not an option either, since a dispatched worker would not see the current plan. Background writers replace these files through a temp file while the commit runs, so a path from git status can be gone before git add, and Git then stages nothing: a dispatch was refused for a file nobody needs. Rejected: ignoring bookkeeping entirely (workers would miss plan updates), matching Git's error text (it varies and can be localized) and retrying without a limit (it would hide a real fault).

**Decisions:**
- A vanished path is recognized by comparing a fresh git status with the failed list, not by the error text.
- Temp files still count as bookkeeping for the clean-lead check, so a stray one never blocks a merge.
- A temp file that was committed by accident is removed by the next bookkeeping commit once it is gone from disk.

###### Scenario: Only bookkeeping is dirty
- **WHEN** the lead checkout has a modified .coding/plans file and the lead calls team_merge
- **THEN** a 'coding: bookkeeping' commit precedes the merge commit

###### Scenario: Source changes stay the lead's
- **WHEN** a src file is also dirty
- **THEN** the merge is refused as before and the src file is not committed

###### Scenario: A temp file is being written
- **WHEN** a background writer has .coding/plans/board.json.tmp on disk while the bookkeeping is committed
- **THEN** the commit holds the other bookkeeping and not the temp file

###### Scenario: A listed path vanishes before it is staged
- **WHEN** a bookkeeping file named by git status is gone when Mnemo stages it
- **THEN** Mnemo reads the status again and commits what is left
- **AND** the merge or dispatch goes on

###### Scenario: Another Git error
- **WHEN** staging fails while every listed path is still there
- **THEN** the merge or dispatch is refused with Git's own message

### merge-gate

#### MODIFIED Requirements

##### Requirement: A merge happens only on the reviewed, checked tip
`team_merge` SHALL refuse a worker unless, at the tip being merged: the worker is `in_review` and idle; the review is recorded at that tip and carries the structured evidence its lane requires; every finding is closed as fixed or `wontfix` with a written reason; at least one check is recorded and every recorded check passed at that tip; a bug fix's regression test is proven red at that tip (or the proof is waived by a resolved `wontfix` finding); and, for `review_risk: "high"`, a completed read-only audit is linked to the same tip with the lead's written adjudication. When the only unmet condition is a check run or regression proof still running for that tip, `team_merge` SHALL queue the merge instead of refusing it, as the queued-merge requirement describes. The lead's checkout SHALL be clean apart from its own bookkeeping (temp files of bookkeeping writes included) and the lead idle, an audit worker SHALL be refused in every state, and a remote worker whose node holds uncommitted changes SHALL be refused before the merge.

**Why:** A worker's branch is where a plan step's evidence lives, so the gate is the one place that decides the evidence is about the commit that will actually land. Every condition answers a failure that shipped before it existed. The queued exception does not weaken the gate: a queued merge runs the same validation once the run finishes, and only saves the lead a retry loop. Bookkeeping is no reason to refuse because Mnemo commits it itself before the merge, and a temp file it leaves out is about to be renamed away.

###### Scenario: An open finding
- **WHEN** a worker's review has one finding still open
- **THEN** the merge is refused
- **AND** the refusal names the finding

###### Scenario: A check from an earlier tip
- **WHEN** a worker's only passing check was recorded at an older tip and no check run is running for the current tip
- **THEN** the merge is refused
- **AND** the refusal says the check has not passed on the merge-time tip

###### Scenario: A check run still running
- **WHEN** the only unmet condition is a check run still running for the tip
- **THEN** team_merge answers queued and merges when the run passes

###### Scenario: High-risk work without an audit
- **WHEN** a worker is review_risk high and its review links no completed audit at the same tip
- **THEN** the merge is refused

###### Scenario: An audit worker
- **WHEN** the lead asks to merge an audit worker
- **THEN** the merge is refused before any other gate
- **AND** the refusal says the audit is adjudicated on its implementation worker's review

###### Scenario: A stray bookkeeping temp file
- **WHEN** the only uncommitted file in the lead checkout is .coding/backlog.tmp
- **THEN** the merge is not refused for an unclean lead checkout

## Steps
- [x] 1. **Leave temp files out, retry when a listed path vanished, and make FakeGit's stage all-or-nothing** **Intent.** After this step `commit_lead_bookkeeping` commits the bookkeeping that is really there, whatever a background writer renames or deletes between its `git status` and its `git add`. **Files.** `src-tauri/src/mnemo2/phase3.rs` (the function and its tests), `src-tauri/src/mnemo2/git_fake/mod.rs` (the fake's `stage` and one new helper), `src-tauri/src/mnemo2/git_fake/contract_tests.rs` (the contract). Nothing else. **Contract, `src-tauri/src/mnemo2/phase3.rs`.** The public signature `commit_lead_bookkeeping(git: &dyn Git, root: &Path) -> Result<Option<String>, String>` stays. New private items: a const `LEAD_BOOKKEEPING_STAGE_ATTEMPTS: usize = 3` and a private async helper that reads the status and returns the bookkeeping paths to commit, used for the first read and for every re-read. Update the doc comment of `commit_lead_bookkeeping` to say both new rules and why. **Rules for the path list.** 1. A status entry counts, as today, only when its path and its rename source (if any) are both `is_lead_bookkeeping`. 2. A path ending in `.tmp` is left out, unless the entry is a deletion in the working tree (`StatusEntry.code` ends with `D`): then it is kept, so a temp file committed by accident is removed. `status_entries` drops the code, so read `git.status(root, Untracked::All)` directly in the helper; do not change `status_entries` or its other callers. 3. `is_lead_bookkeeping`, `LEAD_BOOKKEEPING_PREFIXES` and `require_clean_lead` do not change. **Rules for staging.** 1. An empty list returns `Ok(None)`, on the first read and after a re-read. NEVER call `stage` with an empty slice: that means `git add -A` and would stage the lead's source files. 2. `stage` succeeds: commit as today. 3. `stage` fails: read the list again. If at least one path of the failed list is missing from the new list, try again with the new list. If every path is still listed, return the stage error unchanged (the same string as today, from `GitError` to `String`). 4. If the re-read itself fails, return the stage error, not the status error. 5. The third failing `stage` returns its error without another re-read. 6. The branch checks before it (no branch, `main`) and the commit call stay as they are. **Contract, `src-tauri/src/mnemo2/git_fake/mod.rs`.** - `FakeState::stage` becomes all-or-nothing: when any pathspec fails, the index is exactly what it was before the call (build the new index aside and put it in place on success). Its error texts and exit codes stay. - New helper beside `commit_files_before`, built on `before_call`: `pub(crate) fn remove_files_before(&self, op: &'static str, nth: usize, checkout: &Path, paths: &[&str])`. It deletes those repo-relative files from `checkout`'s disk just before the `nth` call of `op` under `checkout` answers: a background writer renaming its temp file away between two calls. **Tests in the inline test module of `src-tauri/src/mnemo2/phase3.rs`**, each wrapped in `within_budget` with `TestGit::fake()` on branch `wt/lead` like the neighbours, comparing committed paths with `diff_names(<tip before>, <new commit>)`: 1. `a_vanished_bookkeeping_path_does_not_fail_the_commit` (THE regression test; write it first and see it fail on today's code with the pathspec error): a modified `.coding/plans/p.md` and an untracked `.coding/reviews/draft.md` that is removed before the first `stage`. The commit is made, holds exactly `.coding/plans/p.md`, `stage` was called twice, and the status is clean. 2. `a_bookkeeping_commit_with_nothing_left_is_skipped`: only the untracked draft is dirty and it vanishes before the first `stage`, while a modified `README.md` is also dirty. The result is `Ok(None)`, the tip did not move, `stage` was called once and README.md is still unstaged (` M`). 3. `atomic_write_temp_files_stay_out_of_the_bookkeeping_commit`: a modified plan plus untracked `.coding/plans/board.json.tmp`, `.coding/knowledge/INDEX.md.tmp`, `.coding/laya/dispatch_routing.jsonl.tmp` and `.coding/backlog.tmp`. The commit holds exactly the plan and the four temp files are still untracked. A second call, with only the temp files dirty, returns `Ok(None)` and never calls `stage` again. 4. `a_committed_temp_file_that_is_gone_is_removed`: the seed commit holds `.coding/plans/board.json.tmp`. Modified on disk: `Ok(None)`. Deleted from disk: a commit is made that holds exactly that path, and the status is clean. 5. `other_stage_errors_surface_unchanged`: `fail_next("stage", ...)` with a `GitError::Failed` whose stderr is an index.lock message. The returned string equals that error's `to_string()`, `stage` was called once, the tip did not move. 6. `bookkeeping_paths_that_keep_vanishing_stop_after_three_attempts`: a modified plan and untracked drafts 1 to 4, where draft N is removed before `stage` call N for N = 1, 2, 3. The error names draft 3, `stage` was called exactly 3 times, the tip did not move and nothing is staged. **Contract test.** Extend the scenario `stage_unstage_commit` in `src-tauri/src/mnemo2/git_fake/contract_tests.rs` at its end: change a tracked file, `stage` it together with a path that never existed (`Failed`), and record the status, which must show the change still unstaged on real git and on the fake. Then delete a tracked file from disk and `stage` it by name (`Ok`), and record the status. **Traps.** - The regression proof reverses the production hunks of `src-tauri/src/mnemo2/phase3.rs` and recompiles the test module. The tests must therefore not name any new production item: write the literal 3, not the const, and do not call the new helper function directly. - Keep `remove_files_before` below the `#[cfg(test)] mod contract_tests;` line near the top of `src-tauri/src/mnemo2/git_fake/mod.rs` (any place in the impl is). - Hooks count from the moment they are added: `nth` 1, 2 and 3 added together before the call mean the first, second and third `stage`. - No sleeps, threads or timing in the tests. **Done.** The six tests and the contract test pass, the regression test was seen failing without the production change, `cargo test --workspace --no-fail-fast` and `cargo clippy --workspace --all-targets` pass with no new warning, everything is committed on the worker branch. **Don't touch.** `src-tauri/src/mnemo2/team/spawn.rs`, `src-tauri/src/mnemo2/team/merge.rs`, the writers of the temp files, `.gitignore`, anything under `.coding/`.

## Bug
team_dispatch and team_merge can be refused with "could not commit the lead's bookkeeping: git add -- .coding/knowledge/.migration-authored-v1 .coding/knowledge/INDEX.md.tmp failed: fatal: pathspec '.coding/knowledge/INDEX.md.tmp' did not match any files". Seen on GitHub ci run 52591080019 attempt 1, where mnemo2::runtime::tests::dispatch_by_tier_resolves_first_model_and_lists_tiers failed.

## Regression test
a_vanished_bookkeeping_path_does_not_fail_the_commit

## Decisions
- 2026-12-29: no spec impact: src-tauri/src/mnemo2/phase3.rs is governed by review-findings, but only its lead bookkeeping commit changes; how reviews are recorded and findings tracked is untouched. The changed behaviour is specified by the merge-gate delta.
- 2026-12-29: spec drift d1 waived: No contradiction: the quoted rule is about the lead branch and the aborted merge, so nothing of the worker stays on it. An untracked bookkeeping temp file is not on the branch and was already tolerated in the lead checkout before this change.

## Progress
- 2026-12-29 step 1 done: step 1 merged: bookkeepRace1 (bookkeepRace1) on deepseek-flash, merge commit 93045475; review: Step 1 is done as specified at 03dfa763. commit_lead_bookkeeping leaves .tmp files out (except a working-tree deletion of a committed one), re-reads the status when a listed path vanished before staging, stops after three stage calls and returns every other Git error unchanged. FakeGit's stage is all-or-nothing like real git, pinned by the contract test on both. No findings.
- 2026-12-29 lead check passed at 93045475 with 1 merge(s) of this plan in it
- 2026-12-29 closing verification recorded: On the merged tree 93045475, in a scratch clone with real git 2.56: a thread kept replacing board.json and INDEX.md through their .tmp files while commit_lead_bookkeeping ran 100 times. The previous c…

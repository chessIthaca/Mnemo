commit_lead_bookkeeping never stages the temp files of atomic writes and no longer refuses a team_dispatch or team_merge because a listed path disappeared between `git status` and `git add`; every other Git error still surfaces unchanged.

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

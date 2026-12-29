`commit_lead_bookkeeping` commits exactly the lead's bookkeeping paths: a deletion that is already staged no longer refuses every dispatch and merge, and a source file the lead has staged never ends up in a `coding: bookkeeping` commit.

**Why.** `commit_lead_bookkeeping` (`src-tauri/src/mnemo2/phase3.rs`, about line 672) reads `git status`, runs `git add -- <bookkeeping paths>` and then a plain `git commit -m "coding: bookkeeping"`. Its callers are `src-tauri/src/mnemo2/team/spawn.rs` (about line 432, before a worker's checkout is created) and `src-tauri/src/mnemo2/team/merge.rs` (about line 480, before a merge). Two defects:

1. **A staged deletion refuses every dispatch and merge.** After `git rm .coding/plans/x.md` the path is in neither the index nor the working tree, so `git add -- .coding/plans/x.md` always fails with exit 128, "pathspec ... did not match any files". The path is still in the fresh status, so the retry rule rightly calls the error real and the function returns it, every time.
2. **Staged source files are swept in.** A plain `git commit` commits the whole index. At dispatch nothing checks that the rest of the lead checkout is clean, so a source file the lead has staged lands in the `coding: bookkeeping` commit. (At merge `require_clean_lead` refuses earlier.)

**Facts checked by the lead against real git 2.56 (Windows).**
- `git add -- <staged deletion>` exits 128. `git commit -m m -- <staged deletion>` exits 0 and commits the deletion.
- `git commit -m m -- <paths>` commits the working-tree state of exactly those paths. Every other staged change stays staged, including a file that is staged and edited again (`MM`).
- Committing only the new path of a staged rename leaves the old path's deletion staged. Naming both paths commits the whole rename.
- A path that is staged as new and then deleted from disk (`AD`): `git add` exits 0 and drops it from the index; a commit by that path then fails with "did not match any file(s) known to git".
- `git rm --cached` on an unchanged file gives `D ` plus `??` for the same path. `git add` puts it back, the tree equals HEAD again, and any commit then fails with "nothing to commit".
- `git rm --cached` on a file that is now ignored gives `D ` alone, with the file still on disk. A commit by path would read the file from disk and put it back.
- A commit by path fails during a merge: "fatal: cannot do a partial commit during a merge.", exit 128.
- A failed commit by path leaves the index and HEAD as they were.

**Decisions.**
- The bookkeeping commit is made by path (`git commit -m <message> -- <paths>`), through a new `Git::commit_paths`. Rejected: unstaging the lead's files and staging them again (a file staged and then edited would lose its staged version), a temporary index with `commit-tree` (it skips hooks and signing), and refusing to dispatch while a source file is staged (the lead's staged work is none of Mnemo's business).
- Two steps, because Mnemo's regression proof reverses the source hunks of the fix and runs the test again: with the new trait method in the same change, the tests would not compile without it and the proof could not decide.
- The mock git must behave like real git (standing project decision: a live git workflow fix also extends FakeGit), pinned by a contract test that runs on both.
- During an unfinished merge the function refuses before it touches the index. Today it would stage the files and conclude the user's merge under the name `coding: bookkeeping`.

**Verify.** From the checkout root: `cargo test -p mnemo-app --features mnemo2 --lib mnemo2::phase3`, `cargo test -p mnemo-app --features mnemo2 --lib mnemo2::git_fake`, then the worker checks in `.coding/checks.toml`: `cargo test --workspace --no-fail-fast` and `cargo clippy --workspace --all-targets`.

**Regression tests.** Both in the inline test module of `src-tauri/src/mnemo2/phase3.rs`, on `TestGit::fake()`: `a_staged_source_file_stays_out_of_the_bookkeeping_commit` (without the fix the commit holds `src/lib.rs`, so the assertion on the committed paths fails) and `a_staged_bookkeeping_deletion_is_committed` (without the fix the function returns "fatal: pathspec '.coding/plans/old.md' did not match any files").

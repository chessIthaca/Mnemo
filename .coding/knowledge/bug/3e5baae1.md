+++
title = "Bookkeeping commit survives a path that vanishes between status and stage"
created = "2026-12-29"
commit = "cc8ea1529112e301f5ce8a15f03d29f48409fbc1"
+++

Symptom: team_dispatch and team_merge can be refused with "could not commit the lead's bookkeeping: git add -- .coding/knowledge/.migration-authored-v1 .coding/knowledge/INDEX.md.tmp failed: fatal: pathspec '.coding/knowledge/INDEX.md.tmp' did not match any files". Seen on GitHub ci run 52591080019 attempt 1, where mnemo2::runtime::tests::dispatch_by_tier_resolves_first_model_and_lists_tiers failed. · regression test: a_vanished_bookkeeping_path_does_not_fail_the_commit

Root cause: commit_lead_bookkeeping (src-tauri/src/mnemo2/phase3.rs) lists paths from git status and passes exactly those to git add. A background writer that replaces a file through <name>.tmp (board.json, INDEX.md, the laya logs, the backlog) can rename the temp away in between, and git add then stages nothing at all. The same window also committed temp files. Git has two texts for it: "pathspec ... did not match any files" and "unable to index file ... adding/updating files failed", so never match on the text.

Fix: .tmp paths are left out (except the working-tree deletion of a committed one); when staging fails and a fresh status no longer lists one of the paths, stage what is left, three attempts at most; any other error is returned unchanged. FakeGit's stage is now all-or-nothing like real git, and FakeGit::remove_files_before scripts a vanishing file in tests.

Full record for plan 3e5baae1 (see .coding/plans/3e5baae1.md for the plan file).

regression test: a_vanished_bookkeeping_path_does_not_fail_the_commit · path .coding/plans/3e5baae1.md · branch wt/mnemo @ cc8ea152 (unmerged — exists only on this branch)

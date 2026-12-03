+++
title = "team tests are searchable again: team/tests.rs is split into topic files under 1 MB"
supersedes = "2026-12-03-repo-search-skips-src-tauri-src-mnemo2-team-test"
created = "2026-12-03"
evidence = "search for `fn merge_tip_pins_the_reviewed_commit_after_the_branch_advances` returns src-tauri/src/mnemo2/team/tests/pool_tests.rs:976 after the split merged (2026-12-03)."
+++

The 1.2 MB src-tauri/src/mnemo2/team/tests.rs, which search and search_read skipped, is now a ~2.2k-line hub plus 17 topic files in src-tauri/src/mnemo2/team/tests/<topic>_tests.rs, each under 140 KB. Use Mnemo's search for team tests; the git grep workaround is no longer needed. Layout details are in "HOW: Mnemo2 team tests live in src-tauri/src/mnemo2/team/tests/<topic>_tests.rs".

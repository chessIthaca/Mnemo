+++
title = "the search tool finds team tests in team/tests/<topic>_tests.rs"
supersedes = "2026-12-02-the-search-tool-silently-skips-src-tauri-src-mne"
created = "2026-12-03"
evidence = "search for a pool test name returns team/tests/pool_tests.rs:976 after the split merged (2026-12-03)."
+++

The skip described earlier came from the 29k-line team/tests.rs being over search's 1 MB cap. That file is now split into a hub plus 17 topic files under src-tauri/src/mnemo2/team/tests/, all well under the cap, so search and search_read find team tests directly. Layout: "HOW: Mnemo2 team tests live in src-tauri/src/mnemo2/team/tests/<topic>_tests.rs".

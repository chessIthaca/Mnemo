+++
title = "the search tool silently skips src-tauri/src/mnemo2/team/tests.rs (29k lines)"
created = "2026-12-02"
evidence = "2027 session: `search pattern=\"wait_laya_label\" glob=\"src-tauri/src/**/*.rs\"` returned 0 matches while `Select-String` found 16; `read_files` shows the file at 29k lines."
status = "superseded"
+++

Mnemo's `search`/`search_read` tools do not index `src-tauri/src/mnemo2/team/tests.rs` — the file is ~29k lines and the walker skips it without a note, so a pattern search returns "no matches" even for text that is there (`wait_laya_label`, `high_risk`). Use a case-sensitive `Select-String -Path src-tauri/src/mnemo2/team/tests.rs -Pattern '<exact>'` for exact-string location, or `read_files` with a line range, then edit with a read-receipt cite. The rest of `src-tauri/src/**/*.rs` is indexed normally.

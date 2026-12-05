+++
title = "repo search skips src-tauri/src/mnemo2/team/tests.rs (1.2 MB) — use git grep for renames there"
created = "2026-12-03"
evidence = "Verified in a worker checkout: `search apply_routing_settings` over **/*.rs returned 3 matches, all in laya_settings.rs, while team/tests.rs:8538 referenced it; `cargo test -p mnemo-app --features mnemo2 --lib` then failed with E0433 at team/tests.rs:8538. File length from `(Get-Item src-tauri/src/mnemo2/team/tests.rs).Length` = 1218204."
status = "superseded"
+++

`search` / `search_read` (engine: walk) silently skip `src-tauri/src/mnemo2/team/tests.rs` (1,218,204 bytes, 29,045 lines). A glob naming it (`**/team/tests.rs`) answers "the glob matched no files", and a repo-wide symbol search returns matches from every other file — so a rename that `search` calls clean can still fail `cargo check` on a reference inside this one. Read it line-targeted with `read_files <path>:<start>+<count>` (start from the compiler error) and verify renames in it with `git grep -n "<symbol>" -- src-tauri/src/mnemo2/team/tests.rs`, which does see the file.

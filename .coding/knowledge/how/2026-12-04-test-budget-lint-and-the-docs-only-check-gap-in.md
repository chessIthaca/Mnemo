+++
title = "test_budget lint and the docs-only check gap in mnemo2 tests"
created = "2026-12-04"
evidence = "src-tauri/src/mnemo2/test_budget.rs lint; a review round on the backfill step failed only on a wrapped within_budget name."
+++

Every async test in src-tauri/src/mnemo2/team and the runtime modules must open with `within_budget("<test name>"` or `crate::mnemo2::test_budget::within_budget("<test name>"`, with the name string on the SAME line as the call. rustfmt wrapping the name onto the next line fails the lint test even though the code is unchanged. Close with `})` then `.await;`. Brief workers on this explicitly. Separately: Mnemo skips all checks for a Markdown-only diff, even though skill files under mnemo2/plugin/** are covered by a cargo test (plugin_skills_and_instructions_name_only_listed_tools). Run it by hand with `cargo test -p mnemo-app --features mnemo2 --lib plugin_skills_and_instructions_name_only_listed_tools`. Without `--features mnemo2` it silently runs 0 tests.

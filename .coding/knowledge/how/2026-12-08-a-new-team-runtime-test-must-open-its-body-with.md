+++
title = "a new team/runtime test must open its body with the one-line within_budget wrapper"
created = "2026-12-08"
evidence = "test:mnemo2::test_budget::every_team_and_runtime_test_runs_within_the_budget; scanner: src-tauri/src/mnemo2/test_budget.rs:135-145 and :185"
sources = ["file:src-tauri/src/mnemo2/test_budget.rs:100", "test:mnemo2::test_budget::every_team_and_runtime_test_runs_within_the_budget", "commit:3ddaac29"]
commit = "add3f0f657a69441c2a6bc2cf1325d4c43bb1479"
+++

`mnemo2::test_budget::every_team_and_runtime_test_runs_within_the_budget` scans src-tauri/src/mnemo2/{team,runtime}/**/*.rs line by line: after the `fn` line's first `{`, the body text must start with `within_budget("` / `within_budget_sync("` / the `crate::mnemo2::test_budget::`-qualified forms, immediately followed by the test's own name and a `"`. A wrapper call broken across lines (name on the next line) is NOT recognised and the policy test fails with "<n> tests do not wrap their body". Write `crate::mnemo2::test_budget::within_budget_sync("the_name", move || {` on one line. `#[ignore ...]` tests are skipped by the scan, so real-git-tier tests need no wrapper.

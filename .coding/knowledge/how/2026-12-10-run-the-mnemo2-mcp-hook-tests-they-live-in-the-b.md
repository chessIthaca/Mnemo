+++
title = "run the mnemo2-mcp hook tests — they live in the bin target, not a lib"
created = "2026-12-10"
evidence = "RED/GREEN run 2026-12-10 for plan a9b243e5: `cargo test -p mnemo2-app --lib` → \"no library targets found\"; `--bin mnemo2-mcp -- --list` lists hooks::tests::...; all 59 hooks::tests passed with the fix."
sources = ["file:src-tauri/mnemo2-app/src/mnemo2_mcp.rs:26", "file:src-tauri/mnemo2-app/src/mnemo2_mcp/hooks_tests.rs", "commit:ba3e67d5", "plan:a9b243e5"]
commit = "988cac6793397722b81e2a8d3832ec87ed4e86d9"
+++

`cargo test -p mnemo2-app --lib ...` fails with "no library targets found in package `mnemo2-app`": `src-tauri/mnemo2-app` has no lib target. The waiter/hook code is modules of the `mnemo2-mcp` binary (`src/mnemo2_mcp.rs` includes `mnemo2_mcp/hooks.rs` and `mnemo2_mcp/hooks_tests.rs` via `#[path]`), and the test module is declared as `mod tests`, so the filter is `hooks::tests::`, not `mnemo2_mcp::hooks_tests::`. Working commands: `cargo test -p mnemo2-app --bin mnemo2-mcp hooks::tests::<name>` and `cargo test -p mnemo2-app --bin mnemo2-mcp -- --list` to list names (e.g. hooks::tests::the_waiter_recovers_a_missed_checks_notice).

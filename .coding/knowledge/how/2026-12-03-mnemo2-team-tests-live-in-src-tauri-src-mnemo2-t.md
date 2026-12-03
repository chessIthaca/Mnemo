+++
title = "Mnemo2 team tests live in src-tauri/src/mnemo2/team/tests/<topic>_tests.rs"
created = "2026-12-03"
evidence = "cargo test -p mnemo-app --lib --features mnemo2 mnemo2::team::tests -- --list listed 535 tests before and after the split (identical last-segment multiset); `search` for porcelain_worktree_paths_are_nul_delimited_and_fail_closed returns src-tauri/src/mnemo2/team/tests/deletion_tests.rs:1166; tests/boundary.rs and tests/integration/policy.rs pass."
+++

`src-tauri/src/mnemo2/team/tests.rs` is now a small hub (~2.2k lines): the original imports, `tiers_dto!`, every helper shared by more than one topic file, and the child declarations. The ~535 team tests live in `src-tauri/src/mnemo2/team/tests/<topic>_tests.rs` (ledger, check_record, deletion, review_gate, nudge, routing, fix_round, pool, proof, agent_tier, check_run, merge_train, agent_watch, agent_dispatch, remote, audit_agent, finish) — all under 2,700 lines, so the search tool indexes them.

Rules that keep the layout working: `tiers_dto!` must stay above every child `mod` declaration (macro_rules scope is textual); a child is declared in the hub as `#[cfg(test)]` + `#[path = "tests/<topic>_tests.rs"]` + `mod <topic>_tests;` (tests/boundary.rs requires the literal cfg(test) line above a `*_tests.rs` declaration); a child starts with a one-line `//!` header plus `use super::*;`, which re-exposes the hub's private imports, helpers and the macro; a helper used by two topic files belongs in the hub, not duplicated. `include_str!`/`include_bytes!` paths are relative to the containing file, so a test using one cannot move one directory deeper without editing the literal. `tests/integration/policy.rs` WINDOWS_CFG_FILES lists every file with a `cfg(windows)` line, hub and children included.

# Plan: Split team/tests.rs (1.2 MB) into topic test files

## Goal
src-tauri/src/mnemo2/team/tests.rs (29,045 lines, 1.2 MB, about 535 tests) becomes a small hub plus about 16 topic files under src-tauri/src/mnemo2/team/tests/, none over 4,000 lines. Every test keeps its name and its body unchanged.

## Kind
implementation

## Context
WHY: team/tests.rs is the only source file over 1 MB. Mnemo's search tool has skipped it (plan f62b8b5b fixes the skip separately), bug plans whose regression test lived there could not close (bug 3f0ed9d9), and at 29k lines nobody can find a test by topic. Its sections are ordered by when a plan added them, not by the code they test.

THIS IS A PURE MOVE. No test body, test name, helper body, assertion, attribute or import meaning changes. The only new lines are module declarations, `use super::*;` lines and a one-line `//!` doc at the top of each new file. Nothing in production code changes except the one-line note below for policy.rs.

LAYOUT (decided):
- src-tauri/src/mnemo2/team.rs keeps `#[cfg(test)] #[path = "team/tests.rs"] mod tests;` unchanged.
- src-tauri/src/mnemo2/team/tests.rs stays the hub: its current imports (lines 1-48), the `tiers_dto!` macro (line 50, it must stay ABOVE every child `mod` declaration, because macro_rules scope is textual), every helper that more than one topic file uses, and then the child module declarations. The hub keeps the name tests.rs because tests/boundary.rs `is_test_source` and tests/integration/policy.rs `is_test_file` only treat `tests.rs`, `*_tests.rs` and `testutil.rs` as test-only. A `tests/mod.rs` hub would be scanned as production code, so do NOT use mod.rs.
- Children: src-tauri/src/mnemo2/team/tests/<topic>_tests.rs, each declared in the hub as `#[path = "tests/<topic>_tests.rs"] mod <topic>_tests;` (if the compiler resolves #[path] from a different base, adjust the path string until it compiles; the files must end up in team/tests/). Each child starts with a `//!` line naming its topic, then `use super::*;`. A child sees the hub's private helpers and its `use` imports through that glob, so helpers need no `pub`.
- Nested inline modules that exist today (`mod check_run_activity` ~line 19545, `mod merge_train` ~line 19723) move whole, unchanged, inside the child file for their range.

TOPIC RANGES (line numbers from the base tree; each range starts at the first attribute/comment above its first item and ends just before the next range's first item; move whole items only, never split an item):
1. ledger_tests.rs: ~65-1775: ledger load/save, inbox, snapshots, executor gate refusals, temp sweep, telemetry flush, transcript files.
2. check_record_tests.rs: ~1776-2877: workspace cleanup, check allow-list, counted checks, run_checks recording.
3. deletion_tests.rs: ~2878-4151: deleting workers and checkouts, trash sweep, merge close errors, merged-branch deletion and sweeps, stuck checkouts, mnemo1 worktrees.
4. review_gate_tests.rs: ~4152-6177: pricing, review evidence and lanes, merge gate, high-risk dispatch, team_status/tool answers, dispatch schema, findings ledger, audit lifecycle.
5. nudge_tests.rs: ~6178-8516: models_used, report streak, cost notices, strike nudges, resume and failure nudges.
6. routing_tests.rs: ~8517-11164: routing modes, kNN hint, outcome rows, learnings, tier ladder, schema, IPC dispatch routing.
7. fix_round_tests.rs: ~11165-13000: route fix, downshift, usage limits and auto-resume, notices, plan_read/plan_edit, session_search, review_fix.
8. pool_tests.rs: ~13001-14002: pool checkouts, screenshots, detached pools, merge tip pinning.
9. proof_tests.rs: ~14003-15968: regression proof and mutation checks.
10. agent_tier_tests.rs: ~15969-18045: activity counts, agent tiers, team_agent_done, base commit and stale base, agent slots.
11. check_run_tests.rs: ~18046-19719: branch-added checks, scopes, team_run_checks, check queue, plus the nested `mod check_run_activity`.
12. merge_train_tests.rs: ~19720-20504: the nested `mod merge_train` moved whole.
13. agent_watch_tests.rs: ~20505-23395: agent transcript watch, hand-back, finishing, restart.
14. agent_dispatch_tests.rs: ~23396-25255: team_tiers, agent-tier resume and messaging, team_integrate, worktree claim, pool release, audit closing, sessions.
15. remote_tests.rs: ~25256-27530: hosts, remote agent workers, removal retries, reconcile.
16. audit_agent_tests.rs: ~27531-28675: audits run as Claude agents, path-filtered checks.
17. finish_tests.rs: ~28676-end: dirty finishes and finished-session pruning.
A range over 4,000 lines after the move is a reason to split it in two at an item boundary; name both parts clearly.

HOW TO MOVE (decided): by a script, never by retyping or re-generating code. Write a small script (Python or PowerShell) in a scratch folder OUTSIDE every checkout (an absolute path under the system temp dir, not inside the repo or the worktree, or the lead checkout gets dirty and team_merge refuses). The script reads the base tests.rs, cuts the listed line ranges out byte-for-byte, writes each child file (header + `use super::*;` + the range verbatim) and writes the hub (everything not moved + the mod declarations). No dedent is needed: every moved item is top-level today.

HELPERS: a helper fn/struct/impl/const/type that sits inside a range but is also used by another range's tests must move to the hub (verbatim), so both children can reach it. Let the compiler find them: build, and for each "cannot find function/struct X" in child B, move X's definition from child A to the hub. A helper used only inside its own range stays there. Never duplicate a helper. Under `#![deny(warnings)]` an unused import in a child is an error: children use only `use super::*;`, so this should not arise. Do NOT add `#[allow(...)]` anywhere: tests/integration/policy.rs ALLOW_COUNTS freezes allow attributes per file.

POLICY FILE: tests/integration/policy.rs has a list of files allowed to use cfg(windows)-style platform gates, with "src-tauri/src/mnemo2/team/tests.rs" ("junction creation, held-checkout fallback test", ~line 113). tests.rs has 4 such cfg lines today. After the move, list every file that still has one (same reason text, kept sorted) and drop tests.rs from the list if it has none left. This is the only edit outside team/tests*.

EXACTNESS PROOF (must be in the commit message): (a) `cargo test -p mnemo-app --lib mnemo2::team::tests -- --list` on the base and on the result, reduced to the last path segment and sorted, are identical (same count, same names; the paths gain one `<topic>_tests::` segment, which is expected); include the count. Note: `--list` lists ignored real-git-tier tests too, which is what we want. (b) The sorted multiset of all lines of the base tests.rs equals the sorted multiset of all lines of the new hub + children, minus the added lines (the `#[path]`/`mod` declarations, `use super::*;` and `//!` headers). Report the number of added lines and that no other line differs.

VERIFY: cargo build --workspace --all-targets; cargo test --workspace --no-fail-fast; cargo clippy --workspace --all-targets; cargo test --test boundary; cargo test --test integration policy (or the workspace run, which includes it). Known: a full workspace run flakes one unrelated timing/git test now and then on this machine; rerun that single test alone and say so.

DON'T TOUCH: any production file under src-tauri/src or src/ (team.rs included), src/tool/agent/search*.rs and src/codegraph (plan f62b8b5b is editing them), .coding/, CHANGELOG.md. Never run `cargo fmt --all`.

## Acceptance scenarios
- `cargo test -p mnemo-app --lib mnemo2::team::tests -- --list` lists the same test names (last path segment) and the same count before and after the split
- No file under src-tauri/src/mnemo2/team/ is over 1 MB, and no new topic test file is over 4,000 lines
- cargo test --workspace, cargo clippy --workspace --all-targets and cargo test --test boundary pass on the merged tree
- Mnemo search for a test name that lives in a topic file returns that file and line

## Steps
- [x] 1. **Split team/tests.rs into a hub plus topic files** — Files: src-tauri/src/mnemo2/team/tests.rs (becomes the hub), new src-tauri/src/mnemo2/team/tests/<topic>_tests.rs (one per range in the plan context), tests/integration/policy.rs (only the platform-gate file list). Intent: the plan context's LAYOUT, TOPIC RANGES, HOW TO MOVE and HELPERS sections, done by a script from a scratch folder outside every checkout. Rules: a pure move; no test or helper body changes; no new #[allow]; no mod.rs; macro tiers_dto! stays above every child mod declaration; nested mods check_run_activity and merge_train move whole; any child over 4,000 lines is split at an item boundary. Traps: #[path] base resolution (adjust and let the compiler confirm); helpers shared across ranges must go to the hub, found from compiler errors; deny(warnings); scratch files inside a checkout block the merge; the policy.rs platform-gate list must name every file that still has a cfg(windows)/cfg(unix)/cfg(not(windows)) line. Tests: no new tests; the proof is the EXACTNESS PROOF in the plan context (test list identical by name and count; line multiset identical apart from the added declaration/header lines). Done checklist: cargo build --workspace --all-targets; cargo test --workspace --no-fail-fast; cargo clippy --workspace --all-targets; cargo test --test boundary; `wc -c` shows no file under team/ over 200 KB and none over 4,000 lines; commit message lists each new file with its line count, the test count before/after, and the multiset result. Don't touch: everything the plan's DON'T TOUCH list names.
- [x] 2. **Lead verification** — no-code research: the lead checks the merged tree. Rerun the test-name comparison against the pre-split base, confirm `search` finds a token in a child file, run cargo test --workspace on the lead branch, and supersede the HOW records that tell agents to use git grep for team/tests.rs (the search-fix plan may already have done this; check first). Files: none changed except .coding/knowledge records through the memory tools.

## Decisions
- 2026-12-03: no spec impact: Test-file reorganisation only; no specified behaviour changes.

## Progress
- 2026-12-03 step 1 done: step 1 merged: splitTests01 (splitTests01) on deepseek-v4.1-flash, merge commit 24189eed; review: A pure move of team/tests.rs into a 2,189-line hub plus 17 topic files (largest 2,677 lines / 133 KB), as plan 7aecac3f and my read-back answers asked. Line multiset verified independently: nothing lost, exactly 101 declaration/header lines added. The worker reports 535 test names before and after. The two deviations are justified: the Rig import moved to the hub because two children use it, and one include_str! test stays in the hub to keep its path. policy.rs gains deletion_tests.rs in the Windows-cfg list. No findings.
- 2026-12-03 step 2 done: Verified: line multiset exact (101 added declaration/header lines), search finds tests in topic files, no team file over 200 KB; superseded the two git-grep HOW records.

Act on the FactoryGame lead's list of Mnemo changes that would have saved it the most time. After this plan, five things change for the lead:
- A flaky test on the lead check is retried once.
- Failed-check and merge notices put the actionable part inside the first ~500 characters.
- The lead can delete abandoned workers with a tool.
- The stale-base warning only appears when real lead changes are missing.
- Spec contradictions show up when the spec changes are written, and an Integration check step ticks itself after a passing lead check. The lead skill documents checks.toml.

WHY. On 2026-12-08 the FactoryGame lead (Claude Code leading Mnemo2) listed eight Mnemo changes that would have saved it the most time. The Mnemo lead checked each one against the code:

(1) Rerun a timeout once.
- Mnemo already reruns failing cargo tests once (`rerun_flakes`, src-tauri/src/mnemo2/team/check_run.rs:1651), but only in a worker's own run (`worker_turn_work`, ~2112).
- FactoryGame's blocking failure came from the LEAD CHECK. `run_lead` (~2346) never reruns, and its notice ended "The lead branch fails the checks; nothing was recorded on any worker."
- Merge trains deliberately skip the rerun (merge_train.rs ~613): a failed train falls back to single worker runs, which do rerun.
- Remote worker runs can't rerun (the node's tool has no full output). They are out of scope.

(2) The failed-check notice named only "1 target failed: fg_actors". The failing test lines and the panic were missing from what the lead saw.

(8a) Notices end in "…(truncated)". Mnemo does not cut them. `follow_line` (src-tauri/mnemo2-app/src/mnemo2_mcp/hooks.rs:1562) only flattens newlines. Claude Code's Monitor tool cuts each event line at about 500 characters. Mnemo must therefore put the actionable part first: the counts, the failing tests, and the board outcome.

(3) No lead tool deletes abandoned workers. The deletion exists for Mnemo2's delete dialog: `TeamRuntime::deletion_preview` / `delete_workers` in src-tauri/src/mnemo2/team/deletion.rs:903/929, and the IPC `team_delete_preview` / `team_delete` in ipc.rs:1372/1399. So leads fall back to raw git, which the skill forbids.

(4) The automatic "Integration check" step repeats a full run. `ensure_integration_step` (src/app/plan_board.rs:1447) appends it when steps run in parallel, even after a passing lead check already ran the combined tree. Plan d008753f got one the same day.

(5) "stale base: N commits" appears on every merge, even when the missing commits are only Mnemo's own `coding: bookkeeping` commits or touch files the worker never changes. The count comes from `TeamRuntime::stale_base` (src-tauri/src/mnemo2/team/dispatch.rs:1354), the text from `stale_base_line` (~1485), and the bookkeeping rule from `is_lead_bookkeeping` (src-tauri/src/mnemo2/phase3.rs:629).

(6) Spec contradictions appear only at close. `drift_gate` (src/app/plan_board.rs:554) runs only from `try_close`. Its prepare and check phases need only the plan's recorded spec_deltas/spec_edits and the current spec text. So the same check can run when plan_create/plan_update records them, as an advisory.

(7) checks.toml's `[scope]` values are not documented for the lead. The parsers live in src-tauri/src/mnemo2/team/spawn.rs (commands :69-86, [paths] :146, [scope] :197-245 with only "lead"/"on_request", [lanes] :269-319) and src-tauri/src/mnemo2/team/proof.rs:124-217 ([regression], [regression_js], [mutation]). No template writes a default checks.toml. The repo's own .coding/checks.toml comments are the only example.

(8b) The 30-minute waiter limit is Claude Code's Monitor cap. Mnemo can't change it, and it is not part of this plan.

CONSTRAINTS (every step).
- Find code with Mnemo's search, search_read, graph_search and graph_context, not grep.
- Both crates have `#![deny(warnings)]` (src/lib.rs, src-tauri/src/lib.rs), and clippy must stay clean.
- The words "ran the checks for {w}" and "checks for {w} at {tip}" must survive any notice rewording. `announce_key` in src-tauri/src/mnemo2/team/external_lead.rs:173-174 parses them.
- Tests pin many notice texts. Update the pinned texts a step changes, and leave every other test's behaviour alone.
- Only step 7 edits mnemo2/plugin/skills/mnemo-lead/SKILL.md. The test `plugin_skills_and_instructions_name_only_listed_tools` (mcp_server.rs ~3743) requires skills to name only listed tools.
- No step changes .github/workflows/build.yml.

CRATES AND COMMANDS.
- src/** is the `mnemo` crate: `cargo test -p mnemo --lib app::plan_board` and `cargo test -p mnemo --lib app::tool::workflow::board`.
- src-tauri/src/** is `mnemo-app`, and the Mnemo2 host needs `--features mnemo2`: `cargo test -p mnemo-app --features mnemo2 --lib -- mnemo2::team::`. Team tests live in src-tauri/src/mnemo2/team/tests/<topic>_tests.rs and in the `mod tests` of each file.
- The fake git is `FakeGit` (src-tauri/src/mnemo2/git_fake/mod.rs:39). It models count_commits, diff_names and merge_base (~1831-1851) and stub_run (~1685).
- Full checks: the .coding/checks.toml worker commands (`cargo test --workspace --no-fail-fast`, `cargo clippy --workspace --all-targets`, and the npm ones).

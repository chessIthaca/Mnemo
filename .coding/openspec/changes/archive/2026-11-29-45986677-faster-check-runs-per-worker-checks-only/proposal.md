A worker's check run drops from ~22 min to ~8 min. The real-git tier runs only when the human asks for it. The slow end-to-end suites run only on the lead check. Merge trains skip commands no member's change can affect. Independent commands run at the same time in lanes, each cargo lane with its own target folder.

WHY. A full Mnemo check run takes about 22 minutes. Its seven .coding/checks.toml commands run one after another. Lead check on 2026-11-29 at 4356ec69:
- cargo test --workspace: 435 s
- workspace clippy: 163 s
- npm test: 58 s
- npm check: 12 s
- slow-e2e tests: 265 s
- slow-e2e clippy: 72 s
- real-git tier (cargo test --workspace --lib -- --ignored mnemo2::): 331 s

Merge trains always run every command, with no [paths] skips. Most recent work touched team code, so worker runs ran all seven too.

USER DECISIONS (settled, do not revisit):
1. The real-git tier runs only when the human asks for it. It never runs on worker runs, merge trains, or a plain lead check.
2. The slow end-to-end suites (cargo test -p mnemo2-app --features slow-e2e ... and its clippy) run only on the lead check. They never run on worker runs or merge trains.
3. Merge trains apply [paths] skips, using the union of their members' changes.
4. Independent commands run in parallel lanes. Each non-main cargo lane gets its own CARGO_TARGET_DIR inside the checkout's target/ folder. The user accepts the extra disk for that lane.

CONFIG FORMAT (.coding/checks.toml, read from the lead's project root only, like [paths]):
```
[scope]
\# command -> "lead" (lead check only) or "on_request" (lead check, only when asked). Unlisted commands are worker scope: they run everywhere.
"cargo test -p mnemo2-app --features slow-e2e --test mcp_cli_e2e --test remote_team_e2e --test remote_agent_e2e" = "lead"
"cargo clippy -p mnemo2-app --features slow-e2e --all-targets" = "lead"
"cargo test --workspace --lib -- --ignored mnemo2::" = "on_request"

[lanes]
\# command -> lane name ([a-z0-9-], 1-32 chars). Unlisted commands run in lane "main" with the checkout's normal target dir. Every other lane gets CARGO_TARGET_DIR=<checkout>/target/lane-<name>.
"cargo clippy --workspace --all-targets" = "clippy"
"cargo clippy -p mnemo2-app --features slow-e2e --all-targets" = "clippy"
"npm test --workspace mnemo2" = "node"
"npm run check --workspace mnemo2" = "node"
```
A malformed [scope] or [lanes] table is ignored as a whole, with a note in the run's notice, the same way a malformed [paths] table is (see CheckPaths::malformed in src-tauri/src/mnemo2/team/spawn.rs and path_notes in check_run.rs). Ignoring a malformed table must fail safe:
- malformed [scope]: every command is worker scope. That is slower, but nothing gets skipped.
- malformed [lanes]: every command runs sequentially in "main", exactly as today.

A branch's own .coding/checks.toml may still add commands (branch_checks). Scope and lanes always come from the lead's file. A command only the branch adds is worker scope and lane "main".

SCOPE RULES (one place decides them):
- worker run, remote worker run, merge train, review's missing-check run, merge gate: worker-scope commands only, plus branch-added ones. TeamRuntime::check_list_at is the single list behind the run, the missing checks and the merge (merge.rs uses check_list_at + first_unpassed). Filtering there makes all of them agree.
- lead check (team_run_checks without worker_id): worker + lead scope.
- lead check with the new team_run_checks parameter `on_request: true`: every command. The tool description must say to pass it ONLY when the human asked for the on-request checks (today: the real-git tier).
- `on_request: true` together with worker_id is refused with: "on_request applies only to the lead check; omit worker_id."

FILES. Check-run core:
- src-tauri/src/mnemo2/team/check_run.rs (skip_reasons, branch_checks, check_list_at, worker_commands, start_checks, run_lead, run_all_observed, check_tool, rerun_flakes)
- src-tauri/src/mnemo2/team/spawn.rs (CheckPaths, load_check_paths, parse_check_commands)
- src-tauri/src/mnemo2/team/merge_train.rs (train run: "Every command, strictly: no [paths] skips" at ~586)
- src-tauri/src/mnemo2/team/merge.rs (gate)
- src-tauri/src/mnemo2/team/lead_tools.rs (team_run_checks schema ~146 and dispatch ~818)
- The MCP mirror of the lead tools, wherever team_run_checks' schema is repeated (grep "team_run_checks" across src-tauri/ and mnemo2/plugin/)

Runner:
- src/tool/agent/run_checks.rs (RunChecksTool::execute runs commands sequentially; CheckProgress; content_tree probe; head guard; heavy slots)
- src/tool/agent/shell.rs run_command

Checks view:
- the check_run activity module (CheckProgress observer)
- mnemo2/src ChecksView.svelte

CONSTRAINTS:
- Never use git stash.
- Team code calls git only through the Git seam (policy test team_git_goes_through_the_seam).
- Every runtime/team test finishes within the 10 s budget (src-tauri/src/mnemo2/test_budget.rs, enforced by policy test every_team_and_runtime_test_runs_within_the_budget). Prefer FakeGit (TestGit::Fake). Tests needing real git go in the real-git tier with #[ignore = "real-git tier: ..."].
- #[expect(..., reason)] not #[allow] (policy allow_attributes_do_not_grow).
- Test temp folders stay inside the checkout (target/), never %TEMP%.
- Workers run only targeted tests, never the full cargo test. Mnemo's check run does that.

VERIFY (targeted): cargo test --workspace <module filters for the tests you add or touch>, cargo clippy --workspace --all-targets, and for UI changes npm test --workspace mnemo2 plus npm run check --workspace mnemo2.

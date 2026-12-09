This finishes two FactoryGame suggestions that plan 9d256baa only partly delivered:
- After the merge that leaves a plan's Integration check step as its only undone step, Mnemo starts the lead check itself, so a pass ticks the step and closes the plan without the lead asking.
- team_check and team_merge add a stale-base line only when the missing lead commits change a file the worker also changes, or when Git could not compare.

WHY. The FactoryGame lead's 2026-12-08 list asked for two things that plan 9d256baa delivered only in part. On 2026-12-09 the user asked to finish both.

(4) "Skip the extra integration step ... It could tick itself."
- Today a passing lead check whose tip holds every merge of a plan ticks that plan's Integration check step: `tick_integration_steps`, src-tauri/src/mnemo2/team/check_run.rs ~2583, called at the end of `run_lead` ~2563.
- But only the lead starts a lead check (`team_run_checks` with no worker_id → `start_checks(None, ..)`, check_run.rs ~2758-2806). So the lead still has to remember to do it.
- `after_merge` (src-tauri/src/mnemo2/team/merge.rs ~983-1086) ticks the merged step and tries to close the plan. That is the moment Mnemo knows only the Integration check step is left: `PlanBoard::open_integration_steps()` (src/app/plan_board.rs ~1581) lists exactly such plans.

(5) "Warn about a stale branch only when it matters."
- `stale_base_line` (src-tauri/src/mnemo2/team/dispatch.rs ~1554-1580) has three cases:
  - the files overlap: the line names them;
  - there is no overlap but Git compared the branches (`lead_files > 0`): "stale base: the lead branch has N commit(s) this branch lacks, in M file(s) it does not change; the lead check after the merge covers the combination...";
  - Git could not compare (`lead_files == 0`): the plain count.
- The middle line still shows on nearly every team_check and team_merge and is noise. The lead check after the merge covers that combination anyway, and with step 2 Mnemo even starts that check itself.
- Callers: lead_tools.rs ~1254-1256 (the queued team_merge answer) and ~1408-1410 (team_check and team_merge answers). `status_views` ~1653-1671 adds `stale_base`, `stale_overlap` and a `hint` naming the team_integrate call.

DECISIONS.
- team_status keeps the `stale_base` count (and `stale_overlap` when there is one), because it is status data the review skill reads. Only the `hint` and the team_check/team_merge line go away in the no-overlap case.
- The overlap line and the Git-error fallback line stay exactly as today.
- The automatic lead check runs the same command set as a lead check without on_request: worker and lead scope, never on_request.
- At most one deferred lead check is pending at a time: a flag, not a queue. It starts only after the running lead check has finished its own Integration-step tick, so a plan that check already covered is never checked twice.
- No new setting: the check starts whenever a plan has an Integration check step. That step exists only when steps ran in parallel.

CONSTRAINTS (every step).
- Find code with Mnemo's search, search_read, graph_search and graph_context, not grep.
- Both crates have `#![deny(warnings)]`, and clippy must stay clean.
- The phrases "ran the checks for {w}" and "checks for {w} at {tip}" must survive. `announce_key` in src-tauri/src/mnemo2/team/external_lead.rs ~173 parses them.
- Tests pin notice texts. Update only the pins your step changes.
- A merge notice keeps its order: the step-done line, then the close/blocked lines, then any new line, then the `Review:` line last (merge-gate: the board outcome stays inside the first ~500 characters).
- The skill files must name only listed tools (`plugin_skills_and_instructions_name_only_listed_tools`, mcp_server.rs).

COMMANDS.
- `cargo test -p mnemo-app --features mnemo2 --lib -- mnemo2::team::`
- The real-git tier of check_run.rs: `cargo test -p mnemo-app --features mnemo2 --lib -- mnemo2::team::check_run --include-ignored`
- `cargo test -p mnemo --lib app::workflow_policy`
- The full checks.toml worker commands.

Mnemo spends far fewer full check runs per merged change, tells a flaky test from a real failure on its own, finishes Claude Code agent workers only when they hand back their report (and uses that report), proves frontend regression tests, stops nudging upward on messages that narrow a task, and has a measured plan for the pool build caches.

Why: lessons from the 2026-11-26/27 test-quality campaign (plans 518f76dc, 35da667e) in which Mnemo2 led ~30 workers. The user asked for a plan covering the six improvements the lead listed:
1. Checks are the bottleneck. Every worker gets a full `.coding/checks.toml` run (cargo test --workspace, clippy, npm test, npm run check; 20-40 min under load), even when its change is Markdown only. Six review reports that only added .md files each triggered the full suite.
2. One flaky test fails every unrelated branch. The lead diagnosed a dozen flakes by hand, each costing a 20-40 min re-run, and often re-ran checks that failed only on a test outside the branch.
3. Claude Code agent workers were marked finished early about four times: Claude Code writes `finished: true` to `agent-<id>.meta.json` when the agent stops, including when it only waits on its own background work, and Mnemo took the agent's last assistant text (a fragment such as "I'll wait for the completion notification.") as the report. The real report is the agent's `SubagentHandback` tool call, whose `input.message` holds it, in the same transcript `agent-<id>.jsonl`.
4. team_prove_regression runs only the `[regression]` cargo command (`cargo test --workspace -- {name}`, src-tauri/src/mnemo2/team/proof.rs CARGO_REGRESSION_COMMAND), so a bug_fixing plan whose regression test is a vitest title in mnemo2/src always comes back "inconclusive" and the lead proves it by hand (memory: "HOW: prove a frontend (vitest) regression test red when team_prove_regression is inconclusive").
5. The drift nudge (src-tauri/src/mnemo2/team/control.rs ~370-420, classify_dispatch on the message text alone, detail "this got harder (Laya reads the message as …)") fired at 0.80-1.00 confidence on lead messages that narrowed a task ("skip row 10, keep the text"), because Laya reads any spec-like text as involved work.
6. Each pool checkout keeps its own warm target/ (spec memory "Worker checkouts are reused pool folders that keep warm build caches"); five pools held about 104 GB, and clearing them made every worker build cold, which overloaded the machine and caused the timing flakes.

Key code:
- Check runs: src-tauri/src/mnemo2/team/check_run.rs (run_checks_tool ~852, start_missing_checks ~969, CheckCtx::run_worker ~588, run_worker_remote ~666, run_lead ~798, run_all ~330, RunReport/Outcome with per-command detail); check commands come from spawn::load_check_commands (.coding/checks.toml `commands`).
- Diff classification: src-tauri/src/mnemo2/phase3.rs review_lane (~226) classifies `git diff --numstat base tip` into test, .md and other files; lane_test_file; base is `git merge-base HEAD <tip>` (see TeamRuntime::review_lane in team/review.rs ~163).
- Agent workers: src-tauri/src/mnemo2/team/agent_watch.rs (meta.json finished flag ~688, Observed, FinishedRun, auto_finished), src-tauri/src/mnemo2/team/agent_log.rs (last_assistant_text, last_assistant_text_of, read_tail).
- Proofs: src-tauri/src/mnemo2/team/proof.rs (ProofConfig, RegressionCfg {command, ran}, the cargo default, the script built at ~866 with {name} replaced), src-tauri/src/mnemo2/team/proving.rs (run_regression, the "skipped: add a [regression] table" message ~813).
- Drift: control.rs drift task (classify_dispatch, decision.cleared, decision.tier, claim_nudge, deliver_nudge "drift"); nudge.rs message_can_show_drift; dispatch_routing.rs (label_tier, the routing record's laya_tier at dispatch, routing text from the plan step).

Constraints:
- Rust edition and lints as in the crate (#![deny(warnings)]); tests listen on loopback only; dev output and fixtures inside the dev tree (target/), never %TEMP%.
- Never weaken a check: a skip or a flaky pass must be visible in the recorded check detail and in the notice, never silent.
- Lead checkout runs (team_run_checks without worker_id) keep running every command.
- Build in your own worktree's target/; run targeted tests (`cargo test -p mnemo-app --features mnemo2 --lib <filter>`); Mnemo runs the full checks.
- Each step's tests prove the new behaviour with one reverted deliberate break.
- The tier-ladder and worker-brief capabilities govern control.rs and nudge.rs, but none of their requirements changes (the drift rule lives in dispatch-routing); they are listed in the spec deltas without changes.

Verification: the four checks in .coding/checks.toml, plus the targeted tests each step names.

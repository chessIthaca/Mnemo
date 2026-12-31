The waiter's five-minute check tells the lead "Mnemo's checks finished" only when Mnemo really finished and recorded a check run on that worker, never because the lead or the worker recorded checks.

**Root cause.** `recover_changes` in `src-tauri/mnemo2-app/src/mnemo2_mcp/hooks.rs` compares the check results recorded on a worker (`checks` in the `/lead/reconcile` reply) between two reads and calls any difference on the newest tip a finished Mnemo check run. A recorded check does not say who ran it: `team_check` (the lead), the worker's own `run_checks` and Mnemo's check run all write the same `WorkerCheck`. So a check recorded by hand, or by the worker, is announced as Mnemo's run.

**Approach.** Mnemo2 knows when its own run finished: it is where it records the run's results. It keeps, in memory only, the last check run it finished and recorded per worker, and `/lead/reconcile` reports it as `check_run` beside `checks`. The helper's checks line comes only from a changed `check_run`. `checks` stays in the reply, because the regression-proof line still reads it and an older helper still needs it.

**Contract, `/lead/reconcile` reply, per worker.** A new field `check_run`: `null`, or `{"tip": "<full sha>", "passed": <n>, "failed": <n>, "finished_ms": <ms since epoch>}`. `failed` counts the failed outcomes plus the commands that returned no result, so `failed == 0` means the same as `RunReport::all_passed` for a run with outcomes. `finished_ms` makes a second run at the same tip a change.

**Decisions.**
- Rejected: only staying silent while a run is queued or running. A check recorded by hand with no run at all would still be announced as a finished run.
- Rejected: a source field on the persisted `WorkerCheck`. It changes a saved format and every place that builds one, for something only the last run needs.
- Rejected: reading `CheckActivity`'s recent runs. It also lists runs that recorded nothing because the tip moved, and a train's members carry no tip there.
- Memory only is enough: after a restart of Mnemo2 there is no `check_run`, so nothing is recovered from before it.
- A reply without `check_run` (an older Mnemo2) recovers no checks line. That is the safe side; the helper is replaced together with the app.
- A run that recorded nothing (the tip moved, the commands could not run, a cancelled or stopped run, results that could not be saved) is not noted. That is what happens today as well.

**Regression test.** `checks_the_lead_recorded_get_no_recovered_notice` in `src-tauri/mnemo2-app/src/mnemo2_mcp/hooks_tests.rs`: a completed worker gets passed checks at a tip while its `check_run` stays null, and `wait` must end with "no events after 2 s". On today's code it fails, because `wait` returns the "(recovered)" checks line.

**Verify.** `cargo test -p mnemo2-app hooks_tests`, `cargo test -p mnemo-app --features mnemo2 --lib mnemo2::team`, `cargo test -p mnemo-app --features mnemo2 --lib mnemo2::mcp_server`, then the worker checks in `.coding/checks.toml`: `cargo test --workspace --no-fail-fast` and `cargo clippy --workspace --all-targets`.

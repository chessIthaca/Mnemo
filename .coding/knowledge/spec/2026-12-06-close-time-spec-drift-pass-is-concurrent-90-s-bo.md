+++
title = "close-time spec drift pass is concurrent, 90 s-bounded, per-spec incremental, low effort"
created = "2026-12-06"
evidence = "tests a_retry_rechecks_only_changed_specs, drift_checks_run_concurrently, a_failed_drift_call_is_retried_next_time, a_slow_checker_times_out_and_the_heuristic_stands, the_drift_checker_runs_at_the_tiers_low_effort"
+++

drift_gate (src/app/plan_board.rs) runs one model check per touched capability concurrently (join_all, results kept in capability order so finding ids stay d1, d2, ...). Each call is capped by DRIFT_CALL_TIMEOUT = 90 s (src/app/openspec/drift.rs, run_drift_with_timeout); on a timeout or error the heuristic findings stand. BoardEntry.drift_checked maps capability to sha256(after + change lines), so a retry re-checks only changed specs. A failed or timed-out spec stores no hash and clears drift_hash, so it re-runs next attempt. drift_client (src-tauri/src/mnemo2/runtime.rs) uses the tier's effort, or "low" when the tier sets none. Before this, a 7-spec close ran sequentially at high reasoning and took 8–10 min per attempt.

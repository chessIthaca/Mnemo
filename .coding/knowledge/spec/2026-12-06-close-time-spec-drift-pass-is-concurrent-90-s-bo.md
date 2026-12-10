+++
title = "close-time spec drift pass is concurrent, 90 s-bounded, per-spec incremental, low effort"
created = "2026-12-06"
evidence = "tests a_retry_rechecks_only_changed_specs, drift_checks_run_concurrently, a_failed_drift_call_is_retried_next_time, a_slow_checker_times_out_and_the_heuristic_stands, the_drift_checker_runs_at_the_tiers_low_effort"
+++

drift_gate (src/app/plan_board.rs) runs one model check per touched capability concurrently (join_all, results kept in capability order so finding ids stay d1, d2, ...). Each call is capped by DRIFT_CALL_TIMEOUT = 90 s (src/app/openspec/drift.rs, run_drift_with_timeout); on a timeout or error the heuristic findings stand. BoardEntry.drift_checked maps capability to sha256(after + change lines), so a retry re-checks only changed specs. A failed or timed-out spec stores no hash and clears drift_hash, so it re-runs next attempt. drift_client (src-tauri/src/mnemo2/runtime.rs) uses the tier's effort, or "low" when the tier sets none. Before this, a 7-spec close ran sequentially at high reasoning and took 8–10 min per attempt.

Amended 2026-12-10: Each spec's model check now reads model_view(spec), defined in src/app/openspec/drift.rs. model_view drops:
- the ## History and ## Removed Requirements sections;
- the requirement **History:** lists;
- every "- Superseded during plan" line.

The prompt carries changed_text (the blocks that differ between before and after, capped at 12k chars) instead of the whole BEFORE spec. spec_parts splits views over 12,000 chars at ##/### headings, and the parts are asked concurrently in one check() call. One failed part fails the spec, so it is re-checked. Excerpts are still validated against the full merged spec.

Every drift call goes through complete_with_context with TracePurpose::SpecDrift ("spec_drift"), the system actor and the plan id, so history_query over llm_requests can filter it.

The write-time preview now runs in the background, via PlanBoard::start_drift_preview with a DriftNoticeSink. The Mnemo2 runtime wires TeamDriftNotice, which sends a lead notice. Its time limit is DRIFT_CALL_TIMEOUT (90 s), and its notice key is spec-drift-preview:{plan}:{generation}. Without a sink, the synchronous 30 s preview stays.

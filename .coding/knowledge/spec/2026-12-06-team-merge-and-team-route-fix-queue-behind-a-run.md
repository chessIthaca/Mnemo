+++
title = "team_merge and team_route_fix queue behind a running check run or regression proof"
created = "2026-12-06"
evidence = "check_run_tests.rs: a_merge_during_a_check_run_is_queued_and_runs_after_it and four siblings"
+++

When the only thing blocking team_merge or team_route_fix is the worker's running regression proof, or a Mnemo check run for the worker's current tip (branch tip, not checkout), the call answers "queued: <tool> for <id> runs when <the regression proof | the check run> finishes; its result arrives as a notice." Every other gate is checked read-only first (merge_wait / route_fix_wait under merge_lock) and refuses at once. On release (Notify from Proving/CheckRuns guard drop, 2 s poll fallback) settle_queued re-checks and calls the same merge_with_reason / route_fix_with_tier, then sends one notice with result or refusal. A tip move drops the queued call with a notice; a new team_merge/team_route_fix on the worker replaces it (its reply says so). In memory only: lost silently on restart. Queuing needs the runtime's self handle (attach_board); without it calls refuse as before. Code: src-tauri/src/mnemo2/team/merge.rs (QueuedCalls, queue_call, settle_queued), lead_tools.rs queue_lead_call.

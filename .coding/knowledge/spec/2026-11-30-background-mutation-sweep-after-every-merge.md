+++
title = "Background mutation sweep after every merge"
created = "2026-11-30"
evidence = "Plan a4cdac51 steps 1-3 merged at 665ec222. Tests in mutation_sweep.rs (a_check_run_arriving_stops_the_sweep_and_requeues_it_at_the_head, a_waiting_heavy_command_stops_the_sweep_and_requeues_it_at_the_head, restart_through_the_runtime_resumes_the_saved_queue) and machine_slots.rs acquire_marks_itself_waiting_while_busy; three independent audits."
+++

When .coding/checks.toml [mutation] has a non-empty `sweep` command (template with {diff}, {out}, {tests}), each successful team_merge queues its merge commit in <state>/mutation-sweep.json. The FIFO keeps one entry per worker; a newer commit replaces the entry in place.

One loop per runtime (src-tauri/src/mnemo2/team/mutation_sweep.rs) runs cargo-mutants --in-place in <workspace>/.worktrees/mutation-sweep over <commit>^1..<commit>. It runs at below-normal CPU priority (proof.rs run_mutation_sweep), with tests limited to the changed modules (proof.rs mutation_test_selection).

It starts only when:
- no check run is running or queued;
- no heavy command waits for a machine slot (machine_slots.rs HeavySlots::waiters, counting wait-*.wait markers that acquire refreshes);
- a heavy slot is free.

It re-checks on a fixed 5 s interval and, when anything waits, drops the run (TreeKillGuard kills the tree), releases the slot and keeps the entry at the head.

Survivors become one backlog item per worker, ending with [mutation-sweep:<worker_id>], plus a notice keyed mutation-sweep:<worker>:<short sha>. A clean sweep only sends the notice. Each run has a 90-minute budget.

Config states:
- unreadable or invalid checks.toml: the queue is kept;
- no sweep key: the queue is cleared.

.coding/backlog.jsonl and backlog.tmp count as lead bookkeeping, so they never block require_clean_lead. Mutation findings carry category missing-test and enforce test, and findings_ledger GUARDED_CATEGORIES stops recurrence proposals for it.

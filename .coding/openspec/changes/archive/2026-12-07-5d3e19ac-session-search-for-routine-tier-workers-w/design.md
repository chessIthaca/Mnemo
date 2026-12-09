## Decisions

- 2026-12-07: no spec impact: The only behaviour change is worker-facing and is specified in the worker-brief delta. The lead's session_search (external-lead) is unchanged. fix_round_tests.rs is only a test file for dispatch-routing, and routing does not change. record.rs gains a counter field and no lifecycle rule changes (worker-lifecycle).
- 2026-12-07: spec impact none confirmed for wkSessSearch01: This plan carries a worker-brief delta for the new behaviour. The added public field WorkerRecord.session_searches is a measurement counter covered by that delta's "Counted" scenario. (signals: 1: public field: src-tauri/src/mnemo2/team/record.rs: pub session_searches: u32,)
- 2026-12-07: spec drift d1 waived: That requirement governs Claude Code agent workers (the high tier). This plan only offers session_search to Mnemo-session workers on the routine tier, as a host tool, and agent workers do not get it. The two apply to different worker kinds and do not conflict.

## Interfaces

- 2026-12-07: lead_tools.rs owns session_search_answer, WORKER_SESSION_SEARCH_TIERS and worker_host_tools_for_tier; pump.rs only calls them; spawn.rs passes WorkerSessionSpec.tier into worker_host_tools_for_tier.

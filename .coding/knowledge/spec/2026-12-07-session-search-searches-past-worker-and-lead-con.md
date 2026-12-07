+++
title = "session_search searches past worker and lead conversations (lead, plus routine-tier workers)"
supersedes = "2026-11-08-session-search-searches-past-worker-and-lead-con"
created = "2026-12-07"
evidence = "The tests session_search_is_a_lead_tool_and_answers, a_routine_worker_searches_past_sessions, a_worker_search_limit_is_capped_at_ten and worker_session_searches_are_counted in src-tauri/src/mnemo2/team/tests/fix_round_tests.rs."
+++

`session_search` searches the past worker and lead transcripts, src/memory/transcript_index.rs: `transcripts/<worker>.json` plus `lead.json` under the team state dir, synced into transcript_index.db on each call. With `query` (plus an optional `worker` filter) it returns matching messages; with `worker` and `seq` and no query it returns that one message. Output is capped at 6,144 chars.

One implementation, `session_search_answer(state_dir, args, max_limit)` in src-tauri/src/mnemo2/team/lead_tools.rs, serves both callers:
- **Lead** (in-app and external): a lead host tool, limit 1-30, default 10.
- **Workers**: a worker host tool, offered only on the tiers in `WORKER_SESSION_SEARCH_TIERS` (initially `["routine"]`) via `worker_host_tools_for_tier`. It is never offered to audit workers (`worker_tool_tier`), and Claude Code agent workers never get host tools. Limit 1-10, default 5.

The pump (pump.rs) re-checks the record's tier and kind before answering; a worker not allowed gets the unknown-tool error. Every worker call, success or error, increments `WorkerRecord.session_searches`, which is saved in team.json and so is queryable: `history_query SELECT id, tier, cost_micros, json_extract(raw,'$.session_searches') FROM workers`.

Widening to more tiers is a one-line change to the constant, made after measuring whether routine workers that search cost less per merge or need fewer review rounds.

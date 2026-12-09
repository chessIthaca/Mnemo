Routine-tier Mnemo workers can call session_search to look up how a similar step went in past worker and lead conversations. Each worker record counts its calls, so the lead can measure with history_query whether the searches pay for themselves before offering the tool to other tiers.

Why: backlog 94bffb3e, from the 2026-12-07 review of "The bitter lesson for agent memory" (hatchery.build). Keep the raw history lossless and let agents search it. Today session_search is a lead-only host tool, so a worker that hits a known error or a quirky test cannot see how an earlier worker solved it. The worry is cost: a cheap model that searches a lot can cost more than it saves. So the rollout starts on the routine tier only, and each worker record counts its calls so the effect can be measured.

Code today:
- src-tauri/src/mnemo2/team/lead_tools.rs:
  - the lead's HostToolSpec "session_search" ~331;
  - the dispatch `if name == "session_search"` ~1008;
  - `async fn session_search(&self, args)` ~1474: parses query, worker, seq and limit; finds state_dir from `self.persistence.path.parent()`; runs `TranscriptIndex::open(state_dir/transcript_index.db)` plus `sync(transcript_sources(&state_dir))` plus `search` or `message` in spawn_blocking;
  - format_search_hits ~1689, format_one_message ~1718, session_search_usage ~1736, SESSION_SEARCH_OUTPUT_CHARS 6_144 ~1655, transcript_sources ~1659;
  - `pub fn worker_host_tools(&self) -> Vec<HostToolSpec>` ~630 (message_parent and plan_read).
- src-tauri/src/mnemo2/team/spawn.rs: `WorkerSessionSpec` ~42 (no tier today) and `spawn_worker_session` passes `host_tools: self.worker_host_tools()` at ~791 (remote) and ~820 (local). There are 11 `WorkerSessionSpec { .. }` constructors across the crate.
- src-tauri/src/mnemo2/team/pump.rs:
  - `worker_host_tool_result(messages, worker_id, name, args, board, plan_stamp)` ~68 answers plan_read and message_parent;
  - the worker event loop calls it at ~1014 (message_parent) and ~1065 (other host tools, which resets report_streak);
  - the loop has `persistence: TeamPersistence` and `records` in scope.
- src-tauri/src/mnemo2/team/record.rs: `WorkerRecord` (`pub tier: Option<String>` ~449).
- The existing test `session_search_is_a_lead_tool_and_answers` (tests/fix_round_tests.rs ~1393) asserts that a worker is NOT offered it.

Decisions:
1. Offer it by tier. `pub(crate) const WORKER_SESSION_SEARCH_TIERS: &[&str] = &["routine"];` in lead_tools.rs. `worker_host_tools()` stays the base set (message_parent, plan_read). A new `pub fn worker_host_tools_for_tier(&self, tier: Option<&str>) -> Vec<HostToolSpec>` adds session_search when the tier is in the list. WorkerSessionSpec gains `pub(crate) tier: Option<String>`. Every constructor passes the worker record's tier (or None where there is no record, e.g. tests), and spawn_worker_session uses worker_host_tools_for_tier at both sites. Audit workers (kind "audit") never get it, whatever their tier. Claude Code agent workers are out of scope: they get no host tools.
2. One implementation. Move the body of `session_search` into a free function `pub(super) async fn session_search_answer(state_dir: PathBuf, args: Value, max_limit: usize) -> ToolResult` in lead_tools.rs. The lead method calls it with max_limit 30, and the worker path with 10. The limit is clamped to 1..=max_limit, default 10 for the lead and 5 for workers. Pass the default as a parameter too, or derive it as min(10, max_limit) / 2; keep it simple, and name the exact behaviour in a doc comment. Output format and the char cap are unchanged.
3. Worker description: "Search past worker and lead conversations in this project: how an earlier step hit and solved the same error, test failure or file quirk. Use it when you are stuck or before a risky change, not for every step; your plan and the code come first. With query it returns matching messages; with worker and seq and no query it returns that one message." The parameters are the same as the lead's, with limit described as 1-10, default 5.
4. Count the calls. WorkerRecord gains `#[serde(default, skip_serializing_if = "is_zero")] pub session_searches: u32` (use the crate's existing zero-skip helper if there is one). pump.rs increments it on the record (same generation match as other per-call record updates) for every worker session_search call, success or error. It is saved with the normal record save, so history_query's workers.raw exposes it (`json_extract(raw,'$.session_searches')`). team_status detail shows it because it is on the record. No new UI.
5. Worker host-tool routing: worker_host_tool_result gains a `state_dir: Option<&Path>` parameter (None means "session_search is not available"), and answers "session_search" through session_search_answer(.., 10). A worker on a tier without the tool never sees its spec, but if one calls it anyway the answer is the existing unknown-tool error. So the pump checks the worker record's tier against WORKER_SESSION_SEARCH_TIERS before answering. A session_search call resets report_streak like plan_read.

Verification:
- `cargo test -p mnemo-app --features mnemo2 --lib session_search`
- `cargo test -p mnemo-app --features mnemo2 --lib fix_round`
- `cargo test -p mnemo-app --features mnemo2 --lib worker_host`
- `cargo clippy --workspace --all-targets` and `cargo clippy -p mnemo-app --features mnemo2 --all-targets`
- run_checks.

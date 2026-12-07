The lead can answer questions about Mnemo's own history (model calls, routing and outcomes, review findings, workers, checks, plans, backlog) with one read-only SQL query instead of reading log files by hand.

Why: diagnosing FactoryGame's slow plan close on 2026-12-06 meant reading .coding/logs/trace-index.jsonl by hand. The article "The bitter lesson for agent memory" (hatchery.build, 2026-12-02) found that letting an agent run read-only SQL over a lossless event log beats curated summaries for recall, and that the gain grows with model strength. Mnemo already writes the logs; it lacks a query surface. Typical questions: drift-check calls on plan X ordered by duration; which test fails most; which tier needs the most review rounds; average cost per merged step per tier; findings by category this week.

Design (decided):
1. A new pure module `src/app/history_db.rs` in the `mnemo` crate (rusqlite 0.43 with bundled SQLite is already a dependency in Cargo.toml:89, and its JSON1 functions are available). It builds an IN-MEMORY SQLite database from the project's files on each call. Nothing is written to disk, and the source files are only read.
2. Tables. Every table also has a `raw TEXT` column holding the source JSON line or object, so `json_extract(raw, '$.x')` reaches any field not promoted to a column:
   - `llm_requests` from `.coding/logs/trace-index.jsonl`: id, ts_ms, model, provider, http_status, prompt_tokens, completion_tokens, reasoning_tokens, cached_tokens (from usage.*), finish_reason, is_complete, ttft_ms, generation_ms, server_ms, connect_ms, stall_ms, backoff_ms, error, cancelled, run_id, actor_kind, agent_name, worker_id, plan_id, plan_step, purpose (from attribution.*).
   - `routing_events` from `.coding/laya/dispatch_routing.jsonl`: event, ts, worker_id, plan_id, step, mode, label, tier, confidence, cleared, lead_tier, ran_tier, ran_model, status, final_tier, review_rounds, fix_rounds, findings, findings_high, audits, cost_micros, merge_commit.
   - `findings` from `.coding/reviews/findings.jsonl`: ts, worker_id, plan_id, step, finding_id, severity, title, file, category, enforce, model, tier.
   - `workers` from `.coding/mnemo2/team.json` (`workers` array; the live ledger only): id, name, kind, status, tier, model, plan_id, plan_step, review_risk, created_at_ms, last_activity_ms, elapsed_ms, cost_micros, agent_cost_micros, total_tokens, review_rounds, fix_rounds, audits, audit_target, audit_tip, audit_previous. Do NOT put `transcript`, `brief`, `opening_prompt` or `inbox` into raw: strip those keys before storing (size and privacy).
   - `checks` from the same workers' `checks` arrays: worker_id, name, status, tip, detail.
   - `plans` from `.coding/plans/board.json` (`plans` array): id, status, created_at_ms, closed_at_ms, schema, title (the first `# Plan: ` heading line of `.coding/plans/<id>.md`, else NULL), kind (the line after `## Kind` in that file, else NULL).
   - `backlog` from `.coding/backlog.jsonl`: id, status, created_at, deferred, plan_id, title (the text's first line), text.
   Missing files give empty tables. A malformed line is skipped and counted, and the answer says how many were skipped per table.
3. Read-only and bounded: load all rows first, then `PRAGMA query_only = ON`; accept exactly ONE statement that starts (after whitespace and comments) with SELECT or WITH; refuse anything else with a clear message; use a progress handler to abort after 5 seconds; return at most 200 rows (the answer says "200 of N rows shown"; count with a wrapping query only when the cap is hit), each cell cut to 300 characters with a marker.
4. One lead tool, `history_query { sql? }`, in `src-tauri/src/mnemo2/team/lead_tools.rs`, served to both the in-app and the external lead like `session_search`. With no `sql` it describes the database: each table with its columns, row count and 2 sample rows (cells cut to 120 characters), plus one example query. With `sql` it returns a compact text table: header row, then pipe-separated rows. Lead-only for now; workers do not get it.
5. Cache: keep the built database for 30 seconds keyed by the files' (path, len, mtime). A call within that window with unchanged files reuses it. Simpler is acceptable if it stays under ~1 s on the current files (trace-index.jsonl is about 6 MB).

Public API of history_db.rs (exact):
- `pub struct HistoryDb` (owns a rusqlite::Connection plus skip counts)
- `pub fn HistoryDb::load(project_root: &Path) -> Result<HistoryDb, String>`
- `pub fn HistoryDb::describe(&self) -> String`
- `pub fn HistoryDb::query(&self, sql: &str) -> Result<String, String>` (the rendered table or a refusal)
- `pub const HISTORY_ROW_CAP: usize = 200; pub const HISTORY_CELL_CAP: usize = 300; pub const HISTORY_QUERY_TIMEOUT: Duration = Duration::from_secs(5);`

Verification: `cargo test -p mnemo --lib history_db`, `cargo test -p mnemo-app --features mnemo2 --lib history_query`, `cargo clippy --workspace --all-targets`.

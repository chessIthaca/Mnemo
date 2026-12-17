The mnemo-workers band above the Claude Code prompt shows not only workers but also what the lead is doing: the running lead/merge check with its current command, queued check runs, and each open plan's next step that no live worker holds (typically the final integration/QA step). Today the band goes empty once the last worker merges, so the final rebuild/QA stretch looks like silence.

Why: the user follows sessions remotely and from the Claude Desktop band. Once workers merge, the band (mnemo2/claude-desktop-mod/mnemo-workers) shows nothing while the lead runs the lead check, rebuilds and does QA, which can take 20+ minutes. The band must show the lead's own work too.

How the band gets data today: the mod polls `mnemo2-mcp team-summary --json --cwd <cwd>` every 4 s (src-tauri/mnemo2-app/src/mnemo2_mcp/summary.rs, a pass-through), which POSTs `/lead/summary` to the running Mnemo2 instance. That route is `McpServer::summary` in src-tauri/src/mnemo2/mcp_server.rs (around line 1005). It returns `{ workers: [...], open_plans, running, waiting }` and must stay read-only: it never attaches the external lead and never drains notices (tests `summary_and_show_worker_are_read_only_and_open_the_worker`, `the_summary_names_a_claude_code_agent_workers_agent` in the same file).

Data sources (all exist, no new state):
- `TeamRuntime::check_activity()` (sync, src-tauri/src/mnemo2/team.rs ~2358) returns `CheckActivitySnapshot { running: Option<RunningCheck>, queue: Vec<QueuedCheck>, recent }` (src-tauri/src/mnemo2/team/check_activity.rs). `RunningCheck` has pub `kind: CheckRunKind` (serializes `worker`/`train`/`lead`), `worker_ids`, `started_ms`, `commands: Vec<String>`, `command_index: Option<usize>`, `command: Option<String>`; it also has a private `id`, so tests cannot construct it outside that module.
- `TeamRuntime::board_snapshot().await` returns `BoardSnapshot { plans: Vec<BoardPlanView> }`; `BoardPlanView { id, title, status: BoardStatus, steps: Vec<BoardStepView>, .. }`; `BoardStepView { step: BoardStep { number, header: Option<String>, text, done }, workers: Vec<BoardWorker { id, name, status: WorkerStatus }> }`. `summary` already calls `board_snapshot` once for `open_plans`; reuse that single call.

Decisions:
- The new data is one additive `lead` object on the summary JSON (wire shape in Interfaces). Older mods ignore it; the new mod treats a missing `lead` as "nothing to show" so it also works against an older Mnemo2.
- A plan step counts as the lead's when it is the plan's first step with `done == false` and every worker stamped on it is `merged`, `stopped` or `cancelled` (or it has none). Any other worker status is already visible as a worker row in the band, so it is not repeated.
- Rebuilds that restart Mnemo2 itself cannot be shown from Mnemo2 (it is not running); the lead posts chat updates for those. Out of scope here.
- No new HTTP route, no new MCP tool, no change to summary.rs.

Verification: `cargo test -p mnemo-app summary` and `cargo clippy -p mnemo-app --all-targets -- -D warnings` (Rust step); `claude plugin validate mnemo2/claude-desktop-mod/mnemo-workers` and `claude plugin test mnemo2/claude-desktop-mod/mnemo-workers` (mod step).

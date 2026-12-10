Three fixes to the lead's plan and dispatch path found while running plan ebcbdbef:
- a spec revision sent as `added` with revised_because is accepted;
- plan_create and plan_update can read their prose from a Markdown draft file instead of a large JSON string;
- an agent launched from a claude_agent block is registered even when the lead leaves out `isolation`.

Why: three problems the lead hit on 2026-12-10 while running plan ebcbdbef. Two are defects against behaviour the specs already require; one is a new input path. They are one implementation plan because they span the plan board, the plan tools and the team runtime.

1. Revision via `added`
- Symptom: plan_update with spec_deltas `added:[{requirement: R, revised_because, ...}]` for a requirement the SAME plan already added is refused with "ADDED requirement 'R' already exists in capability 'C'" (src/openspec/delta.rs:88). The plan-board requirement "Requirements revised during a plan keep their rejected versions" says a plan_update that ADDS or modifies such a requirement carries revised_because. Sending it under `modified` works.
- Cause: PlanBoard::update_with_sections (src/app/plan_board.rs ~1263) builds combined_deltas from the stored deltas plus the new ones (~1301) and runs validate_spec_deltas (~1309, defined ~2438). That applies each delta in turn with openspec::delta::apply, so a second ADDED R conflicts. This happens before revision_gate (~2410, called ~1313), which already treats added and modified alike.
- `modified` stacks a MODIFIED delta. consolidate_revisions (delta.rs:356) later folds the versions: the first operation wins (it stays ADDED), the last version's text is kept, and each earlier one becomes a "Superseded during plan" Decisions line.

2. Plan prose from a Markdown file
- Symptom: two plan_create calls of 18-21 KB (step specs full of quotes, backticks and code) failed client-side as invalid JSON before Mnemo saw them.
- Prose written to a file with a file tool needs no JSON escaping.
- Existing pieces:
  - drafts live in src/app/plan_drafts.rs (DRAFTS_DIR ".coding/tmp/plan-drafts", resolve_draft, save_draft);
  - PlanCreateTool (src/app/tool/workflow/board.rs ~351, execute ~429) calls plan_drafts::resolve_draft first;
  - PlanUpdateTool is at ~614 (UpdateArgs ~585, with `interface` a single Option<String>);
  - the MCP layer's call_tool (src-tauri/src/mnemo2/mcp_server.rs ~1631) also runs resolve_draft for plan_create (~1643) before its recall gate reads `kind` (~1651);
  - path validation: mnemo::tool::agent::sandbox::Sandbox::new(root).validate(path) (src/tool/agent/sandbox.rs ~116) canonicalises the path and refuses anything outside the root.
- PlanFile::parse (src/memory/plan_format.rs) is not usable for drafts: it drops multi-line step bodies and unknown ## sections. So drafts get their own small parser.

3. Agent launch registration
- Symptom: healWire01 was launched from its claude_agent block without `isolation: "worktree"` and stayed agent_phase awaiting_launch with no notice until a manual team_agent_started. The same happened to memJudge01 on 2026-12-07.
- The agent-workers requirement "Launched agents register themselves" says Mnemo finds and registers the launch, and sends a notice after three minutes if it cannot.
- Cause: the launch sweep (external_lead.rs sweep_launched_agents ~723, find_launched_agent in agent_watch.rs ~2175, which matches "on branch <branch>" in the agent's first prompt) runs only inside the watcher task that ensure_agent_watch starts (agent_watch.rs ~1254). The watcher exits when no worker keeps_watch.
- TeamRuntime::start_agent_worker (src-tauri/src/mnemo2/team/spawn.rs ~574, called from dispatch_locked, retry_agent_worker and start_audit_worker) never calls ensure_agent_watch.
- With isolation, the WorktreeCreate claim's register_agent starts the watcher. Without it, nothing does: no sweep and no three-minute notice.
- The sweep tests call sweep_launched_agents() directly, so they never noticed.

Constraints:
- The crates deny warnings; never add #[allow] or #[expect].
- Tests under src-tauri/src/mnemo2/team/** and runtime/** start their body with crate::mnemo2::test_budget::within_budget("<name>" or within_budget_sync("<name>" on the first line.
- Never commit .coding bookkeeping.

Verification:
- cargo test -p mnemo --lib app::plan_board
- cargo test -p mnemo --lib app::tool::workflow::board
- cargo test -p mnemo --lib app::plan_drafts
- cargo test -p mnemo-app --features mnemo2 --lib mnemo2::team::tests::agent_dispatch_tests
- cargo test -p mnemo-app --features mnemo2 --lib mnemo2::mcp_server
- cargo test --workspace
- cargo clippy --workspace --all-targets

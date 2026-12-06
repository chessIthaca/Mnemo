## Decisions

- 2026-12-06: no spec impact: mcp_server.rs (tool-suite) and plan_board.rs (worker-brief) are shared anchor files; no tool-suite or worker-brief behaviour changes. The changed behaviour is specified by this plan's plan-board and external-lead deltas.
- 2026-12-06: spec impact none confirmed for recallHold01: MissingRecall is an internal refactor of the existing recall gate (it names which search is missing). The behaviour it serves, holding the plan and running the missed search, is already specified by this plan's external-lead delta 'A missed recall is run for the lead and the plan is held'. (signals: 1: public type: src-tauri/src/mnemo2/team/external_lead.rs: pub enum MissingRecall {)
- 2026-12-06: spec impact none confirmed for specOwners01: SpecOwnersTool and PlanBoard::spec_owners are the new behaviour this plan's plan-board delta 'The lead can look up which capabilities govern files before planning' specifies. The runtime.rs line only registers that tool for the MCP lead. (signals: 1: public type: src/app/tool/workflow/board.rs: pub struct SpecOwnersTool {)
- 2026-12-06: spec drift d1 waived: The scenario's THEN still holds exactly: a refusal writes no plan file and no board row. The held draft is a git-ignored temp file under .coding/tmp/plan-drafts, and the draft requirement records it as such ('not board rows, so a refusal still writes no plan').

## Interfaces

- 2026-12-06: `src/app/plan_drafts.rs` (step 1 owns it) exports save_draft(root, &Value, Option<&str>) -> io::Result<String>, resolve_draft(root, Value) -> Result<Value, String>, discard_draft(root, &str), retry_hint(&str) -> String. Step 2 only calls them through mnemo::app::plan_drafts and never edits src/app/.

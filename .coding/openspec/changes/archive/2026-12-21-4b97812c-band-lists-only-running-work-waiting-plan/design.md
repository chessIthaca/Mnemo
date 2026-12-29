## Decisions

- 2026-12-21: no spec impact: Only external-lead's /lead/summary requirement changes (its delta is attached). tool-suite's tools and agent-workers' behaviour are untouched: claude_code.rs is named only as a file not to edit, and mcp_server.rs changes only the read-only summary's lead object.
- 2026-12-21: added step 3 (Integration check) because steps 1 and 2 ran in parallel

## Interfaces

- 2026-12-21: `/lead/summary` `lead.waiting_plans`: a non-negative integer, the number of open plans whose first unfinished step no live worker holds, counted in full; `lead.steps` keeps its shape and its cap of five. Step 1 produces it (`src-tauri/src/mnemo2/mcp_server.rs`); step 2 reads it as the optional `SummaryLead.waiting_plans?: number` and falls back to `steps.length` when it is absent. Step 1 owns `src-tauri/**`, step 2 owns `mnemo2/claude-desktop-mod/mnemo-workers/**`.

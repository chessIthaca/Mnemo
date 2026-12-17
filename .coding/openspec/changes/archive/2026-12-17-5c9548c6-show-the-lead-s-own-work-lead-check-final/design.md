## Decisions

- 2026-12-17: no spec impact: No MCP tool changes: only the read-only /lead/summary HTTP route gains a key, which the external-lead delta on this plan specifies; tool-suite behaviour is unchanged.
- 2026-12-17: added step 3 (Integration check) because steps 1 and 2 ran in parallel
- 2026-12-17: spec impact none confirmed for leadBand01: These are the mod's TypeScript mirror of the /lead/summary lead object, which this plan's external-lead delta already specifies; the no-spec-impact declaration covered only the tool-suite capability. (signals: 3: public type: mnemo2/claude-desktop-mod/mnemo-workers/types/index.d.ts: export type SummaryLeadCheck = {; public type: mnemo2/claude-desktop-mod/mnemo-workers/types/index.d.ts: export type SummaryLeadStep = {; public type: mnemo2/claude-desktop-mod/mnemo-workers/types/index.d.ts: export type SummaryLead = {)

## Interfaces

- 2026-12-17: `/lead/summary` JSON gains `lead`: `{ "check": null | { "kind": "lead"|"train"|"worker", "worker_ids": [string], "command": string|null, "command_number": number|null (1-based), "commands": number, "started_ms": number (epoch ms) }, "queued": number, "steps": [ { "plan_id": string, "plan_title": string, "step": number (1-based), "steps": number (plan's total), "header": string|null } ] }`. Step 1 produces it (src-tauri/src/mnemo2/mcp_server.rs); step 2 consumes it (mnemo2/claude-desktop-mod/mnemo-workers). Existing keys are unchanged; `lead` may be absent on older hosts.

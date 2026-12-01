## Decisions

- 2026-12-01: no spec impact: Only the external-lead capability's agent-worker behaviour changes, and its delta is attached; routing, tier ladder and worker brief behaviour in the shared team files is unchanged.
- 2026-12-01: added step 4 (Integration check) because steps 1 and 2 ran in parallel

## Interfaces

- 2026-12-01: Agent phase strings (D11) are the step 1 → step 2 contract: "awaiting_launch" | "running" | "stalled" | "finished" | "waiting_on_lead"; team_status `agent_phase` and the snapshot's `agent_phases` carry them; step 2 must not depend on any other backend change.
- 2026-12-01: File ownership: step 1 owns `src-tauri/src/mnemo2/team/**` and `src-tauri/src/mnemo2/team.rs`; step 2 owns `mnemo2/**` and `src-tauri/src/mnemo2/mcp_server.rs`.

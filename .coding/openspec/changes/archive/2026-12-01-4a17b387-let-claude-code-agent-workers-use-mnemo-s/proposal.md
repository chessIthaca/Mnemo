Claude Code agent workers and audit agents use Mnemo's read-only tools (memory_search, search, search_read, graph_*), and their calls never take the lead's notices or count toward the lead's recall gate.

\## Why
The user noticed that Claude Code agents rarely use Mnemo's memory and code-search tools. In plan e9cc916d three agents made 248 tool calls and none went to a Mnemo tool. The causes:
- The agent prompt (`agent_prompt` in `src-tauri/src/mnemo2/team/record.rs` ~line 592) says only "Do not use Mnemo's team_* or plan_* tools." It names no tool the agent may use. The audit prompt (~line 622) is the same.
- In a subagent the Mnemo tools are deferred and need a ToolSearch call first. Agents that are never told the tools exist don't do that.
- The audit agent `mnemo2/plugin/agents/mnemo-audit.md` has `tools: Read, Grep, Glob` only.

\## The trap this plan must handle
A subagent's MCP calls reach Mnemo2 through the lead's own MCP connection. In `src-tauri/src/mnemo2/mcp_server.rs` (~lines 1594–1640, inside the tool-call handler), every successful tool call:
- drains the external lead's notice queue (`drain_external_notices` → `current_notices`) and appends it as "Since your last call:" to the answer;
- for `memory_search`, also calls `record_external_memory_search`, which satisfies the lead's recall gate for `plan_create`.

So an agent calling `memory_search` today would take the lead's "worker finished" notices, which are then lost to the lead's waiter, and would open the lead's planning gate. Telling agents to use the tools without fixing this would break the lead.

\## Decisions
- D1 The read tools are `memory_search`, `search`, `search_read`, `graph_search`, `graph_context`, `graph_impact` and `graph_path` (the code-graph tools). Name them in one shared constant, e.g. `READ_ONLY_TOOLS: &[&str]` in mcp_server.rs. Check that each name really is served as an MCP tool, and drop any that is not.
- D2 A read tool never drains or appends notices, for anyone, lead included. The lead still gets notices on every other Mnemo tool call, from the waiter and through hooks. Update the server instructions line ~90 ("Notices arrive appended to Mnemo results…") to say team and plan tool results.
- D3 `memory_search` gains an optional `worker_id` string in its MCP schema. A call that passes it does not count as the lead's recall (`record_external_memory_search` is skipped) and is otherwise unchanged. A call without it behaves as today.
- D4 Agent prompt (`agent_prompt`): replace the single "Do not use Mnemo's team_* or plan_* tools." line with two lines:
  - "Use Mnemo's read tools before Grep and wide reads: memory_search (pass worker_id \"<worker id>\") for earlier decisions, bugs and how-tos; search, search_read and graph_context/graph_impact for code. Load them first with ToolSearch query \"select:mcp__plugin_mnemo_mnemo__memory_search,mcp__plugin_mnemo_mnemo__search,mcp__plugin_mnemo_mnemo__search_read,mcp__plugin_mnemo_mnemo__graph_context,mcp__plugin_mnemo_mnemo__graph_impact\"."
  - "Use no other Mnemo tool: no team_*, plan_*, memory_write or other writing tool."

  The worker id and the plugin's tool prefix come from the record and one constant. Keep the existing ToolSearch query format.
- D5 Audit prompt: the same two lines, adapted to its read-only role (it may not write anything).
- D6 `mnemo2/plugin/agents/mnemo-audit.md`: `tools:` adds the full MCP names of the read tools of D1. The body says it may use them and nothing that writes. Its checkout check is unaffected, because the read tools change no file in the checkout.

\## Spec
The worker-brief requirement "Agent prompts use no Mnemo tools" is replaced (see spec_deltas).

\## Verification
- `cargo test -p mnemo-app --features mnemo2 --lib -- mnemo2::team mnemo2::mcp_server`
- `cargo clippy -p mnemo-app --features mnemo2 --lib --tests -- -D warnings`
- Mnemo runs the full .coding/checks.toml on the final commit.

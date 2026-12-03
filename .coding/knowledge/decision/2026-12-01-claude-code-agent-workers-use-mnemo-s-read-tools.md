+++
title = "Claude Code agent workers use Mnemo's read tools; read calls never drain the lead's notices"
created = "2026-12-01"
evidence = "tests a_read_tool_leaves_the_lead_notices_queued, memory_search_with_worker_id_does_not_open_the_recall_gate, the_audit_agent_definition_lists_the_read_tools_and_no_writing_tool; probe toolProbe02 transcript"
+++

A Claude Code subagent's MCP calls reach Mnemo2 over the lead's own MCP connection, so before this any Mnemo tool call by an agent drained the lead's queued notices (worker-finished notices then never reached the lead's waiter) and its memory_search opened the lead's plan_create recall gate. Decision: the read tools in READ_ONLY_TOOLS (memory_search, search, search_read, graph_search/context/impact/path, src-tauri/src/mnemo2/mcp_server.rs) never drain or append notices for anyone; memory_search with a worker_id naming a known worker does not count as the lead's recall. Agent prompts (record.rs agent_prompt/audit_agent_prompt) name these tools with the exact ToolSearch select line and forbid every other Mnemo tool; the mnemo-audit agent's tools: lists them plus ToolSearch (MCP tools are deferred in subagents, so without ToolSearch an allowlisted MCP tool is unusable). Live check: a probe agent made 10 read-tool calls, leaked no notice, and its finished notice reached the waiter.

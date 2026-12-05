+++
title = "Claude Code is steered to Mnemo's code and memory tools"
created = "2026-11-02"
+++

In a Mnemo2 project, the Mnemo MCP server exposes the engine's `search` and `search_read`, next to graph_* and memory_*. They run on a sandbox at the project root with the shared engine's code graph and memory, so identifier queries answer from the graph and typed-knowledge queries from memory. Output is capped at 20 KB with a "narrow the query" note (mcp_server.rs CODE_SEARCH_OUTPUT_CAP). LEAD_INSTRUCTIONS tell the lead to use search / graph_* for code and memory_search for history before Grep or Glob. A PreToolUse hook on Grep|Glob (`mnemo2-mcp hint --pre-search`, src-tauri/src/bin/mnemo2_mcp/hooks.rs) adds a one-line hint naming the better Mnemo tool and its ToolSearch select string. It fires only for identifier patterns (snake_case, CamelCase, Type::member, a declaration keyword plus a name) and knowledge lookups (SPEC:/DECISION:/BUG:/HOW: or .coding/knowledge). It never blocks, and stays silent for prose, regexes, paths and non-Mnemo directories.

Amended 2026-12-02: The hint hook covers only the Grep and Glob tools. Shell grep inside Bash and the subagents a lead starts never trigger it, and subagents don't see the plugin's instructions. So LEAD_INSTRUCTIONS now says "never Grep, Glob or shell grep" and "Brief every subagent you start to do the same", and a test pins both phrases. The text is at Claude Code's 2048-byte cap, so the notices and waiter lines were shortened to make room.

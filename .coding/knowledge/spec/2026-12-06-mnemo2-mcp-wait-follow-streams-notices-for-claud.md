+++
title = "mnemo2-mcp wait --follow streams notices for Claude Code's Monitor"
created = "2026-12-06"
evidence = "tests/mcp_cli_e2e.rs follow tests; hooks_tests.rs"
+++

`mnemo2-mcp wait --follow --session <id>` keeps running and prints one `[mnemo] ...` line per notice (newlines inside a notice become ` ¶ `), flushed per line, so Claude Code's Monitor tool turns each into an event; no restart after every notice. It exits with a stopped line after 5 min unreachable, on detach/no_project, or when stdout fails. A pid marker `<config>/run/waiter-<pid>.json` (FollowMarker) lets the Stop and drain hooks count it as a running waiter. Waiter texts (waiter_lines, LEAD_INSTRUCTIONS, skill) put the follow command first. Code: src-tauri/mnemo2-app/src/mnemo2_mcp.rs (WaitArgs, WaitLoop::until), mnemo2_mcp/hooks.rs (follow, follow_line). Test-only env MNEMO2_MCP_FOLLOW_REACH_S shortens the unreachable limit.

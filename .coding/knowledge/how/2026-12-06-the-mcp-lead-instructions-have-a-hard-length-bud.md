+++
title = "the MCP lead instructions have a hard length budget with two helper paths"
created = "2026-12-06"
evidence = "Test mnemo2::mcp_server::tests::the_lead_instructions_fit_claude_codes_limit_and_name_the_waiter (src-tauri/src/mnemo2/mcp_server.rs); both length assertions were checked against the const with its escapes expanded and the two helper paths substituted."
+++

src-tauri/src/mnemo2/mcp_server.rs LEAD_INSTRUCTIONS (the MCP `initialize` brief) is size-tested twice: `the_lead_instructions_fit_claude_codes_limit_and_name_the_waiter` asserts under 2000 chars with HELPER = "C:/Tools/mnemo/mnemo2-mcp.exe" and under 2048 chars through a deep 136-char helper path. The const embeds `{helper}` TWICE (the Bash and PowerShell waiter forms), so the deep-path variant is 216 chars longer than the plain one and the plain text is the binding limit: keep it at or below about 1832 chars. Before writing a new bullet, measure both variants (expand the Rust escapes, substitute both helper paths) and trim or merge an existing bullet to make room; a bullet added without a trim fails the deep-path assertion even when the plain one still passes.

+++
title = "The Claude Desktop band shows the lead's own work from /lead/summary's lead object"
created = "2026-12-17"
evidence = "tests summary_lead_reports_the_running_check_and_queue, summary_lead_lists_the_next_step_no_live_worker_holds (mcp_server.rs); mod test 'a long lead check redraws with its new elapsed minute'"
sources = ["file:src-tauri/src/mnemo2/mcp_server.rs", "file:mnemo2/claude-desktop-mod/mnemo-workers/hooks/register.tsx"]
commit = "a015f47765e36927b8d7e952a88a9b30b83331ac"
status = "superseded"
+++

The read-only `/lead/summary` (McpServer::summary in src-tauri/src/mnemo2/mcp_server.rs, reached by `mnemo2-mcp team-summary --json`) carries `lead: { check: null|{kind lead|train|worker, worker_ids, command, command_number (1-based), commands, started_ms}, queued, steps: [{plan_id, plan_title, step, steps, header}] }`. A step is listed (max 5) when it is an open plan's first unfinished step and every worker on it is merged/stopped/cancelled (or none). The mnemo-workers mod (mnemo2/claude-desktop-mod/mnemo-workers) renders lead rows above the worker rows ("▶ Lead check · <cmd> (n/m) <elapsed> · +N queued", "◆ Lead · <plan> — step N/M: <header>", max 3) and stays visible with no workers; its refresh() dedup key includes the running check's elapsed minute so a long command redraws once a minute. A Mnemo2 restart (rebuild) cannot be shown by the band: the lead reports it in chat. The installed mod only changes after the mnemo plugin/mod is updated in Claude Code and a new session starts.

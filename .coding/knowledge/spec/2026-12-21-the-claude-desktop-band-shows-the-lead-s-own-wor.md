+++
title = "The Claude Desktop band shows the lead's own work from /lead/summary's lead object"
supersedes = "2026-12-17-the-claude-desktop-band-shows-the-lead-s-own-wor"
created = "2026-12-21"
evidence = "tests summary_lead_counts_every_waiting_plan_past_the_step_cap (mcp_server.rs); mod tests 'waiting plans alone keep the band hidden', 'the band ends with the number of waiting plans' (claude plugin test, 21 pass); `claude plugin list` shows mnemo-workers read from ~/.mnemo/claude-plugin/mnemo-workers"
sources = ["file:src-tauri/src/mnemo2/mcp_server.rs", "file:mnemo2/claude-desktop-mod/mnemo-workers/hooks/register.tsx", "file:src-tauri/src/mnemo2/claude_code.rs", "test:summary_lead_counts_every_waiting_plan_past_the_step_cap", "plan:4b97812c"]
commit = "29e74e30f351e3dc96e804e6ecfad6ec7b5298ae"
+++

The read-only `/lead/summary` answer (McpServer::summary in src-tauri/src/mnemo2/mcp_server.rs, reached by `mnemo2-mcp team-summary --json`) carries a lead object, built by summary_lead. Its fields:

- check: null, or the running run (kind lead|train|worker|command, worker_ids, command, command_number counted from 1, commands, started_ms, output_tail, finished).
- queued.
- last.
- steps: [{plan_id, plan_title, step, steps, header}]. Each entry is an open plan's first unfinished step whose workers are all merged, stopped or cancelled, or which has no worker. The list stops at 5 (SUMMARY_LEAD_STEPS).
- waiting_plans: the full count of such plans, not capped.

What the mnemo-workers mod (mnemo2/claude-desktop-mod/mnemo-workers/hooks/register.tsx) shows:

- Lead rows only for real activity: "▶ Lead check · <cmd> (n/m) <elapsed> · +N queued" (or Merge check, Check <id>, Lead run), or "◆ N check runs queued".
- Then the worker rows.
- Then one last line, "◆ N plans waiting" ("1 plan waiting"; nothing for 0). waitingPlans(lead) counts waiting_plans, or steps.length from an older Mnemo2.

Waiting plans alone are not lead activity (hasLeadActivity), so they never show the band, and statusText's ◆ counts only the shown workers that are not active.

Why: a "◆ Lead · <plan> — step N/M" row per plan looked like a running agent. With several open plans the band always showed three such rows, and closing one plan only brought up the next.

refresh()'s dedup key includes the running check's elapsed minute, so a long command redraws once a minute.

Reaching Claude Code: Claude Code reads the installed mod from ~/.mnemo/claude-plugin/mnemo-workers. Mnemo2 writes that folder from copies of the mod files built into the app (include_str! in claude_code.rs). A mod change therefore reaches the app only after three things: a rebuilt Mnemo2 rewrites the folder, plugin.json's version is bumped (claude plugin update mnemo-workers@mnemo only takes a new version), and a new session starts.

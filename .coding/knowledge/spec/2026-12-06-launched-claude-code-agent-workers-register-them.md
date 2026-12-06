+++
title = "Launched Claude Code agent workers register themselves (launch sweep)"
created = "2026-12-06"
evidence = "agent_dispatch_tests.rs a_launched_agent_is_registered_without_team_agent_started; audit_agent_tests.rs the_launch_sweep_leaves_an_unclaimed_audit_alone"
+++

While an external lead is attached, the agent watcher wakes every 10 s (LAUNCH_SWEEP_INTERVAL; full watch pass still every 60 s) and runs TeamRuntime::sweep_launched_agents: for each local agent worker waiting for its launch (never audits) it uses register_launched_agent (find_launched_agent under ~/.claude/projects, same taken exclusion, agent_started path) under a try_lock of merge_lock, and sends the notice "<id>: its Claude Code agent <agent_id> was found and registered; no team_agent_started needed." A worker unfound 3 min (UNFOUND_AGENT_MS) after agent_since_ms gets one notice per launch window asking for team_agent_started. team_agent_started for an already-registered same id is a no-op ("already registered"). Audit agents register only through the gated WorktreeCreate claim (a transcript naming the branch does not prove the agent type). claude_agent blocks carry an `instruction` field saying Mnemo registers and follows the agent; team_agent_done is only for a failed run or a fuller report. Code: src-tauri/src/mnemo2/team/external_lead.rs, agent_watch.rs.

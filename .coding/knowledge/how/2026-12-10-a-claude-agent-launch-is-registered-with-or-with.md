+++
title = "a claude_agent launch is registered with or without isolation; the dispatch starts the launch sweep"
supersedes = "2026-12-07-launch-a-claude-agent-dispatch-with-the-block-s"
created = "2026-12-10"
evidence = "tests a_dispatched_agent_worker_starts_the_watch and an_agent_launched_without_isolation_is_found_by_the_sweep"
sources = ["file:src-tauri/src/mnemo2/team/spawn.rs", "file:src-tauri/src/mnemo2/team/agent_watch.rs", "file:src-tauri/src/mnemo2/team/external_lead.rs"]
commit = "f2bdd54c26faf77dd5002e564fe6bd3cdc03d66b"
+++

When team_dispatch (or team_audit_dispatch) answers with a claude_agent block, launch the Agent with the block's fields. `isolation: "worktree"` lets the WorktreeCreate hook bind the agent to its pool checkout at once. Without it, the agent still works in the pool checkout its prompt names.

Mnemo registers the launch either way:
- TeamRuntime::start_agent_worker ends with ensure_agent_watch.
- The watcher's launch sweep (sweep_launched_agents → find_launched_agent) finds the agent's transcript under ~/.claude/projects/*/*/subagents/ by the "on branch <branch>" line of its prompt within about 10 s, and registers it.
- A worker still unfound three minutes after dispatch gets one notice naming team_agent_started.

Before that fix, only a WorktreeCreate claim started the watcher. A launch without isolation then sat at agent_phase awaiting_launch with no notice (healWire01 and memJudge01). Recovery is team_agent_started with the agent id.

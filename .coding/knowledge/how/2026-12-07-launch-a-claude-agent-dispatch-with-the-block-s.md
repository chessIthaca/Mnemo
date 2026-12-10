+++
title = "launch a claude_agent dispatch with the block's isolation, or Mnemo never binds the agent"
created = "2026-12-07"
evidence = "2026-12-07: worker memJudge01 was launched without isolation and stayed awaiting_launch; team_agent_done recovered it."
status = "superseded"
+++

When team_dispatch (or team_audit_dispatch) answers with a claude_agent block, launch the Agent with every field the block gives, including `isolation: "worktree"`. Mnemo binds the agent to the worker through the WorktreeCreate hook that isolation triggers. Without it the worker stays `agent_phase: awaiting_launch`: the agent works and commits normally, but Mnemo never sees it finish, and team_review is refused with "has not finished". Recovery: call team_agent_done with the agent's report. That finishes the worker, and review, checks and merge then work as usual.

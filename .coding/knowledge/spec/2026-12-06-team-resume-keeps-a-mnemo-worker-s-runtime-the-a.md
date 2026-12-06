+++
title = "team_resume keeps a Mnemo worker's runtime; the agent hand-off is opt-in with claude_agent: true"
created = "2026-12-06"
evidence = "User decision 2026-12-06; test team_resume_keeps_a_mnemo_worker_on_its_runtime (agent_dispatch_tests.rs)"
+++

While Claude Code leads, team_resume of a non-audit Mnemo worker onto a tier that runs as a Claude Code agent (e.g. high) resumes it on that tier's Mnemo model. It hands the step to the lead's agent (answer: claude_agent block) only with `claude_agent: true`. A plain resume never consults the 3-agent cap.

claude_agent: true is refused:
- with a pinned model;
- without a tier;
- on a tier that does not run as an agent.

Unchanged:
- An unreported audit still goes to the audit agent on resume.
- Auto escalation and the usage-limit fold-over still hand off (escalation.rs calls hand_to_agent_locked directly).

Code: control.rs resume_on_tier (ResumeChoice.agent), lead_tools.rs team_resume_tool.

Why: a FactoryGame Mnemo-run glm-5.3 worker, resumed after a rebuild, was refused by the agent cap instead of continuing on its model.

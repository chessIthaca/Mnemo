## Decisions

- 2026-12-06: no spec impact: The behaviour change is team_resume's routing, covered by the external-lead delta. control.rs changes only that path, not the worker brief. agent_watch.rs changes only the wording of the hand-back recovery line to name claude_agent: true; agent-workers behaviour is unchanged.

## Interfaces

- 2026-12-06: team_resume argument claude_agent: bool (default false); ResumeChoice.agent: bool.

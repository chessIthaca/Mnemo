## ADDED Requirements

### Requirement: team_resume keeps a Mnemo-run worker's runtime
While Claude Code leads, team_resume of a non-audit Mnemo worker onto a tier that runs as a Claude Code agent SHALL resume the worker on that tier's Mnemo model unless the lead passes claude_agent: true; with claude_agent: true it SHALL hand the step to the lead's agent and answer with the claude_agent block. Escalation and the usage-limit resume SHALL hand off as before.

**Why:** A lead resuming an interrupted Mnemo worker (for example after a Mnemo rebuild) wants it to continue where it ran; turning it into an agent changed its runtime unasked and hit the 3-agent cap. Rejected: falling back only at the cap (still changes runtime silently).

**Decisions:**
- User decision 2026-12-06: keep its runtime; the agent hand-off on team_resume is opt-in.

#### Scenario: plain resume stays on Mnemo
- **WHEN** the lead calls team_resume with tier high and no claude_agent for a Mnemo-run worker
- **THEN** the worker resumes on the high tier's Mnemo model and the answer carries no claude_agent block

#### Scenario: opt-in hand-off
- **WHEN** the lead calls team_resume with tier high and claude_agent true
- **THEN** the answer carries the claude_agent block and the worker becomes an agent worker


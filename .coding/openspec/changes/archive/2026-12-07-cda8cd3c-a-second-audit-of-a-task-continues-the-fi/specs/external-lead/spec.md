## ADDED Requirements

### Requirement: team_audit_dispatch says whether it continued an audit
team_audit_dispatch SHALL accept a `fresh` boolean and its answer SHALL state either which audit the new one continues or that it is a fresh audit and why; for a continued Claude Code audit agent the answer SHALL ask the lead to SendMessage that agent rather than launch a new one.

**Why:** The lead must know whether to launch a new agent or message an existing one; launching a fresh agent for a continuation would waste the kept context, and messaging a gone agent would stall the audit.

#### Scenario: Agent audit continued
- **WHEN** the earlier audit ran as the lead's Claude Code agent and the new one would too
- **THEN** the answer carries continue_agent with that agent's id and no launch token


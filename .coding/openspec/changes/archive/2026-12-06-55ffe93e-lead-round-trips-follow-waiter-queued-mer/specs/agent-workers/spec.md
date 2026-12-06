## ADDED Requirements

### Requirement: Launched agents register themselves
While a lead is attached, Mnemo SHALL find a launched Claude Code agent for every agent worker or audit waiting for its launch and register it without team_agent_started, notifying the lead; a worker still unfound three minutes after dispatch SHALL get one notice asking for team_agent_started, and registering an already registered agent again MUST be a no-op.

**Why:** The lead called team_agent_started (and team_agent_done) for every claude_agent dispatch and audit, about 300 calls in FactoryGame, although Mnemo can already find a launched agent's transcript and follow it to its end. Rejected: removing team_agent_started (needed when the search fails).

#### Scenario: Agent launched
- **WHEN** the lead launches the Agent from a claude_agent block
- **THEN** Mnemo registers it and sends a notice
- **AND** the lead makes no team_agent_started call


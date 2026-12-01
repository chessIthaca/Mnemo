## ADDED Requirements

### Requirement: Agent workers are followed across turn ends
Mnemo SHALL keep following a local Claude Code agent worker whose run it closed. When the agent's transcript gains a new assistant record after the run closed, Mnemo SHALL move a Completed worker back to work by itself, so its earlier finished notice is no longer delivered. team_agent_started SHALL accept a Completed, InReview or Conflict agent worker and move it back to work. A read_back agent worker that ended its question turn SHALL show the agent phase waiting_on_lead until the lead answers.

#### Scenario: Resumed by SendMessage
- **WHEN** an agent worker's run was closed and the worker is Completed
- **WHEN** the lead continues the same agent with SendMessage and the agent writes again
- **THEN** the next watcher pass moves the worker back to Working with agent phase running
- **AND** a queued finished notice for the closed run is not delivered

#### Scenario: Re-registration after a turn end
- **WHEN** team_agent_started is called for a Completed agent worker
- **THEN** the registration is accepted and the worker works again

#### Scenario: Read-back questions
- **WHEN** a read_back agent worker ends its first turn before the lead has answered
- **THEN** team_status shows agent phase waiting_on_lead


## ADDED Requirements

### Requirement: Lead tool replies are short by default
The claude_agent block SHALL hand the agent its full prompt as a file under .coding/tmp/agent-prompts/ with a prompt of at most 1,200 characters pointing to it; team_status detail SHALL omit the opening prompt and brief unless asked with include; and the stale-base report SHALL name the team_integrate call that brings the worker up to date.

**Why:** Dispatch and audit replies carried the whole agent prompt (median 7 kB and 30 kB, 4 MB in total in FactoryGame), filling the lead's context and forcing compactions; and the lead never used team_integrate because the stale-base line did not name it, though the skill did. Hints at the moment of decision work, long documents do not. Rejected: dropping the prompt (the agent needs it).

#### Scenario: Audit dispatch
- **WHEN** the lead calls team_audit_dispatch
- **THEN** the reply is under 4 kB
- **AND** the agent prompt names the prompt file

#### Scenario: Stale worker
- **WHEN** team_merge reports stale_base for a worker
- **THEN** the line names team_integrate with that worker id and the lead branch


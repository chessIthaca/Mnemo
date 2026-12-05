## ADDED Requirements

### Requirement: Agent prompts allow only Mnemo's read tools
The prompt of an agent worker SHALL tell the agent to commit on its branch in its own checkout, SHALL name Mnemo's read tools (memory_search with the worker's id, search, search_read, graph_context, graph_impact) with the ToolSearch line that loads them, SHALL forbid every other Mnemo tool, and SHALL NOT ask it to change directory into a checkout.

#### Scenario: Agent prompt with read tools
- **WHEN** an agent-tier step is dispatched
- **THEN** the claude_agent prompt names the branch and the read tools with their ToolSearch line
- **AND** it allows no team_*, plan_* or writing tool and has no cd rule

## REMOVED Requirements

### Requirement: Agent prompts use no Mnemo tools
Agents should use Mnemo's read-only memory and code-search tools; only the team, plan and writing tools stay off limits.


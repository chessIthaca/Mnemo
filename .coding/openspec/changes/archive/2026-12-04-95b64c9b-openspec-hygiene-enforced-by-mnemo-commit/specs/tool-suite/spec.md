## ADDED Requirements

### Requirement: Spec hygiene tools are available to the lead
The MCP server SHALL expose plan_spec_finding, plan_backfill_spec and spec_hygiene to the lead alongside the other plan tools, and team_merge SHALL accept spec_impact_reason.

**Why:** Drift findings, backfills and the hygiene report are only enforceable if the lead can act on them from Claude Code; a gate whose remedy tool is not reachable would just block plans.

#### Scenario: The tools are listed
- **WHEN** the lead lists Mnemo's tools
- **THEN** plan_spec_finding, plan_backfill_spec and spec_hygiene are present


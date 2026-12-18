# external-lead: text before plan 8a3f8b06

### Requirement: The read-only summary shows the lead's own work
The read-only `/lead/summary` answer SHALL carry a `lead` object with the running check run (kind, workers, current command and its 1-based number, command count, start time) or null, the number of queued check runs, and, per open plan, its first unfinished step when every worker on that step is merged, stopped or cancelled or it has none. Producing it MUST NOT attach the external lead or drain notices.

**Why:** The Claude Desktop band read only workers, so once the last worker merged it went empty while the lead ran the lead check, rebuild and QA, and a remote user saw silence for 20+ minutes. A separate route or MCP tool was rejected: the band already polls this read-only summary, and an additive key keeps older mods working.

**Decisions:**
- A step is the lead's only when no live worker holds it; steps a worker holds already show as worker rows.
- Rebuilds that restart Mnemo2 are out of scope: Mnemo2 cannot report while it is down; the lead reports those in chat.

**History:**
- 2026-12-17 · added · plan 5c9548c6 "Show the lead's own work (lead check, final plan steps) in the Claude Desktop Mnemo band" · Added the lead object to the read-only summary for the Claude Desktop band. · [change](../../changes/archive/2026-12-17-5c9548c6-show-the-lead-s-own-work-lead-check-final/)

#### Scenario: Lead check running
- **WHEN** the lead check runs its third of seven commands and two runs wait
- **THEN** the summary's lead.check has kind lead, command_number 3 and commands 7
- **AND** lead.queued is 2

#### Scenario: Final step waits on the lead
- **WHEN** an open plan's last unfinished step has only a merged worker
- **THEN** lead.steps lists that plan's id, title, step number, total steps and header
- **AND** the summary call leaves the external lead detached and the notice queue unchanged

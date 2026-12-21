# external-lead: text before plan 4b97812c

### Requirement: The read-only summary shows the lead's own work
The read-only `/lead/summary` answer SHALL carry a `lead` object with the running check run (kind, workers, current command and its 1-based number, command count, start time, the last 40 lines of its output tail capped at 8 KiB, and the commands it already finished with status and duration) or null, the number of queued check runs, the newest finished run (kind, workers, result, times, commands, note) or null, and, per open plan, its first unfinished step when every worker on that step is merged, stopped or cancelled or it has none. Producing it MUST NOT attach the external lead or drain notices.

**Why:** The Claude Desktop band read only workers, so once the last worker merged it went empty while the lead ran the lead check, rebuild and QA, and a remote user saw silence for 20+ minutes. The docked output pane needs the live tail, the finished commands and the last result from the same poll. A separate route or MCP tool was rejected: the mod already polls this read-only summary, and additive keys keep older mods working.

**Decisions:**
- A step is the lead's only when no live worker holds it; steps a worker holds already show as worker rows.
- Rebuilds that restart Mnemo2 are out of scope here: Mnemo2 cannot report while it is down; the rebuild script writes a log the pane reads instead.
- The tail is trimmed to 40 lines / 8 KiB so a 4-second poll stays small.

**History:**
- 2026-12-17 · added · plan 5c9548c6 "Show the lead's own work (lead check, final plan steps) in the Claude Desktop Mnemo band" · Added the lead object to the read-only summary for the Claude Desktop band. · [change](../../changes/archive/2026-12-17-5c9548c6-show-the-lead-s-own-work-lead-check-final/)
- 2026-12-18 · modified · plan 8a3f8b06 "Live output pane: lead_run tool, output tail in the summary, rebuild log, Claude Desktop pane" · Added the output tail, finished commands and the last finished run for the output pane. · [change](../../changes/archive/2026-12-18-8a3f8b06-live-output-pane-lead-run-tool-output-tai/)

#### Scenario: Lead check running
- **WHEN** the lead check runs its third of seven commands and two runs wait
- **THEN** the summary's lead.check has kind lead, command_number 3 and commands 7
- **AND** lead.check.finished lists the two finished commands with status and duration
- **AND** lead.queued is 2
- **AND** lead.check.output_tail holds at most the last 40 lines

#### Scenario: Last run after it finished
- **WHEN** no check runs and the newest finished run passed
- **THEN** lead.check is null and lead.last.result is passed with its commands

#### Scenario: Final step waits on the lead
- **WHEN** an open plan's last unfinished step has only a merged worker
- **THEN** lead.steps lists that plan's id, title, step number, total steps and header
- **AND** the summary call leaves the external lead detached and the notice queue unchanged

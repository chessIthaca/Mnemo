## MODIFIED Requirements

### Requirement: The read-only summary shows the lead's own work
The read-only `/lead/summary` answer SHALL carry a `lead` object with the running check run (kind, workers, current command and its 1-based number, command count, start time, the last 40 lines of its output tail capped at 8 KiB, and the commands it already finished with status and duration) or null, the number of queued check runs, the newest finished run (kind, workers, result, times, commands, note) or null, per open plan its first unfinished step when every worker on that step is merged, stopped or cancelled or it has none (at most five such steps), and `waiting_plans`, the full number of open plans with such a step. Producing it MUST NOT attach the external lead or drain notices.

**Why:** The Claude Desktop band read only workers, so once the last worker merged it went empty while the lead ran the lead check, rebuild and QA; the docked output pane needs the live tail, the finished commands and the last result from the same poll. Later the band's one row per waiting plan step looked like running agents and always filled three rows with several open plans, so the band now shows one count line instead, and that count must stay right past the five listed steps. A separate route or MCP tool was rejected (the mod already polls this read-only summary, and additive keys keep older mods working); counting only the capped step list was rejected because it reads 5 with seven waiting plans.

**Decisions:**
- A step is the lead's only when no live worker holds it; steps a worker holds already show as worker rows.
- Rebuilds that restart Mnemo2 are out of scope here: Mnemo2 cannot report while it is down; the rebuild script writes a log the pane reads instead.
- The tail is trimmed to 40 lines / 8 KiB so a 4-second poll stays small.
- `waiting_plans` counts every lead-held plan while `steps` keeps its cap of five, so mods that still draw step rows keep working; a mod reading an older summary falls back to the step count.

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
- **AND** lead.waiting_plans counts that plan
- **AND** the summary call leaves the external lead detached and the notice queue unchanged

#### Scenario: More plans wait than the step list shows
- **WHEN** seven open plans each have a next step no live worker holds
- **THEN** lead.steps lists five of them
- **AND** lead.waiting_plans is 7


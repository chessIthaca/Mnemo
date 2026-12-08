# worker-lifecycle: text before plan 54aef4be

### Requirement: A worker is a persisted record with one lifecycle status
Every worker SHALL be one record in the project's `team.json` ledger, and each record SHALL carry exactly one lifecycle status from the fixed set: `dispatching`, `working`, `needs_you`, `idle`, `paused`, `interrupted`, `completed`, `stopped`, `failed`, `in_review`, `fixing`, `merging`, `merged`, `conflict`, `cancelled`. Whether a worker has work in progress SHALL be answered from that status through one shared predicate, so the MCP summaries, the snapshot's counters and the machine-wide overview cannot count the same team differently. A record written by an older Mnemo SHALL load with defaults for every field it predates, and a `team.json` that cannot be decoded SHALL fail the load instead of starting from an empty team.

**Why:** A worker outlives the message that dispatched it, and the app may be restarted while a turn is in flight, so the record — not a chat tab and not a window's memory — is the only durable description of the work in flight. The status set is written down once because the lead reads it from three surfaces (`team_status`, the window snapshot, the machine-wide instances overview) and a second list of "running" statuses is how those surfaces begin to disagree about whether a worker is busy. The load rule is the other half of that bet: the ledger is the only copy of the team on disk, so a decode failure that quietly produced an empty team would orphan every checkout and branch the records still point at, while a refused load leaves the file for the next start and for a human.

**Decisions:**
- One status enum in `src-tauri/src/mnemo2/team/record.rs` with `is_running()` and `waiting_on_user()` as its only predicates; no caller keeps its own status list.
- A field an older record does not carry decodes with its default (the pre-tiers backup and the `laya_tier` legacy field), because an upgrade must never make the team unloadable.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · the `WorkerStatus` enum and the `team.json` store in `src-tauri/src/mnemo2/team/record.rs` and `team/persistence.rs`; SPEC 8bdd320b (Mission Control reads the ledger) and plan e9cc916d (a resumed agent keeps its record)

#### Scenario: A dispatched worker is in the ledger
- **WHEN** the lead dispatches a worker
- **THEN** a record exists in `team.json` with status `dispatching`, its branch and its tier
- **AND** the Mission Control list shows it without a reload of the project

#### Scenario: An older ledger still loads
- **WHEN** a `team.json` written before a field existed is loaded
- **THEN** every record decodes with that field's default
- **AND** no worker is dropped from the team

#### Scenario: A busy worker is counted once
- **WHEN** a summary counts the workers with work in progress
- **THEN** it counts the statuses the shared predicate reports
- **AND** the snapshot's active count agrees with it

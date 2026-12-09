## MODIFIED Requirements

### Requirement: A worker is a persisted record with one lifecycle status
Every worker SHALL be one record in the project's `team.json` ledger, and each record SHALL carry exactly one lifecycle status from the fixed set: `dispatching`, `working`, `needs_you`, `idle`, `paused`, `interrupted`, `completed`, `stopped`, `failed`, `in_review`, `fixing`, `merging`, `merged`, `conflict`, `cancelled`. Whether a worker has work in progress SHALL be answered from that status through one shared predicate, so the MCP summaries, the snapshot's counters and the machine-wide overview cannot count the same team differently. A record written by an older Mnemo SHALL load with defaults for every field it predates. Every save SHALL write the new ledger to disk before it replaces `team.json` and SHALL keep the ledger it replaces as `team.json.bak` whenever that backup step succeeds; a backup step that fails SHALL be logged and SHALL NOT fail the save. When `team.json` cannot be decoded and `team.json.bak` can, the damaged file SHALL be kept aside as `team.json.corrupt` and the team loaded from `team.json.bak`; when neither decodes, the load SHALL fail without changing any file, never starting from an empty team.

**Why:** On 2026-12-08 a hard reboot left team.json as 431 KB of zero bytes: the save renamed its unsynced temp over the ledger, NTFS kept the rename but not the data, and the save had deleted team.json.bak because it considered the backup redundant. Mnemo2 refused the project and every worker record was lost. Syncing before the replace closes the window, and keeping the previous ledger as the backup turns any remaining damage into the loss of one save instead of the whole team. Writing a journal of record changes was rejected as far larger than the problem; refusing the load without a backup is kept, because an empty team would orphan every checkout.

**Decisions:**
- The backup is a hard link to the replaced ledger (a synced copy where links are unavailable), so keeping it costs no extra write of the ledger's bytes.
- A failed backup step is logged and the save still succeeds: losing the backup is better than losing the save.
- A damaged primary is renamed to team.json.corrupt only when the backup decodes, and never deleted, so a human can still inspect it; with no usable backup nothing is touched.
- Superseded during plan 54aef4be: "Every worker SHALL be one record in the project's `team.json` ledger, and each record SHALL carry exactly one lifecycle status from the fixed set: `dispatching`…" — rejected because The close-time drift pass found the text contradicting its own 'No usable backup still refuses' scenario (the corrupt rename happens only with a decodable backup) and its own decision that a failed backup step must not fail the save; the text now states both conditions.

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

#### Scenario: A zeroed ledger loads from the backup
- **WHEN** two saves have run
- **WHEN** team.json is then overwritten with zero bytes
- **THEN** the team loads as it was after the first save
- **AND** the zeroed file is kept as team.json.corrupt

#### Scenario: No usable backup still refuses
- **WHEN** team.json cannot be decoded
- **WHEN** no team.json.bak decodes
- **THEN** the load fails and no file is changed


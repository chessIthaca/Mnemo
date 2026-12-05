## ADDED Requirements

### Requirement: team_status shows spec hygiene
team_status SHALL include a spec_hygiene line counting unowned files, uncommitted spec files, open drift findings and plans needing backfill whenever any count is non-zero, computed at most once a minute.

**Why:** The lead reads team_status constantly but never looked at git status of .coding/openspec or at ownership gaps, which is how FactoryGame's uncommitted spec merge and unowned monster code went unnoticed. A one-line summary there makes the debt visible without slowing the call.

#### Scenario: Hygiene debt is shown
- **WHEN** a spec file is uncommitted
- **THEN** team_status carries spec_hygiene with 'uncommitted spec files 1'

#### Scenario: A clean project shows nothing
- **WHEN** all counts are zero
- **THEN** team_status has no spec_hygiene field


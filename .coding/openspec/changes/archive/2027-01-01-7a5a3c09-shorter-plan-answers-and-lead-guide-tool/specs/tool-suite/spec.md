## ADDED Requirements

### Requirement: Every Mnemo tool offered to Claude Code says what it is and whether it changes something
Every tool that Mnemo offers to Claude Code SHALL carry a title and readOnlyHint, and destructiveHint when it is not read-only. A tool SHALL be marked read-only only when a call changes no project file, branch, worker, plan, host or record, and destructive when a call ends, removes, undoes or retires something. A tool without an entry in the table of titles MUST be reported as changing and destructive.

**Why:** Claude Code shows the title to the user and uses the hints to decide what may run side by side or without asking. Until now only the two tools that need approval had hints and none had a title, so a pure lookup looked as risky as a merge. Rejected: deriving the hint from the approval level alone, because many tools that run without approval still change a plan or a worker.

**Decisions:**
- Counting a use is no change: becoming the lead, the recall gate, a record's strength.
- team_hosts keeps one tool for listing and changing hosts and is marked destructive as a whole.

#### Scenario: Listing tools
- **WHEN** Claude Code lists Mnemo's tools
- **THEN** each has a title and readOnlyHint
- **AND** team_status is read-only and team_delete is destructive

#### Scenario: A forgotten tool
- **WHEN** a new tool is offered without an entry in the table
- **THEN** it is reported as not read-only and destructive


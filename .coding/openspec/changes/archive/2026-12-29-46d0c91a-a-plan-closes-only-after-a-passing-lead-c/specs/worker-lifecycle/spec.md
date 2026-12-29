## ADDED Requirements

### Requirement: The ledger answers a plan's close evidence
The team ledger SHALL answer a plan's close evidence from the worker records and the repository: the plan's landed merge commits by the landed test, oldest first; whether every one of them, at least one, changed Markdown files only against its first parent; and whether .coding/checks.toml configures any lead-check command. The answer SHALL be the same whichever ledger the close runs through, and a Git error SHALL count as a change that is not Markdown-only.

**Why:** A plan closes through three paths, a merge, a lead check and plan_step_done, each with its own ledger over the same records, and the close gates must not pass on one path and refuse on another. Reading the landed merges through the one landed test keeps a reverted merge out of the evidence. Storing a docs-only flag on each merge record was rejected because older records carry no flag; reading the diff when the close runs needs no migration.

#### Scenario: A reverted merge drops out
- **WHEN** one of a plan's two merges was reverted
- **THEN** the close evidence lists only the other merge

#### Scenario: A Git error is not docs-only
- **WHEN** the diff of a plan's merge cannot be read
- **THEN** the close evidence says the plan is not docs-only


## ADDED Requirements

### Requirement: A failed check's notice leads with the failing tests
A check-run notice SHALL keep its subject line and counts first, then list its failing commands before its no-result and passing ones, and a failing cargo test command's line SHALL name its failing tests (up to five, then a count of the rest) instead of only cargo's target summary, followed by the failure excerpt with the failing test lines and their panic messages.

**Why:** Claude Code's Monitor tool cuts a notice line at about 500 characters, and the FactoryGame lead's failed-check notice said only '1 target failed: fg_actors', so it reran a whole crate to find the test. Naming the failing tests in the command's line and putting failing commands first puts what the lead acts on inside the part it sees; the full detail stays in team_status.

#### Scenario: A failing test is named up front
- **WHEN** a lead check's cargo test fails test fg_actors::a::b with a WALL-CLOCK TIMEOUT panic
- **THEN** the notice's first 500 characters name fg_actors::a::b and the panic message

#### Scenario: Failures before passes
- **WHEN** a run has two passing commands and one failing command
- **THEN** the failing command's block comes before both passing lines


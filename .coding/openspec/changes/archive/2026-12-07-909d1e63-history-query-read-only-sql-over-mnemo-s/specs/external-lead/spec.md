## ADDED Requirements

### Requirement: The lead can query Mnemo's history with read-only SQL
Mnemo SHALL offer the lead a `history_query` tool that answers one read-only SELECT or WITH statement over an in-memory database built from the project's own history files (model calls, routing events, review findings, the live workers and their checks, the plan board and the backlog), SHALL describe the tables when called without a statement, SHALL refuse any statement that writes, attaches, sets a pragma or is a second statement, SHALL stop a query after 5 seconds, and SHALL return at most 200 rows with cells cut to 300 characters, saying when it cut.

**Why:** Questions about Mnemo's own behaviour (slow model calls, failing tests, tier outcomes) meant reading multi-megabyte JSON logs by hand. A query surface over the lossless logs answers them in one call, and research on agent memory found agentic SQL over raw logs beats curated summaries. Rejected: a fixed set of reports (cannot anticipate questions) and writing a persistent database (a second source of truth that drifts from the logs).

**Decisions:**
- The database is rebuilt in memory from the files, never stored.
- Every table keeps the source JSON in a raw column for json_extract.
- Lead-only for now; workers do not get it.

#### Scenario: Describe the history
- **WHEN** the lead calls history_query without sql
- **THEN** the answer lists every table with its columns, row count and sample rows

#### Scenario: A write is refused
- **WHEN** the lead sends DELETE FROM findings
- **THEN** the call fails with a read-only message and the files are unchanged

#### Scenario: A large result is capped
- **WHEN** a query returns more than 200 rows
- **THEN** 200 rows are shown and the total is named


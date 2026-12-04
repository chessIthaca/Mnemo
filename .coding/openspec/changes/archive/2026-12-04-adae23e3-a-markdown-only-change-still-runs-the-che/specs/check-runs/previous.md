# check-runs: text before plan adae23e3

### Requirement: A run skips the commands a change cannot affect
A run SHALL read the change it is checking against the merge base and skip a command whose `[paths]` globs match no changed path, and SHALL skip every command for a Markdown-only change. A run SHALL NOT skip anything when the change is unknown or empty, when `.coding/checks.toml` itself changed, or when any non-Markdown path matches no command's globs at all.

**Why:** The slowest part of a worker's turn was running the whole battery for a diff that touched one frontend file or one paragraph of documentation. Path scoping gives back most of that time while the safety case stays simple: the three fallbacks all run everything, so an unknown diff, an edited checks file and a path no command claims can only ever add work, never hide it. That asymmetry is the point — a skip that is wrong costs a missed failure, so the rule fails towards running.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `skip_reasons`/`worker_changes`/`globs_for` in `src-tauri/src/mnemo2/team/check_run.rs:686-738`; plan 7c6fc048 (path-filtered trains) and HOW from plan f8088ffd

#### Scenario: A Markdown-only change
- **WHEN** a worker's diff touches only Markdown
- **THEN** every command is skipped for that reason
- **AND** the run reports the skips instead of a bare pass

#### Scenario: The checks file changed
- **WHEN** a diff changes `.coding/checks.toml`
- **THEN** nothing is skipped

#### Scenario: A path no command claims
- **WHEN** a diff changes a non-Markdown path that no command's globs match
- **THEN** every command runs

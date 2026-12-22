# code-index: text before plan b670dcdc

### Requirement: The graph survives a restart and re-derives on drift
The code graph SHALL persist in `<root>/.coding/codegraph.db` and SHALL survive a restart without a full re-parse. Each pass SHALL prune the rows of deleted files, replace one changed file's symbols and refs in a single transaction, and re-resolve call and import edges from the stored refs so a symbol that moved is re-pointed without re-parsing unchanged files. The OS watcher SHALL trigger one debounced incremental pass for create, modify and remove events, and a watcher or pass failure SHALL be logged and skipped rather than fatal; an inline index repair SHALL record one structured staleness line per stale file instead of only a count.

**Why:** A graph that is thrown away on every start makes the first symbol question of every session slow, and the cross-file edges are derived data that can be recomputed from stored refs far more cheaply than by parsing the tree again. A debounced watcher keeps a working tree's graph current while the user types, but it must never be able to break the session, so its failures are diagnostics. The staleness log exists because a bare "reindexed N stale files" count cannot answer why files went stale — the log is what makes a recurring drift diagnosable.

**Decisions:**
- Ref edges are re-resolved after a changed file's rows are replaced, so an unchanged file's call to a moved symbol follows it (src/codegraph/store.rs:5-20).
- Staleness is logged as one line per file with its cause class, and the log is append-only, size-capped and rotated; a failed write is reported on stderr and swallowed (src/index_staleness.rs:5-28).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · src/codegraph/store.rs, src/codegraph/watcher.rs and src/index_staleness.rs

#### Scenario: A restart
- **WHEN** Mnemo2 is restarted on an indexed project
- **THEN** symbol questions are answered from the stored graph without a full re-parse

#### Scenario: A changed file
- **WHEN** one file changes
- **THEN** the pass replaces its symbols and refs in one transaction
- **AND** callers in unchanged files point at the re-derived symbols

#### Scenario: A deleted file
- **WHEN** a file is removed from the tree
- **THEN** the pass prunes its rows

#### Scenario: The watcher fails
- **WHEN** the file watcher or an incremental pass fails
- **THEN** the failure is logged and the session continues

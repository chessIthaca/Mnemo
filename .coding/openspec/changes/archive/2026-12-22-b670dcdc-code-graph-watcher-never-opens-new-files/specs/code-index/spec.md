## ADDED Requirements

### Requirement: The code-graph watcher never opens the files it reports
On Windows the code-graph watcher SHALL learn whether a new entry is a file or a folder from the change notification itself and SHALL NOT open any file it is told about. It SHALL ask for extended notifications first; where a volume refuses them (a ReFS Dev Drive, for example) it SHALL watch without create notifications and log one line saying so. On other systems it SHALL keep the notify defaults.

**Why:** The default notify 9 watcher on Windows opens every created file to tell a file from a folder. The code-graph watch covers the whole project, target/ included, so every file the compiler wrote was opened for a moment, which broke its renames and threw away incremental builds. Watching fewer folders was rejected because a recursive Windows watch cannot exclude subfolders; a newer notify was not needed because 9.0.0 has both switches.

**Decisions:**
- Extended notifications first, per watch: on NTFS they keep every event.
- No create notifications as the fallback: on a ReFS Dev Drive every new file still arrives as a modify; on NTFS it would miss empty and moved-in files.
- macOS and Linux keep the defaults, because FSEvents can report a new file as one create event.
- Memory and config watchers keep the defaults: they never see build output.

#### Scenario: A file that is gone before its event is read
- **WHEN** a file is created and deleted in a watched project before the watcher handles its create notification
- **THEN** the watcher never reports it as a create of unknown kind, which is what opening a missing file produces
- **AND** the watcher still reports a change for that file

#### Scenario: A volume refuses extended notifications
- **WHEN** the project is on a ReFS Dev Drive
- **THEN** the watch starts without create notifications and logs one line saying so
- **AND** a new file written there still triggers an incremental pass

## MODIFIED Requirements

### Requirement: The graph survives a restart and re-derives on drift
The code graph SHALL persist in `<root>/.coding/codegraph.db` and SHALL survive a restart without a full re-parse. Each pass SHALL prune the rows of deleted files, replace one changed file's symbols and refs in a single transaction, and re-resolve call and import edges from the stored refs so a symbol that moved is re-pointed without re-parsing unchanged files. The OS watcher SHALL trigger one debounced incremental pass for every create, modify and remove event it receives, and a new file SHALL trigger that pass even where the watch receives no create notifications, through the modify event its write produces. A watcher or pass failure SHALL be logged and skipped rather than fatal; an inline index repair SHALL record one structured staleness line per stale file instead of only a count.

**Why:** A graph that is thrown away on every start makes the first symbol question of every session slow, and the cross-file edges are derived data that can be recomputed from stored refs far more cheaply than by parsing the tree again. A debounced watcher keeps a working tree's graph current while the user types, but it must never be able to break the session, so its failures are diagnostics. The staleness log exists because a bare reindexed-N-stale-files count cannot answer why files went stale; the log is what makes a recurring drift diagnosable.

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

#### Scenario: A new file without create notifications
- **WHEN** a source file is written in a project whose watch receives no create notifications
- **THEN** one incremental pass indexes it

#### Scenario: The watcher fails
- **WHEN** the file watcher or an incremental pass fails
- **THEN** the failure is logged and the session continues


## ADDED Requirements

### Requirement: C# code in every conditional branch is indexed
The code index SHALL extract the symbols and calls of C# code in every branch of a conditional directive (`#if`, `#elif`, `#else`), each at its true line in the file, whichever branch a compiler would pick. Source positions SHALL be those of the original file.

**Why:** The index answers questions about the source, not about one build configuration, and a project often keeps one platform's code in an #else branch. The tree-sitter-c-sharp 0.25 grammar returns every branch after the first as one opaque token, so that code would vanish from the index without an error. Staying on the older grammar was rejected because it fails to parse far more real files; parsing each branch as its own snippet was rejected because a method outside its class parses as something else.

**Decisions:**
- Conditional directive lines are blanked with spaces before parsing, so all branches parse as sibling code and every offset stays the same.
- The extractor version was raised, so existing indexes re-parse each file once by themselves.

#### Scenario: Classes in different branches
- **WHEN** a C# file declares one class under `#if`, one under `#elif` and one under `#else`
- **THEN** the index holds all three classes, each at its own line

#### Scenario: Methods in an #else branch of a class
- **WHEN** a class body has one method under `#if` and another under `#else`, and the second calls a function
- **THEN** both are indexed as methods of that class
- **AND** the call is recorded from the second method

## MODIFIED Requirements

### Requirement: The graph survives a restart and re-derives on drift
The code graph SHALL persist in `<root>/.coding/codegraph.db` and SHALL survive a restart without a full re-parse. The one exception is an update that changes what the extractor records: the next pass SHALL then re-parse each file once and skip unchanged files again afterwards. Each pass SHALL prune the rows of deleted files, replace one changed file's symbols and refs in a single transaction, and re-resolve call and import edges from the stored refs so a symbol that moved is re-pointed without re-parsing unchanged files. The OS watcher SHALL trigger one debounced incremental pass for every create, modify and remove event it receives, and a new file SHALL trigger that pass even where the watch receives no create notifications, through the modify event its write produces. A watcher or pass failure SHALL be logged and skipped rather than fatal; an inline index repair SHALL record one structured staleness line per stale file instead of only a count.

**Why:** A graph that is thrown away on every start makes the first symbol question of every session slow, and the cross-file edges are derived data that can be recomputed from stored refs far more cheaply than by parsing the tree again. Rows written by an older extractor would stay wrong for every file nobody edits, so each file carries the extractor version that wrote it and is re-parsed once when that version is older; asking the user to rebuild the index by hand was rejected. A debounced watcher keeps a working tree's graph current while the user types, but it must never be able to break the session, so its failures are diagnostics. The staleness log exists because a bare reindexed-N-stale-files count cannot answer why files went stale; the log is what makes a recurring drift diagnosable.

**Decisions:**
- Ref edges are re-resolved after a changed file's rows are replaced, so an unchanged file's call to a moved symbol follows it (src/codegraph/store.rs:5-20).
- Staleness is logged as one line per file with its cause class, and the log is append-only, size-capped and rotated; a failed write is reported on stderr and swallowed (src/index_staleness.rs:5-28).
- Each file's rows carry the extractor version that wrote them; an older version counts as stale in the next pass.

#### Scenario: A restart
- **WHEN** Mnemo2 is restarted on an indexed project
- **THEN** symbol questions are answered from the stored graph without a full re-parse

#### Scenario: An update changes what the extractor records
- **WHEN** a project indexed by an older extractor version is opened
- **THEN** the next pass re-parses each file once
- **AND** the pass after it skips every unchanged file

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


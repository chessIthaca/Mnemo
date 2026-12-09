## ADDED Requirements

### Requirement: A knowledge record names its sources and the commit it was written against
memory_write, memory_supersede and memory_update SHALL accept an optional list of sources, each one of commit:<sha>, test:<name>, file:<path>[:line], plan:<id>, review:<path> or transcript:<worker>#<seq>, SHALL refuse any other form, and SHALL store them in the knowledge file's front matter together with the project's HEAD commit at write time. Sources SHALL NOT make a record plan-scoped.

**Why:** A curated record is a lossy summary written once; without pointers back to what it came from, a reader cannot check it and nothing can tell when it went stale. Linking records to commits, tests and files turns them into an index into the lossless history. Rejected: free-text evidence only (not checkable by a machine) and storing whole transcripts in records (too large, and the history already has them).

**Decisions:**
- Six fixed source prefixes, validated at write time.
- The write-time HEAD commit is stamped automatically.

#### Scenario: Write with sources
- **WHEN** the lead writes a record with sources test:foo and file:src/a.rs
- **THEN** the knowledge file's front matter lists both sources and the HEAD commit

#### Scenario: Unknown source form
- **WHEN** the lead passes the source http://example.com
- **THEN** the write is refused and the accepted forms are named

### Requirement: The memory check pass flags records whose sources are gone or changed
The memory check pass SHALL report a live record whose commit, test, file, plan or review source no longer exists, and a record whose cited files changed in one or more commits since the commit it was written against, SHALL stamp both on the record, SHALL list them in HEALTH.md, and SHALL NOT report a source as gone when git itself fails.

**Why:** Stale records were only caught when a path moved; a record can be wrong long before that, when the code it describes changes. Counting commits to its cited files since it was written is a cheap, honest staleness signal that prompts the reader to check the source instead of trusting the summary.

#### Scenario: A removed test
- **WHEN** a record's source test:foo no longer appears in the code
- **THEN** the record is stamped with sources_gone test:foo and listed in HEALTH.md

#### Scenario: A git failure
- **WHEN** git cannot run during the pass
- **THEN** no source is reported gone


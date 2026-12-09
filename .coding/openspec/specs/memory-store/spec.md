# Memory store

## Purpose
The persistent memory an agent writes to and reads from: the four tiers, typed knowledge records whose files are the truth and whose database rows are a rebuildable index, supersession and amendment so a stale fact becomes history rather than a lost row, consolidation, strength and decay, quarantine, the check pass, and the upkeep runs the Memory tab offers. `memory-search` owns how a query is found and ranked — its `memory_search` answer, the recall rider, and the generated knowledge map and session primer — and `memory-tab` has no spec yet; this capability owns what memory stores, what it keeps and what it discards.

## Requirements

### Requirement: Typed records are files and the database is a rebuildable index
Typed semantic and procedural knowledge SHALL live as one markdown file per record under `.coding/knowledge/<type>/`, and the store's rows for those records SHALL be a derived index over the files: deleting the rows and re-scanning the corpus SHALL restore recall, and no required information SHALL exist only in the database. An index pass SHALL skip a source whose content hash is unchanged, update a changed source in place under the same memory id, and remove the row of a source that vanished.

**Why:** Files are the unit a person reviews, diffs and merges: a decision sits in git next to the change it explains, and it survives a corrupt or deleted store. A derived index keeps recall fast and lets any reader work from the corpus, but only for as long as the files stay the truth — so a rebuild must always be able to reconstruct it, and an edit outside Mnemo must show up on the next pass instead of being overwritten. Hashing makes the pass cheap enough to run at every startup.

**Decisions:**
- Knowledge records are the source of truth and their rows are pointers; an index pass derives the rows and never authors a record (src/memory/indexer.rs:95-100).
- Several Mnemo instances can share one machine and one corpus, so the derived index is rebuilt from the files rather than repaired in place (plan d3336a8a).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · src/memory/indexer.rs and the shared-machine change of plan d3336a8a · [change](../../changes/archive/2026-11-20-d3336a8a-many-mnemo-instances-on-one-machine-share/)

#### Scenario: A record edited by hand
- **WHEN** an operator edits a knowledge file outside Mnemo
- **THEN** the next index pass sees the content change and re-derives the row under the same memory id
- **AND** the file's text is not rewritten from the row

#### Scenario: A record file deleted
- **WHEN** a knowledge file is removed from the corpus
- **THEN** the next index pass removes its row

#### Scenario: A corrupt derived index
- **WHEN** the derived rows are dropped and the corpus is scanned again
- **THEN** every live record is recallable again

### Requirement: A knowledge record has a fixed id, format and write path
A knowledge record SHALL be one file `.coding/knowledge/<type>/<date>-<slug>.md` whose type is `spec`, `decision`, `bug` or `how`, and its memory id SHALL be `knowledge:<type>/<slug>` with the `.md` stripped, so the id a tool reports and the row's id are the same string. The file SHALL carry front matter with `title`, `created` and `status` (`live` or `superseded`, plus `supersedes` when it replaces a record), and records SHALL be written through the memory tools, which keep the file and its derived row in step.

**Why:** An id that differs between the tool and the row generates bugs: reads, amendments and supersessions all address a record by id, and a mismatch surfaces as an unknown id or, worse, an operation on the wrong record. Front matter makes status and lineage readable in the file itself, so a superseded record explains itself without the database. Writing through the tools is what keeps the file's bytes and the derived row from diverging.

**Decisions:**
- The id strips the `.md` so the tool-reported id and the row id are one string, and the file format is the record's format, not a projection of the database schema (SPEC record 2026-08-23, knowledge-file invariants).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · SPEC record 2026-08-23 "knowledge-file invariants (id scheme, format, writer)" and src/memory/knowledge.rs

#### Scenario: Writing a record
- **WHEN** `memory_write` stores a decision
- **THEN** the id it reports is `knowledge:decision/<slug>`
- **AND** the record can be read back by that id

#### Scenario: Reading a retired record
- **WHEN** a record has been superseded
- **THEN** its file carries `status = "superseded"` and a `supersedes` pointer where it replaced another record

### Requirement: Startup reconciles by delete-to-rebuild
On project open the derived index SHALL be reconciled with the corpus from the files: a changed source SHALL be re-derived under its existing id, a vanished source's row SHALL be deleted, and a row that disagrees with its file SHALL be replaced from the file rather than edited in place. A corpus whose hashes all still match SHALL be left untouched, with no rewrite of the index tables.

**Why:** An in-place repair of a derived row reintroduces the second source of truth the file-first design removes: if the repair is wrong, the store quietly disagrees with the corpus and nothing reports it. Re-deriving from the file makes the file's bytes the answer by construction. Skipping an unchanged corpus keeps a startup on a large project cheap, which is what lets reconciliation run on every open instead of only on request.

**Decisions:**
- Reconciliation is delete-to-rebuild, never in-place repair (SPEC record 2026-08-23, startup reconcile).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · SPEC record 2026-08-23 "startup reconcile: delete-to-rebuild contract" and src/memory/indexer.rs

#### Scenario: A changed source
- **WHEN** a knowledge file's hash differs from the stored one
- **THEN** the pass re-derives that record under the same id

#### Scenario: A vanished source
- **WHEN** a source that had a derived row no longer exists
- **THEN** the pass deletes the row

#### Scenario: Nothing changed
- **WHEN** every stored hash still matches its source
- **THEN** the pass leaves the index untouched

### Requirement: A contradicted fact is superseded, never deleted
A record that is no longer true SHALL be retired with `memory_supersede`, which writes the successor and marks the old record superseded, so recall excludes the old record while it stays readable as history. `memory_delete` SHALL be reserved for junk and duplicate rows, `memory_update` SHALL refine a record that is still current, and `memory_amend` SHALL append a dated amendment paragraph without rewriting the body.

**Why:** The reason a decision changed is usually worth more than the decision: supersession keeps the old text and its successor linked, so a reader sees what was believed and why it stopped being true. Deleting a contradicted fact destroys exactly that evidence and makes the same wrong turn likely again. Amendments preserve the original claim for the same reason: a corrected fact keeps the correction in its history.

**Decisions:**
- Superseded records are history, not deletions: recall excludes them unless superseded records are explicitly included (src/tool/memory/mod.rs).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · src/tool/memory/mod.rs's supersede/update/amend/delete contracts

#### Scenario: A contradicted decision
- **WHEN** a new decision contradicts a stored one
- **THEN** `memory_supersede` writes the successor and marks the old record superseded
- **AND** default recall no longer returns the old record

#### Scenario: Junk
- **WHEN** a record is junk or an exact duplicate
- **THEN** `memory_delete` removes it

#### Scenario: An amendment
- **WHEN** a still-current record needs a correction
- **THEN** `memory_amend` appends it under a dated heading and keeps the existing body

### Requirement: A semantic claim without evidence is marked unconfirmed
A semantic record written without evidence SHALL be marked unconfirmed, and with evidence it SHALL be confirmed. `memory_search` and `memory_browse` SHALL tag every unconfirmed hit `[unconfirmed]` in its header line, and an unconfirmed record SHALL rank below a confirmed record of equal age, access and reinforcement. Rows that make no claim — working events, episodic summaries, digests — SHALL NOT be marked.

**Why:** An untested claim is a hypothesis, and a reader who cannot see that will trust it like a verified one. The tag makes the record's standing visible at the moment of use, and the rank penalty keeps a guess from outranking a fact while still letting a fresh unconfirmed claim surface when nothing better exists. Evidence is the distinction: a test name, a commit, a run.

**Decisions:**
- DECISION 5d822aab: evidence marks a semantic record unconfirmed or confirmed and shifts its rank slightly, rather than acting as a hard filter that would hide an unevidenced fact.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · DECISION 5d822aab and plan 3fa75e5e "Memory that earns its place"

#### Scenario: A claim without evidence
- **WHEN** `memory_write` stores a semantic record with no evidence
- **THEN** the record is unconfirmed

#### Scenario: Search shows the standing
- **WHEN** an unconfirmed record appears in `memory_search` results
- **THEN** its header line carries `[unconfirmed]`

#### Scenario: Otherwise equal records
- **WHEN** an unconfirmed and a confirmed record have the same age, access and reinforcement
- **THEN** the confirmed record ranks first

### Requirement: Sessions consolidate into episodic summaries and facts into semantic records
At the end of a session the memory pipeline SHALL compress the session's working events into an episodic summary. With an LLM available it SHALL then extract cross-session facts as semantic records — updating an existing fact in place when one already covers it — and detect a recurring workflow as a procedural record. Without an LLM it SHALL stop at the episodic summary and SHALL report that only that stage ran.

**Why:** Raw events are too numerous and too local to recall later, while the summary of a finished session is what a future session can actually use. Facts and workflows are rarer still: they are the part worth carrying across sessions, and they are only worth carrying once someone says them in a form the store can rank. The LLM-less fallback exists so a session is never lost just because no endpoint answered.

**Decisions:**
- Existing facts are listed to the extractor so it updates one in place instead of writing a duplicate (src/memory/consolidation.rs:34-38).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · src/memory/consolidation.rs

#### Scenario: A session with an LLM
- **WHEN** a session ends and an LLM is available
- **THEN** an episodic summary is written
- **AND** extracted facts are stored as semantic records
- **AND** a recurring workflow is stored as a procedural record

#### Scenario: A session without an LLM
- **WHEN** no LLM is available at session end
- **THEN** the synthetic episodic summary is written
- **AND** the result reports that only the episodic stage ran

#### Scenario: A fact that already exists
- **WHEN** the extractor finds a fact an existing record already covers
- **THEN** that record is updated in place rather than duplicated

### Requirement: Strength decays and recall ranks by it
Recall SHALL order memories by a strength score combining recency with a seven-day half-life, log-scaled access count, session reinforcement capped at five and a thirty-day age decay, with recency weighted to dominate. A retrieval that serves a record SHALL raise its access count and last-access time; an operation that only peeks at a record MUST NOT.

**Why:** Coding context is recent-heavy: a fact read yesterday is usually more relevant than one read last month, and a store that ranks purely by text similarity drowns the reader in old material. The decay curve mirrors how attention actually fades, and the access counter lets a repeatedly useful record rise above a newer but unused one. Counting a peek as an access would let a bulk scan inflate every record and flatten the ranking.

**Decisions:**
- Strength is a computed score over recency, access, reinforcement and age, not a stored rank the caller can set (src/memory/strength.rs:5-40).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · src/memory/strength.rs and the access bump in src/memory/mod.rs

#### Scenario: Recent beats stale
- **WHEN** two records have the same access count and reinforcement but different last-access times
- **THEN** the more recently accessed record ranks first

#### Scenario: A served record gets stronger
- **WHEN** a retrieval returns a record
- **THEN** its access count and last-access time are raised

#### Scenario: A peek is not a read
- **WHEN** an operation inspects a record without serving it
- **THEN** its access count and last-access time stay unchanged

### Requirement: A malformed record is quarantined, not deleted
At startup the integrity sweep SHALL scan recall-eligible records and quarantine the malformed ones — a digest truncated mid-token, a body that contradicts its own status — instead of deleting them. A quarantined record SHALL drop out of recall, listing and the session primer, SHALL stay retrievable when quarantined records are explicitly included, and SHALL carry the reason it was quarantined.

**Why:** A corrupted record that keeps surfacing at full strength costs every future session a wrong turn, but deleting it destroys a record whose author may only have to fix one line. Quarantine gets it out of the way and keeps the way back: the reason string makes the case inspectable, and a false positive costs one lookup instead of a lost record.

**Decisions:**
- Quarantine is reversible history with the same semantics as supersession, never a delete (src/memory/integrity.rs:5-20).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · src/memory/integrity.rs (the corrupted-digest failure class)

#### Scenario: A truncated digest
- **WHEN** the startup sweep finds a digest cut mid-token
- **THEN** the record is quarantined with its reason
- **AND** it no longer appears in recall, listing or the session primer

#### Scenario: Reading it anyway
- **WHEN** a query includes quarantined records
- **THEN** the quarantined record is returned with its reason

### Requirement: The memory check reports drift and edits no record
The memory check pass SHALL compare knowledge records against the repository without editing any record. It SHALL report cited repository paths that no longer exist — with a rename's new home when git can follow it, `gone` otherwise — unresolved `[[wiki-links]]`, duplicate live titles and the constitution's size, SHALL write the findings to the generated, gitignored `.coding/knowledge/HEALTH.md`, and SHALL put moved paths on each affected record's derived row, where `memory_search` renders them as `[cites moved paths: …]`.

**Why:** A record that cites a path the repository no longer has sends its reader to a dead end, and a duplicate title splits one subject across two files that will drift apart. Reporting instead of editing is deliberate: the file is the author's, and only a human or an agent that knows the subject can decide whether to supersede it. Putting the moved-path note on the row makes the drift visible where the record is used, not only in a file no one opens.

**Decisions:**
- Authored record bodies are never edited by the check pass; findings go to the generated HEALTH.md and the derived row (src/memory/health.rs:5-27).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · src/memory/health.rs and plan 373dec00 step 5

#### Scenario: A cited path moved
- **WHEN** a record cites a path that git history follows through a rename
- **THEN** the check reports the new home
- **AND** `memory_search` renders the record with `[cites moved paths: a -> b]`

#### Scenario: A cited path is gone
- **WHEN** a cited path was deleted rather than renamed
- **THEN** the check reports it as `gone`
- **AND** the record's file is left unchanged

### Requirement: The Memory tab's upkeep runs one at a time and stream progress
Mnemo2 SHALL offer memory cleanup, search-index rebuild and derived-index rebuild as upkeep commands of the Memory tab. Each SHALL start only when the project is open, memory is enabled and no other run holds the slot, SHALL return as soon as the run has started, and SHALL stream `started`, `progress`, `done` and `failed` events on `memory://maintenance`. A start while another run holds the slot SHALL be refused with the running run's message. The tab's records otherwise SHALL be read-only.

**Why:** A cleanup consolidates sessions and can take minutes on a large store, so a command that waited for it would look hung and could be started twice. Fire-and-forget plus a progress stream gives the tab a live line and a one-line result while the busy flag keeps two runs from rewriting the same tables. Read-only records elsewhere are the point of the tab: it reports memory, and these three commands are the deliberate exception the user asks for.

**Decisions:**
- The busy flag lives in the memory maintenance module and is released by a drop guard, so a panicking run cannot leave the tab locked (src-tauri/src/mnemo2/memory_maintenance.rs:5-24).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · src-tauri/src/mnemo2/memory_maintenance.rs and src/memory/maintenance.rs

#### Scenario: Starting a run
- **WHEN** the user starts a cleanup from the Memory tab
- **THEN** the command returns once the run has started
- **AND** progress and a final result arrive on `memory://maintenance`

#### Scenario: A second start
- **WHEN** another run already holds the slot
- **THEN** the new start is refused with the running run's message

#### Scenario: The run fails
- **WHEN** the run cannot finish
- **THEN** a `failed` event carries its message
- **AND** the slot is released for the next start

### Requirement: A knowledge record names its sources and the commit it was written against
memory_write, memory_supersede and memory_update SHALL accept an optional list of sources, each one of commit:<sha>, test:<name>, file:<path>[:line], plan:<id>, review:<path> or transcript:<worker>#<seq>, SHALL refuse any other form, and SHALL store them in the knowledge file's front matter together with the project's HEAD commit at write time. Sources SHALL NOT make a record plan-scoped.

**Why:** A curated record is a lossy summary written once; without pointers back to what it came from, a reader cannot check it and nothing can tell when it went stale. Linking records to commits, tests and files turns them into an index into the lossless history. Rejected: free-text evidence only (not checkable by a machine) and storing whole transcripts in records (too large, and the history already has them).

**Decisions:**
- Six fixed source prefixes, validated at write time.
- The write-time HEAD commit is stamped automatically.

**History:**
- 2026-12-07 · added · plan 466cf90e "Memory records link to their sources and are flagged when those change" · Records carry sources and their writing commit. · [change](../../changes/archive/2026-12-07-466cf90e-memory-records-link-to-their-sources-and/)

#### Scenario: Write with sources
- **WHEN** the lead writes a record with sources test:foo and file:src/a.rs
- **THEN** the knowledge file's front matter lists both sources and the HEAD commit

#### Scenario: Unknown source form
- **WHEN** the lead passes the source http://example.com
- **THEN** the write is refused and the accepted forms are named

### Requirement: The memory check pass flags records whose sources are gone or changed
The memory check pass SHALL report a live record whose commit, test, file, plan or review source no longer exists, and a record whose cited files changed in one or more commits since the commit it was written against, SHALL stamp both on the record, SHALL list them in HEALTH.md, and SHALL NOT report a source as gone when git itself fails.

**Why:** Stale records were only caught when a path moved; a record can be wrong long before that, when the code it describes changes. Counting commits to its cited files since it was written is a cheap, honest staleness signal that prompts the reader to check the source instead of trusting the summary.

**History:**
- 2026-12-07 · added · plan 466cf90e "Memory records link to their sources and are flagged when those change" · The check pass flags gone sources and changes since writing. · [change](../../changes/archive/2026-12-07-466cf90e-memory-records-link-to-their-sources-and/)

#### Scenario: A removed test
- **WHEN** a record's source test:foo no longer appears in the code
- **THEN** the record is stamped with sources_gone test:foo and listed in HEALTH.md

#### Scenario: A git failure
- **WHEN** git cannot run during the pass
- **THEN** no source is reported gone

## History

- 2026-12-07 · plan 466cf90e "Memory records link to their sources and are flagged when those change" · added "A knowledge record names its sources and the commit it was written against" — Records carry sources and their writing commit.; added "The memory check pass flags records whose sources are gone or changed" — The check pass flags gone sources and changes since writing. · [change](../../changes/archive/2026-12-07-466cf90e-memory-records-link-to-their-sources-and/)

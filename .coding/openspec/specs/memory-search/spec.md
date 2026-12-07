# Memory search

## Purpose
How a stored memory is found and made usable: the one read tool (`memory_search`) with its two modes and its scoping, what a result line says about a hit beyond its gist, the page cap, the recall-delta cache that makes a repeated recall cheap, the generated knowledge index, and the watcher that keeps all of it fresh. Storage, consolidation and record strength are the memory store's subject, and the code tools are code-search's; this capability covers the read path and what feeds it.

## Requirements

### Requirement: memory_search is the one read path, and a query chooses ranked search over newest-first browse
`memory_search` SHALL be the only tool that reads the memory store; with a `query` it SHALL return ranked matches and without one it SHALL browse newest-first, one line per record; `record_type`, `tier` and `prefix` SHALL narrow either mode; and superseded or quarantined records SHALL be returned only when the caller opts into them.

**Why:** Six read tools — recall, list, plan search, review search, past fixes and context pack — differed only in parameter values, so the model paid about 3.3k characters of schema to be handed an arbitrary six-way choice on top of the real decision, whether to look something up at all. Collapsing them into one tool kept every mode and removed the choice, and the mandatory triggers that used to hang off the tool names moved into the tool strategy attached to `record_type` values. The scoping exists so a search for a decision is not flooded by plan digests, and history is opt-in so a stale fact is never silently mixed into live knowledge.

**Decisions:**
- The six tools merged into one, selected by the presence of `query` rather than by a second parameter; the mandatory triggers moved from the tool names into the strategy attached to `record_type` (retrieval.rs:137-177).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `MemorySearchArgs` and the two-mode `MemorySearchTool::execute` in `src/tool/memory/retrieval.rs:137-200,340-420`, with the store's filter in `src/memory/mod.rs`

#### Scenario: A looked-up decision
- **WHEN** the caller passes a query and `record_type: "decision"`
- **THEN** ranked decision records come back

#### Scenario: No query
- **WHEN** the caller passes no query
- **THEN** the newest records come back first, one line each

#### Scenario: Superseded history
- **WHEN** the caller does not opt into superseded records
- **THEN** superseded records are not returned

#### Scenario: A quarantine
- **WHEN** the caller opts into quarantined records
- **THEN** the integrity sweep's records are returned with their label

### Requirement: A hit says how far it can be trusted
Each hit SHALL render as `[tier] title (id: …, score: …, strength: …)` followed by the content capped at 200 characters, and SHALL carry, after that fixed group and in that order, whichever labels apply: `[machine]` for a record indexed from the machine-wide corpus, `[superseded]` for opted-in history, `[quarantined]` for a record the integrity sweep set aside, `[unconfirmed]` for a claim that records no evidence, `[cites moved paths: …]` naming citations the repository has moved past, `[sources gone: …]` naming sources the repository no longer has, and `[changed since written: N commits to …]` naming the cited files that changed since the record was written (at most five entries each, then `+N more`); a label SHALL NOT alter the fixed group or its frontend-parsed shape.

**Why:** A hit is a claim a model may act on, and each label answers a different way the claim could be wrong: the machine corpus holds facts from every project rather than this one, a superseded or quarantined row is history, a claim without evidence is a recollection, a moved path makes the citation stale, a gone source leaves the claim without its proof, and code changed since writing means the claim may describe an older state. The labels sit after the pinned group because the frontend's memory parser matches that group, so adding one must cost the parser nothing. The unconfirmed rule itself is memory-store's; this capability only renders its verdict in the result list.

**Decisions:**
- Every label is appended after the pinned `(id/score/strength)` group and never inside it, so the frontend's memory parser and the trace reader keep matching.
- A hit's content is cut at 200 characters in the same line, keeping a page of several hits readable.
- The provenance labels name at most five entries, so a record with many dead sources cannot blow the page cap.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `format_hit`, `is_machine_record` and `moved_paths_note` in `src/tool/memory/retrieval.rs:36-135`; the unconfirmed rule is memory-store's (`src/memory/mod.rs`), the moved-path stamp is the check pass's (plan 373dec00)
- 2026-12-07 · modified · plan 466cf90e "Memory records link to their sources and are flagged when those change" · Hits also carry [sources gone: …] and [changed since written: …]. · [change](../../changes/archive/2026-12-07-466cf90e-memory-records-link-to-their-sources-and/)

#### Scenario: A machine record
- **WHEN** a hit comes from the machine-wide knowledge corpus
- **THEN** its line carries `[machine]`

#### Scenario: Opted-in history
- **WHEN** the caller opts into superseded records
- **THEN** those hits carry `[superseded]`

#### Scenario: A stale citation
- **WHEN** a knowledge record cites a path the repository has moved
- **THEN** its line names the moved path before the content

#### Scenario: A claim without evidence
- **WHEN** a semantic record records no evidence
- **THEN** its line carries `[unconfirmed]`
- **AND** the rule that decides this stays memory-store's

#### Scenario: Provenance labels
- **WHEN** a record's test: source is gone and its cited file changed in 3 commits
- **THEN** its line carries `[sources gone: test:foo]` then `[changed since written: 3 commits to src/a.rs]` after the moved-path label

### Requirement: A page is capped, and the cap says so
A result bundle SHALL fit within 6144 characters, a default page SHALL never be cut, and when a caller asks for more hits than fit, the bundle SHALL be cut at the cap and end with a note telling the model to narrow the query instead of silently returning a slice.

**Why:** A broad query once flooded the context; the old 2048-character context-pack cap governed search output despite its name, so the name promised a page while the code delivered a fragment. The cap now rides the output as a note rather than a silent cut, because a model that cannot tell a truncated answer from a complete one concludes that the missing memories do not exist and stops looking.

**Decisions:**
- The cap is reported in the output as a truncation note instead of an error or a silent cut (retrieval.rs:30-34,334-340).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `SEARCH_CAP_CHARS` and the truncation note in `src/tool/memory/retrieval.rs:30-34,334-360`; backlog 41f39672 (review finding 1)

#### Scenario: A default search
- **WHEN** a search returns a default page of hits
- **THEN** the output is not truncated and carries no note

#### Scenario: An explicit large limit
- **WHEN** the caller asks for far more hits than the cap allows
- **THEN** the output is cut at the cap
- **AND** the note tells the model to narrow the query

### Requirement: A repeated recall renders as a reference, not a second snippet
The volatile tail's auto-recall block SHALL render a memory in full the first time it is injected in an epoch and SHALL render a compact reference, stamped with the turn whose request carried the full text, when the same memory id arrives with the same content hash again in that epoch; a changed content hash SHALL force a full render; and a compaction SHALL retire every entry so the next recall renders in full.

**Why:** Auto-recall re-renders its block into the volatile tail on every loop iteration, and the tail is popped from the conversation right after each request, so a memory already surfaced was re-sent as its full snippet every single time. Eliding it needs an identity strict enough to be safe: the pair of memory id and content hash means an update or a supersede between two recalls changes the hash and forces the text again, while the epoch means a reference is only used while the text it points at is still in the model's context. After compaction a reference would point at nothing, which is worse than no reference.

**Decisions:**
- Identity is `(memory id, content hash)`, never the id alone (recall_delta.rs:15-20,110-118).
- Compaction retires everything through an epoch bump rather than repairing entries one by one (recall_delta.rs:77-83).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `RecallDeltaCache`/`DeltaDecision`/`content_hash` in `src/agent/recall_delta.rs:26-118`, called from the auto-recall tail in `src/agent/turn.rs`; backlog 30bacfa2

#### Scenario: The same memory twice
- **WHEN** a memory is recalled again with the same id and the same content in the same epoch
- **THEN** the tail renders a reference stamped with the turn that carried the full text

#### Scenario: An updated memory
- **WHEN** the same id comes back with changed content
- **THEN** the tail renders it in full again

#### Scenario: After a compaction
- **WHEN** the conversation was compacted and a memory is recalled again
- **THEN** the tail renders it in full again

### Requirement: The knowledge index is generated, and its session-start map stays under budget
`.coding/knowledge/INDEX.md` SHALL be a generated file — one section per area, each line a typed title with the record's path relative to the knowledge root — and SHALL NOT itself be a record; a section SHALL list its newest 15 records and then a `+N more` line; sections SHALL be ordered by record count with `general` last; superseded records SHALL never be listed; the file SHALL be rewritten only when its bytes change; and the session-start map SHALL list the same areas with their counts in under 1500 bytes.

**Why:** A corpus that only the database knew about was invisible to a person or an agent browsing the folder, and the external lead paid for full records when it only needed to know which areas exist. The index cannot itself be a record, because the corpus scan reads the typed record folders and would then index its own output. Nine named areas plus the `general` bucket, and a byte budget, are what keep the map cheap enough to put into every session start however large the corpus grows.

**Decisions:**
- A record that cites no repository path, and every area beyond the ninth, folds into `general`, so the file stays at ten sections (knowledge_index.rs:18-24,34-48).
- The renderer is pure — the caller has already read the corpus — which is what makes "rewrite only when the bytes differ" a cheap check (knowledge_index.rs:57-63).
- Sections list by record count descending with ties by name, and the newest records within a section (knowledge_index.rs:57-64).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `render_index`/`knowledge_map` and `INDEX_FILE_NAME`/`GENERAL_AREA`/`SECTION_CAP`/`AREA_COUNT`/`MAP_MAX_BYTES` in `src/memory/knowledge_index.rs:26-70`; plan 373dec00 step 6

#### Scenario: More areas than the index keeps
- **WHEN** the corpus cites twelve distinct areas
- **THEN** the file has nine named sections and `general`
- **AND** the smallest areas fold into `general`

#### Scenario: A large section
- **WHEN** one area holds twenty records
- **THEN** its section lists the newest fifteen
- **AND** a `+5 more` line follows

#### Scenario: A superseded record
- **WHEN** a knowledge record is superseded
- **THEN** it is not listed in the index

#### Scenario: The session-start map
- **WHEN** the corpus has grown to many areas
- **THEN** the map still fits in 1500 bytes

### Requirement: The memory watcher keeps the index fresh, silently and one pass at a time
A file watcher over the project's `.coding/` directory SHALL run one reconcile pass after a burst of changes to a source the derived index reads — plan files, review files, knowledge records, current-state OpenSpec specs and the backlog — SHALL ignore the indexer's own outputs and the state files that are not index material, SHALL send no reconcile event to the host, SHALL hold the process-wide maintenance guard so it never interleaves with a startup or manual rebuild, and SHALL treat a failure as a logged skip rather than a fatal error.

**Why:** The derived indexer is content-hash gated but otherwise ran only at startup and on a manual rebuild, so a hand edit, a git merge, or a plan tool in a second process waited for the next app start before a search could see it. The pass has to stay silent because a reconcile event opens the full-screen reconcile dialog in the desktop app, and one would pop up on every plan edit. It has to be serialized because two passes over the same store interleaved is a corruption risk, and narrow because reacting to `INDEX.md` or the database files would re-index forever.

**Decisions:**
- One debounced pass per burst, reusing the startup pass's staleness pre-check and the same indexer, under the same maintenance guard (memory_watcher.rs:20-45).
- A removed source path triggers too, so a deleted record's row is retracted instead of outliving its file (memory_watcher.rs:99-109).
- Archived change folders, the OpenSpec config, the board file and the app's own database files are deliberately not sources (memory_watcher.rs:59-76).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `is_memory_source_path` and the debounced pass in `src/host/memory_watcher.rs:20-140`

#### Scenario: A plan file edited
- **WHEN** a plan file is edited during a session
- **THEN** one reconcile pass runs after the burst
- **AND** the edited plan is searchable

#### Scenario: Writing the index
- **WHEN** the indexer writes `INDEX.md`
- **THEN** no pass is triggered

#### Scenario: A burst during a rebuild
- **WHEN** a change lands while a startup or manual rebuild holds the guard
- **THEN** the live pass waits its turn instead of being dropped

#### Scenario: A watcher that cannot start
- **WHEN** the watcher fails to start
- **THEN** the failure is logged and the app keeps working
- **AND** the index stays one pass behind

### Requirement: memory_search marks records whose sources are gone or whose cited code changed
memory_search SHALL append `[sources gone: ...]` to a hit whose record has gone sources and `[changed since written: N commits to <paths>]` to a hit whose cited files changed since it was written, naming at most five paths, next to the existing moved-paths mark.

**Why:** The reader of a search hit decides whether to trust it; the staleness signal has to be visible where the record is read, not only in HEALTH.md, or nobody acts on it.

**History:**
- 2026-12-07 · added · plan 466cf90e "Memory records link to their sources and are flagged when those change" · Search hits show gone sources and changes since writing. · [change](../../changes/archive/2026-12-07-466cf90e-memory-records-link-to-their-sources-and/)

#### Scenario: Cited code changed
- **WHEN** a record's cited file src/a.rs changed in 3 commits since the record was written
- **THEN** its search hit ends with [changed since written: 3 commits to src/a.rs]

## History

- 2026-12-07 · plan 466cf90e "Memory records link to their sources and are flagged when those change" · added "memory_search marks records whose sources are gone or whose cited code changed" — Search hits show gone sources and changes since writing.; modified "A hit says how far it can be trusted" — Hits also carry [sources gone: …] and [changed since written: …]. · [change](../../changes/archive/2026-12-07-466cf90e-memory-records-link-to-their-sources-and/)

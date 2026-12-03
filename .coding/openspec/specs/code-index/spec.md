# Code index

## Purpose
The code graph behind Mnemo's symbol answers: what is extracted, how and where it is stored, when a pass is rebuilt or re-derived, what the Graph tab and the project-open indicator show while a pass runs, and the index's persistence across restarts. Search over the graph's stored content is `code-search`, which also owns the search tools and the note about files above the index size ceiling; this capability is the index those tools read.

## Requirements

### Requirement: The Graph tab warns while the code index rebuilds and reloads when the pass ends
While a code-index pass runs, the Graph tab SHALL show a rebuild notice saying that what it draws can be stale, plus the pass's progress (files done and total when known, otherwise the symbol count), and SHALL NOT present the drawn map as current. When the pass ends the tab SHALL reload the map, the search results and the selected symbol. A selected symbol the pass dropped SHALL become an explicit "may have moved on — refresh" state rather than an empty graph.

**Why:** A pass replaces index files underneath a drawn map, so a node the user clicks may already be gone or re-pointed; a quiet drawing would teach them to trust stale answers. The reload at the end is what makes the notice worth showing — it is the moment the drawing becomes true again. An explicit dropped-symbol state is the difference between "this symbol is gone" and "this symbol has no neighbours", which look identical on an empty canvas.

**Decisions:**
- SPEC 3e0ae894: the tab warns while the index rebuilds and reloads when the pass ends; a stale selection is a named state, not an empty graph.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · SPEC record 3e0ae894 and mnemo2/src/components/GraphView.svelte

#### Scenario: A pass starts while the tab is open
- **WHEN** a code-index pass starts
- **THEN** the Graph tab shows the rebuild notice and the pass's progress
- **AND** it does not present the drawn map as current

#### Scenario: The pass ends
- **WHEN** the pass finishes
- **THEN** the tab reloads the map, the search results and the selected symbol

#### Scenario: The selected symbol is gone
- **WHEN** the selected symbol is no longer in the index after the pass
- **THEN** the tab shows the "may have moved on — refresh" state

### Requirement: Indexing runs in parallel waves over a reused parser
An index pass SHALL extract source files on parallel workers, each holding one tree-sitter parser per language and reusing it across files, with an HTML script-block sub-parse reusing the parser it runs under. The pass SHALL apply store writes in waves under short lock sections rather than one transaction per file, and SHALL report the worker count it ran on so the parallelism is observable without depending on wall-clock time.

**Why:** Parsing dominates an index pass, and a parser constructed per file throws away the grammar table on every file — the cost is measured in seconds on a large tree. Waves keep the writes batched without holding the store lock for the whole pass, so a tool can still read the graph while files are being replaced. Reporting the worker count makes the optimization testable on a machine of any size, where a wall-clock assertion would be flaky.

**Decisions:**
- BUG 47c4472e: parallel waves plus a per-worker parser cache; HTML sub-parses reuse the JS parser instead of building another.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · BUG 47c4472e, src/codegraph/mod.rs and src/codegraph/extract.rs

#### Scenario: A pass over many files
- **WHEN** the index pass extracts more files than one worker can take
- **THEN** extraction runs on several workers
- **AND** the pass summary reports how many workers ran

#### Scenario: Parsing two files of one language
- **WHEN** consecutive files share a language on one worker
- **THEN** the worker reuses the same parser for both

#### Scenario: An HTML file with a script block
- **WHEN** the extractor parses an HTML file whose script block is JavaScript
- **THEN** the sub-parse reuses the JavaScript parser

### Requirement: A first index shows progress on project open
Every project open SHALL show its code pass. A project with no code index yet SHALL be a first run: the UI SHALL block until that first pass ends, showing a progress overlay with files indexed. Every later open SHALL stay interactive and SHALL show the passes as a quiet progress indicator, and a pass under a second SHALL still be visible because the view starts the pass itself rather than waiting for the engine's own stream.

**Why:** An unindexed project answers every symbol question from an empty graph, so letting the user in before the first pass ends would present "no callers" as a fact. Later opens have a usable index already, so blocking them would tax every session for a refresh that is usually over in a moment. The quiet indicator exists because a silent pass looks like a broken tool when a user expected one.

**Decisions:**
- The source record for this behaviour (plan fad07509, backlog 4f87731f) is superseded and describes the Mnemo1 overlay on its own `codegraph://index-progress` stream; Mnemo2 implements the same rule as the `mnemo2://indexing` snapshot with a first-run block and a quiet indicator afterwards (src-tauri/src/mnemo2/indexing.rs:1-10). The code is the truth.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · SPEC record 2026-08-27 "indexing progress overlay on project open" (superseded by the Mnemo2 implementation) and plan fad07509

#### Scenario: First open of a project
- **WHEN** a project with no code index is opened
- **THEN** the UI blocks with a progress overlay until the first pass ends
- **AND** the overlay counts the files indexed

#### Scenario: A later open
- **WHEN** an already-indexed project is opened
- **THEN** the UI stays interactive
- **AND** the passes show as a quiet progress indicator

#### Scenario: A fast pass
- **WHEN** the code pass finishes in under a second
- **THEN** the indicator still appears because the view starts the pass itself

### Requirement: A symbol query answers from the index, not a file scan
`graph_search`, `graph_context`, `graph_impact` and `graph_path` SHALL answer from the stored graph, taking one in-memory snapshot per query and querying it off the async worker pool. A symbol id the index no longer holds SHALL be an error naming the stale id, never an empty neighbourhood, and the Graph tab and the agent's `graph_*` tools SHALL return the same answer for the same query because both read one shared query layer.

**Why:** Reading files to answer "who calls this" would re-implement the parser the index already ran and would answer from bytes that no longer match the graph; a snapshot makes one answer internally consistent even while a pass is running. An empty neighbourhood for a vanished id is the most misleading answer a graph tool can give, because it looks like evidence that nothing calls the symbol. One query layer is what keeps the tab and the tools from disagreeing about the same repository.

**Decisions:**
- Every graph answer is computed from one `GraphView` snapshot on the blocking pool; the tab only filters, orders and caps the shared query results (src-tauri/src/mnemo2/graph.rs:5-24).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · src-tauri/src/mnemo2/graph.rs and src/codegraph/query.rs

#### Scenario: A symbol with callers
- **WHEN** `graph_context` is asked for an indexed symbol
- **THEN** the answer carries its definition with file and line and its callers and callees from the graph
- **AND** no source file is read to produce it

#### Scenario: A stale id
- **WHEN** a graph tool is asked for a symbol id the index no longer holds
- **THEN** it returns an error naming the id rather than an empty neighbourhood

#### Scenario: The same question twice
- **WHEN** the Graph tab and a `graph_*` tool ask the same question
- **THEN** both answers come from the same query layer and agree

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

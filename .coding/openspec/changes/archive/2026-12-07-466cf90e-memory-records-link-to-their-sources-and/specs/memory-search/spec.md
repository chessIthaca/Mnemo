## ADDED Requirements

### Requirement: memory_search marks records whose sources are gone or whose cited code changed
memory_search SHALL append `[sources gone: ...]` to a hit whose record has gone sources and `[changed since written: N commits to <paths>]` to a hit whose cited files changed since it was written, naming at most five paths, next to the existing moved-paths mark.

**Why:** The reader of a search hit decides whether to trust it; the staleness signal has to be visible where the record is read, not only in HEALTH.md, or nobody acts on it.

#### Scenario: Cited code changed
- **WHEN** a record's cited file src/a.rs changed in 3 commits since the record was written
- **THEN** its search hit ends with [changed since written: 3 commits to src/a.rs]

## MODIFIED Requirements

### Requirement: A hit says how far it can be trusted
Each hit SHALL render as `[tier] title (id: …, score: …, strength: …)` followed by the content capped at 200 characters, and SHALL carry, after that fixed group and in that order, whichever labels apply: `[machine]` for a record indexed from the machine-wide corpus, `[superseded]` for opted-in history, `[quarantined]` for a record the integrity sweep set aside, `[unconfirmed]` for a claim that records no evidence, `[cites moved paths: …]` naming citations the repository has moved past, `[sources gone: …]` naming sources the repository no longer has, and `[changed since written: N commits to …]` naming the cited files that changed since the record was written (at most five entries each, then `+N more`); a label SHALL NOT alter the fixed group or its frontend-parsed shape.

**Why:** A hit is a claim a model may act on, and each label answers a different way the claim could be wrong: the machine corpus holds facts from every project rather than this one, a superseded or quarantined row is history, a claim without evidence is a recollection, a moved path makes the citation stale, a gone source leaves the claim without its proof, and code changed since writing means the claim may describe an older state. The labels sit after the pinned group because the frontend's memory parser matches that group, so adding one must cost the parser nothing. The unconfirmed rule itself is memory-store's; this capability only renders its verdict in the result list.

**Decisions:**
- Every label is appended after the pinned `(id/score/strength)` group and never inside it, so the frontend's memory parser and the trace reader keep matching.
- A hit's content is cut at 200 characters in the same line, keeping a page of several hits readable.
- The provenance labels name at most five entries, so a record with many dead sources cannot blow the page cap.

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


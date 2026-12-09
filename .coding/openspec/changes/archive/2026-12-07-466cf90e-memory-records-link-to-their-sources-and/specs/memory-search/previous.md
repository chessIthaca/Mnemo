# memory-search: text before plan 466cf90e

### Requirement: A hit says how far it can be trusted
Each hit SHALL render as `[tier] title (id: …, score: …, strength: …)` followed by the content capped at 200 characters, and SHALL carry, after that fixed group and in that order, whichever labels apply: `[machine]` for a record indexed from the machine-wide corpus, `[superseded]` for opted-in history, `[quarantined]` for a record the integrity sweep set aside, `[unconfirmed]` for a claim that records no evidence, and `[cites moved paths: …]` naming citations the repository has moved past; a label SHALL NOT alter the fixed group or its frontend-parsed shape.

**Why:** A hit is a claim a model may act on, and each label answers a different way the claim could be wrong: the machine corpus holds facts from every project rather than this one, a superseded or quarantined row is history, a claim without evidence is a recollection, and a moved path makes the citation stale. The labels sit after the pinned group because the frontend's memory parser matches that group, so adding one must cost the parser nothing. The unconfirmed rule itself is memory-store's; this capability only renders its verdict in the result list.

**Decisions:**
- Every label is appended after the pinned `(id/score/strength)` group and never inside it, so the frontend's memory parser and the trace reader keep matching (retrieval.rs:71-129).
- A hit's content is cut at 200 characters in the same line, keeping a page of several hits readable (retrieval.rs:71-74).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `format_hit`, `is_machine_record` and `moved_paths_note` in `src/tool/memory/retrieval.rs:36-135`; the unconfirmed rule is memory-store's (`src/memory/mod.rs`), the moved-path stamp is the check pass's (plan 373dec00)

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

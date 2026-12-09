## ADDED Requirements

### Requirement: Back-to-back single edits to one file are nudged toward a batch
When a `file_edit` call in single mode succeeds on the same file as the previous successful single-mode `file_edit` of that tool instance, its result SHALL carry one advisory note recommending one `file_edit` call with `ops` for that file and one `multi_edit` across files. The note SHALL appear once per streak (on the second edit only), SHALL NOT change the edit or turn a success into an error, and an `ops`-mode edit or an edit to another file SHALL end the streak; a failed edit neither counts nor ends it.

**Why:** Measured on an ergo worker: 47 of 76 single file_edit calls came directly after an edit to the same file, each a full round trip re-sending about 100k tokens of context, while the tools already offer an ordered ops batch. A prompt rule alone did not change such habits in earlier steering work; advice at the moment of tool choice did. Blocking or auto-merging edits was rejected: an edit must always apply as sent.

**Decisions:**
- Advisory only, once per streak, to avoid noise
- State per tool instance (each worker has its own), never persisted
- Other tool calls between two edits do not break the streak, since edit, read, edit is the common shape

#### Scenario: Second single edit to the same file
- **WHEN** a worker's file_edit in single mode succeeds on a.txt
- **WHEN** its next file_edit in single mode succeeds on a.txt
- **THEN** the second result carries the batching note
- **AND** the first result does not

#### Scenario: The note fires once per streak
- **WHEN** a third consecutive single-mode file_edit succeeds on a.txt
- **THEN** its result carries no batching note

#### Scenario: An ops edit or another file ends the streak
- **WHEN** single edit a.txt, then an ops-mode edit of a.txt, then a single edit of a.txt
- **THEN** no result carries the batching note


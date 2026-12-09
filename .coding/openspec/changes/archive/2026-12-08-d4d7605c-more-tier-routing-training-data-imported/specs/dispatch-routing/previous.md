# dispatch-routing: text before plan d4d7605c

### Requirement: kNN overlay over the routing log
The system SHALL answer routing questions only from a kNN index over labelled rows of `dispatch_routing.jsonl`, within a 500 ms budget, and SHALL use its vote only when at least `knn_min_rows` (30) labelled workers exist and the top label share is at least `knn_min_share` (0.80). Each route row SHALL record the hint's label and share when one cleared.

**Why:** The tier decision used to be a classifier's judgement, which on 515 proven tiers scored 27.3% exact, while Mnemo was already recording every dispatch and its outcome as a labelled dataset nobody read. Answering from the k nearest labelled rows within a 500 ms budget is cheap and explainable — the answer names the hint and the rows behind it — and with fewer than 30 labelled workers, or a top share under 0.80, it says nothing rather than guessing.

**History:**
- 2026-12-03 · modified · plan d834ee41 "Remove Laya from Mnemo: the lead picks the tier, kNN over past outcomes is a…" · The system SHALL answer routing questions only from a kNN index over labelled rows of `dispatch_routing.jsonl`, within… · [change](../../changes/archive/2026-12-03-d834ee41-remove-laya-from-mnemo-the-lead-picks-the/)

#### Scenario: Too few labels
- **WHEN** fewer than 30 workers carry a label
- **THEN** no hint is given and tier auto uses the fallback tier

### Requirement: Routing decisions travel with the repository and the installer
A project that keeps a `.coding/laya/` folder SHALL carry its own routing decisions in `.coding/laya/dispatch_routing.jsonl`, as verbatim rows of the routing log whose plan belongs to that project, and the Mnemo2 installer SHALL ship that file. When a project opens, the system SHALL import a shipped copy by appending only, SHALL import silently when this computer has no decisions the copy lacks, and SHALL ask the user before importing when it has.

**Why:** The routing log is per project and lives inside `.coding/`, the folder that travels with the repository, so a project keeps its own labelled decisions and a fresh clone or a new computer starts from the same history instead of relearning from nothing. Import appends rather than replaces and asks before overwriting a conflicting copy, because two people's routing decisions are both real evidence.

**History:**
- 2026-11-08 · added · plan cf3ce043 "Laya's routing decisions travel in git and the installer; a conflicting copy…" · A project that keeps a `.coding/laya/` folder SHALL carry its own routing decisions in… · [change](../../changes/archive/2026-11-08-cf3ce043-laya-s-routing-decisions-travel-in-git-an/)

#### Scenario: A fresh computer imports silently
- **WHEN** a project opens on a computer whose routing log lacks the shipped rows and has none of its own
- **THEN** the rows are appended to the routing log without a question

#### Scenario: A conflicting copy asks
- **WHEN** a project opens and this computer has decisions the shipped copy lacks, and the copy has decisions this computer lacks
- **THEN** the user is asked whether to update
- **AND** updating appends the missing rows and removes nothing
- **AND** declining leaves the log unchanged and the same copy does not ask again

#### Scenario: Only opted-in projects export
- **WHEN** a worker merges in a project without a .coding/laya folder
- **THEN** no decision rows are written into that project

## ADDED Requirements

### Requirement: Imported routing labels
The system SHALL accept judged or synthetic tier labels only as `label_import` rows in the routing log, each carrying a case id recomputed from its text, a ladder tier other than escalate, its origin and its judge, and MUST NOT count them as evaluation cases or as real labels.

#### Scenario: Dry-run import
- **WHEN** the lead imports a label file without --write
- **THEN** nothing is appended
- **AND** per-tier counts and per-line rejects are printed

#### Scenario: Escalate is rejected
- **WHEN** an import line names the escalate or custom tier
- **THEN** that line is rejected with a reason and the other lines still import

## MODIFIED Requirements

### Requirement: kNN overlay over the routing log
The system SHALL answer routing questions only from a kNN index over labelled rows of `dispatch_routing.jsonl`, within a 500 ms budget, and SHALL use its vote only when at least `knn_min_rows` (30) workers carry a real label and the top label's weighted share is at least `knn_min_share` (0.80). Real labels (outcome, lead or user reroute, lead override) SHALL weigh 1.0 and imported `label_import` rows 0.5, and an imported label whose text already has a real label MUST NOT vote. Each route row SHALL record the hint's label and share when one cleared.

**Why:** Answering from the k nearest labelled rows is cheap and explainable, and with too few real labels or a weak share it says nothing rather than guessing. Imported judged or synthetic labels are weaker evidence than a proven outcome, so they count half and never warm a cold log on their own.

**Decisions:**
- Superseded during plan d4d7605c: "The system SHALL first ask a kNN index over labelled rows of `dispatch_routing.jsonl` within a 500 ms sub-budget, using its answer only when at least `knn_min_r…" — rejected because Laya was removed from the product (plan d834ee41) after this delta was written; the overlay is now the only router and falls back to the fallback tier, not Laya.

#### Scenario: Too few labels
- **WHEN** fewer than 30 workers carry a real label, however many label_import rows exist
- **THEN** no hint is given and tier auto uses the fallback tier

#### Scenario: Imported labels count half
- **WHEN** the five nearest neighbours are two real routine labels and three imported high labels
- **THEN** the overlay votes routine with a share of 2/3.5

#### Scenario: Real label wins over an import
- **WHEN** a label_import row and a really-labelled route row share the same text
- **THEN** only the real label is indexed

### Requirement: Routing decisions travel with the repository and the installer
A project that keeps a `.coding/laya/` folder SHALL carry its own routing decisions in `.coding/laya/dispatch_routing.jsonl`, as verbatim rows of the routing log whose plan belongs to that project, and the Mnemo2 installer SHALL ship that file. A `label_import` row, which carries no plan field, SHALL travel with that project only when its `source_ref` names one of that project's plans (`plan:<plan_id>#<step>`); imported labels sourced from `route:` rows or `synthetic` specs SHALL stay machine-local. When a project opens, the system SHALL import a shipped copy by appending only, SHALL import silently when this computer has no decisions the copy lacks, and SHALL ask the user before importing when it has.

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

#### Scenario: Imported labels travel only with their plan
- **WHEN** a learnings export runs for a project that keeps .coding/laya
- **WHEN** a label_import row's source_ref is plan:<plan_id>#<step> for one of that project's plans
- **THEN** that row is written verbatim into the project's .coding/laya/dispatch_routing.jsonl
- **AND** a label_import row sourced from route: or synthetic stays out of the project's copy


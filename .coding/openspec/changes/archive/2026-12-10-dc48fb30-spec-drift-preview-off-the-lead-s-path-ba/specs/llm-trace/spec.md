## ADDED Requirements

### Requirement: Spec drift checks are recorded with their own purpose
Every spec drift model call SHALL be recorded with the system actor, the id of the plan it checks and the spec_drift purpose, and the Trace tab SHALL offer that purpose as a filter labelled 'Spec drift check'.

**Why:** The drift calls were recorded unattributed — 79 of them between 2026-12-04 and 2026-12-09 with no actor, plan or purpose — so their latency and cost could not be told apart from other calls, and the question whether the drift check is worth its wait could only be answered by guessing which anonymous rows were drift calls.

#### Scenario: A drift call is attributed
- **WHEN** a plan close or a preview runs a model drift check
- **THEN** the trace row has actor kind system, purpose spec_drift and the plan's id


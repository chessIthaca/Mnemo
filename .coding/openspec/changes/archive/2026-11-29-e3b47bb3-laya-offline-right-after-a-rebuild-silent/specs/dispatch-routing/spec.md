## ADDED Requirements

### Requirement: Offline fallback follows the review risk
When Laya is offline in auto mode and the lead named no tier or model, the system SHALL run a review_risk high dispatch on the high tier and any other dispatch on the configured fallback tier, and the dispatch answer SHALL name the tier it fell back to.

#### Scenario: High-risk dispatch with Laya offline
- **WHEN** routing mode is auto
- **WHEN** Laya is offline
- **WHEN** the lead dispatches with review_risk high and no tier
- **THEN** the worker runs on the high tier
- **AND** the answer says Laya was offline and names the high tier as the fallback

## MODIFIED Requirements

### Requirement: One classification per dispatch
The system SHALL settle at most one classification per implementation dispatch, from the step text plus the brief, before the merge lock is taken. Each attempt SHALL have a 3 second budget; a missing answer or a timeout counts as offline. While Laya is offline the system SHALL retry with backoff for up to 30 seconds in total before treating the dispatch as offline. Audits SHALL never be classified.

#### Scenario: Laya times out
- **WHEN** Laya gives no answer for 30 seconds of retries
- **THEN** the dispatch proceeds as if Laya were offline

#### Scenario: Laya answers after its model server starts
- **WHEN** Laya has no answer on the first attempt
- **WHEN** it answers within 30 seconds
- **THEN** the dispatch uses that answer

#### Scenario: Audit dispatch
- **WHEN** the lead dispatches a read-only audit
- **THEN** no routing classification runs and no route row is logged


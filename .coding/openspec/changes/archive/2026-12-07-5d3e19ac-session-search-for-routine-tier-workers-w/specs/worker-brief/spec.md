## ADDED Requirements

### Requirement: Routine-tier workers can search past sessions
The system SHALL offer session_search to implementation workers on the tiers listed in WORKER_SESSION_SEARCH_TIERS (initially routine only), SHALL NOT offer it to audit workers or other tiers, SHALL cap a worker's search at 10 hits, and SHALL count each worker's session_search calls on its worker record.

**Why:** A worker that hits an error an earlier worker already solved has no way to see that history; session_search over the lossless transcripts answers it. A cheap model that searches too much can cost more than it saves, so the rollout is limited to one tier and every call is counted, so cost per merge can be compared before widening. Rejected: offering it to every tier at once (unmeasured cost) and injecting search results into briefs automatically (noise for steps that need none).

**Decisions:**
- Routine tier first; the list is a constant so widening it is a one-line change after measurement.
- Worker hits are capped at 10, default 5; the lead keeps 30/10.

#### Scenario: Routine worker
- **WHEN** a routine-tier implementation worker is spawned
- **THEN** its tools include session_search

#### Scenario: Other tiers and audits
- **WHEN** a high-tier worker or an audit worker is spawned
- **THEN** its tools do not include session_search

#### Scenario: Counted
- **WHEN** a worker calls session_search twice
- **THEN** its worker record shows session_searches 2


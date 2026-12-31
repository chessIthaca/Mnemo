## ADDED Requirements

### Requirement: The waiter recovers only changes that really happened
While it waits, `mnemo2-mcp wait` SHALL re-read the workers every five minutes and print, once, a change the lead must act on that no notice announced: a worker that completed, failed or was interrupted, a check run Mnemo finished and recorded, or a finished regression proof. It SHALL take a finished check run only from Mnemo2's own record of that run, with the run's tip and its passed and failed counts. Checks recorded by the lead or by the worker MUST NOT be reported as a finished run or marked as announced.

**Why:** A lost notice leaves the lead waiting forever, so the waiter needs a safety net; but a false one tells the lead to merge while the real run is still going, and marks it as announced, so a real loss would then stay silent. Recorded results cannot tell who ran them, so comparing them was wrong. Rejected: staying silent only while a run is in progress (a check recorded by hand without any run would still be announced), and a source field in the saved worker record (a format change for something only the last run needs).

**Decisions:**
- Mnemo2 keeps the last finished and recorded check run per worker in memory and reports it as `check_run` in the `/lead/reconcile` reply.
- A reply without `check_run` recovers no checks line.

#### Scenario: The lead records checks by hand
- **WHEN** the lead records passed checks on an idle worker, whether or not Mnemo's own run is in progress
- **THEN** the waiter prints no checks line and marks nothing as announced

#### Scenario: A finished run's notice was lost
- **WHEN** Mnemo finished and recorded a check run on a completed or reviewed worker and no notice announced it
- **THEN** the next five-minute check prints that run's tip and its passed and failed counts once
- **AND** it names team_merge when nothing failed and team_route_fix otherwise


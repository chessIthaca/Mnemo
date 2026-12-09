## ADDED Requirements

### Requirement: A continued audit agent finishes the new audit record
When the lead continues an earlier audit agent for a follow-up audit, Mnemo SHALL follow that agent's transcript from the point of continuation and SHALL finish the follow-up audit record with the new report, leaving the earlier audit record unchanged, and SHALL run the read-only checkout check on the follow-up audit's own checkout.

**Why:** Without binding the continued run to the new record, the watcher would revive or re-finish the closed earlier audit and the new one would wait forever; checking the old checkout would pass an audit that changed files in the new one.

#### Scenario: Continued run reports
- **WHEN** the continued agent writes its report after the continuation
- **THEN** the follow-up audit is finished with that report
- **AND** the earlier audit keeps its old report and stays closed


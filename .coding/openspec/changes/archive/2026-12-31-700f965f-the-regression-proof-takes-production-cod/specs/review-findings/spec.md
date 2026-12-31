## ADDED Requirements

### Requirement: A review keeps the tip of a proof finding it restates
When the lead's review names a proof finding the worker already carries (`regression-*` or `mutant-*`) and the lead's detail does not start with a `tip <sha>` line, the review SHALL store the finding with the carried `tip <sha>` line in front of the lead's text. A detail that already starts with a tip line, and every other finding, SHALL be stored as sent.

**Why:** A review replaces the finding list, so a lead who restated a proof finding in their own words silently removed the tip it belonged to. The merge gate reads that line to decide whether a wontfix waives the proof for this tip, so the written waiver counted for nothing and the merge stayed refused. Refusing such a review was rejected: the lead's text is valid, and only the machine's own line has to survive.

#### Scenario: A restated proof finding
- **WHEN** the worker carries `regression-proof-inconclusive` with a tip line
- **WHEN** the lead's review names that id with a detail of their own
- **THEN** the stored detail starts with the same tip line, followed by the lead's text
- **AND** a wontfix with a reason then waives the proof at that tip

#### Scenario: An ordinary finding
- **WHEN** the review names a finding that is no proof finding
- **THEN** its detail is stored exactly as sent


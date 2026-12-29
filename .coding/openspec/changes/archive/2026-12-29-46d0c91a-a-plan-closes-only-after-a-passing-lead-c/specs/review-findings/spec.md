## ADDED Requirements

### Requirement: A plan's review report names its close gates
The review report written when a plan closes SHALL carry a Close gates section with one line for the lead check, naming the tip of the recorded pass and how many merges it held or why the plan did not need one, and one line for the closing verification, quoting the lead's text or saying why the plan did not need one.

**Why:** The review report is the lasting record of why a plan was allowed to close; without the gates in it, a later reader cannot tell whether the integrated tree was ever checked with the lead-scope commands or what the lead actually exercised end to end. Leaving the evidence only on the board row was rejected because the row is bookkeeping that nobody reads after the close.

#### Scenario: Both gates in the report
- **WHEN** a plan closes with a recorded lead check and closing verification
- **THEN** its review report has a Close gates section naming the lead check's tip and quoting the verification

#### Scenario: An exemption in the report
- **WHEN** a docs-only plan closes
- **THEN** its review report says both gates were not required and why


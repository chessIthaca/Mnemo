## ADDED Requirements

### Requirement: A follow-up audit record names the audit it continues
An audit worker record SHALL carry `audit_previous`, the id of the audit it continues, when it is a follow-up audit, and SHALL omit it otherwise; records written before this field existed SHALL load with no previous audit.

**Why:** Mission Control, the watcher and later reviews need to tell a continued audit from a blank one and find the earlier report; inferring it from timestamps or ids would be guesswork. An optional field keeps old team.json files loading unchanged.

#### Scenario: Old ledger loads
- **WHEN** team.json was written before audit_previous existed
- **THEN** every audit record loads with no previous audit


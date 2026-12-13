## ADDED Requirements

### Requirement: The Responses API switch is a settings field
The `use_responses_api` endpoint setting SHALL exist in the settings DTO in both directions — read into the Endpoints page and validated on save — and SHALL survive a settings-page save, including when the value came from a hand edit the watcher reloaded.

**Why:** A field that exists in the schema but not the DTO is unreachable from the page, and a page save that drops hand-edited values is exactly the failure the round-trip and page-owned-section rules exist to prevent — both failure modes have precedent in the off-wire field's plumbing.

#### Scenario: The page round-trips it
- **WHEN** the Endpoints page saves a changed use_responses_api value
- **THEN** the next DTO read returns that value
- **AND** a save from any other page leaves it unchanged

#### Scenario: A hand edit survives a later save
- **WHEN** endpoints.toml is hand-edited with use_responses_api = true and later any settings page saves
- **THEN** the value is still present in the rewritten file


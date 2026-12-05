## ADDED Requirements

### Requirement: Where Laya runs
The Tiers page SHALL let the user choose whether Laya runs on this computer or on a hosted Jev-compatible service. For the hosted choice it SHALL offer a URL field, a write-only key field and a connection test, and it MUST state that classified text is sent to that service.

#### Scenario: Configure a hosted service
- **WHEN** the user picks Hosted service, enters a URL and key and saves
- **THEN** the URL is saved and the key field clears, showing that a key is saved

#### Scenario: Keep the saved key
- **WHEN** the user saves the hosted choice with the key field empty
- **THEN** the previously saved key is kept


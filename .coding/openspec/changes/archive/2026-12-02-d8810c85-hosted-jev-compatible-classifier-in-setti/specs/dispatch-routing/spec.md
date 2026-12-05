## ADDED Requirements

### Requirement: Hosted classifier backend
The system SHALL let the user point the Laya classifier at a hosted Jev-compatible service by saving its base URL in `[general.laya] hosted_url` and its API key in keys.toml under `laya-hosted`. While enabled with a hosted URL, every classifier call MUST go to that service with `Authorization: Bearer <key>`, and the system MUST NOT install or start the local laya-serve. The key MUST NOT be returned by any command, logged or printed.

#### Scenario: Hosted mode skips the sidecar
- **WHEN** Laya is enabled and a hosted URL and key are saved
- **THEN** classifications are sent to the hosted URL with the bearer key
- **AND** no laya-serve is downloaded or started

#### Scenario: The key is write-only
- **WHEN** Settings reads the Laya status after a key was saved
- **THEN** it learns only that a key is set, never the key

#### Scenario: The eval defaults to the hosted service
- **WHEN** mnemo2_route_eval runs without --laya-url and Settings has a hosted classifier
- **THEN** it scores the hosted service using the saved key


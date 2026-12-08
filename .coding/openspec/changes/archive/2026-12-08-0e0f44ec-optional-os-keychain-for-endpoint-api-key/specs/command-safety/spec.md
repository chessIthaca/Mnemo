## ADDED Requirements

### Requirement: The Safety page switches where API keys are stored
The Safety page SHALL show where endpoint API keys are stored, in keys.toml or in the OS keychain, and SHALL let the user switch between the two with its own Save button. The keychain option MUST be disabled with a note on platforms other than Windows and macOS, and the page SHALL list any keychain references that cannot be read.

**Why:** Key storage is a security choice, and the Safety page is where the user already makes them; the user asked for it as an option in the Settings dialog. A separate Save button keeps a key move from riding along with an unrelated approval-mode save.

#### Scenario: Turn the keychain on
- **WHEN** the user selects the OS keychain and saves on Windows or macOS
- **THEN** the keys move and the page shows the keychain as the saved choice

#### Scenario: Unsupported platform
- **WHEN** the page opens on a platform other than Windows or macOS
- **THEN** the keychain option is disabled with a note


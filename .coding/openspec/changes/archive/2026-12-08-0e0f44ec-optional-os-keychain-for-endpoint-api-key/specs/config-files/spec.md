## ADDED Requirements

### Requirement: Endpoint API keys can live in the OS keychain
The system SHALL keep endpoint API keys in keys.toml by default and, when `[general] key_storage = "keychain"` is set on Windows or macOS, SHALL keep each endpoint key in the OS keychain with only a `keychain:<endpoint>` reference in keys.toml. Switching the setting SHALL move every endpoint key to the new place before clearing the old one. A reference the keychain cannot read MUST be kept unchanged and reported, and MUST NOT be dropped or replaced by plain text. MCP OAuth tokens stay in keys.toml.

**Why:** A security review found endpoint API keys stored as plain text at rest in keys.toml. File permissions limit who can read it, but an OS keychain is stronger. It is optional rather than forced because macOS can prompt for keychain access after an unsigned rebuild, and some users copy ~/.mnemo between machines; a forced migration would break both.

#### Scenario: Switch to the keychain
- **WHEN** the user switches key storage to the keychain on Windows or macOS
- **THEN** every endpoint key is written to the OS keychain
- **AND** keys.toml holds only keychain:<endpoint> references for them
- **AND** requests to those endpoints still authenticate

#### Scenario: Switch back to the file
- **WHEN** the user switches key storage back to the file
- **THEN** keys.toml holds the keys again
- **AND** the OS keychain items are removed

#### Scenario: Default is unchanged
- **WHEN** key_storage is not set
- **THEN** keys.toml and config.toml are written exactly as before

#### Scenario: Unreadable reference
- **WHEN** a keychain reference cannot be read
- **THEN** the reference stays in keys.toml unchanged
- **AND** that endpoint is treated as having no key and its name is reported


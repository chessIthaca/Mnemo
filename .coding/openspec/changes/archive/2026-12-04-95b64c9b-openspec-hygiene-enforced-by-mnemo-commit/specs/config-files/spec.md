## ADDED Requirements

### Requirement: OpenSpec hygiene keys are documented
docs/CONFIGURATION.md SHALL document the .coding/openspec/config.yaml keys source_roots, ungoverned, strict_ownership, behaviour_signals.data_files and behaviour_signals.version_patterns, and directory globs in governed_files, each with its default and an example.

**Why:** New config keys that only exist in code are not usable: a project lead must know to set source_roots before the ownership lint does anything, and the FactoryGame monsters gap was exactly a missing config entry nobody knew to add.

#### Scenario: The keys are documented
- **WHEN** a user reads docs/CONFIGURATION.md
- **THEN** each new OpenSpec key is listed with its default and an example


# Config files

## Purpose
The files that hold Mnemo's settings — `config.toml`, `endpoints.toml`, `keys.toml`, `mcp.toml`, and the shared project registry `projects.toml` — and the rules for writing them: the DTO a settings page round-trips, the patch that changes only what that page owns, the staged whole-file save that recovers from a half-finished write, the watcher that reloads a hand edit, and the OpenSpec capability config an edit must not damage. `settings-dialog` owns the settings dialog's own behaviour (leaving with unsaved edits, page switching, the one model-price editor) and its `settingsEngine.ts` transport; `tier-ladder` owns the tier ladder, the Tiers page and the serialized configuration write lock; `project-lifecycle` owns the project registry's lifecycle and the per-project state files; `backlog` owns `.coding/backlog.jsonl`; this capability owns the config files' formats, their DTO and the save path.

## Requirements

### Requirement: A save rewrites only the section its page owns
A settings save SHALL rewrite only the sections the saving page owns, and every other section already in the file SHALL survive it byte-for-byte as loaded content. Comments and keys the schema does not know SHALL NOT be treated as state: the typed configuration is the source of truth, and a key no field claims is dropped when the file is written.

**Why:** The failure this rule answers (SPEC 7fb102d3, BUG 663f4d68) was a save that replaced a whole table with what the page happened to hold, so reopening and saving a settings page silently wiped lane targets the page never showed. The rule that a page writes only its own sections is what makes a settings page safe to open: the reader cannot lose a setting they were not editing. The second half of the rule is the deliberate opposite of the old expectation that unknown keys survive: a key the schema does not know has no owner, no page and no validation, so carrying it through the writer would preserve a value nothing in the product acts on — the format is typed, and the file is written from the typed model.

**Decisions:**
- Page-owned sections, not whole-file replacement (SPEC 7fb102d3's defect).
- Unknown keys and comments are dropped by design; the rejected "unknown keys survive" wording is recorded here rather than in a test (capabilities.md:127).
- Per-project state files and `.coding/backlog.jsonl` are out of scope: `project-lifecycle` and `backlog` own them.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · SPEC 7fb102d3 and BUG 663f4d68 (a settings save that wiped lane targets); the page-owned-section fixtures in `src-tauri/src/mnemo2/model_settings.rs:777-786`

#### Scenario: A page saves what it does not show
- **WHEN** a settings page that never rendered the routing table saves
- **THEN** the routing section keeps every value it had
- **AND** only the sections that page owns are rewritten

#### Scenario: A hand-written key
- **WHEN** the user adds a key no config field claims and then saves a page
- **THEN** that key is gone from the rewritten file
- **AND** no other section changes

### Requirement: Every settings field round-trips through the DTO
Every setting a page can change SHALL exist in the settings DTO in both directions — read into the page and validated on save — and a value the page can send SHALL be accepted or refused with a message naming the field. A setting only the window uses SHALL stay out of the engine patch, and a patch SHALL leave the window's own settings section intact.

**Why:** A field that exists in one direction only is worse than a missing field: the page shows it, the user changes it, the save succeeds and the change goes nowhere. Making the DTO the single contract makes that a compile-time or test-time failure instead of a silent one. Keeping window-only settings out of the engine's patch is the same rule seen from the other side: the engine must not be handed fields it cannot use, and a save from the engine must not overwrite the window's section.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · the DTO and its validation in `src/config/settings_dto.rs` and `src/config/patch.rs`; HOW 8c7ea1d1 (a new settings field also needs the contract surface updated)

#### Scenario: A field the page can set
- **WHEN** a page saves a changed value
- **THEN** the next read of the DTO returns that value
- **AND** an invalid value is refused with the field named

#### Scenario: A window-only setting
- **WHEN** the engine applies a settings patch
- **THEN** the patch carries no window-only field
- **AND** the window's own section is unchanged

### Requirement: A save writes whole files and recovers a half-finished one
A settings save SHALL stage each target file beside it, snapshot every existing target before the first rename, and rename the staged files into place; on any rename failure it SHALL restore every file that already had a snapshot, and on success it SHALL delete the snapshots. A later start that finds a staged or snapshot file left behind SHALL recover the durable content from it rather than load empty defaults.

**Why:** A config save touches several files at once and a crash between two renames would otherwise leave a project with one new file and one old one — or worse, with a truncated file that fails to load and resets every setting. Staging plus snapshots makes the multi-file write behave like one: either all files move, or the ones that did move are put back. The recovery pass exists because a crash can happen between the renames and the cleanup too, and a leftover `.bak` is the only durable copy of the settings the user had.

**Decisions:**
- The write is serialized by the OS lock on `config.write.lock`, which `tier-ladder` owns ("Serialized configuration writes"); this capability owns what happens inside that lock.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · the staged `.tmp`/`.bak` save and its recovery pass in `src/config/mod.rs:338-346,664-790`

#### Scenario: A rename fails midway
- **WHEN** the second file's rename fails after the first succeeded
- **THEN** the first file is restored from its snapshot
- **AND** the save reports the failure

#### Scenario: A crash left a snapshot behind
- **WHEN** an engine starts and finds a `.bak` or a staged `.tmp` for a config file
- **THEN** it recovers the durable content
- **AND** it does not load empty defaults

### Requirement: A hand edit is picked up without a restart, or reported
A change to one of the live config files made outside the app — a hand edit, or another instance's save — SHALL reach the running engine without a restart, as one reload per burst of file events, and the staged and snapshot names SHALL NOT count as changes. A reload the engine rejects SHALL be reported to the window as a failed notice naming the file, and the previous settings SHALL stay in effect.

**Why:** The config files are plain text in a known directory, so people edit them by hand and two instances save over each other; before the watcher the edit simply did not apply until the next start, which made the file look broken. One reload per burst matters because a save touches four files plus their staging copies, and reloading per event would apply half a save. Reporting a rejected edit is the other half: silently keeping old settings while the file says otherwise leaves the user debugging the wrong thing.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `src/host/config_watcher.rs` (OS-only, coalesced, bounded) and the reload notice in `mnemo2/src/lib/settingsReload.ts`

#### Scenario: A hand edit
- **WHEN** the user edits `config.toml` in an editor while the app runs
- **THEN** the engine reloads once the edit settles
- **AND** the new value is in effect without a restart

#### Scenario: An edit that does not load
- **WHEN** the edited file no longer parses
- **THEN** the window shows a failed reload notice naming the file
- **AND** the settings that were in effect stay in effect

### Requirement: An OpenSpec capability edit keeps its comments and governed files
Editing a capability through the app — activating a schema, renaming or describing a capability — SHALL rewrite only the keys that edit owns, and SHALL keep the file's comments, its `governed_files` entries and any unknown keys byte-for-byte as they were.

**Why:** `.coding/openspec/config.yaml` is a hand-maintained file that also carries the governed-files map the spec-impact gate reads, so an edit made from a settings page must not be able to disarm that gate as a side effect. This is the narrower rule than the config-files save: the capability config is a project artifact people edit by hand and merge through git, so comments and unknown keys are meaning, not noise. The test that pins it exists because the failure is invisible — the gate simply stops matching.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · SPEC a707e9fa (OpenSpec always used capability file maps); `make_active_keeps_governed_files_and_comments` in `src-tauri/src/mnemo2/specs_settings.rs:2180-2215`

#### Scenario: Activating a capability
- **WHEN** the user activates a different schema
- **THEN** `governed_files` keeps every entry it had
- **AND** the file's comments keep their bytes

#### Scenario: A capability with an unknown key
- **WHEN** the app edits a capability block that carries a key it does not model
- **THEN** that key is still in the file afterwards

### Requirement: OpenSpec hygiene keys are documented
docs/CONFIGURATION.md SHALL document the .coding/openspec/config.yaml keys source_roots, ungoverned, strict_ownership, behaviour_signals.data_files and behaviour_signals.version_patterns, and directory globs in governed_files, each with its default and an example.

**Why:** New config keys that only exist in code are not usable: a project lead must know to set source_roots before the ownership lint does anything, and the FactoryGame monsters gap was exactly a missing config entry nobody knew to add.

**History:**
- 2026-12-04 · added · plan 95b64c9b "OpenSpec hygiene enforced by Mnemo: committed closes, ownership lint, spec History, revisions, drift pass, backfill" · documents the OpenSpec hygiene config keys · [change](../../changes/archive/2026-12-04-95b64c9b-openspec-hygiene-enforced-by-mnemo-commit/)

#### Scenario: The keys are documented
- **WHEN** a user reads docs/CONFIGURATION.md
- **THEN** each new OpenSpec key is listed with its default and an example

### Requirement: Endpoint API keys can live in the OS keychain
The system SHALL keep endpoint API keys in keys.toml by default and, when `[general] key_storage = "keychain"` is set on Windows or macOS, SHALL keep each endpoint key in the OS keychain with only a `keychain:<endpoint>` reference in keys.toml. Switching the setting SHALL move every endpoint key to the new place before clearing the old one. A reference the keychain cannot read MUST be kept unchanged and reported, and MUST NOT be dropped or replaced by plain text. MCP OAuth tokens stay in keys.toml.

**Why:** A security review found endpoint API keys stored as plain text at rest in keys.toml. File permissions limit who can read it, but an OS keychain is stronger. It is optional rather than forced because macOS can prompt for keychain access after an unsigned rebuild, and some users copy ~/.mnemo between machines; a forced migration would break both.

**History:**
- 2026-12-08 · added · plan 0e0f44ec "Optional OS keychain for endpoint API keys (Windows + macOS), switched on the Safety page" · optional OS keychain storage for endpoint API keys · [change](../../changes/archive/2026-12-08-0e0f44ec-optional-os-keychain-for-endpoint-api-key/)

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

### Requirement: The Responses API switch is a settings field
The `use_responses_api` endpoint setting SHALL exist in the settings DTO in both directions — read into the Endpoints page and validated on save — and SHALL survive a settings-page save, including when the value came from a hand edit the watcher reloaded.

**Why:** A field that exists in the schema but not the DTO is unreachable from the page, and a page save that drops hand-edited values is exactly the failure the round-trip and page-owned-section rules exist to prevent — both failure modes have precedent in the off-wire field's plumbing.

**History:**
- 2026-12-13 · added · plan 3a544e12 "Wire use_responses_api through endpoint config so OpenAI reasoning models work in workers" · Add the Responses-API switch to the settings DTO and the patch preservation. · [change](../../changes/archive/2026-12-13-3a544e12-wire-use-responses-api-through-endpoint-c/)

#### Scenario: The page round-trips it
- **WHEN** the Endpoints page saves a changed use_responses_api value
- **THEN** the next DTO read returns that value
- **AND** a save from any other page leaves it unchanged

#### Scenario: A hand edit survives a later save
- **WHEN** endpoints.toml is hand-edited with use_responses_api = true and later any settings page saves
- **THEN** the value is still present in the rewritten file

## History

- 2026-12-04 · plan 95b64c9b "OpenSpec hygiene enforced by Mnemo: committed closes, ownership lint, spec History, revisions, drift pass, backfill" · added "OpenSpec hygiene keys are documented" — documents the OpenSpec hygiene config keys · [change](../../changes/archive/2026-12-04-95b64c9b-openspec-hygiene-enforced-by-mnemo-commit/)
- 2026-12-08 · plan 0e0f44ec "Optional OS keychain for endpoint API keys (Windows + macOS), switched on the Safety page" · added "Endpoint API keys can live in the OS keychain" — optional OS keychain storage for endpoint API keys · [change](../../changes/archive/2026-12-08-0e0f44ec-optional-os-keychain-for-endpoint-api-key/)
- 2026-12-13 · plan 3a544e12 "Wire use_responses_api through endpoint config so OpenAI reasoning models work in workers" · added "The Responses API switch is a settings field" — Add the Responses-API switch to the settings DTO and the patch preservation. · [change](../../changes/archive/2026-12-13-3a544e12-wire-use-responses-api-through-endpoint-c/)

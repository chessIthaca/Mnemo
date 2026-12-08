# Command safety

## Purpose
When a tool call may run without asking the operator: the decision order (the safety mode, the project's auto-approve rules, and the operations no rule may ever silence), the rule shapes and the file they live in, the Safety page that edits mode, rules, the always-ask git list and where endpoint API keys are stored, and the limits that bound a shell call and a background job. What a worker's own permissions do with these is the worker lifecycle's subject, and how keys.toml and the OS keychain hold the keys is config-files' subject; this capability is about the lead's gate, the Safety page's controls and the two long-running tools' bounds.

## Requirements

### Requirement: An approval decision is the safety mode, then the rules, then the tool's never-auto set
A tool call SHALL be gated when its safety level needs approval under the active mode: `approve-each-action` and `auto-read-approve-writes` gate every `NeedsApproval` call, `auto-approve-project` additionally lets a `NeedsApproval` call through only when it is statically provable that the call stays inside the project directory, and `autonomous` gates none; a call SHALL be gated whatever the mode when the tool's own never-auto check matches it or a policy gate demands approval; and an auto-approve rule SHALL skip the prompt only for a call no never-auto check matched.

**Why:** The mode alone is too coarse — `approve-each-action` would ask about every read if the level did not distinguish one — and rules alone forget what the operator decided last week. The three layers answer three different questions: how much do I trust this project, what have I already allowed, and what must never run unattended. The order matters because it is the safety property: a rule is a decision about ordinary work and can never widen itself into a core operation.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `needs_approval`/`is_project_scoped` in `src/agent/approval.rs:65-206` and the gating order (`force_prompt`, the rules shortcut) in `src/agent/dispatch.rs:612-696`

#### Scenario: A write under approve-each-action
- **WHEN** a `NeedsApproval` call is dispatched under `approve-each-action`
- **THEN** it is gated and the prompt is raised

#### Scenario: A shell call under auto-approve-project
- **WHEN** a shell call needs approval under `auto-approve-project`
- **THEN** it is gated, because a shell command is never provably project-scoped

#### Scenario: A read
- **WHEN** a read-only call is dispatched under `approve-each-action`
- **THEN** it runs without a prompt

#### Scenario: A matching rule under autonomous
- **WHEN** a rule matches a call under `autonomous`
- **THEN** the rule is irrelevant and the call runs, because the mode already gates nothing

### Requirement: A core git operation always asks, whatever the mode and whatever the rules say
A git call whose subcommand is in `[git] core_operations` — `merge` and `push` by default — and a shell command that resolves to one of those git operations SHALL be forced to the approval prompt even under `autonomous` and even when an auto-approve rule matches; the list SHALL default to `merge` and `push`, SHALL accept any git subcommand word, and a change to it SHALL be observed by the next call without a restart.

**Why:** `merge` and `push` are the two acts whose damage is not local: they land commits on a shared branch and put them on a remote. An auto-approve mode or a remembered rule is consent for ordinary work, not a standing consent for those, and the shell carries the same check because `git push` typed into a shell is the same act as the git tool's push. The list lives in config so an operator can add a subcommand, and it has to take effect on the next call or the page that edits it would be lying.

**Decisions:**
- The list is a live shared vector that the built tools read on each never-auto check, so a settings save is observed without rebuilding them (factory.rs:398-401,826-832).
- The shell resolves a command to its git operation before checking the list, so `git push` through the shell is gated exactly like the git tool's push (shell.rs's core-git guard; the factory test at factory.rs:2335-2380).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `Tool::never_auto_for`, the `[git] core_operations` default in `src/config/general.rs:883-889`, and the live wiring in `src/agent/factory.rs:398-401,826-832`

#### Scenario: A merge under autonomous
- **WHEN** the lead runs a git merge under `autonomous`
- **THEN** the approval prompt is raised anyway

#### Scenario: A push through the shell
- **WHEN** the lead runs `git push` through the shell tool
- **THEN** the approval prompt is raised, as for the git tool's push

#### Scenario: A read-only git subcommand
- **WHEN** the lead runs `git status`
- **THEN** it is not forced to the prompt by this list

#### Scenario: An added subcommand
- **WHEN** the operator adds `checkout` to the list and the lead runs `git checkout`
- **THEN** the very next checkout call is forced to the prompt

### Requirement: An auto-approve rule is a literal signature, a tool prefix, or a command class
An auto-approve rule SHALL be one of two kinds: a `literal` rule whose pattern is a regex over the call's signature `"<tool>:<key argument>"` — saved either as the exact escaped signature (the "allow this" action) or as the tool prefix `^<tool>:` (the "allow for this project" action) — or a `command_class` rule whose pattern is a shell command's normalized safety class and which applies only to the shell; the key argument SHALL be the file path for file tools, the command for the shell, the resolved subcommand for git, the pattern for search, and empty for any other tool; a command that is chained, unknown or unparseable SHALL have no class, so it cannot be saved as a class rule and still asks; and saving a rule identical to an existing one SHALL be a no-op.

**Why:** The three shapes answer three different asks: allow this exact call, allow this tool here, allow this operation wherever it is typed. A literal rule is the narrowest and is what the approval prompt's "allow this" creates; a prefix rule is "allow for project", which is an additive, persistent rule instead of a global mode flip; a class rule is "mark safe (same operation)", and it deliberately ignores cosmetic output filtering (`Select-String`, `2>&1`) so the same work does not ask twice. A chained command (`&&`, `;`) is a different act from the one that was approved, so it must fall back to asking, and it can have no rule saved for it.

**Decisions:**
- A chained, unknown or unparseable command classifies to no class, and the class-rule save refuses it with that reason (safety_rules.rs:374-398).
- A duplicate rule of the same kind and pattern is skipped, so saved rules stay a set (safety_rules.rs:330-345,356-372,399-407).
- A `command_class` rule is accepted only for the shell tool; any other tool is an error (safety_rules.rs:386-391).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `RuleKind`, `signature`/`key_argument` and `add_rule`/`add_rule_broad`/`add_rule_class` in `src/safety_rules.rs:75-93,330-450`

#### Scenario: Allow this call
- **WHEN** the operator allows one `file_write` of `src/lib.rs`
- **THEN** the saved pattern matches that call and no other path

#### Scenario: Allow this tool in the project
- **WHEN** the operator allows every `file_write`
- **THEN** a broad rule with the prefix `^file_write:` matches any path
- **AND** other tools are unaffected

#### Scenario: Mark safe, same operation
- **WHEN** the operator marks `cargo test` safe and later runs it with `2>&1`
- **THEN** the command matches the saved class and does not ask

#### Scenario: A chained command
- **WHEN** the operator tries to mark `cargo test && git push` safe
- **THEN** no class rule is saved
- **AND** the refusal says the command cannot be classified

### Requirement: The rules file is re-read on change, and one bad pattern does not take the list down
The project's `.coding/safety.toml` SHALL hold the rules as `[[rule]]` entries with `tool`, `pattern` and an optional `kind` that defaults to `literal`, so a file without the field keeps working; a missing file SHALL mean no rules; a rule whose regex does not compile SHALL be skipped while the remaining rules still load and apply; invalid TOML SHALL be an error, and a raw save SHALL leave the file unchanged when its text does not parse; and a live rule set SHALL re-read the file when its modification time changes, so an edit takes effect on the next call without a restart.

**Why:** A rule that saves and then silently never matches is worse than a visible failure, which is why the Settings editor compiles every pattern before writing. The file is also edited by hand and by other tools, so one broken pattern must not disable every rule beside it: the rest of the list keeps working and the bad entry is skipped. The modification-time check is what makes an edit apply to the next call — a rule set that only read at startup would make the page's promise false.

**Decisions:**
- Two write paths with different strictness: the rule editor refuses an invalid regex, while the raw editor validates the TOML and skips a bad regex so the file is still written for the user to fix (safety_rules.rs:420-436; safety_settings.rs:97-118).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `parse`/`read_optional`/`write_rules` and the mtime reload in `src/safety_rules.rs:160-300,415-470`, with `is_safe` consulting the cache at `safety_rules.rs:200-260`

#### Scenario: A hand-edited bad pattern
- **WHEN** the file holds one rule whose regex does not compile
- **THEN** that rule is skipped and the other rules still match

#### Scenario: Invalid TOML through the raw editor
- **WHEN** the raw editor saves text that does not parse
- **THEN** the save is refused and the file is unchanged

#### Scenario: An edit while the lead is open
- **WHEN** the file is edited while a lead session is running
- **THEN** the next tool call consults the new rules

#### Scenario: A rule file without a kind
- **WHEN** a rule entry omits `kind`
- **THEN** it is a literal rule

### Requirement: The Safety page edits the mode, the rules and the always-ask list, and says when a save takes effect
The Safety page SHALL read and write the saved mode (`[general] safety`), the open project's safety rules, and the machine-global `[git] core_operations` list; a mode save SHALL reach an open lead's next tool call without a restart and the snapshot SHALL report whether a live lead will pick it up now or at the next project open; the rules editor SHALL be reported closed while no project is open; every literal pattern SHALL be compiled by the kernel's own rule compiler and every git entry SHALL be validated as one subcommand word before either is saved; and the page SHALL state that the mode gates the lead only, because team workers run with permissions overridden and never prompt.

**Why:** An editor that implies a control it does not have is worse than no editor: the mode looks like it governs every agent in the app while workers never prompt at all, and rules look machine-wide while they live in one project's state directory. The page therefore reports both hints in plain words — whether a live lead will follow the save now, and whether a project is open at all. Validation happens before the write because both fields fail silently otherwise: a typo'd regex never matches, and a misspelled git subcommand never gates.

**Decisions:**
- Both surfaces ride the one sanctioned settings pipeline (`patch_settings`), which persists the value and pushes the mode and the core-operations list into the engine and the factory (safety_settings.rs:10-42).
- The git subcommand entries fold case and surrounding spaces, drop empties, keep first-seen order for duplicates, and may be empty — an empty list forces no prompt and leaves the decision to the mode and the rules (safety_settings.rs:120-160).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `SafetySettingsWire`/`validate_rules`/`validate_git_approval` in `src-tauri/src/mnemo2/safety_settings.rs:57-200` and the page in `mnemo2/src/components/SafetyPage.svelte` with `mnemo2/src/lib/safetySettings.ts`; plan f1bd54e5

#### Scenario: A mode save with a live lead
- **WHEN** the operator saves a new mode while a lead is running
- **THEN** the lead's next tool call follows the new mode
- **AND** the snapshot reports the change as live

#### Scenario: No project open
- **WHEN** no project is open
- **THEN** the rules editor is reported closed
- **AND** the git list is still shown and editable

#### Scenario: An invalid pattern
- **WHEN** a rule's literal pattern does not compile
- **THEN** the save is refused with an error naming the rule

#### Scenario: A misspelled git subcommand
- **WHEN** a git entry is not a single subcommand word
- **THEN** the save is refused with an error naming the entry

### Requirement: A shell call is bounded by a silence limit and a hard cap, and its process tree dies with it
A shell call SHALL be killed when it prints nothing for 20 minutes, SHALL be killed when it has run for 60 minutes however chatty it is, and SHALL take its whole process tree with it when it is killed or finishes.

**Why:** A silent stretch is normal: rustc prints one line per crate and then nothing until the crate finishes, and on a cold workspace that outlasts five minutes — the older limit killed real builds. A chatty runaway needs a backstop the silence limit cannot give, so the total cap exists independently of it. The tree matters because killing only the parent of a build leaves its compiler children running and holding the machine, which is how a cancelled build once kept a checkout busy.

**Decisions:**
- 20 minutes of silence and a 60-minute total, raised from the shorter limits that killed builds (plan 5b85ab61, bug 4b4377ce; shell.rs:80-93).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `DEFAULT_SILENCE`/`DEFAULT_TOTAL` and `RunLimits` with the process-tree guard in `src/tool/agent/shell.rs:80-93,436-530,956-1020`

#### Scenario: A quiet build
- **WHEN** a command prints nothing for 21 minutes
- **THEN** it is killed as silent
- **AND** the result says how long it was quiet

#### Scenario: A chatty runaway
- **WHEN** a command keeps printing for more than 60 minutes
- **THEN** it is killed at the total cap

#### Scenario: A build printing once per crate
- **WHEN** a long build prints a line every few minutes
- **THEN** neither limit kills it

#### Scenario: Children of a killed command
- **WHEN** a killed command had started child processes
- **THEN** they are killed with it

### Requirement: A job has no silence limit, a three-hour cap, four slots, and is never a recorded check
A background job SHALL run under a total cap of three hours with no silence limit; at most four jobs SHALL run at once per session, and a fifth SHALL be refused until one finishes or is killed; `job_wait` SHALL block at most 30 minutes per call (600 seconds by default) and `job_tail` SHALL return at most 400 lines (60 by default); and a job SHALL NOT be recorded as a check even when its command is one of the session's check commands.

**Why:** A job exists for work that must outlive one call — a cold workspace build, a slow test run, a release — so a silence limit would kill it for doing exactly what it was started for, and the model watches it with `job_wait` instead of holding a call open. Unbounded jobs would compete for the same cores, so a slot limit turns the fifth into a decision rather than a slowdown. A job is never measured against the worktree and never takes the recorded-check path, so counting it as a check would record evidence that proves nothing about the merged tip.

**Decisions:**
- The same `RunLimits` type carries both tools' bounds, with the silence half disabled for a job and a three-hour total instead of one hour (jobs.rs:75-81; shell.rs:956-960).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `JOB_TOTAL`, `MAX_RUNNING_JOBS`, `DEFAULT_WAIT_S`/`MAX_WAIT_S`, `DEFAULT_TAIL_LINES`/`MAX_TAIL_LINES` and `CHECK_NOT_RECORDED_NOTE` in `src/tool/agent/jobs.rs:75-140`

#### Scenario: A fifth job
- **WHEN** four jobs are running and the lead starts a fifth
- **THEN** the start is refused
- **AND** it succeeds once one job finishes or is killed

#### Scenario: Watching a job
- **WHEN** the lead calls `job_wait` with a longer timeout
- **THEN** the call returns after at most 30 minutes

#### Scenario: A session check command as a job
- **WHEN** the lead starts its session's configured check command as a job
- **THEN** the job says it is not a recorded check

### Requirement: The Safety page switches where API keys are stored
The Safety page SHALL show where endpoint API keys are stored, in keys.toml or in the OS keychain, and SHALL let the user switch between the two with its own Save button. The keychain option MUST be disabled with a note on platforms other than Windows and macOS, and the page SHALL list any keychain references that cannot be read.

**Why:** Key storage is a security choice, and the Safety page is where the user already makes them; the user asked for it as an option in the Settings dialog. A separate Save button keeps a key move from riding along with an unrelated approval-mode save.

**History:**
- 2026-12-08 · added · plan 0e0f44ec "Optional OS keychain for endpoint API keys (Windows + macOS), switched on the Safety page" · API key storage switch on the Safety page · [change](../../changes/archive/2026-12-08-0e0f44ec-optional-os-keychain-for-endpoint-api-key/)

#### Scenario: Turn the keychain on
- **WHEN** the user selects the OS keychain and saves on Windows or macOS
- **THEN** the keys move and the page shows the keychain as the saved choice

#### Scenario: Unsupported platform
- **WHEN** the page opens on a platform other than Windows or macOS
- **THEN** the keychain option is disabled with a note

## History

- 2026-12-08 · plan 0e0f44ec "Optional OS keychain for endpoint API keys (Windows + macOS), switched on the Safety page" · added "The Safety page switches where API keys are stored" — API key storage switch on the Safety page; Purpose: The Safety page also switches where endpoint API keys are stored; key storage itself lives in config-files. · [change](../../changes/archive/2026-12-08-0e0f44ec-optional-os-keychain-for-endpoint-api-key/)

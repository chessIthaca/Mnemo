## ADDED Requirements

### Requirement: The pre-search hint points long lead commands at lead_run
The PreToolUse `hint --pre-search` hook SHALL add context suggesting lead_run when a Bash or PowerShell command in a registered Mnemo project starts with a known long build or test command, and MUST stay silent inside a `.worktrees` checkout, outside a registered project and for other commands. It MUST NOT block the command or set a permission decision.

**Why:** A lead that forgets lead_run runs its builds in a shell again and the user sees nothing. A nudge in the existing non-blocking hint reaches every project's lead without a new hook; blocking was rejected because the shell command is still valid and lead_run only takes allow-listed commands.

#### Scenario: Long build in the lead checkout
- **WHEN** the lead runs cargo test --workspace through Bash in a registered project
- **THEN** the hook adds context naming lead_run
- **AND** the command still runs

#### Scenario: Worker checkout stays quiet
- **WHEN** the same command runs inside a .worktrees checkout
- **THEN** the hook adds nothing


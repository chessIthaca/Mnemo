## MODIFIED Requirements

### Requirement: A run skips the commands a change cannot affect
A run SHALL read the change it is checking against the merge base and skip a command whose `[paths]` globs match no changed path. For a Markdown-only change a run SHALL skip every command except one whose `[paths]` globs match a changed path, which SHALL run. A run SHALL NOT skip anything when the change is unknown or empty, when `.coding/checks.toml` itself changed, or when any non-Markdown path matches no command's globs at all.

**Why:** The slowest part of a worker's turn was running the whole battery for a diff that touched one frontend file or one paragraph of documentation, so path scoping skips what a change cannot affect. Skipping every command for any Markdown-only diff was too broad: the Rust crates embed Markdown (mnemo2/plugin skills, .coding/skills) that tests guard, so SKILL.md edits merged untested. A glob that names a Markdown path is the checks file saying that Markdown matters; ignoring it was rejected, and so was dropping the docs-only skip altogether, which would rerun the battery for every plain docs edit. The three fallbacks still run everything, so a wrong skip can only come from a glob the checks file itself declares.

**Decisions:**
- Markdown-only diffs keep the documentation-only skip reason for commands no glob claims, including commands without a [paths] entry; only a positive glob match turns a command back on.

#### Scenario: A Markdown-only change
- **WHEN** a worker's diff touches only Markdown that no command's globs match
- **THEN** every command is skipped for that reason
- **AND** the run reports the skips instead of a bare pass

#### Scenario: Markdown a command claims
- **WHEN** a worker's diff touches only Markdown under mnemo2/plugin/skills/
- **WHEN** and a command's [paths] globs include mnemo2/plugin/**
- **THEN** that command runs
- **AND** every other command is skipped as documentation-only

#### Scenario: The checks file changed
- **WHEN** a diff changes `.coding/checks.toml`
- **THEN** nothing is skipped

#### Scenario: A path no command claims
- **WHEN** a diff changes a non-Markdown path that no command's globs match
- **THEN** every command runs


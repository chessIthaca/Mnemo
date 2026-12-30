# agent-workers: text before plan fa1fa029

### Requirement: The plugin and its helper are shipped, and Connect registers them
On every start Mnemo SHALL write `<config>/claude-plugin` as a ready local marketplace, with the plugin files compiled into the app and the `mnemo2-mcp` helper copied from beside the running app, so an installed app carries the helper without a source build. Settings > Claude Code SHALL show that snapshot and SHALL register the marketplace and install the plugins through the `claude` CLI only when the user asks. An existing `mnemo` marketplace that points at a source checkout MUST be left alone, and a missing helper or a failed registration SHALL be reported with the CLI's own message.

**Why:** A plugin the user has to copy into place by hand is a plugin most users never get: Claude Code's session is the one place the team tools are actually used, and the helper is the only way that session reaches Mnemo. Shipping both from the executable is what makes an installed Mnemo2 self-sufficient. Leaving a source-checkout marketplace alone is deliberate — a developer running Mnemo from a checkout must keep the plugin they are editing rather than have it replaced by the compiled-in copy each start.

**Decisions:**
- The plugin and the helper ship compiled into the app and are written under `<config>/claude-plugin` on every start, with the copy keeping the source's mtime because the helper's delegate rule reads it (src-tauri/src/mnemo2/claude_code.rs:7-25).
- A `mnemo` marketplace that points at a source checkout is left alone (src-tauri/src/mnemo2/claude_code.rs:21-25).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · the shipped marketplace and the Connect path in `src-tauri/src/mnemo2/claude_code.rs`, `mnemo2/src/components/ClaudeCodePage.svelte` and `mnemo2/src/lib/claudeCode.ts`; plan 5b9975c1

#### Scenario: A fresh install
- **WHEN** the app starts
- **THEN** `<config>/claude-plugin` is a usable local marketplace with the plugin files and the helper

#### Scenario: Connect is pressed
- **WHEN** the user connects on Settings > Claude Code
- **THEN** the marketplace is registered and the plugins are installed through the `claude` CLI
- **AND** the page shows the resulting status

#### Scenario: A developer's source marketplace
- **WHEN** a `mnemo` marketplace already points at a source checkout
- **THEN** Mnemo leaves it in place

### Requirement: The helper finds the instance that owns the project
The helper SHALL find the Mnemo2 instance that owns a project by listing the run files under `<config>/run`, pinging only the candidates whose open project contains the caller's directory, and dropping the dead ones. It MUST NOT touch the network unless a run file already names a matching project. When no live instance owns the project it SHALL start one, holding a lock so two helpers cannot both start it, and SHALL report a recent open failure instead of retrying it inside the freshness window. Every lookup SHALL fit the hook budget.

**Why:** A Claude Code session calls the helper on every hook, so the lookup has to be cheap and it has to be right about which window owns a folder. Reading the run files first is what keeps the common case to a directory listing; the ping is only paid for a candidate whose project actually contains the caller. The start lock matters because two hooks can fire at once and two instances on one project is the situation the instance marker exists to warn about.

**Decisions:**
- Every running Mnemo2 writes `<config>/run/mnemo2-<pid>.json`; the helper lists those, pings the matching candidates and drops the dead ones (src-tauri/mnemo2-app/src/mnemo2_mcp/instance.rs:5-10).
- The hook path gets a 3 s lookup budget, a 1 s probe per candidate and one start lock that outlives a slow starter (src-tauri/mnemo2-app/src/mnemo2_mcp/instance.rs:26-47).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · the run-file lookup and start path in `src-tauri/mnemo2-app/src/mnemo2_mcp/instance.rs`

#### Scenario: A window already has the project
- **WHEN** a hook runs in a folder a live instance has open
- **THEN** the helper returns that instance without starting another

#### Scenario: No instance owns the project
- **WHEN** no live run file matches the folder
- **THEN** the helper starts Mnemo2 for that project under the start lock

#### Scenario: An instance died
- **WHEN** a run file's process is gone
- **THEN** the helper drops it and does not ping it

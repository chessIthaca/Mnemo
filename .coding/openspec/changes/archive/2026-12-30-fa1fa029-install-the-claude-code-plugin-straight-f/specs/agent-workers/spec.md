## ADDED Requirements

### Requirement: The plugin installs from the GitHub marketplace
The marketplace file at the root of Mnemo's repository SHALL let a user with an installed Mnemo2 install the `mnemo` plugin with its helper from GitHub. Its `mnemo` entry SHALL name the command `".mnemo/bin/mnemo2-mcp" plugin-dir`, which Claude Code runs from the home directory. `mnemo2-mcp plugin-dir` SHALL print exactly one line, the absolute path of the plugin folder the app wrote, and exit 0. When that folder or its helper is missing it SHALL print nothing on stdout, name the missing file and the remedy on stderr, and exit 1. It MUST NOT start Mnemo2 or change anything about the lead.

**Why:** The repository was already a marketplace, but the helper is not checked in, so an install from GitHub reported success and then could not connect. Asking the installed app for its own plugin folder keeps the plugin and the app on the same version without a release step. Rejected: a zip with the helpers for both systems (Claude Code on Windows starts the file without an extension and fails), checking the binaries in, and a Node launcher that Claude Code users may not be able to run.

**Decisions:**
- The plugin source is a `command` source in copy mode, because link mode is refused on Windows.
- A custom MNEMO_HOME is not supported on this route; Connect covers it.
- A source checkout has its own marketplace file under `mnemo2/`.
- Claude Code runs the command in the background after a session has loaded its plugins, so a newer plugin is fetched by one session and used from the one after it.
- Superseded during plan fa1fa029: "The marketplace file at the root of Mnemo's repository SHALL let a user with an installed Mnemo2 install the `mnemo` plugin with its helper from GitHub. Its `mn…" — rejected because The real install showed that the session which fetches a newer plugin still runs the old copy; the next one uses the new one.

#### Scenario: Install with the app present
- **WHEN** Mnemo2 has been started once and the user installs `mnemo@mnemo` from the GitHub marketplace and accepts the command
- **THEN** the plugin's MCP server connects

#### Scenario: The app is updated
- **WHEN** a newer Mnemo2 has written its plugin folder and a new Claude Code session starts
- **THEN** that session fetches the newer plugin without a reinstall
- **AND** the session after it runs the newer plugin

#### Scenario: The app was never started
- **WHEN** `mnemo2-mcp plugin-dir` runs and the plugin folder is missing
- **THEN** it exits 1 with nothing on stdout and tells the user to start Mnemo2 once

#### Scenario: The app is not installed
- **WHEN** the user accepts the command on a machine without Mnemo2
- **THEN** the install fails with the command and the system's own message
- **AND** the marketplace description names the Mnemo2 app as a requirement and where to get it

## MODIFIED Requirements

### Requirement: The plugin and its helper are shipped, and Connect registers them
On every start Mnemo SHALL write `<config>/claude-plugin` as a ready local marketplace, with the plugin files compiled into the app and the `mnemo2-mcp` helper copied from beside the running app, so an installed app carries the helper without a source build. A helper copy SHALL be put in place with one rename, so a reader never sees half a file. Settings > Claude Code SHALL show that snapshot and SHALL register the marketplace and install the plugins through the `claude` CLI only when the user asks. An existing `mnemo` marketplace that points at a source checkout or at Mnemo's GitHub repository MUST be left alone, and the page SHALL say which of the two it is. A missing helper or a failed registration SHALL be reported with the CLI's own message.

**Why:** A plugin the user has to copy into place by hand is a plugin most users never get: Claude Code's session is the one place the team tools are actually used, and the helper is the only way that session reaches Mnemo. Shipping both from the executable is what makes an installed Mnemo2 self-sufficient. Leaving a source-checkout marketplace alone is deliberate: a developer running Mnemo from a checkout must keep the plugin they are editing. The GitHub marketplace is left alone because it already follows the installed app, and installing from it runs a command that only the user may accept. Rejected: passing --yes from Connect.

**Decisions:**
- The plugin and the helper ship compiled into the app and are written under `<config>/claude-plugin` on every start, with the copy keeping the source's mtime because the helper's delegate rule reads it.
- A `mnemo` marketplace that points at a source checkout or at Mnemo's GitHub repository is left alone.
- Mnemo never accepts Claude Code's install command on the user's behalf.
- Superseded during plan fa1fa029: "On every start Mnemo SHALL write `<config>/claude-plugin` as a ready local marketplace, with the plugin files compiled into the app and the `mnemo2-mcp` helper …" — rejected because The Connect scenario read as if it also applied when a GitHub or source-checkout marketplace is already registered, where Connect runs no command.

#### Scenario: A fresh install
- **WHEN** the app starts
- **THEN** `<config>/claude-plugin` is a usable local marketplace with the plugin files and the helper

#### Scenario: Connect is pressed
- **WHEN** the user connects on Settings > Claude Code and Claude Code has no `mnemo` marketplace, or the app's own one
- **THEN** the app's local marketplace is registered or updated and the plugins are installed through the `claude` CLI
- **AND** the page shows the resulting status

#### Scenario: A developer's source marketplace
- **WHEN** a `mnemo` marketplace already points at a source checkout
- **THEN** Mnemo leaves it in place

#### Scenario: The GitHub marketplace is registered
- **WHEN** a `mnemo` marketplace already points at Mnemo's GitHub repository
- **THEN** Connect runs no command
- **AND** the page says the plugin comes from GitHub, or how to install it when it is missing

### Requirement: The helper finds the instance that owns the project
The helper SHALL find the Mnemo2 instance that owns a project by listing the run files under `<config>/run`, pinging only the candidates whose open project contains the caller's directory, and dropping the dead ones. It MUST NOT touch the network unless a run file already names a matching project. When a command needs the project's instance and no live one owns the project, it SHALL start one, holding a lock so two helpers cannot both start it, and SHALL report a recent open failure instead of retrying it inside the freshness window. A command that needs no instance, such as `plugin-dir`, SHALL neither look one up nor start one. Every lookup SHALL fit the hook budget.

**Why:** A Claude Code session calls the helper on every hook, so the lookup has to be cheap and it has to be right about which window owns a folder. Reading the run files first is what keeps the common case to a directory listing; the ping is only paid for a candidate whose project actually contains the caller. The start lock matters because two hooks can fire at once and two instances on one project is the situation the instance marker exists to warn about. A command that only reads installed files must work outside every project, and Claude Code runs plugin-dir from the home directory in every session, so it must never open a window as a side effect.

**Decisions:**
- Every running Mnemo2 writes `<config>/run/mnemo2-<pid>.json`; the helper lists those, pings the matching candidates and drops the dead ones (src-tauri/mnemo2-app/src/mnemo2_mcp/instance.rs).
- The hook path gets a 3 s lookup budget, a 1 s probe per candidate and one start lock that outlives a slow starter (src-tauri/mnemo2-app/src/mnemo2_mcp/instance.rs).

#### Scenario: A window already has the project
- **WHEN** a hook runs in a folder a live instance has open
- **THEN** the helper returns that instance without starting another

#### Scenario: No instance owns the project
- **WHEN** a command needs the instance and no live run file matches the folder
- **THEN** the helper starts Mnemo2 for that project under the start lock

#### Scenario: An instance died
- **WHEN** a run file's process is gone
- **THEN** the helper drops it and does not ping it

#### Scenario: A command that needs no instance
- **WHEN** `mnemo2-mcp plugin-dir` runs in any folder while Mnemo2 is closed
- **THEN** it answers from the installed files and no Mnemo2 starts


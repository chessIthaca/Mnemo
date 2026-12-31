# Agent workers

## Purpose
What makes a worker on an agent tier real plumbing rather than a convention: the Claude Code plugin and helper Mnemo ships and connects, the one stdio bridge a Claude Code session uses to reach Mnemo, the helper that finds (or starts) the instance owning a project, the transcript a run is read from and shown as the worker's thread, the fold that brings an agent which ran outside its pool back onto its branch, and the placement that decides which host a worker runs on before anything is provisioned. `tier-ladder` owns which tier runs as a Claude Code agent and that its worker is tracked, `external-lead` owns the lifecycle Mnemo keeps for such a worker (its derived phase, turn-end following, hand-back and finish, the pool checkout the WorktreeCreate hook hands out), `worker-brief` owns what a worker is told, and `dispatch-routing` owns the placement answer and the agent-dispatch queue; this capability owns the agent-worker code that makes those rules possible.

## Requirements

### Requirement: The plugin and its helper are shipped, and Connect registers them
On every start Mnemo SHALL write `<config>/claude-plugin` as a ready local marketplace, with the plugin files compiled into the app and the `mnemo2-mcp` helper copied from beside the running app, so an installed app carries the helper without a source build. A helper copy SHALL be put in place with one rename, so a reader never sees half a file. Settings > Claude Code SHALL show that snapshot and SHALL register the marketplace and install the plugins through the `claude` CLI only when the user asks. An existing `mnemo` marketplace that points at a source checkout or at Mnemo's GitHub repository MUST be left alone, and the page SHALL say which of the two it is. A missing helper or a failed registration SHALL be reported with the CLI's own message.

**Why:** A plugin the user has to copy into place by hand is a plugin most users never get: Claude Code's session is the one place the team tools are actually used, and the helper is the only way that session reaches Mnemo. Shipping both from the executable is what makes an installed Mnemo2 self-sufficient. Leaving a source-checkout marketplace alone is deliberate: a developer running Mnemo from a checkout must keep the plugin they are editing. The GitHub marketplace is left alone because it already follows the installed app, and installing from it runs a command that only the user may accept. Rejected: passing --yes from Connect.

**Decisions:**
- The plugin and the helper ship compiled into the app and are written under `<config>/claude-plugin` on every start, with the copy keeping the source's mtime because the helper's delegate rule reads it.
- A `mnemo` marketplace that points at a source checkout or at Mnemo's GitHub repository is left alone.
- Mnemo never accepts Claude Code's install command on the user's behalf.
- Superseded during plan fa1fa029: "On every start Mnemo SHALL write `<config>/claude-plugin` as a ready local marketplace, with the plugin files compiled into the app and the `mnemo2-mcp` helper …" — rejected because The Connect scenario read as if it also applied when a GitHub or source-checkout marketplace is already registered, where Connect runs no command.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · the shipped marketplace and the Connect path in `src-tauri/src/mnemo2/claude_code.rs`, `mnemo2/src/components/ClaudeCodePage.svelte` and `mnemo2/src/lib/claudeCode.ts`; plan 5b9975c1
- 2026-12-30 · modified · plan fa1fa029 "Install the Claude Code plugin straight from GitHub" · Connect recognizes the GitHub marketplace and leaves it alone; the helper copy lands with one rename (revised during plan) · [change](../../changes/archive/2026-12-30-fa1fa029-install-the-claude-code-plugin-straight-f/)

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

### Requirement: A Claude Code session reaches Mnemo over one stdio bridge
The plugin's MCP server SHALL be one stdio bridge that speaks newline-delimited JSON-RPC on stdin and stdout and relays it to the running Mnemo2 instance over loopback HTTP. Stdout MUST carry protocol lines only, with logs on stderr. Inside a registered project the bridge SHALL answer `initialize` itself, find or start the instance in the background, and let later requests wait for it; a `tools/list` that cannot get the instance within its wait SHALL be answered with no tools and followed by a `list_changed` when the instance is up, and a failed start MUST be answered with no tools rather than an error. Outside every registered project the bridge SHALL offer only a stub that lists the registered projects and turns the current folder into one, re-reading the registry on every request.

**Why:** Claude Code gives an MCP server about thirty seconds to connect and a cold Mnemo2 start can take longer, so a bridge that simply connected on demand would time out on every cold start. Answering the handshake itself and deferring the instance is what makes the session work. A failed start answers with no tools because Claude Code ignores a later `list_changed` from a server whose listing failed; the bridge keeps looking instead, so an app the user starts by hand still brings the tools in. The stub exists because a session in a folder Mnemo does not know yet would otherwise get an unhelpful empty server.

**Decisions:**
- The bridge keeps stdout for protocol lines only and logs to stderr (src-tauri/mnemo2-app/src/mnemo2_mcp/serve.rs:5-9).
- `initialize` is answered at once and the instance lookup runs in the background; `tools/list` waits at most its own limit, then answers with no tools and sends `list_changed` once the instance is up (src-tauri/mnemo2-app/src/mnemo2_mcp/serve.rs:17-26).
- A failed start is answered with no tools, never an error, and the bridge keeps looking (src-tauri/mnemo2-app/src/mnemo2_mcp/serve.rs:23-26).
- The unregistered-folder stub offers exactly two tools and re-reads the registry on every request (src-tauri/mnemo2-app/src/mnemo2_mcp/serve.rs:9-15).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · the `serve` bridge in `src-tauri/mnemo2-app/src/mnemo2_mcp/serve.rs`

#### Scenario: A cold project
- **WHEN** the session starts in a registered project whose Mnemo2 is not running
- **THEN** `initialize` is answered immediately
- **AND** the instance is found or started in the background and later tool calls reach it

#### Scenario: The start fails
- **WHEN** the instance cannot be started (a rebuild, a missing app, a project that will not open)
- **THEN** `tools/list` is answered with no tools and no error
- **AND** the bridge keeps looking and brings the tools in once an instance is up

#### Scenario: An unregistered folder
- **WHEN** the session starts outside every registered project
- **THEN** the stub offers only the two registry tools
- **AND** registering the folder starts its Mnemo2 and switches the session over

### Requirement: The helper finds the instance that owns the project
The helper SHALL find the Mnemo2 instance that owns a project by listing the run files under `<config>/run`, pinging only the candidates whose open project contains the caller's directory, and dropping the dead ones. It MUST NOT touch the network unless a run file already names a matching project. When a command needs the project's instance and no live one owns the project, it SHALL start one, holding a lock so two helpers cannot both start it, and SHALL report a recent open failure instead of retrying it inside the freshness window. A command that needs no instance, such as `plugin-dir`, SHALL neither look one up nor start one. Every lookup SHALL fit the hook budget.

**Why:** A Claude Code session calls the helper on every hook, so the lookup has to be cheap and it has to be right about which window owns a folder. Reading the run files first is what keeps the common case to a directory listing; the ping is only paid for a candidate whose project actually contains the caller. The start lock matters because two hooks can fire at once and two instances on one project is the situation the instance marker exists to warn about. A command that only reads installed files must work outside every project, and Claude Code runs plugin-dir from the home directory in every session, so it must never open a window as a side effect.

**Decisions:**
- Every running Mnemo2 writes `<config>/run/mnemo2-<pid>.json`; the helper lists those, pings the matching candidates and drops the dead ones (src-tauri/mnemo2-app/src/mnemo2_mcp/instance.rs).
- The hook path gets a 3 s lookup budget, a 1 s probe per candidate and one start lock that outlives a slow starter (src-tauri/mnemo2-app/src/mnemo2_mcp/instance.rs).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · the run-file lookup and start path in `src-tauri/mnemo2-app/src/mnemo2_mcp/instance.rs`
- 2026-12-30 · modified · plan fa1fa029 "Install the Claude Code plugin straight from GitHub" · only commands that need the project's instance look one up or start one; plugin-dir does neither · [change](../../changes/archive/2026-12-30-fa1fa029-install-the-claude-code-plugin-straight-f/)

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

### Requirement: An agent worker's run is read from its transcript
Mnemo SHALL follow a registered agent worker by reading its `agent-<id>.jsonl` transcript, and every phase, stall clock, hand-back and finish decision SHALL be derived from that file. The phase MUST NOT be stored as its own field. A run that starts after a close (a resume, a continuation or a restart) SHALL be bounded by a run floor — the transcript length at the run's start, kept in the worker record — so an earlier hand-back or turn end is never read as the new run's. The same transcript SHALL be shown as the worker's thread: its assistant and user text, its tool calls with their input, its tool results with large ones capped and images kept by reference. What the derived phase and finish state are shown as, and who finishes the worker, belong to `external-lead`.

**Why:** An agent worker runs in the lead's runtime, so the transcript is the only evidence Mnemo has, and a second copy of the run state would immediately disagree with it. The floor is what makes the evidence usable across runs: the same agent id keeps writing to the same file, so without a floor the previous run's hand-back reads as this run's and the worker finishes the moment it is resumed. Showing the transcript as the thread is what makes an agent worker look like a Mnemo worker in Mission Control instead of a black box.

**Decisions:**
- The watcher reads the agent's `agent-<id>.jsonl` and derives its state; the phase is derived, never stored (src-tauri/src/mnemo2/team/agent_watch.rs:5-40, 1812-1830).
- A new run starts with a run floor — the transcript's length at that point, restored from the record after a restart — and only lines past it count (src-tauri/src/mnemo2/team/agent_watch.rs:415-510, 845-900).
- A remote worker's transcript lives on its host, so its floor is read from there (src-tauri/src/mnemo2/team/agent_watch.rs:467-470).
- The transcript is converted to Mission Control messages with tool calls and results, a result cap and images by reference (src-tauri/src/mnemo2/team/agent_log.rs:5-20).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · the transcript watcher and run floor in `src-tauri/src/mnemo2/team/agent_watch.rs`, the thread conversion in `src-tauri/src/mnemo2/team/agent_log.rs`, `AgentRunTime.svelte` and `WorkerAgentLine.svelte`; SPEC aeb6f445, plan a2b8ee89

#### Scenario: A first run
- **WHEN** a registered agent writes its first record
- **THEN** the run starts at that record and the earlier file, if any, is not part of it

#### Scenario: A resumed agent
- **WHEN** the lead resumes a finished agent with SendMessage and it writes again
- **THEN** the run floor is the transcript length at the resume
- **AND** the earlier hand-back is not read as this run's

#### Scenario: A restart
- **WHEN** Mnemo restarts while an agent worker runs
- **THEN** the watcher resumes from the record's run floor instead of the file's start

#### Scenario: The thread in Mission Control
- **WHEN** the worker's thread is opened
- **THEN** it shows the transcript's text, tool calls with their input and tool results, with large results capped and images by reference

### Requirement: An agent that ran outside its pool is folded back onto its branch
When an agent's transcript `cwd` names a folder other than its worker's pool, Mnemo SHALL name that folder when the agent is registered and, when the agent finishes, SHALL fold its commits onto the worker's branch only as a clean fast-forward. Anything else SHALL be reported to the lead and MUST NOT be forced. A folded folder and its branch SHALL be removed. A first `cwd` in the lead's own checkout SHALL NOT be treated as a stray folder.

**Why:** When Claude Code cannot use the folder the WorktreeCreate hook answers, the relaunched agent lands in Claude Code's own `.claude/worktrees/agent-<id>` on a `worktree-agent-<id>` branch, and its work would be invisible to the worker, its checks and its merge. Folding it is safe only as a fast-forward: a divergent branch means someone else moved the worker's branch, and forcing that would silently discard one side. Naming the folder at registration is what tells the lead where the agent actually is before it finishes.

**Decisions:**
- The folder comes from the transcript's first record with a `cwd`, and any other first `cwd` than a stray worktree (the lead's own checkout) gets no registration note (src-tauri/src/mnemo2/team/fallback_worktree.rs:5-20, 32-47).
- The fold is a clean fast-forward only; anything else is reported to the lead and never forced (src-tauri/src/mnemo2/team/fallback_worktree.rs:11-14).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `transcript_cwd` and the fold in `src-tauri/src/mnemo2/team/fallback_worktree.rs`; BUG 471525a2, BUG 428191c9

#### Scenario: A stray worktree
- **WHEN** the agent's transcript `cwd` is Claude Code's own worktree for the agent
- **THEN** registration names that folder to the lead
- **AND** at the finish its commits are folded onto the worker's branch as a fast-forward

#### Scenario: A divergent branch
- **WHEN** the stray branch and the worker's branch have diverged
- **THEN** nothing is forced and the lead is told

#### Scenario: The lead's own checkout
- **WHEN** the transcript's first `cwd` is the lead's checkout
- **THEN** it is not treated as a stray folder and no registration note is sent

### Requirement: A worker is placed on a host after the tier settles
Placement SHALL run after the tier and model are settled and before anything is provisioned, and SHALL answer only which host a worker runs on. A pinned host SHALL be used only when it is paired, connected, able to run the project's checks, on git 2.30 or newer and with a free slot, and a pinned host that fails SHALL fail the dispatch rather than fall back to this computer. Without a pin, the qualified idle host with the most free slots SHALL win, ties by name, and this computer SHALL be the fallback. A Claude Code agent worker SHALL take only a host whose record links an SSH connection, and SHALL stay local when no qualified host does. Placement MUST NOT change a worker's runtime, and a Claude-agent tier whose host cannot take it SHALL NOT be silently run as a different kind of worker.

**Why:** The host is chosen once and everything later — the checkout, the checks, the merge and the cost — follows from it, so the decision has to happen before provisioning and must not quietly change the kind of worker. A pinned host that failed would otherwise run somewhere the lead did not ask for, which is worse than a failed dispatch. The qualification gates are the failures that actually bite on a second machine: a Linux host for Windows-only checks, an old git, a full host, or a host that has not passed the project's checks. A Claude Code agent worker additionally needs an SSH connection because the lead starts its session there.

**Decisions:**
- Placement runs after the tier and model are settled and before provisioning; it decides the host only (src-tauri/src/mnemo2/team/placement.rs:5-11).
- A pinned host that is not usable fails the dispatch; without a pin the most-free qualified idle host wins, ties by name, with this computer as fallback (src-tauri/src/mnemo2/team/placement.rs:78-107, 163-186).
- A node qualifies only when it passed the project's checks for its checks hash, can run the project's checks and has git 2.30 or newer; an agent worker needs a node whose record links SSH (src-tauri/src/mnemo2/team/placement.rs:118-143, 206-215).
- The placement answer and the agent-dispatch queue belong to `dispatch-routing`.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `place_worker` and `pinned_node_usable` in `src-tauri/src/mnemo2/team/placement.rs`; plan 9a2f4b67, SPEC 56754eb3

#### Scenario: A pinned host is down
- **WHEN** the lead pins a host that is not connected
- **THEN** the dispatch fails naming the host and no worker runs locally

#### Scenario: No pin
- **WHEN** no host is pinned and a qualified idle host exists
- **THEN** the host with the most free slots wins, ties by name

#### Scenario: Nothing qualifies
- **WHEN** no host is qualified
- **THEN** the worker runs on this computer

#### Scenario: An agent worker without an SSH link
- **WHEN** an agent-tier worker is unpinned and the only candidate hosts link no SSH connection
- **THEN** the worker is placed locally

### Requirement: Launched agents register themselves
While a lead is attached, Mnemo SHALL find a launched Claude Code agent for every agent worker or audit waiting for its launch and register it without team_agent_started, notifying the lead; a worker still unfound three minutes after dispatch SHALL get one notice asking for team_agent_started, and registering an already registered agent again MUST be a no-op.

**Why:** The lead called team_agent_started (and team_agent_done) for every claude_agent dispatch and audit, about 300 calls in FactoryGame, although Mnemo can already find a launched agent's transcript and follow it to its end. Rejected: removing team_agent_started (needed when the search fails).

**History:**
- 2026-12-06 · added · plan 55ffe93e "Lead round trips: follow waiter, queued merges, self-registering agents, auto bookkeeping, team_integrate at the moment of need, short replies" · Launched agents are found and registered automatically. · [change](../../changes/archive/2026-12-06-55ffe93e-lead-round-trips-follow-waiter-queued-mer/)

#### Scenario: Agent launched
- **WHEN** the lead launches the Agent from a claude_agent block
- **THEN** Mnemo registers it and sends a notice
- **AND** the lead makes no team_agent_started call

### Requirement: A continued audit agent finishes the new audit record
When the lead continues an earlier audit agent for a follow-up audit, Mnemo SHALL follow that agent's transcript from the point of continuation and SHALL finish the follow-up audit record with the new report, leaving the earlier audit record unchanged, and SHALL run the read-only checkout check on the follow-up audit's own checkout.

**Why:** Without binding the continued run to the new record, the watcher would revive or re-finish the closed earlier audit and the new one would wait forever; checking the old checkout would pass an audit that changed files in the new one.

**History:**
- 2026-12-07 · added · plan cda8cd3c "A second audit of a task continues the first audit's agent" · Continued audit agents bind to the follow-up record. · [change](../../changes/archive/2026-12-07-cda8cd3c-a-second-audit-of-a-task-continues-the-fi/)

#### Scenario: Continued run reports
- **WHEN** the continued agent writes its report after the continuation
- **THEN** the follow-up audit is finished with that report
- **AND** the earlier audit keeps its old report and stays closed

### Requirement: The plugin installs from the GitHub marketplace
The marketplace file at the root of Mnemo's repository SHALL let a user with an installed Mnemo2 install the `mnemo` plugin with its helper from GitHub. Its `mnemo` entry SHALL name the command `".mnemo/bin/mnemo2-mcp" plugin-dir`, which Claude Code runs from the home directory. `mnemo2-mcp plugin-dir` SHALL print exactly one line, the absolute path of the plugin folder the app wrote, and exit 0. When that folder or its helper is missing it SHALL print nothing on stdout, name the missing file and the remedy on stderr, and exit 1. It MUST NOT start Mnemo2 or change anything about the lead.

**Why:** The repository was already a marketplace, but the helper is not checked in, so an install from GitHub reported success and then could not connect. Asking the installed app for its own plugin folder keeps the plugin and the app on the same version without a release step. Rejected: a zip with the helpers for both systems (Claude Code on Windows starts the file without an extension and fails), checking the binaries in, and a Node launcher that Claude Code users may not be able to run.

**Decisions:**
- The plugin source is a `command` source in copy mode, because link mode is refused on Windows.
- A custom MNEMO_HOME is not supported on this route; Connect covers it.
- A source checkout has its own marketplace file under `mnemo2/`.
- Claude Code runs the command in the background after a session has loaded its plugins, so a newer plugin is fetched by one session and used from the one after it.
- Superseded during plan fa1fa029: "The marketplace file at the root of Mnemo's repository SHALL let a user with an installed Mnemo2 install the `mnemo` plugin with its helper from GitHub. Its `mn…" — rejected because The real install showed that the session which fetches a newer plugin still runs the old copy; the next one uses the new one.

**History:**
- 2026-12-30 · added · plan fa1fa029 "Install the Claude Code plugin straight from GitHub" · The GitHub marketplace installs a working plugin by asking the installed app for its plugin folder (revised during plan) · [change](../../changes/archive/2026-12-30-fa1fa029-install-the-claude-code-plugin-straight-f/)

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

## History

- 2026-12-06 · plan 55ffe93e "Lead round trips: follow waiter, queued merges, self-registering agents, auto bookkeeping, team_integrate at the moment of need, short replies" · added "Launched agents register themselves" — Launched agents are found and registered automatically. · [change](../../changes/archive/2026-12-06-55ffe93e-lead-round-trips-follow-waiter-queued-mer/)
- 2026-12-07 · plan cda8cd3c "A second audit of a task continues the first audit's agent" · added "A continued audit agent finishes the new audit record" — Continued audit agents bind to the follow-up record. · [change](../../changes/archive/2026-12-07-cda8cd3c-a-second-audit-of-a-task-continues-the-fi/)
- 2026-12-30 · plan fa1fa029 "Install the Claude Code plugin straight from GitHub" · added "The plugin installs from the GitHub marketplace" — The GitHub marketplace installs a working plugin by asking the installed app for its plugin folder (revised during plan); modified "The plugin and its helper are shipped, and Connect registers them" — Connect recognizes the GitHub marketplace and leaves it alone; the helper copy lands with one rename (revised during plan); modified "The helper finds the instance that owns the project" — only commands that need the project's instance look one up or start one; plugin-dir does neither · [change](../../changes/archive/2026-12-30-fa1fa029-install-the-claude-code-plugin-straight-f/)

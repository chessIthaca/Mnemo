# Instance host

## Purpose
What lets several Mnemo2 instances share one computer without getting in each other's way: the per-instance WebView2 profile, the same-project marker that makes a second window ask first, the one shared embedding-models host and its in-process fallback, the shared build cache that outlives the command that used it, the diagnosis for a checkout the OS will not delete, the hang watchdog, the Settings > Machine limit and the overview of every running instance. `check-runs` owns the heavy-command slot gate itself, `memory-store` owns what the shared host embeds, and `merge-gate` owns the stuck-checkout cleanup; this capability owns the machine-wide coexistence.

## Requirements

### Requirement: A second instance gets its own WebView2 profile and a working window
The app SHALL arbitrate the WebView2 user data folder at startup: the first instance SHALL keep the persistent default profile, and every additional instance SHALL get a private per-process profile folder so its window initializes instead of coming up blank. The arbitration MUST run before the first webview is built, because WebView2 reads the folder when its environment is created, and any failure SHALL degrade to the first-instance default rather than stop the app from starting.

**Why:** Every webview was built with no explicit data directory, so WebView2 resolved the same default user data folder for every process. One user data folder supports one live browser process, so a second instance's session never initialized and the window came up as a blank white frame. The named mutex makes exactly one instance the first, and the per-process folder gives every other one its own browser process. This is Windows-only by construction — the collision is WebView2's — so on other platforms the module is a no-op and every builder passes through unchanged.

**Decisions:**
- The first instance keeps `%LOCALAPPDATA%\<identifier>` and every additional one gets `<app-local-data>\WebView2\mnemo-<pid>`, chosen by a named mutex derived from the default folder (src-tauri/src/webview_udf.rs:5-26).
- The choice is best-effort: a failure means "first instance, default profile", never a failed start (src-tauri/src/webview_udf.rs:35-80).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `install_default_data_dir` and `apply` in `src-tauri/src/webview_udf.rs`, the blank-window evidence in `.coding/analysis/second-instance-before.png`

#### Scenario: A second instance opens
- **WHEN** a second Mnemo2 process starts while the first is running
- **THEN** it gets a private per-process WebView2 profile folder
- **AND** its window initializes instead of coming up blank

#### Scenario: The arbitration fails
- **WHEN** the named mutex or the folder lookup fails
- **THEN** the instance keeps the default profile and still starts

#### Scenario: A non-Windows build
- **WHEN** the app runs on a platform without WebView2
- **THEN** the module is a no-op and every webview builder passes through unchanged

### Requirement: A second instance opening the same project asks before opening it
When a second instance opens a project while the instance recorded as last on that project is still alive, the frontend SHALL ask the user before opening it. A marker whose recorded process is no longer alive SHALL be treated as stale and SHALL NOT ask. The marker SHALL live in the project's `.coding/` as local state and MUST NOT be committed.

**Why:** The per-instance WebView2 profile removed the blank-window reason to refuse a second window, so two windows on one project became possible — and then the same project's plans, worker ledger and working tree can be driven from two places at once. The shared project deserves an explicit warning instead of a silent second driver. The liveness check is what keeps a crashed instance from blocking the project forever.

**Decisions:**
- The marker is `<project>/.coding/instance.json` holding the pid and start time of the last instance to launch on that project (src-tauri/src/instance_marker.rs:5-10).
- The marker is per-instance local state under `.coding/mnemo2/`'s sibling rules and never committed (agent.md Branch policy).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · the same-project marker in `src-tauri/src/instance_marker.rs`

#### Scenario: A live instance already has the project
- **WHEN** a second instance opens a project whose recorded instance is still alive
- **THEN** the user is asked before the project opens

#### Scenario: A crashed instance left a marker
- **WHEN** the recorded process is no longer alive
- **THEN** the marker is treated as stale and no question is asked

### Requirement: One shared models host serves every instance and falls back in-process
The app SHALL lease one machine-wide models host, through a descriptor and a per-process lease file, instead of loading the embedding models in every instance. Startup SHALL attach to a running host with a short probe and MUST NOT spawn or wait for one; a background attach MAY spawn the detached host, and a spawn that does not answer `/health` within its budget SHALL leave no lease, with the host ending itself by its idle clock. A failed request SHALL fall back to the in-process embedder and retry the host after a cooldown, and a host with no live lease for its idle window SHALL end.

**Why:** The embedding models are heavy, and several windows on one machine re-loading them duplicates memory and load time for no benefit. A lease file answers the only question the instances need — is a host up and which port and token does it use — without a second service registry. Falling back in-process is what keeps a missing or hung host an optimization problem rather than an outage, and the cooldown stops every request from paying the probe again while the host is down.

**Decisions:**
- The host is one detached console binary serving `POST /v1/embed` and `GET /health` on `127.0.0.1` behind a bearer token, leased through `~/.mnemo/run/models/` (src/host/models_host.rs:5-18, 54-72).
- Startup attaches only (1 s probe, never a spawn); a spawn gets 10 s to answer `/health`, and a host with no live lease for 60 s ends (src/host/models_host.rs:51-76).
- A failed remote call falls back to the in-process `BundledEmbedder` and retries the host after a 60 s cooldown (src/host/models_host.rs:20-24, 68-72).
- The lease mechanics — a `service.json` descriptor, one `lease-<pid>.json` per holder, a `spawn.lock` and a detached child — are generic and owned by `src/host/shared_service.rs`, so a second shared service reuses them.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · the shared models host in `src/host/models_host.rs` and the lease mechanism in `src/host/shared_service.rs`

#### Scenario: A second instance starts with the host up
- **WHEN** an instance starts while a models host is running
- **THEN** it attaches within its startup probe and embeds over loopback

#### Scenario: No host and no spawn allowed
- **WHEN** startup finds no host and the attach is attach-only
- **THEN** it does not spawn one and embeds in-process

#### Scenario: A spawned host never answers
- **WHEN** a spawned host does not answer `/health` within the wait
- **THEN** no lease is taken and the host ends itself by its idle clock

#### Scenario: The host dies mid-session
- **WHEN** an embed request to the host fails
- **THEN** the call falls back in-process and the host is retried after the cooldown

### Requirement: The shared build cache outlives the command that used it
When `sccache` is on `PATH`, the shell SHALL start its server detached from Mnemo's own process and SHALL hand commands the wrapper only once a server is confirmed up. A user's own `RUSTC_WRAPPER` MUST NOT be overridden, a missing binary SHALL cost only a cached `PATH` scan, and the confirmation SHALL be cached so a running server costs at most one idempotent probe a minute. There SHALL be no setting and no toggle.

**Why:** Left alone, `sccache` starts its server from the first `rustc` a wrapper runs, which makes that server a child of the cargo command — inside the shell or proof tree kill — so it dies when that one command ends while other workers and windows are still compiling through the same port. Starting the server from Mnemo's own process and confirming it before handing out the wrapper is what makes the cache shared across commands instead of per command. A missing or wedged server must never fail a build, so the whole path is an optimization with a direct-compile fallback.

**Decisions:**
- No setting and no toggle: when the binary is on `PATH` it is used, and the user's own `RUSTC_WRAPPER` is never overridden (src/host/sccache.rs:5-11, 38-42).
- The server is started detached and the wrapper is handed out only once it is confirmed; the confirmation is cached for 60 s and a probe is capped at 5 s (src/host/sccache.rs:13-24, 44-57).
- sccache's own idle timeout ends the server, so Mnemo keeps no watchdog for it (src/host/sccache.rs:21-24).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · the discovery, detached start and confirmation in `src/host/sccache.rs`

#### Scenario: A second worker builds the same graph
- **WHEN** another worker compiles while a confirmed shared server is running
- **THEN** the wrapper points at that server instead of starting a per-command one

#### Scenario: The user set their own wrapper
- **WHEN** the user's environment already sets `RUSTC_WRAPPER`
- **THEN** Mnemo does not override it

#### Scenario: No sccache binary
- **WHEN** `sccache` is not on `PATH`
- **THEN** commands compile directly and nothing fails

### Requirement: A checkout that refuses to delete names the process holding it
When a worker checkout cannot be deleted because a file is in use, Mnemo SHALL try to name the processes holding files in that folder and SHALL report them with the failure. The naming MUST be best-effort and diagnostic only: a failure to name a holder SHALL NOT change the deletion outcome, and the module MUST NOT kill or close a holder.

**Why:** On Windows a refused delete reports `os error 32` and never says which process holds the file, so every stuck checkout was diagnosed by guesswork — usually by closing windows until the delete succeeded. Naming the holder turns a mystery into a list of applications to close. It stays diagnostic because guessing wrong about another process's file handle is far worse than a failed delete.

**Decisions:**
- The names come from the Windows Restart Manager, best-effort, and only on Windows where the OS error cannot name a holder (src-tauri/src/mnemo2/lock_holders.rs:5-12).
- The module never deletes, closes or kills anything; `merge-gate`'s cleanup decides what happens to the checkout.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `lock_holders` in `src-tauri/src/mnemo2/lock_holders.rs`

#### Scenario: A checkout deletion is refused
- **WHEN** deleting a checkout fails with a file-in-use error
- **THEN** the failure names the applications holding files in that folder

#### Scenario: The holder cannot be named
- **WHEN** the Restart Manager returns nothing or is unavailable
- **THEN** the deletion outcome is unchanged and the failure is reported as before

### Requirement: A stalled main thread leaves evidence
The app SHALL run a hang watchdog that detects a stalled main thread and writes an evidence report before the process is killed, and the report SHALL name the stack the main thread was in. The watchdog MUST NOT restart or otherwise alter the app, and it SHALL be cheap enough to run for the whole life of the process.

**Why:** The recurring "crashes" were UI hangs: the process stayed alive but the main thread never came back, so the window froze and Windows logged a hang event with nothing usable in it. A hang report written from inside the process is the only evidence that survives — the alternative is re-running the user's session hoping the freeze repeats. Naming the stack turns the next report into an actionable bug instead of a timestamp.

**Decisions:**
- The watchdog detects a stalled main thread and writes an evidence report rather than terminating or restarting the app (src-tauri/src/watchdog.rs:5-15).
- The report names the stack the main thread was in (src-tauri/src/watchdog.rs:5-15).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · the hang watchdog in `src-tauri/src/watchdog.rs`, the `AppHangB1` evidence it was built from

#### Scenario: The main thread stalls
- **WHEN** the main thread stops answering past the watchdog's threshold
- **THEN** an evidence report naming the stack is written

#### Scenario: A healthy process
- **WHEN** the app runs normally
- **THEN** the watchdog writes nothing

### Requirement: Settings > Machine shows the machine-wide limit
The Settings > Machine page SHALL save the machine-wide limit on concurrent heavy commands as the `machine` section, and every running instance SHALL read that limit before its next heavy command so a save applies without a restart. The page SHALL also show read-only machine status — free space on the volumes that fill up, the shared build cache's discovery state and the shared models host's line — and a status read that fails SHALL be shown as an error rather than as a default value.

**Why:** A limit that only binds the window that edited it is worse than no limit: two windows each under the limit still saturate the machine. Reading the section before each heavy command is what makes one number mean one machine. The status half of the page exists so the user can see why a build is slow or a disk is full without leaving the settings page, and a failed read must say so instead of showing `0` as if it were measured.

**Decisions:**
- The limit saves as `[general.machine]` and every running instance reads it before its next heavy command, so no restart is needed (mnemo2/src/components/MachinePage.svelte:15-23).
- The page shows the disk free space and the sccache and models-host status read-only (mnemo2/src/components/MachinePage.svelte:28-40).
- The slot gate that enforces the limit belongs to `check-runs`; this requirement covers the setting and its machine-wide reach.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · the Machine page in `mnemo2/src/components/MachinePage.svelte` and the `[general.machine]` section

#### Scenario: The limit is lowered
- **WHEN** the user lowers the heavy-command limit and saves
- **THEN** every running instance applies it before its next heavy command

#### Scenario: A status read fails
- **WHEN** the disk, build-cache or models-host status cannot be read
- **THEN** the page shows the error instead of a default value

### Requirement: Every running instance is listed and can be asked to leave
Each instance SHALL record its run file with its port, bearer token and open project, and SHALL answer an authenticated summary request with its own counters. The instances overview SHALL join those answers into one row per running instance — its project and its counters — refresh them on an interval, and SHALL NOT list an instance that no longer answers. A helper `quit` command SHALL ask each running instance through its run file to leave and wait until it has, and MUST NOT kill a process that does not answer.

**Why:** Several windows on one machine are normal, and once they are, "which of these has the project open, and what is it spending" has to be answerable from one place instead of by walking through windows. Reading each instance's own authenticated summary keeps one instance's numbers from being guessed at by another, and a dead run file simply drops out of the list. The `quit` command exists because a running executable locks the file a rebuild writes; asking through the run file is what lets each instance save and exit instead of being killed.

**Decisions:**
- Each instance writes a run file (port, bearer token, open project) and serves an authenticated `POST /instance/summary` with its own counters; the overview joins the answers (src-tauri/src/mnemo2/instances.rs:7-12).
- The overview refreshes on a fixed interval and shows every window's project and counters (mnemo2/src/components/InstancesPanel.svelte, mnemo2/src/lib/instances.ts).
- `mnemo2-mcp quit` asks through each instance's run file, accepts `--force` and `--timeout`, and only asks — it does not kill (src-tauri/mnemo2-app/src/mnemo2_mcp/quit.rs:5-12).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · the instances overview in `src-tauri/src/mnemo2/instances.rs`, `InstancesPanel.svelte` and `mnemo2/src/lib/instances.ts`, and `mnemo2_mcp/quit.rs`

#### Scenario: Two windows on one machine
- **WHEN** two instances are running
- **THEN** the overview lists both with their open projects and their counters

#### Scenario: An instance exits
- **WHEN** an instance stops answering
- **THEN** it drops out of the list on the next refresh

#### Scenario: A rebuild needs the executable
- **WHEN** `mnemo2-mcp quit` asks the running instances to leave
- **THEN** they exit through their run files and the command waits until they have

#### Scenario: An instance never answers
- **WHEN** an instance ignores the quit request past the timeout
- **THEN** the command reports it and no process is killed

### Requirement: A stuck shared build cache server is restarted only through sccache
The system SHALL stop the shared sccache server only while healing a broken incremental build cache, only when sccache is that command's rustc wrapper and one of the server's rustc children has run for more than 30 minutes, and only through `sccache --stop-server`; it SHALL then start a new server detached from every command tree, and it SHALL never kill a process by name.

**Why:** One sccache server serves every project, worktree and parallel check run on the machine, so stopping a healthy one fails other builds in flight. A server whose rustc children hung for hours holding file handles is what leaves the incremental cache broken, and the clean cannot succeed while it holds the files. Starting the new server detached keeps the rule that the shared cache outlives the command that used it.

**Decisions:**
- The stuck server is stopped before the clean, because it holds the broken files.

**History:**
- 2026-12-10 · added · plan ebcbdbef "Check runs heal a broken Rust incremental cache and retry once" · a stuck sccache server is restarted while healing a broken cache · [change](../../changes/archive/2026-12-10-ebcbdbef-check-runs-heal-a-broken-rust-incremental/)

#### Scenario: A stuck server is restarted
- **WHEN** a heal runs while the sccache server has had a rustc child for more than 30 minutes
- **THEN** sccache --stop-server runs before the clean and a new detached server is started

#### Scenario: A healthy server is left alone
- **WHEN** a heal runs while the server's rustc children are younger than 30 minutes
- **THEN** the server is not stopped

## History

- 2026-12-10 · plan ebcbdbef "Check runs heal a broken Rust incremental cache and retry once" · added "A stuck shared build cache server is restarted only through sccache" — a stuck sccache server is restarted while healing a broken cache · [change](../../changes/archive/2026-12-10-ebcbdbef-check-runs-heal-a-broken-rust-incremental/)

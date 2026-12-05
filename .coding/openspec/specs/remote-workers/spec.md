# Remote workers

## Purpose
How a worker runs on another computer without that computer holding Mnemo's secrets: the hub that listens only once a node is paired, the authenticated node link and its frame protocol, pairing with a one-time code, the keyless model calls and the mirrored catalog, the routed shared memory, the bundle transfer that carries a worker's code both ways and the reservation that keeps its branch alive until its check run ends, the Worker hosts page, and the `mnemo2-node` command. `dispatch-routing` owns which host is chosen and how a host's state is reported, `agent-workers` owns the Claude Code session on a host, `merge-gate` owns the merge once a remote branch is fetched, and `memory-store` owns the memory a node mirrors; this capability owns the link and what travels over it.

## Requirements

### Requirement: The hub listens only after a node is paired, and its state lives behind one lock
The app SHALL bind no remote listener and write no hub state until a first node has been paired. Once one is, the hub SHALL serve the open project's model clients, memory store and sanitized model catalog from one listener per app instance, prefer the default port and fall back to an ephemeral port when it is taken, persist the port it actually bound, and hold `<config_dir>/hub` behind an exclusive `hub.lock`. A second window SHALL report which process already serves the paired nodes instead of binding a second listener.

**Why:** A test run or a fresh install must not open a listening port, so remoting has to be off by construction rather than by configuration. The lock and the persisted port are what make "one hub per profile" true when several windows run: without them a second window binds another listener, the nodes split between them, and a worker's calls reach a hub that does not know its project.

**Decisions:**
- Remoting stays off until the operator pairs a first node: no port is bound and no lock file is written (src-tauri/src/mnemo2/remote_hub.rs:12-14).
- The hub prefers port 47310, falls back to an ephemeral one, and persists the bound port in `hub.json`; `<config_dir>/hub` is held behind an exclusive `hub.lock` and a second window reports the serving process (src-tauri/src/mnemo2/remote_hub.rs:16-19, 38-45).
- The hub serves the open project only, and never its API keys (src-tauri/src/mnemo2/remote_hub.rs:5-11).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `AppHub::ensure_started` and the hub files in `src-tauri/src/mnemo2/remote_hub.rs`; SPEC fa1c09f1

#### Scenario: A machine that never paired
- **WHEN** the app starts and no node has ever been paired
- **THEN** no remote listener is bound and no hub lock file is written

#### Scenario: A second window
- **WHEN** a second window starts on a profile whose hub is already running
- **THEN** it reports the serving process and binds no second listener

#### Scenario: The default port is taken
- **WHEN** another program holds the default port
- **THEN** the hub binds an ephemeral port and persists the one it bound

### Requirement: A node dials one authenticated, MACed link and a call's wait follows its kind
A node SHALL dial the hub and the hub SHALL never dial the node, so a node needs no inbound port. The handshake SHALL prove both sides with HMAC-SHA256 derivations of the node's 32-byte token, derive a session key from it, and every later frame SHALL carry a per-direction sequence number, strictly increasing from one, and a MAC over the direction, the sequence and the JSON. A link that receives nothing for the dead-link interval SHALL be closed and its in-flight calls failed. A call's timeout SHALL follow its kind: 30 seconds for a control call and 180 seconds for a git-running call.

**Why:** A worker host is usually behind a home or office network, so the side that is reachable must be the hub and the side that connects must be the node. MACing the direction as well as the content is what stops a captured frame from being replayed back as the other side's, and the per-direction sequence is what makes a replayed or reordered frame fail instead of applying twice. The two timeouts exist because a `git fetch` on a cold host legitimately takes minutes while a status call that takes minutes is a hang.

**Decisions:**
- The node always dials; the hub listens. Frame MAC is `HMAC(session_key, dir || seq_be8 || json)` with a per-direction sequence starting at 1 and strictly +1 (src/remote/auth.rs:5-23, src/remote/wire.rs:5-28).
- Handshake frames travel as plain JSON before the first MACed frame; nothing in them is secret except the proofs and the pairing token (src/remote/wire.rs:5-13).
- A link with no inbound frame for 45 seconds is closed and its in-flight calls fail (src/remote/mod.rs:62, src/remote/link.rs:1214-1216).
- Control calls keep the 30-second timeout; git-running calls use the 180-second one (src/remote/hub.rs:79-82, `node_call_timeout` in src-tauri/src/mnemo2/team/remote.rs:86-93).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · the handshake and frame MAC in `src/remote/{auth,wire,link}.rs`, the dead-link interval in `src/remote/mod.rs` and `node_call_timeout` in `src-tauri/src/mnemo2/team/remote.rs`; plan a040713f

#### Scenario: A node connects
- **WHEN** a paired node dials the hub
- **THEN** both sides prove the token, a session key is derived, and every later frame carries a MAC and a sequence number

#### Scenario: A replayed frame
- **WHEN** a node→hub frame is replayed as if it were the hub's own
- **THEN** the direction differs, the MAC does not verify, and the frame is refused

#### Scenario: The peer goes silent
- **WHEN** nothing arrives on the link for the dead-link interval
- **THEN** the link closes and every in-flight call fails

#### Scenario: A git call on a cold host
- **WHEN** a git-running call takes longer than 30 seconds
- **THEN** it is still waited for, up to the 180-second limit

### Requirement: Pairing exchanges a one-time code for a node token
Pairing SHALL happen once per node: the hub SHALL issue a single-use code, displayed as two groups of four characters, which expires after ten minutes and burns after repeated failed redemptions; the node SHALL redeem it over the handshake and store the long-lived token in its own identity file under its config directory. The hub SHALL keep the resulting node in its registry, and a revocation SHALL reach the node on its next poll. A wrong, expired or already-used code SHALL be refused with a reason and MUST NOT create a registry entry.

**Why:** The operator has to move one secret from the hub's screen to the node's keyboard, and a code is the only channel that does not assume a shared file system or an existing trust. Making it single-use, short-lived and burn-on-guess is what keeps a code read off a screen from being reusable by someone else; storing the exchanged token on the node is what lets every later start reconnect without the operator.

**Decisions:**
- A code is single use, expires after `PAIRING_TTL` (ten minutes) and burns after the allowed failed attempts (src/remote/pairing.rs:5-20, 58-64; src/remote/mod.rs:69).
- The node's identity — its token and name — lives in its own config directory, written by `mnemo2-node pair` (src/remote/pairing.rs:5-20, src-tauri/mnemo2-app/src/node/mod.rs:5-20).
- The hub answers revocation on the node's next poll (src/remote/hub.rs:85-92).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `PairingRegistry`, `PairingCode` and the handshake in `src/remote/pairing.rs`, the node identity file in `src-tauri/mnemo2-app/src/node/mod.rs`; SPEC fa1c09f1

#### Scenario: The operator pairs a host
- **WHEN** the user copies a displayed code from the hub to the node and runs `pair`
- **THEN** the node redeems it, stores its token, and the hub lists the node

#### Scenario: A code is reused
- **WHEN** a code that already paired a node is redeemed again
- **THEN** it is refused and no new node is registered

#### Scenario: An expired code
- **WHEN** a code older than ten minutes is redeemed
- **THEN** it is refused with an expired-code reason

#### Scenario: A node is revoked
- **WHEN** the operator revokes a node on the hub
- **THEN** the node learns it on its next poll and stops serving

### Requirement: A node holds no keys, so model calls go through the hub
A node SHALL hold no model API keys and SHALL make every model call through its hub. The hub SHALL give the node a sanitized catalog — endpoint shapes and model routing without keys, with a placeholder base URL — and SHALL proxy each call, keeping a call log so an interrupted call can be resumed by its id. A call that outlives its own lifetime SHALL be ended, and a node whose catalog has not mirrored the hub's current one SHALL not be spawned on.

**Why:** The whole point of a worker node is that it can be a second machine the user does not fully trust with their provider keys — a laptop, a shared desktop, a rented box. Routing the calls through the hub keeps one place that spends money and one place that can revoke. The sanitized catalog is what lets the node route a model without holding the key, and the call log is what makes a long call survive a reconnect instead of being paid for twice.

**Decisions:**
- The catalog is the hub's sanitized configuration: no API keys, endpoint shapes only, with the hub placeholder base URL (src/remote/catalog.rs:5-15).
- Every model call is proxied through the hub, with a call log and resumption by call id (src/remote/llm.rs:5-20; `CALL_TTL` 600 s at src/remote/llm.rs:60).
- A node mirrors the catalog first; a freshly pushed catalog must mirror before the hub will spawn on the node (src/remote/node.rs:67-74, `CATALOG_APPLY_WAIT` in src-tauri/src/mnemo2/team/remote.rs:52-54).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · the catalog mirror in `src/remote/{catalog,node}.rs` and the proxied calls in `src/remote/llm.rs`; plan a040713f

#### Scenario: A model call from a node
- **WHEN** a worker on a node calls a model
- **THEN** the node sends the request to the hub and the hub makes the provider call

#### Scenario: An interrupted call
- **WHEN** the link drops during a model call
- **THEN** the call resumes by its id instead of being made twice

#### Scenario: A stale catalog
- **WHEN** the hub has pushed a new catalog and the node has not mirrored it yet
- **THEN** the hub does not spawn on that node until it has

### Requirement: A node keeps session state locally and routes shared memory to the hub
A node SHALL keep its own session state and SHALL reach shared memory through the hub rather than holding a copy of it. The hub SHALL route memory calls to the project's store and SHALL give the node a memory version it can mirror, so an appended change reaches the node without a full re-read. A memory call that cannot reach the store SHALL fail the call rather than answer from a stale local copy.

**Why:** Two writable copies of one project's memory diverge immediately, and a node that answered from a stale copy would quietly lose everything the hub's lead remembered — the exact failure a shared memory exists to prevent. Version mirroring lets the node cache what it reads for the duration of a call without ever becoming a second source of truth.

**Decisions:**
- Shared memory is routed through the hub; the node keeps a session-local view and mirrors the hub's memory version (src/remote/memory.rs:5-15, 93-100).
- A memory call with no path to the store fails instead of answering from a local copy (src/remote/memory.rs:5-15).
- The memory itself, and what a recall returns, belong to `memory-store` and `memory-search`.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · the routed memory and version mirror in `src/remote/memory.rs`

#### Scenario: The lead records a decision
- **WHEN** the hub's lead appends a memory record while a worker runs on a node
- **THEN** the node sees the new version and its next recall includes the record

#### Scenario: The hub is unreachable
- **WHEN** a node's memory call cannot reach the hub
- **THEN** the call fails instead of answering from a local copy

### Requirement: A worker's code travels as bundles, and its branch survives until its check run ends
The hub SHALL name a remote project by a 12-hex project key and a checkout by one path component under the node's checkouts folder, never by a node path. A checkout SHALL be created on the node from a bundle, the worker's commits SHALL come home as a bundle fetched into a hub ref, and the hub's shadow checkout SHALL move onto that ref. The node's checkout SHALL be reserved for as long as its worker lives and its check run runs, so the reconciler does not release it under a live worker; the branch SHALL survive until that check run completes. A remote Claude-agent session SHALL be followed from the node's own transcript folder, found by the worker prompt rather than a launch token.

**Why:** The hub cannot assume the node has the same filesystem, the same paths or the same git version, so a project and a checkout have to be named by things both ends can compute. Bundles are the only transfer that works without a shared remote. The reservation exists because the reconciler once listed a live worker's fresh `wt/agent-*` checkout as an orphan and released it before its check run, leaving a live worker's branch gone; the check run is the last reader of that branch, so that is the earliest it may be released.

**Decisions:**
- The hub names a project by a 12-hex key and a checkout by one path component under `<home>/checkouts/`; bundles travel both ways, with warm pool checkouts on the node (src/remote/repo.rs:5-15, 67-80).
- A remote worker's branch is fetched into `refs/mnemo/remote/<id>` and the hub shadow (an ordinary hub pool checkout) moves onto it (src-tauri/src/mnemo2/team/remote.rs:1091-1100).
- The node-side checkout is reserved so the reconciler never releases one under a live worker, and the branch survives until the check run completes (src-tauri/src/mnemo2/team/remote.rs:698-720).
- A remote agent session is followed from the node's Claude projects folder, found by the prompt's first line, and the watch only reads that folder (src-tauri/src/mnemo2/team/claude_node.rs:5-23).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · the bundle repository in `src/remote/repo.rs`, `sync_shadow` and the checkout reservation in `src-tauri/src/mnemo2/team/remote.rs`, the session watch in `src-tauri/src/mnemo2/team/claude_node.rs` and `tests/remote_tests.rs`; BUG 3397e7c3

#### Scenario: A worker's commits come home
- **WHEN** a remote worker finishes and its branch is fetched
- **THEN** the bundle lands in `refs/mnemo/remote/<id>` and the hub shadow moves onto it

#### Scenario: The check run has not finished
- **WHEN** the reconciler considers a checkout whose worker and check run are still live
- **THEN** the checkout is not released and the branch still exists

#### Scenario: A hub names a node path
- **WHEN** the hub asks for a project or a checkout
- **THEN** it uses the project key and the checkout component, never a node path

#### Scenario: A remote agent session
- **WHEN** an agent-tier worker runs on a node
- **THEN** its session is followed from the node's Claude projects folder by the worker prompt

### Requirement: A host that is away is shown as away, and its workers are not lost
Settings > Worker hosts SHALL list each paired host with its name, OS, connection state, slots and busy slots, catalog readiness, check qualification, SSH link, Claude Code presence and last-seen time, reading the same data the lead's `team_hosts` tool reads, and SHALL refresh on an interval. A host that is not connected SHALL be shown as away with its last-seen time, and the workers already placed on it MUST NOT be treated as gone until their placement is re-read. The page SHALL show whether the hub is listening and at which address.

**Why:** A host that a worker runs on is part of the team's state, and "is my other machine there, and what is on it" has to be answerable before a dispatch. Showing a disconnected host as away with its last-seen time is honest about a link that may be a laptop lid rather than a failure, and not discarding its workers keeps a briefly sleeping host from looking like lost work.

**Decisions:**
- The page reads the paired hosts from the same commands the lead's `team_hosts` tool uses and refreshes every 10 seconds (mnemo2/src/lib/workerHosts.ts:1-11).
- A host row carries connection, slots, busy slots, catalog readiness, check qualification, SSH and Claude Code presence, and last-seen (mnemo2/src/lib/workerHosts.ts:13-37).
- The hub's listening state and address are shown with the list (mnemo2/src/lib/workerHosts.ts:29-36).
- Which host a worker is placed on, and how a host's state is reported to the lead, belong to `dispatch-routing`.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `WorkerHostsPage.svelte`, `mnemo2/src/lib/workerHosts.ts` and `mnemo2/src/lib/workerHost.ts`; plan 5e64ccd5

#### Scenario: A paired host is connected
- **WHEN** the page loads while a paired host is connected
- **THEN** its row shows its slots, busy slots, catalog, checks and SSH link

#### Scenario: A host goes away
- **WHEN** a host stops answering
- **THEN** its row shows it as away with its last-seen time
- **AND** the workers placed on it are not treated as gone

#### Scenario: No host is paired
- **WHEN** the profile has no paired hosts
- **THEN** the page shows the hub as not listening and offers a pairing code

### Requirement: The node is one command: pair, then run
The node SHALL be a single executable with two commands: `pair` takes the hub address and a code, an optional name and an optional config directory and writes the node's identity, and `run` takes a workspace and an optional config directory and serves workers there. Both SHALL be usable without the desktop app installed, and a node that was never paired SHALL refuse to run with a message pointing at `pair`.

**Why:** A worker node is a headless machine — often a spare desktop reached over SSH — so the whole node has to be installable and startable from a shell with no window. Two commands, and a refusal that names the missing step, is what makes setting one up a copy-paste rather than a document.

**Decisions:**
- `mnemo2-node pair --hub <host:port> --code <CODE> [--name <name>] [--config-dir <dir>]` and `mnemo2-node run --workspace <dir> [--config-dir <dir>]` are the whole surface (src-tauri/mnemo2-app/src/node/mod.rs:5-20).
- The node binary ships beside `mnemo2-mcp` and needs no app install (src-tauri/mnemo2-app/src/bin/mnemo2-node.rs).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `src-tauri/mnemo2-app/src/node/mod.rs` and `src-tauri/mnemo2-app/src/bin/mnemo2-node.rs`; plan a040713f

#### Scenario: A new host is set up
- **WHEN** the operator runs `pair` with the hub address and a fresh code
- **THEN** the node writes its identity and is listed on the hub

#### Scenario: An unpaired node runs
- **WHEN** `run` is started with no stored identity
- **THEN** it refuses with a message pointing at `pair`

#### Scenario: The node serves workers
- **WHEN** `run` is started with a workspace
- **THEN** it dials its hub and serves workers from that workspace

// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! The hub side of a remote worker node: one listener that pairs nodes and
//! attaches their links, and the session surface a node's sessions are driven
//! through (plan a040713f, phase 2 step 5).
//!
//! [`HubServer::start`] binds one address. The first plain-JSON handshake
//! message on a connection decides what it is: `pair` runs the one-time
//! pairing exchange, `hello` authenticates a node link. Once linked, the node
//! answers the hub's `session.*` and `engine.events` calls while the hub
//! answers the node's `llm.*` and `mem.*` calls, and pushes `catalog.changed`
//! and `mem.version` notes. [`NodeHandle`] maps one-to-one onto phase 1's
//! `WorkerSession`, so a remote session can stand in for a local one.
//!
//! A paired hub has full command execution on its node: the node runs the
//! `SpawnOptions` the hub sends and relays every model and memory call. Pair
//! only with a hub the operator controls.

use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::config::ModelRef;
use crate::headless::session::ModelSwitch;
use crate::headless::{
    SessionCommand, SessionEvent, SessionId, SessionSnapshot, SpawnOptions,
};
use crate::memory::MemoryStoreTrait;
use crate::provider::LlmClient;
use crate::remote::catalog::ModelCatalog;
use crate::remote::link::{
    accept_hello, accept_upgrade, HubAuth, Link, LinkHandler, StreamRx, StreamTx,
};
use crate::remote::llm::{LlmHandler, LlmService};
use crate::remote::memory::{spawn_version_watch, MemoryHandler, MemoryService};
use crate::remote::pairing::{answer_pairing, NodeRegistry, PairRequest, PairingRegistry};
use crate::remote::wire::Handshake;
use crate::remote::{RemoteError, CODE_LINK_DOWN, CODE_TIMEOUT};

/// `session.spawn`: start one session; answers `{"session": <id>}`.
pub const SESSION_SPAWN: &str = "session.spawn";
/// `session.send`: relay one [`SessionCommand`].
pub const SESSION_SEND: &str = "session.send";
/// `session.snapshot`: the live session's snapshot.
pub const SESSION_SNAPSHOT: &str = "session.snapshot";
/// `session.set_model`: pin the session's next request to a model.
pub const SESSION_SET_MODEL: &str = "session.set_model";
/// `session.close`: close the session.
pub const SESSION_CLOSE: &str = "session.close";
/// `session.close_and_wait`: close and wait for the agent family to release.
pub const SESSION_CLOSE_WAIT: &str = "session.close_and_wait";
/// `session.list`: the node's open sessions plus its event sequence.
pub const SESSION_LIST: &str = "session.list";
/// `engine.events`: the node-wide event stream, resumable by sequence.
pub const ENGINE_EVENTS: &str = "engine.events";
/// `node.status`: the node's identity, version, mirrored model-catalog
/// revision (`catalog_revision`, `null` before the first catalog), OS,
/// workspace, hub and open sessions.
pub const NODE_STATUS: &str = "node.status";

/// The hub's note carrying a fresh [`ModelCatalog`] to a node.
pub const CATALOG_CHANGED: &str = "catalog.changed";

/// The budget of an ordinary hub→node call. A disconnected node fails fast
/// with `link_down`; this bounds a connected-but-slow one.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// The budget of the spawn and close-and-wait calls (a spawn builds a session;
/// a close waits for its agent family).
pub const LONG_TIMEOUT: Duration = Duration::from_secs(180);
/// How often the hub checks its live links for a node whose registry file was
/// deleted (a revoked node's link is failed on the next tick).
pub const REVOKE_POLL: Duration = Duration::from_secs(1);
/// How often the hub drops ended model calls whose acknowledgement never
/// arrived. The log is also swept whenever a node's link attaches.
pub const CALL_SWEEP: Duration = Duration::from_secs(60);

/// The pause before an event follow loop retries a link that just failed, so
/// a dying link cannot make it spin. A live-map change wakes it sooner.
pub const RETRY_PAUSE: Duration = Duration::from_millis(150);

/// How the hub listens and where it keeps its paired-node registry and id.
#[derive(Debug, Clone)]
pub struct HubOptions {
    /// The address the single listener binds (loopback in tests).
    pub bind: SocketAddr,
    /// The directory of paired-node records and the hub id.
    pub state_dir: PathBuf,
}

/// What the hub's handlers need from the app: model clients, the shared
/// memory store, and the current model catalog.
#[async_trait]
pub trait HubServices: Send + Sync + 'static {
    /// The client for `model`, or `None` when the hub has no such
    /// endpoint/model configured (the node then gets `model_not_configured`).
    fn model_client(&self, model: &ModelRef) -> Option<Arc<dyn LlmClient>>;
    /// The hub's shared memory store, or `None` while it is unavailable.
    fn memory(&self) -> Option<Arc<dyn MemoryStoreTrait>>;
    /// The catalog the node mirrors for its model routing.
    ///
    /// The hub calls this under its catalog-send ordering lock (never under
    /// the live-link map lock), so a slow read delays only other catalog
    /// sends, not node calls.
    fn catalog(&self) -> ModelCatalog;
}

/// Bridges one [`HubServices`] value to the narrower service traits the
/// `llm.*` and `mem.*` handlers take.
struct ServicesAdapter(Arc<dyn HubServices>);

impl LlmService for ServicesAdapter {
    fn model_client(&self, model: &ModelRef) -> Option<Arc<dyn LlmClient>> {
        self.0.model_client(model)
    }
}

impl MemoryService for ServicesAdapter {
    fn memory(&self) -> Option<Arc<dyn MemoryStoreTrait>> {
        self.0.memory()
    }
}

/// A session spawned on a node: the engine's [`SpawnOptions`] plus the node
/// checkout it runs in.
///
/// `options.worktree` must be `None` — an absolute worktree path of the hub
/// means nothing on the node. `checkout` names one directory under the node's
/// `<home>/checkouts/`; `None` runs the session at the node's engine root.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteSpawn {
    /// The engine spawn options (the hub's worktree path must be `None`).
    pub options: SpawnOptions,
    /// One checkout directory component under the node's `checkouts/` dir.
    pub checkout: Option<String>,
}

/// One open session as the node reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteSessionInfo {
    /// The session's id.
    pub session: SessionId,
    /// The session's display name.
    pub name: String,
}

/// One item of a node's engine-wide event stream.
#[derive(Debug, Clone)]
pub enum EngineEventItem {
    /// One event at sequence number `seq`.
    Event {
        /// The node-wide sequence number.
        seq: u64,
        /// The event itself.
        event: SessionEvent,
    },
    /// Events `from..=to` were lost (a node-side ring overflow); the stream
    /// continues at `to + 1`.
    Gap {
        /// First lost sequence number.
        from: u64,
        /// Last lost sequence number.
        to: u64,
    },
}

/// What the hub's link-side handlers need to route a node's calls.
struct HubLinkHandler {
    node_id: String,
    llm: Arc<LlmHandler>,
    memory: Arc<MemoryHandler>,
}

#[async_trait]
impl LinkHandler for HubLinkHandler {
    async fn request(
        &self,
        method: &str,
        params: Value,
        out: StreamTx,
    ) -> Result<Value, RemoteError> {
        if method.starts_with("mem.") {
            return match self.memory.request(method, params).await {
                Some(answer) => answer,
                None => Err(RemoteError::unknown_method(method)),
            };
        }
        match self
            .llm
            .request(&self.node_id, method, params, out)
            .await
        {
            Some(answer) => answer,
            None => Err(RemoteError::unknown_method(method)),
        }
    }

    fn note(&self, method: &str, params: Value) {
        if self.llm.note(&self.node_id, method, params.clone()) {
            return;
        }
        eprintln!(
            "mnemo hub: node {} sent an unknown note {method}",
            self.node_id
        );
    }
}

/// One attached node link and its version watcher.
struct LiveNode {
    link: Link,
    version_watch: JoinHandle<()>,
    /// Distinguishes this attachment from a later one of the same node, so a
    /// stale connection's teardown never detaches its successor.
    generation: u64,
}

/// The state one [`HubServer`] (and every handle it minted) shares.
struct HubState {
    hub_id: String,
    epoch: String,
    services: Arc<dyn HubServices>,
    nodes: Arc<NodeRegistry>,
    pairing: PairingRegistry,
    llm: Arc<LlmHandler>,
    memory: Arc<MemoryHandler>,
    live: StdMutex<HashMap<String, LiveNode>>,
    /// Orders catalog sends: `push_catalog` and `attach` hold it across their
    /// catalog read and the sends (or the insert) it feeds, so a catalog read
    /// earlier is never sent after one read later. Always taken before `live`.
    catalog_send: StdMutex<()>,
    /// The per-connection tasks, so a shutdown aborts the ones parked on a
    /// link instead of leaving them to notice the socket went away.
    connections: StdMutex<Vec<JoinHandle<()>>>,
    /// The [`NodeHandle::events`] follow tasks, so a shutdown aborts the ones
    /// parked on a link instead of leaving them holding the hub state.
    followers: StdMutex<Vec<JoinHandle<()>>>,
    changed: watch::Sender<u64>,
    shutdown: watch::Sender<bool>,
    generation: AtomicU64,
}

/// The hub: one listener for pairing and node links.
pub struct HubServer {
    local_addr: SocketAddr,
    state: Arc<HubState>,
    tasks: StdMutex<Vec<JoinHandle<()>>>,
}

impl HubServer {
    /// Bind `options.bind` and start accepting pairing and link connections.
    ///
    /// Needs a Tokio runtime (it spawns the accept loop); without one this
    /// returns an `io::Error`.
    pub fn start(options: HubOptions, services: Arc<dyn HubServices>) -> io::Result<Self> {
        std::fs::create_dir_all(&options.state_dir)?;
        let listener = std::net::TcpListener::bind(options.bind)?;
        listener.set_nonblocking(true)?;
        let local_addr = listener.local_addr()?;
        let runtime = tokio::runtime::Handle::try_current()
            .map_err(|_| io::Error::other("HubServer::start needs a Tokio runtime"))?;
        let hub_id = hub_id_for(&options.state_dir)?;
        let (changed, _) = watch::channel(0u64);
        let (shutdown, _) = watch::channel(false);
        let adapter = Arc::new(ServicesAdapter(services.clone()));
        let state = Arc::new(HubState {
            hub_id,
            epoch: crate::remote::auth::hex_encode(&crate::remote::auth::random_32()[..8]),
            services,
            nodes: Arc::new(NodeRegistry::new(options.state_dir)),
            pairing: PairingRegistry::new(),
            llm: LlmHandler::new(adapter.clone()),
            memory: MemoryHandler::new(adapter),
            live: StdMutex::new(HashMap::new()),
            catalog_send: StdMutex::new(()),
            connections: StdMutex::new(Vec::new()),
            followers: StdMutex::new(Vec::new()),
            changed,
            shutdown,
            generation: AtomicU64::new(0),
        });
        let accept_state = state.clone();
        let accept_task = runtime.spawn(async move {
            match TcpListener::from_std(listener) {
                Ok(listener) => accept_loop(accept_state, listener).await,
                Err(error) => {
                    eprintln!("mnemo hub: could not adopt the listening socket: {error}");
                }
            }
        });
        let house_state = state.clone();
        let house_task = runtime.spawn(housekeeping(house_state));
        Ok(Self {
            local_addr,
            state,
            tasks: StdMutex::new(vec![accept_task, house_task]),
        })
    }

    /// The address the listener bound (useful when `bind` named port 0).
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// The one-time pairing codes.
    pub fn pairing(&self) -> &PairingRegistry {
        &self.state.pairing
    }

    /// A handle for one paired node. It exists before the node connects:
    /// calls fail fast with `link_down` until a link attaches.
    pub fn node(&self, node_id: &str) -> NodeHandle {
        NodeHandle {
            state: self.state.clone(),
            node_id: node_id.to_string(),
        }
    }

    /// Wait at most `timeout` for `node_id`'s link to attach.
    pub async fn wait_connected(&self, node_id: &str, timeout: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        let mut changed = self.state.changed.subscribe();
        loop {
            if self
                .state
                .live
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .contains_key(node_id)
            {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            let _ = tokio::time::timeout_at(deadline, changed.changed()).await;
        }
    }

    /// Push the current model catalog to every attached node. The hub also
    /// pushes it automatically whenever a link attaches.
    pub fn push_catalog(&self) {
        // Hold the catalog-send lock across the read and the sends, as
        // `attach` does: catalog reads and their sends then happen in one
        // order, so a slower push can never deliver an older catalog after a
        // newer push or attach did. The live map is only snapshotted, so a
        // slow catalog read never blocks node calls.
        let _ordered = self
            .state
            .catalog_send
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let payload = json!({ "catalog": self.state.services.catalog() });
        let links: Vec<Link> = self
            .state
            .live
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .values()
            .map(|node| node.link.clone())
            .collect();
        for link in links {
            link.notify(CATALOG_CHANGED, payload.clone());
        }
    }

    /// The paired-node registry, for listing and revoking hosts.
    pub fn nodes(&self) -> Arc<NodeRegistry> {
        self.state.nodes.clone()
    }

    /// Whether `node_id` has a live link right now.
    pub fn is_connected(&self, node_id: &str) -> bool {
        self.state
            .live
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .contains_key(node_id)
    }

    /// The ids of every node with a live link right now.
    pub fn connected(&self) -> Vec<String> {
        self.state
            .live
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .keys()
            .cloned()
            .collect()
    }

    /// A watch that ticks whenever a link attaches or detaches, so a placement
    /// decision can re-check the live set without polling.
    pub fn link_changes(&self) -> watch::Receiver<u64> {
        self.state.changed.subscribe()
    }

    /// Revoke a node: drop its record, cut its live link and stop its version
    /// watch. A node that is not connected is still revoked.
    pub fn revoke(&self, node_id: &str) -> Result<(), String> {
        self.state.nodes.revoke(node_id)?;
        let removed = self
            .state
            .live
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .remove(node_id);
        if let Some(node) = removed {
            node.version_watch.abort();
            node.link.close();
        }
        let next = {
            let current = *self.state.changed.borrow();
            current.wrapping_add(1)
        };
        self.state.changed.send_replace(next);
        Ok(())
    }

    /// The revision of the model catalog the hub is offering.
    pub fn catalog_revision(&self) -> String {
        self.state.services.catalog().revision
    }

    /// Stop the listener, fail every live link, and stop the housekeeping.
    pub async fn shutdown(self) {
        self.halt();
        tokio::task::yield_now().await;
    }

    /// The synchronous half of [`HubServer::shutdown`], shared with `Drop`.
    fn halt(&self) {
        self.state.shutdown.send_replace(true);
        for task in self
            .tasks
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .drain(..)
        {
            task.abort();
        }
        // Close the links explicitly: a connection task holds its own `Link`
        // clone while parked on `closed()`, so merely dropping the map's
        // handle would never fail the link.
        let mut live = self
            .state
            .live
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        for (_, node) in live.drain() {
            node.version_watch.abort();
            node.link.close();
        }
        drop(live);
        for task in self
            .state
            .connections
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .drain(..)
        {
            task.abort();
        }
        for task in self
            .state
            .followers
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .drain(..)
        {
            task.abort();
        }
    }
}

impl Drop for HubServer {
    fn drop(&mut self) {
        self.halt();
    }
}

/// A stable hub id in `<state_dir>/hub-id`, minted on first start.
fn hub_id_for(state_dir: &Path) -> io::Result<String> {
    let path = state_dir.join("hub-id");
    match std::fs::read_to_string(&path) {
        Ok(text) if !text.trim().is_empty() => Ok(text.trim().to_string()),
        _ => {
            let id = crate::remote::auth::hex_encode(&crate::remote::auth::random_32()[..16]);
            std::fs::write(&path, &id)?;
            Ok(id)
        }
    }
}

/// How many decoded event items [`NodeHandle::events`] buffers before its
/// consumer falls behind (the node's own ring absorbs more).
const EVENT_QUEUE: usize = 1024;

/// The hub's handle for one node's sessions: every method is one `session.*`
/// call over the current link, except [`events`](NodeHandle::events), a
/// node-wide stream that follows the node across reconnects.
///
/// A disconnected node fails fast with `link_down`. `send` can answer with
/// `link_down` too: a host-tool result that arrives after the node's own
/// host-tool timeout is answered by the engine with an error the caller must
/// ignore (the turn has already resolved that call).
#[derive(Clone)]
pub struct NodeHandle {
    state: Arc<HubState>,
    node_id: String,
}

impl NodeHandle {
    /// The node's id.
    pub fn node_id(&self) -> &str {
        &self.node_id
    }

    /// The current link, or a fail-fast `link_down` while the node is away.
    fn link(&self) -> Result<Link, RemoteError> {
        self.state
            .live
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .get(&self.node_id)
            .map(|node| node.link.clone())
            .ok_or_else(|| {
                RemoteError::link_down(format!("node {} is not connected", self.node_id))
            })
    }

    /// One hub→node call with `timeout`.
    pub async fn call(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, RemoteError> {
        let link = self.link()?;
        link.call(method, params, timeout).await
    }

    /// Open one hub→node streaming call: the method's `res` payload and the
    /// item stream. `open_timeout` bounds only the wait for that `res`, so a
    /// long transfer that keeps producing items never trips it.
    pub async fn call_stream(
        &self,
        method: &str,
        params: Value,
        open_timeout: Duration,
    ) -> Result<(Value, StreamRx), RemoteError> {
        let link = self.link()?;
        match tokio::time::timeout(open_timeout, link.call_stream(method, params)).await {
            Ok(opened) => opened,
            Err(_) => Err(RemoteError::timeout(format!(
                "{method} on node {} did not start within {}s",
                self.node_id,
                open_timeout.as_secs()
            ))),
        }
    }

    /// Start one session on the node (spawn budget 180 s).
    pub async fn spawn_session(&self, spawn: RemoteSpawn) -> Result<SessionId, RemoteError> {
        let params = serde_json::to_value(&spawn)
            .map_err(|error| RemoteError::internal(format!("could not encode the spawn: {error}")))?;
        let answer = self.call(SESSION_SPAWN, params, LONG_TIMEOUT).await?;
        serde_json::from_value(
            answer
                .get("session")
                .cloned()
                .ok_or_else(|| RemoteError::internal("session.spawn answered without a session"))?,
        )
        .map_err(|error| RemoteError::internal(format!("bad session.spawn answer: {error}")))
    }

    /// Send one command to a live session.
    ///
    /// A [`SessionCommand::HostToolResult`] that arrives after the node-side
    /// host-tool timeout is answered with an engine error (the call already
    /// resolved by timeout); the caller must ignore that error — the turn
    /// carries on either way.
    pub async fn send(
        &self,
        session: SessionId,
        command: SessionCommand,
    ) -> Result<(), RemoteError> {
        let params = serde_json::to_value(&command)
            .map_err(|error| RemoteError::bad_params(format!("bad command: {error}")))?;
        self.call(
            SESSION_SEND,
            json!({ "session": session, "command": params }),
            CALL_TIMEOUT,
        )
        .await?;
        Ok(())
    }

    /// The live session's snapshot.
    pub async fn snapshot(&self, session: SessionId) -> Result<SessionSnapshot, RemoteError> {
        let answer = self
            .call(SESSION_SNAPSHOT, json!({ "session": session }), CALL_TIMEOUT)
            .await?;
        serde_json::from_value(answer)
            .map_err(|error| RemoteError::internal(format!("bad session.snapshot answer: {error}")))
    }

    /// Pin the session's next request to `model` with `reasoning_effort`.
    pub async fn set_model(
        &self,
        session: SessionId,
        model: &str,
        reasoning_effort: Option<String>,
    ) -> Result<ModelSwitch, RemoteError> {
        let answer = self
            .call(
                SESSION_SET_MODEL,
                json!({
                    "session": session,
                    "model": model,
                    "reasoning_effort": reasoning_effort,
                }),
                CALL_TIMEOUT,
            )
            .await?;
        serde_json::from_value(answer)
            .map_err(|error| RemoteError::internal(format!("bad session.set_model answer: {error}")))
    }

    /// Close the session (does not wait for its agent family).
    pub async fn close(&self, session: SessionId) -> Result<(), RemoteError> {
        self.call(SESSION_CLOSE, json!({ "session": session }), CALL_TIMEOUT)
            .await?;
        Ok(())
    }

    /// Close the session and wait until its agent family released its loops
    /// (close budget 180 s).
    pub async fn close_and_wait(&self, session: SessionId) -> Result<(), RemoteError> {
        self.call(
            SESSION_CLOSE_WAIT,
            json!({ "session": session }),
            LONG_TIMEOUT,
        )
        .await?;
        Ok(())
    }

    /// The node's open sessions.
    pub async fn list_sessions(&self) -> Result<Vec<RemoteSessionInfo>, RemoteError> {
        let answer = self.call(SESSION_LIST, json!({}), CALL_TIMEOUT).await?;
        serde_json::from_value(
            answer
                .get("sessions")
                .cloned()
                .ok_or_else(|| RemoteError::internal("session.list answered without sessions"))?,
        )
        .map_err(|error| RemoteError::internal(format!("bad session.list answer: {error}")))
    }

    /// Whether `session` is still open on the node (one `session.list`).
    pub async fn is_open(&self, session: SessionId) -> bool {
        match self.list_sessions().await {
            Ok(sessions) => sessions.iter().any(|info| info.session == session),
            Err(_) => false,
        }
    }

    /// A node-wide event subscription from `from` (inclusive): every session's
    /// events, in the node's sequence order. It survives reconnects — after a
    /// link comes back the subscription resumes where it stopped — and reports
    /// lost ranges as [`EngineEventItem::Gap`].
    ///
    /// Callers that keep their own cursor pass the sequence they still need;
    /// [`NodeHandle::events`] is `events_from(1)`.
    pub fn events_from(&self, from: u64) -> mpsc::Receiver<EngineEventItem> {
        let (tx, rx) = mpsc::channel(EVENT_QUEUE);
        let state = self.state.clone();
        let node_id = self.node_id.clone();
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                // The shutdown flag is read under the followers lock and
                // `halt` sets it before draining that list, so a follower
                // either is never started or is aborted by the drain.
                let mut followers = self
                    .state
                    .followers
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner());
                if !*self.state.shutdown.borrow() {
                    let task = runtime
                        .spawn(async move { follow_events(state, node_id, from, tx).await });
                    followers.retain(|task| !task.is_finished());
                    followers.push(task);
                }
            }
            Err(_) => {
                eprintln!("mnemo hub: events() needs a Tokio runtime");
            }
        }
        rx
    }

    /// A node-wide event subscription from sequence 1.
    pub fn events(&self) -> mpsc::Receiver<EngineEventItem> {
        self.events_from(1)
    }

    /// The node's last event sequence, from `session.list`.
    ///
    /// The demux a caller keeps (`events_from(last + 1)`) starts here, and a
    /// caller that stores it can resume exactly where it stopped.
    pub async fn last_event_seq(&self) -> Result<u64, RemoteError> {
        let answer = self.call(SESSION_LIST, json!({}), CALL_TIMEOUT).await?;
        answer
            .get("last_seq")
            .and_then(Value::as_u64)
            .ok_or_else(|| RemoteError::internal("session.list answered without last_seq"))
    }

    /// The node's identity, version, mirrored model-catalog revision
    /// (`catalog_revision`, `null` before the first catalog), OS, workspace,
    /// hub and open sessions.
    pub async fn status(&self) -> Result<Value, RemoteError> {
        self.call(NODE_STATUS, json!({}), CALL_TIMEOUT).await
    }
}

/// Follow one node's `engine.events` stream across reconnects, forwarding
/// decoded items to `tx` and resuming at `last_seq + 1` after a link drop.
async fn follow_events(
    state: Arc<HubState>,
    node_id: String,
    from: u64,
    tx: mpsc::Sender<EngineEventItem>,
) {
    let mut next = from.max(1);
    loop {
        let Some(link) = wait_link(&state, &node_id).await else {
            return;
        };
        let opened = tokio::time::timeout(
            CALL_TIMEOUT,
            link.call_stream(ENGINE_EVENTS, json!({ "from": next })),
        )
        .await;
        let (_answer, mut items) = match opened {
            Ok(Ok(opened)) => opened,
            Ok(Err(error)) => {
                if error.code == CODE_LINK_DOWN || error.code == CODE_TIMEOUT {
                    // The map may still hold a dying link; wait for the
                    // change (or a short pause) instead of hot-spinning.
                    pause_or_change(&state).await;
                    continue;
                }
                eprintln!("mnemo hub: engine.events on node {node_id} failed: {error}");
                return;
            }
            Err(_) => {
                pause_or_change(&state).await;
                continue;
            }
        };
        while let Some(item) = items.next().await {
            let Ok(item) = item else { break };
            match decode_event_item(&item.d) {
                Ok(EngineEventItem::Event { seq, event }) => {
                    next = seq.saturating_add(1);
                    if tx
                        .send(EngineEventItem::Event { seq, event })
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
                Ok(EngineEventItem::Gap { from, to }) => {
                    next = to.saturating_add(1).max(from);
                    if tx.send(EngineEventItem::Gap { from, to }).await.is_err() {
                        return;
                    }
                }
                Err(error) => {
                    eprintln!("mnemo hub: bad engine.events item from {node_id}: {error}");
                    return;
                }
            }
        }
        // The stream ended with the link; wait for the next one and resume.
        pause_or_change(&state).await;
    }
}

/// Wait for the live-map to change, the hub to shut down, or [`RETRY_PAUSE`]
/// — whichever comes first. Keeps a follow loop from spinning on a link that
/// is already failing.
async fn pause_or_change(state: &Arc<HubState>) {
    let mut changes = state.changed.subscribe();
    let mut shutdown = state.shutdown.subscribe();
    tokio::select! {
        _ = changes.changed() => {}
        _ = shutdown.changed() => {}
        _ = tokio::time::sleep(RETRY_PAUSE) => {}
    }
}

/// Decode one `engine.events` item.
fn decode_event_item(data: &Value) -> Result<EngineEventItem, RemoteError> {
    if let Some(gap) = data.get("gap") {
        let from = gap
            .get("from")
            .and_then(Value::as_u64)
            .ok_or_else(|| RemoteError::internal("a gap item carries no from"))?;
        let to = gap
            .get("to")
            .and_then(Value::as_u64)
            .ok_or_else(|| RemoteError::internal("a gap item carries no to"))?;
        return Ok(EngineEventItem::Gap { from, to });
    }
    let seq = data
        .get("seq")
        .and_then(Value::as_u64)
        .ok_or_else(|| RemoteError::internal("an event item carries no seq"))?;
    let event = serde_json::from_value(
        data.get("event")
            .cloned()
            .ok_or_else(|| RemoteError::internal("an event item carries no event"))?,
    )
    .map_err(|error| RemoteError::internal(format!("bad event item: {error}")))?;
    Ok(EngineEventItem::Event { seq, event })
}

/// Wait until `node_id` has a live link, or the hub shuts down.
async fn wait_link(state: &Arc<HubState>, node_id: &str) -> Option<Link> {
    let mut changes = state.changed.subscribe();
    let mut shutdown = state.shutdown.subscribe();
    loop {
        // A fresh `subscribe` marks the current value as seen, so a shutdown
        // that already happened would never wake `changed()`: read it.
        if *state.shutdown.borrow() {
            return None;
        }
        if let Some(link) = state
            .live
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .get(node_id)
            .map(|node| node.link.clone())
        {
            return Some(link);
        }
        tokio::select! {
            _ = changes.changed() => {}
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    return None;
                }
            }
        }
    }
}

/// The accept loop: one task per connection, pairing or link by first message.
async fn accept_loop(state: Arc<HubState>, listener: TcpListener) {
    let mut shutdown = state.shutdown.subscribe();
    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    return;
                }
            }
            accepted = listener.accept() => {
                let Ok((stream, _peer)) = accepted else { continue };
                let connection_state = state.clone();
                let task = tokio::spawn(async move {
                    if let Err(error) = serve_connection(connection_state, stream).await {
                        eprintln!("mnemo hub: {error}");
                    }
                });
                let mut connections = state
                    .connections
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner());
                // Keep the list bounded over a long-lived hub: finished
                // connections are only kept for the shutdown abort.
                connections.retain(|task| !task.is_finished());
                connections.push(task);
            }
        }
    }
}

/// One accepted connection: upgrade, route by the first handshake message,
/// then run the pairing exchange or attach the link.
async fn serve_connection(state: Arc<HubState>, stream: TcpStream) -> Result<(), RemoteError> {
    let (mut ws, first) = accept_upgrade(stream).await?;
    let node_id = match first {
        Handshake::Pair {
            proto,
            code,
            name,
            os,
            ..
        } => {
            let record = answer_pairing(
                &mut ws,
                PairRequest {
                    proto,
                    code: &code,
                    name: &name,
                    os: &os,
                },
                &state.pairing,
                &state.nodes,
                &state.hub_id,
            )
            .await?;
            if let Some(record) = record {
                eprintln!(
                    "mnemo hub: paired node {} ({}, {})",
                    record.node_id, record.name, record.os
                );
            }
            return Ok(());
        }
        Handshake::Hello { ref node_id, .. } => node_id.clone(),
        other => {
            return Err(RemoteError::internal(format!(
                "unexpected handshake message: {}",
                other.kind()
            )))
        }
    };
    let authz =
        HubAuth::with_registry(state.hub_id.clone(), state.epoch.clone(), state.nodes.clone());
    let handler = Arc::new(HubLinkHandler {
        node_id: node_id.clone(),
        llm: state.llm.clone(),
        memory: state.memory.clone(),
    });
    let link = accept_hello(ws, first, authz, handler).await?;
    // The handshake checked the token against the registry; a record that
    // vanished meanwhile (a revoke racing the handshake) must not attach.
    match state.nodes.get(&node_id) {
        Ok(Some(_)) => {}
        _ => {
            drop(link);
            return Ok(());
        }
    }
    let _ = state.nodes.touch(&node_id);
    let Some(generation) = attach(&state, &node_id, link.clone()) else {
        // The hub is shutting down: `attach` already closed the link.
        return Ok(());
    };
    let mut shutdown = state.shutdown.subscribe();
    tokio::select! {
        _ = link.closed() => {}
        // `halt` closes the live links too, but a link that attached around
        // it is only guaranteed to end through this arm.
        _ = shutdown.wait_for(|down| *down) => link.close(),
    }
    detach(&state, &node_id, generation);
    Ok(())
}

/// Publish a freshly authenticated link for `node_id` and start pushing its
/// memory version. Answers this attachment's generation, or `None` (after
/// closing the link) while the hub is shutting down.
fn attach(state: &Arc<HubState>, node_id: &str, link: Link) -> Option<u64> {
    state.llm.sweep();
    let adapter = Arc::new(ServicesAdapter(state.services.clone()));
    let generation = state.generation.fetch_add(1, Ordering::SeqCst) + 1;
    let previous = {
        // Hold the catalog-send lock across the catalog read and the insert,
        // as `push_catalog` does: a push either runs before this (and this
        // read already sees its catalog) or after the insert (and reaches
        // this link), never in between. The read runs before `live` is
        // taken, so a slow catalog read never blocks node calls.
        let _ordered = state
            .catalog_send
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let payload = json!({ "catalog": state.services.catalog() });
        let mut live = state
            .live
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        // `halt` sets the flag before it drains this map under the same lock,
        // so a link is either refused here or drained (and closed) there.
        if *state.shutdown.borrow() {
            drop(live);
            link.close();
            return None;
        }
        link.notify(CATALOG_CHANGED, payload);
        let version_watch = spawn_version_watch(adapter, link.clone());
        live.insert(
            node_id.to_string(),
            LiveNode {
                link,
                version_watch,
                generation,
            },
        )
    };
    if let Some(previous) = previous {
        // A second connection for the same node replaces the first: stop its
        // watch and close its link (the previous connection task holds its own
        // handle, so dropping ours alone would not fail it).
        previous.version_watch.abort();
        previous.link.close();
    }
    let next = {
        let current = *state.changed.borrow();
        current.wrapping_add(1)
    };
    state.changed.send_replace(next);
    Some(generation)
}

/// Retire this connection's live entry, unless a newer attachment replaced it.
fn detach(state: &Arc<HubState>, node_id: &str, generation: u64) {
    let removed = {
        let mut live = state
            .live
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        match live.get(node_id) {
            Some(node) if node.generation == generation => live.remove(node_id),
            _ => None,
        }
    };
    if let Some(node) = removed {
        node.version_watch.abort();
    }
    let next = {
        let current = *state.changed.borrow();
        current.wrapping_add(1)
    };
    state.changed.send_replace(next);
}

/// Periodic hub upkeep: drop revoked nodes' live links and sweep the model
/// call log.
async fn housekeeping(state: Arc<HubState>) {
    let mut shutdown = state.shutdown.subscribe();
    let mut ticks: u64 = 0;
    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    return;
                }
            }
            _ = tokio::time::sleep(REVOKE_POLL) => {}
        }
        if *shutdown.borrow() {
            return;
        }
        ticks += 1;
        if ticks.is_multiple_of(CALL_SWEEP.as_secs().max(1)) {
            state.llm.sweep();
        }
        sweep_revoked(&state);
    }
}

/// Fail the live links of nodes whose registry file was deleted.
fn sweep_revoked(state: &Arc<HubState>) {
    let gone: Vec<LiveNode> = {
        let mut live = state
            .live
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let revoked: Vec<String> = live
            .keys()
            .filter(|node_id| !matches!(state.nodes.get(node_id), Ok(Some(_))))
            .cloned()
            .collect();
        revoked
            .into_iter()
            .filter_map(|node_id| live.remove(&node_id))
            .collect()
    };
    if gone.is_empty() {
        return;
    }
    for node in gone {
        node.version_watch.abort();
        node.link.close();
    }
    let next = {
        let current = *state.changed.borrow();
        current.wrapping_add(1)
    };
    state.changed.send_replace(next);
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::*;
    use crate::config::Config;
    use crate::remote::link::dial;
    use crate::remote::pairing::{pair_tcp, NodeIdentity};
    use crate::runtime::channels::SerializableAgentEvent;

    /// A scratch directory under `target/` (never `%TEMP%`).
    fn scratch(tag: &str) -> PathBuf {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
        std::fs::create_dir_all(&root).expect("target dir");
        let dir = root.join(format!("mnemo-remote-hub-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    /// The minimum a hub must answer for the link-side accessors: no model
    /// clients and no memory, only the catalog the nodes mirror.
    struct FakeServices {
        catalog: ModelCatalog,
    }

    impl FakeServices {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                catalog: ModelCatalog::from_config(&Config::default(), String::new()),
            })
        }
    }

    #[async_trait]
    impl HubServices for FakeServices {
        fn model_client(&self, _model: &ModelRef) -> Option<Arc<dyn LlmClient>> {
            None
        }

        fn memory(&self) -> Option<Arc<dyn MemoryStoreTrait>> {
            None
        }

        fn catalog(&self) -> ModelCatalog {
            self.catalog.clone()
        }
    }

    /// A node-side handler that serves `session.list` and `engine.events` and
    /// remembers the sequence each `engine.events` call asked to start at.
    struct FakeNode {
        last_seq: u64,
        asked_from: Arc<StdMutex<Vec<u64>>>,
    }

    #[async_trait]
    impl LinkHandler for FakeNode {
        async fn request(
            &self,
            method: &str,
            params: Value,
            out: StreamTx,
        ) -> Result<Value, RemoteError> {
            match method {
                SESSION_LIST => Ok(json!({ "sessions": [], "last_seq": self.last_seq })),
                ENGINE_EVENTS => {
                    let from = params
                        .get("from")
                        .and_then(Value::as_u64)
                        .unwrap_or(1)
                        .max(1);
                    self.asked_from
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner())
                        .push(from);
                    out.start(json!({ "first": from })).await?;
                    for seq in from..=self.last_seq {
                        let event = SessionEvent {
                            agent: 1,
                            event: SerializableAgentEvent::TextDelta {
                                text: format!("event {seq}"),
                            },
                            rates: None,
                        };
                        out.item(json!({ "seq": seq, "event": event })).await?;
                    }
                    // Park: like the real node's stream, this stays open until
                    // the link drops, so the hub never re-opens in a hot loop.
                    std::future::pending::<()>().await;
                    Ok(Value::Null)
                }
                other => Err(RemoteError::unknown_method(other)),
            }
        }

        fn note(&self, _method: &str, _params: Value) {}
    }

    /// Start a hub over `tag`, pair a fake node into it and dial it.
    async fn fake_node(
        tag: &str,
        last_seq: u64,
    ) -> (HubServer, NodeIdentity, Link, Arc<StdMutex<Vec<u64>>>) {
        let root = scratch(tag);
        let server = HubServer::start(
            HubOptions {
                bind: "127.0.0.1:0".parse().expect("loopback"),
                state_dir: root.join("hub"),
            },
            FakeServices::new(),
        )
        .expect("hub start");
        let code = server.pairing().issue_code(tag);
        let identity = pair_tcp(&server.local_addr().to_string(), &code.code, tag)
            .await
            .expect("pair");
        let asked_from = Arc::new(StdMutex::new(Vec::new()));
        let link = dial(
            &identity,
            Arc::new(FakeNode {
                last_seq,
                asked_from: asked_from.clone(),
            }),
        )
        .await
        .expect("the node dials");
        assert!(
            server
                .wait_connected(&identity.node_id, Duration::from_secs(10))
                .await,
            "the node should attach"
        );
        (server, identity, link, asked_from)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn events_from_skips_older_sequences() {
        let (server, identity, _link, asked_from) = fake_node("events-from", 7).await;
        let handle = server.node(&identity.node_id);
        assert_eq!(
            handle.last_event_seq().await.expect("last seq"),
            7,
            "session.list answers the ring's last sequence"
        );

        let mut rx = handle.events_from(6);
        let mut seen = Vec::new();
        for _ in 0..2 {
            let item = tokio::time::timeout(Duration::from_secs(5), rx.recv())
                .await
                .expect("the demux should deliver an item")
                .expect("the channel stays open");
            match item {
                EngineEventItem::Event { seq, .. } => seen.push(seq),
                EngineEventItem::Gap { from, to } => panic!("unexpected gap {from}..={to}"),
            }
        }
        assert_eq!(
            seen,
            vec![6, 7],
            "the subscription must start at the requested sequence, not at 1"
        );
        assert_eq!(
            asked_from
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .as_slice(),
            &[6],
            "the node must be asked to start at 6"
        );
        drop(rx);
        server.shutdown().await;
    }

    /// Services whose catalog changes, and is pushed, right after the first
    /// read once armed: the interleaving of a config change landing while a
    /// node attaches.
    struct RacingServices {
        catalog: StdMutex<ModelCatalog>,
        next: ModelCatalog,
        armed: std::sync::atomic::AtomicBool,
        server: std::sync::OnceLock<std::sync::Weak<HubServer>>,
        pusher: StdMutex<Option<std::thread::JoinHandle<()>>>,
    }

    #[async_trait]
    impl HubServices for RacingServices {
        fn model_client(&self, _model: &ModelRef) -> Option<Arc<dyn LlmClient>> {
            None
        }

        fn memory(&self) -> Option<Arc<dyn MemoryStoreTrait>> {
            None
        }

        fn catalog(&self) -> ModelCatalog {
            let current = self
                .catalog
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .clone();
            if self.armed.swap(false, Ordering::SeqCst) {
                *self
                    .catalog
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner()) = self.next.clone();
                let server = self
                    .server
                    .get()
                    .and_then(std::sync::Weak::upgrade)
                    .expect("the hub is running");
                let (done_tx, done_rx) = std::sync::mpsc::channel();
                let pusher = std::thread::spawn(move || {
                    server.push_catalog();
                    let _ = done_tx.send(());
                });
                // A push nothing holds back finishes within this bound, before
                // this read's caller goes on (the old, unordered attach). A
                // push ordered behind this attach blocks on `catalog_send`
                // until the attach has inserted the link, so nothing can
                // signal it and the bound runs out; it cannot be shorter
                // without giving an unordered push less room to finish.
                let _ = done_rx.recv_timeout(Duration::from_secs(1));
                *self
                    .pusher
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner()) = Some(pusher);
            }
            current
        }
    }

    /// A node-side handler that publishes the revisions of every catalog note,
    /// in arrival order.
    struct CatalogRecorder(
        watch::Sender<Vec<String>>,
        /// Also told each revision, for a blocking waiter.
        Option<StdMutex<std::sync::mpsc::Sender<String>>>,
    );

    #[async_trait]
    impl LinkHandler for CatalogRecorder {
        async fn request(
            &self,
            method: &str,
            _params: Value,
            _out: StreamTx,
        ) -> Result<Value, RemoteError> {
            match method {
                SESSION_LIST => Ok(json!({ "sessions": [], "last_seq": 0 })),
                other => Err(RemoteError::unknown_method(other)),
            }
        }

        fn note(&self, method: &str, params: Value) {
            if method == CATALOG_CHANGED {
                let revision = params
                    .pointer("/catalog/revision")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if let Some(delivered) = self.1.as_ref() {
                    let _ = delivered
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner())
                        .send(revision.clone());
                }
                self.0.send_modify(|seen| seen.push(revision));
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn push_during_attach_reaches_the_node() {
        let root = scratch("push-during-attach");
        let current = ModelCatalog::from_config(&Config::default(), "current".into());
        let next = ModelCatalog::from_config(&Config::default(), "next".into());
        let services = Arc::new(RacingServices {
            catalog: StdMutex::new(current),
            next: next.clone(),
            armed: std::sync::atomic::AtomicBool::new(false),
            server: std::sync::OnceLock::new(),
            pusher: StdMutex::new(None),
        });
        let server = Arc::new(
            HubServer::start(
                HubOptions {
                    bind: "127.0.0.1:0".parse().expect("loopback"),
                    state_dir: root.join("hub"),
                },
                services.clone(),
            )
            .expect("hub start"),
        );
        let _ = services.server.set(Arc::downgrade(&server));
        let code = server.pairing().issue_code("racing node");
        let identity = pair_tcp(&server.local_addr().to_string(), &code.code, "racing node")
            .await
            .expect("pair");
        // The attach's catalog read is the next one: the config changes and
        // the hub pushes right after it.
        services.armed.store(true, Ordering::SeqCst);
        let (seen_tx, mut seen) = watch::channel(Vec::new());
        let _link = dial(&identity, Arc::new(CatalogRecorder(seen_tx, None)))
            .await
            .expect("the node dials");
        let reached = tokio::time::timeout(
            Duration::from_secs(10),
            seen.wait_for(|seen| seen.last() == Some(&next.revision)),
        )
        .await
        .is_ok_and(|waited| waited.is_ok());
        assert!(
            reached,
            "a catalog pushed during the attach must reach the node; it holds {:?}",
            *seen.borrow()
        );
        let pusher = services
            .pusher
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .take();
        if let Some(pusher) = pusher {
            pusher.join().expect("the push thread joins");
        }
        let server = Arc::try_unwrap(server).ok().expect("the only hub handle");
        server.shutdown().await;
    }

    /// Services whose next two catalog reads, once armed, race: the first
    /// returns `first` but is slow (it waits, up to a bound, until the node
    /// has received `second`), the second returns `second` at once.
    struct SlowFirstReadServices {
        base: ModelCatalog,
        first: ModelCatalog,
        second: ModelCatalog,
        armed: std::sync::atomic::AtomicU32,
        /// Signalled when the slow first read starts.
        first_started: StdMutex<Option<std::sync::mpsc::Sender<()>>>,
        /// Every revision the node received, in order.
        delivered: StdMutex<std::sync::mpsc::Receiver<String>>,
    }

    #[async_trait]
    impl HubServices for SlowFirstReadServices {
        fn model_client(&self, _model: &ModelRef) -> Option<Arc<dyn LlmClient>> {
            None
        }

        fn memory(&self) -> Option<Arc<dyn MemoryStoreTrait>> {
            None
        }

        fn catalog(&self) -> ModelCatalog {
            let step = self
                .armed
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| left.checked_sub(1));
            match step {
                // The first of the two armed reads: slow.
                Ok(2) => {
                    if let Some(started) = self
                        .first_started
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner())
                        .take()
                    {
                        let _ = started.send(());
                    }
                    // An unordered second push reads and sends while this
                    // read still runs, so the node gets `second` first; an
                    // ordered one waits for this push to finish, so the node
                    // cannot get it and the bound runs out.
                    let deadline = std::time::Instant::now() + Duration::from_secs(1);
                    let delivered = self
                        .delivered
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner());
                    while let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) {
                        match delivered.recv_timeout(left) {
                            Ok(revision) if revision == self.second.revision => break,
                            Ok(_) => {}
                            Err(_) => break,
                        }
                    }
                    self.first.clone()
                }
                Ok(1) => self.second.clone(),
                _ => self.base.clone(),
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn racing_pushes_deliver_catalogs_in_read_order() {
        let root = scratch("racing-pushes");
        let base = ModelCatalog::from_config(&Config::default(), "base".into());
        let first = ModelCatalog::from_config(&Config::default(), "first".into());
        let second = ModelCatalog::from_config(&Config::default(), "second".into());
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (delivered_tx, delivered_rx) = std::sync::mpsc::channel();
        let services = Arc::new(SlowFirstReadServices {
            base: base.clone(),
            first: first.clone(),
            second: second.clone(),
            armed: std::sync::atomic::AtomicU32::new(0),
            first_started: StdMutex::new(Some(started_tx)),
            delivered: StdMutex::new(delivered_rx),
        });
        let server = Arc::new(
            HubServer::start(
                HubOptions {
                    bind: "127.0.0.1:0".parse().expect("loopback"),
                    state_dir: root.join("hub"),
                },
                services.clone(),
            )
            .expect("hub start"),
        );
        let code = server.pairing().issue_code("pushed node");
        let identity = pair_tcp(&server.local_addr().to_string(), &code.code, "pushed node")
            .await
            .expect("pair");
        let (seen_tx, mut seen) = watch::channel(Vec::new());
        let _link = dial(
            &identity,
            Arc::new(CatalogRecorder(seen_tx, Some(StdMutex::new(delivered_tx)))),
        )
        .await
        .expect("the node dials");
        assert!(
            server
                .wait_connected(&identity.node_id, Duration::from_secs(10))
                .await,
            "the node should attach"
        );
        tokio::time::timeout(Duration::from_secs(10), seen.wait_for(|seen| !seen.is_empty()))
            .await
            .expect("the attach catalog arrives")
            .expect("the recorder is alive");
        // Two pushes: the first reads `first` slowly, the second starts while
        // that read runs and reads `second`.
        services.armed.store(2, Ordering::SeqCst);
        let first_push = {
            let server = server.clone();
            std::thread::spawn(move || server.push_catalog())
        };
        tokio::task::spawn_blocking(move || {
            started_rx
                .recv_timeout(Duration::from_secs(10))
                .expect("the first push starts reading")
        })
        .await
        .expect("the wait joins");
        let second_push = {
            let server = server.clone();
            std::thread::spawn(move || server.push_catalog())
        };
        tokio::task::spawn_blocking(move || {
            first_push.join().expect("the first push joins");
            second_push.join().expect("the second push joins");
        })
        .await
        .expect("the pushes join");
        let settled = tokio::time::timeout(Duration::from_secs(10), seen.wait_for(|seen| seen.len() >= 3))
            .await
            .is_ok_and(|waited| waited.is_ok());
        let seen_now = seen.borrow().clone();
        assert!(settled, "both pushes should reach the node; it saw {seen_now:?}");
        assert_eq!(
            seen_now,
            vec![base.revision, first.revision, second.revision],
            "the node must receive the catalogs in the order the hub read them"
        );
        let server = Arc::try_unwrap(server).ok().expect("the only hub handle");
        server.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn revoke_closes_the_live_link() {
        let (server, identity, link, _asked) = fake_node("revoke-live", 0).await;
        assert!(
            server.is_connected(&identity.node_id),
            "the node is connected before the revoke"
        );
        assert!(server
            .connected()
            .iter()
            .any(|node_id| node_id == &identity.node_id));

        server.revoke(&identity.node_id).expect("revoke");

        assert!(
            !server.is_connected(&identity.node_id),
            "a revoked node has no live link"
        );
        assert!(
            !server.connected().contains(&identity.node_id),
            "a revoked node drops out of the connected set"
        );
        assert!(
            matches!(server.nodes().get(&identity.node_id), Ok(None)),
            "the registry record is gone"
        );
        tokio::time::timeout(Duration::from_secs(5), link.closed())
            .await
            .expect("the revoked node's live link must be cut");
        server.shutdown().await;
    }
}

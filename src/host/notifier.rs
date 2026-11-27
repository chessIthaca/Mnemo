// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! The seam between the brain and whatever hosts it (the Tauri GUI, the
//! console, the headless API). The brain reports background startup work
//! here; the host decides what to do with it (the GUI forwards each variant
//! to the webview channel it already listens on).

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::host::index_progress::IndexProgressEvent;
use crate::host::maintenance::ReconcileEvent;

/// A background event the brain reports to its host. Each variant maps 1:1 to
/// a webview channel the Tauri app already uses: `Reconcile` →
/// `memory://reconcile`, `IndexProgress` → `codegraph://index-progress`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "channel", content = "event", rename_all = "snake_case")]
pub enum HostEvent {
    /// The startup derived-index reconcile (memory maintenance).
    Reconcile(ReconcileEvent),
    /// The startup code-graph index pass.
    IndexProgress(IndexProgressEvent),
    /// The embedder status transitions (`embedder://status`): the
    /// current status at engine start + each deferred-load change
    /// (3b.3, §5.1/§5.6 row 17). §5.1's sketch also named
    /// `CodegraphProgress`/`CodegraphReady` — job 1 landed that stream
    /// as [`HostEvent::IndexProgress`] (the 1:1 `codegraph://index-progress`
    /// mapping) and the startup pass (wire_brain's spawn) already emits
    /// it on this bus; the sketch's names predate the landing and are
    /// served by it.
    EmbedderStatus(crate::memory::embedder::EmbedderStatus),
}

/// Receives [`HostEvent`]s from the brain. Implemented by each frontend.
pub trait HostNotifier: Send + Sync + 'static {
    /// Deliver one event. Must not block.
    fn notify(&self, event: HostEvent);
}

/// The shared handle the brain holds.
pub type SharedNotifier = Arc<dyn HostNotifier>;

#[cfg(test)]
mod tests {
    use super::*;

    /// The webview receives these events on a channel and the frontend reads
    /// each payload by key: pin the exact JSON object per variant (channel
    /// tag, event tag and payload key names). A round-trip alone is
    /// tautological — a renamed channel or a dropped payload key would still
    /// round-trip while the UI silently stops updating.
    #[test]
    fn host_events_carry_the_exact_wire_shape() {
        use serde_json::json;

        let cases = [
            (
                HostEvent::Reconcile(ReconcileEvent::Started),
                json!({"channel": "reconcile", "event": {"type": "started"}}),
            ),
            (
                HostEvent::Reconcile(ReconcileEvent::Progress { done: 1, total: 3 }),
                json!({"channel": "reconcile", "event": {"type": "progress", "done": 1, "total": 3}}),
            ),
            (
                HostEvent::Reconcile(ReconcileEvent::Done {
                    summary: "ok".to_string(),
                }),
                json!({"channel": "reconcile", "event": {"type": "done", "summary": "ok"}}),
            ),
            (
                HostEvent::Reconcile(ReconcileEvent::Failed {
                    error: "boom".to_string(),
                }),
                json!({"channel": "reconcile", "event": {"type": "failed", "error": "boom"}}),
            ),
            (
                HostEvent::IndexProgress(IndexProgressEvent::Started),
                json!({"channel": "index_progress", "event": {"type": "started"}}),
            ),
            (
                HostEvent::IndexProgress(IndexProgressEvent::Progress { done: 2, total: 5 }),
                json!({"channel": "index_progress", "event": {"type": "progress", "done": 2, "total": 5}}),
            ),
            (
                HostEvent::IndexProgress(IndexProgressEvent::Done {
                    summary: "ok".to_string(),
                }),
                json!({"channel": "index_progress", "event": {"type": "done", "summary": "ok"}}),
            ),
            (
                HostEvent::IndexProgress(IndexProgressEvent::Failed {
                    error: "boom".to_string(),
                }),
                json!({"channel": "index_progress", "event": {"type": "failed", "error": "boom"}}),
            ),
            (
                HostEvent::EmbedderStatus(crate::memory::embedder::EmbedderStatus::Ready),
                json!({"channel": "embedder_status", "event": "ready"}),
            ),
            (
                HostEvent::EmbedderStatus(crate::memory::embedder::EmbedderStatus::Downloading {
                    model: "all-MiniLM-L6-v2".to_string(),
                    progress: 0.5,
                }),
                json!({"channel": "embedder_status", "event": {"downloading": {"model": "all-MiniLM-L6-v2", "progress": 0.5}}}),
            ),
            (
                HostEvent::EmbedderStatus(crate::memory::embedder::EmbedderStatus::Failed),
                json!({"channel": "embedder_status", "event": "failed"}),
            ),
        ];

        for (event, expected) in cases {
            let wire = serde_json::to_value(&event).expect("serialize");
            assert_eq!(
                wire, expected,
                "the host/webview wire shape changed for {event:?}"
            );
            // The pinned shape must also be the shape the host's own reader
            // accepts (the GUI re-parses it before forwarding).
            serde_json::from_value::<HostEvent>(expected.clone()).unwrap_or_else(|e| {
                panic!("the pinned shape for {event:?} does not deserialize: {e}")
            });
        }
    }
}

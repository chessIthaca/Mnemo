// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! Startup code-graph index progress: the event the host notifier forwards
//! to its UI and the process-wide snapshot the code-graph status line reads
//! for catch-up. Moved from the app crate so the brain builder can live in
//! the lib.

use serde::{Deserialize, Serialize};

use crate::host::maintenance::{should_forward_progress, PROGRESS_EVERY};

/// The event channel the STARTUP indexing pass streams file progress on,
/// so the open-project overlay can show a progress bar + "N/M files indexed"
/// counter.
pub const INDEX_PROGRESS_CHANNEL: &str = "codegraph://index-progress";

/// An event on the [`INDEX_PROGRESS_CHANNEL`] stream — the indexing progress
/// behind the open-project overlay. The same `"type"`-tagged, kebab-case
/// shape as [`ReconcileEvent`](crate::host::maintenance::ReconcileEvent),
/// but with NO `phase` field: a code index has exactly one phase. Pinned by
/// `index_progress_event_wire_shape`; Mnemo2 folds it into its indexing
/// snapshot (src-tauri/src/mnemo2/indexing.rs).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum IndexProgressEvent {
    /// The pass started (the overlay appears, counter "…").
    Started,
    /// A progress tick after a walked file (throttled — first, last, and
    /// every `PROGRESS_EVERY`-th tick forward; the startup pass additionally
    /// gates on 1s elapsed so a sub-second pass emits nothing).
    Progress {
        /// Files processed so far.
        done: usize,
        /// Total source files to walk.
        total: usize,
    },
    /// Terminal success with a human-readable summary.
    Done {
        /// One-line summary for the overlay's result line.
        summary: String,
    },
    /// Terminal failure (engine error or a panicked task).
    Failed {
        /// Error text for the overlay's result line.
        error: String,
    },
}

/// Whether a STARTUP-pass progress tick should be forwarded to the overlay.
///
/// Cold start (`switched = false`): only after a full second has elapsed (an
/// already-indexed project's sub-second pass emits nothing, so the overlay
/// never flashes) AND the shared throttle accepts the tick (first /
/// every-50th / last).
///
/// Post-switch startup (`switched = true`, a pending-project marker was
/// consumed — this launch is the reload half of a `switch_project`): the
/// 1-second gate is skipped. The user explicitly opened this project
/// (mirroring the create-project seed pass, which never gates), and the UI
/// they clicked from was just torn down for the restart — delaying feedback
/// would only hide the dialog they expect to see. The shared throttle still
/// applies.
///
/// `pub(crate)`: the startup pass (main.rs) gates its ticks through it.
pub fn startup_should_forward(
    elapsed: std::time::Duration,
    done: usize,
    total: usize,
    switched: bool,
) -> bool {
    (switched || elapsed >= std::time::Duration::from_secs(1))
        && should_forward_progress(done, total, PROGRESS_EVERY)
}

// ── Startup-pass snapshot (late-overlay catch-up) ────────────────────────────

/// Whether a startup indexing pass is (possibly) running right now.
static STARTUP_INDEX_ACTIVE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// Files processed so far by the startup pass (meaningful while active).
static STARTUP_INDEX_DONE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Total files the startup pass will walk (meaningful while active).
static STARTUP_INDEX_TOTAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Mark the STARTUP indexing pass as begun and reset its counters. The
/// snapshot becomes fetchable immediately only when `switched` is true (a
/// post-switch startup always shows the overlay). On a COLD start the
/// snapshot stays invisible until the first tick actually clears the 1s gate
/// ([`ensure_startup_index_visible`]) — a sub-second cold pass on an
/// already-indexed project must never expose the snapshot, or a late
/// overlay's catch-up fetch would flash a dialog the cold-start contract
/// says must not appear.
///
/// WHY a snapshot: a UI listening on the index-progress channel mounts some
/// time after the startup pass has already begun (on every app start AND
/// every project switch), so events emitted before the subscription are
/// lost. The pass mirrors its live progress here so a late-mounting overlay
/// can read the current state via the code-graph status line and catch up.
/// Only the startup pass records — the Settings-card maintenance stream and
/// the Graph-tab refresh have their own always-mounted UIs and never touch
/// it.
pub fn mark_startup_index_active(switched: bool) {
    STARTUP_INDEX_DONE.store(0, std::sync::atomic::Ordering::Relaxed);
    STARTUP_INDEX_TOTAL.store(0, std::sync::atomic::Ordering::Relaxed);
    STARTUP_INDEX_ACTIVE.store(switched, std::sync::atomic::Ordering::Relaxed);
}

/// Make the startup-pass snapshot fetchable (idempotent). Called by the
/// progress callback on the first FORWARDED tick, so a cold start whose
/// 1s gate opens (a genuinely slow pass worth showing) becomes catch-up
/// visible exactly when the overlay stream becomes active — while gated
/// sub-second cold passes never publish anything.
pub fn ensure_startup_index_visible() {
    STARTUP_INDEX_ACTIVE.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Record one startup-pass progress tick. Called on EVERY tick, before any
/// gate, so the snapshot stays complete even for ticks the gate drops.
pub fn record_startup_index_progress(done: usize, total: usize) {
    STARTUP_INDEX_DONE.store(done as u64, std::sync::atomic::Ordering::Relaxed);
    STARTUP_INDEX_TOTAL.store(total as u64, std::sync::atomic::Ordering::Relaxed);
}

/// Clear the snapshot when the startup pass ends (before its terminal event
/// is emitted), so a fetch after the pass reports nothing rather than stale
/// final counts.
pub fn clear_startup_index() {
    STARTUP_INDEX_ACTIVE.store(false, std::sync::atomic::Ordering::Relaxed);
}

/// The startup pass's live progress, or `None` when no pass is running (or it
/// already ended — the clear and the terminal event race harmlessly: an
/// overlay that misses both sees nothing, which is correct for a finished
/// pass).
pub fn startup_index_snapshot() -> Option<(usize, usize)> {
    if STARTUP_INDEX_ACTIVE.load(std::sync::atomic::Ordering::Relaxed) {
        let done = STARTUP_INDEX_DONE.load(std::sync::atomic::Ordering::Relaxed) as usize;
        let total = STARTUP_INDEX_TOTAL.load(std::sync::atomic::Ordering::Relaxed) as usize;
        // The two counters are independent Relaxed atomics, so a concurrent
        // read can transiently pair a new `done` with the previous tick's
        // `total` (done > total for a nanosecond). Clamping keeps the
        // frontend's percentage arithmetic sane; the tear is otherwise
        // harmless and never persists (the next tick re-pairs them).
        Some((done.min(total), total))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// The startup gate: nothing in the first second of a cold start, then
    /// the shared throttle decides (first, every 50th, last), and the
    /// post-switch startup skips only the 1s gate.
    #[test]
    fn startup_progress_is_throttled_and_the_last_tick_is_forwarded() {
        let zero = Duration::ZERO;
        let half = Duration::from_millis(500);
        let one = Duration::from_secs(1);

        // Cold start: a sub-second pass emits nothing, even its first and
        // last ticks (an already-indexed project must not flash the dialog).
        assert!(!startup_should_forward(zero, 1, 100, false));
        assert!(!startup_should_forward(half, 50, 100, false));

        // Once the gate opens, the shared throttle decides.
        assert!(
            startup_should_forward(one, 1, 100, false),
            "the first tick after the gate opens is forwarded"
        );
        assert!(
            !startup_should_forward(one, 2, 100, false),
            "an ordinary tick is throttled"
        );
        assert!(
            startup_should_forward(one, 50, 100, false),
            "every PROGRESS_EVERY-th tick is forwarded"
        );
        assert!(!startup_should_forward(one, 51, 100, false));
        assert!(
            startup_should_forward(one, 100, 100, false),
            "the last tick is always forwarded"
        );
        assert!(
            startup_should_forward(one, 0, 0, false),
            "a label-only tick (done == total == 0) is forwarded"
        );

        // Post-switch startup: the 1s gate is skipped, the throttle is not.
        assert!(
            startup_should_forward(zero, 1, 100, true),
            "a post-switch launch shows its first tick immediately"
        );
        assert!(
            !startup_should_forward(zero, 2, 100, true),
            "the shared throttle still applies after a switch"
        );
        assert!(
            startup_should_forward(zero, 100, 100, true),
            "the terminal tick of a switched startup is forwarded"
        );
    }

    /// The catch-up snapshot: a cold start publishes nothing until a tick
    /// cleared the gate, the counters clamp a torn pair, and a finished pass
    /// reports nothing. One test owns the process-wide statics so nothing
    /// interleaves.
    #[test]
    fn startup_snapshot_is_hidden_until_visible_and_clamped() {
        mark_startup_index_active(false);
        assert_eq!(
            startup_index_snapshot(),
            None,
            "a cold start publishes nothing before the 1s gate opens"
        );
        record_startup_index_progress(3, 10);
        assert_eq!(
            startup_index_snapshot(),
            None,
            "recording a tick alone must not publish the snapshot"
        );
        ensure_startup_index_visible();
        assert_eq!(startup_index_snapshot(), Some((3, 10)));
        // Two independent Relaxed atomics can pair a new `done` with the
        // previous `total`; the snapshot clamps instead of over-reporting.
        record_startup_index_progress(12, 10);
        assert_eq!(
            startup_index_snapshot(),
            Some((10, 10)),
            "done is clamped to total"
        );
        clear_startup_index();
        assert_eq!(
            startup_index_snapshot(),
            None,
            "a finished pass reports nothing rather than stale final counts"
        );

        // A post-switch startup is visible immediately.
        mark_startup_index_active(true);
        assert_eq!(startup_index_snapshot(), Some((0, 0)));
        clear_startup_index();
        assert_eq!(startup_index_snapshot(), None);
    }
}

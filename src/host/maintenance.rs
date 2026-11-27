// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! The memory-maintenance single-operation guard, the reconcile event the
//! startup derived-index pass reports, and the progress-forwarding throttle.
//! Moved from the app crate so the brain builder can live in the lib.

use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

/// The Tauri event channel the STARTUP derived-index reconciliation streams
/// on. Distinct from the app crate's `CHANNEL` (the Settings → Memory
/// maintenance stream): the reconcile is not a Settings → Memory
/// operation — it is the startup check that the semantic DB matches the
/// on-disk truth (plans, reviews, knowledge records, backlog), with a wait
/// dialog + progress bar. NO events are emitted when the corpus is already
/// in sync (the dialog stays silent); events appear only when a rebuild
/// actually runs (git merge landed, a record was edited, or `memory.db` was
/// deleted and must be rebuilt from the files).
pub const RECONCILE_CHANNEL: &str = "memory://reconcile";

/// An event on the [`RECONCILE_CHANNEL`] stream — the startup derived-index
/// reconciliation. Internally tagged (`"type"`, kebab-case) like the app
/// crate's `MaintenanceEvent`, but simpler (no op field — the channel is
/// reconcile-only).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum ReconcileEvent {
    /// The reconcile started (the wait dialog appears).
    Started,
    /// A progress tick: `done`/`total` sources reconciled.
    Progress {
        /// Completed sources.
        done: usize,
        /// Total sources.
        total: usize,
    },
    /// Terminal success with a human-readable summary.
    Done {
        /// One-line summary for the result line.
        summary: String,
    },
    /// Terminal failure.
    Failed {
        /// Error text for the result line.
        error: String,
    },
}

/// The single-operation flag: a maintenance operation claims it once and holds
/// the returned [`BusyGuard`] for its whole run. The flag is the process-wide
/// [`BUSY`], or a test-local instance — so the one-at-a-time rule is testable
/// without depending on (or disturbing) whatever else in the test binary claims
/// the global flag.
#[derive(Debug)]
pub struct BusyFlag(AtomicBool);

impl BusyFlag {
    /// A fresh, unclaimed flag.
    pub const fn new() -> Self {
        Self(AtomicBool::new(false))
    }

    /// Claim the flag for the caller's operation, or return [`MaintenanceBusy`]
    /// when another operation already holds it.
    ///
    /// Taking `&'static self` ties the returned guard to the flag it claimed: a
    /// guard can only exist for a flag that outlives it, and its `Drop` clears
    /// exactly that flag — never another flag's claim.
    pub fn claim(&'static self) -> Result<BusyGuard, MaintenanceBusy> {
        if self
            .0
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            Ok(BusyGuard { flag: self })
        } else {
            Err(MaintenanceBusy {
                message: String::from("a memory maintenance operation is already running"),
            })
        }
    }
}

impl Default for BusyFlag {
    fn default() -> Self {
        Self::new()
    }
}

/// Only one maintenance operation runs at a time: the process-wide busy flag
/// rejects a second concurrent command (the UI disables both buttons while an
/// op runs, but the guard also covers a deep-linked second invocation).
static BUSY: BusyFlag = BusyFlag::new();

/// Holds the claim it was created from and clears exactly that flag when
/// dropped — including on panic, so a crashed task can never wedge maintenance
/// off permanently, and can never free another operation's claim.
///
/// The field is private and there is no other constructor: a guard only comes
/// from [`BusyFlag::claim`], so it cannot release a flag it did not claim.
#[derive(Debug)]
pub struct BusyGuard {
    /// The flag this guard claimed.
    flag: &'static BusyFlag,
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        self.flag.0.store(false, Ordering::Release);
    }
}

/// Returned by [`BusyFlag::claim`] when another maintenance operation holds the
/// flag. Carries the user-facing message the app surfaces as an IPC error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaintenanceBusy {
    /// The message to show.
    pub message: String,
}

impl std::fmt::Display for MaintenanceBusy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for MaintenanceBusy {}

/// Claim the process-wide busy flag, or error when an operation is already
/// running. The returned [`BusyGuard`] holds the claim until it is dropped.
pub fn claim_busy() -> Result<BusyGuard, MaintenanceBusy> {
    BUSY.claim()
}

/// Minimum rows between forwarded embedding-progress events. One IPC event
/// per re-embedded row floods the webview with thousands of event/setState
/// round-trips on a large store; 1-in-50 keeps the bar smooth at a fraction
/// of the traffic (review perf note). `pub(crate)` so the codegraph reindex
/// command shares the same throttle policy.
pub const PROGRESS_EVERY: usize = 50;

/// Whether an engine progress tick should be forwarded to the UI: always the
/// first and last tick of a run, otherwise every `every`-th. Label-only
/// phases (`done == total == 0`) forward unconditionally. `pub(crate)` so the
/// codegraph reindex command shares the same throttle policy.
pub fn should_forward_progress(done: usize, total: usize, every: usize) -> bool {
    done == 1 || done == total || done.is_multiple_of(every)
}

#[cfg(test)]
mod tests {
    use super::BusyFlag;

    /// A leaked test-local flag: [`BusyFlag::claim`] only hands out guards for
    /// `'static` flags, and a test must never touch the process-global `BUSY`
    /// (that shared flag is what made the upkeep busy test flaky).
    fn local_flag() -> &'static BusyFlag {
        Box::leak(Box::new(BusyFlag::new()))
    }

    /// Regression: a guard releases exactly the flag it claimed. Dropping an
    /// unrelated flag's guard leaves this claim held — the old unit-struct
    /// `BusyGuard` cleared the process-global flag unconditionally, so any
    /// operation's guard could free (or wedge) another operation's claim.
    #[test]
    fn a_guard_releases_only_its_own_claim() {
        let held = local_flag();
        let other = local_flag();

        let held_guard = held.claim().expect("the first claim of the held flag wins");
        {
            let other_guard = other.claim().expect("the other flag is free");
            // An unrelated guard's drop must leave `held` claimed.
            drop(other_guard);
        }

        let still_busy = held
            .claim()
            .expect_err("the held flag stays claimed after another flag's guard drops");
        assert_eq!(
            still_busy.to_string(),
            "a memory maintenance operation is already running",
            "the refusal the caller surfaces as its IPC error"
        );

        // Only the held flag's own guard frees it.
        drop(held_guard);
        let again = held
            .claim()
            .expect("the held flag frees when its own guard drops");
        drop(again);
    }
}

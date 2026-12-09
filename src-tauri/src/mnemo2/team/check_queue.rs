// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! The machine's line of local check runs survives a Mnemo restart (plan
//! f8088ffd step 22).
//!
//! Every local worker run that waits in line or runs is written to
//! `<state dir>/check-queue.json` in line order, with the tip it checks and
//! whether it may join a merge train; a run leaves the file when its claim
//! ends (its notice went out, it was stopped, or it panicked). A shutdown
//! freezes the file, so the runs it cuts off stay listed.
//!
//! On start, [`TeamRuntime::restore_check_queue`] queues every listed run
//! again, in its original order: the one that was running goes first and
//! restarts from the beginning, with a note in its notice. A run whose worker
//! changed meanwhile (another tip, a lost review, an open finding, stopped or
//! merged) is dropped with a notice.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use serde::{Deserialize, Serialize};

use crate::mnemo2::phase3;

use super::check_run::short;
use super::record::WorkerStatus;
use super::{now_key, BoardSignal, TeamRuntime};

/// The file the line of check runs is saved to, in the team's state dir.
pub(super) const CHECK_QUEUE_FILE: &str = "check-queue.json";

/// The note a restored run that was cut off mid-run adds to its notice.
pub(super) const RESTARTED_NOTE: &str =
    "This check run restarted from the beginning: it was running when Mnemo stopped (restarted after Mnemo restarted).";

/// One saved local check run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct SavedRun {
    pub(super) worker_id: String,
    /// The tip the run checks.
    pub(super) tip: String,
    /// Whether the run may join a merge train (a reviewed worker's run).
    pub(super) train: bool,
    /// Whether its commands had their turn when it was last saved.
    #[serde(default)]
    pub(super) running: bool,
}

/// The file's shape.
#[derive(Debug, Default, Serialize, Deserialize)]
struct SavedFile {
    runs: Vec<SavedRun>,
}

/// The saved line: the runs in line order and the file they are written to.
/// Without a file (a runtime built without a state dir) it only keeps the
/// list in memory.
#[derive(Clone, Debug, Default)]
pub(super) struct SavedQueue {
    file: Option<PathBuf>,
    /// The team ledger's shutdown flag: once set, the file is frozen.
    closed: Arc<AtomicBool>,
    runs: Arc<StdMutex<Vec<SavedRun>>>,
}

impl SavedQueue {
    /// The saved line under `state_dir`, frozen once `closed` is set.
    pub(super) fn new(state_dir: &Path, closed: Arc<AtomicBool>) -> Self {
        Self {
            file: Some(state_dir.join(CHECK_QUEUE_FILE)),
            closed,
            runs: Arc::default(),
        }
    }

    /// The runs the file lists, in line order; none when it is missing or
    /// unreadable (a broken file is never a reason not to start).
    pub(super) fn load(&self) -> Vec<SavedRun> {
        let Some(file) = &self.file else {
            return Vec::new();
        };
        let Ok(text) = std::fs::read_to_string(file) else {
            return Vec::new();
        };
        match serde_json::from_str::<SavedFile>(&text) {
            Ok(saved) => saved.runs,
            Err(error) => {
                eprintln!("team: ignoring the unreadable {}: {error}", file.display());
                Vec::new()
            }
        }
    }

    /// Add `run` at the end of the line.
    pub(super) fn push(&self, run: SavedRun) {
        let mut runs = self.lock();
        runs.retain(|saved| saved.worker_id != run.worker_id);
        runs.push(run);
        self.write(&runs);
    }

    /// Mark `worker_id`'s run as running.
    pub(super) fn mark_running(&self, worker_id: &str) {
        let mut runs = self.lock();
        let Some(run) = runs.iter_mut().find(|run| run.worker_id == worker_id) else {
            return;
        };
        if run.running {
            return;
        }
        run.running = true;
        self.write(&runs);
    }

    /// Take `worker_id`'s run out of the line.
    pub(super) fn remove(&self, worker_id: &str) {
        let mut runs = self.lock();
        let before = runs.len();
        runs.retain(|run| run.worker_id != worker_id);
        if runs.len() != before {
            self.write(&runs);
        }
    }

    /// Empty the line (the restore re-adds each run it queues again).
    fn clear(&self) {
        let mut runs = self.lock();
        runs.clear();
        self.write(&runs);
    }

    /// The runs in line. Tests only.
    #[cfg(test)]
    pub(super) fn runs_for_test(&self) -> Vec<SavedRun> {
        self.lock().clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<SavedRun>> {
        self.runs.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Write `runs` (temp file, then rename), unless the team is shutting
    /// down. Called under the list's lock, so writes land in order.
    fn write(&self, runs: &[SavedRun]) {
        let Some(file) = &self.file else {
            return;
        };
        if self.closed.load(Ordering::SeqCst) {
            return;
        }
        let text = match serde_json::to_string_pretty(&SavedFile {
            runs: runs.to_vec(),
        }) {
            Ok(text) => text,
            Err(error) => {
                eprintln!("team: could not encode the check queue: {error}");
                return;
            }
        };
        let temp = file.with_extension("json.tmp");
        let written = mnemo::durable::write_synced(&temp, text.as_bytes())
            .and_then(|()| std::fs::rename(&temp, file));
        if let Err(error) = written {
            eprintln!("team: could not save the check queue to {}: {error}", file.display());
        } else {
            mnemo::durable::sync_parent_dir(file);
        }
    }
}

impl TeamRuntime {
    /// Queue the saved check runs again, in their original order (plan
    /// f8088ffd step 22). A run whose worker is still on the saved tip (and,
    /// for a train run, still reviewed there with no open finding) starts
    /// again; any other is dropped with a notice. Called once, at open.
    pub(super) async fn restore_check_queue(&self) {
        let mut saved = self.check_runs.saved.load();
        // Cleared first: each run started below is saved again in its turn.
        self.check_runs.saved.clear();
        // The run that was running goes first; the rest keep their order.
        saved.sort_by_key(|run| !run.running);
        let mut queued = Vec::new();
        for run in saved {
            let worker_id = run.worker_id.clone();
            let outcome = match self.restore_refusal(&run).await {
                Some(reason) => Err(reason),
                None => self.start_checks(Some(&worker_id), run.train, false).await.map(|_| ()),
            };
            match outcome {
                Ok(()) => {
                    if run.running {
                        self.check_runs.mark_restarted(&worker_id);
                    }
                    queued.push(worker_id);
                }
                Err(reason) => {
                    let _ = self.signals.send(BoardSignal::Notice {
                        key: format!("checks:{worker_id}:restore:{}", now_key()),
                        text: format!(
                            "worker_id={worker_id}\nMnemo restarted and dropped the check run it had queued for {worker_id} at {}: {reason}. Nothing was run or recorded; run team_run_checks to check it.",
                            short(&run.tip)
                        ),
                    });
                }
            }
        }
        if !queued.is_empty() {
            eprintln!(
                "team: queued the check runs of {} again after the restart",
                queued.join(", ")
            );
        }
    }

    /// Why a saved run may not start again, `None` when it may.
    async fn restore_refusal(&self, run: &SavedRun) -> Option<String> {
        let Ok(worker) = self.worker(&run.worker_id).await else {
            return Some("the worker is no longer on the team".to_string());
        };
        if worker.remote.is_some() {
            return Some("its checkout is on a remote host".to_string());
        }
        if matches!(
            worker.status,
            WorkerStatus::Merging
                | WorkerStatus::Merged
                | WorkerStatus::Cancelled
                | WorkerStatus::Stopped
                | WorkerStatus::Failed
        ) {
            return Some(format!("it is {:?}", worker.status));
        }
        match phase3::tip(&*self.git, &worker.worktree).await {
            Ok(tip) if tip == run.tip => {}
            Ok(tip) => return Some(format!("its tip moved to {}", short(&tip))),
            Err(error) => return Some(format!("its tip cannot be read: {error}")),
        }
        if run.train {
            if worker.findings.iter().any(|finding| finding.status == "open") {
                return Some("it has an open finding".to_string());
            }
            if worker.review.as_ref().map(|review| review.tip.as_str()) != Some(run.tip.as_str()) {
                return Some("its review is not at that tip".to_string());
            }
        }
        None
    }
}

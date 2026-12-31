// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! Mnemo's own run of the project checks (`team_run_checks`).
//!
//! A fix round used to end with the worker running all four
//! `.coding/checks.toml` commands, and the lead then ran them again before the
//! merge. Here Mnemo runs them once, at the reviewed tip, in the worker's
//! checkout (or the lead's), through the machine's heavy-command slots, and
//! records each command as a check the merge gate reads exactly like a
//! lead-recorded one.
//!
//! The run reuses the `run_checks` tool the worker sessions get (same command
//! validation, same slots, same failing-line extraction); this module only
//! decides when it runs, what blocks while it does, and how its blocks become
//! checks and one notice. The run happens on a spawned task and the tool
//! returns at once, like the proofs ([`super::proving`]).

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, RwLock, Weak};
use std::time::{Duration, Instant};

use mnemo::app::worktrees::current_branch;
use mnemo::project::git_seam::Git;
use mnemo::machine_slots::{human_duration, HeavySlots, SlotGuard, REPORT_WAIT_AFTER};
use mnemo::tool::agent::run_checks::RunChecksTool;
use mnemo::tool::agent::sandbox::Sandbox;
use mnemo::tool::agent::shell::validated_check_command;
use mnemo::tool::{Tool, ToolResult};
use serde_json::{json, Value};
use tokio::sync::{broadcast, watch, AcquireError, Mutex, OwnedSemaphorePermit, Semaphore};

use mnemo::app::backlog::BacklogStatus;
use mnemo::app::plan_board::{BoardStatus, CloseOutcome, PlanBoard, NO_DURABLE_RECORD_NUDGE};
use mnemo::app::team_ledger::{CloseEvidence, TeamLedger};

use crate::mnemo2::backlog;
use crate::mnemo2::ledger::{self, RecordsLedger};
use crate::mnemo2::phase3::{self, ChangedPath};
use crate::mnemo2::usage::ProjectUsage;

use super::check_queue::{SavedQueue, SavedRun, RESTARTED_NOTE};
use super::dispatch::BoxFuture;
use super::merge_train::{Seat, TrainSeats};
use super::persistence::TeamPersistence;
use super::pump::{counted_checks_at, CheckoutRoot};
use super::pump::save_workers;
use super::record::{RemoteCheckout, WorkerCheck, WorkerRecord, WorkerStatus};
use super::remote::{checks_hash, environmental_failure, RemoteWorkers};
use super::review::CheckRecorder;
use super::spawn::{
    glob_matches, load_check_commands, load_check_lanes, load_check_paths, load_check_scopes,
    parse_check_commands, CheckLanes, CheckPaths, CheckScope, CheckScopes, MAIN_LANE,
};
use super::{now_key, project_relative, BoardSignal, LiveWorker, TeamRuntime};

#[cfg(test)]
#[path = "remote_testkit.rs"]
pub(super) mod remote_testkit;

#[path = "check_activity.rs"]
pub(super) mod activity;

use activity::{ActivityRun, CheckActivity, CheckRunKind, RunSubject};

/// The in-progress key of a run in the lead checkout (no worker owns it).
const LEAD_KEY: &str = "@lead";

/// The in-progress key of a `lead_run` command in the lead checkout.
const LEAD_RUN_KEY: &str = "@lead-run";

/// The lead's check run snapshot: `<workspace>/.worktrees/check-lead`, one
/// reused detached checkout put on the lead tip for each run, so a merge that
/// moves the lead branch mid-run never touches what the commands see. Never a
/// `pool-<n>` name, so the pool bookkeeping never counts, reuses or trims it.
pub(super) const LEAD_SNAPSHOT_DIR: &str = "check-lead";

/// What the tool says when the project configured no checks.
const NO_CHECKS: &str = "no checks configured: add commands to .coding/checks.toml";

/// What the lead check says when the lead branch already has a run in flight.
const LEAD_CHECK_RUNNING: &str =
    "Mnemo is already running the checks on the lead branch; wait for its notice.";

/// The tip a claimed run checks and the commands it records there.
type RunAt = (String, Vec<String>);

/// The last check run Mnemo finished and recorded for a worker, kept in
/// memory only for the waiter's five-minute check.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub(super) struct RecordedRun {
    /// The tip the run checked.
    pub(super) tip: String,
    /// The commands that passed, a skipped one included.
    pub(super) passed: usize,
    /// The failed outcomes plus the commands that returned no result.
    pub(super) failed: usize,
    /// When the run was recorded, in milliseconds since the epoch; makes a
    /// second run at the same tip a change.
    pub(super) finished_ms: u64,
}

/// The worker ids (or [`LEAD_KEY`]) whose check runs are in progress.
///
/// A worker whose checks run must not merge, take a message, resume or get a
/// routed fix: each would move the checkout or record a verdict under the run.
///
/// It also keeps the machine's line of check runs: a full check run fights
/// every other one for the CPU, so one runs at a time, in arrival order
/// ([`MachineTicket`]).
#[derive(Clone, Debug)]
pub(super) struct CheckRuns {
    ids: Arc<StdMutex<HashMap<String, ClaimState>>>,
    /// Bumped on every [`CheckRuns::cancel`], so a run racing its work against
    /// [`CheckRuns::cancelled_any`] wakes and reads its claim's flag.
    cancels: Arc<watch::Sender<u64>>,
    /// One permit: the local check run that may run its commands. Tokio hands
    /// permits out in request order, which is the arrival order because each
    /// request registers before its run is spawned ([`CheckRuns::enqueue`]).
    machine: Arc<Semaphore>,
    /// The keys of the local runs in line (the running one first, then the
    /// waiting ones), for the position a new request reports.
    queued: Arc<StdMutex<Vec<String>>>,
    /// The runs started for missing checks that may still join a merge train
    /// ([`super::merge_train`]), in the order they joined the line.
    pub(super) train: TrainSeats,
    /// The local worker runs in line, saved so a restart queues them again
    /// ([`super::check_queue`]).
    pub(super) saved: SavedQueue,
    /// What the line's runs are doing, for the Checks view (memory only).
    pub(super) activity: CheckActivity,
    /// The tip and the commands each claimed worker run records, so a lead
    /// call queued behind the run ([`super::merge::QueuedCalls`]) knows the
    /// run is for the tip it waits on.
    runs_at: Arc<StdMutex<HashMap<String, RunAt>>>,
    /// The last check run Mnemo finished and recorded per worker, for the
    /// waiter's five-minute check (memory only).
    recorded: Arc<StdMutex<HashMap<String, RecordedRun>>>,
    /// Woken whenever a claim is released, so a queued lead call runs as soon
    /// as the run ends.
    released: Arc<tokio::sync::Notify>,
    /// A lead check a merge asked for while another one was running
    /// ([`TeamRuntime::start_integration_check`]): the running run starts it
    /// once it has ticked what it covered, so a plan it already ticked is
    /// never checked twice. At most one is pending.
    pub(super) lead_check_pending: Arc<std::sync::atomic::AtomicBool>,
    /// Tests only: the next spawned worker run panics at its start.
    #[cfg(test)]
    pub(super) panic_next: Arc<std::sync::atomic::AtomicBool>,
}

impl Default for CheckRuns {
    fn default() -> Self {
        Self {
            ids: Arc::default(),
            cancels: Arc::new(watch::channel(0).0),
            machine: Arc::new(Semaphore::new(1)),
            queued: Arc::default(),
            train: TrainSeats::default(),
            saved: SavedQueue::default(),
            activity: CheckActivity::default(),
            runs_at: Arc::default(),
            recorded: Arc::default(),
            released: Arc::default(),
            lead_check_pending: Arc::default(),
            #[cfg(test)]
            panic_next: Arc::default(),
        }
    }
}

impl CheckRuns {
    /// The signal a released claim sends.
    pub(super) fn released(&self) -> Arc<tokio::sync::Notify> {
        self.released.clone()
    }

    /// Note the tip `key`'s claimed run checks and the commands it records
    /// there; forgotten with the claim.
    pub(super) fn note_run(&self, key: &str, tip: &str, commands: &[String]) {
        self.runs_at
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.to_string(), (tip.to_string(), commands.to_vec()));
    }

    /// The tip and the commands `key`'s run in progress records, when known.
    pub(super) fn run_at(&self, key: &str) -> Option<(String, Vec<String>)> {
        if !self.is_active(key) {
            return None;
        }
        self.runs_at
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .cloned()
    }

    /// Note the last check run Mnemo finished and recorded for `worker_id`.
    pub(super) fn note_recorded(&self, worker_id: &str, tip: &str, report: &RunReport) {
        let passed = report.outcomes.iter().filter(|outcome| outcome.passed).count();
        let failed = report.outcomes.len() - passed + report.missing.len();
        self.recorded
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                worker_id.to_string(),
                RecordedRun {
                    tip: tip.to_string(),
                    passed,
                    failed,
                    finished_ms: phase3::now_ms() as u64,
                },
            );
    }

    /// The last check run Mnemo finished and recorded for `worker_id`, if any.
    pub(super) fn last_recorded(&self, worker_id: &str) -> Option<RecordedRun> {
        self.recorded
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(worker_id)
            .cloned()
    }

    /// The check runs of a team whose line is saved under `state_dir` and
    /// frozen once `closed` (the ledger's shutdown flag) is set.
    pub(super) fn saved_under(
        state_dir: &Path,
        closed: Arc<std::sync::atomic::AtomicBool>,
    ) -> Self {
        Self {
            saved: SavedQueue::new(state_dir, closed),
            ..Self::default()
        }
    }

    /// Save a local worker run that just took its place in line.
    pub(super) fn remember(&self, worker_id: &str, tip: &str, train: bool) {
        self.saved.push(SavedRun {
            worker_id: worker_id.to_string(),
            tip: tip.to_string(),
            train,
            running: false,
        });
    }

    /// Mark a restored run that was cut off mid-run: its notice says it
    /// restarted.
    pub(super) fn mark_restarted(&self, key: &str) {
        if let Some(state) = self
            .ids
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(key)
        {
            state.restarted = true;
        }
    }

    /// Whether `key`'s run restarted after Mnemo restarted.
    pub(super) fn was_restarted(&self, key: &str) -> bool {
        self.ids
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .is_some_and(|state| state.restarted)
    }

    /// Cancel every run in progress: the team is shutting down, and its saved
    /// line (frozen by now) brings them back on the next start.
    pub(super) fn cancel_all(&self) {
        let keys: Vec<String> = self
            .ids
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
            .cloned()
            .collect();
        for key in keys {
            self.cancel(&key);
        }
    }
    /// The keys of the local runs in line, the running one first. Tests only.
    #[cfg(test)]
    pub(super) fn queued_for_test(&self) -> Vec<String> {
        self.queued
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Put `key`'s run in the machine's line and say how many local runs are
    /// ahead of it. Synchronous on purpose: the request registers its place
    /// with the semaphore before it spawns the run, so the order the
    /// background tasks happen to start in cannot reorder the line.
    pub(super) fn enqueue(&self, key: &str) -> (MachineTicket, usize) {
        let mut permit: PendingPermit = Box::pin(self.machine.clone().acquire_owned());
        // One poll registers the request in the semaphore's FIFO (or takes the
        // free permit at once); the run awaits the same future later, which
        // replaces this no-op waker with its own.
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        let state = match permit.as_mut().poll(&mut context) {
            std::task::Poll::Ready(Ok(held)) => TicketPermit::Held { _permit: held },
            std::task::Poll::Ready(Err(_)) => TicketPermit::Closed,
            std::task::Poll::Pending => TicketPermit::Pending(permit),
        };
        let ahead = {
            let mut queued = self.queued.lock().unwrap_or_else(|e| e.into_inner());
            let ahead = queued.len();
            queued.push(key.to_string());
            ahead
        };
        self.activity.queued(key);
        (
            MachineTicket {
                runs: self.clone(),
                key: key.to_string(),
                permit: state,
                slot: None,
                waited: None,
                in_line: false,
            },
            ahead,
        )
    }

    /// Whether `key`'s run is in progress.
    pub(super) fn is_active(&self, key: &str) -> bool {
        self.ids
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(key)
    }

    /// The refusal for a worker whose run is in progress: `queued behind N`
    /// while local runs are ahead of it, `waiting for the machine's check-run
    /// lock` once it found that lock held (by another Mnemo), and `running`
    /// otherwise: its turn came, or it is first in line and about to take it
    /// (it then waits only for heavy slots, which the run itself reports).
    pub(super) fn busy_error(&self, worker_id: &str) -> String {
        let (running, lock_wait) = self
            .ids
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(worker_id)
            .map_or((true, false), |state| (state.running, state.lock_wait));
        let position = self
            .queued
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .position(|key| key == worker_id);
        match position {
            Some(ahead) if !running && (ahead > 0 || lock_wait) => queued_error(worker_id, ahead),
            _ => check_run_error(worker_id),
        }
    }

    /// Mark `key`'s run as running: its turn on the machine came (or a merge
    /// train took it), so a stop cancels it rather than dropping it from line.
    pub(super) fn mark_running(&self, key: &str) {
        if let Some(state) = self
            .ids
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(key)
        {
            state.running = true;
        }
        self.saved.mark_running(key);
    }

    /// Mark `key`'s run as waiting for the machine-wide check-run lock.
    fn mark_lock_wait(&self, key: &str) {
        if let Some(state) = self
            .ids
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(key)
        {
            state.lock_wait = true;
        }
    }

    /// Whether `key`'s run was cancelled ([`CheckRuns::cancel`]).
    pub(super) fn is_cancelled(&self, key: &str) -> bool {
        self.ids
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .is_some_and(|state| state.cancelled)
    }

    /// Resolve once any of `keys`' runs is cancelled; never otherwise. A run
    /// races its work against this, so a cancel drops the work (and with it a
    /// running command's process tree) at its next await.
    pub(super) async fn cancelled_any(&self, keys: &[String]) {
        // Subscribe before reading the flags, so a cancel between the read
        // and the wait still wakes this.
        let mut bumps = self.cancels.subscribe();
        loop {
            if keys.iter().any(|key| self.is_cancelled(key)) {
                return;
            }
            if bumps.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    }

    /// Drop `worker_id`'s check run (plan f8088ffd step 25). A seat still
    /// waiting for a merge train leaves the line at once; any other run is
    /// flagged, and its task stops at its next await: a running command's
    /// process tree is killed, nothing is recorded, and its place in line, the
    /// machine's check-run lock and its claim are freed. `None` when the
    /// worker has no run in progress.
    pub(super) fn cancel(&self, worker_id: &str) -> Option<CheckRunDrop> {
        // Dropped outside every lock: the seat's claim takes `ids` as it goes.
        if let Some(seat) = self.train.take_worker(worker_id) {
            drop(seat);
            return Some(CheckRunDrop::Queued);
        }
        let dropped = {
            let mut ids = self.ids.lock().unwrap_or_else(|e| e.into_inner());
            let state = ids.get_mut(worker_id)?;
            state.cancelled = true;
            if state.running {
                CheckRunDrop::Running
            } else {
                CheckRunDrop::Queued
            }
        };
        self.cancels.send_modify(|bumps| *bumps = bumps.wrapping_add(1));
        Some(dropped)
    }

    /// Hold a worker's run for the rest of the test. Tests only: production
    /// claims through [`CheckRuns::claim`], which releases on drop.
    #[cfg(test)]
    pub(super) fn hold_for_test(&self, key: &str) -> bool {
        self.ids
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.to_string(), ClaimState::default())
            .is_none()
    }

    /// Claim `key`, or `None` when its run is already in progress.
    pub(super) fn claim(&self, key: &str) -> Option<CheckRunGuard> {
        let mut ids = self.ids.lock().unwrap_or_else(|e| e.into_inner());
        if ids.contains_key(key) {
            return None;
        }
        ids.insert(key.to_string(), ClaimState::default());
        Some(CheckRunGuard {
            runs: self.clone(),
            key: key.to_string(),
        })
    }
}

/// Where one claimed run stands.
#[derive(Clone, Copy, Debug, Default)]
struct ClaimState {
    /// Its commands have their turn on the machine (or a merge train took it).
    running: bool,
    /// A stop cancelled it: it ends without recording anything.
    cancelled: bool,
    /// It was running when Mnemo stopped and starts over after the restart.
    restarted: bool,
    /// It found the machine-wide check-run lock held and waits for it.
    lock_wait: bool,
}

/// What [`CheckRuns::cancel`] did to a stopped worker's check run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CheckRunDrop {
    /// The run still waited in line; it left the line without running.
    Queued,
    /// The run had its turn; its commands were killed.
    Running,
}

impl CheckRunDrop {
    /// The line a stop answer adds.
    pub(super) fn stop_line(self) -> &'static str {
        match self {
            CheckRunDrop::Queued => {
                "Mnemo dropped its queued check run; nothing ran or was recorded."
            }
            CheckRunDrop::Running => {
                "Mnemo cancelled its running check run; nothing was recorded, and the next check run starts now."
            }
        }
    }
}

/// The claim one running check run holds; dropping it frees the worker.
pub(super) struct CheckRunGuard {
    runs: CheckRuns,
    key: String,
}

impl Drop for CheckRunGuard {
    fn drop(&mut self) {
        // Out of the saved line first: once the claim goes, a new run of the
        // same worker may save its own entry.
        self.runs.saved.remove(&self.key);
        self.runs
            .runs_at
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.key);
        self.runs
            .ids
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.key);
        self.runs.released.notify_waiters();
    }
}

/// The semaphore request a queued run awaits.
type PendingPermit =
    std::pin::Pin<Box<dyn Future<Output = Result<OwnedSemaphorePermit, AcquireError>> + Send>>;

/// Where a ticket's local permit stands.
enum TicketPermit {
    /// In line behind another local run.
    Pending(PendingPermit),
    /// This run's turn within this process; the permit returns on drop.
    Held { _permit: OwnedSemaphorePermit },
    /// The semaphore closed (never in production): the run goes unqueued.
    Closed,
}

/// One check run's place in the machine's line: the local permit, then the
/// machine-wide one-slot lock under `<config dir>/run/check-run`, so two Mnemo
/// instances also run one at a time. Dropping it (the run recorded its report,
/// stopped or panicked) leaves the line and frees both.
pub(super) struct MachineTicket {
    runs: CheckRuns,
    key: String,
    permit: TicketPermit,
    /// The machine-wide check-run lock, once taken. Never read: holding it is
    /// the point.
    slot: Option<SlotGuard>,
    /// How long [`MachineTicket::wait`] waited, once it has: a second call
    /// returns it without waiting again.
    waited: Option<Duration>,
    /// Whether the turn came only after a wait in line: behind another local
    /// run, or for the machine-wide lock.
    in_line: bool,
}

impl MachineTicket {
    /// Wait for this run's turn: the local permit, then the machine-wide lock.
    /// Returns how long it waited. A crashed holder of the machine-wide lock
    /// releases it on exit; an unusable lock directory runs unqueued.
    /// A ticket that already has its turn returns the wait it took.
    pub(super) async fn wait(&mut self, config_dir: &Path) -> Duration {
        if let Some(waited) = self.waited {
            return waited;
        }
        let started = Instant::now();
        let mut in_line = false;
        let granted = match &mut self.permit {
            TicketPermit::Pending(permit) => {
                in_line = true;
                Some(permit.await)
            }
            TicketPermit::Held { .. } | TicketPermit::Closed => None,
        };
        match granted {
            Some(Ok(held)) => self.permit = TicketPermit::Held { _permit: held },
            Some(Err(_)) => self.permit = TicketPermit::Closed,
            None => {}
        }
        let mut busy = false;
        let (runs, key) = (self.runs.clone(), self.key.clone());
        let slot = HeavySlots::new(check_run_lock_dir(config_dir), 1)
            .acquire(|_| {
                busy = true;
                runs.mark_lock_wait(&key);
            })
            .await;
        self.slot = Some(slot);
        self.runs.mark_running(&self.key);
        self.in_line = in_line || busy;
        let waited = started.elapsed();
        self.waited = Some(waited);
        waited
    }

    /// Whether this run got its turn only after waiting in line: the moment
    /// the machine's check run freed for it, when a merge train may form.
    pub(super) fn waited_in_line(&self) -> bool {
        self.in_line
    }

    /// Forget the wait, so the runs that follow under the same turn (a merge
    /// train's single runs) do not report it again.
    pub(super) fn forget_wait(&mut self) {
        if self.waited.is_some() {
            self.waited = Some(Duration::ZERO);
        }
    }
}

impl Drop for MachineTicket {
    fn drop(&mut self) {
        let mut queued = self.runs.queued.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(index) = queued.iter().position(|key| key == &self.key) {
            queued.remove(index);
        }
        drop(queued);
        self.runs.activity.left_queue(&self.key);
    }
}

/// The machine-wide check-run lock directory: `<config dir>/run/check-run`.
pub(super) fn check_run_lock_dir(config_dir: &Path) -> PathBuf {
    config_dir.join("run").join("check-run")
}

/// The clause a start answer adds when local runs are ahead in line.
fn queue_clause(ahead: usize) -> String {
    if ahead == 0 {
        String::new()
    } else {
        format!(", queued behind {ahead} check run(s)")
    }
}

/// Add the machine wait to a finished notice when it was long enough to
/// matter: right after the `header` line when the text has one, first
/// otherwise.
fn with_wait_note(text: String, header: Option<&str>, waited: Duration) -> String {
    if waited < REPORT_WAIT_AFTER {
        return text;
    }
    let note = format!(
        "Mnemo waited {} for the machine's check run.",
        human_duration(waited)
    );
    if let Some(header) = header {
        if let Some(rest) = text.strip_prefix(header).and_then(|rest| rest.strip_prefix('\n')) {
            return format!("{header}\n{note}\n{rest}");
        }
    }
    format!("{note}\n{text}")
}

/// Put `note` on the line right after `header`, or first when the text does
/// not open with it.
fn with_note_after(text: String, header: &str, note: &str) -> String {
    match text.strip_prefix(header).and_then(|rest| rest.strip_prefix('\n')) {
        Some(rest) => format!("{header}\n{note}\n{rest}"),
        None => format!("{note}\n{text}"),
    }
}

/// The `[lead_run]` table of `.coding/checks.toml`.
#[derive(serde::Deserialize)]
struct LeadRunConfig {
    lead_run: Option<LeadRunTable>,
}

/// `[lead_run] commands`: exact commands the lead may run with `lead_run`
/// beyond the check commands.
#[derive(serde::Deserialize)]
struct LeadRunTable {
    commands: Vec<String>,
}

/// Load `[lead_run] commands` from the lead's `.coding/checks.toml`: exact
/// commands the lead may run with `lead_run` beyond the check commands. A
/// missing file or table gives an empty list; every invalid entry is dropped
/// with a line on stderr, like [`parse_check_commands`].
pub(super) fn load_lead_run_commands(workspace_root: &Path) -> Vec<String> {
    let Some(text) = std::fs::read_to_string(workspace_root.join(".coding/checks.toml")).ok()
    else {
        return Vec::new();
    };
    let config: LeadRunConfig = match toml::from_str(&text) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("Mnemo2: ignoring [lead_run] commands: {error}");
            return Vec::new();
        }
    };
    let commands = config.lead_run.map(|table| table.commands).unwrap_or_default();
    commands
        .into_iter()
        .filter_map(|command| match validated_check_command(&command) {
            Some(valid) => Some(valid.to_string()),
            None => {
                eprintln!("Mnemo2: ignoring invalid lead_run command {command:?}");
                None
            }
        })
        .collect()
}

/// The heavy slots one full check run may use: every slot but one, so a
/// worker's or a proof's own command always finds a free slot while the run
/// goes on (a one-slot machine keeps its one slot).
fn check_run_heavy_slots(heavy_commands: usize) -> usize {
    heavy_commands.saturating_sub(1).max(1)
}

/// The Checks view's note on a run a stop cancelled (plan f8088ffd step 25):
/// `cancelled: <worker(s)> was stopped`.
pub(super) fn cancelled_reason(stopped: &[String]) -> String {
    format!("cancelled: {} was stopped", stopped.join(", "))
}

/// The refusal every entry point that would move or judge a worker's checkout
/// returns while Mnemo runs its checks.
pub(super) fn check_run_error(worker_id: &str) -> String {
    format!("Mnemo is running the checks for {worker_id}; wait for its notice.")
}

/// The refusal while `worker_id`'s run waits in line with `ahead` local runs
/// before it (none: it waits for the machine-wide lock, which another Mnemo
/// instance may hold).
fn queued_error(worker_id: &str, ahead: usize) -> String {
    let place = if ahead == 0 {
        "waiting for the machine's check-run lock".to_string()
    } else {
        format!("queued behind {ahead} check run(s)")
    };
    format!("Mnemo has queued the checks for {worker_id}, {place}; wait for its notice.")
}

/// The refusal for a checkout with uncommitted changes: Mnemo checks only a
/// committed tip.
fn dirty_error(worker_id: &str) -> String {
    format!(
        "{worker_id}'s checkout has uncommitted changes; Mnemo checks only a committed tip. Commit or discard them first."
    )
}

/// Whether `error` is one of the dirty refusals a check run gives: the hub
/// checkout of a local worker, or the node checkout of a remote one.
fn is_dirty_refusal(error: &str, worker_id: &str) -> bool {
    error == dirty_error(worker_id)
        || error.starts_with(&format!(
            "worker '{worker_id}' has uncommitted changes on host '"
        ))
}

/// What a command that exited 0 but changed files is reported with.
const CHANGED_FILES: &str = ", but it changed the checkout's files, so it does not count. Commit or discard the change, or fix the command.";

/// One command's outcome as the run reports and records it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CommandOutcome {
    /// The exact allow-listed command.
    pub(super) command: String,
    /// Whether it exited 0.
    pub(super) passed: bool,
    /// The block's headline inside the parentheses: `exit 0, 1.2s`.
    pub(super) headline: String,
    /// The failing lines `run_checks` extracted, one per line; empty on a pass.
    failing: String,
    /// The command exited 0 but the pump's counting rule rejected it (it
    /// changed the checkout's files), so it is recorded as failed.
    changed_files: bool,
    /// The command was not run: the change is documentation-only or no changed
    /// file matches its paths. It is
    /// recorded as passed, with [`SKIPPED_DOCS_ONLY`] as its detail.
    pub(super) skipped: bool,
    /// The tests this `cargo test` command failed on that then passed on one
    /// rerun of just those tests ([`rerun_failed_tests`]); empty when none did.
    /// Such a command is recorded as passed, with [`flake_phrase`] as its
    /// detail, and every name gets a `Flaky test: <name>` backlog item.
    flaky: Vec<String>,
    /// The rerun's own `run_checks` block, appended to the detail of a flaked
    /// command so the pass carries the evidence it stood on.
    rerun_output: String,
    /// A failing command's output (both streams, without libtest's passing and
    /// ignored test lines, at most
    /// [`mnemo::tool::agent::run_checks::FULL_OUTPUT_TAIL_BYTES`]), which the
    /// flake rerun reads its test names and counts from. `None` when the tool
    /// gave none, or when that output was longer and its head was cut: then
    /// failing names may be lost, and nothing is rerun.
    full_output: Option<String>,
}

/// The detail of a command skipped for a documentation-only change.
const SKIPPED_DOCS_ONLY: &str = "skipped: documentation-only change (no code changed)";

/// The detail of a command skipped because no changed file matches its `[paths]`.
const SKIPPED_NO_PATH: &str = "skipped: no changed file matches its paths";

/// A skipped command's outcome: recorded as passed, with `reason` as its detail.
fn skipped_outcome(command: &str, reason: &str) -> CommandOutcome {
    CommandOutcome {
        command: command.to_string(),
        passed: true,
        headline: reason.to_string(),
        failing: String::new(),
        changed_files: false,
        skipped: true,
        flaky: Vec::new(),
        rerun_output: String::new(),
        full_output: None,
    }
}

/// The report of a run that ran nothing: every command skipped for `reasons`.
pub(super) fn skipped_report(
    commands: &[String],
    reasons: &[Option<&'static str>],
    notes: Vec<String>,
) -> RunReport {
    RunReport {
        outcomes: commands
            .iter()
            .zip(reasons)
            .map(|(command, reason)| skipped_outcome(command, reason.unwrap_or(SKIPPED_DOCS_ONLY)))
            .collect(),
        missing: Vec::new(),
        notes,
    }
}

/// The files a worker diff at `tip` changes, against the merge-base of the lead
/// HEAD and `tip` (the base the review lane uses). `None` on any git error:
/// then nothing is skipped.
pub(super) async fn worker_changes(git: &dyn mnemo::project::git_seam::Git, root: &Path, tip: &str) -> Option<Vec<ChangedPath>> {
    let base = git.merge_base(root, "HEAD", tip).await.ok()??;
    phase3::changed_paths(git, root, &base, tip).await.ok()
}

/// Per command, why it is skipped for a worker whose diff is `changes`
/// (`None`: it runs). A command with a `[paths]` entry is skipped when no
/// changed path (a rename counts both sides) matches its globs. A Markdown-only
/// diff runs a command whose globs claim a changed path, and skips every other
/// command as documentation-only — including a command without an entry: the
/// crates embed `mnemo2/plugin/**` and `.coding/skills/**` Markdown that their
/// tests guard. Everything runs when the diff is unknown or empty, when
/// `.coding/checks.toml` changed, or when a non-Markdown path matches no
/// command's globs at all.
pub(super) fn skip_reasons(
    commands: &[String],
    paths: &CheckPaths,
    changes: Option<&[ChangedPath]>,
) -> Vec<Option<&'static str>> {
    let everything = vec![None; commands.len()];
    let Some(changes) = changes.filter(|changes| !changes.is_empty()) else {
        return everything;
    };
    let sides = |change: &ChangedPath| {
        std::iter::once(change.path.clone())
            .chain(change.old_path.clone())
            .collect::<Vec<_>>()
    };
    let matches = |globs: &[glob::Pattern], change: &ChangedPath| {
        sides(change)
            .iter()
            .any(|path| globs.iter().any(|glob| glob_matches(glob, path)))
    };
    if changes.iter().all(ChangedPath::is_markdown_only) {
        if paths.is_empty() {
            return vec![Some(SKIPPED_DOCS_ONLY); commands.len()];
        }
        return commands
            .iter()
            .map(|command| {
                let matched = paths
                    .globs_for(command)
                    .is_some_and(|globs| changes.iter().any(|change| matches(globs, change)));
                (!matched).then_some(SKIPPED_DOCS_ONLY)
            })
            .collect();
    }
    if paths.is_empty() {
        return everything;
    }
    let touches_config = changes
        .iter()
        .any(|change| sides(change).iter().any(|path| path == ".coding/checks.toml"));
    let unknown = changes.iter().any(|change| {
        !change.is_markdown_only() && !sides(change).iter().any(|path| paths.any_matches(path))
    });
    if touches_config || unknown {
        return everything;
    }
    commands
        .iter()
        .map(|command| {
            let globs = paths.globs_for(command)?;
            let matched = changes.iter().any(|change| matches(globs, change));
            (!matched).then_some(SKIPPED_NO_PATH)
        })
        .collect()
}

/// The command list a worker tip is checked with, and the note its notice
/// carries about the branch's own `.coding/checks.toml` (plan f8088ffd step 15).
pub(super) struct BranchChecks {
    /// The lead's commands in the lead's order, then each command only the
    /// branch lists, in the branch's order.
    pub(super) commands: Vec<String>,
    /// Why the branch's list was ignored, when it was.
    pub(super) note: Option<String>,
}

/// The worker-scope commands of the lead's `.coding/checks.toml`: what a
/// worker session's own `run_checks` tool may run and record.
pub(super) fn worker_scope_commands(workspace_root: &Path) -> Arc<Vec<String>> {
    Arc::new(scoped(
        &load_check_commands(workspace_root),
        &load_check_scopes(workspace_root),
        CheckAudience::Worker,
    ))
}

/// The lead-scope commands of the lead's `.coding/checks.toml`: what a lead
/// check runs, and whether the close gate's lead check applies at all (plan
/// 46d0c91a).
pub(crate) fn lead_check_commands(workspace_root: &Path) -> Vec<String> {
    scoped(
        &load_check_commands(workspace_root),
        &load_check_scopes(workspace_root),
        CheckAudience::Lead,
    )
}

/// Who a command list is for:[`scoped`] keeps the commands of its scopes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CheckAudience {
    /// A worker run, merge train, missing-check run or merge gate.
    Worker,
    /// The lead check: worker and lead scope.
    Lead,
    /// The lead check with `on_request`: every command.
    LeadOnRequest,
}

/// `commands` filtered to what `audience` runs, in their order. Worker keeps
/// worker scope, Lead adds lead scope, LeadOnRequest keeps everything.
pub(super) fn scoped(
    commands: &[String],
    scopes: &CheckScopes,
    audience: CheckAudience,
) -> Vec<String> {
    commands
        .iter()
        .filter(|command| match scopes.scope_of(command) {
            CheckScope::Worker => true,
            CheckScope::Lead => audience != CheckAudience::Worker,
            CheckScope::OnRequest => audience == CheckAudience::LeadOnRequest,
        })
        .cloned()
        .collect()
}

/// The commands a worker's `tip` is checked with: the lead's worker-scope
/// list plus every command present only in the tip's `.coding/checks.toml`,
/// read through the git seam from `checkout` (the worker's checkout, or a
/// remote worker's hub shadow). A branch can only add: a command it removed
/// still runs, and `[paths]` and `[scope]` always come from the lead (a
/// command the lead scopes to lead or on_request stays out even when the
/// branch lists it; a command only the branch lists is a worker check). A
/// malformed or unreadable branch file is ignored with a note; a tip without
/// the file adds nothing.
pub(super) async fn branch_checks(
    git: &dyn mnemo::project::git_seam::Git,
    lead_root: &Path,
    checkout: &Path,
    tip: &str,
) -> BranchChecks {
    let lead = load_check_commands(lead_root);
    let mut commands = scoped(&lead, &load_check_scopes(lead_root), CheckAudience::Worker);
    let spec = format!("{tip}:.coding/checks.toml");
    let note = match git.run(checkout, &["show", &spec]).await {
        Ok(output) if output.status.success() => {
            match parse_check_commands(&String::from_utf8_lossy(&output.stdout)) {
                Ok(branch) => {
                    for command in branch {
                        if !lead.contains(&command) && !commands.contains(&command) {
                            commands.push(command);
                        }
                    }
                    None
                }
                Err(reason) => Some(format!(
                    "The branch's .coding/checks.toml at {} is malformed ({}); it was ignored and the lead's commands ran.",
                    short(tip),
                    reason.trim()
                )),
            }
        }
        // The tip has no such file: the branch adds nothing. (The fake git
        // reports that exit as a `Failed` error.)
        Ok(_) | Err(mnemo::project::git_seam::GitError::Failed { .. }) => None,
        Err(error) => Some(format!(
            "Mnemo could not read the branch's .coding/checks.toml at {}: {error}; the lead's commands ran.",
            short(tip)
        )),
    };
    BranchChecks { commands, note }
}

/// The first of `commands` without a passed check on `tip`: what keeps a
/// merge (or a review's missing-check run) waiting.
pub(super) fn first_unpassed<'a>(
    commands: &'a [String],
    checks: &[WorkerCheck],
    tip: &str,
) -> Option<&'a String> {
    commands.iter().find(|command| {
        !checks
            .iter()
            .any(|check| &check.name == *command && check.status == "passed" && check.tip == tip)
    })
}

/// The notes a run's notice carries about its `[paths]` table.
pub(super) fn path_notes(paths: &CheckPaths) -> Vec<String> {
    paths
        .malformed
        .iter()
        .map(|reason| {
            format!("The [paths] table of .coding/checks.toml is malformed ({reason}); it was ignored and every command ran.")
        })
        .collect()
}

/// The notes a local run's notice carries about its `[lanes]` table.
pub(super) fn lane_notes(lanes: &CheckLanes) -> Vec<String> {
    lanes
        .malformed
        .iter()
        .map(|reason| {
            format!("The [lanes] table of .coding/checks.toml is malformed ({reason}); it was ignored and the commands ran one after another.")
        })
        .collect()
}

/// The lane of each of `commands`, from the lead's `[lanes]` table. A command
/// the lead's own list does not have (one only the branch adds) runs in the
/// main lane, and so does every command when the table is malformed.
pub(super) fn command_lanes(workspace_root: &Path, commands: &[String]) -> Vec<String> {
    let lanes = load_check_lanes(workspace_root);
    let lead = load_check_commands(workspace_root);
    commands
        .iter()
        .map(|command| {
            if lead.contains(command) {
                lanes.lane_of(command).to_string()
            } else {
                MAIN_LANE.to_string()
            }
        })
        .collect()
}

const ON_REQUEST_WITH_WORKER: &str = "on_request applies only to the lead check; omit worker_id.";

/// The notes a lead check's notice carries about scope: a malformed `[scope]`
/// table, and the on_request commands left out (one line).
pub(super) fn scope_notes(scopes: &CheckScopes) -> Vec<String> {
    scopes
        .malformed
        .iter()
        .map(|reason| {
            format!("The [scope] table of .coding/checks.toml is malformed ({reason}); it was ignored and every command ran as a worker check.")
        })
        .collect()
}

fn lead_scope_notes(all: &[String], run: &[String], scopes: &CheckScopes) -> Vec<String> {
    let mut notes = scope_notes(scopes);
    let left_out: Vec<&str> = all
        .iter()
        .filter(|command| !run.contains(command) && scopes.scope_of(command) == CheckScope::OnRequest)
        .map(String::as_str)
        .collect();
    if !left_out.is_empty() {
        notes.push(format!("Not run (on request only): {}", left_out.join(", ")));
    }
    notes
}

/// The commands that still run, given `reasons`.
pub(super) fn commands_to_run(commands: &[String], reasons: &[Option<&'static str>]) -> Vec<String> {
    commands
        .iter()
        .zip(reasons)
        .filter(|(_, reason)| reason.is_none())
        .map(|(command, _)| command.clone())
        .collect()
}

/// The run's report with the skipped commands put back in their place, each
/// recorded as passed with its reason.
pub(super) fn with_skipped(
    commands: &[String],
    reasons: &[Option<&'static str>],
    mut report: RunReport,
    notes: Vec<String>,
) -> RunReport {
    let mut ran = std::mem::take(&mut report.outcomes);
    let mut outcomes = Vec::new();
    for (command, reason) in commands.iter().zip(reasons) {
        match reason {
            Some(reason) => outcomes.push(skipped_outcome(command, reason)),
            None => {
                if let Some(index) = ran.iter().position(|outcome| &outcome.command == command) {
                    outcomes.push(ran.remove(index));
                }
            }
        }
    }
    report.outcomes = outcomes;
    report.notes = notes;
    report
}

/// Whether `command` is a `cargo test` command: the only kind whose named
/// failing tests a rerun can re-address with libtest's `-- --exact` filters.
fn is_cargo_test(command: &str) -> bool {
    let command = command.trim();
    command == "cargo test" || command.starts_with("cargo test ")
}

/// Whether `command` is one a rerun may vouch for: a `cargo test` command with
/// `--no-fail-fast`. Without it cargo stops at the first failing test binary, so
/// tests of later binaries never ran and a passing filtered rerun would hide
/// them.
fn is_rerunnable_command(command: &str) -> bool {
    is_cargo_test(command) && command.split_whitespace().any(|word| word == "--no-fail-fast")
}

/// Whether `name` is a plain Rust test path (`a_test`, `module::a_test`): the
/// only shape that may be typed into a rerun command.
fn is_valid_test_name(name: &str) -> bool {
    !name.is_empty()
        && name.split("::").all(|part| {
            let mut chars = part.chars();
            chars
                .next()
                .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
                && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
}

/// The sum of the `N failed` counts of the `test result: FAILED` lines in
/// `text`; `None` when it has no such line.
fn failed_count_sum(text: &str) -> Option<usize> {
    let mut sum: Option<usize> = None;
    for line in text.lines() {
        let line = line.trim();
        if !line.starts_with("test result: FAILED") {
            continue;
        }
        let count = line.split(';').find_map(|part| {
            let words: Vec<&str> = part.split_whitespace().collect();
            match words.as_slice() {
                [.., count, "failed"] => count.parse::<usize>().ok(),
                _ => None,
            }
        });
        sum = Some(sum.unwrap_or(0) + count.unwrap_or(0));
    }
    sum
}

/// Whether the rerun's `tests` summary shows exactly `names` ran, all ok.
fn rerun_ran_exactly(tests: Option<&Value>, names: &[String]) -> bool {
    let Some(tests) = tests else {
        return false;
    };
    let count = |key: &str| tests.get(key).and_then(Value::as_u64);
    let ok: Vec<&str> = tests
        .get("ok")
        .and_then(Value::as_array)
        .map(|names| names.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    count("passed") == Some(names.len() as u64)
        && count("failed") == Some(0)
        && ok.len() == names.len()
        && names.iter().all(|name| ok.contains(&name.as_str()))
}

/// The failing test names a `cargo test` block names: its `test <path> ...
/// FAILED` lines and the indented names under its `failures:` list, in the
/// order they appear, each name once.
fn failing_test_names(text: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let mut in_failures = false;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed == "failures:" {
            in_failures = true;
            continue;
        }
        let candidate = if in_failures {
            if trimmed.is_empty() || !line.starts_with(char::is_whitespace) {
                in_failures = false;
                None
            } else {
                Some(trimmed)
            }
        } else {
            trimmed
                .strip_prefix("test ")
                .and_then(|rest| rest.strip_suffix("... FAILED"))
                .map(str::trim_end)
        };
        let Some(candidate) = candidate else {
            continue;
        };
        // A libtest test name never carries whitespace; that also keeps the
        // `failures:` list's own footer lines out.
        if candidate.is_empty() || candidate.chars().any(char::is_whitespace) {
            continue;
        }
        if !names.iter().any(|name| name == candidate) {
            names.push(candidate.to_string());
        }
    }
    names
}

/// The headline a failing command's notice carries when its tests are known:
/// how many failed and which, up to five names then a count of the rest. It
/// replaces cargo's own target summary (`1 target failed:`), which names the
/// crate to rerun rather than the test to fix (plan 9d256baa step 1).
fn failed_tests_headline(names: &[String]) -> String {
    /// The names a headline lists before it counts the rest.
    const SHOWN: usize = 5;
    let count = names.len();
    let noun = if count == 1 { "test" } else { "tests" };
    let shown: Vec<&str> = names.iter().take(SHOWN).map(String::as_str).collect();
    let more = count - shown.len();
    let rest = if more > 0 {
        format!(", and {more} more")
    } else {
        String::new()
    };
    format!("{count} {noun} failed: {}{rest}", shown.join(", "))
}

/// The most failure lines a rebuilt excerpt carries.
const MAX_EXCERPT_LINES: usize = 15;

/// The failure lines of a failing `cargo test` command's full output: each
/// failing test's `test <name> ... FAILED` line, its `---- <name> stdout ----`
/// header and the panic message under it, then its name under `failures:`.
///
/// The check tool extracts the same lines for the FAIL block it prints, but
/// what it extracted is not always what the lead needs: the FactoryGame lead's
/// failing notice carried cargo's `error: 1 target failed:` block alone — not
/// one test name and no panic — because the block's excerpt came from stderr.
/// The tool's `output_tail` holds the whole output minus libtest's passing and
/// ignored test lines, so the lines are rebuilt from it when the block named
/// none (plan 9d256baa step 1).
fn failure_excerpt(tail: &str) -> String {
    let lines: Vec<&str> = tail.lines().collect();
    let mut kept: Vec<&str> = Vec::new();
    let mut in_failures = false;
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        let trimmed = line.trim_start();
        let failing_test = trimmed.starts_with("test ")
            && trimmed.ends_with("FAILED")
            && !trimmed.starts_with("test result");
        let section = trimmed.starts_with("---- ") && trimmed.ends_with(" ----");
        if trimmed == "failures:" {
            in_failures = true;
            kept.push(line);
        } else if in_failures {
            if trimmed.is_empty() {
                in_failures = false;
            } else if line.starts_with(char::is_whitespace) {
                // A test path never carries whitespace; the footer lines of the
                // `failures:` list always do.
                if !trimmed.chars().any(char::is_whitespace) {
                    kept.push(line);
                }
            } else {
                in_failures = false;
            }
        } else if failing_test || section {
            kept.push(line);
        } else if trimmed.contains("panicked at") {
            kept.push(line);
            // The panic message is the line under the `panicked at` one.
            if let Some(message) = lines.get(index + 1).filter(|line| !line.trim().is_empty()) {
                kept.push(message);
                index += 1;
            }
        }
        index += 1;
    }
    kept.truncate(MAX_EXCERPT_LINES);
    kept.join("\n")
}

/// The failing test names `text` names, keeping only the ones a rerun may type
/// (see [`is_valid_test_name`]).
fn valid_test_names(text: &str) -> Vec<String> {
    failing_test_names(text)
        .into_iter()
        .filter(|name| is_valid_test_name(name))
        .collect()
}

/// Whether `line` is libtest's `running N test(s)` banner: a test binary
/// accepted its arguments and started its tests.
fn is_running_banner(line: &str) -> bool {
    matches!(
        line.split_whitespace().collect::<Vec<_>>().as_slice(),
        ["running", count, "test" | "tests"] if count.parse::<usize>().is_ok()
    )
}

/// Whether `line` is cargo's heading for one test binary it is about to run:
/// `Running <target> (<path>)` or `Doc-tests <crate>`.
fn is_test_binary_heading(line: &str) -> bool {
    let line = line.trim();
    (line.starts_with("Running ") && line.ends_with(')')) || line.starts_with("Doc-tests ")
}

/// Whether a `cargo test` block shows a build or harness failure rather than
/// failing tests. Such a block names no test a rerun could address, and the
/// check fails as it does today.
///
/// - A rustc diagnostic or a failed build (`error[E`, `could not compile`,
///   `linking with`, `failed to run custom build command`) always counts.
/// - An argument-parser line (`error: Unrecognized option`, `error: unexpected
///   argument`, `error: Couldn't parse`) counts only when a test binary
///   rejected its own arguments: the output has no `running N tests` banner
///   at all, or fewer banners than cargo's `Running`/`Doc-tests` headings (a
///   binary that refuses its arguments never prints its banner). When every
///   binary started its tests, the line came from a test's child process
///   (plan e2c09c46: a test spawning a binary with a bad flag) and is that
///   test's output. Counting, not position, decides: the check tool records
///   stderr (cargo's headings, a child's inherited stderr) before stdout
///   (libtest's banners), so the line's place says nothing about its source.
fn is_build_or_harness_error(text: &str) -> bool {
    let build_error = text.lines().any(|line| {
        let line = line.trim_start();
        line.starts_with("error[E")
            || line.starts_with("error: could not compile")
            || line.starts_with("error: linking with")
            || line.starts_with("error: failed to run custom build command")
    });
    let argument_error = text.lines().any(|line| {
        let line = line.trim_start();
        line.starts_with("error: Unrecognized option")
            || line.starts_with("error: unexpected argument")
            || line.starts_with("error: Couldn't parse")
    });
    build_error || (argument_error && a_test_binary_never_started(text))
}

/// Whether some test binary in a `cargo test` output never started its tests:
/// no `running N tests` banner at all, or fewer banners than test binary
/// headings.
fn a_test_binary_never_started(text: &str) -> bool {
    let banners = text.lines().filter(|line| is_running_banner(line)).count();
    let headings = text.lines().filter(|line| is_test_binary_heading(line)).count();
    banners == 0 || banners < headings
}

/// Whether `line` is the test budget's overrun panic: `<name> exceeded the N s
/// test budget` (test_budget.rs).
fn is_budget_overrun_line(line: &str) -> bool {
    line.contains(" exceeded the ") && line.trim_end().ends_with(" s test budget")
}

/// The `names` whose failure is a test-budget overrun: their `---- <name>
/// stdout ----` section in `text` carries the budget's overrun panic. In the
/// order of `names`.
fn budget_overrun_names(text: &str, names: &[String]) -> Vec<String> {
    let mut overran: Vec<&str> = Vec::new();
    let mut section: Option<&str> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(name) = trimmed
            .strip_prefix("---- ")
            .and_then(|rest| rest.strip_suffix(" stdout ----"))
        {
            section = Some(name);
        } else if trimmed == "failures:"
            || trimmed.starts_with("test result:")
            || is_running_banner(trimmed)
        {
            section = None;
        } else if let Some(name) = section.filter(|_| is_budget_overrun_line(trimmed)) {
            overran.push(name);
        }
    }
    names
        .iter()
        .filter(|name| overran.contains(&name.as_str()))
        .cloned()
        .collect()
}

/// The failing tests one rerun may address for a failed `cargo test` command,
/// read from its full output (plan f8088ffd step 21), never from the display
/// excerpt, which is capped at a few diagnostic lines and may have lost names.
/// `None` when no rerun may vouch for the command: there is no complete
/// output, it names no test, a name is not a plain test path, the `test
/// result: FAILED` counts differ from the names (a doctest or another unnamed
/// failure), or it shows a build or harness error.
fn rerun_candidates(outcome: &CommandOutcome) -> Option<Vec<String>> {
    let full = outcome.full_output.as_deref()?;
    let names = failing_test_names(full);
    if names.is_empty()
        || !names.iter().all(|name| is_valid_test_name(name))
        || failed_count_sum(full) != Some(names.len())
        || is_build_or_harness_error(full)
    {
        return None;
    }
    Some(names)
}

/// The headline of a command whose named tests all passed on a rerun.
fn flake_phrase(names: &[String]) -> String {
    format!(
        "flaky: {} failed, then passed on a rerun",
        names.join(", ")
    )
}

/// The longest first-failure excerpt a `Flaky test` backlog idea carries.
const MAX_FLAKE_EXCERPT_CHARS: usize = 1000;

/// What every grouped budget-overrun idea's title says after its count.
const BUDGET_FLAKE_PHRASE: &str = "exceeded the 10 s budget under load and passed on a rerun";

/// How many names a grouped budget-overrun idea's title lists.
const BUDGET_FLAKE_TITLE_NAMES: usize = 10;

/// The longest grouped budget-overrun idea, under the backlog's own cap.
const MAX_BUDGET_FLAKE_CHARS: usize = 1900;

/// The title of the one idea that groups a run's budget overruns that passed
/// on the rerun: `N tests exceeded the 10 s budget under load and passed on a
/// rerun: <first 10 names>...`.
fn budget_flake_title(names: &[String]) -> String {
    let count = names.len();
    let noun = if count == 1 { "test" } else { "tests" };
    let shown: Vec<&str> = names
        .iter()
        .take(BUDGET_FLAKE_TITLE_NAMES)
        .map(String::as_str)
        .collect();
    let more = if count > BUDGET_FLAKE_TITLE_NAMES { ", ..." } else { "" };
    format!("{count} {noun} {BUDGET_FLAKE_PHRASE}: {}{more}", shown.join(", "))
}

/// Whether `title` is a grouped budget-overrun idea's title, whatever its count
/// and names.
fn is_budget_flake_title(title: &str) -> bool {
    title.split_once(' ').is_some_and(|(count, rest)| {
        count.parse::<usize>().is_ok()
            && rest
                .strip_prefix("tests ")
                .or_else(|| rest.strip_prefix("test "))
                .is_some_and(|rest| rest.starts_with(BUDGET_FLAKE_PHRASE))
    })
}

/// Record the backlog ideas for the tests that flaked (plan f8088ffd step 2,
/// plan e2c09c46).
///
/// A test whose first failure was not a budget overrun gets one `Flaky test:
/// <name>` idea, skipped when that name already has an open idea; each carries
/// the worker id and the first failure's excerpt, so the lead can see what
/// flaked without the run's notice. The `budget_overruns` (tests that exceeded
/// the 10 s budget, typically many at once on a loaded machine) share ONE idea
/// per run ([`budget_flake_title`]), skipped while any grouped idea is open. A
/// backlog that cannot be read or written never fails the check: the detail and
/// the notice still name the tests.
fn record_flaky_backlog_entries(
    workspace_root: &Path,
    worker_id: &str,
    command: &str,
    excerpt: &str,
    names: &[String],
    budget_overruns: &[String],
) {
    let path = backlog::backlog_file(workspace_root);
    // The titles of the ideas still waiting or being worked: a done, failed or
    // dead-end idea no longer blocks a new report of the same flake.
    let open: Vec<String> = backlog::read_items(&path)
        .into_iter()
        .filter(|item| {
            matches!(
                item.status,
                BacklogStatus::Pending | BacklogStatus::InFlight
            )
        })
        .filter_map(|item| item.text.lines().next().map(|title| title.trim().to_string()))
        .collect();
    let excerpt: String = excerpt
        .trim()
        .chars()
        .take(MAX_FLAKE_EXCERPT_CHARS)
        .collect();
    for name in names.iter().filter(|name| !budget_overruns.contains(name)) {
        let title = format!("Flaky test: {name}");
        if open.contains(&title) {
            continue;
        }
        let text = format!(
            "{title}\n\nworker: {worker_id}\ncommand: {command}\nThe first failure:\n{excerpt}"
        );
        let _ = backlog::add_item(&path, &text);
    }
    if budget_overruns.is_empty() || open.iter().any(|title| is_budget_flake_title(title)) {
        return;
    }
    let text = format!(
        "{}\n\nworker: {worker_id}\ncommand: {command}\nAll of them:\n{}",
        budget_flake_title(budget_overruns),
        budget_overruns.join("\n")
    );
    let mut text: String = text.chars().take(MAX_BUDGET_FLAKE_CHARS).collect();
    if text.chars().count() == MAX_BUDGET_FLAKE_CHARS {
        text.push_str("\n...");
    }
    let _ = backlog::add_item(&path, &text);
}

impl CommandOutcome {
    /// The check detail: `run by Mnemo:`, the exit code and run time, then the
    /// failing lines — then, for a command a rerun touched, that rerun's own
    /// block.
    fn detail(&self) -> String {
        if self.skipped {
            return self.headline.clone();
        }
        let mut detail = if self.flaky.is_empty() {
            let mut detail = format!("run by Mnemo: {}", self.headline);
            if self.changed_files {
                detail.push_str(CHANGED_FILES);
            }
            if !self.failing.is_empty() {
                detail.push('\n');
                detail.push_str(&self.failing);
            }
            detail
        } else {
            flake_phrase(&self.flaky)
        };
        if !self.rerun_output.is_empty() {
            detail.push_str("\nrerun:\n");
            detail.push_str(self.rerun_output.trim());
        }
        detail
    }

    /// The notice line(s) for this command. A flaked command's parentheses
    /// carry the flake phrase, so the notice itself says which tests flaked.
    pub(super) fn notice_block(&self) -> String {
        let word = if self.passed { "PASS" } else { "FAIL" };
        let headline = if self.flaky.is_empty() {
            self.headline.clone()
        } else {
            flake_phrase(&self.flaky)
        };
        let mut block = format!("{word} {} ({headline})", self.command);
        if self.changed_files {
            block.push_str(CHANGED_FILES);
        }
        if !self.failing.is_empty() {
            block.push('\n');
            block.push_str(&self.failing);
        }
        block
    }
}

/// The headline and failing lines one command's block carries in the
/// `run_checks` text.
struct Block {
    /// What sits inside the parentheses of the block's first line.
    headline: String,
    /// The extracted failing lines, one per line.
    failing: String,
}

/// The headline of a block's first line: `tail` is the text after the command,
/// `" (exit 0, 5.0s; healed ... (cleaned 3 crates) and retried) - changed ..."`.
/// It runs from after the opening `" ("` to the `)` that closes it, counting
/// nested parentheses, so a heal note that carries its own parentheses stays
/// whole (plan ebcbdbef). Text whose parentheses never balance runs to the end
/// of the line.
fn headline_of(tail: &str) -> &str {
    let inner = tail.strip_prefix(" (").unwrap_or(tail);
    let mut depth = 0usize;
    for (offset, character) in inner.char_indices() {
        match character {
            '(' => depth += 1,
            ')' if depth == 0 => return &inner[..offset],
            ')' => depth -= 1,
            _ => {}
        }
    }
    inner
}

/// Find each command's block in the `run_checks` answer, aligned with
/// `commands`: `None` for a command whose block is not in the text (the text
/// is capped, so a long run can lose its tail). The tool prints one block per
/// command, in order, each opening with `PASS <command> (` or `FAIL <command>
/// (`, then a `N passed, M failed` summary.
fn parse_blocks(commands: &[String], text: &str) -> Vec<Option<Block>> {
    let lines: Vec<&str> = text.lines().collect();
    // (line index, the text after the command) per found command.
    let mut found: Vec<Option<(usize, &str)>> = Vec::new();
    let mut from = 0;
    for command in commands {
        let hit = lines.iter().enumerate().skip(from).find_map(|(index, line)| {
            let rest = line
                .strip_prefix("PASS ")
                .or_else(|| line.strip_prefix("FAIL "))?;
            rest.strip_prefix(command.as_str())
                .filter(|tail| tail.starts_with(" ("))
                .map(|tail| (index, tail))
        });
        if let Some((index, _)) = hit {
            from = index + 1;
        }
        found.push(hit);
    }
    let mut blocks = Vec::new();
    for (position, hit) in found.iter().enumerate() {
        let Some((index, tail)) = hit else {
            blocks.push(None);
            continue;
        };
        // The block ends where the next found block starts.
        let end = found[position + 1..]
            .iter()
            .flatten()
            .next()
            .map_or(lines.len(), |next| next.0);
        let mut body: Vec<&str> = lines[index + 1..end].to_vec();
        if found[position + 1..].iter().all(Option::is_none) {
            // The summary line closes the last block.
            if let Some(summary) = body
                .iter()
                .rposition(|line| line.contains(" passed, ") && line.ends_with(" failed"))
            {
                body.truncate(summary);
            }
        }
        while body.last().is_some_and(|line| line.trim().is_empty()) {
            body.pop();
        }
        blocks.push(Some(Block {
            headline: headline_of(tail).to_string(),
            failing: body.join("\n"),
        }));
    }
    blocks
}

/// What one run found: an outcome per `data.checks` entry, and the commands
/// that had no entry at all.
pub(super) struct RunReport {
    pub(super) outcomes: Vec<CommandOutcome>,
    /// Allow-listed commands the tool returned no entry for.
    missing: Vec<String>,
    /// Lines the notice carries about how the run was planned.
    notes: Vec<String>,
}

impl RunReport {
    /// Everything ran and counted: an empty list, or a command with no entry,
    /// is never a pass.
    pub(super) fn all_passed(&self) -> bool {
        !self.outcomes.is_empty()
            && self.missing.is_empty()
            && self.outcomes.iter().all(|outcome| outcome.passed)
    }
}

/// The first environmental failure among the failing outcomes, when one of them
/// names a shell or tool the host does not have.
///
/// This is what disqualifies a host for this project (`note_check`); a red test
/// at the lead's tip is the project's fault, not the host's, and stays a plain
/// failure.
fn environmental_reason(result: &ToolResult, report: &RunReport) -> Option<String> {
    let entries = result
        .data
        .as_ref()
        .and_then(|data| data.get("checks"))
        .and_then(Value::as_array)?;
    report.outcomes.iter().filter(|outcome| !outcome.passed).find_map(|outcome| {
        let entry = entries.iter().find(|entry| {
            entry.get("command").and_then(Value::as_str) == Some(outcome.command.as_str())
        })?;
        let exit = entry.get("exit_code").and_then(Value::as_i64);
        let text = if outcome.failing.is_empty() {
            outcome.headline.as_str()
        } else {
            outcome.failing.as_str()
        };
        if !environmental_failure(exit, text) {
            return None;
        }
        // The output opens with a stream marker (`[stderr]`); the reason is the
        // line that says what is missing, else the first real line, and it
        // always names the command.
        let lines: Vec<&str> = outcome
            .failing
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with("[std"))
            .collect();
        let line = lines
            .iter()
            .find(|line| environmental_failure(None, line))
            .or_else(|| lines.first())
            .copied()
            .unwrap_or(outcome.headline.as_str());
        let program = outcome.command.split_whitespace().next().unwrap_or("");
        Some(if program.is_empty() || line.contains(program) {
            line.to_string()
        } else {
            format!("{}: {line}", outcome.command)
        })
    })
}

/// A `run_checks` tool for `checkout` that runs exactly `commands`, wired the
/// way the worker sessions' own tool is (`agent/factory.rs`): the saved
/// `[general.machine]` limit, the slot files under the config dir, and
/// `[git] core_operations`. A config that cannot be read runs unslotted with
/// the default list; the limit is never a failure mode.
///
/// The rerun of a failed test set ([`rerun_flakes`]) builds its tool here too,
/// so it waits for the same machine slot the run that failed held.
///
/// `lanes` names each command's lane ([`command_lanes`]); empty runs them all
/// one after another. Only local runs have lanes: a remote worker's run on its
/// node stays sequential.
fn check_tool(
    git: Arc<dyn Git>,
    checkout: &Path,
    commands: &[String],
    lanes: &[String],
    config_dir: &Path,
    head_guard: bool,
) -> Result<RunChecksTool, String> {
    let sandbox = Sandbox::new(checkout.to_path_buf())
        .map_err(|error| format!("cannot open the checkout {}: {error}", checkout.display()))?;
    // Every Mnemo check run guards HEAD (plan 0855d667): a command that
    // switches or moves the checkout fails the run instead of letting the
    // remaining commands test another tree. Only `lead_run` runs unguarded:
    // in the lead checkout Mnemo itself may land a commit while the command
    // runs.
    let mut tool = RunChecksTool::new(sandbox)
        .with_check_commands(commands.to_vec())
        .with_lanes(lanes.to_vec())
        .with_git(git)
        .with_full_output();
    if head_guard {
        tool = tool.with_head_guard();
    }
    if let Ok(config) = mnemo::config::Config::load(config_dir) {
        // Every slot but one: the workers' and proofs' own commands always
        // find a free slot while the run goes on.
        let mut machine = config.general.general.machine.clone();
        machine.heavy_commands = check_run_heavy_slots(machine.heavy_commands);
        tool = tool
            .with_machine(
                Arc::new(RwLock::new(machine)),
                mnemo::machine_slots::default_dir(config_dir),
            )
            .with_core_operations(Arc::new(RwLock::new(
                config.general.git.core_operations.clone(),
            )));
    }
    if !tool.has_checks() {
        return Err(NO_CHECKS.to_string());
    }
    Ok(tool)
}

/// Run every command with the `run_checks` tool in `checkout`.
///
/// Every run is strict: a command that changed the checkout's files fails.
/// The lead's run happens in its own snapshot ([`LEAD_SNAPSHOT_DIR`]), which
/// nothing else edits while it runs.
/// Production runs go through [`run_all_observed`], which the Checks view
/// watches.
#[cfg(test)]
pub(super) async fn run_all(
    checkout: &Path,
    commands: &[String],
    config_dir: &Path,
) -> Result<RunReport, String> {
    run_all_observed(
        mnemo::project::git_seam::cli_git(),
        checkout,
        commands,
        &[],
        config_dir,
        None,
        true,
    )
    .await
}

/// [`run_all`] in `lanes` (one per command, [`command_lanes`]), reporting each
/// command's start, output and end to the Checks view through `run`'s
/// observer.
pub(super) async fn run_all_observed(
    git: Arc<dyn Git>,
    checkout: &Path,
    commands: &[String],
    lanes: &[String],
    config_dir: &Path,
    run: Option<&ActivityRun>,
    head_guard: bool,
) -> Result<RunReport, String> {
    let mut tool = check_tool(git, checkout, commands, lanes, config_dir, head_guard)?;
    if let Some(run) = run {
        tool = tool.with_progress(run.progress());
    }
    let args = json!({"purpose": "Mnemo running the project checks"});
    let result = tool.execute(args.clone()).await;
    if !result.success {
        return Err(result.output);
    }
    build_report(checkout, commands, &args, &result)
}

/// The rerun of `command`'s failing `names`: the command with [`exact_filter`]
/// appended, in the ORIGINAL command's lane, so it builds in the same target
/// folder the failing run used.
fn rerun_plan(workspace_root: &Path, command: &str, names: &[String]) -> (Vec<String>, Vec<String>) {
    let lane = command_lanes(workspace_root, &[command.to_string()]);
    (vec![format!("{command} {}", exact_filter(names))], lane)
}

/// The suffix libtest needs to run exactly `names`, and nothing else.
fn exact_filter(names: &[String]) -> String {
    format!("-- --exact {}", names.join(" "))
}

/// Rerun a failed `cargo test` command's failing tests once, and turn the
/// command into a recorded flake when they all pass (plan f8088ffd step 2).
///
/// At most ONE rerun happens per check run. It runs only when a command that
/// actually ran (never a skipped one) starts with `cargo test` with
/// `--no-fail-fast`, failed, and whose full output names every failing test
/// ([`rerun_candidates`]) with no build or harness error — a compile error names
/// no test a filter could re-address. The rerun is
/// the same allow-listed command with [`exact_filter`] appended, run through the
/// same tool (so it waits for a machine heavy slot), while the run still holds
/// the machine's check-run ticket.
///
/// When every named test passes on the rerun, the command's outcome becomes a
/// pass whose detail is [`flake_phrase`] plus the rerun's own output, and each
/// name gets a `Flaky test: <name>` backlog idea, except the 10 s budget
/// overruns, which share one grouped idea ([`record_flaky_backlog_entries`]).
/// When a named test fails again,
/// or the rerun changed the checkout's files, the outcome is left exactly as the
/// failing run recorded it.
async fn rerun_flakes(
    git: Arc<dyn Git>,
    checkout: &Path,
    workspace_root: &Path,
    worker_id: &str,
    config_dir: &Path,
    report: &mut RunReport,
) {
    let Some(index) = report.outcomes.iter().position(|outcome| {
        // Never a skipped command (it did not run), and never a failure the
        // counting rule raised for a changed tree: that is a dirty run, not a
        // flaky test.
        !outcome.passed
            && !outcome.skipped
            && !outcome.changed_files
            && is_rerunnable_command(&outcome.command)
    }) else {
        return;
    };
    // The rerun must cover every failure, so the names and counts come from
    // the command's full output, not its capped excerpt.
    let Some(names) = rerun_candidates(&report.outcomes[index]) else {
        return;
    };
    let failing = report.outcomes[index].failing.clone();
    let command = report.outcomes[index].command.clone();
    let budget_overruns = report.outcomes[index]
        .full_output
        .as_deref()
        .map(|full| budget_overrun_names(full, &names))
        .unwrap_or_default();
    let (rerun_commands, rerun_lanes) = rerun_plan(workspace_root, &command, &names);
    let Ok(tool) = check_tool(git, checkout, &rerun_commands, &rerun_lanes, config_dir, true) else {
        return;
    };
    let args = json!({"purpose": "Mnemo rerunning the failing tests once"});
    let result = tool.execute(args.clone()).await;
    if !result.success {
        return;
    }
    let Ok(rerun) = build_report(checkout, &rerun_commands, &args, &result) else {
        return;
    };
    // The rerun's own block is part of the check detail either way: a pass
    // carries the evidence it stood on, a failure says what failed again.
    let outcome = &mut report.outcomes[index];
    outcome.rerun_output = result.output.clone();
    // The rerun's pass is the pump's counting rule again: exit 0 AND an
    // unchanged content tree. A rerun that changed files fails the check, as the
    // failing run does today.
    let tests = result
        .data
        .as_ref()
        .and_then(|data| data.get("checks"))
        .and_then(Value::as_array)
        .and_then(|checks| checks.first())
        .and_then(|entry| entry.get("tests"));
    if rerun.outcomes.len() != 1
        || !rerun.outcomes[0].passed
        || !rerun_ran_exactly(tests, &names)
    {
        return;
    }
    outcome.passed = true;
    outcome.flaky = names.clone();
    record_flaky_backlog_entries(
        workspace_root,
        worker_id,
        &command,
        &failing,
        &names,
        &budget_overruns,
    );
}

/// Turn the `run_checks` result into one outcome per `data.checks` entry. Split
/// out of [`run_all`] so a result of any shape can be tested.
fn build_report(
    checkout: &Path,
    commands: &[String],
    args: &Value,
    result: &ToolResult,
) -> Result<RunReport, String> {
    build_report_at(
        &CheckoutRoot::Local(checkout),
        commands,
        args,
        result,
    )
}

/// [`build_report`] against a hub or node checkout.
fn build_report_at(
    checkout: &CheckoutRoot<'_>,
    commands: &[String],
    args: &Value,
    result: &ToolResult,
) -> Result<RunReport, String> {
    let Some(entries) = result
        .data
        .as_ref()
        .and_then(|data| data.get("checks"))
        .and_then(Value::as_array)
    else {
        return Err("the check tool returned no per-command results".to_string());
    };
    // The pump's own counting rule decides what passed: exit 0, an allowed
    // command, run from the checkout, files unchanged.
    let counted = counted_checks_at("run_checks", args, result, checkout, commands);
    let run: Vec<String> = entries
        .iter()
        .filter_map(|entry| entry.get("command").and_then(Value::as_str))
        .map(str::to_string)
        .collect();
    // One outcome per entry; the capped text only supplies the headline and
    // the failing lines.
    let blocks = parse_blocks(&run, &result.output);
    let mut outcomes = Vec::new();
    for (entry, block) in entries.iter().zip(blocks) {
        let Some(command) = entry.get("command").and_then(Value::as_str) else {
            continue;
        };
        let exit = entry.get("exit_code").and_then(Value::as_i64);
        let is_counted = counted.iter().any(|(counted, _)| counted == command);
        let (headline, failing) = match block {
            Some(block) => (block.headline, block.failing),
            None => (
                format!(
                    "exit {}; its output was cut off",
                    exit.map_or_else(|| "none".to_string(), |code| code.to_string())
                ),
                String::new(),
            ),
        };
        let mut headline = headline;
        let mut failing = failing;
        // A failing command names its failing tests up front, and its excerpt
        // keeps their `FAILED` lines and panics (plan 9d256baa step 1): the
        // entry's whole output says which tests failed even when the block the
        // tool printed named only cargo's target summary.
        if !is_counted {
            let names = entry
                .get("output_tail")
                .and_then(Value::as_str)
                .map(valid_test_names)
                .unwrap_or_default();
            if !names.is_empty() {
                headline = failed_tests_headline(&names);
                if !names.iter().any(|name| failing.contains(name.as_str())) {
                    let rebuilt = failure_excerpt(
                        entry.get("output_tail").and_then(Value::as_str).unwrap_or_default(),
                    );
                    if !rebuilt.is_empty() {
                        failing = rebuilt;
                    }
                }
            }
        }
        outcomes.push(CommandOutcome {
            command: command.to_string(),
            passed: is_counted,
            headline,
            failing: if is_counted { String::new() } else { failing },
            changed_files: exit == Some(0) && !is_counted,
            skipped: false,
            flaky: Vec::new(),
            rerun_output: String::new(),
            // Only a complete output may feed the flake rerun.
            full_output: entry
                .get("output_tail")
                .and_then(Value::as_str)
                .filter(|_| entry.get("output_truncated").and_then(Value::as_bool) == Some(false))
                .map(str::to_string),
        });
    }
    let missing = commands
        .iter()
        .filter(|command| !run.contains(command))
        .cloned()
        .collect();
    Ok(RunReport {
        outcomes,
        missing,
        notes: Vec::new(),
    })
}

/// Watch a spawned run: when it panics or is cancelled, the lead still gets a
/// notice. The claim and the run's place in the machine's line
/// ([`MachineTicket`]) are released as the task unwinds: both are owned by the
/// task's future, which is dropped on a panic or a cancel.
fn supervise(
    signals: broadcast::Sender<BoardSignal>,
    key: String,
    text: String,
    run: tokio::task::JoinHandle<()>,
) {
    tokio::spawn(async move {
        if run.await.is_err() {
            let _ = signals.send(BoardSignal::Notice {
                key: format!("checks:{key}:stopped:{}", now_key()),
                text,
            });
        }
    });
}

/// The first eight characters of a commit id.
pub(super) fn short(sha: &str) -> &str {
    sha.get(..8).unwrap_or(sha)
}

/// The handles one background run reads from the runtime.
pub(super) struct CheckCtx {
    pub(super) workspace_root: PathBuf,
    pub(super) config_dir: PathBuf,
    pub(super) records: Arc<Mutex<Vec<WorkerRecord>>>,
    pub(super) usage: Arc<Mutex<ProjectUsage>>,
    pub(super) save_lock: Arc<Mutex<()>>,
    pub(super) persistence: TeamPersistence,
    pub(super) signals: broadcast::Sender<BoardSignal>,
    /// The live sessions, for the busy test a merge train repeats.
    pub(super) live: Arc<Mutex<HashMap<String, LiveWorker>>>,
    /// The claims and the machine's line, for a merge train's seats.
    pub(super) check_runs: CheckRuns,
    /// The remote-worker seam: the node check run and the host measurement.
    remote: Arc<RemoteWorkers>,
    /// The team's git (plan 347f4f78).
    pub(super) git: Arc<dyn mnemo::project::git_seam::Git>,
    /// The plan board a passing lead check ticks Integration check steps on
    /// (plan 9d256baa step 6); `None` before the board is attached.
    board: Option<Arc<PlanBoard>>,
    /// The lock a merge's board update takes (`after_merge`): the lead check
    /// holds it only around its tick and close.
    merge_lock: Arc<Mutex<()>>,
    /// The runtime a deferred lead check starts on (plan 31fa0f84 step 2): a
    /// weak handle, so a run's context never keeps the team alive.
    team: Option<Weak<TeamRuntime>>,
    /// Tests only: this run panics at its start.
    #[cfg(test)]
    pub(super) inject_panic: bool,
}

impl CheckCtx {
    /// The run's notice text. `subject` is what ran, `tip` where.
    pub(super) fn notice_text(
        header: Option<&str>,
        subject: &str,
        report: &RunReport,
        next: &str,
    ) -> String {
        let outcomes = &report.outcomes;
        let passed = outcomes.iter().filter(|outcome| outcome.passed).count();
        let failed = outcomes.len() - passed;
        let mut text = String::new();
        if let Some(header) = header {
            text.push_str(header);
            text.push('\n');
        }
        text.push_str(&format!("{subject}: {passed} passed, {failed} failed.\n"));
        // The failing blocks come first, then the commands with no result, then
        // the passes: Claude Code's Monitor shows only the first ~500
        // characters of a notice, so what the lead acts on leads (plan 9d256baa
        // step 1). Within a group the configured command order holds.
        for outcome in outcomes.iter().filter(|outcome| !outcome.passed) {
            text.push_str(&outcome.notice_block());
            text.push('\n');
        }
        for command in &report.missing {
            text.push_str(&format!("NO RESULT {command} (the tool returned no entry)\n"));
        }
        for outcome in outcomes.iter().filter(|outcome| outcome.passed) {
            text.push_str(&outcome.notice_block());
            text.push('\n');
        }
        if outcomes.iter().any(|outcome| outcome.skipped) {
            if outcomes.iter().all(|outcome| outcome.headline == SKIPPED_DOCS_ONLY) {
                text.push_str(
                    "The checks were SKIPPED, not run: the change is documentation-only (it changes Markdown files only), so each command is recorded as passed without running.\n",
                );
            } else {
                text.push_str("These commands were SKIPPED, not run (each is recorded as passed):\n");
                for outcome in outcomes.iter().filter(|outcome| outcome.skipped) {
                    text.push_str(&format!("- {}: {}\n", outcome.command, outcome.headline));
                }
            }
        }
        for note in &report.notes {
            text.push_str(note);
            text.push('\n');
        }
        text.push_str(next);
        text
    }

    pub(super) fn notice(&self, key: String, text: String) {
        let _ = self.signals.send(BoardSignal::Notice { key, text });
    }

    /// The whole background run for a worker: run, compare the tip, record,
    /// release the claim, tell the lead.
    async fn run_worker(
        &self,
        worker_id: &str,
        worktree: PathBuf,
        tip: String,
        commands: Vec<String>,
        guard: CheckRunGuard,
        ticket: MachineTicket,
    ) {
        #[cfg(test)]
        if self.inject_panic {
            panic!("injected check run panic");
        }
        let seat = Seat {
            worker_id: worker_id.to_string(),
            worktree,
            tip,
            commands,
            guard,
        };
        self.run_worker_turn(seat, &mut Some(ticket), true).await;
    }

    /// [`CheckCtx::run_worker`] under a machine turn the caller may keep:
    /// `release` drops the ticket when the run is done (before its notice), and
    /// a run with nothing to run leaves the line at once. A merge train passes
    /// `false` for every single run but its last, so the runs that follow it go
    /// on under the same turn.
    pub(super) async fn run_worker_turn(
        &self,
        seat: Seat,
        ticket: &mut Option<MachineTicket>,
        release: bool,
    ) {
        let Seat {
            worker_id,
            worktree,
            tip,
            commands,
            guard,
        } = seat;
        let header = format!("worker_id={worker_id}");
        // A stop cancels the run (plan f8088ffd step 25): the work below is
        // dropped at its next await, which kills a running command's process
        // tree, and nothing is recorded or announced.
        let cancel_keys = [worker_id.clone()];
        // The Checks view's handle on the run, once its turn came: a cancel
        // ends it as cancelled rather than as stopped unexpectedly.
        let mut activity = None;
        let work = self.worker_turn_work(
            &worker_id,
            &worktree,
            &tip,
            &commands,
            (ticket, release),
            &mut activity,
        );
        let done = tokio::select! {
            biased;
            () = self.check_runs.cancelled_any(&cancel_keys) => None,
            done = work => Some(done),
        };
        let worker_id = worker_id.as_str();
        let Some((outcomes, waited)) = done.filter(|_| !self.check_runs.is_cancelled(worker_id))
        else {
            if let Some(run) = activity {
                run.finish(Err(&cancelled_reason(std::slice::from_ref(&worker_id.to_string()))));
            }
            drop(guard);
            if release {
                drop(ticket.take());
            }
            return;
        };
        let restarted = self.check_runs.was_restarted(worker_id);
        let text = match outcomes {
            Err(error) => format!("{header}\nMnemo could not run the checks for {worker_id}: {error}"),
            Ok(report) => {
                let outcomes = &report.outcomes;
                let now = phase3::tip(&*self.git, &worktree).await.unwrap_or_default();
                if now != tip {
                    format!(
                        "{header}\nMnemo ran the checks for {worker_id} but its tip moved from {} to {} while they ran, so nothing was recorded. Run team_run_checks again.",
                        short(&tip),
                        short(&now)
                    )
                } else {
                    let recorder = CheckRecorder::new(
                        &self.records,
                        &self.usage,
                        &self.save_lock,
                        &self.persistence,
                    );
                    let mut problem = None;
                    for outcome in outcomes {
                        let check = WorkerCheck {
                            name: outcome.command.clone(),
                            status: if outcome.passed { "passed" } else { "failed" }.to_string(),
                            detail: Some(outcome.detail()),
                            tip: tip.clone(),
                        };
                        if let Err(error) = recorder.record_at_tip(worker_id, check).await {
                            problem = Some(error);
                            break;
                        }
                    }
                    if problem.is_none() {
                        problem = save_workers(
                            &self.records,
                            &self.usage,
                            &self.save_lock,
                            &self.persistence,
                        )
                        .await
                        .err();
                    }
                    if problem.is_none() {
                        self.check_runs.note_recorded(worker_id, &tip, &report);
                    }
                    let next = match (&problem, report.all_passed()) {
                        (Some(error), _) => format!("The results could not be recorded: {error}"),
                        (None, true) => "Merge it with team_merge.".to_string(),
                        (None, false) => "Route the failures with team_route_fix.".to_string(),
                    };
                    Self::notice_text(
                        Some(&header),
                        &format!("Mnemo ran the checks for {worker_id} at {}", short(&tip)),
                        &report,
                        &next,
                    )
                }
            }
        };
        let text = with_wait_note(text, Some(&header), waited);
        let text = if restarted {
            with_note_after(text, &header, RESTARTED_NOTE)
        } else {
            text
        };
        // The claim and the machine's turn go before the notice, so the lead's
        // next call is not refused, nor the next run held, for a run that
        // already ended.
        drop(guard);
        if release {
            drop(ticket.take());
        }
        self.notice(format!("checks:{worker_id}:{}", now_key()), text);
    }

    /// The cancellable part of [`CheckCtx::run_worker_turn`]: wait for the
    /// machine's turn, run the commands, and rerun a flake once. Returns the
    /// report and how long the run waited for its turn.
    async fn worker_turn_work(
        &self,
        worker_id: &str,
        worktree: &Path,
        tip: &str,
        commands: &[String],
        (ticket, release): (&mut Option<MachineTicket>, bool),
        activity: &mut Option<ActivityRun>,
    ) -> (Result<RunReport, String>, Duration) {
        let mut waited = Duration::ZERO;
        let paths = load_check_paths(&self.workspace_root);
        let mut notes = path_notes(&paths);
        notes.extend(scope_notes(&load_check_scopes(&self.workspace_root)));
        notes.extend(lane_notes(&load_check_lanes(&self.workspace_root)));
        notes.extend(
            branch_checks(&*self.git, &self.workspace_root, worktree, tip)
                .await
                .note,
        );
        let changes = worker_changes(&*self.git, &self.workspace_root, tip).await;
        let reasons = skip_reasons(commands, &paths, changes.as_deref());
        let mut outcomes = if reasons.iter().all(Option::is_some) {
            // Nothing runs, so the skip leaves the machine's line at once.
            if release {
                drop(ticket.take());
            }
            let report = skipped_report(commands, &reasons, notes);
            self.check_runs.activity.record_skipped(worker_id, tip, &report);
            Ok(report)
        } else {
            if let Some(ticket) = ticket.as_mut() {
                waited = ticket.wait(&self.config_dir).await;
            }
            let to_run = commands_to_run(commands, &reasons);
            let run = activity.insert(self.check_runs.activity.begin(
                RunSubject {
                    kind: CheckRunKind::Worker,
                    worker_ids: vec![worker_id.to_string()],
                    tip: Some(tip.to_string()),
                    train_sha: None,
                    lead_tip: None,
                },
                &to_run,
            ));
            let lanes = command_lanes(&self.workspace_root, &to_run);
            run_all_observed(
                self.git.clone(),
                worktree,
                &to_run,
                &lanes,
                &self.config_dir,
                Some(run),
                true,
            )
            .await
            .map(|report| with_skipped(commands, &reasons, report, notes))
        };
        // The one flake rerun (plan f8088ffd step 2): still inside this run's
        // machine turn, and only for a command that actually ran.
        if let Ok(report) = outcomes.as_mut() {
            rerun_flakes(
                self.git.clone(),
                worktree,
                &self.workspace_root,
                worker_id,
                &self.config_dir,
                report,
            )
            .await;
        }
        if let Some(run) = activity.as_ref() {
            run.finish(outcomes.as_ref().map_err(String::as_str));
        }
        (outcomes, waited)
    }

    /// The same run for a remote worker: the commands run in its node checkout,
    /// at the node's tip, and the hub shadow is refreshed onto that tip so the
    /// review, diff and merge read it locally. It takes no place in this
    /// machine's line of check runs: the commands cost the node's CPU.
    /// The `[lanes]` table does not apply: a node runs the commands one after
    /// another.
    async fn run_worker_remote(
        &self,
        worker_id: &str,
        remote: RemoteCheckout,
        tip: String,
        commands: Vec<String>,
        guard: CheckRunGuard,
    ) {
        #[cfg(test)]
        if self.inject_panic {
            panic!("injected check run panic");
        }
        let header = format!("worker_id={worker_id}");
        let host = remote.node_name.clone();
        let paths = load_check_paths(&self.workspace_root);
        let mut notes = path_notes(&paths);
        notes.extend(scope_notes(&load_check_scopes(&self.workspace_root)));
        notes.extend(self.remote_branch_note(worker_id, &tip).await);
        let changes = self.remote_changes(worker_id, &tip).await;
        let reasons = skip_reasons(&commands, &paths, changes.as_deref());
        let text = if reasons.iter().all(Option::is_some) {
            let report = skipped_report(&commands, &reasons, notes);
            self.record_remote(worker_id, &header, &host, &tip, &report).await
        } else {
            self.run_remote_checks(
                worker_id, &remote, &tip, (&commands, &reasons, notes), &header, &host,
            )
            .await
        };
        // The claim goes before the notice, so the lead's next call is not
        // refused for a run that already ended.
        drop(guard);
        self.notice(format!("checks:{worker_id}:{}", now_key()), text);
    }

    /// The files a remote worker's tip changes. The hub reads the diff from its
    /// shadow checkout; a shadow not on `tip` means "unknown" and the node runs
    /// every command.
    async fn remote_changes(&self, worker_id: &str, tip: &str) -> Option<Vec<ChangedPath>> {
        let record = {
            let records = self.records.lock().await;
            records.iter().find(|worker| worker.id == worker_id).cloned()
        };
        let record = record?;
        // The start of the run synced the shadow onto the node's tip; anything
        // else (a stale shadow) is not a diff the hub can read.
        match phase3::tip(&*self.git, &record.worktree).await {
            Ok(shadow) if shadow == tip => worker_changes(&*self.git, &self.workspace_root, tip).await,
            _ => None,
        }
    }

    /// The note about a remote worker's own `.coding/checks.toml`, read from
    /// its hub shadow at `tip`.
    async fn remote_branch_note(&self, worker_id: &str, tip: &str) -> Option<String> {
        let shadow = {
            let records = self.records.lock().await;
            records
                .iter()
                .find(|worker| worker.id == worker_id)
                .map(|worker| worker.worktree.clone())
        }?;
        branch_checks(&*self.git, &self.workspace_root, &shadow, tip)
            .await
            .note
    }

    /// Run the commands on the node and record what they measured.
    async fn run_remote_checks(
        &self,
        worker_id: &str,
        remote: &RemoteCheckout,
        tip: &str,
        (all_commands, reasons, notes): (&[String], &[Option<&'static str>], Vec<String>),
        header: &str,
        host: &str,
    ) -> String {
        let commands = &commands_to_run(all_commands, reasons);
        match self.remote.run_checks(remote, commands, tip).await {
            Err(error) => format!(
                "{header}\nMnemo could not run the checks for {worker_id} on host {host}: {error}"
            ),
            Ok(answer) => match build_report_at(
                &CheckoutRoot::Remote(&remote.path),
                commands,
                &json!({}),
                &answer.result,
            ) {
                Err(error) => format!(
                    "{header}\nMnemo could not run the checks for {worker_id} on host {host}: {error}"
                ),
                Ok(report) => {
                    // The run measured the host, whatever the worker's tip does
                    // next: a shell or tool the host lacks disqualifies it; a red
                    // test does not. The hash is the lead's worker-scope list, the one
                    // placement and team_hosts compare against, not the branch's.
                    self.remote.note_check(
                        &remote.node_id,
                        &checks_hash(&worker_scope_commands(&self.workspace_root)),
                        report.outcomes.iter().any(|outcome| outcome.passed),
                        environmental_reason(&answer.result, &report),
                    );
                    if answer.tip_before != tip || answer.tip_after != tip {
                        format!(
                            "{header}\nMnemo ran the checks for {worker_id} on host {host} but its tip moved from {} to {} while they ran, so nothing was recorded. Run team_run_checks again.",
                            short(&answer.tip_before),
                            short(&answer.tip_after)
                        )
                    } else {
                        let report = with_skipped(all_commands, reasons, report, notes);
                        self.record_remote(worker_id, header, host, tip, &report).await
                    }
                }
            },
        }
    }

    /// Record `report` at `tip` for a remote worker, sync the hub shadow onto
    /// that tip and build the notice. Shared by the real run and the
    /// documentation-only skip.
    async fn record_remote(
        &self,
        worker_id: &str,
        header: &str,
        host: &str,
        tip: &str,
        report: &RunReport,
    ) -> String {
        let recorder = CheckRecorder::new(
            &self.records,
            &self.usage,
            &self.save_lock,
            &self.persistence,
        );
        let mut problem = None;
        for outcome in &report.outcomes {
            let check = WorkerCheck {
                name: outcome.command.clone(),
                status: if outcome.passed { "passed" } else { "failed" }.to_string(),
                detail: Some(outcome.detail()),
                tip: tip.to_string(),
            };
            if let Err(error) = recorder.record_at_tip(worker_id, check).await {
                problem = Some(error);
                break;
            }
        }
        if problem.is_none() {
            problem = save_workers(
                &self.records,
                &self.usage,
                &self.save_lock,
                &self.persistence,
            )
            .await
            .err();
        }
        // The shadow must hold the tip those checks measured:
        // review, diff and merge read it, not the node.
        let record = {
            let records = self.records.lock().await;
            records
                .iter()
                .find(|worker| worker.id == worker_id)
                .cloned()
        };
        if let Some(record) = record {
            match self.remote.sync_shadow(&record, true).await {
                Ok(_) => {
                    // Persist the tip the shadow now holds: the
                    // offline message and the next sync read it.
                    if let Err(error) = save_workers(
                        &self.records,
                        &self.usage,
                        &self.save_lock,
                        &self.persistence,
                    )
                    .await
                    {
                        eprintln!(
                            "team: could not save the synced tip of {worker_id}: {error}"
                        );
                    }
                }
                Err(error) => eprintln!(
                    "team: could not sync the shadow of {worker_id} onto the tip its checks measured: {error}"
                ),
            }
        }
        if problem.is_none() {
            self.check_runs.note_recorded(worker_id, tip, report);
        }
        let next = match (&problem, report.all_passed()) {
            (Some(error), _) => {
                format!("The results could not be recorded: {error}")
            }
            (None, true) => "Merge it with team_merge.".to_string(),
            (None, false) => "Route the failures with team_route_fix.".to_string(),
        };
        Self::notice_text(
            Some(header),
            &format!(
                "Mnemo ran the checks for {worker_id} at {} on host {host}",
                short(tip)
            ),
            report,
            &next,
        )
    }

    /// The same run for the lead branch; nothing is recorded on any worker, but
    /// a pass is recorded on every open plan whose merges its tip holds, ticks
    /// a lone Integration check step ([`CheckCtx::tick_integration_steps`]) and
    /// tries to close the covered plans whose steps are all done (plan
    /// 46d0c91a). The commands run
    /// in the lead snapshot ([`LEAD_SNAPSHOT_DIR`]) put on `tip`, never in the
    /// lead checkout, so a merge that moves the branch mid-run leaves the
    /// result standing: the notice reports it for `tip` and names where the
    /// branch has moved since.
    async fn run_lead(
        &self,
        tip: String,
        branch: String,
        (commands, scope_notes): (Vec<String>, Vec<String>),
        guard: CheckRunGuard,
        mut ticket: MachineTicket,
    ) {
        let waited = ticket.wait(&self.config_dir).await;
        let run = self.check_runs.activity.begin(
            RunSubject {
                kind: CheckRunKind::Lead,
                worker_ids: Vec::new(),
                tip: None,
                train_sha: None,
                lead_tip: Some(tip.clone()),
            },
            &commands,
        );
        let snapshot =
            super::merge_train::prepare_checkout(&*self.git, &self.workspace_root, LEAD_SNAPSHOT_DIR, &tip)
                .await;
        let mut passed = false;
        let text = match snapshot {
            Err(error) => {
                run.finish(Err(&error));
                format!(
                    "Mnemo could not prepare the snapshot of {branch} at {} for the checks, so nothing ran: {error}",
                    short(&tip)
                )
            }
            Ok(snapshot) => {
                // The same one flake rerun a worker's run gets (plan 9d256baa
                // step 1): a test that timed out once on a loaded machine must
                // not block the lead branch. It runs while this run still holds
                // the machine's check ticket, as a worker's run does.
                let mut outcome = run_all_observed(
                    self.git.clone(),
                    &snapshot,
                    &commands,
                    &command_lanes(&self.workspace_root, &commands),
                    &self.config_dir,
                    Some(&run),
                    true,
                )
                .await;
                if let Ok(report) = outcome.as_mut() {
                    rerun_flakes(
                        self.git.clone(),
                        &snapshot,
                        &self.workspace_root,
                        "lead",
                        &self.config_dir,
                        report,
                    )
                    .await;
                }
                match run.finished(outcome) {
                    Err(error) => format!(
                        "Mnemo could not run the checks on {branch} at {}: {error}",
                        short(&tip)
                    ),
                    Ok(mut report) => {
                        report.notes.extend(scope_notes);
                        let now = phase3::tip(&*self.git, &self.workspace_root).await.unwrap_or_default();
                        if now != tip {
                            report.notes.push(format!(
                                "The result is for {}: the lead branch has since moved to {}.",
                                short(&tip),
                                short(&now)
                            ));
                        }
                        passed = report.all_passed();
                        let next = if passed {
                            "The lead branch passes the checks."
                        } else {
                            "The lead branch fails the checks; nothing was recorded on any worker."
                        };
                        let subject = format!("Mnemo ran the checks on {branch} at {}", short(&tip));
                        Self::notice_text(None, &subject, &report, next)
                    }
                }
            }
        };
        let mut text = with_wait_note(text, None, waited);
        drop(guard);
        drop(ticket);
        // Only now, holding no claim, machine ticket or other lock: a pass is
        // the combined-result evidence an Integration check step asks for, and
        // every open plan whose merges the tip holds records it (plan 46d0c91a).
        if passed {
            let board = self.board.clone();
            let mut recorded = Vec::new();
            if let Some(board) = &board {
                if let Ok(plans) = board.list() {
                    for plan in plans
                        .into_iter()
                        .filter(|plan| plan.status == BoardStatus::Open)
                    {
                        let merges = self.plan_merges(&plan.id).await;
                        if !self.tip_contains(&merges, &tip).await {
                            continue;
                        }
                        match board.record_lead_check(&plan.id, &tip, &merges) {
                            Ok(_) => recorded.push(plan.id),
                            Err(err) => eprintln!(
                                "team: could not record the passing lead check on plan {}: {err}",
                                plan.id
                            ),
                        }
                    }
                }
            }
            let (tick_lines, tried) = self.tick_integration_steps(&tip, &branch).await;
            for line in tick_lines {
                text.push('\n');
                text.push_str(&line);
            }
            if let Some(board) = board {
                for plan_id in recorded {
                    if tried.contains(&plan_id) {
                        continue;
                    }
                    let all_done = board
                        .get(&plan_id)
                        .is_ok_and(|plan| plan.steps.iter().all(|step| step.done));
                    if !all_done {
                        continue;
                    }
                    let _merge = self.merge_lock.lock().await;
                    let ledger = RecordsLedger::new(self.records.clone())
                        .with_repo(self.git.clone(), self.workspace_root.clone());
                    let outcome = board.try_close(&plan_id, &ledger as &dyn TeamLedger).await;
                    for line in close_outcome_lines(&plan_id, outcome, &self.workspace_root) {
                        text.push('\n');
                        text.push_str(&line);
                    }
                }
            }
        }
        self.notice(format!("checks:lead:{}", now_key()), text);
        // A merge that found this run in flight asked for one more, now that
        // this one has ticked whatever it covered (plan 31fa0f84 step 2).
        if self
            .check_runs
            .lead_check_pending
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            if let Some(team) = self.team.as_ref().and_then(Weak::upgrade) {
                team.start_pending_integration_check().await;
            }
        }
    }

    /// `lead_run`: run one allow-listed command in the lead checkout through
    /// the machine's check line. It is not a check run: it judges nothing,
    /// records nothing on any worker, ticks no plan step and keeps no
    /// snapshot; the result follows the exit code and changed files are only
    /// mentioned in the notice.
    pub(super) async fn run_lead_command(
        &self,
        command: String,
        guard: CheckRunGuard,
        mut ticket: MachineTicket,
    ) {
        let waited = ticket.wait(&self.config_dir).await;
        let commands = [command.clone()];
        let head = phase3::tip(&*self.git, &self.workspace_root).await.ok();
        // No head guard: in the lead checkout Mnemo itself may land a commit
        // (a queued merge, bookkeeping) while the command runs, and the run
        // must follow the exit code rather than fail or rewind the lead branch.
        let run = self.check_runs.activity.begin(
            RunSubject {
                kind: CheckRunKind::Command,
                worker_ids: Vec::new(),
                tip: None,
                train_sha: None,
                lead_tip: head,
            },
            &commands,
        );
        let outcome = run_all_observed(
            self.git.clone(),
            &self.workspace_root,
            &commands,
            &command_lanes(&self.workspace_root, &commands),
            &self.config_dir,
            Some(&run),
            false,
        )
        .await;
        // The result follows the exit code: a command that exited 0 but changed
        // files in the lead checkout still passed. Adjusted before the run is
        // finished so the activity records the exit-code result too.
        let mut changed = false;
        let outcome = match outcome {
            Ok(mut report) => {
                for outcome in &mut report.outcomes {
                    if outcome.changed_files {
                        outcome.changed_files = false;
                        outcome.passed = true;
                        changed = true;
                    }
                }
                Ok(report)
            }
            Err(error) => Err(error),
        };
        let text = match run.finished(outcome) {
            Err(error) => format!("Mnemo could not run `{command}`: {error}"),
            Ok(report) => {
                let next = if changed {
                    "It changed files in the lead checkout."
                } else {
                    ""
                };
                Self::notice_text(
                    None,
                    &format!("Mnemo ran `{command}` in the lead checkout"),
                    &report,
                    next,
                )
            }
        };
        let text = with_wait_note(text, None, waited);
        drop(guard);
        drop(ticket);
        self.notice(format!("lead-run:{}", now_key()), text);
    }

    /// After a passing lead check at `tip` on `branch` (plan 9d256baa step 6):
    /// tick each open plan's Integration check step when it is the plan's only
    /// undone step and `tip` contains every merge commit the ledger still
    /// records for the plan, at least one, then try to close the plan. The
    /// answer is the lead notice's lines for the plans it ticked. A missing
    /// merge, a Git error, another undone step or a board error ticks nothing,
    /// silently.
    ///
    /// Called with no check-run claim or machine ticket held. The merge lock
    /// is held only around the tick and the close, as `after_merge` holds it;
    /// the ancestry reads run before it.
    async fn tick_integration_steps(&self, tip: &str, branch: &str) -> (Vec<String>, Vec<String>) {
        let Some(board) = self.board.clone() else {
            return (Vec::new(), Vec::new());
        };
        let mut lines = Vec::new();
        let mut tried = Vec::new();
        for (plan_id, step) in board.open_integration_steps() {
            let commits = self.plan_merges(&plan_id).await;
            if !self.tip_contains(&commits, tip).await {
                continue;
            }
            let _merge = self.merge_lock.lock().await;
            // A merge or revert that landed while the ancestry was read
            // changes what the tip must hold: tick only on the same merges and
            // the same lone undone step.
            if self.plan_merges(&plan_id).await != commits
                || !board.open_integration_steps().contains(&(plan_id.clone(), step))
            {
                continue;
            }
            let outcome = format!(
                "lead check passed at {} on {branch} with every merge of this plan in it",
                short(tip)
            );
            if !matches!(board.tick(&plan_id, step, &outcome), Ok(true)) {
                continue;
            }
            lines.push(format!(
                "Plan {plan_id}: the Integration check step is done (this lead check covered every merge)."
            ));
            let ledger = RecordsLedger::new(self.records.clone())
                .with_repo(self.git.clone(), self.workspace_root.clone());
            tried.push(plan_id.clone());
            let outcome = board.try_close(&plan_id, &ledger as &dyn TeamLedger).await;
            lines.extend(close_outcome_lines(&plan_id, outcome, &self.workspace_root));
        }
        (lines, tried)
    }

    /// The merge commits the ledger still records for `plan_id`, oldest first;
    /// reverted merges are left out ([`ledger::merge_commits`]).
    async fn plan_merges(&self, plan_id: &str) -> Vec<String> {
        ledger::merge_commits(&self.records.lock().await, plan_id)
    }

    /// Whether `tip` contains every commit of `commits`, and there is at least
    /// one. A Git error counts as not contained.
    async fn tip_contains(&self, commits: &[String], tip: &str) -> bool {
        if commits.is_empty() {
            return false;
        }
        for commit in commits {
            if !matches!(
                self.git.is_ancestor(&self.workspace_root, commit, tip).await,
                Ok(true)
            ) {
                return false;
            }
        }
        true
    }
}

/// The notice lines of a plan's close attempt: the closed lines naming its
/// review report and spec changes, or the reasons the close is blocked.
/// `NotReady` (a plan with undone steps) adds nothing.
fn close_outcome_lines(plan_id: &str, outcome: CloseOutcome, root: &Path) -> Vec<String> {
    let mut lines = Vec::new();
    match outcome {
        CloseOutcome::Closed {
            report_path,
            retired_notes,
            knowledge_nudge,
            spec_changes,
            spec_commit,
        } => {
            let relative = project_relative(root, &report_path);
            lines.push(format!("Plan {plan_id} is closed. Review report: {relative}"));
            for change in &spec_changes {
                lines.push(format!("Spec change: {change}"));
            }
            if let Some(sha) = spec_commit {
                lines.push(format!("Spec commit {sha}"));
            }
            if retired_notes > 0 {
                lines.push(format!(
                    "{retired_notes} plan-scoped memory note(s) were retired into that report. Read them and re-store any durable fact without plan or branch references."
                ));
            }
            if knowledge_nudge {
                lines.push(NO_DURABLE_RECORD_NUDGE.to_string());
            }
        }
        CloseOutcome::Blocked { reasons } => {
            lines.push(format!(
                "Plan {plan_id} cannot close yet: {}",
                reasons.join("; ")
            ));
        }
        CloseOutcome::NotReady { .. } => {}
    }
    lines
}

impl TeamRuntime {
    /// The close gates' evidence for `plan_id`, read from the team's records
    /// and its repository (plan 46d0c91a).
    pub(crate) async fn close_evidence(&self, plan_id: &str) -> CloseEvidence {
        let merges = ledger::merge_commits(&self.records.lock().await, plan_id);
        ledger::close_evidence_for(
            merges,
            Some((self.git.as_ref(), self.workspace_root.as_path())),
        )
        .await
    }

    fn check_ctx(&self) -> CheckCtx {
        CheckCtx {
            workspace_root: self.workspace_root.clone(),
            config_dir: self.config_dir.clone(),
            records: self.records.clone(),
            usage: self.usage.clone(),
            save_lock: self.save_lock.clone(),
            persistence: self.persistence.clone(),
            signals: self.signals.clone(),
            live: self.live.clone(),
            check_runs: self.check_runs.clone(),
            remote: self.remote.clone(),
            git: self.git.clone(),
            board: self.board(),
            merge_lock: self.merge_lock.clone(),
            team: self.usage_limits.team().as_ref().map(Arc::downgrade),
            #[cfg(test)]
            inject_panic: self
                .check_runs
                .panic_next
                .swap(false, std::sync::atomic::Ordering::SeqCst),
        }
    }

    /// `lead_run`: run one allow-listed command in the lead checkout through
    /// Mnemo's check line. It returns at once; a notice reports the result.
    /// It records nothing on any worker and ticks no plan step.
    pub(super) async fn lead_run_tool(&self, command: &str) -> Result<String, String> {
        let command = command.trim();
        let allowed = load_check_commands(&self.workspace_root).contains(&command.to_string())
            || load_lead_run_commands(&self.workspace_root).contains(&command.to_string());
        if !allowed {
            return Err(format!(
                "'{command}' is not an allowed lead_run command: add it to [lead_run] commands in .coding/checks.toml (exact command, no chaining, piping or redirection)"
            ));
        }
        let Some(guard) = self.check_runs.claim(LEAD_RUN_KEY) else {
            return Err(
                "Mnemo is already running a lead_run command; wait for its notice.".to_string(),
            );
        };
        let (ticket, ahead) = self.check_runs.enqueue(LEAD_RUN_KEY);
        let ctx = self.check_ctx();
        let signals = ctx.signals.clone();
        let command = command.to_string();
        let run_command = command.clone();
        let run = tokio::spawn(async move {
            ctx.run_lead_command(run_command, guard, ticket).await
        });
        supervise(
            signals,
            "lead-run".to_string(),
            format!(
                "Mnemo's lead_run of `{command}` stopped unexpectedly; nothing ran to the end. Run lead_run again."
            ),
            run,
        );
        Ok(format!(
            "Mnemo is running `{command}` in the lead checkout{}; a notice follows with the result. Its output shows in the Mnemo output pane.",
            queue_clause(ahead)
        ))
    }

    /// `team_run_checks`: start Mnemo's check run for `worker_id`, or in the
    /// lead checkout when it is `None`. It returns at once; the run's notice
    /// follows. Boxed because the lead tool dispatcher awaits it and its
    /// future must stay small.
    ///
    /// A worker reviewed at its current tip with no open finding takes a seat
    /// a merge train may fill, like a missing-check run; any other worker
    /// runs alone, and a lead run never trains.
    #[cfg(test)]
    pub(super) fn run_checks_tool<'a>(
        &'a self,
        worker_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<String, String>> {
        self.run_checks_with(worker_id, false)
    }

    /// [`TeamRuntime::run_checks_tool`] with the tool's `on_request` argument:
    /// the lead check also runs the on_request commands (refused with a
    /// worker).
    pub(super) fn run_checks_with<'a>(
        &'a self,
        worker_id: Option<&'a str>,
        on_request: bool,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            let train = match worker_id {
                Some(worker_id) => self.reviewed_at_tip(worker_id).await,
                None => false,
            };
            self.start_checks(worker_id, train, on_request)
                .await
                .map(|(answer, _ahead)| answer)
        })
    }

    /// Whether `worker_id` is reviewed at its current tip with no open
    /// finding: the review state a merge train requires of its members.
    async fn reviewed_at_tip(&self, worker_id: &str) -> bool {
        let Ok(worker) = self.worker(worker_id).await else {
            return false;
        };
        if worker.findings.iter().any(|finding| finding.status == "open") {
            return false;
        }
        let Some(reviewed) = worker.review.as_ref().map(|review| review.tip.clone()) else {
            return false;
        };
        self.worker_tip(&worker).await.is_ok_and(|tip| tip == reviewed)
    }

    /// After a merge that leaves a plan's Integration check step as its only
    /// undone step: start the lead check that ticks it (plan 31fa0f84 step 2).
    /// `None` when the plan has no open Integration check step, so a merge that
    /// leaves another step undone starts nothing; a pass ticks the step and
    /// tries to close the plan ([`CheckCtx::tick_integration_steps`]).
    ///
    /// The answer is the merge notice's line. When a lead check is already
    /// running it says so and that check starts one more once it has ticked
    /// what it covered ([`TeamRuntime::start_pending_integration_check`]).
    pub(super) async fn start_integration_check(&self, plan_id: &str) -> Option<String> {
        let board = self.board()?;
        if !board
            .open_integration_steps()
            .iter()
            .any(|(id, _step)| id == plan_id)
        {
            let evidence = self.close_evidence(plan_id).await;
            if !board.awaits_lead_check(plan_id, &evidence) {
                return None;
            }
            return match self.start_checks(None, false, false).await {
                Ok((answer, _ahead)) => Some(format!(
                    "Plan {plan_id}: every step is done and the close waits on a lead check, so Mnemo started it. {answer}"
                )),
                Err(error) if error == LEAD_CHECK_RUNNING => {
                    self.check_runs
                        .lead_check_pending
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                    Some(format!(
                        "Plan {plan_id}: every step is done and the close waits on a lead check; one is already running, so Mnemo starts another when it ends."
                    ))
                }
                Err(error) => Some(format!(
                    "Plan {plan_id}: every step is done and the close waits on a lead check, but Mnemo could not start it: {error}. Run team_run_checks with no worker_id."
                )),
            };
        }
        match self.start_checks(None, false, false).await {
            Ok((answer, _ahead)) => Some(format!(
                "Plan {plan_id}: only the Integration check step is left, so Mnemo started the lead check. {answer}"
            )),
            Err(error) if error == LEAD_CHECK_RUNNING => {
                self.check_runs
                    .lead_check_pending
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                Some(format!(
                    "Plan {plan_id}: only the Integration check step is left; a lead check is already running, so Mnemo starts another when it ends."
                ))
            }
            Err(error) => Some(format!(
                "Plan {plan_id}: only the Integration check step is left, but Mnemo could not start the lead check: {error}. Run team_run_checks, or verify the combined result and plan_step_done."
            )),
        }
    }

    /// Start the lead check a merge deferred because another one was running
    /// (plan 31fa0f84 step 2). Called at the end of a lead run, after it ticked
    /// whatever it covered, so a plan that run already ticked is not checked
    /// twice; nothing happens when no plan still has an open Integration check
    /// step. A second refusal sets the flag again, so one more run follows.
    pub(super) async fn start_pending_integration_check(&self) {
        let Some(board) = self.board() else {
            return;
        };
        let lone: Vec<String> = board
            .open_integration_steps()
            .into_iter()
            .map(|(plan_id, _step)| plan_id)
            .collect();
        let mut waiting = lone.clone();
        if let Ok(plans) = board.list() {
            for plan in plans
                .into_iter()
                .filter(|plan| plan.status == BoardStatus::Open)
            {
                if waiting.contains(&plan.id) {
                    continue;
                }
                let evidence = self.close_evidence(&plan.id).await;
                if board.awaits_lead_check(&plan.id, &evidence) {
                    waiting.push(plan.id);
                }
            }
        }
        if waiting.is_empty() {
            return;
        }
        let all_lone = waiting.iter().all(|plan_id| lone.contains(plan_id));
        let plans = waiting.join(", ");
        let subject = if all_lone {
            format!("Only the Integration check step is left in plan(s) {plans}")
        } else {
            format!("Plan(s) {plans} wait only on a lead check")
        };
        match self.start_checks(None, false, false).await {
            Ok((answer, _ahead)) => self.notify_lead(
                format!("integration-check:{}", now_key()),
                format!("{subject}, so Mnemo started another lead check. {answer}"),
            ),
            Err(error) if error == LEAD_CHECK_RUNNING => self
                .check_runs
                .lead_check_pending
                .store(true, std::sync::atomic::Ordering::SeqCst),
            Err(error) => self.notify_lead(
                format!("integration-check:{}", now_key()),
                format!(
                    "{subject}, but Mnemo could not start another lead check: {error}. Run team_run_checks, or verify the combined result and plan_step_done."
                ),
            ),
        }
    }

    /// Start the run and answer with the tool's text and the number of local
    /// check runs ahead of it in the machine's line. The run waits for its
    /// turn inside the spawned task, so this answers at once; the worker's
    /// claim is taken before the spawn, so the worker refuses a merge while
    /// its run waits.
    ///
    /// `train` marks a worker's run for its missing checks
    /// ([`TeamRuntime::start_missing_checks`]) or an explicit run of a reviewed
    /// worker ([`TeamRuntime::run_checks_tool`]): a local one takes a seat that a
    /// merge train may fill ([`super::merge_train`]); remote runs never do.
    pub(super) fn start_checks<'a>(
        &'a self,
        worker_id: Option<&'a str>,
        train: bool,
        on_request: bool,
    ) -> BoxFuture<'a, Result<(String, usize), String>> {
        Box::pin(async move {
            let Some(worker_id) = worker_id else {
                // The lead branch is checked with the lead's own list: worker
                // and lead scope, plus on_request ones when asked.
                let all = load_check_commands(&self.workspace_root);
                let scopes = load_check_scopes(&self.workspace_root);
                let commands = if on_request {
                    scoped(&all, &scopes, CheckAudience::LeadOnRequest)
                } else {
                    lead_check_commands(&self.workspace_root)
                };
                let mut notes = lead_scope_notes(&all, &commands, &scopes);
                notes.extend(lane_notes(&load_check_lanes(&self.workspace_root)));
                if commands.is_empty() {
                    return Err(NO_CHECKS.to_string());
                }
                let Some(guard) = self.check_runs.claim(LEAD_KEY) else {
                    return Err(LEAD_CHECK_RUNNING.to_string());
                };
                let tip = phase3::tip(&*self.git, &self.workspace_root).await?;
                let branch = current_branch(&*self.git, &self.workspace_root).await
                    .map_err(|error| format!("cannot read the lead branch: {error}"))?;
                let ctx = self.check_ctx();
                let started = format!("{branch} at {}", short(&tip));
                let signals = ctx.signals.clone();
                let (ticket, ahead) = self.check_runs.enqueue(LEAD_KEY);
                let run = tokio::spawn(async move {
                    ctx.run_lead(tip, branch, (commands, notes), guard, ticket).await
                });
                supervise(
                    signals,
                    "lead".to_string(),
                    "Mnemo's check run on the lead branch stopped unexpectedly; nothing was recorded. Run team_run_checks again.".to_string(),
                    run,
                );
                return Ok((
                    format!(
                        "Mnemo is running the checks on a snapshot of {started}{}; a notice follows. Nothing is recorded on any worker; a pass is recorded on every plan whose merges it holds and may close them.",
                        queue_clause(ahead)
                    ),
                    ahead,
                ));
            };
            if on_request {
                return Err(ON_REQUEST_WITH_WORKER.to_string());
            }
            // The merge lock serializes this claim with every entry point that
            // takes the checkout (they check `proving_guard` after taking it).
            let _lock = self.merge_lock.lock().await;
            let worker = self.worker(worker_id).await?;
            if worker.kind != "implementation" {
                return Err("only implementation workers are checked".to_string());
            }
            if matches!(
                worker.status,
                WorkerStatus::Merging | WorkerStatus::Merged | WorkerStatus::Cancelled
            ) {
                return Err(format!(
                    "worker '{worker_id}' is {:?}; its tip can no longer be checked",
                    worker.status
                ));
            }
            if self.proving.is_active(worker_id) {
                return Err(super::proving::proving_error(worker_id));
            }
            if self.check_runs.is_active(worker_id) {
                return Err(self.check_runs.busy_error(worker_id));
            }
            if self.worker_is_busy(worker_id).await {
                return Err(format!(
                    "worker '{worker_id}' is busy; the checks run in its checkout while it is idle"
                ));
            }
            let Some(guard) = self.check_runs.claim(worker_id) else {
                return Err(self.check_runs.busy_error(worker_id));
            };
            if let Some(remote) = worker.remote.clone() {
                // A remote worker's checkout lives on its node: take the
                // authoritative tip from the node and refuse a node tree the
                // worker still edits. The hub shadow follows that tip.
                let sync = self.sync_remote(worker_id).await?;
                if !sync.dirty.is_empty() {
                    return Err(super::proving::dirty_remote_error(
                        worker_id,
                        worker.host_label(),
                        &sync.dirty,
                    ));
                }
                let tip = sync.tip;
                // The hub shadow holds the node's tip: the branch's own list
                // is read there, through the git seam.
                let commands = self.worker_commands(&worker.worktree, &tip).await?;
                self.check_runs.note_run(worker_id, &tip, &commands);
                let ctx = self.check_ctx();
                let id = worker_id.to_string();
                let started = short(&tip).to_string();
                let signals = ctx.signals.clone();
                let host = remote.node_name.clone();
                let stopped = format!(
                    "worker_id={worker_id}\nMnemo's check run for {worker_id} on host {host} stopped unexpectedly; nothing was recorded. Run team_run_checks again."
                );
                let run = tokio::spawn(async move {
                    ctx.run_worker_remote(&id, remote, tip, commands, guard)
                        .await
                });
                supervise(signals, worker_id.to_string(), stopped, run);
                return Ok((
                    format!(
                        "Mnemo is running the checks for {worker_id} at {started} on host {host}; a notice follows and records each command on that tip."
                    ),
                    0,
                ));
            }
            if phase3::require_clean(&*self.git, &worker.worktree, "worker").await.is_err() {
                return Err(dirty_error(worker_id));
            }
            let tip = self.worker_tip(&worker).await?;
            let worktree = worker.worktree.clone();
            let commands = self.worker_commands(&worktree, &tip).await?;
            self.check_runs.note_run(worker_id, &tip, &commands);
            let ctx = self.check_ctx();
            let id = worker_id.to_string();
            let started = short(&tip).to_string();
            let signals = ctx.signals.clone();
            let stopped = format!(
                "worker_id={worker_id}\nMnemo's check run for {worker_id} stopped unexpectedly; nothing was recorded. Run team_run_checks again."
            );
            // Only the place in line is taken here; the wait for the turn
            // happens in the spawned run, never under the merge lock.
            let (ticket, ahead) = self.check_runs.enqueue(worker_id);
            self.check_runs.remember(worker_id, &tip, train);
            let run = if train {
                // The seat is taken right after the place in line, under the
                // merge lock, so the seats keep the line's order.
                let seat = self.check_runs.train.sit(Seat {
                    worker_id: id,
                    worktree,
                    tip,
                    commands,
                    guard,
                });
                tokio::spawn(async move { ctx.run_seated(seat, ticket).await })
            } else {
                tokio::spawn(async move {
                    ctx.run_worker(&id, worktree, tip, commands, guard, ticket)
                        .await
                })
            };
            supervise(signals, worker_id.to_string(), stopped, run);
            Ok((
                format!(
                    "Mnemo is running the checks for {worker_id} at {started}{}; a notice follows and records each command on that tip.",
                    queue_clause(ahead)
                ),
                ahead,
            ))
        })
    }

    /// The commands a worker's `tip` is checked with, read from `checkout`
    /// (its checkout, or a remote worker's hub shadow): the lead's list plus
    /// what only the branch adds ([`branch_checks`]). The same list decides
    /// the run, a review's missing checks and the merge.
    pub(super) async fn check_list_at(&self, checkout: &Path, tip: &str) -> Vec<String> {
        branch_checks(&*self.git, &self.workspace_root, checkout, tip)
            .await
            .commands
    }

    /// [`TeamRuntime::check_list_at`], refused when nothing is configured.
    async fn worker_commands(&self, checkout: &Path, tip: &str) -> Result<Vec<String>, String> {
        let commands = self.check_list_at(checkout, tip).await;
        if commands.is_empty() {
            return Err(NO_CHECKS.to_string());
        }
        Ok(commands)
    }

    /// After a review with no open findings: start the missing checks. The
    /// answer is the line the `team_review` result appends, `None` when no run
    /// was needed or none could start.
    pub(super) fn start_missing_checks<'a>(
        &'a self,
        reviewed: &'a WorkerRecord,
    ) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move {
            if reviewed.kind != "implementation"
                || reviewed.findings.iter().any(|finding| finding.status == "open")
            {
                return None;
            }
            let tip = reviewed.review.as_ref()?.tip.clone();
            let commands = self.check_list_at(&reviewed.worktree, &tip).await;
            first_unpassed(&commands, &reviewed.checks, &tip)?;
            match self.start_checks(Some(&reviewed.id), true, false).await {
                Ok((_, ahead)) => Some(format!(
                    "Mnemo is running the missing checks at {}{}; merge after its notice.",
                    short(&tip),
                    queue_clause(ahead)
                )),
                // A dirty checkout is the lead's to know: the review result says so.
                Err(error) if is_dirty_refusal(&error, &reviewed.id) => Some(error),
                Err(error) => {
                    eprintln!("team: the missing checks of {} did not start: {error}", reviewed.id);
                    None
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scopes_of(text: &str) -> CheckScopes {
        let root = tempfile::tempdir().expect("workspace");
        std::fs::create_dir_all(root.path().join(".coding")).expect("coding dir");
        std::fs::write(root.path().join(".coding/checks.toml"), text).expect("checks.toml");
        load_check_scopes(root.path())
    }

    const SCOPED: &str = "commands = []\n[scope]\n\"b\" = \"lead\"\n\"c\" = \"on_request\"\n";

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|name| (*name).to_string()).collect()
    }

    /// A plain lead check adds lead-scope commands and leaves on_request ones out.
    #[test]
    fn scoped_lead_adds_lead_commands_not_on_request() {
        crate::mnemo2::test_budget::within_budget_sync("scoped_lead_adds_lead_commands_not_on_request", move || {
            let scopes = scopes_of(SCOPED);
            let all = names(&["a", "b", "c", "d"]);
            assert_eq!(scoped(&all, &scopes, CheckAudience::Lead), names(&["a", "b", "d"]));
            assert_eq!(scoped(&all, &scopes, CheckAudience::Worker), names(&["a", "d"]));
        });
    }

    /// The lead notice names the on_request commands it left out in one line,
    /// and says so when the `[scope]` table is malformed; a run that kept
    /// everything says nothing.
    #[test]
    fn lead_notes_name_left_out_commands_and_a_malformed_table() {
        crate::mnemo2::test_budget::within_budget_sync("lead_notes_name_left_out_commands_and_a_malformed_table", move || {
            let scopes = scopes_of(SCOPED);
            let all = names(&["a", "b", "c"]);
            let run = scoped(&all, &scopes, CheckAudience::Lead);
            assert_eq!(
                lead_scope_notes(&all, &run, &scopes),
                vec!["Not run (on request only): c".to_string()]
            );
            let everything = scoped(&all, &scopes, CheckAudience::LeadOnRequest);
            assert!(lead_scope_notes(&all, &everything, &scopes).is_empty());
            let bad = scopes_of("commands = []\n[scope]\n\"b\" = \"sometimes\"\n");
            let notes = lead_scope_notes(&all, &all, &bad);
            assert_eq!(notes.len(), 1, "{notes:?}");
            assert!(notes[0].starts_with("The [scope] table of .coding/checks.toml is malformed ("), "{notes:?}");
            assert!(notes[0].ends_with("it was ignored and every command ran as a worker check."), "{notes:?}");
            // Worker and train runs carry the same malformed note, nothing else.
            assert_eq!(scope_notes(&bad), notes);
            assert!(scope_notes(&scopes).is_empty());
        });
    }

    /// A flaky test reruns in its command's own lane, so it builds in the
    /// target folder the failing run used; a main-lane or branch-only command
    /// reruns in the main lane.
    #[test]
    fn a_flake_rerun_uses_the_commands_lane() {
        crate::mnemo2::test_budget::within_budget_sync("a_flake_rerun_uses_the_commands_lane", move || {
            let root = tempfile::tempdir().expect("workspace");
            std::fs::create_dir_all(root.path().join(".coding")).expect("coding dir");
            std::fs::write(
                root.path().join(".coding/checks.toml"),
                "commands = [\"cargo test --no-fail-fast\", \"cargo test -p side --no-fail-fast\"]\n\
                 [lanes]\n\"cargo test -p side --no-fail-fast\" = \"side\"\n\"cargo test -p other\" = \"other\"\n",
            )
            .expect("checks.toml");
            let failing = names(&["a::one", "b::two"]);

            let (commands, lanes) = rerun_plan(root.path(), "cargo test -p side --no-fail-fast", &failing);
            assert_eq!(commands, names(&["cargo test -p side --no-fail-fast -- --exact a::one b::two"]));
            assert_eq!(lanes, names(&["side"]));
            let (_, lanes) = rerun_plan(root.path(), "cargo test --no-fail-fast", &failing);
            assert_eq!(lanes, names(&[MAIN_LANE]));
            // Only the branch adds it: the lead's lane entry does not apply.
            let (_, lanes) = rerun_plan(root.path(), "cargo test -p other", &failing);
            assert_eq!(lanes, names(&[MAIN_LANE]));

            std::fs::write(
                root.path().join(".coding/checks.toml"),
                "commands = [\"cargo test -p side --no-fail-fast\"]\n[lanes]\n\"cargo test -p side --no-fail-fast\" = \"Side\"\n",
            )
            .expect("checks.toml");
            let (_, lanes) = rerun_plan(root.path(), "cargo test -p side --no-fail-fast", &failing);
            assert_eq!(lanes, names(&[MAIN_LANE]), "a malformed table runs everything in main");
            let notes = lane_notes(&load_check_lanes(root.path()));
            assert_eq!(notes.len(), 1, "{notes:?}");
            assert!(notes[0].starts_with("The [lanes] table of .coding/checks.toml is malformed ("), "{notes:?}");
            assert!(notes[0].ends_with("it was ignored and the commands ran one after another."), "{notes:?}");
        });
    }

    /// A train member's detail for a skipped command leads with the reason.
    #[test]
    fn a_skipped_train_command_detail_leads_with_the_reason() {
        crate::mnemo2::test_budget::within_budget_sync("a_skipped_train_command_detail_leads_with_the_reason", move || {
            use super::super::merge_train::member_check_detail;
            assert_eq!(
                member_check_detail(true, "skipped: no changed file matches its paths", "passed on merge train abc with x"),
                "skipped: no changed file matches its paths; passed on merge train abc with x"
            );
            assert_eq!(
                member_check_detail(false, "exit 0, 1s", "passed on merge train abc with x"),
                "passed on merge train abc with x"
            );
        });
    }

    /// `on_request` keeps every command, in order.
    #[test]
    fn scoped_lead_on_request_keeps_every_command() {
        crate::mnemo2::test_budget::within_budget_sync("scoped_lead_on_request_keeps_every_command", move || {
            let scopes = scopes_of(SCOPED);
            let all = names(&["c", "a", "b"]);
            assert_eq!(scoped(&all, &scopes, CheckAudience::LeadOnRequest), all);
            // A malformed table is ignored: everything is a worker check.
            let bad = scopes_of("commands = []\n[scope]\n\"b\" = \"sometimes\"\n");
            assert_eq!(scoped(&all, &bad, CheckAudience::Worker), all);
        });
    }

    fn entry(command: &str, checkout: &Path) -> Value {
        json!({
            "command": command,
            "exit_code": 0,
            "tree_before": "tree",
            "tree_after": "tree",
            "cwd": checkout.display().to_string(),
        })
    }

    /// Run Git in `root`, returning its trimmed stdout; panic on failure.
    fn git_in(root: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(root)
            .output()
            .expect("git process");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// Write a fixture file, creating its directory.
    fn write(root: &Path, relative: &str, contents: &str) {
        let path = root.join(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("fixture directory");
        }
        std::fs::write(path, contents).expect("fixture file");
    }

    /// A check command that moves the checkout's HEAD (here: a detached train
    /// checkout switched onto a new branch, as a test running git in the
    /// enclosing repository did on 2026-11-28) fails the whole run with the
    /// HEAD error, records no outcome, skips the later commands, and leaves the
    /// checkout back where it was.
    // Real-git tier: Mnemo's check run spawns its commands in a real checkout.
    #[tokio::test]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn a_check_command_that_changes_head_fails_the_run() {
        let parent = flake_target_dir();
        let make = || tempfile::tempdir_in(&parent).expect("fixture folder");
        let (checkout_dir, config_dir) = (make(), make());
        let checkout = plain_path(&checkout_dir);
        git_in(&checkout, &["init", "-q", "-b", "main"]);
        git_in(&checkout, &["config", "user.name", "Head Test"]);
        git_in(&checkout, &["config", "user.email", "head@example.invalid"]);
        write(&checkout, "a.txt", "one\n");
        git_in(&checkout, &["add", "-A"]);
        git_in(&checkout, &["commit", "-qm", "base"]);
        let commit = git_in(&checkout, &["rev-parse", "HEAD"]);
        git_in(&checkout, &["checkout", "-q", "--detach", &commit]);
        let commands = vec![
            "git checkout -q -b wt/target".to_string(),
            "git config --file later.txt later.ran yes".to_string(),
        ];

        let result = run_all(&checkout, &commands, &plain_path(&config_dir)).await;

        let Err(error) = result else {
            panic!("a run whose command moved HEAD must fail, but it returned a report");
        };
        let short = &commit[..8];
        assert!(
            error.contains(&format!(
                "a check command changed the checkout's HEAD from a detached HEAD at {short} \
                 to branch wt/target at {short} (a test is touching the enclosing repository)"
            )),
            "{error}"
        );
        assert!(error.contains("restored"), "{error}");
        assert_eq!(git_in(&checkout, &["rev-parse", "--abbrev-ref", "HEAD"]), "HEAD");
        assert_eq!(git_in(&checkout, &["rev-parse", "HEAD"]), commit);
        assert!(
            !checkout.join("later.txt").exists(),
            "no command runs after HEAD moved"
        );
    }

    /// A fake checkout on the worker-like branch `wt/agent-guard` one commit
    /// past `main`'s base, under `target/`, and a config folder. The folders
    /// live as long as the returned guards.
    fn fake_guard_checkout() -> (
        Vec<tempfile::TempDir>,
        Arc<crate::mnemo2::git_fake::FakeGit>,
        PathBuf,
        PathBuf,
    ) {
        let parent = flake_target_dir();
        let make = || tempfile::tempdir_in(&parent).expect("fixture folder");
        let (checkout_dir, config_dir) = (make(), make());
        let checkout = plain_path(&checkout_dir);
        let config = plain_path(&config_dir);
        let fake = crate::mnemo2::git_fake::FakeGit::new();
        fake.seed(&checkout, "main", "base", &[("a.txt", "one
")]);
        fake.create_branch(&checkout, "wt/agent-guard");
        fake.commit_files(&checkout, "worker change", &[("change.txt", "change
")]);
        (vec![checkout_dir, config_dir], fake, checkout, config)
    }

    /// One Mnemo check run of `commands` in `checkout` through `git`.
    async fn run_all_on(
        git: Arc<crate::mnemo2::git_fake::FakeGit>,
        checkout: &Path,
        config: &Path,
    ) -> Result<RunReport, String> {
        let commands = vec!["git --version".to_string()];
        run_all_observed(git, checkout, &commands, &[], config, None, true).await
    }

    /// Plan be229950: an agent committing on the worker's branch while Mnemo
    /// checks it moves HEAD forward on the same branch. The run is discarded
    /// with the forward-move error, records nothing, and the branch keeps the
    /// new commit: nothing is switched or reset.
    #[tokio::test]
    async fn a_commit_landing_during_a_check_run_is_not_rewound() {
        crate::mnemo2::test_budget::within_budget("a_commit_landing_during_a_check_run_is_not_rewound", async move {
            let (_folders, fake, checkout, config) = fake_guard_checkout();
            let start = fake.tip(&checkout);
            // The guard reads HEAD once before the run and again after the
            // command: the commit lands in between, while the command runs.
            fake.commit_files_before("head", 2, &checkout, "agent commit", &[("agent.txt", "agent
")]);

            let result = run_all_on(fake.clone(), &checkout, &config).await;

            let Err(error) = result else {
                panic!("a run whose branch moved forward must fail, but it returned a report");
            };
            let landed = fake.tip(&checkout);
            assert_ne!(landed, start, "the agent's commit landed");
            assert!(
                error.contains(&format!(
                    "the branch wt/agent-guard moved forward from {} to {} during the run (a commit \
                     landed); the run was discarded and the branch left as it is",
                    &start[..8],
                    &landed[..8]
                )),
                "{error}"
            );
            assert_eq!(
                fake.current_branch(&checkout).await.expect("branch").as_deref(),
                Some("wt/agent-guard")
            );
            assert!(fake.calls_to("reset_keep").is_empty(), "nothing was reset");
            assert!(fake.calls_to("switch_branch").is_empty(), "nothing was switched");
            assert!(fake.calls_to("switch_detach").is_empty(), "nothing was detached");
        })
        .await;
    }

    /// A command that switches the checkout to another branch is still put
    /// back, as before plan be229950, and the run fails with the HEAD error.
    #[tokio::test]
    async fn a_branch_switch_during_a_check_run_is_still_restored() {
        crate::mnemo2::test_budget::within_budget("a_branch_switch_during_a_check_run_is_still_restored", async move {
            let (_folders, fake, checkout, config) = fake_guard_checkout();
            let start = fake.tip(&checkout);
            fake.checkout_branch_before("head", 2, &checkout, "main");

            let result = run_all_on(fake.clone(), &checkout, &config).await;

            let Err(error) = result else {
                panic!("a run whose command switched the branch must fail, but it returned a report");
            };
            assert!(
                error.contains("a check command changed the checkout's HEAD from branch wt/agent-guard at "),
                "{error}"
            );
            assert!(
                error.contains(&format!("the checkout was restored to branch wt/agent-guard at {}", &start[..8])),
                "{error}"
            );
            assert_eq!(
                fake.current_branch(&checkout).await.expect("branch").as_deref(),
                Some("wt/agent-guard")
            );
            assert_eq!(fake.tip(&checkout), start);
            assert_eq!(fake.calls_to("switch_branch").len(), 1, "the guard switched back");
        })
        .await;
    }

    /// A heal note rides in the headline with parentheses of its own (plan
    /// ebcbdbef): the headline ends at the `)` that closes the opening one, not
    /// at the first `)`.
    #[test]
    fn a_headline_with_inner_parentheses_is_kept_whole() {
        crate::mnemo2::test_budget::within_budget_sync("a_headline_with_inner_parentheses_is_kept_whole", move || {
            let note = "healed a broken incremental cache (cleaned 3 crates, restarted sccache) and retried";
            let commands = vec!["cargo test".to_string(), "cargo clippy".to_string()];
            let text = format!(
                "PASS cargo test (exit 0, 512.3s; {note}) - changed files; not recorded\n\n\
                 FAIL cargo clippy (exit 101, 9.0s; healed a broken incremental cache (cleaned 2 crates: a, b; sccache not restarted) and retried, but the heal did not help)\nerror: boom\n\n\
                 1 passed, 1 failed"
            );
            let blocks = parse_blocks(&commands, &text);
            let first = blocks[0].as_ref().expect("the first block");
            assert_eq!(first.headline, format!("exit 0, 512.3s; {note}"));
            let second = blocks[1].as_ref().expect("the second block");
            assert_eq!(
                second.headline,
                "exit 101, 9.0s; healed a broken incremental cache (cleaned 2 crates: a, b; sccache not restarted) and retried, but the heal did not help"
            );
            assert_eq!(second.failing, "error: boom");
            // A plain headline is unchanged, and parentheses that never close
            // run to the end of the line.
            let plain = parse_blocks(
                &["cargo test".to_string()],
                "FAIL cargo test (exit 1, 2.0s)\nerror: x\n\n0 passed, 1 failed",
            );
            assert_eq!(plain[0].as_ref().expect("plain").headline, "exit 1, 2.0s");
            let unbalanced = parse_blocks(
                &["cargo test".to_string()],
                "FAIL cargo test (exit 1, 2.0s; healed (cleaned 1 crate and retried\nerror: x\n\n0 passed, 1 failed",
            );
            assert_eq!(
                unbalanced[0].as_ref().expect("unbalanced").headline,
                "exit 1, 2.0s; healed (cleaned 1 crate and retried"
            );
        })
    }

    /// An outcome per data entry, a cut-off block never reads as a clean run,
    /// a command with no entry is named, and neither (nor an empty list) is
    /// ever all-passed, so the notice never says to merge.
    #[test]
    fn cut_off_and_missing_results_never_say_merge() {
        crate::mnemo2::test_budget::within_budget_sync("cut_off_and_missing_results_never_say_merge", move || {
            let dir = tempfile::tempdir().expect("checkout");
            let commands: Vec<String> = ["git --version", "git status", "git log"]
                .iter()
                .map(|command| command.to_string())
                .collect();
            // The text carries the first command's block only; the data carries
            // the first two commands; the third has no entry at all.
            let result = ToolResult {
                success: true,
                output: "PASS git --version (exit 0, 0.1s)\n\n1 passed, 0 failed".to_string(),
                data: Some(json!({"checks": [
                    entry("git --version", dir.path()),
                    entry("git status", dir.path()),
                ]})),
            };
            let report = build_report(dir.path(), &commands, &json!({}), &result).expect("a report");
            assert_eq!(report.outcomes.len(), 2, "{:?}", report.outcomes);
            assert!(report.outcomes[0].passed);
            let cut = &report.outcomes[1];
            assert_eq!(cut.command, "git status");
            assert_eq!(cut.detail(), "run by Mnemo: exit 0; its output was cut off");
            assert_eq!(report.missing, vec!["git log".to_string()]);
            assert!(!report.all_passed(), "a missing command is never a pass");
            let notice = CheckCtx::notice_text(None, "subject", &report, "NEXT");
            assert!(
                notice.contains("NO RESULT git log (the tool returned no entry)"),
                "{notice}"
            );
            // All three entries present and counted: only then does it pass.
            let complete = RunReport {
                outcomes: report.outcomes.clone(),
                missing: Vec::new(),
                notes: Vec::new(),
            };
            assert!(complete.all_passed());
            let empty = RunReport {
                outcomes: Vec::new(),
                missing: Vec::new(),
                notes: Vec::new(),
            };
            assert!(!empty.all_passed(), "an empty list is never a pass");
        });
    }

    /// A remote worker's checks run on its node, are recorded at the NODE's tip,
    /// and leave the hub shadow on that same tip — the checkout review, diff and
    /// merge read.
    // Real-git tier: the remote rig runs a real hub and node, whose repository work is real git.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn remote_check_run_records_at_node_tip() {
        let rig = remote_testkit::Rig::start().await;
        let (record, remote, tip) = rig.worker_on_node("abcd1234", true).await;
        // A command every host has, so the test measures the run and not the
        // node's toolchain.
        write(
            rig.root.path(),
            ".coding/checks.toml",
            "commands = [\"git --version\"]\n",
        );
        let team = rig.team().await;
        team.records.lock().await.push(record.clone());
        // The notice is posted after the checks are recorded AND the shadow is
        // synced onto the tip they measured; wait for it so the node outlives
        // the whole run.
        let mut signals = team.signals.subscribe();

        let started = team
            .run_checks_tool(Some("abcd1234"))
            .await
            .expect("start the remote check run");
        assert!(started.contains("on host node-a"), "{started}");
        let notice = tokio::time::timeout(std::time::Duration::from_secs(120), async {
            loop {
                match signals.recv().await {
                    Ok(BoardSignal::Notice { key, text })
                        if key.starts_with("checks:abcd1234:") =>
                    {
                        return text;
                    }
                    Ok(_) => continue,
                    Err(error) => panic!("the board signal channel closed: {error}"),
                }
            }
        })
        .await
        .expect("the check run posts its notice");
        assert!(notice.contains("on host node-a"), "{notice}");
        assert!(!notice.contains("could not"), "{notice}");

        let checks = team
            .records
            .lock()
            .await
            .iter()
            .find(|record| record.id == "abcd1234")
            .map(|record| record.checks.clone())
            .expect("the worker record");
        assert_eq!(checks.len(), 1, "{checks:?}");
        assert_eq!(checks[0].name, "git --version");
        assert_eq!(checks[0].status, "passed");
        assert_eq!(checks[0].tip, tip, "recorded at the node's tip");

        let shadow = record.worktree.clone();
        assert_eq!(
            phase3::tip(&mnemo::project::git_seam::CliGit, &shadow).await.expect("the shadow tip"),
            tip,
            "the hub shadow holds the tip the checks measured"
        );
        let node_checkout = std::path::PathBuf::from(&remote.path);
        assert_eq!(
            crate::mnemo2::phase3::tip(&mnemo::project::git_seam::CliGit, &node_checkout)
                .await
                .expect("the node tip"),
            tip,
            "the node checkout stayed at its tip"
        );
    }

    /// A remote worker's checks cost its node's CPU, so its run never waits in
    /// this machine's line of check runs, even while a local run holds it.
    // Real-git tier: the remote rig runs a real hub and node, whose repository work is real git.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn a_remote_worker_run_does_not_wait_for_the_local_lock() {
        let rig = remote_testkit::Rig::start().await;
        let (record, _remote, _tip) = rig.worker_on_node("abcd1235", true).await;
        write(
            rig.root.path(),
            ".coding/checks.toml",
            "commands = [\"git --version\"]\n",
        );
        let team = rig.team().await;
        team.records.lock().await.push(record.clone());
        // A local run holds the machine: the in-process permit and the
        // machine-wide lock.
        let (mut local, ahead) = team.check_runs.enqueue("@blocker");
        assert_eq!(ahead, 0);
        local.wait(&team.config_dir).await;
        let mut signals = team.signals.subscribe();
        let started = team
            .run_checks_tool(Some("abcd1235"))
            .await
            .expect("start the remote check run");
        assert!(!started.contains("queued behind"), "{started}");
        assert_eq!(team.check_runs.queued_for_test(), vec!["@blocker".to_string()]);
        let notice = tokio::time::timeout(std::time::Duration::from_secs(120), async {
            loop {
                match signals.recv().await {
                    Ok(BoardSignal::Notice { key, text })
                        if key.starts_with("checks:abcd1235:") =>
                    {
                        return text;
                    }
                    Ok(_) => continue,
                    Err(error) => panic!("the board signal channel closed: {error}"),
                }
            }
        })
        .await
        .expect("the remote run finishes while the local machine is held");
        assert!(notice.contains("1 passed, 0 failed"), "{notice}");
        assert!(!notice.contains("waited"), "{notice}");
        drop(local);
        assert!(team.check_runs.queued_for_test().is_empty());
    }

    /// The finished notice names a machine wait only when it lost real time,
    /// right after the worker header.
    #[test]
    fn the_wait_note_follows_the_header() {
        crate::mnemo2::test_budget::within_budget_sync("the_wait_note_follows_the_header", move || {
            let text = "worker_id=w1\nMnemo ran the checks for w1 at abc: 1 passed, 0 failed.".to_string();
            assert_eq!(
                with_wait_note(text.clone(), Some("worker_id=w1"), Duration::from_secs(1)),
                text
            );
            assert_eq!(
                with_wait_note(text, Some("worker_id=w1"), Duration::from_secs(80)),
                "worker_id=w1\nMnemo waited 1m20s for the machine's check run.\nMnemo ran the checks for w1 at abc: 1 passed, 0 failed."
            );
            assert_eq!(
                with_wait_note("lead text".to_string(), None, Duration::from_secs(5)),
                "Mnemo waited 5s for the machine's check run.\nlead text"
            );
            assert_eq!(check_run_heavy_slots(1), 1);
            assert_eq!(check_run_heavy_slots(2), 1);
            assert_eq!(check_run_heavy_slots(4), 3);
        });
    }

    /// A remote worker whose node checkout is dirty: the review result carries
    /// the refusal (naming host and files), not a silent skip.
    // Real-git tier: the remote rig runs a real hub and node, whose repository work is real git.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn review_reports_the_dirty_remote_refusal() {
        let rig = remote_testkit::Rig::start().await;
        let (mut record, remote, tip) = rig.worker_on_node("abcd1234", true).await;
        write(
            rig.root.path(),
            ".coding/checks.toml",
            "commands = [\"git --version\"]\n",
        );
        record.review = Some(crate::mnemo2::phase3::ReviewRecord {
            summary: "reviewed".into(),
            tip,
            reviewed_at_ms: 1,
            evidence: None,
            lane: None,
        });
        let team = rig.team().await;
        team.records.lock().await.push(record.clone());
        std::fs::write(
            std::path::PathBuf::from(&remote.path).join("half-done.txt"),
            "not committed\n",
        )
        .expect("dirty the node checkout");

        let line = team
            .start_missing_checks(&record)
            .await
            .expect("the refusal reaches the review result");
        assert!(
            line.contains("worker 'abcd1234' has uncommitted changes on host 'node-a'"),
            "{line}"
        );
        assert!(line.contains("half-done.txt"), "{line}");
        assert!(is_dirty_refusal(&line, "abcd1234"));
        assert!(!is_dirty_refusal(&line, "other"));
    }

    /// A remote check run of a command the host lacks marks the host Failed,
    /// with a reason that names the missing tool.
    // Real-git tier: the remote rig runs a real hub and node, whose repository work is real git.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn remote_check_run_marks_the_host_failed_on_a_missing_command() {
        let rig = remote_testkit::Rig::start().await;
        let (record, _remote, _tip) = rig.worker_on_node("abcd1234", true).await;
        write(
            rig.root.path(),
            ".coding/checks.toml",
            "commands = [\"mnemo-no-such-tool --version\"]\n",
        );
        let team = rig.team().await;
        team.records.lock().await.push(record.clone());
        let mut signals = team.signals.subscribe();
        team.run_checks_tool(Some("abcd1234"))
            .await
            .expect("start the remote check run");
        tokio::time::timeout(std::time::Duration::from_secs(120), async {
            loop {
                match signals.recv().await {
                    Ok(BoardSignal::Notice { key, .. }) if key.starts_with("checks:abcd1234:") => {
                        return;
                    }
                    Ok(_) => continue,
                    Err(error) => panic!("the board signal channel closed: {error}"),
                }
            }
        })
        .await
        .expect("the check run posts its notice");

        let commands = worker_scope_commands(rig.root.path());
        let hash = checks_hash(&commands);
        assert_eq!(
            team.remote.qualification(&rig.node_id, &hash),
            super::super::remote::Qualification::Failed
        );
        let reason = team
            .remote
            .host_states()
            .get(&rig.node_id)
            .and_then(|state| state.reason.clone())
            .expect("a failed host carries a reason");
        assert!(reason.contains("mnemo-no-such-tool"), "{reason}");
    }

    /// The folder the flake tests keep every fixture in: the workspace's own
    /// `target/`, never the system temp folder.
    fn flake_target_dir() -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("target")
            .join("flake-tests");
        std::fs::create_dir_all(&dir).expect("flake test folder");
        dir.canonicalize().expect("flake test folder path")
    }

    /// A folder's path without Windows' verbatim prefix, which a shell command
    /// cannot take.
    fn plain_path(dir: &tempfile::TempDir) -> PathBuf {
        let path = dir.path().canonicalize().expect("folder path");
        PathBuf::from(path.to_string_lossy().trim_start_matches(r"\\?\"))
    }

    /// One flake scenario's folders under `target/`: a tiny test crate (outside
    /// the checkout, so its build never changes the checkout's tree), a git
    /// checkout to run its `cargo test` in, a project root for the backlog, and
    /// a config dir.
    struct FlakeRig {
        _folders: Vec<tempfile::TempDir>,
        fixture: PathBuf,
        checkout: PathBuf,
        root: PathBuf,
        config: PathBuf,
    }

    impl FlakeRig {
        /// A rig whose crate has `lib_rs` as its library.
        fn new(lib_rs: &str) -> Self {
            let parent = flake_target_dir();
            let make = || tempfile::tempdir_in(&parent).expect("fixture folder");
            let (fixture, checkout, root, config) = (make(), make(), make(), make());
            let rig = Self {
                fixture: plain_path(&fixture),
                checkout: plain_path(&checkout),
                root: plain_path(&root),
                config: plain_path(&config),
                _folders: vec![fixture, checkout, root, config],
            };
            assert!(
                !rig.fixture.to_string_lossy().contains(char::is_whitespace),
                "the fixture path is typed into a command"
            );
            write(
                &rig.fixture,
                "Cargo.toml",
                "[package]\nname = \"flake_fixture\"\nversion = \"0.0.0\"\nedition = \"2021\"\n\n[workspace]\n",
            );
            write(&rig.fixture, "src/lib.rs", lib_rs);
            git_in(&rig.checkout, &["init", "-q", "-b", "main"]);
            git_in(&rig.checkout, &["config", "user.name", "Flake Test"]);
            git_in(&rig.checkout, &["config", "user.email", "flake@example.invalid"]);
            git_in(&rig.checkout, &["config", "core.autocrlf", "false"]);
            write(&rig.checkout, "src/a.rs", "first\n");
            git_in(&rig.checkout, &["add", "-A"]);
            git_in(&rig.checkout, &["commit", "-qm", "base"]);
            rig
        }

        /// The check command: a real `cargo test` of the fixture crate, with
        /// `flags` before the manifest path.
        fn command_with(&self, flags: &str) -> String {
            let manifest = self.fixture.join("Cargo.toml").display().to_string();
            format!(
                "cargo test {flags}--manifest-path {}",
                manifest.replace('\\', "/")
            )
        }

        /// The first run of the check, as the check run records it.
        async fn first_run(&self) -> RunReport {
            self.first_run_of(&self.command_with("--no-fail-fast ")).await
        }

        /// The first run of `command`.
        async fn first_run_of(&self, command: &str) -> RunReport {
            run_all(&self.checkout, &[command.to_string()], &self.config)
                .await
                .expect("the first run")
        }

        /// The flake rerun on a report, as worker `w1`.
        async fn rerun(&self, report: &mut RunReport) {
            rerun_flakes(
                mnemo::project::git_seam::cli_git(),
                &self.checkout,
                &self.root,
                "w1",
                &self.config,
                report,
            )
            .await;
        }

        /// The titles of the project's backlog ideas.
        fn backlog_titles(&self) -> Vec<String> {
            backlog::read_items(&backlog::backlog_file(&self.root))
                .into_iter()
                .filter_map(|item| item.text.lines().next().map(str::to_string))
                .collect()
        }
    }

    /// A test crate whose `flaky_once` fails the first time it runs (it makes
    /// `counter.txt`) and passes from then on, beside one steady test.
    const FLAKY_LIB: &str = "#[test]\nfn steady() {}\n\n#[test]\nfn flaky_once() {\n    let counter = std::path::Path::new(\"counter.txt\");\n    if !counter.exists() {\n        std::fs::write(counter, \"1\").unwrap();\n        panic!(\"first run\");\n    }\n}\n";

    /// A test that fails on the first run and passes on the rerun is recorded as
    /// a pass that says so, in the detail and the notice, and leaves one backlog
    /// item (not a second one on a later flake of the same test).
    // Real-git tier: Mnemo's check run spawns its commands in a real checkout.
    #[tokio::test]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn a_test_that_passes_on_rerun_records_a_flake_and_a_backlog_item() {
        let rig = FlakeRig::new(FLAKY_LIB);
        let mut report = rig.first_run().await;
        assert!(!report.outcomes[0].passed, "{:?}", report.outcomes);
        rig.rerun(&mut report).await;

        let outcome = &report.outcomes[0];
        assert!(outcome.passed, "{outcome:?}");
        assert!(report.all_passed());
        assert_eq!(outcome.flaky, vec!["flaky_once".to_string()]);
        let detail = outcome.detail();
        assert!(
            detail.starts_with("flaky: flaky_once failed, then passed on a rerun"),
            "{detail}"
        );
        assert!(
            detail.contains("-- --exact flaky_once"),
            "the rerun's own output: {detail}"
        );
        let notice = CheckCtx::notice_text(None, "ran", &report, "Merge it.");
        assert!(
            notice.contains("flaky: flaky_once failed, then passed on a rerun"),
            "{notice}"
        );
        assert!(notice.contains("1 passed, 0 failed"), "{notice}");

        assert_eq!(
            rig.backlog_titles(),
            vec!["Flaky test: flaky_once".to_string()]
        );
        let items = backlog::read_items(&backlog::backlog_file(&rig.root));
        assert!(items[0].text.contains("worker: w1"), "{}", items[0].text);
        assert!(
            items[0].text.contains("flaky_once ... FAILED"),
            "{}",
            items[0].text
        );

        // The same flake again: the open item is not duplicated.
        std::fs::remove_file(rig.fixture.join("counter.txt")).expect("reset the counter");
        let mut again = rig.first_run().await;
        rig.rerun(&mut again).await;
        assert!(again.outcomes[0].passed, "{:?}", again.outcomes);
        assert_eq!(rig.backlog_titles().len(), 1, "{:?}", rig.backlog_titles());
    }

    /// A test that fails again on the rerun keeps the check failed, records no
    /// backlog item, and still shows the rerun's output.
    // Real-git tier: Mnemo's check run spawns its commands in a real checkout.
    #[tokio::test]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn a_test_that_fails_again_fails_the_check() {
        let rig =
            FlakeRig::new("#[test]\nfn always_fails() {\n    panic!(\"still broken\");\n}\n");
        let mut report = rig.first_run().await;
        rig.rerun(&mut report).await;

        let outcome = &report.outcomes[0];
        assert!(!outcome.passed, "{outcome:?}");
        assert!(outcome.flaky.is_empty(), "{outcome:?}");
        assert!(!report.all_passed());
        assert!(
            outcome.rerun_output.contains("-- --exact always_fails"),
            "{outcome:?}"
        );
        assert!(outcome.detail().contains("rerun:"), "{}", outcome.detail());
        assert!(rig.backlog_titles().is_empty());
    }

    /// A build error names no test: the command is not rerun and stays failed.
    // Real-git tier: Mnemo's check run spawns its commands in a real checkout.
    #[tokio::test]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn a_compile_error_is_not_rerun() {
        let rig = FlakeRig::new("#[test]\nfn broken() {\n    let x: u32 = \"text\";\n}\n");
        let mut report = rig.first_run().await;
        assert!(!report.outcomes[0].passed, "{:?}", report.outcomes);
        rig.rerun(&mut report).await;

        let outcome = &report.outcomes[0];
        assert!(!outcome.passed, "{outcome:?}");
        assert!(outcome.flaky.is_empty(), "{outcome:?}");
        assert!(
            outcome.rerun_output.is_empty(),
            "no rerun happened: {outcome:?}"
        );
        assert!(rig.backlog_titles().is_empty());
    }

    /// A unit test and a doctest both fail: the doctest's name has whitespace and
    /// is not parsed, so a rerun of the unit test alone could not vouch for the
    /// check. The failed counts (2) do not match the parsed names (1): no rerun.
    // Real-git tier: Mnemo's check run spawns its commands in a real checkout.
    #[tokio::test]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn a_doctest_plus_unit_failure_is_not_rerun() {
        let rig = FlakeRig::new(
            "/// ```\n/// panic!(\"doctest\");\n/// ```\npub fn documented() {}\n\n#[test]\nfn unit_fails() {\n    panic!(\"unit\");\n}\n",
        );
        let mut report = rig.first_run().await;
        assert!(!report.outcomes[0].passed, "{:?}", report.outcomes);
        rig.rerun(&mut report).await;

        let outcome = &report.outcomes[0];
        assert!(!outcome.passed, "{outcome:?}");
        assert!(outcome.flaky.is_empty(), "{outcome:?}");
        assert!(outcome.rerun_output.is_empty(), "no rerun: {outcome:?}");
        assert!(rig.backlog_titles().is_empty());
    }

    /// Without `--no-fail-fast` cargo stops at the first failing binary, so a
    /// passing filtered rerun could hide tests that never ran: not rerun.
    // Real-git tier: Mnemo's check run spawns its commands in a real checkout.
    #[tokio::test]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn a_command_without_no_fail_fast_is_not_rerun() {
        let rig = FlakeRig::new(FLAKY_LIB);
        let mut report = rig.first_run_of(&rig.command_with("")).await;
        assert!(!report.outcomes[0].passed, "{:?}", report.outcomes);
        rig.rerun(&mut report).await;

        let outcome = &report.outcomes[0];
        assert!(!outcome.passed, "{outcome:?}");
        assert!(outcome.rerun_output.is_empty(), "no rerun: {outcome:?}");
        assert!(rig.backlog_titles().is_empty());
    }

    /// A failed `cargo test` outcome whose display excerpt is `failing` and
    /// whose full output is `full`.
    fn failed_cargo_test(failing: &str, full: Option<&str>) -> CommandOutcome {
        CommandOutcome {
            command: "cargo test --workspace --no-fail-fast".to_string(),
            passed: false,
            headline: "exit 101, 9.0s".to_string(),
            failing: failing.to_string(),
            changed_files: false,
            skipped: false,
            flaky: Vec::new(),
            rerun_output: String::new(),
            full_output: full.map(str::to_string),
        }
    }

    /// The flake rerun reads the failing names and counts from the full
    /// output (plan f8088ffd step 21): an excerpt cut at its line cap, which
    /// lost names, still yields every named flake.
    #[test]
    fn a_truncated_excerpt_still_reruns_named_flakes() {
        crate::mnemo2::test_budget::within_budget_sync("a_truncated_excerpt_still_reruns_named_flakes", move || {
            let excerpt = "test a_lost_follow_up_still_finishes ... FAILED\nthread 'a_lost_follow_up_still_finishes' panicked at src/lib.rs:10:5:\n... (3 more diagnostic lines)";
            let full = "running 3 tests\ntest a_lost_follow_up_still_finishes ... FAILED\ntest steady ... ok\ntest team::merge_requires_tip_checks ... FAILED\n\nfailures:\n\n---- a_lost_follow_up_still_finishes stdout ----\nthread 'a_lost_follow_up_still_finishes' panicked at src/lib.rs:10:5:\nload\n\n---- team::merge_requires_tip_checks stdout ----\nindex.lock exists\n\nfailures:\n    a_lost_follow_up_still_finishes\n    team::merge_requires_tip_checks\n\ntest result: FAILED. 1 passed; 2 failed; 0 ignored; 0 measured; 0 filtered out\n\nerror: test failed, to rerun pass `--lib`\n";
            let outcome = failed_cargo_test(excerpt, Some(full));
            assert_eq!(
                rerun_candidates(&outcome),
                Some(vec![
                    "a_lost_follow_up_still_finishes".to_string(),
                    "team::merge_requires_tip_checks".to_string()
                ])
            );
        });
    }

    /// Every step-2 rule holds on the full output: an unnamed failure (a
    /// doctest's name has whitespace) makes the counts differ, a build error
    /// names no test, and an output whose head was cut (no full output) is
    /// never rerun.
    #[test]
    fn a_full_output_with_an_unnamed_failure_is_not_rerun() {
        crate::mnemo2::test_budget::within_budget_sync("a_full_output_with_an_unnamed_failure_is_not_rerun", move || {
            let excerpt = "test unit_fails ... FAILED";
            let doctest = "test unit_fails ... FAILED\n\nfailures:\n    unit_fails\n\ntest result: FAILED. 0 passed; 1 failed; 0 ignored\n\ntest src/lib.rs - documented (line 1) ... FAILED\n\nfailures:\n    src/lib.rs - documented (line 1)\n\ntest result: FAILED. 0 passed; 1 failed; 0 ignored\n";
            assert_eq!(rerun_candidates(&failed_cargo_test(excerpt, Some(doctest))), None);
            let build = "error[E0308]: mismatched types\ntest unit_fails ... FAILED\ntest result: FAILED. 0 passed; 1 failed; 0 ignored\n";
            assert_eq!(rerun_candidates(&failed_cargo_test(excerpt, Some(build))), None);
            let unsafe_name = "test a$(x) ... FAILED\ntest result: FAILED. 0 passed; 1 failed; 0 ignored\n";
            assert_eq!(rerun_candidates(&failed_cargo_test(excerpt, Some(unsafe_name))), None);
            // The excerpt alone names the test and its count, but without a
            // complete output nothing is rerun.
            let counted = "test unit_fails ... FAILED\ntest result: FAILED. 0 passed; 1 failed; 0 ignored";
            assert_eq!(rerun_candidates(&failed_cargo_test(counted, None)), None);
        });
    }

    /// Many flaky tests fill the excerpt past its line cap; the rerun still
    /// finds every one in the full output and records the check as a flake.
    // Real-git tier: Mnemo's check run spawns its commands in a real checkout.
    #[tokio::test]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn a_long_flaky_failure_list_is_rerun_end_to_end() {
        let names: Vec<String> = (1..=8).map(|n| format!("flaky_{n}")).collect();
        let lib: String = names
            .iter()
            .map(|name| {
                format!(
                    "#[test]\nfn {name}() {{\n    let counter = std::path::Path::new(\"{name}.txt\");\n    if !counter.exists() {{\n        std::fs::write(counter, \"1\").unwrap();\n        panic!(\"first run of {name}\");\n    }}\n}}\n\n"
                )
            })
            .collect();
        let rig = FlakeRig::new(&lib);
        let mut report = rig.first_run().await;
        let outcome = &report.outcomes[0];
        assert!(!outcome.passed, "{outcome:?}");
        assert!(
            outcome.failing.contains("more diagnostic lines)"),
            "the excerpt is cut at its cap: {}",
            outcome.failing
        );
        rig.rerun(&mut report).await;
        let outcome = &report.outcomes[0];
        assert!(outcome.passed, "{outcome:?}");
        let mut flaky = outcome.flaky.clone();
        flaky.sort();
        assert_eq!(flaky, names);
    }

    /// A realistic `cargo test --workspace --no-fail-fast` output as the check
    /// tool records it (stderr first, then stdout): two library tests overran
    /// the 10 s budget under load, and a later binary's test spawned a child
    /// that rejected `--no-such-flag` with libtest's own wording on the
    /// inherited stderr.
    const BUDGET_OVERRUN_OUTPUT: &str = "[stderr]\n   Compiling mnemo v0.1.0\n    Finished `test` profile [unoptimized + debuginfo] target(s) in 1m 02s\n     Running unittests src/lib.rs (target\\debug\\deps\\mnemo-1a2b.exe)\nerror: test failed, to rerun pass `-p mnemo --lib`\n     Running unittests src/bin/mnemo2_mcp.rs (target\\debug\\deps\\mnemo2_mcp-3c4d.exe)\nerror: Unrecognized option: 'no-such-flag'\n   Doc-tests mnemo\nerror: 1 target failed:\n    `-p mnemo --lib`\n\n[stdout]\n\nrunning 3 tests\ntest mnemo2::runtime::tests::a_slow_start ... FAILED\ntest mnemo2::runtime::tests::steady ... ok\ntest mnemo2::team::tests::a_slow_merge ... FAILED\n\nfailures:\n\n---- mnemo2::runtime::tests::a_slow_start stdout ----\n\nthread 'mnemo2::runtime::tests::a_slow_start' panicked at src\\mnemo2\\test_budget.rs:80:42:\na_slow_start exceeded the 10 s test budget\n\n---- mnemo2::team::tests::a_slow_merge stdout ----\n\nthread 'mnemo2::team::tests::a_slow_merge' panicked at src\\mnemo2\\test_budget.rs:57:30:\na_slow_merge exceeded the 10 s test budget\n\n\nfailures:\n    mnemo2::runtime::tests::a_slow_start\n    mnemo2::team::tests::a_slow_merge\n\ntest result: FAILED. 1 passed; 2 failed; 0 ignored; 0 measured; 0 filtered out; finished in 21.30s\n\n\nrunning 2 tests\ntest tests::a_delegated_hook_that_fails_hands_the_job_back ... ok\ntest tests::wait_args_parse ... ok\n\ntest result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.40s\n\n\nrunning 0 tests\n\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n\n";

    /// A child process's `error: Unrecognized option` line inside a test
    /// binary's run is that test's output, not the command rejecting its own
    /// arguments: the two budget overruns are still rerun (plan e2c09c46).
    #[test]
    fn a_childs_unrecognized_option_line_does_not_block_the_flake_rerun() {
        crate::mnemo2::test_budget::within_budget_sync("a_childs_unrecognized_option_line_does_not_block_the_flake_rerun", move || {
            let outcome = failed_cargo_test("test mnemo2::runtime::tests::a_slow_start ... FAILED", Some(BUDGET_OVERRUN_OUTPUT));
            assert_eq!(
                rerun_candidates(&outcome),
                Some(names(&[
                    "mnemo2::runtime::tests::a_slow_start",
                    "mnemo2::team::tests::a_slow_merge"
                ]))
            );
        });
    }

    /// A test binary that rejects its own arguments (a bad rerun filter) never
    /// prints its `running N tests` banner: that argument-parser line is still
    /// a harness error, and nothing is rerun.
    #[test]
    fn a_bad_rerun_filter_is_still_a_harness_error() {
        crate::mnemo2::test_budget::within_budget_sync("a_bad_rerun_filter_is_still_a_harness_error", move || {
            // One binary, which refused its arguments: no banner at all.
            let alone = "[stderr]\n     Running unittests src/lib.rs (target\\debug\\deps\\mnemo-1a2b.exe)\nerror: Unrecognized option: 'bogus'\nerror: test failed, to rerun pass `--lib`\n";
            assert!(is_build_or_harness_error(alone));
            // Two binaries: the first ran (and failed a test), the second
            // refused its arguments, so one banner for two headings.
            let second = "[stderr]\n     Running unittests src/lib.rs (target\\debug\\deps\\mnemo-1a2b.exe)\nerror: test failed, to rerun pass `--lib`\n     Running tests/flow.rs (target\\debug\\deps\\flow-5e6f.exe)\nerror: unexpected argument '--bogus' found\nerror: test failed, to rerun pass `--test flow`\n[stdout]\n\nrunning 2 tests\ntest unit_fails ... FAILED\ntest steady ... ok\n\nfailures:\n    unit_fails\n\ntest result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out\n";
            assert!(is_build_or_harness_error(second));
            assert_eq!(rerun_candidates(&failed_cargo_test("test unit_fails ... FAILED", Some(second))), None);
            // Every binary started: the same line is a test's child output.
            assert!(!is_build_or_harness_error(BUDGET_OVERRUN_OUTPUT));
            assert!(is_running_banner("running 1 test"));
            assert!(is_running_banner("running 12 tests"));
            assert!(!is_running_banner("running the tests"));
        });
    }

    /// A project root under `target/` for a backlog-only test.
    fn backlog_root() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir_in(flake_target_dir()).expect("backlog folder");
        let root = plain_path(&dir);
        (dir, root)
    }

    /// The titles of the backlog ideas under `root`.
    fn backlog_titles_at(root: &Path) -> Vec<String> {
        backlog::read_items(&backlog::backlog_file(root))
            .into_iter()
            .filter_map(|item| item.text.lines().next().map(str::to_string))
            .collect()
    }

    /// Several budget overruns that passed on the rerun make exactly one
    /// grouped backlog item naming the first ten; a later run's overruns do not
    /// add a second one while it is open.
    #[test]
    fn budget_overrun_flakes_make_one_backlog_item() {
        crate::mnemo2::test_budget::within_budget_sync("budget_overrun_flakes_make_one_backlog_item", move || {
            assert_eq!(
                budget_overrun_names(
                    BUDGET_OVERRUN_OUTPUT,
                    &names(&["mnemo2::runtime::tests::a_slow_start", "mnemo2::team::tests::a_slow_merge"])
                ),
                names(&["mnemo2::runtime::tests::a_slow_start", "mnemo2::team::tests::a_slow_merge"])
            );
            let (_dir, root) = backlog_root();
            let slow: Vec<String> = (1..=12).map(|n| format!("runtime::tests::slow_{n}")).collect();
            record_flaky_backlog_entries(&root, "w1", "cargo test --no-fail-fast", "excerpt", &slow, &slow);
            let titles = backlog_titles_at(&root);
            assert_eq!(titles.len(), 1, "{titles:?}");
            let shown: Vec<String> = slow.iter().take(10).cloned().collect();
            assert_eq!(
                titles[0],
                format!(
                    "12 tests exceeded the 10 s budget under load and passed on a rerun: {}, ...",
                    shown.join(", ")
                )
            );
            let items = backlog::read_items(&backlog::backlog_file(&root));
            assert!(items[0].text.contains("worker: w1"), "{}", items[0].text);
            assert!(items[0].text.contains("runtime::tests::slow_12"), "{}", items[0].text);

            let later = names(&["other::slow_a", "other::slow_b"]);
            record_flaky_backlog_entries(&root, "w2", "cargo test --no-fail-fast", "excerpt", &later, &later);
            assert_eq!(backlog_titles_at(&root), titles, "an open grouped item is not duplicated");
            assert!(is_budget_flake_title(&budget_flake_title(&names(&["one"]))));
            assert!(!is_budget_flake_title("Flaky test: one"));
        });
    }

    /// A flake that was not a budget overrun keeps its own `Flaky test` item
    /// beside the run's grouped budget item.
    #[test]
    fn a_non_budget_flake_keeps_its_own_backlog_item() {
        crate::mnemo2::test_budget::within_budget_sync("a_non_budget_flake_keeps_its_own_backlog_item", move || {
            let (_dir, root) = backlog_root();
            let flaked = names(&["team::merge_races", "runtime::tests::slow_start"]);
            let overran = names(&["runtime::tests::slow_start"]);
            record_flaky_backlog_entries(&root, "w1", "cargo test --no-fail-fast", "index.lock exists", &flaked, &overran);
            assert_eq!(
                backlog_titles_at(&root),
                names(&[
                    "Flaky test: team::merge_races",
                    "1 test exceeded the 10 s budget under load and passed on a rerun: runtime::tests::slow_start",
                ])
            );
        });
    }

    /// Only plain test paths go into a rerun command, the failed counts must
    /// match the names, and the rerun must have run exactly those tests.
    #[test]
    fn rerun_names_counts_and_scope_are_checked() {
        crate::mnemo2::test_budget::within_budget_sync("rerun_names_counts_and_scope_are_checked", move || {
            for name in ["a", "_a1", "module::a_test", "a::b::c"] {
                assert!(is_valid_test_name(name), "{name}");
            }
            for name in ["", "1a", "a::", "::a", "a b", "a;b", "a&&b", "a$(x)", "a-b", "a::b c", "a|b", "a\"b"] {
                assert!(!is_valid_test_name(name), "{name}");
            }
            assert!(is_rerunnable_command("cargo test --workspace --no-fail-fast"));
            assert!(!is_rerunnable_command("cargo test --workspace"));
            assert!(!is_rerunnable_command("cargo clippy --no-fail-fast"));

            let result = "test result: FAILED. 3 passed; 1 failed; 0 ignored\ntest result: FAILED. 0 passed; 2 failed; 0 ignored";
            assert_eq!(failed_count_sum(result), Some(3));
            assert_eq!(failed_count_sum("test a ... FAILED"), None);

            let names = vec!["a".to_string(), "b::c".to_string()];
            let good = json!({"ok": ["a", "b::c"], "passed": 2, "failed": 0});
            assert!(rerun_ran_exactly(Some(&good), &names));
            for bad in [
                json!({"ok": ["a", "b::c"], "passed": 3, "failed": 0}),
                json!({"ok": ["a"], "passed": 2, "failed": 0}),
                json!({"ok": ["a", "x"], "passed": 2, "failed": 0}),
                json!({"ok": ["a", "b::c"], "passed": 2, "failed": 1}),
            ] {
                assert!(!rerun_ran_exactly(Some(&bad), &names), "{bad}");
            }
            assert!(!rerun_ran_exactly(None, &names));
        });
    }

    /// The failing names come from the `test ... FAILED` lines and the
    /// `failures:` list, each once; only a `cargo test` command is rerun.
    #[test]
    fn failing_names_are_parsed_and_only_cargo_test_is_rerun() {
        crate::mnemo2::test_budget::within_budget_sync("failing_names_are_parsed_and_only_cargo_test_is_rerun", move || {
            let text = "test a::one ... FAILED\ntest two ... ok\nfailures:\n    a::one\n    b::two\n\ntest result: FAILED. 1 passed";
            assert_eq!(failing_test_names(text), vec!["a::one", "b::two"]);
            assert!(is_cargo_test("cargo test --lib"));
            assert!(is_cargo_test("cargo test"));
            assert!(!is_cargo_test("cargo testing"));
            assert!(!is_cargo_test("cargo clippy"));
            assert!(is_build_or_harness_error("error[E0308]: mismatched types"));
            assert!(!is_build_or_harness_error(
                "error: test failed, to rerun pass `--lib`"
            ));
        });
    }

    /// A lead project under `target/` on branch `wt/mnemo`, its checks set to
    /// `commands`, and a team opened on it. The folders live as long as the
    /// first value.
    async fn lead_fixture(commands: &[&str]) -> (Vec<tempfile::TempDir>, PathBuf, TeamRuntime) {
        let parent = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("target")
            .join("check-lead-tests");
        std::fs::create_dir_all(&parent).expect("lead snapshot test folder");
        let make = || tempfile::tempdir_in(&parent).expect("fixture folder");
        let (root_dir, state_dir, config_dir) = (make(), make(), make());
        let (root, state, config) = (
            plain_path(&root_dir),
            plain_path(&state_dir),
            plain_path(&config_dir),
        );
        git_in(&root, &["init", "-q", "-b", "wt/mnemo"]);
        git_in(&root, &["config", "user.name", "Lead Snapshot Test"]);
        git_in(&root, &["config", "user.email", "lead-snapshot@example.invalid"]);
        git_in(&root, &["config", "core.autocrlf", "false"]);
        write(&root, ".gitignore", ".worktrees/\n.coding/\n");
        write(&root, "README.md", "seed\n");
        git_in(&root, &["add", "-A"]);
        git_in(&root, &["commit", "-qm", "seed"]);
        let list = commands
            .iter()
            .map(|command| format!("{command:?}"))
            .collect::<Vec<_>>()
            .join(", ");
        write(&root, ".coding/checks.toml", &format!("commands = [{list}]\n"));
        // The team tests' scripted endpoint, so the engine starts.
        let _ = remote_testkit::test_catalog(&config);
        let team = remote_testkit::open_test_team(&root, &state, &config).await;
        (vec![root_dir, state_dir, config_dir], root, team)
    }

    /// Start the lead's check run and wait for its notice.
    async fn run_lead_checks(team: &TeamRuntime) -> String {
        let mut signals = team.signals.subscribe();
        let started = team.run_checks_tool(None).await.expect("the lead run starts");
        assert!(started.contains("on a snapshot of wt/mnemo at"), "{started}");
        lead_notice(&mut signals).await
    }

    /// The next notice of the lead's check run.
    async fn lead_notice(signals: &mut broadcast::Receiver<BoardSignal>) -> String {
        next_notice(signals, "checks:lead:").await
    }

    /// The next notice whose key starts with `prefix`, skipping the others.
    async fn next_notice(signals: &mut broadcast::Receiver<BoardSignal>, prefix: &str) -> String {
        tokio::time::timeout(Duration::from_secs(120), async {
            loop {
                match signals.recv().await {
                    Ok(BoardSignal::Notice { key, text }) if key.starts_with(prefix) => {
                        return text;
                    }
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(error) => panic!("the board signal channel closed: {error}"),
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("a notice with the key prefix {prefix} arrives"))
    }

    /// The next notice a merge's board update posts (plan 31fa0f84 step 2).
    async fn board_notice(signals: &mut broadcast::Receiver<BoardSignal>) -> String {
        next_notice(signals, "board:").await
    }

    /// The next notice of a lead check Mnemo started itself after a merge left
    /// only the Integration check step.
    async fn integration_notice(signals: &mut broadcast::Receiver<BoardSignal>) -> String {
        next_notice(signals, "integration-check:").await
    }

    /// Collect notices until one for each prefix has arrived, in any order; the
    /// result is in `prefixes` order.
    async fn notices(
        signals: &mut broadcast::Receiver<BoardSignal>,
        prefixes: &[&str],
    ) -> Vec<String> {
        let mut found: Vec<Option<String>> = vec![None; prefixes.len()];
        tokio::time::timeout(Duration::from_secs(120), async {
            while found.iter().any(|slot| slot.is_none()) {
                match signals.recv().await {
                    Ok(BoardSignal::Notice { key, text }) => {
                        let matched = prefixes
                            .iter()
                            .position(|prefix| key.starts_with(prefix));
                        if let Some(index) = matched {
                            if found[index].is_none() {
                                found[index] = Some(text);
                            }
                        }
                    }
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(error) => panic!("the board signal channel closed: {error}"),
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("a notice for each of {prefixes:?} arrives"));
        found
            .into_iter()
            .map(|slot| slot.expect("a notice for each prefix"))
            .collect()
    }

    /// A merge moves the lead branch while the lead's run is under way: the run
    /// still reports its result for the snapshot tip and names where the branch
    /// moved, instead of discarding the run.
    // Real-git tier: Mnemo's check run spawns its commands in a real checkout.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn a_lead_check_reports_its_snapshot_even_when_the_branch_moves() {
        let (_dirs, root, team) = lead_fixture(&["git rev-parse HEAD"]).await;
        let tip = git_in(&root, &["rev-parse", "HEAD"]);
        // A local run holds the machine, so the lead run is under way (its tip
        // taken, its turn not yet come) when the branch moves.
        let (mut blocker, _) = team.check_runs.enqueue("@blocker");
        blocker.wait(&team.config_dir).await;
        let mut signals = team.signals.subscribe();
        team.run_checks_tool(None).await.expect("the lead run starts");
        git_in(&root, &["commit", "--allow-empty", "-qm", "a merge moves the lead"]);
        let moved = git_in(&root, &["rev-parse", "HEAD"]);
        drop(blocker);
        let notice = lead_notice(&mut signals).await;

        assert!(
            notice.contains(&format!(
                "Mnemo ran the checks on wt/mnemo at {}: 1 passed, 0 failed.",
                short(&tip)
            )),
            "{notice}"
        );
        assert!(
            notice.contains(&format!("the lead branch has since moved to {}", short(&moved))),
            "{notice}"
        );
        assert!(notice.contains("PASS git rev-parse HEAD"), "{notice}");
        assert!(!notice.contains("run team_run_checks again"), "{notice}");
        let snapshot = root.join(".worktrees").join(LEAD_SNAPSHOT_DIR);
        assert_eq!(git_in(&snapshot, &["rev-parse", "HEAD"]), tip, "the snapshot holds the run's tip");
        assert_eq!(git_in(&root, &["rev-parse", "HEAD"]), moved, "the lead checkout is untouched");
        team.shutdown().await;
    }

    /// The commands run in the snapshot, never in the lead checkout: a file the
    /// check writes lands in the snapshot. A second run reuses the snapshot,
    /// moved onto the new tip.
    // Real-git tier: Mnemo's check run spawns its commands in a real checkout.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn a_lead_check_runs_in_the_snapshot_not_the_lead_checkout() {
        let (_dirs, root, team) = lead_fixture(&["git init -q marker-repo"]).await;
        let tip = git_in(&root, &["rev-parse", "HEAD"]);
        let notice = run_lead_checks(&team).await;
        assert!(!notice.contains("could not"), "{notice}");
        assert!(!notice.contains("has since moved"), "{notice}");

        let snapshot = root.join(".worktrees").join(LEAD_SNAPSHOT_DIR);
        assert!(snapshot.join("marker-repo").join(".git").exists(), "{notice}");
        assert!(!root.join("marker-repo").exists(), "the lead checkout got the marker: {notice}");
        assert_eq!(git_in(&snapshot, &["rev-parse", "HEAD"]), tip);

        git_in(&root, &["commit", "--allow-empty", "-qm", "the lead moves on"]);
        let next = git_in(&root, &["rev-parse", "HEAD"]);
        let notice = run_lead_checks(&team).await;
        assert!(
            notice.contains(&format!("Mnemo ran the checks on wt/mnemo at {}", short(&next))),
            "{notice}"
        );
        assert_eq!(git_in(&snapshot, &["rev-parse", "HEAD"]), next, "the snapshot is reused");
        assert!(!root.join("marker-repo").exists(), "{notice}");
        team.shutdown().await;
    }

    /// A snapshot that cannot be prepared is a clear error, and nothing runs.
    // Real-git tier: Mnemo's check run spawns its commands in a real checkout.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn a_lead_check_reports_a_snapshot_it_cannot_prepare() {
        let (_dirs, root, team) = lead_fixture(&["git init -q marker-repo"]).await;
        // A plain file where the snapshot folder belongs: neither `worktree
        // add` nor the repair can put a checkout there.
        write(&root, &format!(".worktrees/{LEAD_SNAPSHOT_DIR}"), "not a checkout\n");
        let notice = run_lead_checks(&team).await;
        assert!(
            notice.contains("Mnemo could not prepare the snapshot of wt/mnemo at"),
            "{notice}"
        );
        assert!(notice.contains("so nothing ran"), "{notice}");
        assert!(!root.join("marker-repo").exists(), "{notice}");
        team.shutdown().await;
    }

    /// The `run_checks` entry of a command that exited `code`, whose whole
    /// output is `tail`.
    fn failed_entry(command: &str, checkout: &Path, code: i64, tail: &str) -> Value {
        json!({
            "command": command,
            "exit_code": code,
            "tree_before": "tree",
            "tree_after": "tree",
            "cwd": checkout.display().to_string(),
            "output_tail": tail,
            "output_truncated": false,
        })
    }

    /// The FactoryGame lead's failed notice named cargo's `1 target failed:` and
    /// nothing else: what the check tool printed for that command carried
    /// cargo's `error:` lines, not the test. The entry's whole output names the
    /// test and its panic, so the notice must name them inside the first 500
    /// characters, before any PASS line (plan 9d256baa step 1).
    #[test]
    fn a_failed_check_names_the_failing_test_up_front() {
        crate::mnemo2::test_budget::within_budget_sync("a_failed_check_names_the_failing_test_up_front", move || {
                let dir = tempfile::tempdir().expect("checkout");
                let cargo = "cargo test --workspace --no-fail-fast";
                let clippy = "cargo clippy --workspace --all-targets";
                let commands: Vec<String> = [cargo, clippy]
                    .iter()
                    .map(|command| command.to_string())
                    .collect();
                // What the tool printed: the failing block holds cargo's own
                // summary lines and no test name.
                let output = format!(
                    "FAIL {cargo} (exit 101, 83.2s)\nerror: test failed, to rerun pass `-p fg_actors --lib`\nerror: 1 target failed:\n    `-p fg_actors --lib`\n\nPASS {clippy} (exit 0, 41.0s)\n\n1 passed, 1 failed"
                );
                // What the entry's whole output says.
                let full = "running 4 tests\ntest steady_a ... ok\ntest fg_actors::x::y ... FAILED\ntest steady_b ... ok\n\nfailures:\n\n---- fg_actors::x::y stdout ----\nthread 'fg_actors::x::y' panicked at fg_actors/src/lib.rs:42:5:\nWALL-CLOCK TIMEOUT: fg_actors::x::y ran past its 10 s test budget\n\nfailures:\n    fg_actors::x::y\n\ntest result: FAILED. 3 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out\n\nerror: test failed, to rerun pass `-p fg_actors --lib`\n";
                let result = ToolResult {
                    success: true,
                    output,
                    data: Some(json!({"checks": [
                        failed_entry(cargo, dir.path(), 101, full),
                        entry(clippy, dir.path()),
                    ]})),
                };
                let report = build_report(dir.path(), &commands, &json!({}), &result)
                    .expect("a report");
                let failed = &report.outcomes[0];
                assert!(!failed.passed, "{failed:?}");
                assert_eq!(failed.headline, "1 test failed: fg_actors::x::y");
                assert!(
                    failed.failing.contains("test fg_actors::x::y ... FAILED"),
                    "{}",
                    failed.failing
                );
                assert!(failed.failing.contains("WALL-CLOCK TIMEOUT:"), "{}", failed.failing);

                let notice = CheckCtx::notice_text(None, "subject", &report, "NEXT");
                let flat = notice.replace('\n', " · ");
                let head: String = flat.chars().take(500).collect();
                assert!(head.contains("fg_actors::x::y"), "{head}");
                assert!(head.contains("WALL-CLOCK TIMEOUT:"), "{head}");
                let panic_at = head.find("WALL-CLOCK TIMEOUT:").expect("the panic message");
                let pass_at = head.find("PASS ").unwrap_or(head.len());
                assert!(panic_at < pass_at, "the failure comes first: {head}");
                assert!(notice.ends_with("NEXT"), "{notice}");
            },
        );
    }

    /// The failing blocks come before the commands with no result, and both
    /// before every PASS line, whatever the configured order was: Claude Code's
    /// Monitor shows only the first ~500 characters of a notice (plan 9d256baa
    /// step 1).
    #[test]
    fn failing_commands_come_before_passing_ones_in_a_notice() {
        crate::mnemo2::test_budget::within_budget_sync("failing_commands_come_before_passing_ones_in_a_notice", move || {
                let passing = |command: &str| CommandOutcome {
                    command: command.to_string(),
                    passed: true,
                    headline: "exit 0, 1.0s".to_string(),
                    failing: String::new(),
                    changed_files: false,
                    skipped: false,
                    flaky: Vec::new(),
                    rerun_output: String::new(),
                    full_output: None,
                };
                let report = RunReport {
                    outcomes: vec![
                        passing("cargo fmt --check"),
                        CommandOutcome {
                            command: "cargo test --workspace --no-fail-fast".to_string(),
                            passed: false,
                            headline: "exit 101, 9.0s".to_string(),
                            failing: "test a_failing_test ... FAILED".to_string(),
                            ..passing("")
                        },
                        passing("cargo clippy --workspace --all-targets"),
                    ],
                    missing: vec!["npm test --workspace mnemo2".to_string()],
                    notes: vec!["a run note".to_string()],
                };
                let notice = CheckCtx::notice_text(None, "subject", &report, "NEXT");
                let at = |needle: &str| {
                    notice
                        .find(needle)
                        .unwrap_or_else(|| panic!("{needle} is missing: {notice}"))
                };
                assert!(at("subject: 2 passed, 1 failed.") < at("FAIL cargo test"), "{notice}");
                assert!(at("FAIL cargo test") < at("NO RESULT npm test"), "{notice}");
                assert!(at("NO RESULT npm test") < at("PASS cargo fmt"), "{notice}");
                assert!(at("PASS cargo fmt") < at("PASS cargo clippy"), "{notice}");
                assert!(at("PASS cargo clippy") < at("a run note"), "{notice}");
                assert!(at("a run note") < at("NEXT"), "{notice}");
            },
        );
    }

    /// A crate whose only test fails on every run.
    const ALWAYS_FAILS_LIB: &str =
        "#[test]\nfn always_fails() {\n    panic!(\"it always fails\");\n}\n";

    /// A lead check command: a real `cargo test` of a crate outside the lead
    /// checkout, so neither its build nor its marker files touch the snapshot's
    /// tree.
    async fn lead_check_with_crate(
        lib_rs: &str,
    ) -> (FlakeRig, Vec<tempfile::TempDir>, PathBuf, TeamRuntime) {
        let rig = FlakeRig::new(lib_rs);
        let command = rig.command_with("--no-fail-fast ");
        let (dirs, root, team) = lead_fixture(&[command.as_str()]).await;
        (rig, dirs, root, team)
    }

    /// The bodies of the project root's backlog ideas.
    fn backlog_bodies(root: &Path) -> Vec<String> {
        backlog::read_items(&backlog::backlog_file(root))
            .into_iter()
            .map(|item| item.text)
            .collect()
    }

    /// A test that fails once on the lead check passes it: the same single
    /// rerun a worker's run gets turns the command into a pass that names the
    /// flake, the lead branch passes, and the flake becomes a backlog idea for
    /// the lead (plan 9d256baa step 1).
    // Real-git tier: Mnemo's check run spawns its commands in a real checkout.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn a_lead_check_reruns_a_flaky_test_and_passes() {
        let (_rig, _dirs, root, team) = lead_check_with_crate(FLAKY_LIB).await;
        let notice = run_lead_checks(&team).await;
        assert!(notice.contains("flaky: flaky_once"), "{notice}");
        assert!(notice.contains("1 passed, 0 failed."), "{notice}");
        assert!(
            notice.trim_end().ends_with("The lead branch passes the checks."),
            "{notice}"
        );
        let items = backlog_bodies(&root);
        assert_eq!(items.len(), 1, "{items:?}");
        assert!(items[0].starts_with("Flaky test: flaky_once"), "{}", items[0]);
        assert!(items[0].contains("worker: lead"), "{}", items[0]);
        team.shutdown().await;
    }

    /// A test that fails again on the lead check's one rerun still fails it,
    /// and writes no flake idea (plan 9d256baa step 1).
    // Real-git tier: Mnemo's check run spawns its commands in a real checkout.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn a_lead_check_test_that_fails_twice_still_fails() {
        let (_rig, _dirs, root, team) = lead_check_with_crate(ALWAYS_FAILS_LIB).await;
        let notice = run_lead_checks(&team).await;
        assert!(notice.contains("0 passed, 1 failed."), "{notice}");
        assert!(notice.contains("FAIL cargo test"), "{notice}");
        assert!(notice.contains("always_fails"), "{notice}");
        assert!(
            notice
                .trim_end()
                .ends_with("The lead branch fails the checks; nothing was recorded on any worker."),
            "{notice}"
        );
        assert!(backlog_bodies(&root).is_empty(), "a failed check writes no idea");
        team.shutdown().await;
    }

    /// A lead project whose team holds a plan board with one open plan: two
    /// parallel steps and the Integration check step Mnemo appended for them
    /// (step 3). Nothing is merged yet; [`merge_plan_step`] lands a step.
    async fn integration_fixture(
        commands: &[&str],
    ) -> (Vec<tempfile::TempDir>, PathBuf, TeamRuntime, Arc<PlanBoard>, String) {
        let (dirs, root, team) = lead_fixture(commands).await;
        let board = Arc::new(PlanBoard::new(
            root.join(".coding/plans"),
            root.join(".coding/reviews"),
        ));
        let plan = board
            .create(mnemo::app::plan_board::PlanDraft {
                title: "Two parallel steps".to_string(),
                goal: "Both steps land and fit together".to_string(),
                context: "The steps ran in parallel, so the plan carries an Integration check step."
                    .to_string(),
                steps: vec![
                    "**One** - add src/step1.rs".to_string(),
                    "**Two** - add src/step2.rs".to_string(),
                ],
                ..Default::default()
            })
            .expect("create the plan");
        assert!(board
            .ensure_integration_step(&plan.id, &[0, 1])
            .expect("the Integration check step"));
        *team.board.lock().unwrap_or_else(|e| e.into_inner()) = Some(board.clone());
        (dirs, root, team, board, plan.id)
    }

    /// [`integration_fixture`] with the runtime in an `Arc` and the handle a
    /// deferred lead check upgrades from it (`usage_limits.team`), as the
    /// production runtime sets it.
    async fn integration_fixture_shared(
        commands: &[&str],
    ) -> (
        Vec<tempfile::TempDir>,
        PathBuf,
        Arc<TeamRuntime>,
        Arc<PlanBoard>,
        String,
    ) {
        let (dirs, root, team, board, plan_id) = integration_fixture(commands).await;
        let team = Arc::new(team);
        let _ = team.usage_limits.team.set(Arc::downgrade(&team));
        (dirs, root, team, board, plan_id)
    }

    /// A lead project whose team holds a board with one open plan of one step
    /// and no Integration check step: one merge finishes the plan, so its close
    /// needs the lead check gate (plan 46d0c91a).
    async fn one_step_fixture(
        commands: &[&str],
    ) -> (Vec<tempfile::TempDir>, PathBuf, TeamRuntime, Arc<PlanBoard>, String) {
        let (dirs, root, team) = lead_fixture(commands).await;
        let board = Arc::new(PlanBoard::new(
            root.join(".coding/plans"),
            root.join(".coding/reviews"),
        ));
        let plan = board
            .create(mnemo::app::plan_board::PlanDraft {
                title: "One step".to_string(),
                goal: "One step lands".to_string(),
                context: "The one-step plan closes only after a lead check.".to_string(),
                steps: vec!["**One** - add src/step1.rs".to_string()],
                ..Default::default()
            })
            .expect("create the plan");
        *team.board.lock().unwrap_or_else(|e| e.into_inner()) = Some(board.clone());
        (dirs, root, team, board, plan.id)
    }

    /// Land plan step `step` (0-based) as a merge would, without ticking it: a
    /// commit on the lead branch and a merged worker record naming it. The
    /// record is what `after_merge` reads.
    async fn land_plan_step(
        root: &Path,
        team: &TeamRuntime,
        plan_id: &str,
        step: usize,
    ) -> (WorkerRecord, String) {
        let number = step + 1;
        land_plan_step_named(
            root,
            team,
            plan_id,
            step,
            &format!("src/step{number}.rs"),
            "// landed\n",
            &format!("integStep{number}"),
        )
        .await
    }

    /// [`land_plan_step`] with its own file, content and worker id, so two
    /// plans can each land a step and a docs-only merge can touch README.md.
    async fn land_plan_step_named(
        root: &Path,
        team: &TeamRuntime,
        plan_id: &str,
        step: usize,
        path: &str,
        content: &str,
        id: &str,
    ) -> (WorkerRecord, String) {
        let number = step + 1;
        write(root, path, content);
        git_in(root, &["add", "-A"]);
        git_in(root, &["commit", "-qm", &format!("merge step {number}")]);
        let commit = git_in(root, &["rev-parse", "HEAD"]);
        let mut worker = super::super::tests::worker(root, id);
        worker.plan_id = Some(plan_id.to_string());
        worker.plan_step = Some(step);
        worker.status = WorkerStatus::Merged;
        worker.merge = Some(crate::mnemo2::phase3::MergeRecord {
            commit: commit.clone(),
            worker_tip: commit.clone(),
            branch: format!("wt/agent-{id}"),
            target: "wt/mnemo".to_string(),
            checks: Vec::new(),
            review_summary: "reviewed".to_string(),
            review_risk: None,
            review_evidence: None,
            files: 1,
            additions: 1,
            deletions: 0,
            worker_model: None,
            worker_tokens: 0,
            cost_micros: None,
            merged_at_ms: phase3::now_ms(),
            revert_commit: None,
        });
        team.records.lock().await.push(worker.clone());
        (worker, commit)
    }

    /// Land plan step `step` (0-based) as a merge would: a commit on the lead
    /// branch, a merged worker record naming it, and the step ticked. Returns
    /// the merge commit.
    async fn merge_plan_step(
        root: &Path,
        team: &TeamRuntime,
        board: &PlanBoard,
        plan_id: &str,
        step: usize,
    ) -> String {
        let (_, commit) = land_plan_step(root, team, plan_id, step).await;
        let number = step + 1;
        assert!(board
            .tick(plan_id, step, &format!("step {number} merged"))
            .expect("tick the merged step"));
        commit
    }

    /// The sentence a lead check's notice carries for a plan whose Integration
    /// check step it ticked.
    fn ticked_line(plan_id: &str) -> String {
        format!(
            "Plan {plan_id}: the Integration check step is done (this lead check covered every merge)."
        )
    }

    /// Every step but the Integration check is merged and the lead check passes
    /// at a tip holding both merges: the step ticks with a Progress line naming
    /// the lead check, the plan closes, and the notice says both after its
    /// verdict (plan 9d256baa step 6).
    // Real-git tier: Mnemo's check run spawns its commands in a real checkout.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn a_passing_lead_check_ticks_the_integration_step_and_closes_the_plan() {
        let (_dirs, root, team, board, plan_id) = integration_fixture(&["git rev-parse HEAD"]).await;
        merge_plan_step(&root, &team, &board, &plan_id, 0).await;
        merge_plan_step(&root, &team, &board, &plan_id, 1).await;
        let tip = git_in(&root, &["rev-parse", "HEAD"]);
        let notice = run_lead_checks(&team).await;

        let verdict_at = notice
            .find("The lead branch passes the checks.")
            .unwrap_or_else(|| panic!("the verdict: {notice}"));
        let ticked_at = notice
            .find(&ticked_line(&plan_id))
            .unwrap_or_else(|| panic!("the tick line: {notice}"));
        assert!(verdict_at < ticked_at, "{notice}");
        assert!(
            notice.contains(&format!("Plan {plan_id} is closed. Review report: .coding/reviews/")),
            "{notice}"
        );
        let plan = board.get(&plan_id).expect("the plan");
        assert!(plan.steps.iter().all(|step| step.done), "{:?}", plan.steps);
        assert_eq!(plan.status.as_str(), "closed");
        let markdown = board.read_markdown(&plan_id).expect("the plan file");
        assert!(
            markdown.contains(&format!(
                "step 3 done: lead check passed at {} on wt/mnemo with every merge of this plan in it",
                short(&tip)
            )),
            "{markdown}"
        );
        team.shutdown().await;
    }

    /// A failing lead check ticks nothing, even when its tip holds every merge
    /// (plan 9d256baa step 6).
    // Real-git tier: Mnemo's check run spawns its commands in a real checkout.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn a_failing_lead_check_ticks_nothing() {
        let (_dirs, root, team, board, plan_id) =
            integration_fixture(&["git rev-parse --verify refs/heads/no-such-branch"]).await;
        merge_plan_step(&root, &team, &board, &plan_id, 0).await;
        merge_plan_step(&root, &team, &board, &plan_id, 1).await;
        let notice = run_lead_checks(&team).await;

        assert!(notice.contains("0 passed, 1 failed."), "{notice}");
        assert!(
            notice
                .trim_end()
                .ends_with("The lead branch fails the checks; nothing was recorded on any worker."),
            "{notice}"
        );
        assert!(!notice.contains("Integration check"), "{notice}");
        let plan = board.get(&plan_id).expect("the plan");
        assert!(!plan.steps[2].done, "{:?}", plan.steps);
        assert_eq!(plan.status.as_str(), "open");
        assert_eq!(board.open_integration_steps(), vec![(plan_id.clone(), 2)]);
        team.shutdown().await;
    }

    /// The lead check took its tip before the plan's second merge landed: the
    /// branch has moved and the checked tip lacks a merge, so the step stays
    /// open although every other step is now done (plan 9d256baa step 6).
    // Real-git tier: Mnemo's check run spawns its commands in a real checkout.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn a_lead_check_on_a_tip_missing_a_merge_ticks_nothing() {
        let (_dirs, root, team, board, plan_id) = integration_fixture(&["git rev-parse HEAD"]).await;
        merge_plan_step(&root, &team, &board, &plan_id, 0).await;
        let tip = git_in(&root, &["rev-parse", "HEAD"]);
        // A local run holds the machine, so the lead run has taken its tip and
        // waits for its turn while the second merge lands.
        let (mut blocker, _) = team.check_runs.enqueue("@blocker");
        blocker.wait(&team.config_dir).await;
        let mut signals = team.signals.subscribe();
        team.run_checks_tool(None).await.expect("the lead run starts");
        let second = merge_plan_step(&root, &team, &board, &plan_id, 1).await;
        drop(blocker);
        let notice = lead_notice(&mut signals).await;

        assert!(
            notice.contains(&format!(
                "Mnemo ran the checks on wt/mnemo at {}: 1 passed, 0 failed.",
                short(&tip)
            )),
            "{notice}"
        );
        assert!(
            notice.contains(&format!("the lead branch has since moved to {}", short(&second))),
            "{notice}"
        );
        assert!(!notice.contains("Integration check"), "{notice}");
        let plan = board.get(&plan_id).expect("the plan");
        assert!(!plan.steps[2].done, "{:?}", plan.steps);
        assert_eq!(plan.status.as_str(), "open");
        team.shutdown().await;
    }

    /// A passing lead check on a tip holding the plan's only merge leaves the
    /// Integration check step open while another step is undone (plan 9d256baa
    /// step 6).
    // Real-git tier: Mnemo's check run spawns its commands in a real checkout.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn an_undone_other_step_keeps_the_integration_step_open() {
        let (_dirs, root, team, board, plan_id) = integration_fixture(&["git rev-parse HEAD"]).await;
        merge_plan_step(&root, &team, &board, &plan_id, 0).await;
        let notice = run_lead_checks(&team).await;

        assert!(
            notice.trim_end().ends_with("The lead branch passes the checks."),
            "{notice}"
        );
        assert!(!notice.contains("Integration check"), "{notice}");
        let plan = board.get(&plan_id).expect("the plan");
        assert!(!plan.steps[1].done && !plan.steps[2].done, "{:?}", plan.steps);
        assert_eq!(plan.status.as_str(), "open");
        team.shutdown().await;
    }

    /// The merge that leaves only the Integration check step starts the lead
    /// check itself: its notice says so ahead of the Review line, and the
    /// check's pass ticks the step and closes the plan (plan 31fa0f84 step 2).
    // Real-git tier: Mnemo's check run spawns its commands in a real checkout.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn the_last_merge_starts_the_lead_check_that_ticks_the_integration_step() {
        let (_dirs, root, team, board, plan_id) =
            integration_fixture_shared(&["git rev-parse HEAD"]).await;
        merge_plan_step(&root, &team, &board, &plan_id, 0).await;
        let (worker, _) = land_plan_step(&root, &team, &plan_id, 1).await;
        let mut signals = team.signals.subscribe();
        team.after_merge(&worker).await;
        let mut collected = notices(&mut signals, &["board:", "checks:lead:"]).await;
        let lead = collected.remove(1);
        let merge_notice = collected.remove(0);

        assert!(
            merge_notice.contains(&format!("Plan {plan_id} step 2 is done")),
            "{merge_notice}"
        );
        let started_line = format!(
            "Plan {plan_id}: only the Integration check step is left, so Mnemo started the lead check."
        );
        let started_at = merge_notice
            .find(&started_line)
            .unwrap_or_else(|| panic!("the lead-check line: {merge_notice}"));
        let review_at = merge_notice
            .find("Review:")
            .unwrap_or_else(|| panic!("the Review line: {merge_notice}"));
        assert!(started_at < review_at, "{merge_notice}");

        assert!(lead.contains(&ticked_line(&plan_id)), "{lead}");
        assert!(
            lead.contains(&format!("Plan {plan_id} is closed. Review report: .coding/reviews/")),
            "{lead}"
        );
        let plan = board.get(&plan_id).expect("the plan");
        assert!(plan.steps.iter().all(|step| step.done), "{:?}", plan.steps);
        assert_eq!(plan.status.as_str(), "closed");
        team.shutdown().await;
    }

    /// A merge that leaves another step undone starts no lead check (plan
    /// 31fa0f84 step 2).
    // Real-git tier: Mnemo's check run spawns its commands in a real checkout.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn a_merge_that_leaves_another_step_starts_no_lead_check() {
        let (_dirs, root, team, board, plan_id) =
            integration_fixture_shared(&["git rev-parse HEAD"]).await;
        let (worker, _) = land_plan_step(&root, &team, &plan_id, 0).await;
        let mut signals = team.signals.subscribe();
        team.after_merge(&worker).await;
        let merge_notice = board_notice(&mut signals).await;

        assert!(
            merge_notice.contains(&format!("Plan {plan_id} step 1 is done")),
            "{merge_notice}"
        );
        assert!(!merge_notice.contains("lead check"), "{merge_notice}");
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!team.check_runs.is_active(LEAD_KEY), "no lead check starts");
        let plan = board.get(&plan_id).expect("the plan");
        assert!(!plan.steps[2].done, "{:?}", plan.steps);
        assert_eq!(plan.status.as_str(), "open");
        team.shutdown().await;
    }

    /// A merge that lands while a lead check runs starts one more once that
    /// check has ticked what it covered; the second check ticks the step and
    /// closes the plan (plan 31fa0f84 step 2).
    // Real-git tier: Mnemo's check run spawns its commands in a real checkout.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn a_running_lead_check_defers_the_integration_check() {
        let (_dirs, root, team, board, plan_id) =
            integration_fixture_shared(&["git rev-parse HEAD"]).await;
        merge_plan_step(&root, &team, &board, &plan_id, 0).await;
        // A local run holds the machine, so the lead run has taken its tip and
        // waits for its turn while the second merge lands.
        let (mut blocker, _) = team.check_runs.enqueue("@blocker");
        blocker.wait(&team.config_dir).await;
        let mut signals = team.signals.subscribe();
        team.run_checks_tool(None).await.expect("the lead run starts");
        let (worker, _) = land_plan_step(&root, &team, &plan_id, 1).await;
        team.after_merge(&worker).await;
        let merge_notice = board_notice(&mut signals).await;

        let deferred_line = format!(
            "Plan {plan_id}: only the Integration check step is left; a lead check is already running, so Mnemo starts another when it ends."
        );
        let deferred_at = merge_notice
            .find(&deferred_line)
            .unwrap_or_else(|| panic!("the deferred line: {merge_notice}"));
        let review_at = merge_notice
            .find("Review:")
            .unwrap_or_else(|| panic!("the Review line: {merge_notice}"));
        assert!(deferred_at < review_at, "{merge_notice}");

        drop(blocker);
        // The running check was taken before the second merge, so it ticks
        // nothing and starts the deferred one.
        let first = lead_notice(&mut signals).await;
        assert!(!first.contains(&ticked_line(&plan_id)), "{first}");
        let started = integration_notice(&mut signals).await;
        assert!(
            started.contains(&format!(
                "Only the Integration check step is left in plan(s) {plan_id}, so Mnemo started another lead check."
            )),
            "{started}"
        );
        let second = lead_notice(&mut signals).await;
        assert!(second.contains(&ticked_line(&plan_id)), "{second}");
        assert!(
            second.contains(&format!("Plan {plan_id} is closed.")),
            "{second}"
        );
        let plan = board.get(&plan_id).expect("the plan");
        assert!(plan.steps.iter().all(|step| step.done), "{:?}", plan.steps);
        assert_eq!(plan.status.as_str(), "closed");
        team.shutdown().await;
    }

    /// No configured checks leave the Integration check step to the lead, and
    /// the merge notice says why the check could not start (plan 31fa0f84 step
    /// 2).
    // Real-git tier: Mnemo's check run spawns its commands in a real checkout.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn no_checks_leave_the_integration_step_to_the_lead() {
        let (_dirs, root, team, board, plan_id) = integration_fixture_shared(&[]).await;
        merge_plan_step(&root, &team, &board, &plan_id, 0).await;
        let (worker, _) = land_plan_step(&root, &team, &plan_id, 1).await;
        let mut signals = team.signals.subscribe();
        team.after_merge(&worker).await;
        let merge_notice = board_notice(&mut signals).await;

        assert!(
            merge_notice.contains(&format!(
                "Plan {plan_id}: only the Integration check step is left, but Mnemo could not start the lead check: {NO_CHECKS}. Run team_run_checks"
            )),
            "{merge_notice}"
        );
        let plan = board.get(&plan_id).expect("the plan");
        assert!(!plan.steps[2].done, "{:?}", plan.steps);
        assert_eq!(plan.status.as_str(), "open");
        team.shutdown().await;
    }

    /// A merge that ticks a one-step plan's only step tries to close it, is
    /// refused for the missing lead check, and starts the lead check; its pass
    /// records the tip on the plan and closes it (plan 46d0c91a).
    // Real-git tier: Mnemo's check run spawns its commands in a real checkout.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn a_lead_check_pass_closes_a_one_step_plan() {
        let (_dirs, root, team, board, plan_id) = one_step_fixture(&["git rev-parse HEAD"]).await;
        let mut signals = team.signals.subscribe();
        let (worker, _) = land_plan_step(&root, &team, &plan_id, 0).await;
        team.after_merge(&worker).await;
        let merge_notice = board_notice(&mut signals).await;

        assert!(
            merge_notice.contains(
                "no passing lead check covers this plan's 1 merge(s) yet: run team_run_checks with no worker_id"
            ),
            "{merge_notice}"
        );
        assert!(
            merge_notice.contains(&format!(
                "Plan {plan_id}: every step is done and the close waits on a lead check, so Mnemo started it."
            )),
            "{merge_notice}"
        );
        let notice = lead_notice(&mut signals).await;
        let tip = git_in(&root, &["rev-parse", "HEAD"]);
        assert!(notice.contains("The lead branch passes the checks."), "{notice}");
        assert!(
            notice.contains(&format!(
                "Plan {plan_id} is closed. Review report: .coding/reviews/"
            )),
            "{notice}"
        );
        let plan = board.get(&plan_id).expect("the plan");
        assert_eq!(plan.status.as_str(), "closed");
        let recorded = plan.lead_check.as_ref().expect("the lead check pass");
        assert_eq!(recorded.tip, tip);
        team.shutdown().await;
    }

    /// A failing lead check records no pass and closes nothing (plan 46d0c91a).
    // Real-git tier: Mnemo's check run spawns its commands in a real checkout.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn a_failing_lead_check_records_no_pass() {
        let (_dirs, root, team, board, plan_id) =
            one_step_fixture(&["git rev-parse --verify refs/heads/no-such-branch"]).await;
        let mut signals = team.signals.subscribe();
        let (worker, _) = land_plan_step(&root, &team, &plan_id, 0).await;
        team.after_merge(&worker).await;
        let _ = board_notice(&mut signals).await;
        let notice = lead_notice(&mut signals).await;

        assert!(
            notice.contains("The lead branch fails the checks; nothing was recorded on any worker."),
            "{notice}"
        );
        let plan = board.get(&plan_id).expect("the plan");
        assert!(plan.lead_check.is_none(), "{:?}", plan.lead_check);
        assert_eq!(plan.status.as_str(), "open");
        team.shutdown().await;
    }

    /// A passing lead check whose tip lacks the plan's merge records nothing
    /// (plan 46d0c91a).
    // Real-git tier: Mnemo's check run spawns its commands in a real checkout.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn a_lead_check_without_a_plan_merge_records_nothing() {
        let (_dirs, root, team, board, plan_id) = one_step_fixture(&["git rev-parse HEAD"]).await;
        // A local run holds the machine, so the lead run has taken its tip and
        // waits for its turn while the plan's merge lands.
        let (mut blocker, _) = team.check_runs.enqueue("@blocker");
        blocker.wait(&team.config_dir).await;
        let mut signals = team.signals.subscribe();
        team.run_checks_tool(None).await.expect("the lead run starts");
        let (worker, _) = land_plan_step(&root, &team, &plan_id, 0).await;
        let _ = worker;
        assert!(board
            .tick(&plan_id, 0, "step 1 merged")
            .expect("tick the merged step"));
        drop(blocker);
        let notice = lead_notice(&mut signals).await;

        assert!(notice.contains("The lead branch passes the checks."), "{notice}");
        assert!(!notice.contains(&format!("Plan {plan_id} is closed")), "{notice}");
        let plan = board.get(&plan_id).expect("the plan");
        assert!(plan.lead_check.is_none(), "{:?}", plan.lead_check);
        assert_eq!(plan.status.as_str(), "open");
        team.shutdown().await;
    }

    /// A plan whose only merge changed Markdown files closes at its merge and
    /// starts no lead check (plan 46d0c91a).
    // Real-git tier: Mnemo's check run spawns its commands in a real checkout.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn a_docs_only_plan_closes_at_its_merge() {
        let (_dirs, root, team, board, plan_id) = one_step_fixture(&["git rev-parse HEAD"]).await;
        let mut signals = team.signals.subscribe();
        let (worker, _) = land_plan_step_named(
            &root,
            &team,
            &plan_id,
            0,
            "README.md",
            "seed\nmore docs\n",
            "integStep1",
        )
        .await;
        team.after_merge(&worker).await;
        let merge_notice = board_notice(&mut signals).await;

        assert!(
            merge_notice.contains(&format!("Plan {plan_id} step 1 is done")),
            "{merge_notice}"
        );
        assert!(
            merge_notice.contains(&format!(
                "Plan {plan_id} is closed. Review report: .coding/reviews/"
            )),
            "{merge_notice}"
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!team.check_runs.is_active(LEAD_KEY), "no lead check starts");
        let plan = board.get(&plan_id).expect("the plan");
        assert_eq!(plan.status.as_str(), "closed");
        assert!(plan.lead_check.is_none(), "{:?}", plan.lead_check);
        team.shutdown().await;
    }

    /// One passing lead check records on and closes two finished plans whose
    /// merges its tip holds (plan 46d0c91a).
    // Real-git tier: Mnemo's check run spawns its commands in a real checkout.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "real-git tier: the gated git check runs it"]
    async fn one_lead_check_closes_two_finished_plans() {
        let (_dirs, root, team, board, first) = one_step_fixture(&["git rev-parse HEAD"]).await;
        let second = board
            .create(mnemo::app::plan_board::PlanDraft {
                title: "Second one step".to_string(),
                goal: "Another finished plan closes with the same check".to_string(),
                context: "Two finished plans share one lead check.".to_string(),
                steps: vec!["**One** - add src/other.rs".to_string()],
                ..Default::default()
            })
            .expect("create the second plan")
            .id;
        merge_plan_step(&root, &team, &board, &first, 0).await;
        let (worker, _) = land_plan_step_named(
            &root,
            &team,
            &second,
            0,
            "src/other.rs",
            "// other\n",
            "integOther1",
        )
        .await;
        let _ = worker;
        assert!(board
            .tick(&second, 0, "step 1 merged")
            .expect("tick the second plan's step"));

        let notice = run_lead_checks(&team).await;

        for id in [&first, &second] {
            assert!(
                notice.contains(&format!("Plan {id} is closed. Review report: .coding/reviews/")),
                "{notice}"
            );
            let plan = board.get(id).expect("the plan");
            assert_eq!(plan.status.as_str(), "closed");
            assert!(plan.lead_check.is_some(), "the pass is recorded on {id}");
        }
        team.shutdown().await;
    }

    /// A recorded run counts a skipped command as passed and a command that
    /// returned no result as failed.
    #[test]
    fn a_recorded_run_counts_missing_commands_as_failed() {
        crate::mnemo2::test_budget::within_budget_sync("a_recorded_run_counts_missing_commands_as_failed", move || {
            let outcome = |command: &str, passed: bool, skipped: bool| CommandOutcome {
                command: command.to_string(),
                passed,
                headline: "exit 0, 0.1s".to_string(),
                failing: String::new(),
                changed_files: false,
                skipped,
                flaky: Vec::new(),
                rerun_output: String::new(),
                full_output: None,
            };
            let report = RunReport {
                outcomes: vec![
                    outcome("cargo fmt --check", true, false),
                    outcome("cargo clippy --workspace", true, true),
                    outcome("cargo test --workspace", false, false),
                ],
                missing: vec!["npm test".to_string()],
                notes: Vec::new(),
            };
            let runs = CheckRuns::default();
            runs.note_recorded("w1", "abcdef01", &report);
            let recorded = runs.last_recorded("w1").expect("the run was noted");
            assert_eq!(recorded.tip, "abcdef01");
            assert_eq!(recorded.passed, 2, "a skipped command counts as passed");
            assert_eq!(recorded.failed, 2, "the failed command and the missing one");
            assert!(runs.last_recorded("nope").is_none());
        });
    }
}

// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! Merge trains: several reviewed workers checked together in one run (plan
//! f8088ffd, step 8).
//!
//! The machine runs one full check run at a time ([`super::check_run`]), so a
//! queue of N reviewed workers costs N runs. When the machine's check run frees
//! for a run started for a worker's missing checks, and other local workers
//! still wait in line for theirs, Mnemo checks them together:
//!
//! 1. the reused train checkout `<workspace>/.worktrees/check-train` is put on
//!    the lead branch tip;
//! 2. each waiting worker's tip is merged into it, in queue order (a worker that
//!    conflicts leaves the train and runs alone next);
//! 3. every worker-scope `.coding/checks.toml` command runs once there, except
//!    those whose `[paths]` globs match none of the files the members' merges
//!    changed (recorded as passed with the skip reason); no flake rerun, the
//!    strict worker counting rule;
//! 4. on a pass each command is recorded as passed on EACH member's own tip, so
//!    `team_merge` accepts each of them as it does after a single run. On a
//!    failure nothing is recorded and every member runs alone, in queue order.
//!
//! A train forms only at the moment a run's turn comes after a wait in line; a
//! run that can start at once never waits for company. Every member keeps its
//! check-run claim from the moment it queued until its notice, so the merge gate
//! refuses meanwhile. Remote workers never join: their checkout is on the node.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, MutexGuard};

use mnemo::project::git_seam::Git;
use tokio::sync::oneshot;

use crate::mnemo2::phase3;

use super::check_run::activity::{CheckRunKind, RunSubject};
use super::check_run::{
    cancelled_reason, command_lanes, commands_to_run, lane_notes, path_notes, run_all_observed,
    scope_notes, short, skip_reasons,
    skipped_report, with_skipped, worker_changes, CheckCtx, CheckRunGuard, MachineTicket, RunReport,
};
use super::now_key;
use super::pump::save_workers;
use super::record::{WorkerCheck, WorkerStatus};
use super::review::CheckRecorder;
use super::spawn::{load_check_lanes, load_check_paths, load_check_scopes};

/// The train checkout's folder under `.worktrees`. Never a `pool-<n>` name, so
/// the pool bookkeeping never counts, reuses or trims it.
const TRAIN_DIR: &str = "check-train";

/// The identity the train's merge commits carry, so no git identity is needed.
const TRAIN_NAME: &str = "Mnemo train";
const TRAIN_EMAIL: &str = "train@mnemo.invalid";

/// Why a worker whose merge into the train conflicts left it.
pub(super) const CONFLICTS: &str = "conflicts with the train";

/// The files the train's merges changed against the lead tip: the union of its
/// members' changes, read as a diff from the merge base of `lead_tip` and
/// `train_tip` (the lead tip itself, as the train descends from it). `None` on
/// any git error: then nothing is skipped.
pub(super) async fn train_changes(
    git: &dyn Git,
    checkout: &Path,
    lead_tip: &str,
    train_tip: &str,
) -> Option<Vec<phase3::ChangedPath>> {
    let base = git.merge_base(checkout, lead_tip, train_tip).await.ok()??;
    phase3::changed_paths(git, checkout, &base, train_tip).await.ok()
}

/// The detail a member's check carries: the train's, led by the skip reason for
/// a command the train did not run.
pub(super) fn member_check_detail(skipped: bool, headline: &str, train_detail: &str) -> String {
    if skipped {
        format!("{headline}; {train_detail}")
    } else {
        train_detail.to_string()
    }
}

/// The one reused train checkout: `<workspace>/.worktrees/check-train`.
#[cfg(test)]
pub(super) fn train_checkout(workspace_root: &Path) -> PathBuf {
    workspace_root.join(".worktrees").join(TRAIN_DIR)
}

/// One train: the lead tip it started from, the merge commit it checked, the
/// members merged into it (worker id, tip) and the workers that left it
/// (worker id, reason), each in queue order.
pub(super) struct MergeTrain {
    lead_tip: String,
    train_tip: String,
    members: Vec<(String /* worker id */, String /* tip */)>,
    skipped: Vec<(String, String /* reason */)>,
}

impl MergeTrain {
    fn member_ids(&self) -> Vec<&str> {
        self.members.iter().map(|(id, _)| id.as_str()).collect()
    }

    /// The members other than `worker_id`, in queue order.
    fn others(&self, worker_id: &str) -> String {
        self.member_ids()
            .into_iter()
            .filter(|id| *id != worker_id)
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// The check detail each member's passed command carries.
    fn detail(&self, worker_id: &str) -> String {
        format!(
            "passed on merge train {} with {}",
            short(&self.train_tip),
            self.others(worker_id)
        )
    }
}

/// One local run waiting for its missing checks: what a single run needs, and
/// the claim that keeps the worker's merge refused.
pub(super) struct Seat {
    pub(super) worker_id: String,
    pub(super) worktree: PathBuf,
    pub(super) tip: String,
    pub(super) commands: Vec<String>,
    pub(super) guard: CheckRunGuard,
}

/// A seat in the line, with the sender whose drop tells its run that a train
/// took it (or that it left the line).
struct Waiting {
    /// This seat's own token: a worker re-seated later gets a new one, so an
    /// old handle never takes the new seat.
    token: u64,
    seat: Seat,
    _leave: oneshot::Sender<()>,
}

/// The seats of the runs that may still join a train, in the line's order.
#[derive(Clone, Default)]
pub(super) struct TrainSeats {
    seats: Arc<StdMutex<Vec<Waiting>>>,
    /// The next seat token.
    next: Arc<AtomicU64>,
    /// Tests only: the next train's lone runs wait for this to fire or drop.
    #[cfg(test)]
    lone_gate: Arc<StdMutex<Option<oneshot::Receiver<()>>>>,
}

impl fmt::Debug for TrainSeats {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ids: Vec<String> = self.lock().iter().map(|w| w.seat.worker_id.clone()).collect();
        formatter.debug_struct("TrainSeats").field("seats", &ids).finish()
    }
}

impl TrainSeats {
    fn lock(&self) -> MutexGuard<'_, Vec<Waiting>> {
        self.seats.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Seat `seat`'s run. Called right after its place in the machine's line is
    /// taken, so the seats keep the line's order.
    pub(super) fn sit(&self, seat: Seat) -> SeatHandle {
        let (leave, left) = oneshot::channel();
        let token = self.next.fetch_add(1, Ordering::SeqCst);
        let handle = SeatHandle {
            seats: self.clone(),
            token,
            tip: seat.tip.clone(),
            commands: seat.commands.clone(),
            left,
        };
        self.lock().push(Waiting {
            token,
            seat,
            _leave: leave,
        });
        handle
    }

    /// Take the seat with `token` out of the line; its run sees it left.
    fn take(&self, token: u64) -> Option<Seat> {
        let mut seats = self.lock();
        let index = seats.iter().position(|w| w.token == token)?;
        Some(seats.remove(index).seat)
    }

    /// Take `worker_id`'s waiting seat out of the line (a stop drops its run);
    /// its run sees it left.
    pub(super) fn take_worker(&self, worker_id: &str) -> Option<Seat> {
        let mut seats = self.lock();
        let index = seats.iter().position(|w| w.seat.worker_id == worker_id)?;
        Some(seats.remove(index).seat)
    }

    /// The waiting seats (token, worker id, tip, commands), in line order.
    fn waiting(&self) -> Vec<(u64, String, String, Vec<String>)> {
        self.lock()
            .iter()
            .map(|w| {
                (
                    w.token,
                    w.seat.worker_id.clone(),
                    w.seat.tip.clone(),
                    w.seat.commands.clone(),
                )
            })
            .collect()
    }

    fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }

    /// Hold the lone runs of the next train's turn until the returned sender
    /// fires or drops. Tests only.
    #[cfg(test)]
    pub(super) fn gate_lone_runs_for_test(&self) -> oneshot::Sender<()> {
        let (open, gate) = oneshot::channel();
        *self.lone_gate.lock().unwrap_or_else(|e| e.into_inner()) = Some(gate);
        open
    }

    /// The gate [`TrainSeats::gate_lone_runs_for_test`] set, once. Tests only.
    #[cfg(test)]
    fn take_lone_gate(&self) -> Option<oneshot::Receiver<()>> {
        self.lone_gate.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    /// The seated worker ids, in line order. Tests only.
    #[cfg(test)]
    pub(super) fn waiting_for_test(&self) -> Vec<String> {
        self.waiting().into_iter().map(|(_, id, _, _)| id).collect()
    }
}

/// The seated run's handle on its seat. Dropping it (the run ended, panicked or
/// was cancelled) gives the seat up, and with it the worker's claim.
pub(super) struct SeatHandle {
    seats: TrainSeats,
    token: u64,
    tip: String,
    commands: Vec<String>,
    left: oneshot::Receiver<()>,
}

impl SeatHandle {
    /// Take the seat back to run it: `None` when a train took it meanwhile.
    fn take_back(&self) -> Option<Seat> {
        self.seats.take(self.token)
    }
}

impl Drop for SeatHandle {
    fn drop(&mut self) {
        drop(self.seats.take(self.token));
    }
}

/// The `-c` options that give the train's merge commits a fixed author and
/// committer, so no git identity is needed.
fn train_identity() -> [String; 4] {
    [
        "-c".to_string(),
        format!("user.name={TRAIN_NAME}"),
        "-c".to_string(),
        format!("user.email={TRAIN_EMAIL}"),
    ]
}

/// Put the reused detached checkout `<workspace>/.worktrees/<dir>` on `tip`:
/// create it detached when it is missing, otherwise force it there and clean
/// everything but `target/`, which stays warm between runs. The merge train
/// uses [`TRAIN_DIR`], the lead's check run its own snapshot folder
/// ([`super::check_run::LEAD_SNAPSHOT_DIR`]). Neither is a `pool-<n>` name, so
/// the pool bookkeeping never counts, reuses or trims them.
///
/// A checkout that cannot be prepared (its registration broke, or its folder
/// is no longer a worktree) is repaired once: stale registrations are pruned,
/// the folder is re-created with `worktree add --detach`, and its `target/` is
/// moved aside and back so the build cache survives.
pub(super) async fn prepare_checkout(
    git: &dyn Git,
    workspace_root: &Path,
    dir: &str,
    tip: &str,
) -> Result<PathBuf, String> {
    let checkout = workspace_root.join(".worktrees").join(dir);
    match reuse_checkout(git, workspace_root, &checkout, tip).await {
        Ok(()) => Ok(checkout),
        Err(error) => {
            eprintln!("team: repairing the {dir} checkout: {error}");
            repair_checkout(git, workspace_root, &checkout, tip)
                .await
                .map_err(|repair| format!("{error}; the repair failed too: {repair}"))?;
            Ok(checkout)
        }
    }
}

/// Create the checkout, or put the existing one on `tip`.
async fn reuse_checkout(
    git: &dyn Git,
    workspace_root: &Path,
    checkout: &Path,
    tip: &str,
) -> Result<(), String> {
    if checkout.join(".git").exists() {
        phase3::run_ok(git, checkout, &["checkout", "--detach", "--force", tip]).await?;
        // `run`, not `Git::clean`: that one passes `-ff`, which would also
        // delete nested repositories the checks created.
        phase3::run_ok(git, checkout, &["clean", "-fdx", "-e", "target/"]).await
    } else {
        add_checkout(git, workspace_root, checkout, tip).await
    }
}

/// `git worktree add --detach <checkout> <tip>` from the workspace. The fresh
/// checkout has no `target/`, so a cache parked by an earlier repair that
/// failed half-way moves in as its `target/`.
async fn add_checkout(
    git: &dyn Git,
    workspace_root: &Path,
    checkout: &Path,
    tip: &str,
) -> Result<(), String> {
    git.worktree_add(workspace_root, checkout, None, tip).await?;
    adopt_parked_target(checkout);
    Ok(())
}

/// Where the checkout's `target/` waits while the checkout is re-created:
/// `<workspace>/.worktrees/<dir>-target`, beside `<workspace>/.worktrees/<dir>`.
fn parked_target(checkout: &Path) -> PathBuf {
    let name = checkout
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    checkout.with_file_name(format!("{name}-target"))
}

/// Move a parked cache into the fresh `checkout` as its `target/`. The parked
/// folder is deleted only when `target/` already exists (the checkout's own
/// cache wins); a move that fails otherwise leaves it parked for the next
/// fresh checkout.
fn adopt_parked_target(checkout: &Path) {
    let parked = parked_target(checkout);
    if !parked.is_dir() {
        return;
    }
    let target = checkout.join("target");
    if !target.exists() {
        match std::fs::rename(&parked, &target) {
            Ok(()) => return,
            Err(error) if !target.exists() => {
                eprintln!(
                    "team: {} stays parked; it could not move to {}: {error}",
                    parked.display(),
                    target.display()
                );
                return;
            }
            Err(_) => {}
        }
    }
    if let Err(error) = std::fs::remove_dir_all(&parked) {
        eprintln!("team: cannot clear {}: {error}", parked.display());
    }
}

/// Re-create the checkout once, keeping its `target/`. A failure after
/// the cache was parked moves it back into the old checkout when that folder
/// is still there; otherwise it stays parked and the next fresh checkout
/// adopts it ([`add_checkout`]).
async fn repair_checkout(
    git: &dyn Git,
    workspace_root: &Path,
    checkout: &Path,
    tip: &str,
) -> Result<(), String> {
    let parked = parked_target(checkout);
    let target = checkout.join("target");
    if target.is_dir() {
        // Two caches: the checkout's own is the newer one.
        if parked.exists() {
            std::fs::remove_dir_all(&parked)
                .map_err(|error| format!("cannot clear {}: {error}", parked.display()))?;
        }
        std::fs::rename(&target, &parked)
            .map_err(|error| format!("cannot move {} aside: {error}", target.display()))?;
    }
    let result = recreate_checkout(git, workspace_root, checkout, tip).await;
    if result.is_err() && parked.is_dir() && checkout.is_dir() && !target.exists() {
        if let Err(error) = std::fs::rename(&parked, &target) {
            eprintln!(
                "team: {} stays parked; it could not move back to {}: {error}",
                parked.display(),
                target.display()
            );
        }
    }
    result
}

/// Remove the checkout's folder, prune its stale registration and add it again.
async fn recreate_checkout(
    git: &dyn Git,
    workspace_root: &Path,
    checkout: &Path,
    tip: &str,
) -> Result<(), String> {
    if checkout.exists() {
        std::fs::remove_dir_all(checkout)
            .map_err(|error| format!("cannot remove {}: {error}", checkout.display()))?;
    }
    // With the folder gone, its registration is stale and the prune drops it.
    git.worktree_prune(workspace_root).await?;
    add_checkout(git, workspace_root, checkout, tip).await
}

/// Merge `tip` into the train checkout. A merge that fails is aborted; the
/// error is the reason the worker leaves the train.
async fn merge_into(git: &dyn Git, checkout: &Path, tip: &str) -> Result<(), String> {
    let identity = train_identity();
    let mut args: Vec<&str> = identity.iter().map(String::as_str).collect();
    args.extend(["merge", "--no-ff", "--no-edit", tip]);
    let output = git
        .run(checkout, &args)
        .await
        .map_err(|error| format!("could not be merged into it: {error}"))?;
    if output.status.success() {
        return Ok(());
    }
    if git.merge_abort(checkout).await.is_err() {
        // No merge in progress to abort, or a broken one: put the tree back on
        // the train's last commit either way.
        let _ = git.reset_hard(checkout, None).await;
    }
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    if text.contains("CONFLICT") {
        Err(CONFLICTS.to_string())
    } else {
        Err(format!(
            "could not be merged into it: {}",
            phase3::git_error(&["merge", "--no-ff", "--no-edit", tip], &output)
        ))
    }
}

impl CheckCtx {
    /// The background run of a worker's missing checks: like
    /// [`CheckCtx::run_worker`], but while it waits in line a train may take its
    /// seat, and when its own turn comes after a wait it may lead a train.
    pub(super) async fn run_seated(&self, mut seat: SeatHandle, mut ticket: MachineTicket) {
        #[cfg(test)]
        if self.inject_panic {
            panic!("injected check run panic");
        }
        // A run that skips every command never waits, so it never joins.
        if self.skips_everything(&seat.tip, &seat.commands).await {
            if let Some(own) = seat.take_back() {
                self.run_worker_turn(own, &mut Some(ticket), true).await;
            }
            return;
        }
        let left = tokio::select! {
            biased;
            _ = &mut seat.left => true,
            _ = ticket.wait(&self.config_dir) => false,
        };
        // A train took the seat (its run owns the claim now) or the worker
        // left the line: this run's place in line goes with the ticket.
        if left {
            return;
        }
        let Some(own) = seat.take_back() else {
            return;
        };
        // A train forms only at the moment the machine frees for a run that
        // waited, and only with company: otherwise this is a single run.
        if !ticket.waited_in_line() || self.check_runs.train.is_empty() {
            self.run_worker_turn(own, &mut Some(ticket), true).await;
            return;
        }
        self.run_train(own, ticket).await;
    }

    /// Whether every command would be skipped for `tip` (a documentation-only
    /// change, or `[paths]` matching nothing): such a run never waits in line.
    async fn skips_everything(&self, tip: &str, commands: &[String]) -> bool {
        let paths = load_check_paths(&self.workspace_root);
        let changes = worker_changes(&*self.git, &self.workspace_root, tip).await;
        skip_reasons(commands, &paths, changes.as_deref())
            .iter()
            .all(Option::is_some)
    }

    /// Lead a train from `head` and the seats waiting behind it, under `head`'s
    /// machine turn, then run alone whoever must, in queue order.
    async fn run_train(&self, head: Seat, ticket: MachineTicket) {
        let mut ticket = Some(ticket);
        let mut queue = vec![head];
        // Each seat taken hands its claim to this train: a panic or a cancel
        // must still tell the lead about each of them.
        let mut watch = TrainWatch {
            signals: self.signals.clone(),
            pending: Vec::new(),
        };
        for (token, worker_id, tip, commands) in self.check_runs.train.waiting() {
            // The train's results are recorded on every member, so a member
            // must have queued with exactly the head's command list; a worker
            // with another list keeps its seat and runs alone.
            if commands != queue[0].commands || self.skips_everything(&tip, &commands).await {
                continue;
            }
            if let Some(seat) = self.check_runs.train.take(token) {
                watch.pending.push(worker_id);
                queue.push(seat);
            }
        }
        // Every seat in the train has its turn now: a stop cancels it.
        for seat in &queue {
            self.check_runs.mark_running(&seat.worker_id);
        }
        if queue.len() < 2 {
            self.run_singles(queue, ticket, &mut watch).await;
            return;
        }
        let prepared = match phase3::tip(&*self.git, &self.workspace_root).await {
            Ok(lead_tip) => prepare_checkout(&*self.git, &self.workspace_root, TRAIN_DIR, &lead_tip)
                .await
                .map(|checkout| (lead_tip, checkout)),
            Err(error) => Err(error),
        };
        let (lead_tip, checkout) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                eprintln!("team: the merge train checkout could not be prepared: {error}");
                self.run_singles(queue, ticket, &mut watch).await;
                return;
            }
        };
        let mut train = MergeTrain {
            lead_tip,
            train_tip: String::new(),
            members: Vec::new(),
            skipped: Vec::new(),
        };
        // Queue order, with whether each seat made it into the train.
        let mut seats: Vec<(Seat, bool)> = Vec::new();
        for seat in queue {
            // A stopped worker leaves without a word: its stop answered.
            if self.check_runs.is_cancelled(&seat.worker_id) {
                watch.done(&seat.worker_id);
                continue;
            }
            // The tip is read again right before the merge: the worker may
            // have committed while it waited.
            if let Some(reason) = self.changed_reason(&seat).await {
                watch.done(&seat.worker_id);
                self.leave_line(seat, &reason);
                continue;
            }
            match merge_into(&*self.git, &checkout, &seat.tip).await {
                Ok(()) => {
                    train.members.push((seat.worker_id.clone(), seat.tip.clone()));
                    seats.push((seat, true));
                }
                Err(reason) => {
                    train.skipped.push((seat.worker_id.clone(), reason));
                    seats.push((seat, false));
                }
            }
        }
        // A train of one is just a normal single run.
        if train.members.len() < 2 {
            let alone = seats.into_iter().map(|(seat, _)| seat).collect();
            self.run_singles(alone, ticket, &mut watch).await;
            return;
        }
        train.train_tip = match phase3::tip(&*self.git, &checkout).await {
            Ok(tip) => tip,
            Err(error) => {
                eprintln!("team: the merge train tip could not be read: {error}");
                let alone = seats.into_iter().map(|(seat, _)| seat).collect();
                self.run_singles(alone, ticket, &mut watch).await;
                return;
            }
        };
        for (worker_id, reason) in &train.skipped {
            self.notice(
                format!("checks:{worker_id}:train:{}", now_key()),
                format!(
                    "worker_id={worker_id}\n{worker_id} left merge train {} ({}) because it {reason}; its own check run follows.",
                    short(&train.train_tip),
                    train.member_ids().join(", ")
                ),
            );
        }
        // Never the lead checkout's forgiving rule and no flake rerun; the
        // worker-scope list, with the commands the members' union of changes
        // cannot affect skipped like a worker run skips them.
        let commands = seats[0].0.commands.clone();
        let paths = load_check_paths(&self.workspace_root);
        let changes = train_changes(&*self.git, &checkout, &train.lead_tip, &train.train_tip).await;
        let reasons = skip_reasons(&commands, &paths, changes.as_deref());
        let mut notes = path_notes(&paths);
        notes.extend(scope_notes(&load_check_scopes(&self.workspace_root)));
        notes.extend(lane_notes(&load_check_lanes(&self.workspace_root)));
        let to_run = commands_to_run(&commands, &reasons);
        let lanes = command_lanes(&self.workspace_root, &to_run);
        // The wait belongs to no single notice of a train.
        if let Some(ticket) = ticket.as_mut() {
            ticket.forget_wait();
        }
        let run = (!to_run.is_empty()).then(|| {
            self.check_runs.activity.begin(
                RunSubject {
                    kind: CheckRunKind::Train,
                    worker_ids: train.member_ids().into_iter().map(str::to_string).collect(),
                    tip: None,
                    train_sha: Some(train.train_tip.clone()),
                    lead_tip: Some(train.lead_tip.clone()),
                },
                &to_run,
            )
        });
        // A member's stop cancels the train's commands (plan f8088ffd step
        // 25): the rest run alone, as after a failed train.
        let member_ids: Vec<String> = train.members.iter().map(|(id, _)| id.clone()).collect();
        let outcome = if to_run.is_empty() {
            Some(Ok(skipped_report(&commands, &reasons, notes)))
        } else {
            tokio::select! {
                biased;
                () = self.check_runs.cancelled_any(&member_ids) => None,
                outcome = run_all_observed(self.git.clone(), &checkout, &to_run, &lanes, &self.config_dir, run.as_ref(), true) => {
                    Some(outcome.map(|report| with_skipped(&commands, &reasons, report, notes)))
                }
            }
        };
        let Some(outcome) = outcome else {
            let stopped: Vec<String> = member_ids
                .iter()
                .filter(|id| self.check_runs.is_cancelled(id))
                .cloned()
                .collect();
            if let Some(run) = &run {
                run.finish(Err(&cancelled_reason(&stopped)));
            }
            self.train_stopped(&train, seats, ticket, &mut watch).await;
            return;
        };
        if let Some(run) = &run {
            run.finish(outcome.as_ref().map_err(String::as_str));
        }
        match outcome {
            Ok(report) if report.all_passed() => {
                let mut alone = Vec::new();
                for (seat, member) in seats {
                    if self.check_runs.is_cancelled(&seat.worker_id) {
                        // Stopped after the train ran: nothing is recorded.
                        watch.done(&seat.worker_id);
                    } else if member {
                        let worker_id = seat.worker_id.clone();
                        self.record_member(&train, &report, seat).await;
                        watch.done(&worker_id);
                    } else {
                        alone.push(seat);
                    }
                }
                self.run_singles(alone, ticket, &mut watch).await;
            }
            failed => {
                let what = match &failed {
                    Ok(report) => failed_commands(report),
                    Err(error) => format!("to run: {error}"),
                };
                let blocks = match &failed {
                    Ok(report) => report
                        .outcomes
                        .iter()
                        .filter(|outcome| !outcome.passed)
                        .map(|outcome| format!("\n{}", outcome.notice_block()))
                        .collect::<String>(),
                    Err(_) => String::new(),
                };
                for (worker_id, _) in &train.members {
                    self.notice(
                        format!("checks:{worker_id}:train:{}", now_key()),
                        format!(
                            "worker_id={worker_id}\nMerge train {} ({}) failed {what}; nothing was recorded on {worker_id}. Its own check run follows.{blocks}",
                            short(&train.train_tip),
                            train.member_ids().join(", ")
                        ),
                    );
                }
                // No bisection: every worker runs alone, in queue order.
                let alone = seats.into_iter().map(|(seat, _)| seat).collect();
                self.run_singles(alone, ticket, &mut watch).await;
            }
        }
    }

    /// A member was stopped while the train ran: its commands were killed, so
    /// nothing is recorded. The stopped members leave; every other worker
    /// hears why and runs alone, in queue order.
    async fn train_stopped(
        &self,
        train: &MergeTrain,
        seats: Vec<(Seat, bool)>,
        ticket: Option<MachineTicket>,
        watch: &mut TrainWatch,
    ) {
        let stopped: Vec<&str> = train
            .member_ids()
            .into_iter()
            .filter(|id| self.check_runs.is_cancelled(id))
            .collect();
        let mut alone = Vec::new();
        for (seat, _) in seats {
            if self.check_runs.is_cancelled(&seat.worker_id) {
                watch.done(&seat.worker_id);
                continue;
            }
            let worker_id = &seat.worker_id;
            self.notice(
                format!("checks:{worker_id}:train:{}", now_key()),
                format!(
                    "worker_id={worker_id}\nMerge train {} ({}) was cancelled because {} was stopped; nothing was recorded on {worker_id}. Its own check run follows.",
                    short(&train.train_tip),
                    train.member_ids().join(", "),
                    stopped.join(", ")
                ),
            );
            alone.push(seat);
        }
        self.run_singles(alone, ticket, watch).await;
    }

    /// Run each seat alone, in order, under the train's machine turn; the last
    /// one gives the turn up.
    async fn run_singles(
        &self,
        seats: Vec<Seat>,
        mut ticket: Option<MachineTicket>,
        watch: &mut TrainWatch,
    ) {
        let last = seats.len();
        #[cfg(test)]
        if last > 0 {
            if let Some(gate) = self.check_runs.train.take_lone_gate() {
                let _ = gate.await;
            }
        }
        for (index, seat) in seats.into_iter().enumerate() {
            let worker_id = seat.worker_id.clone();
            self.run_worker_turn(seat, &mut ticket, index + 1 == last).await;
            watch.done(&worker_id);
            // The wait note went out with the first run; the others under the
            // same turn did not wait.
            if let Some(ticket) = ticket.as_mut() {
                ticket.forget_wait();
            }
        }
    }

    /// Why a queued worker may no longer join a train, `None` when it may: it
    /// must still be a local, reviewed, idle worker with no open finding and a
    /// clean checkout on the tip it queued with.
    async fn changed_reason(&self, seat: &Seat) -> Option<String> {
        let record = {
            let records = self.records.lock().await;
            records.iter().find(|worker| worker.id == seat.worker_id).cloned()
        };
        let Some(record) = record else {
            return Some("it is no longer on the team".to_string());
        };
        if record.remote.is_some() {
            return Some("its checkout is on a remote host".to_string());
        }
        if matches!(
            record.status,
            WorkerStatus::Merging
                | WorkerStatus::Merged
                | WorkerStatus::Cancelled
                | WorkerStatus::Stopped
                | WorkerStatus::Failed
        ) {
            return Some(format!("it is {:?}", record.status));
        }
        if record.findings.iter().any(|finding| finding.status == "open") {
            return Some("it has an open finding".to_string());
        }
        if record.review.as_ref().map(|review| review.tip.as_str()) != Some(seat.tip.as_str()) {
            return Some("its review is not at the tip it queued with".to_string());
        }
        let busy = self
            .live
            .lock()
            .await
            .get(&seat.worker_id)
            .is_some_and(|live| live.busy.load(Ordering::SeqCst));
        if busy {
            return Some("it is busy".to_string());
        }
        if phase3::require_clean(&*self.git, &seat.worktree, "worker").await.is_err() {
            return Some("its checkout has uncommitted changes".to_string());
        }
        match phase3::tip(&*self.git, &seat.worktree).await {
            Ok(now) if now == seat.tip => None,
            Ok(now) => Some(format!(
                "its tip moved from {} to {}",
                short(&seat.tip),
                short(&now)
            )),
            Err(error) => Some(format!("its tip cannot be read: {error}")),
        }
    }

    /// A worker that changed while it waited leaves the line: its claim goes,
    /// nothing runs, and its next review starts its checks again.
    fn leave_line(&self, seat: Seat, reason: &str) {
        let worker_id = seat.worker_id.clone();
        drop(seat);
        self.notice(
            format!("checks:{worker_id}:train:{}", now_key()),
            format!(
                "worker_id={worker_id}\n{worker_id} changed while it waited for the machine's check run ({reason}), so it left the line before its merge train. Nothing was run or recorded; review it again or run team_run_checks to check it."
            ),
        );
    }

    /// Record a passed train on one member's own tip and tell the lead.
    async fn record_member(&self, train: &MergeTrain, report: &RunReport, seat: Seat) {
        let Seat {
            worker_id,
            worktree,
            tip,
            guard,
            ..
        } = seat;
        let header = format!("worker_id={worker_id}");
        let now = phase3::tip(&*self.git, &worktree).await.unwrap_or_default();
        let text = if now != tip {
            format!(
                "{header}\nMerge train {} passed, but {worker_id}'s tip moved from {} to {} while it ran, so nothing was recorded. Run team_run_checks again.",
                short(&train.train_tip),
                short(&tip),
                short(&now)
            )
        } else {
            let recorder =
                CheckRecorder::new(&self.records, &self.usage, &self.save_lock, &self.persistence);
            let mut problem = None;
            for outcome in &report.outcomes {
                let check = WorkerCheck {
                    name: outcome.command.clone(),
                    status: "passed".to_string(),
                    detail: Some(member_check_detail(
                        outcome.skipped,
                        &outcome.headline,
                        &train.detail(&worker_id),
                    )),
                    tip: tip.clone(),
                };
                if let Err(error) = recorder.record_at_tip(&worker_id, check).await {
                    problem = Some(error);
                    break;
                }
            }
            if problem.is_none() {
                problem = save_workers(&self.records, &self.usage, &self.save_lock, &self.persistence)
                    .await
                    .err();
            }
            if problem.is_none() {
                self.check_runs.note_recorded(&worker_id, &tip, report);
            }
            let next = match problem {
                Some(error) => format!("The results could not be recorded: {error}"),
                None => format!(
                    "Merging {} in this queue order onto the lead tip {} matches what was checked.\nMerge it with team_merge.",
                    train.member_ids().join(", then "),
                    short(&train.lead_tip)
                ),
            };
            Self::notice_text(
                Some(&header),
                &format!(
                    "Mnemo ran the checks for {worker_id} at {} on merge train {} with {}",
                    short(&tip),
                    short(&train.train_tip),
                    train.others(&worker_id)
                ),
                report,
                &next,
            )
        };
        // The claim goes before the notice, so the lead's merge is not refused.
        drop(guard);
        self.notice(format!("checks:{worker_id}:{}", now_key()), text);
    }
}

/// The members a train took from the line whose final notice has not gone out
/// yet. The head's own run is supervised by its spawn; when the train stops
/// unexpectedly (a panic or a cancel drops it with members pending), each of
/// them gets the same "stopped unexpectedly" notice the head gets.
struct TrainWatch {
    signals: tokio::sync::broadcast::Sender<super::BoardSignal>,
    pending: Vec<String>,
}

impl TrainWatch {
    /// `worker_id`'s final notice went out (or it left the line with one).
    fn done(&mut self, worker_id: &str) {
        self.pending.retain(|pending| pending != worker_id);
    }
}

impl Drop for TrainWatch {
    fn drop(&mut self) {
        for worker_id in self.pending.drain(..) {
            let _ = self.signals.send(super::BoardSignal::Notice {
                key: format!("checks:{worker_id}:stopped:{}", now_key()),
                text: stopped_text(&worker_id),
            });
        }
    }
}

/// The notice a check run that stopped unexpectedly leaves for `worker_id`:
/// the text the spawned run's supervisor sends.
fn stopped_text(worker_id: &str) -> String {
    format!(
        "worker_id={worker_id}\nMnemo's check run for {worker_id} stopped unexpectedly; nothing was recorded. Run team_run_checks again."
    )
}

/// The failed commands of a train report, for its notice.
fn failed_commands(report: &RunReport) -> String {
    let failed: Vec<String> = report
        .outcomes
        .iter()
        .filter(|outcome| !outcome.passed)
        .map(|outcome| format!("`{}`", outcome.command))
        .collect();
    if failed.is_empty() {
        "(a command returned no result)".to_string()
    } else {
        failed.join(", ")
    }
}

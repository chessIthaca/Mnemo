// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! The background mutation sweep after every merge (plan a4cdac51, step 3).
//!
//! A successful `team_merge` queues its merge commit here when
//! `.coding/checks.toml` `[mutation]` has a `sweep` command; without one
//! nothing is queued and nothing is ever said. The queue is a FIFO with at
//! most one entry per worker, saved to `<state dir>/mutation-sweep.json`
//! (temp file, then rename) so a restart resumes it.
//!
//! One background loop per runtime runs the sweeps, one at a time. A sweep
//! starts only while Mnemo's check runs are idle (none running, none queued),
//! no heavy command waits for a machine slot ([`HeavySlots::waiters`]), and a
//! heavy slot is free; it holds that slot until it ends. While it runs the
//! loop looks every 5 s: the moment a check run is running or queued, or a
//! heavy command (a worker's build, say) waits for a slot, the sweep's future
//! is dropped, which kills its whole process tree, the slot goes back, and the
//! entry stays at the head of the queue to start again from scratch once
//! everything is idle. The loop
//! takes neither the merge lock nor the checkout pool lock, and it works only
//! in its own checkout, `<workspace>/.worktrees/mutation-sweep`.
//!
//! A sweep with surviving mutants adds ONE backlog item per merged worker,
//! ending with the marker line `[mutation-sweep:<worker_id>]`; a clean sweep
//! adds nothing. Either way the lead gets one notice keyed
//! `mutation-sweep:<worker_id>:<short merge sha>`. Nothing here ever blocks a merge or records a
//! finding on a worker: nearby tests can miss a catch a distant test makes, so
//! the results are only "likely untested".

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, RwLock as StdRwLock};
use std::time::Duration;

use async_trait::async_trait;
use mnemo::machine_slots::{HeavySlots, SlotAttempt, SlotGuard};
use mnemo::project::git_seam::Git;
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, Notify};

use crate::mnemo2::backlog;

use super::check_run::activity::CheckActivity;
use super::proof::{self, Mutant, MutationCfg};
use super::record::WorkerRecord;
use super::{short_sha, unix_ms, BoardSignal, TeamRuntime};

/// The sweep's own checkout under `<workspace>/.worktrees`. Never a `pool-<n>`
/// name, so the pool bookkeeping never counts, reuses or trims it, and its
/// `target/` stays warm between sweeps.
pub(super) const MUTATION_SWEEP_DIR: &str = "mutation-sweep";

/// The queue file in the team's state dir.
pub(super) const MUTATION_SWEEP_FILE: &str = "mutation-sweep.json";

/// One sweep's wall-clock budget.
const SWEEP_LIMIT: Duration = Duration::from_secs(90 * 60);

/// How often a waiting or running sweep looks at the check runs.
const ACTIVITY_POLL: Duration = Duration::from_secs(5);

/// How many surviving mutants a backlog item lists at most.
const LISTED_MUTANTS: usize = 30;

/// The longest text the backlog accepts (its `MAX_IDEA_CHARS`): an item that
/// would be longer lists fewer mutants.
const BACKLOG_TEXT_LIMIT: usize = 2000;

/// How [`proof::run_mutation_sweep`]'s error starts when the budget ran out.
const CUT_SHORT_PREFIX: &str = "mutation sweep stopped after";

/// One queued sweep: a merged worker and its merge commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct SweepEntry {
    pub(super) worker_id: String,
    pub(super) plan_id: Option<String>,
    pub(super) plan_step: Option<usize>,
    /// The merge commit; the sweep covers `<commit>^1..<commit>`.
    pub(super) commit: String,
    pub(super) queued_ms: u64,
}

/// The queue file's shape.
#[derive(Debug, Default, Serialize, Deserialize)]
struct SweepFile {
    #[serde(default)]
    queue: Vec<SweepEntry>,
}

/// What one sweep needs.
pub(super) struct SweepJob {
    pub(super) git: Arc<dyn Git>,
    pub(super) workspace_root: PathBuf,
    pub(super) commit: String,
    pub(super) worker_id: String,
    pub(super) cfg: MutationCfg,
    pub(super) limit: Duration,
}

/// The sweep itself, behind a seam a test answers without cargo.
#[async_trait]
pub(super) trait SweepRunner: Send + Sync {
    /// Prepare the sweep checkout on the merge commit and run the sweep over
    /// the merge. Dropping the future stops the run and kills its tree.
    async fn sweep(&self, job: SweepJob) -> Result<Vec<Mutant>, String>;
}

/// The real sweep: [`super::merge_train::prepare_checkout`] on the merge
/// commit (before EVERY run: a killed `--in-place` run can leave mutated files
/// behind), then [`proof::run_mutation_sweep`] over `<commit>^1..<commit>`.
pub(super) struct RealSweeps;

#[async_trait]
impl SweepRunner for RealSweeps {
    async fn sweep(&self, job: SweepJob) -> Result<Vec<Mutant>, String> {
        let checkout = super::merge_train::prepare_checkout(
            &*job.git,
            &job.workspace_root,
            MUTATION_SWEEP_DIR,
            &job.commit,
        )
        .await
        .map_err(|error| format!("the sweep checkout could not be prepared: {error}"))?;
        let base = job
            .git
            .resolve(&checkout, &format!("{}^1", job.commit))
            .await
            .map_err(|error| format!("the merge's first parent could not be read: {error}"))?
            .ok_or_else(|| format!("{} has no first parent", short_sha(&job.commit)))?;
        proof::run_mutation_sweep(
            &*job.git,
            job.workspace_root,
            checkout,
            base,
            job.commit,
            job.cfg,
            job.worker_id,
            job.limit,
        )
        .await
    }
}

/// What the loop reads from the runtime: cheap clones, never the runtime
/// itself and never one of its locks.
#[derive(Clone)]
pub(super) struct SweepEnv {
    pub(super) workspace_root: PathBuf,
    /// The lead's config dir: the heavy machine slots are the ones the proofs
    /// take (`RealProofs::heavy_slots`).
    pub(super) config_dir: PathBuf,
    pub(super) git: Arc<dyn Git>,
    pub(super) activity: CheckActivity,
    pub(super) signals: broadcast::Sender<BoardSignal>,
}

/// The state the runtime and its loop share.
struct Shared {
    /// The queue file; `None` keeps the queue in memory only.
    file: Option<PathBuf>,
    /// The team ledger's shutdown flag: once set, the file is frozen, so the
    /// sweep a shutdown cuts off stays queued for the next start.
    closed: Arc<AtomicBool>,
    queue: StdMutex<Vec<SweepEntry>>,
    /// Set by [`MutationSweeps::stop`]: the loop ends.
    stopped: AtomicBool,
    /// Whether the loop was started.
    started: AtomicBool,
    /// Wakes the loop: a new entry, or a stop.
    wake: Notify,
    runner: StdRwLock<Arc<dyn SweepRunner>>,
    /// The check-run poll interval in milliseconds (tests shorten it).
    poll_ms: AtomicU64,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<SweepEntry>> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    fn poll(&self) -> Duration {
        Duration::from_millis(self.poll_ms.load(Ordering::SeqCst))
    }

    fn runner(&self) -> Arc<dyn SweepRunner> {
        self.runner
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn head(&self) -> Option<SweepEntry> {
        self.lock().first().cloned()
    }

    /// Take a finished sweep's entry out of the queue. An entry the same
    /// worker re-queued with another commit meanwhile stays.
    fn finish(&self, entry: &SweepEntry) {
        let mut queue = self.lock();
        let before = queue.len();
        queue.retain(|queued| !(queued.worker_id == entry.worker_id && queued.commit == entry.commit));
        if queue.len() != before {
            self.write(&queue);
        }
    }

    /// Drop every entry (the sweep was switched off).
    fn clear(&self) {
        let mut queue = self.lock();
        queue.clear();
        self.write(&queue);
    }

    /// Write the queue (temp file, then rename), unless the team is shutting
    /// down. Called under the queue's lock, so writes land in order.
    fn write(&self, queue: &[SweepEntry]) {
        let Some(file) = &self.file else {
            return;
        };
        if self.closed.load(Ordering::SeqCst) {
            return;
        }
        let text = match serde_json::to_string_pretty(&SweepFile {
            queue: queue.to_vec(),
        }) {
            Ok(text) => text,
            Err(error) => {
                eprintln!("team: could not encode the mutation sweep queue: {error}");
                return;
            }
        };
        let temp = file.with_extension("json.tmp");
        let written = mnemo::durable::write_synced(&temp, text.as_bytes())
            .and_then(|()| std::fs::rename(&temp, file));
        if let Err(error) = written {
            eprintln!(
                "team: could not save the mutation sweep queue to {}: {error}",
                file.display()
            );
        } else {
            mnemo::durable::sync_parent_dir(file);
        }
    }
}

/// The merge sweeps of one runtime: the saved queue and its one loop.
pub(super) struct MutationSweeps {
    shared: Arc<Shared>,
}

impl MutationSweeps {
    /// The queue saved under `state_dir`, read back as a previous run left it
    /// (a missing or unreadable file is an empty queue), frozen once `closed`
    /// is set.
    pub(super) fn open(state_dir: &Path, closed: Arc<AtomicBool>) -> Self {
        // A test registers its runner for the state dir before the runtime
        // opens, so the loop started at open never reaches the real sweep.
        #[cfg(test)]
        let (runner, poll): (Arc<dyn SweepRunner>, Duration) = tests::preset_runner(state_dir)
            .unwrap_or_else(|| (Arc::new(RealSweeps), ACTIVITY_POLL));
        #[cfg(not(test))]
        let (runner, poll): (Arc<dyn SweepRunner>, Duration) = (Arc::new(RealSweeps), ACTIVITY_POLL);
        let file = state_dir.join(MUTATION_SWEEP_FILE);
        let queue = match std::fs::read_to_string(&file) {
            Ok(text) => match serde_json::from_str::<SweepFile>(&text) {
                Ok(saved) => saved.queue,
                Err(error) => {
                    eprintln!("team: ignoring the unreadable {}: {error}", file.display());
                    Vec::new()
                }
            },
            Err(_) => Vec::new(),
        };
        Self {
            shared: Arc::new(Shared {
                file: Some(file),
                closed,
                queue: StdMutex::new(queue),
                stopped: AtomicBool::new(false),
                started: AtomicBool::new(false),
                wake: Notify::new(),
                runner: StdRwLock::new(runner),
                poll_ms: AtomicU64::new(poll.as_millis() as u64),
            }),
        }
    }

    /// Queue one merge at the end of the line and wake the loop. A worker
    /// already in line keeps its place and takes the newer commit. Only
    /// writes the file: it never waits for a sweep.
    pub(super) fn enqueue(&self, entry: SweepEntry) {
        {
            let mut queue = self.shared.lock();
            match queue.iter_mut().find(|queued| queued.worker_id == entry.worker_id) {
                Some(queued) => *queued = entry,
                None => queue.push(entry),
            }
            self.shared.write(&queue);
        }
        self.shared.wake.notify_one();
    }

    /// Start the one sweep loop, tracked in `tasks` so a shutdown waits for it.
    /// A second call does nothing.
    pub(super) fn start(&self, env: SweepEnv, tasks: &mnemo::headless::BackgroundTasks) {
        if self.shared.started.swap(true, Ordering::SeqCst) {
            return;
        }
        tasks.register(tokio::spawn(sweep_loop(self.shared.clone(), env)));
    }

    /// End the loop: a running sweep is dropped (its tree killed) and stays
    /// queued for the next start.
    pub(super) fn stop(&self) {
        self.shared.stopped.store(true, Ordering::SeqCst);
        self.shared.wake.notify_one();
    }

    /// The queue, head first.
    #[cfg(test)]
    pub(super) fn queue_for_test(&self) -> Vec<SweepEntry> {
        self.shared.lock().clone()
    }

    /// Replace the sweep seam. Tests only.
    #[cfg(test)]
    pub(super) fn set_runner_for_test(&self, runner: Arc<dyn SweepRunner>) {
        *self
            .shared
            .runner
            .write()
            .unwrap_or_else(|e| e.into_inner()) = runner;
    }

    /// Shorten the check-run poll. Tests only.
    #[cfg(test)]
    pub(super) fn set_poll_for_test(&self, poll: Duration) {
        self.shared
            .poll_ms
            .store(poll.as_millis() as u64, Ordering::SeqCst);
    }
}

impl Drop for MutationSweeps {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The `[mutation]` table of `.coding/checks.toml`, read the way
/// [`proof::load_proof_config`] reads it, but keeping the read or parse error
/// that one hides: a broken file must not look like a switched-off sweep.
#[derive(Debug, Default, Deserialize)]
struct SweepTables {
    #[serde(default)]
    mutation: Option<MutationCfg>,
}

/// Whether the project sweeps.
enum SweepSetting {
    /// `[mutation]` has a non-empty `sweep` command.
    On(MutationCfg),
    /// The file is missing, or it parses with no `sweep` command.
    Off,
    /// The file cannot be read or parsed: nothing is decided until it can.
    Unreadable(String),
}

/// Read the sweep setting from `<workspace_root>/.coding/checks.toml`.
fn sweep_setting(workspace_root: &Path) -> SweepSetting {
    let path = workspace_root.join(".coding").join("checks.toml");
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return SweepSetting::Off,
        Err(error) => return SweepSetting::Unreadable(format!("{}: {error}", path.display())),
    };
    match toml::from_str::<SweepTables>(&text) {
        Ok(tables) => match tables
            .mutation
            .filter(|cfg| cfg.sweep.as_deref().is_some_and(|sweep| !sweep.trim().is_empty()))
        {
            Some(cfg) => SweepSetting::On(cfg),
            None => SweepSetting::Off,
        },
        Err(error) => SweepSetting::Unreadable(format!("{} is not valid TOML: {error}", path.display())),
    }
}

/// The `[mutation]` table when it has a non-empty `sweep` command.
fn sweep_config(workspace_root: &Path) -> Option<MutationCfg> {
    match sweep_setting(workspace_root) {
        SweepSetting::On(cfg) => Some(cfg),
        SweepSetting::Off | SweepSetting::Unreadable(_) => None,
    }
}

/// No check run is running and none waits.
fn check_runs_idle(activity: &CheckActivity) -> bool {
    let snapshot = activity.snapshot();
    snapshot.running.is_none() && snapshot.queue.is_empty()
}

/// Nothing the sweep must yield to: no check run is running or queued, and no
/// heavy command waits for a machine slot in `watched`'s dir.
fn may_sweep(activity: &CheckActivity, watched: &HeavySlots) -> bool {
    check_runs_idle(activity) && watched.waiters() == 0
}

/// The machine's slot dir, for counting the heavy commands that wait there.
/// Its slot count does not matter, so it works even when the config that
/// names the count cannot be read.
fn watched_slots(config_dir: &Path) -> HeavySlots {
    HeavySlots::with_slots(mnemo::machine_slots::default_dir(config_dir), 1)
}

/// The machine's heavy slots, as the proofs take them: under the config dir,
/// with its `[general.machine]` limit. `None` when the config cannot be read
/// (the sweep then runs unslotted: the limit is an optimisation).
fn heavy_slots(config_dir: &Path) -> Option<HeavySlots> {
    let config = mnemo::config::Config::load(config_dir).ok()?;
    Some(HeavySlots::new(
        mnemo::machine_slots::default_dir(config_dir),
        config.general.general.machine.heavy_commands,
    ))
}

/// Wait until the check runs are idle, no heavy command waits, and a heavy
/// slot is free; the guard holds the slot. `None` once the loop is stopped.
async fn wait_for_turn(
    shared: &Shared,
    env: &SweepEnv,
    slots: Option<&HeavySlots>,
    watched: &HeavySlots,
) -> Option<SlotGuard> {
    loop {
        if shared.is_stopped() {
            return None;
        }
        if may_sweep(&env.activity, watched) {
            let Some(slots) = slots else {
                return Some(SlotGuard::none());
            };
            match slots.try_take() {
                SlotAttempt::Taken(guard) => return Some(guard),
                SlotAttempt::Busy => {}
                SlotAttempt::Unusable(error) => {
                    eprintln!(
                        "team: the heavy slots under {} cannot be used ({error}); the mutation sweep runs unslotted",
                        slots.dir().display()
                    );
                    return Some(SlotGuard::none());
                }
            }
        }
        tokio::select! {
            () = tokio::time::sleep(shared.poll()) => {}
            () = shared.wake.notified() => {}
        }
    }
}

/// The one sweep loop: the head entry runs when its turn comes, yields to
/// every check run, and is reported once it ends.
async fn sweep_loop(shared: Arc<Shared>, env: SweepEnv) {
    // The last unreadable-config error logged, so a broken file is logged
    // once, not at every poll.
    let mut reported: Option<String> = None;
    loop {
        if shared.is_stopped() {
            return;
        }
        if shared.head().is_none() {
            shared.wake.notified().await;
            continue;
        }
        if !sweep_still_on(&shared, &env, &mut reported) {
            if shared.head().is_some() {
                // Unreadable: keep the queue and look again after one poll.
                tokio::select! {
                    () = tokio::time::sleep(shared.poll()) => {}
                    () = shared.wake.notified() => {}
                }
            }
            continue;
        }
        let slots = heavy_slots(&env.config_dir);
        let watched = watched_slots(&env.config_dir);
        let Some(slot) = wait_for_turn(&shared, &env, slots.as_ref(), &watched).await else {
            return;
        };
        // The wait can be long: the sweep may have been switched off, and the
        // worker may have been queued again with a newer commit meanwhile.
        // What holds now is what runs.
        let cfg = match sweep_setting(&env.workspace_root) {
            SweepSetting::On(cfg) => cfg,
            SweepSetting::Off | SweepSetting::Unreadable(_) => {
                drop(slot);
                continue;
            }
        };
        let Some(entry) = shared.head() else {
            continue;
        };
        let job = SweepJob {
            git: env.git.clone(),
            workspace_root: env.workspace_root.clone(),
            commit: entry.commit.clone(),
            worker_id: entry.worker_id.clone(),
            cfg,
            limit: SWEEP_LIMIT,
        };
        let runner = shared.runner();
        let outcome = {
            let mut run = runner.sweep(job);
            // One fixed interval per sweep: a wake (a new entry) never pushes
            // the next look at the check runs back.
            let poll = shared.poll();
            let mut look = tokio::time::interval_at(tokio::time::Instant::now() + poll, poll);
            look.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    result = &mut run => break Some(result),
                    _ = look.tick() => {
                        if shared.is_stopped() || !may_sweep(&env.activity, &watched) {
                            break None;
                        }
                    }
                    () = shared.wake.notified() => {
                        if shared.is_stopped() {
                            break None;
                        }
                    }
                }
            }
            // `run` drops here: a stopped sweep's process tree dies with it.
        };
        drop(slot);
        let Some(result) = outcome else {
            if shared.is_stopped() {
                return;
            }
            // The entry never left the head of the queue: it starts again
            // from scratch once the check runs are idle.
            eprintln!(
                "team: stopped the mutation sweep of {} for a check run or a waiting heavy command; it starts again later",
                entry.worker_id
            );
            continue;
        };
        report(&env, &entry, result);
        shared.finish(&entry);
    }
}

/// Whether the sweep may go on: `true` when it is on. When it was switched off
/// the queue is cleared (no sweep, no queue, no notices); when the file cannot
/// be read or parsed the queue is kept and the error logged once.
fn sweep_still_on(shared: &Shared, env: &SweepEnv, reported: &mut Option<String>) -> bool {
    match sweep_setting(&env.workspace_root) {
        SweepSetting::On(_) => {
            *reported = None;
            true
        }
        SweepSetting::Off => {
            *reported = None;
            eprintln!("team: the mutation sweep is off; dropped the queued sweeps");
            shared.clear();
            false
        }
        SweepSetting::Unreadable(error) => {
            if reported.as_deref() != Some(error.as_str()) {
                eprintln!("team: the mutation sweep waits for a readable checks file: {error}");
                *reported = Some(error);
            }
            false
        }
    }
}

/// Send the lead the one notice of a finished sweep, adding the backlog item
/// when mutants survived.
fn report(env: &SweepEnv, entry: &SweepEntry, result: Result<Vec<Mutant>, String>) {
    let head = format!(
        "Mutation sweep of {}'s merge {}",
        entry.worker_id,
        short_sha(&entry.commit)
    );
    let summary = match result {
        Ok(mutants) if mutants.is_empty() => {
            format!("{head}: clean, a nearby test caught every mutant of the changed lines.")
        }
        Ok(mutants) => {
            let count = mutants.len();
            match add_backlog_item(&env.workspace_root, entry, &mutants) {
                Ok(true) => format!("{head}: {count} likely untested, backlog item added."),
                Ok(false) => format!(
                    "{head}: {count} likely untested; the backlog already has its item."
                ),
                Err(error) => format!(
                    "{head}: {count} likely untested, but the backlog item could not be added: {error}"
                ),
            }
        }
        Err(message) if message.starts_with(CUT_SHORT_PREFIX) => {
            format!("{head}: stopped after the budget, so it was cut short.\n{message}")
        }
        Err(reason) => format!("{head}: could not run: {reason}"),
    };
    let _ = env.signals.send(BoardSignal::Notice {
        key: format!("mutation-sweep:{}:{}", entry.worker_id, short_sha(&entry.commit)),
        text: format!("worker_id={}\n{summary}", entry.worker_id),
    });
}

/// The marker line a sweep's backlog item ends with.
pub(super) fn sweep_marker(worker_id: &str) -> String {
    format!("[mutation-sweep:{worker_id}]")
}

/// Add the item for `entry`'s surviving mutants, unless a live item already
/// carries its marker. `Ok(false)` when one did.
fn add_backlog_item(root: &Path, entry: &SweepEntry, mutants: &[Mutant]) -> Result<bool, String> {
    let file = backlog::backlog_file(root);
    let marker = sweep_marker(&entry.worker_id);
    if backlog::read_items(&file)
        .iter()
        .any(|item| item.text.contains(&marker))
    {
        return Ok(false);
    }
    backlog::add_item(&file, &backlog_text(entry, mutants))?;
    Ok(true)
}

/// The backlog item's text. It lists up to [`LISTED_MUTANTS`] mutants, fewer
/// when the text would pass the backlog's length limit.
pub(super) fn backlog_text(entry: &SweepEntry, mutants: &[Mutant]) -> String {
    let mut listed = mutants.len().min(LISTED_MUTANTS);
    loop {
        let text = compose_backlog_text(entry, mutants, listed);
        if listed == 0 || text.chars().count() <= BACKLOG_TEXT_LIMIT {
            return text;
        }
        listed -= 1;
    }
}

fn compose_backlog_text(entry: &SweepEntry, mutants: &[Mutant], listed: usize) -> String {
    let plan = match (&entry.plan_id, entry.plan_step) {
        (Some(plan), Some(step)) => format!(" (plan {plan} step {})", step + 1),
        (Some(plan), None) => format!(" (plan {plan})"),
        _ => String::new(),
    };
    let mut lines: Vec<String> = mutants
        .iter()
        .take(listed)
        .map(|mutant| {
            if mutant.file.is_empty() {
                // A line the tool wrote in a shape that did not parse.
                format!("- {}", mutant.text)
            } else {
                format!("- {}:{}: {}", mutant.file, mutant.line, mutant.text)
            }
        })
        .collect();
    let more = mutants.len() - listed;
    if more > 0 {
        lines.push(format!("- ... and {more} more"));
    }
    format!(
        "Likely untested after merging {worker}{plan}: {count} changed line(s) no nearby test catches\n\n\
         {lines}\n\n\
         Found by the background mutation sweep, which runs only the changed modules' tests, so a test elsewhere may still catch some of these. Add tests for the ones that are real.\n\n\
         {marker}",
        worker = entry.worker_id,
        count = mutants.len(),
        lines = lines.join("\n"),
        marker = sweep_marker(&entry.worker_id),
    )
}

impl TeamRuntime {
    /// Queue a merged worker's merge for the background sweep, when the
    /// project configured one. Never fails and never waits: a merge is done
    /// before this runs.
    pub(super) fn queue_mutation_sweep(&self, worker: &WorkerRecord) {
        let Some(merge) = worker.merge.as_ref() else {
            return;
        };
        if sweep_config(&self.workspace_root).is_none() {
            return;
        }
        self.mutation_sweeps.enqueue(SweepEntry {
            worker_id: worker.id.clone(),
            plan_id: worker.plan_id.clone(),
            plan_step: worker.plan_step,
            commit: merge.commit.clone(),
            queued_ms: unix_ms(),
        });
    }

    /// Start the sweep loop on the queue [`MutationSweeps::open`] restored.
    pub(super) fn start_mutation_sweeps(&self) {
        self.mutation_sweeps.start(
            SweepEnv {
                workspace_root: self.workspace_root.clone(),
                config_dir: self.config_dir.clone(),
                git: self.git.clone(),
                activity: self.check_runs.activity.clone(),
                signals: self.signals.clone(),
            },
            &self.persistence.tasks,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::collections::VecDeque;

    use mnemo::app::worktrees::provision_agent_worktree;
    use mnemo::project::git_seam::MergeOutcome;

    use crate::mnemo2::phase3::{self, MergeRecord, ReviewEvidence, ReviewRecord};
    use crate::mnemo2::test_git::{TestGit, TEAM_SEED};
    use crate::mnemo2::usage::ProjectUsage;

    use super::super::persistence::{PersistedTeam, TeamPersistence};
    use super::super::record::{WorkerCheck, WorkerStatus};
    use super::super::TeamRuntimeOptions;

    const SWEEP_TOML: &str = "[mutation]\ncommand = \"mutate {diff} {out}\"\nmissed = \"{out}/missed.txt\"\nsweep = \"sweep {diff} {out} {tests}\"\n";
    const NO_SWEEP_TOML: &str =
        "[mutation]\ncommand = \"mutate {diff} {out}\"\nmissed = \"{out}/missed.txt\"\n";

    /// What one fake sweep call does.
    enum Step {
        /// Never finishes; sets the flag when its future is dropped.
        Hang(Arc<AtomicBool>),
        /// Answers at once.
        Answer(Result<Vec<Mutant>, String>),
        /// Answers what the test sends, when it sends it.
        Gate(tokio::sync::oneshot::Receiver<Result<Vec<Mutant>, String>>),
    }

    /// Runners registered for a state dir before a runtime opens on it, so
    /// the loop `open` starts never reaches the real sweep.
    static PRESET_RUNNERS: std::sync::LazyLock<
        StdMutex<std::collections::HashMap<PathBuf, Arc<dyn SweepRunner>>>,
    > = std::sync::LazyLock::new(Default::default);

    /// The runner (and a short poll) registered for `state_dir`, taken once.
    pub(super) fn preset_runner(state_dir: &Path) -> Option<(Arc<dyn SweepRunner>, Duration)> {
        PRESET_RUNNERS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(state_dir)
            .map(|runner| (runner, Duration::from_millis(20)))
    }

    fn preset(state_dir: &Path, runner: Arc<dyn SweepRunner>) {
        PRESET_RUNNERS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(state_dir.to_path_buf(), runner);
    }

    /// Sets its flag when dropped: the sweep future was dropped.
    struct DropFlag(Arc<AtomicBool>);

    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    /// A scripted sweep: each call takes the next step (a clean answer once
    /// the script is empty) and reports the worker it ran for.
    struct FakeSweeps {
        steps: StdMutex<VecDeque<Step>>,
        started: tokio::sync::mpsc::UnboundedSender<String>,
        /// The commit of every call, in order.
        commits: StdMutex<Vec<String>>,
    }

    impl FakeSweeps {
        fn commits(&self) -> Vec<String> {
            self.commits.lock().unwrap_or_else(|e| e.into_inner()).clone()
        }
    }

    #[async_trait]
    impl SweepRunner for FakeSweeps {
        async fn sweep(&self, job: SweepJob) -> Result<Vec<Mutant>, String> {
            let step = self.steps.lock().unwrap_or_else(|e| e.into_inner()).pop_front();
            self.commits
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(job.commit.clone());
            let _ = self.started.send(job.worker_id.clone());
            match step {
                Some(Step::Hang(flag)) => {
                    let _flag = DropFlag(flag);
                    std::future::pending().await
                }
                Some(Step::Answer(result)) => result,
                Some(Step::Gate(answer)) => answer.await.unwrap_or_else(|_| Ok(Vec::new())),
                None => Ok(Vec::new()),
            }
        }
    }

    fn fake(steps: Vec<Step>) -> (Arc<FakeSweeps>, tokio::sync::mpsc::UnboundedReceiver<String>) {
        let (started, calls) = tokio::sync::mpsc::unbounded_channel();
        (
            Arc::new(FakeSweeps {
                steps: StdMutex::new(steps.into_iter().collect()),
                started,
                commits: StdMutex::default(),
            }),
            calls,
        )
    }

    /// A workspace with `checks.toml`, a config dir with one heavy slot, and
    /// the loop's environment over them.
    struct Bench {
        root: tempfile::TempDir,
        state: tempfile::TempDir,
        _config: tempfile::TempDir,
        env: SweepEnv,
        notices: broadcast::Receiver<BoardSignal>,
        tasks: mnemo::headless::BackgroundTasks,
    }

    fn bench(checks: &str) -> Bench {
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        let config = tempfile::tempdir().expect("config");
        std::fs::create_dir_all(root.path().join(".coding")).expect(".coding");
        std::fs::write(root.path().join(".coding").join("checks.toml"), checks).expect("checks.toml");
        std::fs::write(
            config.path().join("config.toml"),
            "[general.machine]\nheavy_commands = 1\n",
        )
        .expect("config.toml");
        let (signals, notices) = broadcast::channel(64);
        let env = SweepEnv {
            workspace_root: root.path().to_path_buf(),
            config_dir: config.path().to_path_buf(),
            git: TestGit::fake().handle(),
            activity: CheckActivity::default(),
            signals,
        };
        Bench {
            root,
            state,
            _config: config,
            env,
            notices,
            tasks: mnemo::headless::BackgroundTasks::default(),
        }
    }

    impl Bench {
        fn sweeps(&self, runner: Arc<dyn SweepRunner>) -> MutationSweeps {
            let sweeps = MutationSweeps::open(self.state.path(), Arc::new(AtomicBool::new(false)));
            sweeps.set_runner_for_test(runner);
            sweeps.set_poll_for_test(Duration::from_millis(20));
            sweeps
        }

        /// The next lead notice (key, text).
        async fn notice(&mut self) -> (String, String) {
            loop {
                match self.notices.recv().await.expect("a notice") {
                    BoardSignal::Notice { key, text } => return (key, text),
                    BoardSignal::Changed => {}
                }
            }
        }

        fn backlog(&self) -> Vec<String> {
            backlog::read_items(&backlog::backlog_file(self.root.path()))
                .into_iter()
                .map(|item| item.text)
                .collect()
        }

        fn saved_queue(&self) -> Vec<String> {
            self.saved_entries()
                .into_iter()
                .map(|entry| entry.worker_id)
                .collect()
        }

        fn saved_entries(&self) -> Vec<SweepEntry> {
            let text = std::fs::read_to_string(self.state.path().join(MUTATION_SWEEP_FILE))
                .expect("the queue file");
            serde_json::from_str::<SweepFile>(&text)
                .expect("the queue file parses")
                .queue
        }
    }

    /// The notice key of a sweep of `entry(worker_id)`.
    fn notice_key(worker_id: &str) -> String {
        format!("mutation-sweep:{worker_id}:{}", short_sha(&entry(worker_id).commit))
    }

    fn entry_at(worker_id: &str, commit: &str) -> SweepEntry {
        SweepEntry {
            commit: commit.to_string(),
            ..entry(worker_id)
        }
    }

    fn entry(worker_id: &str) -> SweepEntry {
        SweepEntry {
            worker_id: worker_id.to_string(),
            plan_id: Some("a4cdac51".to_string()),
            plan_step: Some(2),
            commit: format!("{worker_id}0123456789"),
            queued_ms: 1,
        }
    }

    fn mutant(file: &str, line: u32, text: &str) -> Mutant {
        Mutant {
            file: file.to_string(),
            line,
            text: text.to_string(),
        }
    }

    async fn next_call(calls: &mut tokio::sync::mpsc::UnboundedReceiver<String>) -> String {
        calls.recv().await.expect("a sweep call")
    }

    async fn until(mut done: impl FnMut() -> bool) {
        while !done() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    // ---- the merge hook ----

    /// A reviewed worker with one committed change, merged through the real
    /// `team.merge` on the fake git; `checks` is the workspace's
    /// `checks.toml`. The sweep seam hangs, so a queued entry stays queued.
    async fn merged_team(
        checks: &str,
    ) -> (TeamRuntime, WorkerRecord, broadcast::Receiver<BoardSignal>, Vec<tempfile::TempDir>) {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        let config = tempfile::tempdir().expect("config");
        git.init(root.path(), "main", TEAM_SEED);
        git.create_branch(root.path(), "wt/mnemo");
        std::fs::create_dir_all(root.path().join(".coding")).expect(".coding");
        std::fs::write(root.path().join(".coding").join("checks.toml"), checks).expect("checks.toml");
        let (runner, _calls) = fake(vec![Step::Hang(Arc::new(AtomicBool::new(false)))]);
        preset(state.path(), runner);
        let mut worker = super::super::test_worker_record("00000001000000000001");
        worker.worktree = root
            .path()
            .join(".worktrees")
            .join(format!("agent-{}", mnemo::app::worktrees::agent_short_id(&worker.id)));
        worker.status = WorkerStatus::InReview;
        worker.plan_id = Some("a4cdac51".to_string());
        worker.plan_step = Some(2);
        provision_agent_worktree(
            git.as_git(),
            root.path().to_path_buf(),
            worker.id.clone(),
            "wt/mnemo".to_string(),
        )
        .await
        .expect("provision the worker checkout");
        std::fs::write(worker.worktree.join("merged.txt"), "merged\n").expect("worker change");
        git.commit_paths(&worker.worktree, "worker change", &["merged.txt"]);
        let tip = phase3::tip(git.as_git(), &worker.worktree).await.expect("worker tip");
        worker.checks = vec![WorkerCheck {
            name: "cargo test --workspace".into(),
            status: "passed".into(),
            detail: None,
            tip: tip.clone(),
        }];
        worker.review = Some(ReviewRecord {
            summary: "reviewed".into(),
            tip,
            reviewed_at_ms: 1,
            evidence: Some(ReviewEvidence {
                unanchored_pass: true,
                intent: "the worker implements the scoped brief".into(),
                execution: "the change flows through the documented path".into(),
                integration: "the module fits the surrounding runtime".into(),
                test_quality: "the regression reproduces the defect before the fix".into(),
                residual_risk: "no residual risk beyond the reviewed diff".into(),
                independent_reviewer_id: None,
                audit_adjudication: None,
            }),
            lane: None,
        });
        let team = open_team(&git, root.path(), state.path(), config.path(), vec![worker.clone()]).await;
        let notices = team.subscribe_board();
        let merged = team.merge(&worker.id).await.expect("merge the worker");
        assert_eq!(merged.status, WorkerStatus::Merged);
        (team, merged, notices, vec![root, state, config])
    }

    /// A team runtime opened on `state` (its ledger saved with `workers`).
    async fn open_team(
        git: &TestGit,
        root: &Path,
        state: &Path,
        config: &Path,
        workers: Vec<WorkerRecord>,
    ) -> TeamRuntime {
        std::fs::write(
            config.join("config.toml"),
            "[general]\ndefault_provider = \"test\"\ndefault_model = \"scripted-a\"\n",
        )
        .expect("config.toml");
        std::fs::write(
            config.join("endpoints.toml"),
            "[[endpoint]]\nname = \"test\"\nkind = \"local\"\nbase_url = \"http://127.0.0.1:9/v1/\"\nmodels = [\"scripted-a\"]\n",
        )
        .expect("endpoints.toml");
        TeamPersistence::new(state)
            .save(&PersistedTeam {
                workers,
                slots: Some(2),
                finished_kept: None,
                usage: ProjectUsage::default(),
            })
            .expect("save the team ledger");
        let engine = mnemo::headless::Engine::start(mnemo::headless::EngineOptions {
            workspace: mnemo::workspace::Workspace::new(root),
            config_dir: Some(config.to_path_buf()),
            permissions: mnemo::agent::policy::PermissionPolicy::OverridePermissions,
            memory: mnemo::headless::MemoryBackend::Disabled,
            index_codegraph: false,
            require_git: true,
            auto_install_embedder: false,
        })
        .await
        .expect("start the test engine");
        TeamRuntime::open(TeamRuntimeOptions {
            engine: Arc::new(engine),
            workspace_root: root.to_path_buf(),
            state_dir: state.to_path_buf(),
            config_dir: config.to_path_buf(),
            routing_log_path: Some(state.join("dispatch_routing.jsonl")),
            slots: Some(2),
            models: Vec::new(),
            pricing: Vec::new(),
            git: git.handle(),
        })
        .await
        .expect("open the test team")
    }

    #[tokio::test]
    async fn merge_with_sweep_configured_enqueues_once() {
        crate::mnemo2::test_budget::within_budget("merge_with_sweep_configured_enqueues_once", async move {
            let (team, merged, _notices, dirs) = merged_team(SWEEP_TOML).await;
            let commit = merged.merge.as_ref().expect("the merge record").commit.clone();

            let text = std::fs::read_to_string(dirs[1].path().join(MUTATION_SWEEP_FILE))
                .expect("the merge saved the sweep queue");
            let saved: serde_json::Value = serde_json::from_str(&text).expect("the queue parses");
            let queue = saved["queue"].as_array().expect("a queue array");
            assert_eq!(queue.len(), 1, "{text}");
            assert_eq!(queue[0]["worker_id"], merged.id.as_str());
            assert_eq!(queue[0]["commit"], commit.as_str());
            assert_eq!(queue[0]["plan_id"], "a4cdac51");
            assert_eq!(queue[0]["plan_step"], 2);
            assert!(queue[0]["queued_ms"].as_u64().is_some(), "{text}");

            // The same worker queued again keeps one entry.
            team.queue_mutation_sweep(&merged);
            assert_eq!(team.mutation_sweeps.queue_for_test().len(), 1);
            team.shutdown().await;
        })
        .await;
    }

    #[tokio::test]
    async fn no_sweep_key_queues_nothing() {
        crate::mnemo2::test_budget::within_budget("no_sweep_key_queues_nothing", async move {
            let (team, _merged, mut notices, dirs) = merged_team(NO_SWEEP_TOML).await;

            assert!(team.mutation_sweeps.queue_for_test().is_empty());
            assert!(!dirs[1].path().join(MUTATION_SWEEP_FILE).exists(), "nothing was saved");
            tokio::time::sleep(Duration::from_millis(100)).await;
            while let Ok(signal) = notices.try_recv() {
                if let BoardSignal::Notice { key, text } = signal {
                    assert!(!key.starts_with("mutation-sweep:"), "{key}: {text}");
                }
            }
            team.shutdown().await;
        })
        .await;
    }

    // ---- the loop ----

    #[tokio::test]
    async fn sweep_waits_while_a_check_run_is_queued() {
        crate::mnemo2::test_budget::within_budget("sweep_waits_while_a_check_run_is_queued", async move {
            let bench = bench(SWEEP_TOML);
            let (runner, mut calls) = fake(Vec::new());
            let sweeps = bench.sweeps(runner);
            bench.env.activity.queued("00000002000000000002");
            sweeps.enqueue(entry("aaa"));
            sweeps.start(bench.env.clone(), &bench.tasks);

            // Many polls later no sweep has started.
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert!(calls.try_recv().is_err(), "a sweep started while a check run was queued");
            assert_eq!(sweeps.queue_for_test().len(), 1);

            bench.env.activity.left_queue("00000002000000000002");
            assert_eq!(next_call(&mut calls).await, "aaa");
            sweeps.stop();
            bench.tasks.join(Duration::from_secs(2)).await;
        })
        .await;
    }

    #[tokio::test]
    async fn a_check_run_arriving_stops_the_sweep_and_requeues_it_at_the_head() {
        crate::mnemo2::test_budget::within_budget("a_check_run_arriving_stops_the_sweep_and_requeues_it_at_the_head", async move {
            let mut bench = bench(SWEEP_TOML);
            let dropped = Arc::new(AtomicBool::new(false));
            let (runner, mut calls) = fake(vec![
                Step::Hang(dropped.clone()),
                Step::Answer(Ok(Vec::new())),
                Step::Answer(Ok(Vec::new())),
            ]);
            let sweeps = bench.sweeps(runner);
            sweeps.enqueue(entry("aaa"));
            sweeps.enqueue(entry("bbb"));
            sweeps.start(bench.env.clone(), &bench.tasks);
            assert_eq!(next_call(&mut calls).await, "aaa");

            // A check run is queued while the sweep runs: it is stopped.
            bench.env.activity.queued("00000002000000000002");
            until(|| dropped.load(Ordering::SeqCst)).await;
            // The heavy slot is free again.
            let slots = heavy_slots(&bench.env.config_dir).expect("the bench's slots");
            until(|| slots.try_take().guard().is_some()).await;
            assert_eq!(bench.saved_queue(), vec!["aaa", "bbb"], "the stopped sweep stays at the head");
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert!(calls.try_recv().is_err(), "nothing runs while the check run waits");

            // Idle again: the same merge starts again first, then the next.
            bench.env.activity.left_queue("00000002000000000002");
            assert_eq!(next_call(&mut calls).await, "aaa");
            assert_eq!(bench.notice().await.0, notice_key("aaa"));
            assert_eq!(next_call(&mut calls).await, "bbb");
            assert_eq!(bench.notice().await.0, notice_key("bbb"));
            until(|| sweeps.queue_for_test().is_empty()).await;
            sweeps.stop();
            bench.tasks.join(Duration::from_secs(2)).await;
        })
        .await;
    }

    #[tokio::test]
    async fn surviving_mutants_add_one_backlog_item_with_the_marker() {
        crate::mnemo2::test_budget::within_budget("surviving_mutants_add_one_backlog_item_with_the_marker", async move {
            let mut bench = bench(SWEEP_TOML);
            let survivors = vec![
                mutant("src/a.rs", 12, "replace a + b with a - b"),
                mutant("src/b.rs", 30, "replace f -> bool with true"),
            ];
            let (runner, mut calls) = fake(vec![
                Step::Answer(Ok(survivors.clone())),
                Step::Answer(Ok(survivors)),
            ]);
            let sweeps = bench.sweeps(runner);
            sweeps.start(bench.env.clone(), &bench.tasks);
            sweeps.enqueue(entry("aaa"));
            assert_eq!(next_call(&mut calls).await, "aaa");
            let (key, text) = bench.notice().await;
            assert_eq!(key, notice_key("aaa"));
            assert!(text.contains("2 likely untested, backlog item added"), "{text}");

            let items = bench.backlog();
            assert_eq!(items.len(), 1, "{items:?}");
            let item = &items[0];
            assert!(
                item.starts_with("Likely untested after merging aaa (plan a4cdac51 step 3): 2 changed line(s) no nearby test catches\n\n"),
                "{item}"
            );
            assert!(item.contains("\n- src/a.rs:12: replace a + b with a - b\n- src/b.rs:30: replace f -> bool with true\n"), "{item}");
            assert!(item.contains("Found by the background mutation sweep"), "{item}");
            assert!(!item.contains("[finding-category:"), "{item}");
            assert_eq!(item.lines().last(), Some("[mutation-sweep:aaa]"), "{item}");

            // Sweeping the same worker again adds no second item.
            sweeps.enqueue(entry("aaa"));
            assert_eq!(next_call(&mut calls).await, "aaa");
            let (key, text) = bench.notice().await;
            assert_eq!(key, notice_key("aaa"));
            assert!(text.contains("the backlog already has its item"), "{text}");
            assert_eq!(bench.backlog().len(), 1);
            sweeps.stop();
            bench.tasks.join(Duration::from_secs(2)).await;
        })
        .await;
    }

    #[tokio::test]
    async fn clean_sweep_adds_no_backlog_item() {
        crate::mnemo2::test_budget::within_budget("clean_sweep_adds_no_backlog_item", async move {
            let mut bench = bench(SWEEP_TOML);
            let (runner, mut calls) = fake(vec![Step::Answer(Ok(Vec::new()))]);
            let sweeps = bench.sweeps(runner);
            sweeps.start(bench.env.clone(), &bench.tasks);
            sweeps.enqueue(entry("aaa"));
            assert_eq!(next_call(&mut calls).await, "aaa");
            let (key, text) = bench.notice().await;
            assert_eq!(key, notice_key("aaa"));
            assert!(text.contains(": clean"), "{text}");
            assert!(bench.backlog().is_empty());
            until(|| sweeps.queue_for_test().is_empty()).await;
            assert!(bench.saved_queue().is_empty());
            sweeps.stop();
            bench.tasks.join(Duration::from_secs(2)).await;
        })
        .await;
    }

    #[tokio::test]
    async fn queue_survives_a_restart() {
        crate::mnemo2::test_budget::within_budget("queue_survives_a_restart", async move {
            let bench = bench(SWEEP_TOML);
            let closed = Arc::new(AtomicBool::new(false));
            let dropped = Arc::new(AtomicBool::new(false));
            let (runner, mut calls) = fake(vec![Step::Hang(dropped.clone())]);
            let first = MutationSweeps::open(bench.state.path(), closed.clone());
            first.set_runner_for_test(runner);
            first.set_poll_for_test(Duration::from_millis(20));
            first.enqueue(entry("aaa"));
            first.enqueue(entry("bbb"));
            first.start(bench.env.clone(), &bench.tasks);
            assert_eq!(next_call(&mut calls).await, "aaa");

            // Shutdown: the file freezes, the running sweep is dropped.
            closed.store(true, Ordering::SeqCst);
            first.stop();
            bench.tasks.join(Duration::from_secs(2)).await;
            assert!(dropped.load(Ordering::SeqCst), "the running sweep was dropped");
            drop(first);

            // The next start reads the queue back and resumes it in order.
            let (runner, mut calls) = fake(Vec::new());
            let second = bench.sweeps(runner);
            assert_eq!(
                second.queue_for_test(),
                vec![entry("aaa"), entry("bbb")],
                "the queue came back as it was"
            );
            let tasks = mnemo::headless::BackgroundTasks::default();
            second.start(bench.env.clone(), &tasks);
            assert_eq!(next_call(&mut calls).await, "aaa");
            assert_eq!(next_call(&mut calls).await, "bbb");
            until(|| second.queue_for_test().is_empty()).await;
            second.stop();
            tasks.join(Duration::from_secs(2)).await;
        })
        .await;
    }

    #[tokio::test]
    async fn sweep_does_not_start_while_a_heavy_command_waits() {
        crate::mnemo2::test_budget::within_budget("sweep_does_not_start_while_a_heavy_command_waits", async move {
            let bench = bench(SWEEP_TOML);
            let (runner, mut calls) = fake(Vec::new());
            let sweeps = bench.sweeps(runner);
            // A heavy command of another process waits for a slot.
            let dir = mnemo::machine_slots::default_dir(&bench.env.config_dir);
            std::fs::create_dir_all(&dir).expect("the slot dir");
            let marker = dir.join("wait-1-1.wait");
            std::fs::write(&marker, b"").expect("a wait marker");
            sweeps.enqueue(entry("aaa"));
            sweeps.start(bench.env.clone(), &bench.tasks);

            tokio::time::sleep(Duration::from_millis(200)).await;
            assert!(calls.try_recv().is_err(), "a sweep started while a heavy command waited");

            std::fs::remove_file(&marker).expect("the waiter is done");
            assert_eq!(next_call(&mut calls).await, "aaa");
            sweeps.stop();
            bench.tasks.join(Duration::from_secs(2)).await;
        })
        .await;
    }

    #[tokio::test]
    async fn a_waiting_heavy_command_stops_the_sweep_and_requeues_it_at_the_head() {
        crate::mnemo2::test_budget::within_budget("a_waiting_heavy_command_stops_the_sweep_and_requeues_it_at_the_head", async move {
            let mut bench = bench(SWEEP_TOML);
            let dropped = Arc::new(AtomicBool::new(false));
            let (runner, mut calls) = fake(vec![
                Step::Hang(dropped.clone()),
                Step::Answer(Ok(Vec::new())),
                Step::Answer(Ok(Vec::new())),
            ]);
            let sweeps = bench.sweeps(runner);
            sweeps.enqueue(entry("aaa"));
            sweeps.enqueue(entry("bbb"));
            sweeps.start(bench.env.clone(), &bench.tasks);
            assert_eq!(next_call(&mut calls).await, "aaa");

            // A worker's build asks for the machine's only slot, which the
            // sweep holds: the sweep stops and the build gets the slot.
            let slots = heavy_slots(&bench.env.config_dir).expect("the bench's slots");
            let build = slots.acquire(|_| {}).await;
            assert!(dropped.load(Ordering::SeqCst), "the sweep was dropped");
            assert_eq!(bench.saved_queue(), vec!["aaa", "bbb"], "the stopped sweep stays at the head");
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert!(calls.try_recv().is_err(), "nothing runs while the build holds the slot");

            // The build is done: the same merge starts again first, then the next.
            drop(build);
            assert_eq!(next_call(&mut calls).await, "aaa");
            assert_eq!(bench.notice().await.0, notice_key("aaa"));
            assert_eq!(next_call(&mut calls).await, "bbb");
            assert_eq!(bench.notice().await.0, notice_key("bbb"));
            sweeps.stop();
            bench.tasks.join(Duration::from_secs(2)).await;
        })
        .await;
    }

    #[tokio::test]
    async fn newer_commit_queued_while_waiting_is_swept_instead() {
        crate::mnemo2::test_budget::within_budget("newer_commit_queued_while_waiting_is_swept_instead", async move {
            let bench = bench(SWEEP_TOML);
            let (runner, mut calls) = fake(Vec::new());
            let sweeps = bench.sweeps(runner.clone());
            bench.env.activity.queued("00000002000000000002");
            sweeps.enqueue(entry_at("aaa", "old1111111"));
            sweeps.start(bench.env.clone(), &bench.tasks);
            tokio::time::sleep(Duration::from_millis(100)).await;

            // Re-queued with a newer commit while the sweep waits its turn.
            sweeps.enqueue(entry_at("aaa", "new2222222"));
            bench.env.activity.left_queue("00000002000000000002");
            assert_eq!(next_call(&mut calls).await, "aaa");
            assert_eq!(runner.commits(), vec!["new2222222".to_string()]);
            until(|| sweeps.queue_for_test().is_empty()).await;
            sweeps.stop();
            bench.tasks.join(Duration::from_secs(2)).await;
        })
        .await;
    }

    #[tokio::test]
    async fn a_newer_commit_requeued_mid_sweep_survives_finish() {
        crate::mnemo2::test_budget::within_budget("a_newer_commit_requeued_mid_sweep_survives_finish", async move {
            let mut bench = bench(SWEEP_TOML);
            let (answer, gate) = tokio::sync::oneshot::channel();
            let (runner, mut calls) = fake(vec![Step::Gate(gate), Step::Answer(Ok(Vec::new()))]);
            let sweeps = bench.sweeps(runner.clone());
            sweeps.enqueue(entry_at("aaa", "old1111111"));
            sweeps.start(bench.env.clone(), &bench.tasks);
            assert_eq!(next_call(&mut calls).await, "aaa");

            // The worker is merged again while its old merge is swept.
            sweeps.enqueue(entry_at("aaa", "new2222222"));
            answer.send(Ok(Vec::new())).expect("the sweep waits for its answer");
            assert_eq!(bench.notice().await.0, "mutation-sweep:aaa:old1111");

            // The finished sweep took only its own entry: the newer one runs next.
            assert_eq!(next_call(&mut calls).await, "aaa");
            assert_eq!(
                runner.commits(),
                vec!["old1111111".to_string(), "new2222222".to_string()]
            );
            until(|| sweeps.queue_for_test().is_empty()).await;
            sweeps.stop();
            bench.tasks.join(Duration::from_secs(2)).await;
        })
        .await;
    }

    #[tokio::test]
    async fn shutdown_freezes_the_queue_file() {
        crate::mnemo2::test_budget::within_budget("shutdown_freezes_the_queue_file", async move {
            let mut bench = bench(SWEEP_TOML);
            let closed = Arc::new(AtomicBool::new(false));
            let (answer, gate) = tokio::sync::oneshot::channel();
            let (runner, mut calls) = fake(vec![Step::Gate(gate)]);
            let sweeps = MutationSweeps::open(bench.state.path(), closed.clone());
            sweeps.set_runner_for_test(runner);
            sweeps.set_poll_for_test(Duration::from_millis(20));
            sweeps.enqueue(entry("aaa"));
            sweeps.start(bench.env.clone(), &bench.tasks);
            assert_eq!(next_call(&mut calls).await, "aaa");

            // Shutdown begins, then the sweep finishes.
            closed.store(true, Ordering::SeqCst);
            answer.send(Ok(Vec::new())).expect("the sweep waits for its answer");
            assert_eq!(bench.notice().await.0, notice_key("aaa"));
            until(|| sweeps.queue_for_test().is_empty()).await;
            assert_eq!(
                bench.saved_entries(),
                vec![entry("aaa")],
                "the frozen file keeps the entry for the next start"
            );
            sweeps.stop();
            bench.tasks.join(Duration::from_secs(2)).await;
        })
        .await;
    }

    #[tokio::test]
    async fn repeated_enqueues_do_not_delay_the_yield() {
        crate::mnemo2::test_budget::within_budget("repeated_enqueues_do_not_delay_the_yield", async move {
            let bench = bench(SWEEP_TOML);
            let dropped = Arc::new(AtomicBool::new(false));
            let (runner, mut calls) = fake(vec![Step::Hang(dropped.clone())]);
            let sweeps = Arc::new(bench.sweeps(runner));
            sweeps.enqueue(entry("aaa"));
            sweeps.start(bench.env.clone(), &bench.tasks);
            assert_eq!(next_call(&mut calls).await, "aaa");

            // Merges keep arriving faster than the poll while a check run queues.
            let busy = Arc::new(AtomicBool::new(true));
            let enqueuer = {
                let (sweeps, busy) = (sweeps.clone(), busy.clone());
                tokio::spawn(async move {
                    while busy.load(Ordering::SeqCst) {
                        sweeps.enqueue(entry("bbb"));
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                })
            };
            bench.env.activity.queued("00000002000000000002");
            tokio::time::timeout(Duration::from_millis(500), until(|| dropped.load(Ordering::SeqCst)))
                .await
                .expect("the sweep yields within about one poll despite the wakes");
            busy.store(false, Ordering::SeqCst);
            enqueuer.await.expect("the enqueuer ends");
            sweeps.stop();
            bench.tasks.join(Duration::from_secs(2)).await;
        })
        .await;
    }

    #[tokio::test]
    async fn restart_through_the_runtime_resumes_the_saved_queue() {
        crate::mnemo2::test_budget::within_budget("restart_through_the_runtime_resumes_the_saved_queue", async move {
            let git = TestGit::fake();
            let root = tempfile::tempdir().expect("workspace");
            let state = tempfile::tempdir().expect("state");
            let config = tempfile::tempdir().expect("config");
            git.init(root.path(), "main", TEAM_SEED);
            std::fs::create_dir_all(root.path().join(".coding")).expect(".coding");
            std::fs::write(root.path().join(".coding").join("checks.toml"), SWEEP_TOML).expect("checks.toml");
            // What a previous run left queued.
            std::fs::write(
                state.path().join(MUTATION_SWEEP_FILE),
                serde_json::to_string(&SweepFile {
                    queue: vec![entry("aaa"), entry("bbb")],
                })
                .expect("encode the queue"),
            )
            .expect("the saved queue");
            let (runner, mut calls) = fake(Vec::new());
            preset(state.path(), runner.clone());

            let team = open_team(&git, root.path(), state.path(), config.path(), Vec::new()).await;

            assert_eq!(next_call(&mut calls).await, "aaa");
            assert_eq!(next_call(&mut calls).await, "bbb");
            assert_eq!(runner.commits(), vec![entry("aaa").commit, entry("bbb").commit]);
            until(|| team.mutation_sweeps.queue_for_test().is_empty()).await;
            team.shutdown().await;
        })
        .await;
    }

    #[tokio::test]
    async fn an_unreadable_checks_file_keeps_the_queue() {
        crate::mnemo2::test_budget::within_budget("an_unreadable_checks_file_keeps_the_queue", async move {
            let bench = bench("[mutation\nsweep = \"broken");
            let (runner, mut calls) = fake(Vec::new());
            let sweeps = bench.sweeps(runner);
            sweeps.enqueue(entry("aaa"));
            sweeps.enqueue(entry("bbb"));
            sweeps.start(bench.env.clone(), &bench.tasks);

            tokio::time::sleep(Duration::from_millis(200)).await;
            assert!(calls.try_recv().is_err(), "nothing runs on a broken checks file");
            assert_eq!(bench.saved_queue(), vec!["aaa", "bbb"], "the queue is kept");

            std::fs::write(bench.root.path().join(".coding").join("checks.toml"), SWEEP_TOML)
                .expect("fix the checks file");
            assert_eq!(next_call(&mut calls).await, "aaa");
            sweeps.stop();
            bench.tasks.join(Duration::from_secs(2)).await;
        })
        .await;
    }

    #[tokio::test]
    async fn sweep_switched_off_while_waiting_runs_nothing() {
        crate::mnemo2::test_budget::within_budget("sweep_switched_off_while_waiting_runs_nothing", async move {
            let bench = bench(SWEEP_TOML);
            let (runner, mut calls) = fake(Vec::new());
            let sweeps = bench.sweeps(runner);
            bench.env.activity.queued("00000002000000000002");
            sweeps.enqueue(entry("aaa"));
            sweeps.start(bench.env.clone(), &bench.tasks);
            tokio::time::sleep(Duration::from_millis(100)).await;

            // Switched off while the sweep waits for the check run.
            std::fs::write(bench.root.path().join(".coding").join("checks.toml"), NO_SWEEP_TOML)
                .expect("switch the sweep off");
            bench.env.activity.left_queue("00000002000000000002");
            until(|| sweeps.queue_for_test().is_empty()).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert!(calls.try_recv().is_err(), "nothing ran");
            assert!(bench.saved_queue().is_empty(), "the queue was cleared");
            sweeps.stop();
            bench.tasks.join(Duration::from_secs(2)).await;
        })
        .await;
    }

    #[test]
    fn a_long_sweep_lists_thirty_mutants_and_the_rest_as_more() {
        crate::mnemo2::test_budget::within_budget_sync("a_long_sweep_lists_thirty_mutants_and_the_rest_as_more", move || {
            let mutants: Vec<Mutant> = (1..=35).map(|line| mutant("src/a.rs", line, "x")).collect();
            let text = backlog_text(&entry("aaa"), &mutants);
            assert!(text.starts_with("Likely untested after merging aaa (plan a4cdac51 step 3): 35 changed line(s)"), "{text}");
            assert_eq!(text.lines().filter(|line| line.starts_with("- src/a.rs:")).count(), 30, "{text}");
            assert!(text.contains("\n- ... and 5 more\n"), "{text}");

            // Long mutant texts list fewer, so the item fits the backlog.
            let long: Vec<Mutant> = (1..=35).map(|line| mutant("src/a.rs", line, &"y".repeat(150))).collect();
            let text = backlog_text(&entry("aaa"), &long);
            assert!(text.chars().count() <= BACKLOG_TEXT_LIMIT, "{}", text.len());
            assert!(text.ends_with("[mutation-sweep:aaa]"), "{text}");
        });
    }

    // ---- recovery (audit gap L3) ----

    /// A worker whose merge a crash interrupted: its merge commit is on the
    /// lead branch and its review tip is that commit's second parent, exactly
    /// where `recover_worker` finds a finished merge. `checks` is the
    /// workspace's `checks.toml`; the sweep seam hangs, so an entry it queues
    /// stays queued.
    async fn recovered_merge_team(
        checks: &str,
    ) -> (TestGit, TeamRuntime, String, Vec<tempfile::TempDir>) {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        let config = tempfile::tempdir().expect("config");
        git.init(root.path(), "main", TEAM_SEED);
        git.create_branch(root.path(), "wt/mnemo");
        std::fs::create_dir_all(root.path().join(".coding")).expect(".coding");
        std::fs::write(root.path().join(".coding").join("checks.toml"), checks).expect("checks.toml");
        let (runner, _calls) = fake(vec![Step::Hang(Arc::new(AtomicBool::new(false)))]);
        preset(state.path(), runner);
        let mut worker = super::super::test_worker_record("00000003000000000003");
        worker.worktree = root
            .path()
            .join(".worktrees")
            .join(format!("agent-{}", mnemo::app::worktrees::agent_short_id(&worker.id)));
        provision_agent_worktree(
            git.as_git(),
            root.path().to_path_buf(),
            worker.id.clone(),
            "wt/mnemo".to_string(),
        )
        .await
        .expect("provision the worker checkout");
        std::fs::write(worker.worktree.join("recovered.txt"), "recovered\n").expect("worker change");
        git.commit_paths(&worker.worktree, "worker change", &["recovered.txt"]);
        let tip = phase3::tip(git.as_git(), &worker.worktree).await.expect("worker tip");
        worker.checks = vec![WorkerCheck {
            name: "cargo test --workspace".into(),
            status: "passed".into(),
            detail: None,
            tip: tip.clone(),
        }];
        worker.review = Some(ReviewRecord {
            summary: "reviewed".into(),
            tip,
            reviewed_at_ms: 1,
            evidence: Some(ReviewEvidence {
                unanchored_pass: true,
                intent: "the worker implements the scoped brief".into(),
                execution: "the change flows through the documented path".into(),
                integration: "the module fits the surrounding runtime".into(),
                test_quality: "the regression reproduces the defect before the fix".into(),
                residual_risk: "no residual risk beyond the reviewed diff".into(),
                independent_reviewer_id: None,
                audit_adjudication: None,
            }),
            lane: None,
        });
        // The merge landed; the crash came before the record was saved, so the
        // worker is still `Merging` with no merge record.
        git.as_git()
            .merge_no_ff(root.path(), &worker.branch, "merge the worker")
            .await
            .expect("merge the worker into the lead");
        let commit = phase3::tip(git.as_git(), root.path()).await.expect("merge commit");
        worker.status = WorkerStatus::Merging;
        let team = open_team(&git, root.path(), state.path(), config.path(), vec![worker]).await;
        (git, team, commit, vec![root, state, config])
    }

    /// A merge a crash interrupted and recovery finished at open gets the same
    /// background sweep a `team_merge` queues (audit gap L3); with no sweep
    /// command the recovery queues nothing and writes no queue file.
    #[tokio::test]
    async fn a_merge_finished_by_recovery_is_queued() {
        crate::mnemo2::test_budget::within_budget("a_merge_finished_by_recovery_is_queued", async move {
            let (git, team, commit, dirs) = recovered_merge_team(SWEEP_TOML).await;
            let worker = team.worker("00000003000000000003").await.expect("the recovered worker");
            assert_eq!(worker.status, WorkerStatus::Merged, "recovery finished the merge");
            assert_eq!(
                worker.merge.as_ref().expect("the merge record").commit,
                commit,
                "the record names the merge commit"
            );
            let queue = team.mutation_sweeps.queue_for_test();
            assert_eq!(queue.len(), 1, "exactly one sweep is queued: {queue:?}");
            assert_eq!(queue[0].worker_id, worker.id);
            assert_eq!(queue[0].commit, commit, "the sweep covers the recovered merge");
            let text = std::fs::read_to_string(dirs[1].path().join(MUTATION_SWEEP_FILE))
                .expect("the recovered merge saved the sweep queue");
            let saved: serde_json::Value = serde_json::from_str(&text).expect("the queue parses");
            assert_eq!(saved["queue"].as_array().expect("a queue array").len(), 1, "{text}");
            team.shutdown().await;

            // A later open finds the same worker already merged: it is not
            // queued again.
            let already_merged = TeamPersistence::new(dirs[1].path())
                .load()
                .expect("load the saved team")
                .expect("the saved team")
                .workers;
            std::fs::remove_file(dirs[1].path().join(MUTATION_SWEEP_FILE)).expect("drop the queue");
            let team = open_team(
                &git,
                dirs[0].path(),
                dirs[1].path(),
                dirs[2].path(),
                already_merged,
            )
            .await;
            assert!(
                team.mutation_sweeps.queue_for_test().is_empty(),
                "a worker already merged before open is not queued again"
            );
            assert!(
                !dirs[1].path().join(MUTATION_SWEEP_FILE).exists(),
                "no queue file is written"
            );
            team.shutdown().await;

            let (_git, team, _commit, dirs) = recovered_merge_team(NO_SWEEP_TOML).await;
            let worker = team.worker("00000003000000000003").await.expect("the recovered worker");
            assert_eq!(worker.status, WorkerStatus::Merged, "recovery finished the merge");
            assert!(team.mutation_sweeps.queue_for_test().is_empty(), "the sweep is off");
            assert!(
                !dirs[1].path().join(MUTATION_SWEEP_FILE).exists(),
                "no queue file is written"
            );
            team.shutdown().await;
        })
        .await;
    }

    // ---- a recovery that is not a finished merge (sweep of e8ff3361) ----

    /// Id of the worker [`recovered_conflict_team`] leaves mid-recovery.
    const CONFLICT_WORKER: &str = "00000004000000000004";

    /// A worker a crash left mid-merge, where recovery cannot verify a finished
    /// merge: the lead and the worker both changed `README.md`, so the merge
    /// stopped on that path, and an untracked file leaves the lead with more
    /// than conflict entries. Recovery therefore retains the interruption as a
    /// `Conflict`. `stale_merge` restores a merge record an earlier merge left
    /// on the record; the checks file enables the sweep, whose seam hangs, so
    /// an entry it queues stays queued.
    async fn recovered_conflict_team(
        stale_merge: bool,
    ) -> (TestGit, TeamRuntime, Vec<tempfile::TempDir>) {
        let git = TestGit::fake();
        let root = tempfile::tempdir().expect("workspace");
        let state = tempfile::tempdir().expect("state");
        let config = tempfile::tempdir().expect("config");
        git.init(root.path(), "main", TEAM_SEED);
        git.create_branch(root.path(), "wt/mnemo");
        std::fs::create_dir_all(root.path().join(".coding")).expect(".coding");
        std::fs::write(root.path().join(".coding").join("checks.toml"), SWEEP_TOML)
            .expect("checks.toml");
        let (runner, _calls) = fake(vec![Step::Hang(Arc::new(AtomicBool::new(false)))]);
        preset(state.path(), runner);
        let mut worker = super::super::test_worker_record(CONFLICT_WORKER);
        worker.worktree = root
            .path()
            .join(".worktrees")
            .join(format!("agent-{}", mnemo::app::worktrees::agent_short_id(&worker.id)));
        provision_agent_worktree(
            git.as_git(),
            root.path().to_path_buf(),
            worker.id.clone(),
            "wt/mnemo".to_string(),
        )
        .await
        .expect("provision the worker checkout");
        // The worker and the lead change the same file: the merge stops on it.
        std::fs::write(worker.worktree.join("README.md"), "worker\n").expect("worker change");
        git.commit_paths(&worker.worktree, "worker change", &["README.md"]);
        let tip = phase3::tip(git.as_git(), &worker.worktree).await.expect("worker tip");
        worker.checks = vec![WorkerCheck {
            name: "cargo test --workspace".into(),
            status: "passed".into(),
            detail: None,
            tip: tip.clone(),
        }];
        worker.review = Some(ReviewRecord {
            summary: "reviewed".into(),
            tip,
            reviewed_at_ms: 1,
            evidence: None,
            lane: None,
        });
        std::fs::write(root.path().join("README.md"), "lead\n").expect("lead change");
        git.commit_paths(root.path(), "lead change", &["README.md"]);
        let outcome = git
            .as_git()
            .merge_no_ff(root.path(), &worker.branch, "merge the worker")
            .await
            .expect("the merge attempt");
        assert!(
            matches!(outcome, MergeOutcome::Conflict { .. }),
            "the lead and the worker both changed README.md: {outcome:?}"
        );
        // An untracked file means the lead is not in a conflict-only state, so
        // recovery keeps the merge for the lead instead of aborting it.
        std::fs::write(root.path().join("notes.txt"), "unrelated\n").expect("unrelated change");
        worker.status = WorkerStatus::Merging;
        if stale_merge {
            worker.merge = Some(MergeRecord {
                commit: "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef".to_string(),
                worker_tip: worker.review.as_ref().expect("the review").tip.clone(),
                branch: worker.branch.clone(),
                target: "wt/mnemo".to_string(),
                checks: vec!["cargo test --workspace".to_string()],
                review_summary: "reviewed".to_string(),
                review_risk: Some("standard".to_string()),
                review_evidence: None,
                files: 1,
                additions: 1,
                deletions: 0,
                worker_model: None,
                worker_tokens: 0,
                cost_micros: None,
                merged_at_ms: 1,
                revert_commit: None,
            });
        }
        let team = open_team(&git, root.path(), state.path(), config.path(), vec![worker]).await;
        (git, team, vec![root, state, config])
    }

    /// A recovery that does not end in a finished merge queues no sweep: the
    /// guard needs both a `Merged` status and a merge record, so a worker left
    /// in `Conflict` is not swept even when an earlier merge left a record on
    /// it, and a `Merged` worker without a record has no commit to sweep.
    #[tokio::test]
    async fn a_recovered_merge_without_a_merge_record_is_not_queued() {
        crate::mnemo2::test_budget::within_budget("a_recovered_merge_without_a_merge_record_is_not_queued", async move {
            // The interrupted merge stopped on a conflict and kept no record.
            let (_git, team, dirs) = recovered_conflict_team(false).await;
            let worker = team.worker(CONFLICT_WORKER).await.expect("the recovered worker");
            assert_eq!(worker.status, WorkerStatus::Conflict, "the merge did not complete");
            assert!(worker.merge.is_none(), "the aborted conflict keeps no merge record");
            let queue = team.mutation_sweeps.queue_for_test();
            assert!(queue.is_empty(), "a conflict is not a swept merge: {queue:?}");
            assert!(
                !dirs[1].path().join(MUTATION_SWEEP_FILE).exists(),
                "no queue file is written"
            );
            team.shutdown().await;

            // A merge record an earlier merge left behind does not make the
            // retained conflict a swept merge.
            let (_git, team, dirs) = recovered_conflict_team(true).await;
            let worker = team.worker(CONFLICT_WORKER).await.expect("the recovered worker");
            assert_eq!(worker.status, WorkerStatus::Conflict, "the merge did not complete");
            assert!(
                worker.error.as_deref().is_some_and(|error| error.contains("is retained because")),
                "recovery kept the interrupted merge: {:?}",
                worker.error
            );
            assert!(worker.merge.is_some(), "recovery kept the record it found");
            let queue = team.mutation_sweeps.queue_for_test();
            assert!(queue.is_empty(), "not a completed merge, so not queued: {queue:?}");
            assert!(
                !dirs[1].path().join(MUTATION_SWEEP_FILE).exists(),
                "no queue file is written"
            );
            team.shutdown().await;

            // A worker already `Merged` with no merge record has no commit to
            // sweep either.
            let git = TestGit::fake();
            let root = tempfile::tempdir().expect("workspace");
            let state = tempfile::tempdir().expect("state");
            let config = tempfile::tempdir().expect("config");
            git.init(root.path(), "main", TEAM_SEED);
            git.create_branch(root.path(), "wt/mnemo");
            std::fs::create_dir_all(root.path().join(".coding")).expect(".coding");
            std::fs::write(root.path().join(".coding").join("checks.toml"), SWEEP_TOML)
                .expect("checks.toml");
            let (runner, _calls) = fake(vec![Step::Hang(Arc::new(AtomicBool::new(false)))]);
            preset(state.path(), runner);
            let mut merged = super::super::test_worker_record("00000005000000000005");
            merged.status = WorkerStatus::Merged;
            merged.worktree = root
                .path()
                .join(".worktrees")
                .join(format!("agent-{}", mnemo::app::worktrees::agent_short_id(&merged.id)));
            let team = open_team(&git, root.path(), state.path(), config.path(), vec![merged]).await;
            let worker = team.worker("00000005000000000005").await.expect("the merged worker");
            assert_eq!(worker.status, WorkerStatus::Merged, "the record keeps its status");
            assert!(worker.merge.is_none(), "the record carries no merge");
            let queue = team.mutation_sweeps.queue_for_test();
            assert!(queue.is_empty(), "a merge with no record is not swept: {queue:?}");
            assert!(
                !state.path().join(MUTATION_SWEEP_FILE).exists(),
                "no queue file is written"
            );
            team.shutdown().await;
        })
        .await;
    }
}

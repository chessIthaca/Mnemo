// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! What the machine's check runs are doing, for Mission Control's Checks view
//! (plan aea46158 step 1).
//!
//! [`CheckActivity`] is a memory-only picture kept beside the machine's line of
//! check runs ([`super::CheckRuns`]): the run on this machine now (a worker, a
//! merge train with its members, or the lead checkout) with its command list,
//! the commands that run (several at once when the run has lanes), each with a
//! capped live tail of its output; the runs that
//! wait in line, in order; and the last [`RECENT_RUNS`] finished runs with each
//! command's result and run time. Nothing here is persisted.
//!
//! Every transition updates it: a run queues, its turn comes ([`CheckActivity::begin`]),
//! a command starts, prints and ends (the `run_checks` progress observer), and
//! the run ends ([`ActivityRun::finish`]). A run that panics or is cancelled
//! drops its [`ActivityRun`] unfinished, which lands it in the recent runs as
//! failed. Each change sends a signal the window's forwarder coalesces.
//!
//! The lock is a plain std mutex held only to change or clone the picture:
//! never across an await, never while serializing.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex as StdMutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use mnemo::tool::agent::run_checks::{CheckProgress, CheckProgressFn};
use serde::Serialize;
use serde_json::Value;
use tokio::sync::broadcast;

use super::{flake_phrase, RunReport, LEAD_KEY, LEAD_RUN_KEY};

/// How many finished runs the view keeps.
pub(in super::super) const RECENT_RUNS: usize = 20;

/// How many output lines the live tail keeps.
pub(in super::super) const TAIL_LINES: usize = 200;

/// The most bytes the live tail keeps.
pub(in super::super) const TAIL_BYTES: usize = 64 * 1024;

/// How many recent runs `team_status`'s compact `check_activity` carries.
const COMPACT_RECENT: usize = 5;

/// The note a run that stopped without finishing carries.
const STOPPED: &str = "the check run stopped unexpectedly";

/// How the note of a run a stop cancelled starts (plan f8088ffd step 25): its
/// result is `cancelled`, not a failure.
pub(in super::super) const CANCELLED_PREFIX: &str = "cancelled: ";

/// What a check run checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckRunKind {
    /// One worker's checkout.
    Worker,
    /// A merge train: several reviewed workers merged onto the lead tip.
    Train,
    /// The lead checkout.
    Lead,
    /// A command the lead ran with lead_run, in the lead checkout.
    Command,
}

/// One command of a run, as the view shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CommandSummary {
    pub command: String,
    /// `passed`, `failed`, `skipped` or `flaky` (passed on its one rerun).
    pub status: &'static str,
    /// How long it ran; `None` for a command that did not run.
    pub duration_ms: Option<u64>,
    /// The skip reason, the flaked tests, or the failure's headline.
    pub detail: Option<String>,
}

/// One command that runs now, with its own live output.
#[derive(Clone, Debug, Serialize)]
pub struct RunningCommand {
    /// Its place in the run's command list.
    pub index: usize,
    pub command: String,
    pub started_ms: u64,
    /// The last lines of its output (at most [`TAIL_LINES`] lines and
    /// [`TAIL_BYTES`] bytes).
    pub output_tail: String,
}

/// The check run on this machine now.
#[derive(Clone, Debug, Serialize)]
pub struct RunningCheck {
    pub kind: CheckRunKind,
    /// The worker, or the train's members in queue order; empty for the lead.
    pub worker_ids: Vec<String>,
    /// The worker's tip (a single worker run).
    pub tip: Option<String>,
    /// The merge commit a train checks.
    pub train_sha: Option<String>,
    /// The lead tip the run (a train or the lead checkout's) stands on.
    pub lead_tip: Option<String>,
    pub started_ms: u64,
    /// The commands this run runs, in order.
    pub commands: Vec<String>,
    /// The command that started last; `None` before the first starts.
    pub command_index: Option<usize>,
    pub command: Option<String>,
    pub command_started_ms: Option<u64>,
    /// The last lines of the output of the command that started last, and of
    /// what runs before any command (at most [`TAIL_LINES`] lines and
    /// [`TAIL_BYTES`] bytes).
    pub output_tail: String,
    /// Every command that runs now, in the order they started: one in a run
    /// without lanes, one per busy lane in a run with lanes.
    pub running_commands: Vec<RunningCommand>,
    /// The commands that ended, in the order they ended.
    pub finished: Vec<CommandSummary>,
    #[serde(skip)]
    id: u64,
}

/// One run waiting in the machine's line.
#[derive(Clone, Debug, Serialize)]
pub struct QueuedCheck {
    /// The worker, or `None` for the lead checkout.
    pub worker_id: Option<String>,
    pub kind: CheckRunKind,
    pub queued_ms: u64,
    #[serde(skip)]
    key: String,
}

/// One finished run.
#[derive(Clone, Debug, Serialize)]
pub struct RunSummary {
    pub kind: CheckRunKind,
    pub worker_ids: Vec<String>,
    pub tip: Option<String>,
    pub train_sha: Option<String>,
    pub lead_tip: Option<String>,
    pub started_ms: u64,
    pub finished_ms: u64,
    pub duration_ms: u64,
    /// `passed`, `failed` or `error` (the commands could not run).
    pub result: &'static str,
    pub commands: Vec<CommandSummary>,
    /// Why the run failed without a result per command.
    pub note: Option<String>,
}

/// The whole picture, as the window and `team_snapshot` receive it.
#[derive(Clone, Debug, Default, Serialize)]
pub struct CheckActivitySnapshot {
    pub running: Option<RunningCheck>,
    pub queue: Vec<QueuedCheck>,
    /// Newest first.
    pub recent: Vec<RunSummary>,
}

#[derive(Debug, Default)]
struct State {
    running: Option<RunningCheck>,
    queue: Vec<QueuedCheck>,
    recent: VecDeque<RunSummary>,
    next_id: u64,
}

/// Who a run checks and where, for [`CheckActivity::begin`].
pub(in super::super) struct RunSubject {
    pub(in super::super) kind: CheckRunKind,
    pub(in super::super) worker_ids: Vec<String>,
    pub(in super::super) tip: Option<String>,
    pub(in super::super) train_sha: Option<String>,
    pub(in super::super) lead_tip: Option<String>,
}

/// The shared picture; clones share it.
#[derive(Clone, Debug)]
pub struct CheckActivity {
    state: Arc<StdMutex<State>>,
    changed: broadcast::Sender<()>,
    /// Tests only: the next command start panics (after the picture shows it).
    #[cfg(test)]
    pub(in super::super) panic_at_command: Arc<std::sync::atomic::AtomicBool>,
}

impl Default for CheckActivity {
    fn default() -> Self {
        Self {
            state: Arc::default(),
            changed: broadcast::channel(64).0,
            #[cfg(test)]
            panic_at_command: Arc::default(),
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// Append `text` to `tail`, keeping at most [`TAIL_LINES`] lines and
/// [`TAIL_BYTES`] bytes, dropping the oldest first.
pub(in super::super) fn push_tail(tail: &mut String, text: &str) {
    tail.push_str(text);
    let newlines = tail.matches('\n').count();
    if newlines > TAIL_LINES {
        if let Some((index, _)) = tail.match_indices('\n').nth(newlines - TAIL_LINES - 1) {
            tail.drain(..=index);
        }
    }
    if tail.len() > TAIL_BYTES {
        let mut cut = tail.len() - TAIL_BYTES;
        while !tail.is_char_boundary(cut) {
            cut += 1;
        }
        tail.drain(..cut);
    }
}

/// One command outcome as the view summarizes it.
fn outcome_summary(outcome: &super::CommandOutcome, duration_ms: Option<u64>) -> CommandSummary {
    let (status, detail) = if outcome.skipped {
        ("skipped", Some(outcome.headline.clone()))
    } else if !outcome.flaky.is_empty() {
        ("flaky", Some(flake_phrase(&outcome.flaky)))
    } else if outcome.passed {
        ("passed", Some(outcome.headline.clone()))
    } else {
        let mut headline = outcome.headline.clone();
        if outcome.changed_files {
            headline.push_str(", but it changed the checkout's files");
        }
        ("failed", Some(headline))
    };
    CommandSummary {
        command: outcome.command.clone(),
        status,
        duration_ms: if outcome.skipped { None } else { duration_ms },
        detail,
    }
}

impl CheckActivity {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Tell the forwarder something changed. Called with the lock released.
    fn signal(&self) {
        let _ = self.changed.send(());
    }

    /// A signal per change; the receiver coalesces bursts.
    pub fn subscribe(&self) -> broadcast::Receiver<()> {
        self.changed.subscribe()
    }

    /// A copy of the whole picture.
    pub fn snapshot(&self) -> CheckActivitySnapshot {
        let state = self.lock();
        CheckActivitySnapshot {
            running: state.running.clone(),
            queue: state.queue.clone(),
            recent: state.recent.iter().cloned().collect(),
        }
    }

    /// The picture for `team_status`: no output tail, the last few runs.
    pub(in super::super) fn compact(&self) -> Value {
        let mut snapshot = self.snapshot();
        snapshot.recent.truncate(COMPACT_RECENT);
        let mut value = serde_json::to_value(&snapshot).unwrap_or(Value::Null);
        if let Some(running) = value.get_mut("running").and_then(Value::as_object_mut) {
            running.remove("output_tail");
            if let Some(commands) = running.get_mut("running_commands").and_then(Value::as_array_mut) {
                for command in commands.iter_mut().filter_map(Value::as_object_mut) {
                    command.remove("output_tail");
                }
            }
        }
        value
    }

    /// `key` (a worker id, the lead's, or lead_run's) took a place at the end
    /// of the line.
    pub(in super::super) fn queued(&self, key: &str) {
        let kind = if key == LEAD_KEY {
            CheckRunKind::Lead
        } else if key == LEAD_RUN_KEY {
            CheckRunKind::Command
        } else {
            CheckRunKind::Worker
        };
        self.lock().queue.push(QueuedCheck {
            worker_id: (kind == CheckRunKind::Worker).then(|| key.to_string()),
            kind,
            queued_ms: now_ms(),
            key: key.to_string(),
        });
        self.signal();
    }

    /// `key` left the line (its run ended, skipped, or a train took it).
    pub(in super::super) fn left_queue(&self, key: &str) {
        let removed = {
            let mut state = self.lock();
            let index = state.queue.iter().position(|queued| queued.key == key);
            index.map(|index| state.queue.remove(index)).is_some()
        };
        if removed {
            self.signal();
        }
    }

    /// A run's turn came: it is the running one now, and its workers (or the
    /// lead) leave the line.
    pub(in super::super) fn begin(&self, subject: RunSubject, commands: &[String]) -> ActivityRun {
        let id = {
            let mut state = self.lock();
            state.next_id += 1;
            let id = state.next_id;
            let keys: Vec<&str> = if subject.kind == CheckRunKind::Lead {
                vec![LEAD_KEY]
            } else if subject.kind == CheckRunKind::Command {
                vec![LEAD_RUN_KEY]
            } else {
                subject.worker_ids.iter().map(String::as_str).collect()
            };
            state.queue.retain(|queued| !keys.contains(&queued.key.as_str()));
            state.running = Some(RunningCheck {
                kind: subject.kind,
                worker_ids: subject.worker_ids,
                tip: subject.tip,
                train_sha: subject.train_sha,
                lead_tip: subject.lead_tip,
                started_ms: now_ms(),
                commands: commands.to_vec(),
                command_index: None,
                command: None,
                command_started_ms: None,
                output_tail: String::new(),
                running_commands: Vec::new(),
                finished: Vec::new(),
                id,
            });
            id
        };
        self.signal();
        ActivityRun {
            activity: self.clone(),
            id,
            done: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// A worker run that ran nothing (every command skipped): straight to the
    /// recent runs, leaving whatever runs now alone.
    pub(in super::super) fn record_skipped(&self, worker_id: &str, tip: &str, report: &RunReport) {
        let now = now_ms();
        self.push_recent(RunSummary {
            kind: CheckRunKind::Worker,
            worker_ids: vec![worker_id.to_string()],
            tip: Some(tip.to_string()),
            train_sha: None,
            lead_tip: None,
            started_ms: now,
            finished_ms: now,
            duration_ms: 0,
            result: if report.all_passed() { "passed" } else { "failed" },
            commands: report
                .outcomes
                .iter()
                .map(|outcome| outcome_summary(outcome, None))
                .collect(),
            note: None,
        });
    }

    fn push_recent(&self, summary: RunSummary) {
        {
            let mut state = self.lock();
            state.recent.push_front(summary);
            state.recent.truncate(RECENT_RUNS);
        }
        self.signal();
    }

    /// One `run_checks` step of the run `id`.
    fn step(&self, id: u64, step: CheckProgress<'_>) {
        #[cfg(test)]
        let mut panic_now = false;
        {
            let mut state = self.lock();
            let Some(running) = state.running.as_mut().filter(|running| running.id == id) else {
                return;
            };
            match step {
                CheckProgress::CommandStarted { index, command } => {
                    let started_ms = now_ms();
                    running.command_index = Some(index);
                    running.command = Some(command.to_string());
                    running.command_started_ms = Some(started_ms);
                    running.output_tail.clear();
                    running.running_commands.retain(|running| running.index != index);
                    running.running_commands.push(RunningCommand {
                        index,
                        command: command.to_string(),
                        started_ms,
                        output_tail: String::new(),
                    });
                    #[cfg(test)]
                    {
                        panic_now = self
                            .panic_at_command
                            .swap(false, std::sync::atomic::Ordering::SeqCst);
                    }
                }
                CheckProgress::Output { index, text } => {
                    if index.is_none() || index == running.command_index {
                        push_tail(&mut running.output_tail, text);
                    }
                    if let Some(command) = running
                        .running_commands
                        .iter_mut()
                        .find(|command| Some(command.index) == index)
                    {
                        push_tail(&mut command.output_tail, text);
                    }
                }
                CheckProgress::CommandFinished {
                    index,
                    command,
                    passed,
                    elapsed,
                } => {
                    running.running_commands.retain(|running| running.index != index);
                    running.finished.push(CommandSummary {
                        command: command.to_string(),
                        status: if passed { "passed" } else { "failed" },
                        duration_ms: Some(u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)),
                        detail: None,
                    });
                }
            }
        }
        self.signal();
        #[cfg(test)]
        if panic_now {
            panic!("injected panic at a check command's start");
        }
    }

    /// End the run `id`: it leaves "now" for the recent runs. `report` is its
    /// result, `Err` the reason it has none.
    fn end(&self, id: u64, report: Result<&RunReport, &str>) {
        {
            let mut state = self.lock();
            if state.running.as_ref().is_none_or(|running| running.id != id) {
                return;
            }
            let Some(running) = state.running.take() else {
                return;
            };
            let finished_ms = now_ms();
            let duration_of = |command: &str| {
                running
                    .finished
                    .iter()
                    .find(|summary| summary.command == command)
                    .and_then(|summary| summary.duration_ms)
            };
            let (result, commands, note) = match report {
                Ok(report) => (
                    if report.all_passed() { "passed" } else { "failed" },
                    report
                        .outcomes
                        .iter()
                        .map(|outcome| outcome_summary(outcome, duration_of(&outcome.command)))
                        .collect(),
                    None,
                ),
                Err(reason) => (
                    if reason == STOPPED {
                        "failed"
                    } else if reason.starts_with(CANCELLED_PREFIX) {
                        "cancelled"
                    } else {
                        "error"
                    },
                    running.finished.clone(),
                    Some(reason.to_string()),
                ),
            };
            state.recent.push_front(RunSummary {
                kind: running.kind,
                worker_ids: running.worker_ids,
                tip: running.tip,
                train_sha: running.train_sha,
                lead_tip: running.lead_tip,
                started_ms: running.started_ms,
                finished_ms,
                duration_ms: finished_ms.saturating_sub(running.started_ms),
                result,
                commands,
                note,
            });
            state.recent.truncate(RECENT_RUNS);
        }
        self.signal();
    }
}

/// The running run's handle. Dropping it unfinished (a panic or a cancel)
/// records the run as failed.
pub(in super::super) struct ActivityRun {
    activity: CheckActivity,
    id: u64,
    done: std::sync::atomic::AtomicBool,
}

impl ActivityRun {
    /// The observer the run's `run_checks` tool reports to.
    pub(in super::super) fn progress(&self) -> CheckProgressFn {
        let activity = self.activity.clone();
        let id = self.id;
        Arc::new(move |step| activity.step(id, step))
    }

    /// The run ended with `report`, or without one for the reason in `Err`.
    /// Only the first call counts.
    pub(in super::super) fn finish(&self, report: Result<&RunReport, &str>) {
        if !self.done.swap(true, std::sync::atomic::Ordering::SeqCst) {
            self.activity.end(self.id, report);
        }
    }

    /// [`ActivityRun::finish`] with `outcome`, handing it back.
    pub(in super::super) fn finished(
        &self,
        outcome: Result<RunReport, String>,
    ) -> Result<RunReport, String> {
        self.finish(outcome.as_ref().map_err(String::as_str));
        outcome
    }
}

impl Drop for ActivityRun {
    fn drop(&mut self) {
        if !self.done.swap(true, std::sync::atomic::Ordering::SeqCst) {
            self.activity.end(self.id, Err(STOPPED));
        }
    }
}

/// A compact JSON note for logs and tests: who runs, which command.
#[cfg(test)]
pub(in super::super) fn describe(snapshot: &CheckActivitySnapshot) -> Value {
    serde_json::json!({
        "running": snapshot.running.as_ref().map(|running| serde_json::json!({
            "kind": running.kind,
            "worker_ids": running.worker_ids,
            "command_index": running.command_index,
        })),
        "queue": snapshot.queue.iter().map(|queued| queued.worker_id.clone()).collect::<Vec<_>>(),
        "recent": snapshot.recent.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    use crate::mnemo2::test_budget::within_budget_sync;

    #[test]
    fn the_output_tail_is_capped() {
        within_budget_sync("the_output_tail_is_capped", || {
        let mut tail = String::new();
        for line in 0..500 {
            push_tail(&mut tail, &format!("line {line}\n"));
        }
        assert_eq!(tail.lines().count(), TAIL_LINES);
        assert!(tail.starts_with("line 300\n"), "{}", &tail[..20]);
        assert!(tail.ends_with("line 499\n"));

        // One huge line is cut to the byte cap, on a char boundary.
        let mut tail = String::new();
        push_tail(&mut tail, &"é".repeat(TAIL_BYTES));
        assert!(tail.len() <= TAIL_BYTES, "{}", tail.len());
        assert!(tail.len() >= TAIL_BYTES - 1);
        assert!(tail.chars().all(|c| c == 'é'));
        });
    }

    #[test]
    fn the_queue_keeps_arrival_order_and_a_turn_takes_its_entry() {
        within_budget_sync("the_queue_keeps_arrival_order_and_a_turn_takes_its_entry", || {
        let activity = CheckActivity::default();
        activity.queued("first");
        activity.queued(LEAD_KEY);
        activity.queued("third");
        let queue = activity.snapshot().queue;
        assert_eq!(
            queue.iter().map(|queued| queued.worker_id.clone()).collect::<Vec<_>>(),
            vec![Some("first".to_string()), None, Some("third".to_string())]
        );
        assert_eq!(queue[1].kind, CheckRunKind::Lead);
        let run = activity.begin(
            RunSubject {
                kind: CheckRunKind::Lead,
                worker_ids: Vec::new(),
                tip: None,
                train_sha: None,
                lead_tip: Some("abc".into()),
            },
            &["git --version".to_string()],
        );
        assert_eq!(activity.snapshot().queue.len(), 2);
        drop(run);
        let snapshot = activity.snapshot();
        assert!(snapshot.running.is_none());
        assert_eq!(snapshot.recent[0].result, "failed");
        assert_eq!(snapshot.recent[0].note.as_deref(), Some(STOPPED));
        activity.left_queue("first");
        assert_eq!(describe(&activity.snapshot())["queue"], json!(["third"]));
        });
    }

    /// A lead_run's queue entry is of kind `command` with no worker, and its
    /// turn removes that entry, mirroring the lead check.
    #[test]
    fn queued_lead_run_is_a_command_entry() {
        within_budget_sync("queued_lead_run_is_a_command_entry", || {
            let activity = CheckActivity::default();
            activity.queued(LEAD_RUN_KEY);
            let queue = activity.snapshot().queue;
            assert_eq!(queue.len(), 1);
            assert_eq!(queue[0].kind, CheckRunKind::Command);
            assert_eq!(queue[0].worker_id, None);
            let run = activity.begin(
                RunSubject {
                    kind: CheckRunKind::Command,
                    worker_ids: Vec::new(),
                    tip: None,
                    train_sha: None,
                    lead_tip: None,
                },
                &["git --version".to_string()],
            );
            let snapshot = activity.snapshot();
            assert!(snapshot.queue.is_empty());
            assert_eq!(
                snapshot.running.expect("running").kind,
                CheckRunKind::Command
            );
            drop(run);
        });
    }

    /// Commands of different lanes run at once: each is listed with its own
    /// output tail until it ends, and the compact picture drops the tails.
    #[test]
    fn running_lane_commands_keep_their_own_output() {
        within_budget_sync("running_lane_commands_keep_their_own_output", || {
            let activity = CheckActivity::default();
            let commands = ["cargo test".to_string(), "npm test".to_string()];
            let run = activity.begin(
                RunSubject {
                    kind: CheckRunKind::Worker,
                    worker_ids: vec!["w1".into()],
                    tip: None,
                    train_sha: None,
                    lead_tip: None,
                },
                &commands,
            );
            let progress = run.progress();
            progress(CheckProgress::Output { index: None, text: "installing\n" });
            progress(CheckProgress::CommandStarted { index: 0, command: "cargo test" });
            progress(CheckProgress::CommandStarted { index: 1, command: "npm test" });
            progress(CheckProgress::Output { index: Some(0), text: "test a ... ok\n" });
            progress(CheckProgress::Output { index: Some(1), text: "vitest\n" });
            let running = activity.snapshot().running.expect("running");
            let tails: Vec<(usize, &str)> = running
                .running_commands
                .iter()
                .map(|command| (command.index, command.output_tail.as_str()))
                .collect();
            assert_eq!(tails, vec![(0, "test a ... ok\n"), (1, "vitest\n")]);
            assert_eq!(running.command_index, Some(1));
            assert!(!activity.compact().to_string().contains("output_tail"));

            progress(CheckProgress::CommandFinished {
                index: 1,
                command: "npm test",
                passed: true,
                elapsed: std::time::Duration::from_millis(5),
            });
            let running = activity.snapshot().running.expect("running");
            assert_eq!(running.running_commands.len(), 1);
            assert_eq!(running.running_commands[0].command, "cargo test");
            assert_eq!(running.finished[0].command, "npm test");
            run.finish(Err("done"));
        });
    }

    #[test]
    fn recent_keeps_the_last_twenty_newest_first() {
        within_budget_sync("recent_keeps_the_last_twenty_newest_first", || {
        let activity = CheckActivity::default();
        for index in 0..25 {
            let run = activity.begin(
                RunSubject {
                    kind: CheckRunKind::Worker,
                    worker_ids: vec![format!("w{index}")],
                    tip: None,
                    train_sha: None,
                    lead_tip: None,
                },
                &[],
            );
            run.finish(Err("no checks"));
        }
        let recent = activity.snapshot().recent;
        assert_eq!(recent.len(), RECENT_RUNS);
        assert_eq!(recent[0].worker_ids, vec!["w24".to_string()]);
        assert_eq!(recent[0].result, "error");
        });
    }
}
